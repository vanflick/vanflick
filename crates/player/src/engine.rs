//! The playback engine: GStreamer playbin3 fetches and decodes (VideoToolbox hardware decoder, vtdechw) into an appsink
//! limited to system-memory NV12. Each frame's CVPixelBuffer is the decoder's own IOSurface-backed buffer (from
//! GstCoreVideoMeta, no copy) and goes to the presenter with its running time. Audio stays in GStreamer.
use crate::audio;
use crate::extractor::Resolved;
use crate::ffi::{self, OwnedPixelBuffer};
use crate::recovery::{self, LayerGuard};
use crate::start;
use crate::timing::{self, FrameClock};
use crate::watchdog::{self, Watchdog};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// GStreamer's applemedia plugin attaches this meta to VideoToolbox output (sys/applemedia/corevideobuffer.h). The
/// header is not installed, so the layout is mirrored here and the meta is found by its API type name at run time.
#[repr(C)]
struct CoreVideoMeta {
    meta: gst::ffi::GstMeta,
    cvbuf: *mut std::ffi::c_void,
    pixbuf: *mut std::ffi::c_void,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Loading,
    Playing,
    Paused,
    Ended,
    Error,
}

#[derive(Default)]
struct Counters {
    enqueued: AtomicI64,
    late: AtomicI64,
    copied: AtomicI64,
    iosurface: AtomicU8, // 0 unknown, 1 yes, 2 no
    // For the freeze watchdog: plain counters, a few atomic stores per frame.
    audio_buffers: AtomicI64,
    last_pulled_rt: AtomicI64,   // running time (ns) of the last frame taken from the appsink, -1 before the first
    last_enqueued_rt: AtomicI64, // running time (ns) of the last frame handed to the layer, -1 before the first
    pull: AtomicU8,              // what the pull thread waits for: PULL_*
    buffering_pct: AtomicI64,    // the last buffering message, -1 before the first
    video_eos: AtomicBool,       // the video track has ended (it can end before the audio does)
    recover: AtomicBool,         // the watchdog asks the pull thread to recover the layer (recovery.rs)
    loading_shown: AtomicBool,   // "Loading…" is in the window while a refused start is retried (start.rs)
    audio_sink: Mutex<Option<gst::glib::WeakRef<gst::Element>>>, // for the test-only clock loss
    meter: Mutex<audio::Meter>,  // the level of what the audio sink receives (audio.rs)
    played_ms: AtomicI64,        // time spent playing as expected, counted by the watchdog's ticks
    audio_judged: AtomicBool,    // silence was judged (once, after audio::JUDGE_AFTER_S of playback)
}

const PULL_SAMPLE: u8 = 0; // waiting for a frame from the decoder (appsink empty)
const PULL_CLOCK: u8 = 1; // holding a frame until it is within the lookahead of the clock
const PULL_LAYER: u8 = 2; // waiting for the layer to take more frames

/// The freeze watchdog's state, shared by the bus thread (which steps it) and status.
#[derive(Default)]
struct Watch {
    current: Option<watchdog::Stall>,
    /// Facts read once when the stall began (queues, QoS, the pull thread, the clocks).
    diagnostics: Option<Value>,
    stalls: u64,
    last: Option<Value>,
    last_qos: Option<Value>,
    /// Recoveries done in this session (the layer flushed or replaced, frames timed by the layer's clock), and the last.
    recoveries: u64,
    last_recovery: Option<Value>,
}

pub struct Session {
    pipeline: gst::Element,
    state: Arc<Mutex<(State, Option<String>)>>,
    playing: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    user_paused: Arc<AtomicBool>,
    buffering: Arc<AtomicBool>,
    seeking: Arc<AtomicBool>,
    counters: Arc<Counters>,
    watch: Arc<Mutex<Watch>>,
    decoders: Arc<Mutex<Vec<String>>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub state: State,
    pub error: Option<String>,
    pub position_s: Option<f64>,
    pub duration_s: Option<f64>,
    pub hardware_decoder: bool,
    pub decoders: Vec<String>,
    pub frames: Frames,
    /// The current stall (the picture stopped while playing) with what still moves and the facts read when it began.
    pub stall: Option<Value>,
    /// Stalls that ended in this session, and the last one.
    pub stalls: u64,
    pub last_stall: Option<Value>,
    /// Recoveries from a freeze in this session, and the last one (recovery.rs, timing.rs).
    pub recoveries: u64,
    pub last_recovery: Option<Value>,
    pub audio: Audio,
}

/// What the audio sink receives (audio.rs).
#[derive(Serialize)]
pub struct Audio {
    /// The audio sink element's factory (osxaudiosink on a Mac), once one is linked.
    pub sink: Option<String>,
    /// The output device it opened (osxaudiosink: the Core Audio device id, the system's default output unless set).
    pub device: Option<String>,
    /// The sample format it receives.
    pub format: Option<String>,
    /// Buffers it took.
    pub buffers: i64,
    /// Peak level of the samples it received in the last full second, in dBFS, after the volume and mute (null: none
    /// yet, or digital silence, which is what muted gives).
    pub level_db: Option<f64>,
    pub volume: f64,
    pub muted: bool,
    /// After 5 s of playback: why nothing would be heard (muted, volume is 0, no audio stream, no audio buffers reach
    /// the sink, no signal in the audio), or null.
    pub silent: Option<&'static str>,
}

#[derive(Serialize)]
pub struct Frames {
    pub enqueued: i64,
    pub displayed: i64,
    pub dropped: i64,
    pub optimized: i64,
    pub late: i64,
    pub copied: i64,
    pub zero_copy: Option<bool>,
}

pub struct Options {
    pub volume: f64,
    pub mute: bool,
    pub lookahead_ms: u64,
    pub start_s: f64,
    /// The freeze watchdog's threshold in seconds (0: off).
    pub stall_after_s: f64,
}

