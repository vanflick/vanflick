//! The playback engine: GStreamer playbin3 fetches and decodes (VideoToolbox hardware decoder, vtdechw) into an appsink
//! limited to system-memory NV12. Each frame's CVPixelBuffer is the decoder's own IOSurface-backed buffer (from
//! GstCoreVideoMeta, no copy) and goes to the presenter with its running time. Audio stays in GStreamer.
use crate::audio;
use crate::extractor::Resolved;
use crate::ffi::{self, OwnedPixelBuffer};
use crate::recovery::{self, LayerGuard};
use crate::ring::{self, Loaded, Span};
use crate::start;
use crate::sync;
use crate::timing::{self, FrameClock};
use crate::watchdog::{self, Watchdog};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, RwLock};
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
    outputs: Mutex<Outputs>,     // the sound following the system's default output (reroute_audio)
    sound: Mutex<Option<sync::Track>>, // what the audio sink plays, from its last segment (sync.rs)
    picture: Mutex<Option<sync::Track>>, // what the presenter gets, from its last segment
    /// The picture was sent to a place before the sound had come at all: both are sent there again when it has (`catch_up`).
    sound_owed: AtomicBool,
    follow: Mutex<Option<Follow>>, // a seek the picture has been sent and the sound has not yet
    awaited: AtomicU8,             // a seek the picture has not seen yet (AWAIT_*): frames that come now are old ones
    jump: Mutex<(Option<Instant>, Option<LastSeek>)>, // the seek under way (since when), and how the last one went
}

/// How the last seek went, for status and the tests.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct LastSeek {
    /// The place asked for.
    pub to_s: f64,
    /// Exactly there, or to the keyframe before.
    pub exact: bool,
    /// From asking until its first picture was handed to the layer, in milliseconds; None while it is under way.
    pub picture_ms: Option<f64>,
    /// Seeks of this session so far, this one included.
    pub count: u64,
}

/// A keyframe-aligned seek with sound and picture from two addresses: the picture goes first, and the sound is sent to
/// where it landed (Session::seek, `follow_picture`).
struct Follow {
    /// The picture's seek; the segment it leads to carries the same number.
    seek: gst::Seqnum,
    rate: f64,
    /// Where the sound goes if the picture never says where it landed.
    asked_s: f64,
    since: Instant,
    landed_s: Option<f64>,
}

impl Counters {
    fn sink(&self) -> Option<gst::Element> {
        self.audio_sink.lock().unwrap().as_ref().and_then(|w| w.upgrade())
    }

    /// A seek was asked for and has not reached the picture's sink: what comes out of it is from the old place. (For a
    /// second at most, should the sink never see it.)
    fn seek_on_its_way(&self) -> bool {
        let since = || self.jump.lock().unwrap().0;
        self.awaited.load(Relaxed) != 0 && since().is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    }
}

/// Changes of the system's default output during this session, and the last one.
#[derive(Default)]
struct Outputs {
    changes: u64,
    last: Option<Value>,
}

/// The seek's flush has not reached the presenter yet; it has, and its segment is next; nothing is waited for (0).
const AWAIT_FLUSH: u8 = 1;
const AWAIT_SEGMENT: u8 = 2;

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
    /// Tells this session from the ones before and after it (a refusal reported late, `player::refused`).
    id: u64,
    /// The server refused its address for good: the pipeline is closed and stays so.
    gone: Arc<AtomicBool>,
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
    /// The playback rate (speed); seeks keep it.
    rate: f64,
    /// Sound and picture come from two addresses, so a seek has to be sent to each (`seek_at`).
    apart: bool,
    /// What is loaded around the position (ring.rs).
    loaded: Arc<Loaded>,
    video_url: String,
    /// The picture's height, when the extractor said it.
    height: Option<u32>,
    /// The bin around the audio sink (vfaudio), when the sink is the app's own, so it can move to another device.
    audio_bin: Option<gst::Bin>,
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
    /// Where the sound is against the picture (sync.rs); None without both, and while not playing.
    pub sync: Option<sync::Reading>,
    pub loaded: Option<Span>,
    pub last_seek: Option<LastSeek>,
}

/// What the audio sink receives (audio.rs).
#[derive(Serialize)]
pub struct Audio {
    /// The audio sink element's factory (osxaudiosink on a Mac), once one is linked.
    pub sink: Option<String>,
    /// The output device it opened (osxaudiosink: the Core Audio device id of the system's default output).
    pub device: Option<String>,
    /// That device's name, as Sound settings shows it.
    pub device_name: Option<String>,
    /// Times the system's default output changed during this video (the sound moved to the new one each time), and the
    /// last change: from, to, name, unix_s, how it moved (moved: the sink alone; restarted: the stream at its position),
    /// open_ms (opening the new device, while the old one still played) and gap_ms (from the swap until the new device
    /// took its first buffer; for a restart, the restart).
    pub output_changes: u64,
    pub last_output_change: Option<Value>,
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
    /// Sound only: no video sink, so nothing is decoded (options.rs).
    pub audio_only: bool,
    /// playbin3's network buffer: (buffer-duration ns, buffer-size bytes); None keeps GStreamer's defaults.
    pub buffer: Option<(i64, i32)>,
    /// False: software decoders only (playbin3's force-sw-decoders).
    pub hw_decode: bool,
    /// Playback rate; scaletempo keeps the pitch when it is not 1.
    pub speed: f64,
    /// Seconds of a jump (options.rs), which say how much to keep loaded in a temporary file (ring.rs); None: no file,
    /// only what `buffer` holds in memory.
    pub jump_step: Option<u32>,
    /// A line is over the picture already ("trying again"): the first frame takes it away.
    pub line_shown: bool,
}

/// Allow or bar VideoToolbox's decoders (vtdec_hw, vtdec) for the sessions started from now on, by their rank: a decoder
/// with no rank is never picked. playbin3's force-sw-decoders flag does not bar them (measured: vtdechw was still used).
/// applemedia registers vtdec_hw only when its plugin loads in this process, so the plugin is loaded first; the original
/// ranks are kept to give them back.
fn hardware_decoders(allow: bool) {
    static ORIGINAL: Mutex<Vec<(String, gst::Rank)>> = Mutex::new(Vec::new());
    let reg = gst::Registry::get();
    if let Some(p) = reg.find_plugin("applemedia") {
        let _ = p.load();
    }
    let mut original = ORIGINAL.lock().unwrap();
    for name in ["vtdec_hw", "vtdec"] {
        let Some(f) = reg.lookup_feature(name) else { continue };
        let rank = match original.iter().find(|(n, _)| n == name) {
            Some((_, r)) => *r,
            None => {
                original.push((name.to_string(), f.rank()));
                f.rank()
            }
        };
        f.set_rank(if allow { rank } else { gst::Rank::NONE });
    }
}

