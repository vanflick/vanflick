//! The playback engine: GStreamer playbin3 fetches and decodes (VideoToolbox hardware decoder, vtdechw) into an appsink
//! limited to system-memory NV12. Each frame's CVPixelBuffer is the decoder's own IOSurface-backed buffer (from
//! GstCoreVideoMeta, no copy) and goes to the presenter with its running time. Audio stays in GStreamer.
use crate::extractor::Resolved;
use crate::ffi::{self, OwnedPixelBuffer};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
}

pub struct Session {
    pipeline: gst::Element,
    state: Arc<Mutex<(State, Option<String>)>>,
    playing: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    user_paused: Arc<AtomicBool>,
    buffering: Arc<AtomicBool>,
    counters: Arc<Counters>,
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
        {
            let d = decoders.clone();
            pipeline
                .downcast_ref::<gst::Bin>()
                .unwrap()
                .connect_deep_element_added(move |_, _, el| {
                    if let Some(f) = el.factory()
                        && f.has_type(gst::ElementFactoryType::DECODER)
                        && f.has_type(gst::ElementFactoryType::MEDIA_VIDEO)
                    {
                        d.lock().unwrap().push(el.name().to_string());
                    }
                });
        }

        let state = Arc::new(Mutex::new((State::Loading, None)));
        let playing = Arc::new(AtomicBool::new(false));
        let stopping = Arc::new(AtomicBool::new(false));
        let flush = Arc::new(AtomicBool::new(false));
        let user_paused = Arc::new(AtomicBool::new(false));
        let buffering = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let mut threads = vec![];

        // Bus thread: state, errors, end of stream; the first PLAYING applies a start position.
        {
            let bus = pipeline.bus().unwrap();
            let (state, playing, stopping, pl) = (state.clone(), playing.clone(), stopping.clone(), pipeline.downgrade());
            let (user_paused, buffering) = (user_paused.clone(), buffering.clone());
            let start_s = o.start_s;
            threads.push(std::thread::spawn(move || {
                let mut started = false;
                while !stopping.load(Relaxed) {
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
                            if pct < 100 && !buffering.swap(true, Relaxed) {
                                let _ = p.set_state(gst::State::Paused);
                            } else if pct >= 100 && buffering.swap(false, Relaxed) && !user_paused.load(Relaxed) {
                                let _ = p.set_state(gst::State::Playing);
                            }
                        }
                        M::Error(e) => {
                            *state.lock().unwrap() = (State::Error, Some(e.error().to_string()));
                            playing.store(false, Relaxed);
                            ffi::presenter_set_rate(0.0);
                        }
                        M::Eos(_) => {
                            state.lock().unwrap().0 = State::Ended;
                            playing.store(false, Relaxed);
                        }
                        _ => {}
                    }
                }
            }));
        }

        // Pull thread: one frame at a time, held until it is within the lookahead of the pipeline clock.
        {
            let (pl, playing, stopping, flush, counters) = (
                pipeline.downgrade(),
                playing.clone(),
                stopping.clone(),
                flush.clone(),
                counters.clone(),
            );
            let lookahead = (o.lookahead_ms * 1_000_000) as i64;
            threads.push(std::thread::spawn(move || {
                pull_loop(sink, pl, playing, stopping, flush, counters, lookahead)
            }));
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
            counters,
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
        }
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
    let clock = p.clock()?;
    let base = p.base_time()?;
    let now = clock.time();
    Some(now.nseconds().saturating_sub(base.nseconds()) as i64)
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

/// Keep the layer's clock on the pipeline clock while playing: set it when (re)starting, then whenever it drifts past
/// 2 ms. Returns the running time now, or None when not playing.
fn sync_clock(p: &gst::Element, playing: &AtomicBool, synced: &mut bool) -> Option<i64> {
    if !playing.load(Relaxed) {
        if *synced {
            ffi::presenter_set_rate(0.0);
            *synced = false;
        }
        return None;
    }
    let now = running_now(p)?;
    if !*synced || (ffi::presenter_time_ns() - now).abs() > 2_000_000 {
        ffi::presenter_set_time(now, 1.0);
        *synced = true;
    }
    Some(now)
}

fn pull_loop(
    sink: gst_app::AppSink,
    pl: gst::glib::WeakRef<gst::Element>,
    playing: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    flush: Arc<AtomicBool>,
    counters: Arc<Counters>,
    lookahead: i64,
) {
    let mut synced = false;
    let mut first = true;
    let debug = std::env::var_os("PLAYER_DEBUG_FRAMES").is_some();
    let tick = || std::thread::sleep(Duration::from_millis(5));
    while !stopping.load(Relaxed) {
        if flush.swap(false, Relaxed) {
            ffi::presenter_flush();
            synced = false;
        }
        let Some(p) = pl.upgrade() else { break };
        sync_clock(&p, &playing, &mut synced);
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
            if sink.is_eos() {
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
        let Some(pb) = pixel_buffer(buf, sample.caps(), &counters) else {
            continue;
        };
        if counters.iosurface.load(Relaxed) == 0 {
            counters.iosurface.store(if pb.has_iosurface() { 1 } else { 2 }, Relaxed);
        }
        drop(sample);

        // Hold the frame until it is within the lookahead of the running clock. While paused or buffering the clock
        // stands still, so frames wait here instead of filling the layer's queue (the first frame goes straight to the
        // screen so a new video shows a picture at once).
        let mut late_checked = false;
        while !stopping.load(Relaxed) && !flush.load(Relaxed) {
            match sync_clock(&p, &playing, &mut synced) {
                None if first => break,
                None => tick(),
                Some(now) => {
                    if !late_checked {
                        late_checked = true;
                        if rt + 1_000_000_000 / 120 < now {
                            counters.late.fetch_add(1, Relaxed);
                        }
                    }
                    let ahead = rt - now - lookahead;
                    if ahead <= 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_micros(((ahead / 1000) as u64 + 500).min(20_000)));
                }
            }
        }
        while !stopping.load(Relaxed) && !flush.load(Relaxed) && !ffi::presenter_ready() {
            sync_clock(&p, &playing, &mut synced);
            tick();
        }
        if flush.load(Relaxed) || stopping.load(Relaxed) {
            continue; // a seek happened while this frame waited: it belongs to the old position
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
            counters.enqueued.fetch_add(1, Relaxed);
            first = false;
        }
        if ffi::presenter_failed() {
            stopping.store(true, Relaxed);
        }
    }
}