impl Session {
    pub fn start(r: &Resolved, o: &Options) -> Result<Session, String> {
        let pipeline = gst::ElementFactory::make("playbin3")
            .name("playbin")
            .build()
            .map_err(|e| format!("playbin3: {e}"))?;
        let sink = gst_app::AppSink::builder()
            .name("presenter")
            .caps(&gst::Caps::builder("video/x-raw").field("format", "NV12").build())
            .sync(false)
            .max_buffers(2)
            .drop(false)
            .enable_last_sample(false)
            .qos(false)
            .build();
        pipeline.set_property("uri", &r.video_url);
        if let Some(a) = &r.audio_url {
            pipeline.set_property("suburi", a);
        }
        pipeline.set_property("video-sink", &sink);
        pipeline.set_property("volume", o.volume.clamp(0.0, 1.0));
        pipeline.set_property("mute", o.mute);

        let decoders = Arc::new(Mutex::new(Vec::new()));
        let counters = Arc::new(Counters::default());
        counters.last_pulled_rt.store(-1, Relaxed);
        counters.last_enqueued_rt.store(-1, Relaxed);
        counters.buffering_pct.store(-1, Relaxed);
        {
            let d = decoders.clone();
            let c = counters.clone();
            pipeline
                .downcast_ref::<gst::Bin>()
                .unwrap()
                .connect_deep_element_added(move |_, _, el| {
                    let Some(f) = el.factory() else { return };
                    if f.has_type(gst::ElementFactoryType::DECODER) && f.has_type(gst::ElementFactoryType::MEDIA_VIDEO) {
                        d.lock().unwrap().push(el.name().to_string());
                    }
                    // The audio sink itself (not the auto-detecting bin around it): count the buffers it takes, so the
                    // watchdog can tell whether audio still moves while the picture is stopped.
                    if f.has_type(gst::ElementFactoryType::SINK)
                        && f.has_type(gst::ElementFactoryType::MEDIA_AUDIO)
                        && el.downcast_ref::<gst::Bin>().is_none()
                        && let Some(pad) = el.static_pad("sink")
                    {
                        *c.audio_sink.lock().unwrap() = Some(el.downgrade());
                        let c = c.clone();
                        pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, move |pad, info| {
                            c.audio_buffers.fetch_add(1, Relaxed);
                            measure_audio(&c, pad, info);
                            gst::PadProbeReturn::Ok
                        });
                    }
                });
        }

        let state = Arc::new(Mutex::new((State::Loading, None)));
        let playing = Arc::new(AtomicBool::new(false));
        let stopping = Arc::new(AtomicBool::new(false));
        let flush = Arc::new(AtomicBool::new(false));
        let user_paused = Arc::new(AtomicBool::new(false));
        let buffering = Arc::new(AtomicBool::new(false));
        let seeking = Arc::new(AtomicBool::new(o.start_s > 0.0));
        let watch = Arc::new(Mutex::new(Watch::default()));
        let mut threads = vec![];