/// Audio only: from a stream collection, select its audio streams alone, so no video is demuxed into a decoder.
fn select_audio_only(p: &gst::Element, collection: &gst::StreamCollection) {
    let ids: Vec<String> = collection
        .iter()
        .filter(|s| s.stream_type().contains(gst::StreamType::AUDIO))
        .filter_map(|s| s.stream_id().map(|id| id.to_string()))
        .collect();
    if !ids.is_empty() {
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        p.send_event(gst::event::SelectStreams::new(refs));
    }
}

/// playbin3's flags with these nicks set and cleared.
fn set_flags(pipeline: &gst::Element, set: &[&str], unset: &[&str]) {
    let v = pipeline.property_value("flags");
    let Some(class) = gst::glib::FlagsClass::with_type(v.type_()) else {
        return;
    };
    let Some(mut b) = class.builder_with_value(v) else { return };
    for n in set {
        b = b.set_by_nick(n);
    }
    for n in unset {
        b = b.unset_by_nick(n);
    }
    if let Some(v) = b.build() {
        pipeline.set_property_from_value("flags", &v);
    }
}

/// The audio sink as a bin of the app's own around osxaudiosink (opened on the system's default output), so the sink
/// can be swapped for one on another device while playing (`Session::reroute_audio`). None where osxaudiosink is missing
/// (playbin then picks a sink itself).
fn audio_sink_bin(device: Option<u32>) -> Option<gst::Bin> {
    let sink = osx_sink(device)?;
    let bin = gst::Bin::builder().name("vfaudio").build();
    bin.add(&sink).ok()?;
    let ghost = gst::GhostPad::with_target(&sink.static_pad("sink")?).ok()?;
    ghost.set_active(true).ok()?;
    bin.add_pad(&ghost).ok()?;
    Some(bin)
}