        // Bus thread: state, errors, end of stream; the first PLAYING applies a start position.
        {
            let bus = pipeline.bus().unwrap();
            let (state, playing, stopping, pl) = (state.clone(), playing.clone(), stopping.clone(), pipeline.downgrade());
            let (user_paused, buffering) = (user_paused.clone(), buffering.clone());
            let mut w = WatchCtx {
                state: state.clone(),
                playing: playing.clone(),
                user_paused: user_paused.clone(),
                buffering: buffering.clone(),
                seeking: seeking.clone(),
                counters: counters.clone(),
                watch: watch.clone(),
                lose_clock_at: test_clock_lost(),
            };
            let start_s = o.start_s;
            let mut dog = Watchdog::new(o.stall_after_s);
            threads.push(std::thread::spawn(move || {
                let mut started = false;
                // The first refusal of the stream before the first frame, and the retries since (start.rs).
                let mut refused: Option<(Instant, u32)> = None;
                let t0 = Instant::now();
                let mut next_watch = Duration::ZERO;
                while !stopping.load(Relaxed) {
                    // The watchdog reads its counters every half second, between bus messages.
                    if t0.elapsed() >= next_watch {
                        next_watch = t0.elapsed() + Duration::from_millis(500);
                        if let Some(p) = pl.upgrade() {
                            w.tick(&p, &mut dog, t0.elapsed().as_secs_f64());
                        }
                    }
                    let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(100)) else {
                        continue;
                    };
                    let Some(p) = pl.upgrade() else { break };
                    use gst::MessageView as M;
                    match msg.view() {
                        M::StateChanged(s) if msg.src() == Some(p.upcast_ref()) => {
                            let now = s.current();
                            playing.store(now == gst::State::Playing, Relaxed);
                            if now == gst::State::Playing && !started {
                                started = true;
                                if start_s > 0.0 {
                                    w.seeking.store(true, Relaxed);
                                    let _ = p.seek_simple(
                                        gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                                        gst::ClockTime::from_nseconds((start_s * 1e9) as u64),
                                    );
                                }
                            }
                            let mut st = state.lock().unwrap();
                            if st.0 != State::Error && st.0 != State::Ended {
                                st.0 = match now {
                                    gst::State::Playing => State::Playing,
                                    gst::State::Paused if started && user_paused.load(Relaxed) => State::Paused,
                                    _ => st.0,
                                };
                            }
                        }
                        // Network streams: pause while the queue refills, resume at 100 % unless the user paused.
                        M::Buffering(b) => {
                            let pct = b.percent();
                            w.counters.buffering_pct.store(pct as i64, Relaxed);
                            if pct < 100 && !buffering.swap(true, Relaxed) {
                                let _ = p.set_state(gst::State::Paused);
                            } else if pct >= 100 && buffering.swap(false, Relaxed) && !user_paused.load(Relaxed) {
                                let _ = p.set_state(gst::State::Playing);
                            }
                        }
                        // The element that provided the clock lost it (an audio sink that reopened its device, for
                        // one): the clock stops. A pause and play selects a new clock and base time; until then
                        // frames are timed by the layer's clock (timing.rs).
                        M::ClockLost(_) => {
                            let resume = playing.load(Relaxed) && !user_paused.load(Relaxed) && !buffering.load(Relaxed);
                            let v = json!({
                                "kind": "clock_lost",
                                "trigger": "pipeline",
                                "unix_s": unix_now(),
                                "position_s": p.query_position::<gst::ClockTime>().map(|t| secs(t.nseconds() as i64)),
                                "clock": clock_facts(&p),
                                "source": msg.src().map(|s| s.name().to_string()),
                                "restarted_clock": resume,
                                "gap_s": null,
                            });
                            log(&format!("recovered: the pipeline lost its clock; selecting a new one; {v}"));
                            {
                                let mut wl = w.watch.lock().unwrap();
                                wl.recoveries += 1;
                                wl.last_recovery = Some(v);
                            }
                            // Paused or buffering: the next play selects the new clock by itself.
                            if resume {
                                let _ = p.set_state(gst::State::Paused);
                                let _ = p.set_state(gst::State::Playing);
                            }
                        }
                        M::Error(e) => {
                            let err = e.error();
                            // The element's details, without the stream address (it carries the account's IP address
                            // and signatures, which stay out of the log).
                            let debug = e.debug().map(|d| d.to_string()).unwrap_or_default();
                            let debug = debug.split(", URL:").next().unwrap_or_default().replace('\n', " ");
                            let src = msg.src().map(|s| s.name().to_string()).unwrap_or_default();
                            // Refused before the first frame: the same addresses again after a pause (start.rs).
                            if w.counters.enqueued.load(Relaxed) == 0
                                && start::is_refusal(err.matches(gst::ResourceError::NotAuthorized), err.message(), &debug)
                            {
                                let (first, attempt) = refused.unwrap_or((Instant::now(), 0));
                                let since = first.elapsed().as_secs_f64();
                                if let Some(pause) = start::pause_before(attempt, since) {
                                    refused = Some((first, attempt + 1));
                                    if attempt == 0 {
                                        // Often a change on YouTube's side that a newer yt-dlp handles (ytdlp.rs).
                                        crate::ytdlp::note_failure("start_refused");
                                    }
                                    let v = json!({
                                        "kind": "start_refused",
                                        "trigger": "pipeline",
                                        "unix_s": unix_now(),
                                        "error": err.to_string(),
                                        "source": src,
                                        "attempt": attempt + 1,
                                        "pause_s": pause,
                                        "since_first_refusal_s": (since * 10.0).round() / 10.0,
                                    });
                                    log(&format!(
                                        "the server refused the stream before the first frame; trying again in {pause} s; {v}"
                                    ));
                                    {
                                        let mut wl = w.watch.lock().unwrap();
                                        wl.recoveries += 1;
                                        wl.last_recovery = Some(v);
                                    }
                                    // Say it is loading, not a black window; the first frame clears it.
                                    if !w.counters.loading_shown.swap(true, Relaxed) {
                                        ffi::window_message("Loading…");
                                    }
                                    // Going to NULL also drops the failed attempt's other messages from the bus.
                                    let _ = p.set_state(gst::State::Null);
                                    let until = Instant::now() + Duration::from_secs_f64(pause);
                                    while Instant::now() < until && !stopping.load(Relaxed) {
                                        std::thread::sleep(Duration::from_millis(20));
                                    }
                                    if !stopping.load(Relaxed) {
                                        let _ = p.set_state(gst::State::Playing);
                                    }
                                    continue;
                                }
                            }
                            // Keep the first error: once one element fails, the next ones fail because of it (a refused
                            // request is followed by "Stream doesn't contain enough data" from the type finder).
                            let mut st = state.lock().unwrap();
                            if st.0 != State::Error {
                                log(&format!(
                                    "playback failed: {err} (from {src}; {debug}){}",
                                    refused.map_or(String::new(), |(_, n)| format!(" after {n} retries"))
                                ));
                                *st = (State::Error, Some(err.to_string()));
                                // The window would otherwise stay black with nothing said.
                                ffi::window_message("This video could not be played.");
                            }
                            drop(st);
                            playing.store(false, Relaxed);
                            ffi::presenter_set_rate(0.0);
                        }
                        M::Eos(_) => {
                            state.lock().unwrap().0 = State::Ended;
                            playing.store(false, Relaxed);
                        }
                        M::Qos(q) => {
                            let (processed, dropped) = q.stats();
                            w.watch.lock().unwrap().last_qos = Some(json!({
                                "element": msg.src().map(|s| s.name().to_string()),
                                "running_time_s": q.running_time().map(|t| secs(t.nseconds() as i64)),
                                "jitter_ms": q.jitter() as f64 / 1e6,
                                "proportion": q.proportion(),
                                "processed": processed.value(),
                                "dropped": dropped.value(),
                            }));
                        }
                        _ => {}
                    }
                }
            }));
        }

        // Pull thread: one frame at a time, held until it is within the lookahead of the pipeline clock.
        {
            let pull = Pull {
                pl: pipeline.downgrade(),
                playing: playing.clone(),
                stopping: stopping.clone(),
                flush: flush.clone(),
                seeking: seeking.clone(),
                counters: counters.clone(),
                watch: watch.clone(),
                lookahead: (o.lookahead_ms * 1_000_000) as i64,
                t0: Instant::now(),
                clock: FrameClock::default(),
                stop_at: test_clock_stop(),
            };
            threads.push(std::thread::spawn(move || pull.run(sink)));
        }

        ffi::presenter_prepare();
        let session = Session {
            pipeline,
            state,
            playing,
            stopping,
            flush,
            user_paused,
            buffering,
            seeking,
            counters,
            watch,
            decoders,
            threads,
        };
        // On failure the session is dropped here, which releases the presenter and the pipeline again.
        session
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("could not start playback: {e}"))?;
        Ok(session)
    }

    pub fn pause(&self) -> Result<(), String> {
        self.user_paused.store(true, Relaxed);
        self.pipeline.set_state(gst::State::Paused).map(|_| ()).map_err(|e| e.to_string())?;
        self.playing.store(false, Relaxed);
        self.state.lock().unwrap().0 = State::Paused;
        ffi::presenter_set_rate(0.0);
        Ok(())
    }

    /// Resume after a pause. After the end, the player starts a new session instead (player.rs): a flushing seek on a
    /// pipeline that reached the end of its streams left the position stuck at the end in the one-hour test.
    pub fn resume(&self) -> Result<(), String> {
        self.user_paused.store(false, Relaxed);
        if self.buffering.load(Relaxed) {
            return Ok(()); // resumes by itself when the queue is full again
        }
        self.pipeline.set_state(gst::State::Playing).map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().0
    }

    pub fn is_playing(&self) -> bool {
        !self.user_paused.load(Relaxed) && matches!(self.state.lock().unwrap().0, State::Playing | State::Loading)
    }

    pub fn is_buffering(&self) -> bool {
        self.buffering.load(Relaxed)
    }

    pub fn seek(&self, pos_s: f64) -> Result<f64, String> {
        let dur = self.duration();
        let mut target = pos_s.max(0.0);
        if let Some(d) = dur {
            target = target.min((d - 0.5).max(0.0));
        }
        self.flush.store(true, Relaxed);
        self.seeking.store(true, Relaxed);
        self.pipeline
            .seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                gst::ClockTime::from_nseconds((target * 1e9) as u64),
            )
            .map_err(|e| format!("seek failed: {e}"))?;
        let mut st = self.state.lock().unwrap();
        if st.0 == State::Ended {
            st.0 = State::Paused;
        }
        Ok(target)
    }

    pub fn position(&self) -> Option<f64> {
        self.pipeline.query_position::<gst::ClockTime>().map(|t| t.nseconds() as f64 / 1e9)
    }

    pub fn duration(&self) -> Option<f64> {
        self.pipeline.query_duration::<gst::ClockTime>().map(|t| t.nseconds() as f64 / 1e9)
    }

    pub fn set_volume(&self, volume: Option<f64>, mute: Option<bool>) {
        if let Some(v) = volume {
            self.pipeline.set_property("volume", v.clamp(0.0, 1.0));
        }
        if let Some(m) = mute {
            self.pipeline.set_property("mute", m);
        }
    }

    pub fn volume(&self) -> (f64, bool) {
        (self.pipeline.property::<f64>("volume"), self.pipeline.property::<bool>("mute"))
    }

    pub fn snapshot(&self) -> Snapshot {
        let (state, error) = self.state.lock().unwrap().clone();
        let decoders = self.decoders.lock().unwrap().clone();
        let (total, dropped, optimized) = ffi::presenter_metrics();
        let c = &self.counters;
        let w = self.watch.lock().unwrap();
        let stall = w.current.as_ref().map(|s| {
            let mut v = json!(s);
            v["diagnostics"] = w.diagnostics.clone().unwrap_or(Value::Null);
            v
        });
        Snapshot {
            state,
            error,
            position_s: self.position(),
            duration_s: self.duration(),
            hardware_decoder: decoders.iter().any(|d| d.starts_with("vtdechw")),
            decoders,
            frames: Frames {
                enqueued: c.enqueued.load(Relaxed),
                displayed: if total >= 0 { total - dropped.max(0) } else { -1 },
                dropped,
                optimized,
                late: c.late.load(Relaxed),
                copied: c.copied.load(Relaxed),
                zero_copy: match c.iosurface.load(Relaxed) {
                    1 => Some(c.copied.load(Relaxed) == 0),
                    2 => Some(false),
                    _ => None,
                },
            },
            stall,
            stalls: w.stalls,
            last_stall: w.last.clone(),
            recoveries: w.recoveries,
            last_recovery: w.last_recovery.clone(),
            audio: self.audio(),
        }
    }

    /// What the audio sink receives and why nothing would be heard (audio.rs).
    fn audio(&self) -> Audio {
        let c = &self.counters;
        let sink = c.audio_sink.lock().unwrap().as_ref().and_then(|w| w.upgrade());
        let (volume, muted) = self.volume();
        let m = c.meter.lock().unwrap();
        let buffers = c.audio_buffers.load(Relaxed);
        let readable = m.format.as_deref().is_some_and(|f| audio::peak(f, &[]).is_some());
        Audio {
            sink: sink.as_ref().and_then(|s| s.factory()).map(|f| f.name().to_string()),
            device: sink.as_ref().and_then(device_of),
            format: m.format.clone(),
            buffers,
            level_db: m.last_peak.and_then(audio::db),
            volume,
            muted,
            silent: c
                .audio_judged
                .load(Relaxed)
                .then(|| audio::silence(muted, volume, sink.is_some(), buffers, readable.then_some(m.signal_seen)))
                .flatten(),
        }
    }
}

/// The audio sink's output device, when it says (osxaudiosink: the Core Audio id of the device it opened).
fn device_of(sink: &gst::Element) -> Option<String> {
    let p = sink.find_property("device")?;
    let v = sink.property_value("device");
    Some(match p.value_type() {
        t if t == gst::glib::Type::I32 => v.get::<i32>().ok()?.to_string(),
        t if t == gst::glib::Type::U32 => v.get::<u32>().ok()?.to_string(),
        t if t == gst::glib::Type::STRING => v.get::<Option<String>>().ok()??,
        _ => return None,
    })
}

/// One buffer (or list) on the audio sink's pad: its peak goes into the meter.
fn measure_audio(c: &Counters, pad: &gst::Pad, info: &gst::PadProbeInfo) {
    let mut m = c.meter.lock().unwrap();
    if m.format.is_none() {
        m.format = pad
            .current_caps()
            .and_then(|caps| caps.structure(0).and_then(|s| s.get::<String>("format").ok()));
    }
    let Some(format) = m.format.clone() else { return };
    let now = Instant::now();
    let mut add = |b: &gst::BufferRef| {
        if let Ok(map) = b.map_readable()
            && let Some(p) = audio::peak(&format, map.as_slice())
        {
            m.add(now, p);
        }
    };
    if let Some(b) = info.buffer() {
        add(b);
    } else if let Some(list) = info.buffer_list() {
        list.iter().for_each(add);
    }
}