fn osx_sink(device: Option<u32>) -> Option<gst::Element> {
    let sink = gst::ElementFactory::make("osxaudiosink").build().ok()?;
    if let Some(d) = device {
        sink.set_property_from_str("device", &d.to_string());
    }
    Some(sink)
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
        let ring = ring_for(r, o.jump_step);
        let at_start = o.start_s > 0.0;
        let scheme = if ring.is_some() { ring::SCHEME } else { "" };
        pipeline.set_property("uri", format!("{scheme}{}", r.video_url));
        if let Some(a) = &r.audio_url {
            pipeline.set_property("suburi", format!("{scheme}{a}"));
        }
        pipeline.set_property("video-sink", &sink);
        pipeline.set_property("volume", o.volume.clamp(0.0, 1.0));
        pipeline.set_property("mute", o.mute);
        if o.audio_only {
            set_flags(&pipeline, &[], &["video", "text", "deinterlace", "soft-colorbalance"]);
        }
        hardware_decoders(o.hw_decode);
        if let Some((duration, size)) = o.buffer {
            pipeline.set_property("buffer-duration", duration);
            pipeline.set_property("buffer-size", size);
        }
        let device = ffi::default_output_device();
        let audio_bin = audio_sink_bin(device);
        ffi::output_follow(device);
        if let Some(b) = &audio_bin {
            pipeline.set_property("audio-sink", b);
        }
        let rate = if o.speed > 0.0 { o.speed } else { 1.0 };
        if rate != 1.0 {
            match gst::ElementFactory::make("scaletempo").build() {
                Ok(st) => pipeline.set_property("audio-filter", &st),
                Err(_) => log("GStreamer's scaletempo (plugin audiofx) is missing: the pitch changes with the speed"),
            }
        }
        let apart = r.audio_url.is_some() && !o.audio_only;
        // The streams hold sound, whether or not the server hands it out: "No sound track" would be wrong.
        let has_sound = r.has_sound().unwrap_or(false) || r.audio_url.is_some();
        static SESSIONS: AtomicU64 = AtomicU64::new(1);
        let id = SESSIONS.fetch_add(1, Relaxed);
        let gone = Arc::new(AtomicBool::new(false));

        let decoders = Arc::new(Mutex::new(Vec::new()));
        let counters = Arc::new(Counters::default());
        counters.last_pulled_rt.store(-1, Relaxed);
        counters.last_enqueued_rt.store(-1, Relaxed);
        counters.buffering_pct.store(-1, Relaxed);
        counters.loading_shown.store(o.line_shown, Relaxed);
        let loaded = Arc::new(Loaded::of(!r.video_url.starts_with("http")));
        {
            let d = decoders.clone();
            let c = counters.clone();
            let l = loaded.clone();
            pipeline
                .downcast_ref::<gst::Bin>()
                .unwrap()
                .connect_deep_element_added(move |_, _, el| {
                    l.added(el);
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
                        let (c, c2) = (c.clone(), c.clone());
                        pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, move |pad, info| {
                            c.audio_buffers.fetch_add(1, Relaxed);
                            measure_audio(&c, pad, info);
                            gst::PadProbeReturn::Ok
                        });
                        let c = c2;
                        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                            if let Some(gst::EventView::Segment(e)) = info.event().map(|e| e.view())
                                && let Some(seg) = e.segment().downcast_ref::<gst::ClockTime>()
                            {
                                *c.sound.lock().unwrap() = sync::Track::of(seg);
                            }
                            gst::PadProbeReturn::Ok
                        });
                    }
                });
        }

        if let Some(pad) = sink.static_pad("sink") {
            let c = counters.clone();
            pad.add_probe(gst::PadProbeType::EVENT_FLUSH, move |_, info| {
                if info.event().is_some_and(|e| e.type_() == gst::EventType::FlushStop) {
                    let _ = c.awaited.compare_exchange(AWAIT_FLUSH, AWAIT_SEGMENT, Relaxed, Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
            let c = counters.clone();
            pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::EventView::Segment(e)) = info.event().map(|e| e.view())
                    && let Some(track) = e.segment().downcast_ref::<gst::ClockTime>().and_then(sync::Track::of)
                {
                    *c.picture.lock().unwrap() = Some(track);
                    let _ = c.awaited.compare_exchange(AWAIT_SEGMENT, 0, Relaxed, Relaxed);
                    if let Some(f) = c.follow.lock().unwrap().as_mut().filter(|f| f.seek == e.seqnum()) {
                        f.landed_s = Some(track.at_s);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        // Every HTTP source gets the route to its own address from net.rs, so no proxy variable and no other resolver
        // decides (net::init made GLib's default resolver the direct one). Called on a streaming thread.
        pipeline.connect("source-setup", false, move |vals| {
            let mut src = vals.get(1)?.get::<gst::Element>().ok()?;
            let kept = src.downcast_ref::<ring::Kept>().cloned();
            if let Some(k) = &kept {
                src = k.http()?;
                src.set_property("blocksize", ring::BLOCK);
            }
            let is_text = |name: &str| src.find_property(name).is_some_and(|p| p.value_type() == String::static_type());
            if is_text("proxy") && is_text("location") {
                let location = src
                    .property_value("location")
                    .get::<Option<String>>()
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if let (Some(k), Some(size)) = (&kept, &ring)
                    && let Err(e) = k.keep(size(&location), at_start)
                {
                    log(&format!("the temporary file could not be made: {e}"));
                }
                if let Some(p) = crate::net::route(&location).proxy {
                    src.set_property("proxy", p);
                }
            }
            None
        });
        // For the error text: the streams come from one kind of host, so one route says whether a proxy was in the way.
        let stream_route = crate::net::route(&r.video_url);

        let state = Arc::new(Mutex::new((State::Loading, None)));
        let playing = Arc::new(AtomicBool::new(false));
        let stopping = Arc::new(AtomicBool::new(false));
        let flush = Arc::new(AtomicBool::new(false));
        let user_paused = Arc::new(AtomicBool::new(false));
        let buffering = Arc::new(AtomicBool::new(false));
        let deferred = o.start_s > 0.0 || rate != 1.0;
        let seeking = Arc::new(AtomicBool::new(deferred));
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
                sync: sync::Reporter::default(),
                audio_only: o.audio_only,
                told_s: None,
                told_to_s: 0.0,
                told_state: None,
                loaded: loaded.clone(),
                speed: rate,
                has_sound,
            };
            let sound_url = r.audio_url.clone();
            let gone = gone.clone();
            let flush = flush.clone();
            let start_s = o.start_s;
            let audio_only = o.audio_only;
            let mut dog = Watchdog::new(o.stall_after_s);
            threads.push(std::thread::spawn(move || {
                let mut started = false;
                // A start position or speed: the pipeline prerolls paused (1), is sought there (2), then plays (0). A
                // seek at the first PLAYING, as before, was not always taken by YouTube's streams.
                let mut prep: u8 = if deferred { 1 } else { 0 };
                // Prerolled (1), but the sound's own stream has not reached its sink yet: the seek waits for it, since it
                // could not be sent there (`seek_at`). When the wait began.
                let mut wait_sound: Option<Instant> = None;
                // Buffers the sound's sink had taken when this attempt began: a refused one (start.rs) may have left some.
                let mut taken = 0;
                // The start position, checked once playback runs (see below), and when it was asked for.
                let mut start_check: Option<(f64, Instant)> = None;
                // The first refusal of the stream before the first frame, and the retries since (start.rs).
                let mut refused: Option<(Instant, u32)> = None;
                let t0 = Instant::now();
                let mut next_watch = Duration::ZERO;
                while !stopping.load(Relaxed) {
                    w.tell_state();
                    // The watchdog reads its counters every half second, between bus messages.
                    if t0.elapsed() >= next_watch {
                        next_watch = t0.elapsed() + Duration::from_millis(500);
                        if let Some(p) = pl.upgrade() {
                            w.tick(&p, &mut dog, t0.elapsed().as_secs_f64());
                            // A start position asked for at the first PLAYING is sometimes not taken (YouTube's H.264
                            // streams: the seek went nowhere and playback began at 0, while a seek a moment later
                            // works). Once frames or sound flow, a position well short of it is sought again, once.
                            if let Some((target, at)) = start_check
                                && at.elapsed() > Duration::from_millis(1500)
                                && (w.counters.enqueued.load(Relaxed) > 0 || w.counters.audio_buffers.load(Relaxed) > 0)
                            {
                                start_check = None;
                                let pos = position_of(&p).map(|t| t.nseconds() as f64 / 1e9);
                                if pos.is_some_and(|x| x + 5.0 < target) {
                                    log(&format!(
                                        "the start position {target:.1} s was not taken (at {:.1} s); seeking again",
                                        pos.unwrap_or(0.0)
                                    ));
                                    w.seeking.store(true, Relaxed);
                                    *w.counters.follow.lock().unwrap() = None;
                                    let _ = seek_at(&p, w.counters.sink().filter(|_| apart), rate, target);
                                }
                            }
                        }
                    }
                    if let Some(since) = wait_sound
                        && (w.counters.audio_buffers.load(Relaxed) > taken || since.elapsed() > SOUND_WAIT)
                        && let Some(p) = pl.upgrade()
                    {
                        wait_sound = None;
                        prep = 2;
                        w.seeking.store(true, Relaxed);
                        if start_s > 0.0 {
                            start_check = Some((start_s, Instant::now()));
                        }
                        let there = w.counters.audio_buffers.load(Relaxed) > taken;
                        w.counters.sound_owed.store(apart && !there, Relaxed);
                        if let Err(e) = seek_at(&p, w.counters.sink().filter(|_| apart && there), rate, start_s) {
                            log(&format!(
                                "the seek to the start position {start_s:.1} s was refused ({e}); playing first"
                            ));
                            prep = 0;
                            let _ = p.set_state(gst::State::Playing);
                        }
                    }
                    follow_picture(&w.counters);
                    let owed = prep == 0 && w.counters.sound_owed.load(Relaxed);
                    if owed
                        && w.counters.audio_buffers.load(Relaxed) > taken
                        && !w.seeking.load(Relaxed)
                        && let Some(p) = pl.upgrade()
                    {
                        catch_up(&p, &w, &flush, rate);
                    }
                    let soon = wait_sound.is_some() || w.counters.follow.lock().unwrap().is_some();
                    let wait = if soon {
                        10
                    } else if owed {
                        30
                    } else {
                        100
                    };
                    let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(wait)) else {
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
                                w.loaded.started();
                                // Playing: every stream there is has reached its sink.
                                crate::player::sound_track(has_sound || w.counters.audio_sink.lock().unwrap().is_some());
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
                            } else if pct >= 100 && buffering.swap(false, Relaxed) && !user_paused.load(Relaxed) && prep == 0 {
                                let _ = p.set_state(gst::State::Playing);
                            }
                        }
                        M::AsyncDone(_) if prep == 1 && msg.src() == Some(p.upcast_ref()) => {
                            // One stream has nothing to wait for: the time is up at once.
                            let now = Instant::now();
                            wait_sound.get_or_insert(if apart {
                                now
                            } else {
                                now.checked_sub(SOUND_WAIT * 2).unwrap_or(now)
                            });
                        }
                        M::AsyncDone(_) if prep == 2 && msg.src() == Some(p.upcast_ref()) => {
                            prep = 0;
                            if !user_paused.load(Relaxed) && !buffering.load(Relaxed) {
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
                                "position_s": position_of(&p).map(|t| secs(t.nseconds() as i64)),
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
                            let refusal = start::is_refusal(err.matches(gst::ResourceError::NotAuthorized), err.message(), &debug);
                            if refusal && w.counters.enqueued.load(Relaxed) == 0 {
                                let (first, attempt) = refused.unwrap_or((Instant::now(), 0));
                                let since = first.elapsed().as_secs_f64();
                                if let Some(pause) = start::pause_before(attempt) {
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
                                        crate::player::message("Loading…");
                                    }
                                    // Going to NULL also drops the failed attempt's other messages from the bus.
                                    close(&p);
                                    let until = Instant::now() + Duration::from_secs_f64(pause);
                                    while Instant::now() < until && !stopping.load(Relaxed) {
                                        std::thread::sleep(Duration::from_millis(20));
                                    }
                                    if !stopping.load(Relaxed) {
                                        if deferred {
                                            prep = 1;
                                            wait_sound = None;
                                            taken = w.counters.audio_buffers.load(Relaxed);
                                        }
                                        let _ = p.set_state(if deferred { gst::State::Paused } else { gst::State::Playing });
                                    }
                                    continue;
                                }
                            }
                            // Refused for longer, or while playing: the player goes on with another address, or says what
                            // was refused. Nothing runs on meanwhile (the picture without its sound, for one).
                            if refusal && state.lock().unwrap().0 != State::Error {
                                let asked = msg
                                    .src()
                                    .filter(|s| s.find_property("location").is_some_and(|p| p.value_type() == String::static_type()))
                                    .and_then(|s| s.property::<Option<String>>("location"))
                                    .unwrap_or_default();
                                let part = start::refused_part(&asked, sound_url.as_deref());
                                // Until the start position is reached, the position says less than it.
                                let there = prep == 0 && !w.seeking.load(Relaxed) && w.counters.enqueued.load(Relaxed) > 0;
                                let at = there.then(|| position_of(&p)).flatten().map(|t| t.nseconds() as f64 / 1e9);
                                // A jump that did not get there: to where it was going.
                                let jump = *w.counters.jump.lock().unwrap();
                                let at = at.or_else(|| jump.0.and(jump.1).map(|l| l.to_s));
                                let text = format!("{err}; {debug}");
                                let why = crate::net::explain(&stream_route, &text).unwrap_or_else(|| err.to_string());
                                log(&format!(
                                    "the server refused the {} ({why}) after {} retries of its address",
                                    if part == crate::extractor::Part::Sound { "sound" } else { "stream" },
                                    refused.map_or(0, |(_, n)| n)
                                ));
                                gone.store(true, Relaxed);
                                close(&p);
                                playing.store(false, Relaxed);
                                ffi::presenter_set_rate(0.0);
                                {
                                    let mut st = state.lock().unwrap();
                                    if st.0 != State::Paused {
                                        st.0 = State::Loading;
                                    }
                                }
                                crate::player::refused(id, part, at, why);
                                break;
                            }
                            // Keep the first error: once one element fails, the next ones fail because of it (a refused
                            // request is followed by "Stream doesn't contain enough data" from the type finder).
                            let mut st = state.lock().unwrap();
                            if st.0 != State::Error {
                                log(&format!(
                                    "playback failed: {err} (from {src}; {debug}){}",
                                    refused.map_or(String::new(), |(_, n)| format!(" after {n} retries"))
                                ));
                                let text = crate::net::explain(&stream_route, &format!("{err}; {debug}"))
                                    .map_or_else(|| err.to_string(), |m| format!("the stream could not be fetched: {m}"));
                                *st = (State::Error, Some(text));
                                // The window would otherwise stay black with nothing said.
                                crate::player::failed();
                            }
                            drop(st);
                            playing.store(false, Relaxed);
                            ffi::presenter_set_rate(0.0);
                        }
                        M::StreamCollection(sc) if audio_only => select_audio_only(&p, &sc.stream_collection()),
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
            id,
            gone,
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
            rate,
            apart,
            loaded,
            video_url: r.video_url.clone(),
            height: r.height,
            audio_bin,
        };
        // On failure the session is dropped here, which releases the presenter and the pipeline again.
        session
            .pipeline
            .set_state(if deferred { gst::State::Paused } else { gst::State::Playing })
            .map_err(|e| format!("could not start playback: {e}"))?;
        Ok(session)
    }

    pub fn pause(&self) -> Result<(), String> {
        self.user_paused.store(true, Relaxed);
        if self.gone.load(Relaxed) {
            return Ok(()); // the session that goes on starts paused (player::refused)
        }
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
        if self.gone.load(Relaxed) {
            return match self.state() {
                State::Error => Err("YouTube refused this video; play it again".into()),
                _ => Ok(()),
            };
        }
        if self.buffering.load(Relaxed) {
            return Ok(()); // resumes by itself when the queue is full again
        }
        self.pipeline.set_state(gst::State::Playing).map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_user_paused(&self) -> bool {
        self.user_paused.load(Relaxed)
    }

    /// The video cannot go on: what `status` says from now on.
    pub fn fail(&self, why: String) {
        *self.state.lock().unwrap() = (State::Error, Some(why));
    }

    /// The recoveries of this video so far, for the session that goes on with it.
    pub fn recoveries(&self) -> u64 {
        self.watch.lock().unwrap().recoveries
    }

    /// Go on counting from `before`, with one more: another address after a refusal.
    pub fn note_recovery(&self, before: u64, v: Value) {
        let mut w = self.watch.lock().unwrap();
        w.recoveries += before + 1;
        w.last_recovery = Some(v);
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

    /// Seek to `pos_s`: exactly there, or for a large picture to the keyframe before, which is shown much sooner
    /// (docs/jumps.md). What is loaded already (ring.rs) is used as it is.
    pub fn seek(&self, pos_s: f64) -> Result<f64, String> {
        let dur = self.duration();
        let mut target = pos_s.max(0.0);
        if let Some(d) = dur {
            target = target.min((d - crate::jump::END_S).max(0.0));
        }
        // The sound's own stream can be sent there only once it has reached its sink (`seek_at`).
        let t0 = Instant::now();
        while self.apart && self.counters.audio_buffers.load(Relaxed) == 0 && t0.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut exact = crate::jump::exact(self.height, target - self.position().unwrap_or(0.0));
        let to_s = target;
        let owed = self.apart && self.counters.audio_buffers.load(Relaxed) == 0;
        let keyframe = (!exact).then(|| self.loaded.keyframe(&self.video_url, target)).flatten();
        let was_exact = exact;
        if let Some(k) = keyframe {
            (target, exact) = (k, true); // both streams to the keyframe's own place
        }
        {
            let mut j = self.counters.jump.lock().unwrap();
            let count = j.1.map_or(0, |l| l.count) + 1;
            let now = LastSeek {
                to_s,
                exact: was_exact,
                picture_ms: None,
                count,
            };
            *j = (Some(Instant::now()), Some(now));
        }
        // In this order: a frame taken from now on counts as an old one until the seek has reached the sink.
        self.counters.awaited.store(AWAIT_FLUSH, Relaxed);
        self.flush.store(true, Relaxed);
        self.seeking.store(true, Relaxed);
        let how = if exact {
            gst::SeekFlags::ACCURATE
        } else {
            gst::SeekFlags::KEY_UNIT
        };
        let seek = seek_event(self.rate, target, how);
        *self.counters.follow.lock().unwrap() = (self.apart && !exact && !owed).then(|| Follow {
            seek: seek.seqnum(),
            rate: self.rate,
            asked_s: target,
            since: Instant::now(),
            landed_s: None,
        });
        let sent = self.pipeline.send_event(seek);
        if sent
            && exact
            && let Some(sink) = self.counters.sink().filter(|_| self.apart && !owed)
        {
            seek_sound(&sink, self.rate, target);
        }
        if sent && self.apart {
            self.counters.sound_owed.store(owed, Relaxed);
        }
        if !sent {
            self.counters.awaited.store(0, Relaxed);
            *self.counters.follow.lock().unwrap() = None;
            self.seeking.store(false, Relaxed);
            *self.counters.jump.lock().unwrap() = (None, None);
            return Err("seek failed".into());
        }
        let mut st = self.state.lock().unwrap();
        if st.0 == State::Ended {
            st.0 = State::Paused;
        }
        Ok(target)
    }

    /// A seek has not shown its first picture yet.
    pub fn is_seeking(&self) -> bool {
        // A picture that never comes (sound only, a stream that ends there) is not waited for.
        let since = self.counters.jump.lock().unwrap().0;
        self.seeking.load(Relaxed) && since.is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }

    /// The part of the video around the position that needs no request to jump to. A local file is all there.
    pub fn loaded(&self) -> Option<Span> {
        let (at, whole) = (self.position()?, self.duration()?);
        self.loaded.span(at, whole)
    }

    pub fn position(&self) -> Option<f64> {
        position_of(&self.pipeline).map(|t| t.nseconds() as f64 / 1e9)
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
            // Not during a seek: the two arrive one after the other.
            sync: (self.playing.load(Relaxed) && !self.seeking.load(Relaxed) && c.follow.lock().unwrap().is_none())
                .then(|| sync_reading(&self.pipeline, &self.counters))
                .flatten(),
            loaded: self.loaded(),
            last_seek: self.counters.jump.lock().unwrap().1,
        }
    }

    /// Move the sound to `device` (the new system default output) while playing: the audio sink alone is swapped for
    /// one on the new device, between two buffers, and the pipeline picks the new sink's clock (the ClockLost path).
    /// Err when that cannot be done now (no sink of the app's own, paused, or the sink does not let go within a second):
    /// the caller then restarts the stream at its position instead.
    pub fn reroute_audio(&self, device: u32) -> Result<Value, String> {
        let bin = self.audio_bin.clone().ok_or("the audio sink is not the app's own")?;
        if !self.playing.load(Relaxed) || self.user_paused.load(Relaxed) || self.buffering.load(Relaxed) {
            return Err("not playing".into());
        }
        let ghost = bin
            .static_pad("sink")
            .and_then(|p| p.downcast::<gst::GhostPad>().ok())
            .ok_or("no sink pad")?;
        let internal = ghost.internal().ok_or("no internal pad")?;
        let from = self
            .counters
            .audio_sink
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|w| w.upgrade())
            .as_ref()
            .and_then(device_of);
        let t0 = Instant::now();
        let before = self.counters.audio_buffers.load(Relaxed);
        // The new sink opens its device before the swap, and the old one closes after it, so the gap is only the swap.
        let new = osx_sink(Some(device)).ok_or("osxaudiosink is missing")?;
        // It joins without a preroll. A sink that prerolls takes the whole playing pipeline to PAUSED and back by itself,
        // and that way the pipeline does not note how far it had come: it then took the new sink's clock with the running
        // time of the last real pause, so sound and picture stood still for as long as had been played since.
        new.set_property("async", false);
        new.set_state(gst::State::Ready)
            .map_err(|e| format!("the new output did not open: {e}"))?;
        let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (tx, rx) = std::sync::mpsc::channel::<Result<(gst::Element, Instant), String>>();
        let probe = {
            let (bin, ghost, new) = (bin.clone(), ghost.clone(), new.clone());
            let tx = std::sync::Mutex::new(Some(tx));
            internal.add_probe(gst::PadProbeType::IDLE, move |_, _| {
                let res = (|| {
                    let old = bin.iterate_sinks().into_iter().flatten().next().ok_or("no sink in the bin")?;
                    let at = Instant::now();
                    bin.remove(&old).map_err(|e| e.to_string())?;
                    bin.add(&new).map_err(|e| e.to_string())?;
                    ghost.set_target(new.static_pad("sink").as_ref()).map_err(|e| e.to_string())?;
                    new.sync_state_with_parent().map_err(|e| e.to_string())?;
                    new.set_property("async", true); // for every later pause, as any sink
                    Ok((old, at))
                })();
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(res);
                }
                gst::PadProbeReturn::Remove
            })
        };
        let res = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(r) => r,
            Err(_) => {
                if let Some(id) = probe {
                    internal.remove_probe(id);
                }
                Err("the audio sink did not let go within a second".into())
            }
        };
        let (old, swapped) = match res {
            Ok(r) => r,
            Err(e) => {
                let _ = new.set_state(gst::State::Null);
                return Err(e);
            }
        };
        let (pl, paused, waiting) = (self.pipeline.downgrade(), self.user_paused.clone(), self.buffering.clone());
        std::thread::spawn(move || retire(old, pl, paused, waiting));
        ffi::output_follow(Some(device)); // the picture waits for the new device's delay from here on
        let v = json!({
            "from": from, "to": device.to_string(), "name": ffi::audio_device_name(device), "unix_s": unix_now(),
            "how": "moved", "open_ms": (open_ms * 10.0).round() / 10.0, "gap_ms": null,
        });
        {
            let mut o = self.counters.outputs.lock().unwrap();
            o.changes += 1;
            o.last = Some(v.clone());
        }
        // The gap: from the swap until the new device takes its first buffer (the old one played while the new opened).
        let c = self.counters.clone();
        std::thread::spawn(move || {
            while swapped.elapsed() < Duration::from_secs(5) {
                if c.audio_buffers.load(Relaxed) > before + 1 {
                    let ms = (swapped.elapsed().as_secs_f64() * 10000.0).round() / 10.0;
                    let mut o = c.outputs.lock().unwrap();
                    if let Some(l) = o.last.as_mut() {
                        l["gap_ms"] = json!(ms);
                        log(&format!("sound: moved to the new default output; {l}"));
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            log("sound: moved to the new default output, but it took no sound within 5 s");
        });
        Ok(v)
    }

    /// Record a change of output that was followed by restarting the stream (reroute_audio could not swap the sink).
    pub fn note_output_restart(&self, from: Option<String>, device: u32, ms: f64) {
        let v = json!({"from": from, "to": device.to_string(), "name": ffi::audio_device_name(device), "unix_s": unix_now(),
            "how": "restarted", "open_ms": null, "gap_ms": (ms * 10.0).round() / 10.0});
        log(&format!("sound: restarted the stream on the new default output; {v}"));
        let mut o = self.counters.outputs.lock().unwrap();
        o.changes += 1;
        o.last = Some(v);
    }

    /// The device the audio sink has open now (Core Audio id), when it says.
    pub fn audio_device(&self) -> Option<String> {
        self.counters
            .audio_sink
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|w| w.upgrade())
            .as_ref()
            .and_then(device_of)
    }

    /// The output changes so far (count and last), to carry over to the session that replaces this one.
    pub fn outputs(&self) -> (u64, Option<Value>) {
        let o = self.counters.outputs.lock().unwrap();
        (o.changes, o.last.clone())
    }

    pub fn add_outputs(&self, (changes, last): (u64, Option<Value>)) {
        let mut o = self.counters.outputs.lock().unwrap();
        o.changes += changes;
        if o.last.is_none() {
            o.last = last;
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
        let device = sink.as_ref().and_then(device_of);
        let outputs = c.outputs.lock().unwrap();
        Audio {
            sink: sink.as_ref().and_then(|s| s.factory()).map(|f| f.name().to_string()),
            device_name: device
                .as_deref()
                .and_then(|d| d.parse::<u32>().ok())
                .and_then(ffi::audio_device_name),
            device,
            output_changes: outputs.changes,
            last_output_change: outputs.last.clone(),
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

/// How long a pipeline may keep the clock of a sink that has left it before it is paused and played to take another.
const CLOCK_WAIT: Duration = Duration::from_millis(500);

/// Close an audio sink that another has replaced, once nothing times itself by its clock any more.
///
/// The pipeline's clock is the audio sink's own, and it stays the old one's for a moment after the swap: the new sink
/// waits on it for its first sample, and the picture is timed by it. Closing the old sink then frees what that clock
/// reads (see `CLOCK`): the player crashed on overwritten memory, or the clock stood still and with it sound and picture.
/// So the old sink stays open, playing silence, until the pipeline has another clock and the last holder of the old one
/// has let go. The pipeline changes its clock when it hears that the sink left (ClockLost, on the bus thread); when it
/// has not, it is paused and played here.
fn retire(old: gst::Element, pl: gst::glib::WeakRef<gst::Element>, paused: Arc<AtomicBool>, buffering: Arc<AtomicBool>) {
    if let Some(clock) = old.provide_clock() {
        let started = Instant::now();
        let mut since = started;
        // The sink's own reference and this one.
        while clock.ref_count() > 2 {
            if since.elapsed() > CLOCK_WAIT
                && let Some(p) = pl.upgrade()
                && p.clock().as_ref() == Some(&clock)
                && !paused.load(Relaxed)
                && !buffering.load(Relaxed)
            {
                log("sound: the pipeline still ran on the old output's clock; selecting the new one's");
                let _ = p.set_state(gst::State::Paused);
                let _ = p.set_state(gst::State::Playing);
                if paused.load(Relaxed) || buffering.load(Relaxed) {
                    let _ = p.set_state(gst::State::Paused); // asked for meanwhile
                }
                since = Instant::now();
            }
            // Some 20 ms while playing; when paused right after the move, until playback goes on.
            let held = started.elapsed() > Duration::from_secs(2);
            std::thread::sleep(Duration::from_millis(if held { 250 } else { 10 }));
        }
        // GStreamer's sinks look at their clock for a moment without holding it.
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = old.set_state(gst::State::Null); // closes the old device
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
        close(&self.pipeline);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        ffi::presenter_release();
    }
}

/// How much to keep of an address of this video (ring.rs); None without a ring: a file, an address that is not
/// YouTube's (it may not take requests for a part), or no disk space.
fn ring_for(r: &Resolved, step: Option<u32>) -> Option<impl Fn(&str) -> ring::Size + Send + Sync + use<>> {
    let step = step.filter(|_| r.video_url.starts_with("http") && !r.formats.is_empty())?;
    let picture = ring::size(step, r.kbps(&r.video_format));
    let sound = r.audio_format.as_ref().map(|f| ring::size(step, r.kbps(f).or(Some(160.0))));
    let sound = r.audio_url.clone().zip(sound);
    let part = |url: &str| r.formats.iter().find(|f| f.url == url).and_then(|f| f.part).unwrap_or(0);
    let picture = ring::Size {
        part: part(&r.video_url),
        ..picture
    };
    let sound = sound.map(|(u, s)| (u.clone(), ring::Size { part: part(&u), ..s }));
    let all = |s: ring::Size| s.ahead + s.behind;
    if let Err(e) = ring::possible(all(picture) + sound.as_ref().map_or(0, |(_, s)| all(*s))) {
        log(&format!("nothing is kept loaded beyond the usual 5 s: {e}"));
        return None;
    }
    ring::register();
    Some(move |url: &str| match &sound {
        Some((u, s)) if u == url => *s,
        _ => picture,
    })
}

/// How long a start position or speed waits for the sound's own stream to reach its sink, before going on without it.
const SOUND_WAIT: Duration = Duration::from_secs(5);

fn seek_event(rate: f64, pos_s: f64, how: gst::SeekFlags) -> gst::Event {
    gst::event::Seek::new(
        rate,
        gst::SeekFlags::FLUSH | how,
        gst::SeekType::Set,
        gst::ClockTime::from_nseconds((pos_s.max(0.0) * 1e9).round() as u64),
        gst::SeekType::None,
        gst::ClockTime::NONE,
    )
}

/// An accurate flushing seek to `pos_s` at `rate`: the start position, so a restart for a new option goes on where it was
/// instead of at the keyframe before. (A longer jump in a 4K video goes to a keyframe, which is much faster:
/// Session::seek.)
///
/// `sound`: the audio sink, when the sound comes from an address of its own (as YouTube serves it). GStreamer's playsink
/// sends a seek to the video sink only, and from there it reaches the picture's source alone: the sound went on where it
/// was, at the old speed (gstreamer issue 2459, docs/sync.md). So the sound's stream gets the same seek from its own sink.
fn seek_at(p: &gst::Element, sound: Option<gst::Element>, rate: f64, pos_s: f64) -> Result<(), &'static str> {
    if !p.send_event(seek_event(rate, pos_s, gst::SeekFlags::ACCURATE)) {
        return Err("the pipeline did not take it");
    }
    if let Some(sink) = sound {
        seek_sound(&sink, rate, pos_s);
    }
    Ok(())
}

/// Send the sound's own stream to `pos_s`.
fn seek_sound(sink: &gst::Element, rate: f64, pos_s: f64) {
    if !sink.send_event(seek_event(rate, pos_s, gst::SeekFlags::ACCURATE)) {
        log(&format!(
            "the sound's stream refused the seek to {pos_s:.1} s; it is no longer in step with the picture"
        ));
    }
}

/// The second half of a keyframe-aligned seek (Session::seek): once the picture says where it landed, which can be some
/// seconds before the place asked for, the sound goes to that place.
fn follow_picture(c: &Counters) {
    let mut follow = c.follow.lock().unwrap();
    let Some(to) = follow
        .as_ref()
        .and_then(|f| f.landed_s.or_else(|| (f.since.elapsed() > SOUND_WAIT).then_some(f.asked_s)))
    else {
        return;
    };
    let rate = follow.take().map_or(1.0, |f| f.rate);
    drop(follow); // the seek flushes the sound's stream, and a new seek may be asked for meanwhile
    if let Some(sink) = c.sink() {
        seek_sound(&sink, rate, to);
    }
}

/// The sound has come, from the beginning, while the picture is elsewhere: both go to where the picture is.
fn catch_up(p: &gst::Element, w: &WatchCtx, flush: &AtomicBool, rate: f64) {
    let Some(at_s) = position_of(p).map(|t| t.nseconds() as f64 / 1e9) else {
        return;
    };
    let c = &w.counters;
    c.sound_owed.store(false, Relaxed);
    log(&format!("the sound came late; it goes on with the picture at {at_s:.1} s"));
    c.jump.lock().unwrap().0 = Some(Instant::now());
    c.awaited.store(AWAIT_FLUSH, Relaxed); // as in Session::seek
    flush.store(true, Relaxed);
    w.seeking.store(true, Relaxed);
    if let Err(e) = seek_at(p, c.sink(), rate, at_s) {
        log(&format!("the sound stays apart from the picture: {e}"));
        c.awaited.store(0, Relaxed);
        w.seeking.store(false, Relaxed);
        c.jump.lock().unwrap().0 = None;
    }
}

/// Where the sound is against the picture now (sync.rs).
fn sync_reading(p: &gst::Element, c: &Counters) -> Option<sync::Reading> {
    let (sound, picture) = ((*c.sound.lock().unwrap())?, (*c.picture.lock().unwrap())?);
    let running = raw_running(p)?;
    let layer = ffi::presenter_time_ns();
    let s = |ns: i64| ns as f64 / 1e9;
    let clock = p.clock()?.name().to_string();
    // Before the running time has passed the device's delay the layer stands at 0, waiting: nothing to compare yet.
    (running > ffi::output_delay_ns()).then(|| sync::read(sound, picture, s(running), s(layer), s(ffi::output_delay_ns()), &clock))
}

/// Held for reading by whoever reads the pipeline's clock, for writing while a pipeline closes (`close`). The clock is
/// the audio sink's, and reading it looks into the sink's ring buffer with no lock and no reference
/// (`gst_audio_base_sink_get_time`), which the sink frees on its way to NULL: a reading at that moment uses freed memory
/// (docs/sync.md). A position is a reading too.
static CLOCK: RwLock<()> = RwLock::new(());

/// Close a pipeline while nobody reads its clock.
fn close(p: &gst::Element) {
    let _closed = CLOCK.write().unwrap();
    let _ = p.set_state(gst::State::Null);
}

fn position_of(p: &gst::Element) -> Option<gst::ClockTime> {
    let _open = CLOCK.read().unwrap();
    p.query_position::<gst::ClockTime>()
}

fn running_now(p: &gst::Element) -> Option<i64> {
    raw_running(p).map(|r| r.max(0))
}

/// The pipeline clock minus its base time in ns: negative while the clock is behind its base time.
fn raw_running(p: &gst::Element) -> Option<i64> {
    let _open = CLOCK.read().unwrap();
    let clock = p.clock()?;
    let base = p.base_time()?;
    Some(clock.time().nseconds() as i64 - base.nseconds() as i64)
}

/// The raw pipeline clock, for the record: its name, time and the pipeline's base time.
fn clock_facts(p: &gst::Element) -> Value {
    let _open = CLOCK.read().unwrap();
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
        // The picture waits for as long as the output device takes to make a sample heard: the pipeline's clock is the
        // audio sink's, which counts a sample as played when it is handed to the device (presenter.m).
        let raw = raw_running(p).map(|r| self.stop_at.map_or(r, |s| r.min(s)) - ffi::output_delay_ns());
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
                    "position_s": position_of(p).map(|t| secs(t.nseconds() as i64)),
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
            "position_s": position_of(p).map(|t| secs(t.nseconds() as i64)),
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
        // The next frame goes straight to the screen when nothing plays: the first of all, and the first after a seek.
        let mut show_one = true;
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
                show_one = true;
                (last_rt, pending, catch_up, guard) = (-1, None, None, LayerGuard::default());
            }
            let Some(p) = self.pl.upgrade() else { break };
            self.sync_clock(&p);
            counters.pull.store(PULL_SAMPLE, Relaxed);
            // Paused, the sink has one frame, which it hands out only when asked for that; it comes again on playing. Asking
            // for a sample throws that frame away, so that is asked only while playing (and for the very first frame).
            let pulled = if first || playing.load(Relaxed) {
                sink.try_pull_sample(gst::ClockTime::from_mseconds(100))
            } else if show_one {
                sink.try_pull_preroll(gst::ClockTime::from_mseconds(50))
            } else {
                std::thread::sleep(Duration::from_millis(20));
                None
            };
            let Some(sample) = pulled else {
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
            // A frame that was on its way when a seek began.
            if counters.seek_on_its_way() {
                continue;
            }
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
            // stands still, so frames wait here instead of filling the layer's queue (one frame goes straight to the
            // screen, so a new video, and a jump while paused, shows its picture at once).
            let mut late_by = None;
            counters.pull.store(PULL_CLOCK, Relaxed);
            while !stopping.load(Relaxed) && !flush.load(Relaxed) {
                match self.sync_clock(&p) {
                    None if show_one => {
                        if !first {
                            ffi::presenter_set_time(rt, 0.0); // the layer shows it although time stands still
                        }
                        break;
                    }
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
                    crate::player::message("");
                }
                counters.enqueued.fetch_add(1, Relaxed);
                counters.last_enqueued_rt.store(rt, Relaxed);
                if !counters.seek_on_its_way() && self.seeking.swap(false, Relaxed) {
                    // The first frame after a seek is on the layer.
                    let (since, last) = &mut *counters.jump.lock().unwrap();
                    if let (Some(t), Some(l)) = (since.take(), last) {
                        l.picture_ms = Some((t.elapsed().as_secs_f64() * 1e4).round() / 10.0);
                    }
                }
                first = false;
                show_one = false;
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
    sync: sync::Reporter,
    audio_only: bool,
    /// The position the app was last told (player.rs `at`).
    told_s: Option<f64>,
    /// And how far the loaded part went then, and the state (player.rs `state_is`).
    told_to_s: f64,
    told_state: Option<State>,
    loaded: Arc<Loaded>,
    speed: f64,
    /// The video has sound, as far as its streams say.
    has_sound: bool,
}

impl WatchCtx {
    /// Tell the app when the state changed, for the bar over the picture.
    fn tell_state(&mut self) {
        let now = self.state.lock().unwrap().0;
        if self.told_state != Some(now) {
            self.told_state = Some(now);
            crate::player::state_is(now, self.speed);
        }
    }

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
        // Where the video is, for the app to go on from should this process die. Not before a start position or a seek
        // has been reached, when the position says something else.
        let there = match self.audio_only {
            true => c.audio_buffers.load(Relaxed) > 0 && self.playing.load(Relaxed),
            false => enqueued > 0 && !self.seeking.load(Relaxed),
        };
        let position_s = there.then(|| position_of(p)).flatten().map(|t| t.nseconds() as f64 / 1e9);
        if let Some(at_s) = position_s {
            let length_s = p.query_duration::<gst::ClockTime>().map(|t| t.nseconds() as f64 / 1e9);
            let span = length_s.and_then(|l| self.loaded.span(at_s, l)).map(|s| (s.from_s, s.to_s));
            let to_s = span.map_or(0.0, |s| s.1);
            if self.told_s.is_none_or(|t| (t - at_s).abs() >= 1.0) || (to_s - self.told_to_s).abs() >= 2.0 {
                (self.told_s, self.told_to_s) = (Some(at_s), to_s);
                crate::player::at_in(at_s, length_s, span);
            }
        }
        let s = watchdog::Sample {
            at,
            expected,
            enqueued,
            shown,
            position_s: position_s.filter(|_| expected),
            audio_buffers: c.audio_buffers.load(Relaxed),
            layer_clock_ns: ffi::presenter_time_ns(),
        };
        if expected {
            c.played_ms.fetch_add(500, Relaxed); // ticks are half a second apart
        }
        if c.played_ms.load(Relaxed) as f64 >= audio::JUDGE_AFTER_S * 1000.0 && !c.audio_judged.swap(true, Relaxed) {
            self.judge_audio(p);
            crate::player::sound_track(self.has_sound || c.audio_sink.lock().unwrap().is_some());
        }
        if expected
            && c.follow.lock().unwrap().is_none()
            && let Some(r) = sync_reading(p, c)
            && self.sync.step(at, &r)
        {
            log(&format!(
                "sync: the sound is {:+.0} ms from the picture; {}",
                r.sound_late_ms,
                json!(r)
            ));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A short raw clip from GStreamer's own test sources: `chain` ends in what the muxer takes.
    fn clip(dir: &std::path::Path, name: &str, chain: &str) -> String {
        let path = dir.join(name);
        let p = gst::parse::launch(&format!("{chain} ! matroskamux ! filesink location=\"{}\"", path.display())).unwrap();
        p.set_state(gst::State::Playing).unwrap();
        let end = p
            .bus()
            .unwrap()
            .timed_pop_filtered(gst::ClockTime::from_seconds(20), &[gst::MessageType::Eos, gst::MessageType::Error]);
        p.set_state(gst::State::Null).unwrap();
        assert_eq!(end.map(|m| m.type_()), Some(gst::MessageType::Eos), "{name} was not made");
        format!("file://{}", path.display())
    }

    /// What a sink plays, from the segments that reach it.
    fn watch(sink: &gst::Element) -> Arc<Mutex<Option<sync::Track>>> {
        let t = Arc::new(Mutex::new(None));
        let out = t.clone();
        sink.static_pad("sink")
            .unwrap()
            .add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::EventView::Segment(e)) = info.event().map(|e| e.view())
                    && let Some(seg) = e.segment().downcast_ref::<gst::ClockTime>()
                {
                    *t.lock().unwrap() = sync::Track::of(seg);
                }
                gst::PadProbeReturn::Ok
            });
        out
    }

    /// Sound and picture from two addresses, as YouTube serves them: a seek and a speed must reach both. Sent to the
    /// pipeline alone (the old code), they reached the picture only: the sound went on from 0 at speed 1.
    #[test]
    fn a_seek_reaches_the_sounds_own_stream_too() {
        gst::init().unwrap();
        let dir = std::env::temp_dir().join(format!("seek-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = clip(
            &dir,
            "v.mkv",
            "videotestsrc num-buffers=100 ! video/x-raw,format=I420,width=64,height=36,framerate=10/1",
        );
        let audio = clip(
            &dir,
            "a.mkv",
            "audiotestsrc num-buffers=100 samplesperbuffer=800 ! audio/x-raw,format=S16LE,rate=8000,channels=1",
        );
        let sink = || gst::ElementFactory::make("fakesink").property("sync", true).build().unwrap();
        let (vs, a_s) = (sink(), sink());
        let (picture, sound) = (watch(&vs), watch(&a_s));
        let p = gst::ElementFactory::make("playbin3").build().unwrap();
        p.set_property("uri", &video);
        p.set_property("suburi", &audio);
        p.set_property("video-sink", &vs);
        p.set_property("audio-sink", &a_s);
        p.set_state(gst::State::Paused).unwrap();
        let settle = |what: &dyn Fn() -> bool| {
            let t0 = Instant::now();
            while !what() && t0.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        settle(&|| sound.lock().unwrap().is_some() && picture.lock().unwrap().is_some());
        seek_at(&p, Some(a_s.clone()), 1.25, 5.3).unwrap();
        let there = |t: &Arc<Mutex<Option<sync::Track>>>| t.lock().unwrap().is_some_and(|t| (t.at_s - 5.3).abs() < 0.001 && t.rate == 1.25);
        settle(&|| there(&sound) && there(&picture));
        let (s, v) = (*sound.lock().unwrap(), *picture.lock().unwrap());
        p.set_state(gst::State::Null).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(there(&picture), "picture {v:?}");
        assert!(there(&sound), "sound {s:?}");
    }
}