impl Drop for Session {
    /// The pipeline goes to NULL (the decoder session, network connections and stream buffers go with it), its threads
    /// end, and the presenter releases the layer, its frames and its clock, so the next video starts from a clean state.
    /// Memory GStreamer keeps for the life of a process is given back when the player process exits (app.rs).
    fn drop(&mut self) {
        self.stopping.store(true, Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        ffi::presenter_release();
    }
}

fn running_now(p: &gst::Element) -> Option<i64> {
    raw_running(p).map(|r| r.max(0))
}

/// The pipeline clock minus its base time in ns: negative while the clock is behind its base time.
fn raw_running(p: &gst::Element) -> Option<i64> {
    let clock = p.clock()?;
    let base = p.base_time()?;
    Some(clock.time().nseconds() as i64 - base.nseconds() as i64)
}

/// The raw pipeline clock, for the record: its name, time and the pipeline's base time.
fn clock_facts(p: &gst::Element) -> Value {
    match p.clock() {
        Some(c) => json!({
            "name": c.name().to_string(),
            "time_s": secs(c.time().nseconds() as i64),
            "base_time_s": p.base_time().map(|b| secs(b.nseconds() as i64)),
        }),
        None => Value::Null,
    }
}

fn pixel_buffer(buf: &gst::BufferRef, caps: Option<&gst::CapsRef>, counters: &Counters) -> Option<OwnedPixelBuffer> {
    static API: std::sync::OnceLock<Option<gst::glib::Type>> = std::sync::OnceLock::new();
    if let Some(api) = API.get_or_init(|| gst::glib::Type::from_name("GstCoreVideoMetaAPI")) {
        use gst::glib::translate::IntoGlib;
        let meta = unsafe { gst::ffi::gst_buffer_get_meta(buf.as_mut_ptr(), api.into_glib()) } as *const CoreVideoMeta;
        if !meta.is_null() {
            let pb = unsafe { (*meta).pixbuf };
            if !pb.is_null() {
                return Some(unsafe { OwnedPixelBuffer::retain(pb) });
            }
        }
    }
    // Fallback: copy the NV12 planes (counted; the decoder normally provides its own buffer).
    let info = gst_video::VideoInfo::from_caps(caps?).ok()?;
    if info.format() != gst_video::VideoFormat::Nv12 {
        return None;
    }
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info).ok()?;
    let pb = OwnedPixelBuffer::copy_nv12(
        info.width() as i32,
        info.height() as i32,
        frame.plane_data(0).ok()?,
        frame.plane_stride()[0] as usize,
        frame.plane_data(1).ok()?,
        frame.plane_stride()[1] as usize,
    )?;
    counters.copied.fetch_add(1, Relaxed);
    Some(pb)
}

/// The pull thread: one frame at a time from the appsink, held until it is within the lookahead of the frame clock
/// (timing.rs), then handed to the layer; a layer that stops taking frames is recovered (recovery.rs).
struct Pull {
    pl: gst::glib::WeakRef<gst::Element>,
    playing: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    seeking: Arc<AtomicBool>,
    counters: Arc<Counters>,
    watch: Arc<Mutex<Watch>>,
    lookahead: i64,
    t0: Instant,
    clock: FrameClock,
    /// Test only: read the pipeline clock as stopped at this running time (test_clock_stop).
    stop_at: Option<i64>,
}

/// After a layer recovery, frames later than this are skipped until one is on time (the decoder catches up), for at
/// most `CATCH_UP`.
const CATCH_UP_LATE_NS: i64 = 100_000_000;
const CATCH_UP: Duration = Duration::from_secs(3);

/// A layer recovery whose first frame after has not reached the layer yet.
struct Pending {
    last_rt: i64,
    at: Instant,
    skipped: u64,
}

impl Pull {
    fn at(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Keep the layer's clock on the frame clock; returns the running time to time frames by (None when not playing).
    fn sync_clock(&mut self, p: &gst::Element) -> Option<i64> {
        let raw = raw_running(p).map(|r| self.stop_at.map_or(r, |s| r.min(s)));
        let (now, act, event) = self
            .clock
            .step(self.at(), self.playing.load(Relaxed), raw, ffi::presenter_time_ns());
        match act {
            timing::Act::SetTime(ns) => ffi::presenter_set_time(ns, 1.0),
            timing::Act::Stop => ffi::presenter_set_rate(0.0),
            timing::Act::None => {}
        }
        match event {
            timing::Event::None => {}
            timing::Event::FellBack { clock_s } => {
                let v = json!({
                    "kind": "clock",
                    "trigger": "pull_thread",
                    "unix_s": unix_now(),
                    "position_s": p.query_position::<gst::ClockTime>().map(|t| secs(t.nseconds() as i64)),
                    "clock_running_s": clock_s,
                    "clock": clock_facts(p),
                    "layer_clock_s": secs(ffi::presenter_time_ns()),
                    "gap_s": null,
                });
                log(&format!(
                    "recovered: the pipeline clock stands still at running time {clock_s:.1} s; frames are timed by the layer's clock; {v}"
                ));
                self.record(v);
            }
            timing::Event::CaughtUp { after_s, jump_s } => {
                log(&format!(
                    "the pipeline clock moves again after {after_s:.1} s; the layer's clock follows it ({jump_s:+.1} s); {}",
                    clock_facts(p)
                ));
                let mut w = self.watch.lock().unwrap();
                if let Some(r) = w.last_recovery.as_mut().filter(|r| r["kind"] == "clock") {
                    r["moved_again_after_s"] = json!(after_s);
                    r["layer_jump_s"] = json!(jump_s);
                }
            }
        }
        now
    }

    fn record(&self, v: Value) {
        let mut w = self.watch.lock().unwrap();
        w.recoveries += 1;
        w.last_recovery = Some(v);
    }

    /// Flush or replace the layer, and record it.
    fn recover(&mut self, p: &gst::Element, action: recovery::Action, requested: bool, last_rt: i64) {
        let layer = json!({
            "ready": ffi::presenter_ready(),
            "failed": ffi::presenter_failed(),
            "requires_flush": ffi::presenter_requires_flush(),
            "error": ffi::presenter_error(),
            "clock_s": secs(ffi::presenter_time_ns()),
        });
        let kind = match action {
            recovery::Action::Replace => {
                // Done on the main thread without blocking this one: the main thread may be stopping the video and
                // waiting for this thread to end.
                let before = ffi::presenter_replaced();
                ffi::presenter_replace();
                while ffi::presenter_replaced() == before && !self.stopping.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                "layer_replace"
            }
            _ => {
                ffi::presenter_flush();
                "layer_flush"
            }
        };
        self.clock.resync();
        let v = json!({
            "kind": kind,
            "trigger": if requested { "watchdog" } else { "pull_thread" },
            "unix_s": unix_now(),
            "position_s": p.query_position::<gst::ClockTime>().map(|t| secs(t.nseconds() as i64)),
            "running_time_s": running_now(p).map(secs),
            "last_frame_s": (last_rt >= 0).then(|| secs(last_rt)),
            "layer": layer,
            "gap_s": null,
        });
        log(&format!("recovered: the display layer stopped taking frames; {kind}; {v}"));
        self.record(v);
    }

    fn run(mut self, sink: gst_app::AppSink) {
        let mut first = true;
        let debug = std::env::var_os("PLAYER_DEBUG_FRAMES").is_some();
        let freeze = test_freeze();
        let mut wedge = TestWedge::from_env();
        let tick = || std::thread::sleep(Duration::from_millis(5));
        let counters = self.counters.clone();
        let (stopping, flush, playing) = (self.stopping.clone(), self.flush.clone(), self.playing.clone());
        let mut guard = LayerGuard::default();
        // Running time of the last frame the layer took since the last flush (-1: none), the recovery waiting for its
        // first frame, and until when late frames are skipped after one.
        let mut last_rt = -1i64;
        let mut pending: Option<Pending> = None;
        let mut catch_up: Option<Instant> = None;
        while !stopping.load(Relaxed) {
            if flush.swap(false, Relaxed) {
                ffi::presenter_flush();
                self.clock.resync();
                (last_rt, pending, catch_up, guard) = (-1, None, None, LayerGuard::default());
            }
            let Some(p) = self.pl.upgrade() else { break };
            self.sync_clock(&p);
            counters.pull.store(PULL_SAMPLE, Relaxed);
            let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
                if sink.is_eos() {
                    counters.video_eos.store(true, Relaxed);
                    std::thread::sleep(Duration::from_millis(50));
                }
                continue;
            };
            let (Some(buf), Some(seg)) = (sample.buffer(), sample.segment()) else {
                continue;
            };
            let Some(seg) = seg.downcast_ref::<gst::ClockTime>() else {
                continue;
            };
            let Some(rt) = buf.pts().and_then(|pts| seg.to_running_time(pts)) else {
                continue;
            };
            let rt = rt.nseconds() as i64;
            counters.last_pulled_rt.store(rt, Relaxed);
            counters.video_eos.store(false, Relaxed);
            let Some(pb) = pixel_buffer(buf, sample.caps(), &counters) else {
                continue;
            };
            if counters.iosurface.load(Relaxed) == 0 {
                counters.iosurface.store(if pb.has_iosurface() { 1 } else { 2 }, Relaxed);
            }
            drop(sample);

            // Hold the frame until it is within the lookahead of the frame clock. While paused or buffering the clock
            // stands still, so frames wait here instead of filling the layer's queue (the first frame goes straight to
            // the screen so a new video shows a picture at once).
            let mut late_by = None;
            counters.pull.store(PULL_CLOCK, Relaxed);
            while !stopping.load(Relaxed) && !flush.load(Relaxed) {
                match self.sync_clock(&p) {
                    None if first => break,
                    None => tick(),
                    Some(now) => {
                        if late_by.is_none() {
                            late_by = Some(now - rt);
                            if rt + 1_000_000_000 / 120 < now {
                                counters.late.fetch_add(1, Relaxed);
                            }
                        }
                        let ahead = rt - now - self.lookahead;
                        if ahead <= 0 {
                            break;
                        }
                        std::thread::sleep(Duration::from_micros(((ahead / 1000) as u64 + 500).min(20_000)));
                    }
                }
            }
            // After a recovery the decoder is behind: skip its late frames until one is on time.
            if let Some(until) = catch_up {
                if late_by.is_some_and(|l| l > CATCH_UP_LATE_NS) && Instant::now() < until {
                    if let Some(pd) = pending.as_mut() {
                        pd.skipped += 1;
                    }
                    continue;
                }
                catch_up = None;
            }
            counters.pull.store(PULL_LAYER, Relaxed);
            while !stopping.load(Relaxed) && !flush.load(Relaxed) {
                let refused = wedge.as_mut().is_some_and(|w| w.refusing(rt));
                let ready = !refused && ffi::presenter_ready();
                let requested = counters.recover.swap(false, Relaxed);
                let action = guard.check(
                    self.at(),
                    ready,
                    playing.load(Relaxed),
                    ffi::presenter_time_ns(),
                    last_rt,
                    requested,
                );
                match action {
                    recovery::Action::Wait if ready => break,
                    recovery::Action::Wait => {}
                    a => {
                        self.recover(&p, a, requested, last_rt);
                        if let Some(w) = wedge.as_mut() {
                            w.recovered(a);
                        }
                        if pending.is_none() {
                            pending = Some(Pending {
                                last_rt,
                                at: Instant::now(),
                                skipped: 0,
                            });
                        }
                        catch_up = Some(Instant::now() + CATCH_UP);
                    }
                }
                self.sync_clock(&p);
                tick();
            }
            if flush.load(Relaxed) || stopping.load(Relaxed) {
                continue; // a seek happened while this frame waited: it belongs to the old position
            }
            if freeze.is_some_and(|(a, b)| rt >= a && rt < b) {
                continue; // the test's simulated freeze: frames come from the decoder on time but are never shown
            }
            if debug {
                eprintln!(
                    "frame rt={rt} now={:?} tb={} playing={}",
                    running_now(&p),
                    ffi::presenter_time_ns(),
                    playing.load(Relaxed)
                );
            }
            if ffi::presenter_enqueue(pb.ptr(), rt) {
                if first && counters.loading_shown.swap(false, Relaxed) {
                    ffi::window_message("");
                }
                counters.enqueued.fetch_add(1, Relaxed);
                counters.last_enqueued_rt.store(rt, Relaxed);
                self.seeking.store(false, Relaxed); // the first frame after a seek is on the layer
                first = false;
                guard.took_frame();
                counters.recover.store(false, Relaxed);
                if let Some(pd) = pending.take() {
                    // The picture was frozen from the last frame before the recovery until this one is shown: at its
                    // time, or at once if it is late.
                    let gap = (pd.last_rt >= 0).then(|| secs(rt.max(ffi::presenter_time_ns()) - pd.last_rt));
                    let took = pd.at.elapsed().as_secs_f64();
                    log(&format!(
                        "recovered: frames reach the layer again; {}",
                        json!({"gap_s": gap, "first_frame_after_s": (took * 1000.0).round() / 1000.0, "skipped_late_frames": pd.skipped})
                    ));
                    let mut w = self.watch.lock().unwrap();
                    if let Some(r) = w.last_recovery.as_mut() {
                        r["gap_s"] = json!(gap);
                        r["first_frame_after_s"] = json!((took * 1000.0).round() / 1000.0);
                        r["skipped_late_frames"] = json!(pd.skipped);
                    }
                }
                last_rt = rt;
            }
            if ffi::presenter_failed() {
                stopping.store(true, Relaxed);
            }
        }
    }
}

fn secs(ns: i64) -> f64 {
    (ns as f64 / 1e6).round() / 1e3
}

/// Test only: `<PREFIX>_TEST_CLOCK_STOP=<s>` makes the pull thread read the pipeline clock as stopped at that running
/// time (the sinks are not affected), the way it stood still after a loop restart in the soak.
fn test_clock_stop() -> Option<i64> {
    let v = std::env::var(crate::brand::env_var("TEST_CLOCK_STOP")).ok()?;
    v.trim().parse::<f64>().ok().map(|s| (s * 1e9) as i64)
}

/// Test only: `<PREFIX>_TEST_CLOCK_LOST=<s>` makes the audio sink report the pipeline clock lost at that running time.
fn test_clock_lost() -> Option<i64> {
    let v = std::env::var(crate::brand::env_var("TEST_CLOCK_LOST")).ok()?;
    v.trim().parse::<f64>().ok().map(|s| (s * 1e9) as i64)
}

/// Test only: `<PREFIX>_TEST_WEDGE=<from_s>[,replace]` makes the layer refuse frames from the first frame at that running
/// time on, though it shows what it has (its queue drains), until it is flushed; with `replace`, until it is replaced.
/// The way the layer stopped taking frames in the soak.
struct TestWedge {
    from: i64,
    until_replaced: bool,
    state: u8, // 0 not yet, 1 refusing, 2 over
}

impl TestWedge {
    fn from_env() -> Option<TestWedge> {
        let v = std::env::var(crate::brand::env_var("TEST_WEDGE")).ok()?;
        let mut it = v.split(',');
        let from: f64 = it.next()?.trim().parse().ok()?;
        Some(TestWedge {
            from: (from * 1e9) as i64,
            until_replaced: it.next().is_some_and(|x| x.trim() == "replace"),
            state: 0,
        })
    }
    fn refusing(&mut self, rt: i64) -> bool {
        if self.state == 0 && rt >= self.from {
            self.state = 1;
        }
        self.state == 1
    }
    fn recovered(&mut self, a: recovery::Action) {
        if self.state == 1 && (a == recovery::Action::Replace || !self.until_replaced) {
            self.state = 2;
        }
    }
}

/// Test only: `<PREFIX>_TEST_FREEZE=<from_s>,<for_s>` makes the pull thread discard the frames whose running time falls
/// in that span (audio and position go on), the way the picture froze in the dropped-frames study.
fn test_freeze() -> Option<(i64, i64)> {
    let v = std::env::var(crate::brand::env_var("TEST_FREEZE")).ok()?;
    let (a, b) = v.split_once(',')?;
    let (a, b): (f64, f64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    Some(((a * 1e9) as i64, ((a + b) * 1e9) as i64))
}

/// What the bus thread needs to step the freeze watchdog.
struct WatchCtx {
    state: Arc<Mutex<(State, Option<String>)>>,
    playing: Arc<AtomicBool>,
    user_paused: Arc<AtomicBool>,
    buffering: Arc<AtomicBool>,
    seeking: Arc<AtomicBool>,
    counters: Arc<Counters>,
    watch: Arc<Mutex<Watch>>,
    /// Test only: the audio sink reports its clock lost at this running time (test_clock_lost), once.
    lose_clock_at: Option<i64>,
}

impl WatchCtx {
    /// Once, after audio::JUDGE_AFTER_S of playback: say in the log whether sound comes out, and why not.
    fn judge_audio(&self, p: &gst::Element) {
        let c = &self.counters;
        let sink = c.audio_sink.lock().unwrap().as_ref().and_then(|w| w.upgrade());
        let (volume, muted) = (p.property::<f64>("volume"), p.property::<bool>("mute"));
        let m = c.meter.lock().unwrap();
        let readable = m.format.as_deref().is_some_and(|f| audio::peak(f, &[]).is_some());
        let buffers = c.audio_buffers.load(Relaxed);
        let facts = json!({
            "sink": sink.as_ref().and_then(|s| s.factory()).map(|f| f.name().to_string()),
            "device": sink.as_ref().and_then(device_of), "format": m.format, "buffers": buffers,
            "level_db": m.last_peak.and_then(audio::db), "volume": volume, "muted": muted,
        });
        match audio::silence(muted, volume, sink.is_some(), buffers, readable.then_some(m.signal_seen)) {
            Some(why) => log(&format!("no sound: {why}; {facts}")),
            None => log(&format!("sound: {facts}")),
        }
    }

    fn tick(&mut self, p: &gst::Element, dog: &mut Watchdog, at: f64) {
        let c = &self.counters;
        if let Some(t) = self.lose_clock_at
            && running_now(p).is_some_and(|now| now >= t)
            && let (Some(clock), Some(sink)) = (p.clock(), c.audio_sink.lock().unwrap().as_ref().and_then(|w| w.upgrade()))
        {
            self.lose_clock_at = None;
            let _ = sink.post_message(gst::message::ClockLost::builder(&clock).src(&sink).build());
        }
        let enqueued = c.enqueued.load(Relaxed);
        let expected = self.state.lock().unwrap().0 == State::Playing
            && self.playing.load(Relaxed)
            && !self.user_paused.load(Relaxed)
            && !self.buffering.load(Relaxed)
            && !self.seeking.load(Relaxed)
            && !c.video_eos.load(Relaxed)
            && enqueued > 0;
        // The layer's own count of frames shown, while the window is on screen and its counters are fresh (a covered
        // window or a sleeping display shows nothing; a busy main thread stops the counters).
        let (on_screen, age_ms) = ffi::presenter_watch();
        let (total, dropped, _) = ffi::presenter_metrics();
        let shown = (on_screen && total >= 0 && (0..5000).contains(&age_ms)).then(|| total - dropped.max(0));
        let s = watchdog::Sample {
            at,
            expected,
            enqueued,
            shown,
            position_s: if expected {
                p.query_position::<gst::ClockTime>().map(|t| t.nseconds() as f64 / 1e9)
            } else {
                None
            },
            audio_buffers: c.audio_buffers.load(Relaxed),
            layer_clock_ns: ffi::presenter_time_ns(),
        };
        if expected {
            c.played_ms.fetch_add(500, Relaxed); // ticks are half a second apart
        }
        if c.played_ms.load(Relaxed) as f64 >= audio::JUDGE_AFTER_S * 1000.0 && !c.audio_judged.swap(true, Relaxed) {
            self.judge_audio(p);
        }
        let event = dog.step(s);
        let mut w = self.watch.lock().unwrap();
        w.current = dog.current();
        // Stalled with the pull thread waiting for the layer to take frames: ask it to recover the layer.
        if w.current.is_some() && c.pull.load(Relaxed) == PULL_LAYER {
            c.recover.store(true, Relaxed);
        }
        match event {
            watchdog::Event::None => {}
            watchdog::Event::Stalled(st) => {
                let d = self.diagnostics(p, on_screen, age_ms, w.last_qos.clone());
                log(&format!(
                    "stalled: no frame shown for {:.1} s at position {:?} s; {} {}",
                    st.for_s,
                    st.position_s,
                    json!(st),
                    d
                ));
                w.diagnostics = Some(d);
            }
            watchdog::Event::Cleared { stall, resumed } => {
                log(&format!(
                    "stall ended after {:.1} s ({}); {}",
                    stall.for_s,
                    if resumed { "frames resumed" } else { "playback stopped or paused" },
                    json!(stall)
                ));
                w.stalls += 1;
                let mut v = json!(stall);
                v["ended_unix_s"] = json!(unix_now());
                v["resumed"] = json!(resumed);
                v["diagnostics"] = w.diagnostics.take().unwrap_or(Value::Null);
                w.last = Some(v);
            }
        }
    }

    /// Facts for finding the cause, read once when a stall begins: what the pull thread waits for, the clocks, the
    /// layer, buffering, the last QoS message, and the fill level of every queue in the pipeline.
    fn diagnostics(&self, p: &gst::Element, on_screen: bool, metrics_age_ms: i64, last_qos: Option<Value>) -> Value {
        let c = &self.counters;
        let rt = |v: i64| (v >= 0).then(|| secs(v));
        let mut queues = vec![];
        if let Some(bin) = p.downcast_ref::<gst::Bin>() {
            for el in bin.iterate_recurse().into_iter().flatten() {
                let mut levels = level_props(el.upcast_ref());
                for pad in el.pads() {
                    let l = level_props(pad.upcast_ref());
                    if !l.is_empty() {
                        levels.insert(pad.name().to_string(), Value::Object(l));
                    }
                }
                if !levels.is_empty() {
                    queues.push(json!({"element": el.name().to_string(), "levels": levels}));
                }
            }
        }
        json!({
            "pipeline_state": format!("{:?}", p.current_state()).to_lowercase(),
            "pull_thread": match c.pull.load(Relaxed) {
                PULL_SAMPLE => "waiting for a frame from the decoder",
                PULL_CLOCK => "holding a frame until its time",
                _ => "waiting for the layer to take more frames",
            },
            "running_time_s": running_now(p).map(secs),
            // The raw pipeline clock: running time is clock minus base time and stops at 0 when the clock is behind.
            "clock": clock_facts(p),
            "layer_clock_s": secs(ffi::presenter_time_ns()),
            "last_pulled_frame_s": rt(c.last_pulled_rt.load(Relaxed)),
            "last_enqueued_frame_s": rt(c.last_enqueued_rt.load(Relaxed)),
            "layer_ready": ffi::presenter_ready(),
            "layer_failed": ffi::presenter_failed(),
            "layer_requires_flush": ffi::presenter_requires_flush(),
            "layer_error": ffi::presenter_error(),
            "layer_metrics_age_ms": metrics_age_ms,
            "window_on_screen": on_screen,
            "buffering_percent": (c.buffering_pct.load(Relaxed) >= 0).then(|| c.buffering_pct.load(Relaxed)),
            "last_qos": last_qos,
            "queues": queues,
        })
    }
}

/// The current-level-* properties of a queue element or a multiqueue pad (empty for anything else).
fn level_props(o: &gst::glib::Object) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    for (name, key) in [
        ("current-level-buffers", "buffers"),
        ("current-level-bytes", "bytes"),
        ("current-level-time", "time_s"),
    ] {
        let Some(spec) = o.find_property(name) else { continue };
        let v = o.property_value(name);
        let n = match spec.value_type() {
            t if t == u64::static_type() => v.get::<u64>().ok().map(|x| x as f64),
            t if t == u32::static_type() => v.get::<u32>().ok().map(|x| x as f64),
            t if t == i64::static_type() => v.get::<i64>().ok().map(|x| x as f64),
            _ => None,
        };
        if let Some(n) = n {
            m.insert(key.into(), json!(if key == "time_s" { (n / 1e6).round() / 1e3 } else { n }));
        }
    }
    m
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// One line in the player's log (`~/Library/Logs/<bundle id>/player.log`).
fn log(line: &str) {
    let line = format!("{} player[{}]: {line}\n", unix_now(), std::process::id());
    let path = crate::settings::log_dir().join("player.log");
    let _ = std::fs::create_dir_all(crate::settings::log_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
}
