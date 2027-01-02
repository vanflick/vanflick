//! What is loaded around the position: a bounded temporary file per address, so a jump inside it needs no new request.
//!
//! Without it GStreamer keeps 5 s ahead and nothing behind, and every seek asks the server again. `Kept` is a source for
//! playbin3 (addresses that begin with `kept+`): GStreamer's HTTP source, and behind it `Ring`, which writes the bytes to
//! a file as they come, in a ring of a fixed size, and hands the demuxer what it asks for. One request goes on loading
//! until `ahead` is there, then at the pace of playback, as before. YouTube sends what is asked for in one piece at twice
//! the pace of playback, and a part of up to 10 MB at the speed of the line, so there one request is for such a part and
//! the next one follows by itself (`part`). In memory the same would cost tens of MB (docs/jumps.md). The file has no name from the start, so nothing is left behind, whatever ends the player.
//!
//! GStreamer's own `queue2` has such a ring, but it forgets to give up what it overwrites in the stretch it is writing
//! (gstreamer issue 208): a jump back further than the ring is long then played garbage.
//!
//! Two habits of GStreamer's would cost requests. The type finder looks at the middle and the end of a file: it gets
//! zeros, which match nothing. And the MP4 demuxer reads the header of the next fragment before it plays this one: that
//! read waits for it to load. The MP4 demuxer also gets its seek index here (mp4index.rs).
use crate::mp4index;
use gst::glib;
use gst::prelude::*;
use gst::subclass::prelude::*;
use gstreamer as gst;
use std::fs::File;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MB: f64 = 1_048_576.0;
/// Bytes a second when the extractor does not say: 1080p at 60 frames a second.
const USUAL_RATE: f64 = 700_000.0;
/// A jump to a place this soon to be loaded (seconds, at the speed so far) waits for it: a new request takes longer.
const SOON_S: f64 = 0.25;
/// A read that only goes on from the last ones waits for a place this far ahead; further, it is a jump too.
const NEXT: u64 = 24 << 20;
/// The type finder gets what it reads of the front; further on it gets zeros.
const FRONT: u64 = 1 << 20;
/// How far ahead to load while the video is still to be sent to its start position: all of it is given up then.
const BEFORE_START: u64 = 1 << 20;
/// Bytes the source reads at a time: each block is a write to the file.
pub const BLOCK: u32 = 65_536;
/// The longest anybody waits for the first answer to say how long the stream is.
const ANSWER: Duration = Duration::from_secs(20);
/// Free disk space the files leave alone.
const KEEP_FREE: u64 = 2 << 30;
/// What an address begins with to be played through here.
pub const SCHEME: &str = "kept+";

/// How much to keep loaded, in bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub ahead: u64,
    pub behind: u64,
    /// The most one request asks for (0: everything there is).
    pub part: u64,
}

/// Seconds to have loaded ahead and to keep behind, for a jump step of `step` seconds: a few presses' worth, at least a
/// minute and half a minute, at most five minutes and two.
pub fn seconds(step: u32) -> (f64, f64) {
    let three = f64::from(step) * 3.0;
    (three.clamp(60.0, 300.0), three.clamp(30.0, 120.0))
}

/// The ring for a stream of `kbps` (the extractor's bit rate).
pub fn size(step: u32, kbps: Option<f64>) -> Size {
    let rate = kbps.filter(|k| *k > 0.0).map_or(USUAL_RATE, |k| k * 125.0) * 1.2; // some scenes take more
    let (ahead, behind) = seconds(step);
    Size {
        ahead: (rate * ahead).clamp(2.0 * MB, 128.0 * MB) as u64,
        behind: (rate * behind).clamp(1.0 * MB, 48.0 * MB) as u64,
        part: 0,
    }
}

/// A file of this user's own without a name: its space is free again as soon as nobody has it open.
fn nameless() -> Result<File, String> {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!("{}.{}.{}", crate::brand::BUNDLE_ID, std::process::id(), N.fetch_add(1, Relaxed));
    let path = std::env::temp_dir().join(name);
    let _ = std::fs::remove_file(&path); // of an earlier process with this number, killed between the next two steps
    let f = File::options().read(true).write(true).create_new(true).mode(0o600).open(&path);
    let f = f.map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    Ok(f)
}

/// Whether files of `bytes` together can be made; if not, why, and the video plays without.
pub fn possible(bytes: u64) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let f = nameless()?;
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(f.as_raw_fd(), &mut s) } == 0 {
        let free = s.f_bavail * u64::from(s.f_bsize);
        if free < bytes + KEEP_FREE {
            return Err(format!("only {} MB of disk space are free", free >> 20));
        }
    }
    Ok(())
}

/// One stretch of a stream's bytes, `from` to `to`, in a file of `cap` bytes: byte n is at n modulo `cap`.
struct Store {
    file: File,
    cap: u64,
    from: u64,
    to: u64,
    /// The most the file has held.
    most: u64,
}

impl Store {
    fn restart(&mut self, at: u64) {
        (self.from, self.to) = (at, at);
    }

    /// The pieces of the file that hold `len` bytes from `at`: (place, length), one or two.
    fn pieces(&self, at: u64, len: usize) -> [(u64, usize); 2] {
        let place = at % self.cap;
        let one = ((self.cap - place) as usize).min(len);
        [(place, one), (0, len - one)]
    }

    /// Add what comes next; the oldest bytes go when there is no room.
    fn put(&mut self, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            let (now, rest) = data.split_at(data.len().min(self.cap as usize));
            let to = self.to + now.len() as u64;
            self.from = self.from.max(to.saturating_sub(self.cap));
            let [(a, one), (b, _)] = self.pieces(self.to, now.len());
            self.file.write_all_at(&now[..one], a)?;
            self.file.write_all_at(&now[one..], b)?;
            self.to = to;
            self.most = self.most.max(to - self.from);
            data = rest;
        }
        Ok(())
    }

    fn get(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
        let [(a, one), (b, _)] = self.pieces(at, out.len());
        self.file.read_exact_at(&mut out[..one], a)?;
        self.file.read_exact_at(&mut out[one..], b)
    }
}

/// What a read does.
#[derive(Debug, PartialEq)]
enum Read {
    /// So many bytes are there.
    Now(u64),
    Wait,
    /// Nothing more comes.
    End,
    /// Ask the server for the stream from there.
    Ask,
}

#[derive(Default)]
struct State {
    store: Option<Store>,
    ahead: u64,
    /// The video goes to its start position first (`BEFORE_START`).
    start: bool,
    /// The most one request asks for (0: everything), where the one under way began, and that the next one is due.
    part: u64,
    begun: u64,
    more: bool,
    /// The source is being sent to another part: what it still brings is given up.
    turns: bool,
    /// Times the next part was refused or broke off since bytes last came, and that it is being asked for again.
    tries: u32,
    again: bool,
    /// The pipeline closes: nothing more is asked for.
    closed: bool,
    /// The stream's length, once the server said it.
    size: Option<u64>,
    /// Where the demuxer reads, and the end of what it waits for.
    read: u64,
    want: u64,
    /// The demuxer jumped: its next read is the new place.
    jumped: bool,
    /// The type is known and the demuxer there: reads are for playback.
    demuxing: bool,
    /// The MP4 index, once it was asked for (inside: none when the file has none).
    index: Option<Option<mp4index::Index>>,
    /// The server was asked for this place and nothing has come from there yet.
    asked: Option<u64>,
    eos: bool,
    /// No reads (the source pad) or no writes (the sink pad) now: a jump, or the end.
    shut_src: bool,
    shut_sink: bool,
    /// The line's speed: bytes that came and the seconds that took, since a request or since the ring was last full.
    came: f64,
    took_s: f64,
    /// When the last ones had been written.
    last: Option<Instant>,
}

impl State {
    /// What a read from `at` to `end` does. `jump`: it follows a jump.
    fn decide(&self, at: u64, end: u64, jump: bool) -> Read {
        let Some(st) = &self.store else { return Read::End };
        if self.asked.is_some() {
            return Read::Wait; // everything before is given up
        }
        if st.from <= at && at < st.to && (end <= st.to || self.eos) {
            return Read::Now(end.min(st.to) - at);
        }
        let speed = if self.took_s > 0.1 { self.came / self.took_s } else { 0.0 };
        let near = match (jump, self.demuxing) {
            (true, _) => (speed * SOON_S) as u64,
            (_, true) => NEXT.min(self.ahead), // or what is not read yet would be overwritten
            _ => FRONT,
        };
        match st.from <= at && at <= st.to + near {
            true if self.eos => Read::End,
            true => Read::Wait,
            false => Read::Ask,
        }
    }
}

#[derive(Default)]
pub struct RingImp {
    state: Mutex<State>,
    changed: Condvar,
    sink: std::sync::OnceLock<gst::Pad>,
    /// Held while the server is asked: a jump and the next part come from two threads.
    asking: Mutex<()>,
}

impl RingImp {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// GStreamer's HTTP source, which brings the bytes.
    fn http(&self) -> Option<gst::Element> {
        self.sink()?.peer()?.parent_element()
    }

    fn sink(&self) -> Option<&gst::Pad> {
        self.sink.get()
    }

    /// From the HTTP source's thread: keep it, once there is room.
    fn chain(&self, b: gst::Buffer) -> Result<gst::FlowSuccess, gst::FlowError> {
        let map = b.map_readable().map_err(|_| gst::FlowError::Error)?;
        // GStreamer's source doubles this whenever a read fills it, without an end: megabytes at a time on a fast line.
        if map.len() > BLOCK as usize
            && let Some(h) = self.http()
        {
            h.set_property("blocksize", BLOCK);
        }
        let mut s = self.lock();
        loop {
            if s.shut_sink || s.turns {
                return Err(gst::FlowError::Flushing);
            }
            if s.asked.is_some() {
                return Ok(gst::FlowSuccess::Ok); // of the request before
            }
            let ahead = if s.start { s.ahead.min(BEFORE_START) } else { s.ahead };
            let (read, want) = (s.read, s.want);
            let st = s.store.as_mut().ok_or(gst::FlowError::Error)?;
            if st.to < read.saturating_add(ahead) || st.to < want {
                if let Err(e) = st.put(&map) {
                    drop(s);
                    gst::element_imp_error!(self, gst::ResourceError::Write, ("the temporary file: {e}"));
                    return Err(gst::FlowError::Error);
                }
                s.tries = 0;
                break;
            }
            s = self.changed.wait(s).unwrap();
            s.last = None; // the line's speed is not seen while the ring is full
        }
        match s.last {
            Some(l) => {
                s.came += map.len() as f64;
                s.took_s += l.elapsed().as_secs_f64();
            }
            None => (s.came, s.took_s) = (0.0, 0.0),
        }
        s.last = Some(Instant::now());
        self.changed.notify_all();
        Ok(gst::FlowSuccess::Ok)
    }

    fn sink_event(&self, e: gst::Event) -> bool {
        use gst::EventView as E;
        match e.view() {
            E::FlushStart(_) => self.change(|s| s.shut_sink = true),
            E::FlushStop(_) => self.change(|s| (s.shut_sink, s.eos) = (false, false)),
            E::Segment(g) => {
                let at = g.segment().downcast_ref::<gst::format::Bytes>().and_then(|g| g.start());
                let at = at.map_or(0, |b| *b);
                self.change(|s| {
                    if s.asked.is_none_or(|a| a == at) {
                        if s.asked.take().is_some() {
                            s.last = None;
                        }
                        if let Some(st) = s.store.as_mut().filter(|st| st.to != at) {
                            st.restart(at);
                        }
                    }
                });
            }
            E::CustomDownstreamSticky(c) => {
                if let Some(n) = c.structure().and_then(whole) {
                    self.change(|s| s.size = Some(n));
                }
            }
            E::Eos(_) => {
                let mut s = self.lock();
                if s.again {
                    return true; // `refused` goes on
                }
                let to = s.store.as_ref().map_or(0, |st| st.to);
                // The end of a part that brought something: the next one. From another thread, since this is the source's.
                let left = s.size.is_some_and(|n| to < n);
                s.more = s.part > 0 && s.asked.is_none() && to > s.begun && left;
                s.eos = !s.more;
                let more = s.more;
                drop(s);
                self.changed.notify_all();
                if more {
                    self.obj().call_async(|r| r.imp().go_on());
                }
            }
            _ => {} // the demuxer pulls: it makes its own
        }
        true
    }

    fn src_event(&self, pad: &gst::Pad, e: gst::Event) -> bool {
        use gst::EventView as E;
        match e.view() {
            E::FlushStart(_) => self.change(|s| s.shut_src = true),
            E::FlushStop(_) => self.change(|s| (s.shut_src, s.jumped, s.start) = (false, true, false)),
            E::Seek(_) => return false, // a demuxer that pulls seeks by itself
            _ => return gst::Pad::event_default(pad, Some(&*self.obj()), e),
        }
        true
    }

    fn size(&self) -> Option<u64> {
        if let Some(n) = self.lock().size {
            return Some(n);
        }
        if self.lock().part > 0 {
            return None; // the source knows only the part; the answer's header says it (`whole`)
        }
        let n = *self.sink()?.peer_query_duration::<gst::format::Bytes>()?;
        self.lock().size = Some(n);
        Some(n)
    }

    /// The stream's length, once the first answer has begun. None when it does not say or does not come.
    fn size_soon(&self) -> Option<u64> {
        let waits = |s: &mut State| s.size.is_none() && !s.closed && !s.shut_src && !s.eos && s.store.as_ref().is_some_and(|st| st.to == 0);
        let s = self.changed.wait_timeout_while(self.lock(), ANSWER, waits).unwrap().0;
        s.size
    }

    /// What to ask the server for, from `at`.
    fn seek(at: u64, stop: Option<u64>) -> gst::Event {
        gst::event::Seek::new(
            1.0,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            gst::format::Bytes::from_u64(at),
            if stop.is_some() { gst::SeekType::Set } else { gst::SeekType::None },
            stop.map(gst::format::Bytes::from_u64),
        )
    }

    /// Ask the server for the stream from `at`. With `asking` held, and not the state.
    fn ask(&self, at: u64) -> bool {
        let Some(sink) = self.sink() else { return false };
        let mut s = self.lock();
        if s.closed {
            return false;
        }
        if s.part == 0 {
            drop(s);
            return sink.push_event(Self::seek(at, None));
        }
        // GStreamer's source takes the part before for the whole stream, and would not go beyond it. So it starts anew for
        // each part, as GStreamer's own players of streams in pieces do; it keeps the connection to the server.
        let stop = (at + s.part).min(s.size.unwrap_or(u64::MAX));
        (s.begun, s.more, s.again, s.turns) = (at, false, false, true);
        drop(s);
        self.changed.notify_all();
        let sent = self.http().is_some_and(|h| {
            let stopped = h.set_state(gst::State::Ready).is_ok();
            self.change(|s| (s.turns, s.eos, s.more) = (false, false, false)); // the part before may just have ended
            stopped && h.send_event(Self::seek(at, Some(stop))) && h.sync_state_with_parent().is_ok()
        });
        self.change(|s| s.turns = false);
        sent
    }

    /// Ask for the next part, unless a jump has asked for another place meanwhile.
    fn go_on(&self) {
        let _one = self.asking.lock().unwrap();
        let s = self.lock();
        let Some(at) = s.store.as_ref().map(|st| st.to).filter(|_| s.more) else {
            return;
        };
        drop(s);
        if !self.ask(at) {
            self.change(|s| s.eos = true);
        }
    }

    /// The source failed: whether the part is asked for again, after a pause as at the start (start.rs), while what is
    /// loaded plays. Not at the start and after a jump: nothing plays then, and player.rs looks for other addresses at
    /// once; it does so after the last try here too.
    fn refused(&self, why: &str) -> bool {
        let mut s = self.lock();
        if s.again || s.turns {
            return true; // its second message about the same failure
        }
        let there = s.store.as_ref().is_some_and(|st| st.to > st.from);
        let pause = crate::start::pause_before(s.tries).filter(|_| s.part > 0 && there && s.asked.is_none() && !s.closed);
        let Some(pause) = pause else { return false };
        s.tries += 1;
        (s.more, s.again) = (true, true);
        drop(s);
        let line = format!("the next part of a stream did not come ({why}); asking again in {pause} s");
        if !cfg!(test) {
            crate::settings::log_line("player.log", "player", &line); // not in the log of whoever runs the tests
        }
        self.obj().call_async(move |r| {
            let r = r.imp();
            let waits = |s: &mut State| !s.closed && s.more;
            drop(
                r.changed
                    .wait_timeout_while(r.lock(), Duration::from_secs_f64(pause), waits)
                    .unwrap(),
            );
            r.go_on();
        });
        true
    }

    /// Nothing is asked for from here on (`true`), and nobody is at it any more; or it may be again.
    fn close(&self, closed: bool) {
        self.change(|s| s.closed = closed);
        drop(self.asking.lock().unwrap());
    }

    /// From the demuxer's thread: `len` bytes at `at`.
    fn read(&self, at: u64, len: u32) -> Result<Vec<u8>, gst::FlowError> {
        let mut size = self.size();
        let mut s = self.lock();
        let jump = std::mem::take(&mut s.jumped);
        // First of all: a small file's end is near, and waiting for it would load all of it.
        if s.demuxing && s.store.as_ref().is_some_and(|st| at > st.to) {
            drop(s);
            if let Some(b) = self.tail(at, at + u64::from(len), size) {
                return Ok(b);
            }
            s = self.lock();
        }
        loop {
            if s.shut_src {
                return Err(gst::FlowError::Flushing);
            }
            if size.is_some_and(|n| at >= n) {
                return Err(gst::FlowError::Eos);
            }
            let end = (at + u64::from(len)).min(size.unwrap_or(u64::MAX));
            match s.decide(at, end, jump) {
                Read::Now(n) => {
                    let mut out = vec![0; n as usize];
                    let st = s.store.as_ref().ok_or(gst::FlowError::Error)?;
                    st.get(at, &mut out).map_err(|_| gst::FlowError::Error)?;
                    (s.read, s.want) = (at + n, 0);
                    self.changed.notify_all();
                    return Ok(out);
                }
                Read::End => return Err(gst::FlowError::Eos),
                Read::Wait => {
                    s.want = end;
                    self.changed.notify_all();
                    s = self.changed.wait(s).unwrap();
                    if size.is_none() {
                        drop(s);
                        size = self.size();
                        s = self.lock();
                    }
                }
                Read::Ask if !s.demuxing => return Ok(vec![0; (end - at) as usize]),
                Read::Ask => {
                    drop(s);
                    let _one = self.asking.lock().unwrap();
                    self.change(|s| (s.asked, s.read, s.want, s.eos) = (Some(at), at, end, false));
                    if !self.ask(at) {
                        self.change(|s| s.asked = None);
                        return Err(gst::FlowError::Error);
                    }
                    s = self.lock();
                }
            }
        }
    }

    /// The MP4 demuxer looks for its index at the end of the file.
    fn tail(&self, at: u64, end: u64, size: Option<u64>) -> Option<Vec<u8>> {
        let n = usize::try_from(size.filter(|n| *n == end)? - at).ok()?;
        if self.lock().index.is_none() {
            if n != 16 {
                return None;
            }
            let made = index_of(&|at, n| self.read(at, n).ok());
            self.lock().index = Some(made);
        }
        let s = self.lock();
        let all = &s.index.as_ref()?.as_ref()?.boxed;
        (n == 16 || n == all.len()).then(|| all[all.len() - n..].to_vec())
    }

    fn src_query(&self, pad: &gst::Pad, q: &mut gst::QueryRef) -> bool {
        match q.view_mut() {
            gst::QueryViewMut::Scheduling(q) => {
                scheduling(q);
                true
            }
            // The type finder gives up without a length, and with parts the source knows only the part's.
            gst::QueryViewMut::Duration(d) if d.format() == gst::Format::Bytes && self.lock().part > 0 => {
                let n = self.size_soon();
                if let Some(n) = n {
                    d.set(gst::format::Bytes::from_u64(n));
                }
                n.is_some()
            }
            _ => gst::Pad::query_default(pad, Some(&*self.obj()), q),
        }
    }
}

/// The length of the whole stream, from the header of an answer to a request for a part: "bytes 0-9/1234".
fn whole(headers: &gst::StructureRef) -> Option<u64> {
    let all = headers.get::<gst::Structure>("response-headers").ok()?;
    let name = all.fields().find(|f| f.eq_ignore_ascii_case("content-range"))?;
    all.get::<String>(name).ok()?.rsplit_once('/')?.1.trim().parse().ok()
}

/// Pulled from, and limited by the line: so urisourcebin buffers what comes out of the demuxer, as for any address.
fn scheduling(q: &mut gst::query::Scheduling) {
    q.set(gst::SchedulingFlags::SEEKABLE | gst::SchedulingFlags::BANDWIDTH_LIMITED, 1, -1, 0);
    q.add_scheduling_modes([gst::PadMode::Pull]);
}

/// Read the boxes at the front of a fragmented MP4 (`get`: bytes at a place) and make its index.
fn index_of(get: &dyn Fn(u64, u32) -> Option<Vec<u8>>) -> Option<mp4index::Index> {
    const MOST: u64 = 4 << 20;
    let (mut at, mut moov) = (0, None);
    loop {
        let (kind, _, len) = mp4index::header(&get(at, 16)?)?;
        if len > MOST || at > MOST {
            return None;
        }
        match &kind {
            b"moov" => moov = Some(get(at, len as u32)?),
            b"sidx" => return mp4index::random_access(&moov?, &get(at, len as u32)?, at),
            b"moof" | b"mdat" => return None,
            _ => {}
        }
        at += len;
    }
}

#[glib::object_subclass]
impl ObjectSubclass for RingImp {
    const NAME: &'static str = "KeptRing";
    type Type = Ring;
    type ParentType = gst::Element;
}

fn template(name: &str, way: gst::PadDirection) -> gst::PadTemplate {
    gst::PadTemplate::new(name, way, gst::PadPresence::Always, &gst::Caps::new_any()).expect("a valid pad template")
}

impl ObjectImpl for RingImp {
    fn constructed(&self) {
        self.parent_constructed();
        fn imp(parent: Option<&gst::Object>) -> Option<&RingImp> {
            parent?.downcast_ref::<Ring>().map(|r| r.imp())
        }
        let none = || gst::loggable_error!(gst::CAT_RUST, "no parent");
        let sink = gst::Pad::builder(gst::PadDirection::Sink)
            .name("sink")
            .chain_function(|_, p, b| imp(p).ok_or(gst::FlowError::Error)?.chain(b))
            .event_function(|_, p, e| imp(p).is_some_and(|i| i.sink_event(e)))
            .activatemode_function(move |_, p, _, on| {
                imp(p).ok_or_else(none)?.change(|s| s.shut_sink = !on);
                Ok(())
            })
            .build();
        let src = gst::Pad::builder(gst::PadDirection::Src)
            .name("src")
            .getrange_function(|_, p, at, _, len| {
                let data = imp(p).ok_or(gst::FlowError::Error)?.read(at, len)?;
                let mut b = gst::Buffer::from_mut_slice(data);
                if let Some(b) = b.get_mut() {
                    b.set_offset(at);
                }
                Ok(gst::PadGetRangeSuccess::NewBuffer(b))
            })
            .event_function(|pad, p, e| imp(p).is_some_and(|i| i.src_event(pad, e)))
            .query_function(|pad, p, q| imp(p).is_some_and(|i| i.src_query(pad, q)))
            .activatemode_function(move |_, p, mode, on| {
                if mode != gst::PadMode::Pull {
                    return Err(gst::loggable_error!(gst::CAT_RUST, "only pulled from"));
                }
                imp(p).ok_or_else(none)?.change(|s| s.shut_src = !on);
                Ok(())
            })
            .build();
        for p in [&sink, &src] {
            let _ = self.obj().add_pad(p);
        }
        let _ = self.sink.set(sink);
    }
}
impl GstObjectImpl for RingImp {}
impl ElementImpl for RingImp {
    fn pad_templates() -> &'static [gst::PadTemplate] {
        static T: std::sync::OnceLock<Vec<gst::PadTemplate>> = std::sync::OnceLock::new();
        T.get_or_init(|| vec![template("sink", gst::PadDirection::Sink), template("src", gst::PadDirection::Src)])
    }
}

glib::wrapper! {
    pub struct Ring(ObjectSubclass<RingImp>) @extends gst::Element, gst::Object;
}

/// The source playbin3 makes for an address that begins with `SCHEME`.
#[derive(Default)]
pub struct KeptImp {
    http: Mutex<Option<gst::Element>>,
    ring: std::sync::OnceLock<Ring>,
}

#[glib::object_subclass]
impl ObjectSubclass for KeptImp {
    const NAME: &'static str = "KeptSource";
    type Type = Kept;
    type ParentType = gst::Bin;
    type Interfaces = (gst::URIHandler,);
}

impl ObjectImpl for KeptImp {
    fn constructed(&self) {
        self.parent_constructed();
        let bin = self.obj();
        bin.set_element_flags(gst::ElementFlags::SOURCE);
        let ring: Ring = glib::Object::new();
        let _ = bin.add(&ring);
        if let Some(Ok(g)) = ring.static_pad("src").map(|p| gst::GhostPad::with_target(&p)) {
            let _ = bin.add_pad(&g);
        }
        let _ = self.ring.set(ring);
    }
}
impl GstObjectImpl for KeptImp {}
impl ElementImpl for KeptImp {
    fn query(&self, q: &mut gst::QueryRef) -> bool {
        match q.view_mut() {
            gst::QueryViewMut::Scheduling(q) => {
                scheduling(q);
                true
            }
            _ => self.parent_query(q),
        }
    }
    fn change_state(&self, t: gst::StateChange) -> Result<gst::StateChangeSuccess, gst::StateChangeError> {
        if let (Some(r), true) = (
            self.ring.get(),
            matches!(t, gst::StateChange::ReadyToPaused | gst::StateChange::PausedToReady),
        ) {
            r.imp().close(t == gst::StateChange::PausedToReady);
        }
        self.parent_change_state(t)
    }
}
impl BinImpl for KeptImp {
    fn handle_message(&self, m: gst::Message) {
        if let gst::MessageView::Error(e) = m.view()
            && let Some(r) = self.ring.get().filter(|r| m.src() != Some(r.upcast_ref()))
            && r.imp().refused(e.error().message())
        {
            return;
        }
        self.parent_handle_message(m);
    }
}
impl URIHandlerImpl for KeptImp {
    const URI_TYPE: gst::URIType = gst::URIType::Src;
    fn protocols() -> &'static [&'static str] {
        &["kept+https", "kept+http"]
    }
    fn uri(&self) -> Option<String> {
        let http = self.http.lock().unwrap();
        let at: Option<String> = http.as_ref()?.property("location");
        at.map(|a| format!("{SCHEME}{a}"))
    }
    fn set_uri(&self, uri: &str) -> Result<(), glib::Error> {
        let bad = |e: &str| glib::Error::new(gst::URIError::BadUri, e);
        let at = uri.strip_prefix(SCHEME).ok_or_else(|| bad("not kept"))?;
        let mut http = self.http.lock().unwrap();
        if http.is_none() {
            let h = gst::Element::make_from_uri(gst::URIType::Src, at, None)?;
            let ring = self.ring.get().ok_or_else(|| bad("no ring"))?;
            self.obj().add(&h).and_then(|()| h.link(ring)).map_err(|e| bad(&e.to_string()))?;
            *http = Some(h);
        }
        if let Some(h) = http.as_ref() {
            h.set_property("location", at);
        }
        Ok(())
    }
}

glib::wrapper! {
    pub struct Kept(ObjectSubclass<KeptImp>) @extends gst::Bin, gst::Element, gst::Object, @implements gst::ChildProxy, gst::URIHandler;
}

impl Kept {
    /// GStreamer's HTTP source inside.
    pub fn http(&self) -> Option<gst::Element> {
        self.imp().http.lock().unwrap().clone()
    }

    /// Keep this much. Before the source starts.
    /// `start`: the video goes to a start position first.
    pub fn keep(&self, size: Size, start: bool) -> Result<(), String> {
        let (cap, file) = (size.ahead + size.behind, nameless()?);
        if let Some(r) = self.imp().ring.get() {
            let mut s = r.imp().lock();
            (s.ahead, s.part, s.start) = (size.ahead, size.part, start);
            s.store = Some(Store {
                file,
                cap,
                from: 0,
                to: 0,
                most: 0,
            });
            drop(s);
            // A source that has not started yet keeps this for its first request.
            if let Some(h) = self.http().filter(|_| size.part > 0) {
                h.send_event(RingImp::seek(0, Some(size.part)));
            }
        }
        Ok(())
    }
}

/// Make the addresses known to GStreamer, once.
pub fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = gst::Element::register(None, "keptsource", gst::Rank::PRIMARY, Kept::static_type());
    });
}

/// The stream of one address inside the pipeline.
struct Source {
    /// Its urisourcebin.
    name: String,
    url: String,
    ring: Option<Ring>,
    /// Holds the parsed stream after the ring (5 s).
    after: Option<glib::WeakRef<gst::Element>>,
}

/// The streams of a session, filled in as the pipeline is built.
#[derive(Default)]
pub struct Loaded {
    /// The video is a file on this computer: all of it is there.
    local: bool,
    sources: Mutex<Vec<Source>>,
}

/// Seconds of the video that are loaded, around the position.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Span {
    pub from_s: f64,
    pub to_s: f64,
    /// The temporary files, in MB.
    pub files_mb: f64,
}

impl Loaded {
    pub fn of(local: bool) -> Loaded {
        Loaded {
            local,
            ..Loaded::default()
        }
    }

    /// An element was added anywhere in the pipeline.
    pub fn added(&self, el: &gst::Element) {
        let kept = el.downcast_ref::<Kept>();
        let Some(f) = el.factory() else { return };
        let demuxer = f.has_type(gst::ElementFactoryType::DEMUXER);
        if kept.is_none() && !demuxer && f.name() != "multiqueue" {
            return;
        }
        let mut up = el.parent();
        while up.as_ref().is_some_and(|p| p.type_().name() != "GstURISourceBin") {
            up = up.and_then(|p| p.parent());
        }
        let Some(name) = up.map(|p| p.name().to_string()) else { return };
        let mut all = self.sources.lock().unwrap();
        let at = all.iter().position(|s| s.name == name).unwrap_or_else(|| {
            all.push(Source {
                name,
                url: String::new(),
                ring: None,
                after: None,
            });
            all.len() - 1
        });
        let s = &mut all[at];
        if let Some(k) = kept {
            s.ring = k.imp().ring.get().cloned();
            s.url = k.http().map(|h| h.property::<String>("location")).unwrap_or_default();
        } else if !demuxer {
            s.after = Some(el.downgrade());
        } else if let Some(r) = &s.ring {
            r.imp().lock().demuxing = true;
        }
    }

    /// The video plays: it has been at its start position, or goes on without.
    pub fn started(&self) {
        for r in self.sources.lock().unwrap().iter().filter_map(|s| s.ring.as_ref()) {
            r.imp().change(|s| s.start = false);
        }
    }

    /// The last keyframe at or before `at_s` in the stream of `url`, when its MP4 index says it: YouTube's fragments begin
    /// with one. GStreamer's MP4 demuxer does not go to keyframes in such files.
    pub fn keyframe(&self, url: &str, at_s: f64) -> Option<f64> {
        let all = self.sources.lock().unwrap();
        let ring = all.iter().find(|s| s.url == url)?.ring.as_ref()?;
        let s = ring.imp().lock();
        let list = &s.index.as_ref()?.as_ref()?.fragments;
        list.iter().rev().map(|(t, _)| *t).find(|t| *t <= at_s)
    }

    /// What is loaded in every stream around `position_s`. Times come from the bytes: exact in an MP4; else exact where
    /// playback reads now, at the start and at the end, and in between as if the bit rate were even.
    pub fn span(&self, position_s: f64, duration_s: f64) -> Option<Span> {
        if self.local {
            return Some(Span {
                from_s: 0.0,
                to_s: duration_s,
                files_mb: 0.0,
            });
        }
        let all = self.sources.lock().unwrap();
        let mut both: Option<Span> = None;
        for s in all.iter() {
            let after_s = s.after.as_ref().and_then(|w| w.upgrade()).map_or(0.0, |q| {
                let level = |p: &gst::Pad| p.property::<u64>("current-level-time") as f64 / 1e9;
                q.sink_pads().iter().map(level).fold(0.0, f64::max)
            });
            let read_s = (position_s + after_s).min(duration_s);
            let here = Span {
                from_s: position_s,
                to_s: read_s,
                files_mb: 0.0,
            };
            let one = s.ring.as_ref().and_then(|r| {
                let s = r.imp().lock();
                let (st, size) = (s.store.as_ref()?, s.size?);
                let times = s.index.as_ref().and_then(|i| i.as_ref()).map(|i| i.fragments.as_slice());
                let b = Bytes {
                    from: st.from,
                    to: st.to,
                    read: s.read.clamp(st.from, st.to),
                    size,
                };
                let (from_s, to_s) = seconds_of(&b, times, read_s, duration_s);
                Some(Span {
                    from_s,
                    to_s,
                    files_mb: st.most as f64 / 1e6,
                })
            });
            let one = one.unwrap_or(here);
            both = Some(both.map_or(one, |b| Span {
                from_s: b.from_s.max(one.from_s),
                to_s: b.to_s.min(one.to_s),
                files_mb: b.files_mb + one.files_mb,
            }));
        }
        let round = |x: f64| (x * 10.0).round() / 10.0;
        both.map(|b| Span {
            from_s: round(b.from_s.min(position_s)),
            to_s: round(b.to_s.max(position_s)),
            files_mb: round(b.files_mb),
        })
    }
}

/// The ring's stretch, in bytes of the stream.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bytes {
    from: u64,
    to: u64,
    /// Where the demuxer reads.
    read: u64,
    size: u64,
}

fn seconds_of(b: &Bytes, times: Option<&[(f64, u64)]>, read_s: f64, duration_s: f64) -> (f64, f64) {
    let part = |x: u64, whole: u64| {
        if whole == 0 {
            1.0
        } else {
            (x as f64 / whole as f64).clamp(0.0, 1.0)
        }
    };
    if let Some(t) = times.filter(|t| !t.is_empty()) {
        // Inside a fragment as if it were even.
        let at = |byte: u64| {
            let n = t.partition_point(|(_, b)| *b <= byte);
            let Some((s, start)) = n.checked_sub(1).map(|i| t[i]) else {
                return 0.0;
            };
            let (next_s, next) = t.get(n).copied().unwrap_or((duration_s, b.size));
            s + (next_s - s) * part(byte - start, next.saturating_sub(start))
        };
        return (at(b.from), at(b.to));
    }
    (
        read_s * part(b.from, b.read),
        read_s + (duration_s - read_s) * part(b.to - b.read, b.size.saturating_sub(b.read)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn sizes_follow_the_step_and_the_bit_rate_within_bounds() {
        assert_eq!(seconds(10), (60.0, 30.0));
        assert_eq!(seconds(30), (90.0, 90.0));
        assert_eq!(seconds(300), (300.0, 120.0));
        let s = size(10, Some(4000.0)); // 1080p60: 0.5 MB/s
        assert_eq!((s.ahead, s.behind), (36_000_000, 18_000_000));
        let sound = size(10, Some(128.0));
        assert_eq!((sound.ahead, sound.behind), (2 << 20, 1 << 20));
        let most = size(300, Some(40_000.0));
        assert_eq!((most.ahead, most.behind), (128 << 20, 48 << 20));
        assert_eq!(size(10, None), size(10, Some(USUAL_RATE / 125.0)));
    }

    #[test]
    fn bytes_become_seconds_around_the_reading_place() {
        let b = |from, to, read| Bytes {
            from,
            to,
            read,
            size: 1000,
        };
        let s = |b: &Bytes| seconds_of(b, None, 50.0, 100.0);
        assert_eq!(s(&b(0, 1000, 400)), (0.0, 100.0), "all of it");
        assert_eq!(s(&b(0, 400, 400)), (0.0, 50.0), "nothing ahead");
        assert_eq!(s(&b(200, 700, 400)), (25.0, 75.0));
        // An index knows better: fragments at 0, 10 and 60 s.
        let t = [(0.0, 100), (10.0, 500), (60.0, 900)];
        assert_eq!(seconds_of(&b(300, 950, 400), Some(&t), 50.0, 100.0), (5.0, 80.0));
        assert_eq!(seconds_of(&b(0, 1000, 400), Some(&t), 50.0, 100.0), (0.0, 100.0));
    }

    fn store(cap: u64) -> Store {
        Store {
            file: nameless().unwrap(),
            cap,
            from: 0,
            to: 0,
            most: 0,
        }
    }
    fn bytes(from: u64, to: u64) -> Vec<u8> {
        (from..to).map(|n| (n * 7 % 251) as u8).collect()
    }

    #[test]
    fn a_ring_gives_back_what_it_says_it_holds() {
        let mut st = store(1000);
        let mut at = 0;
        // Pieces of changing length, five times around; the whole stretch is right after each.
        for n in [1u64, 999, 400, 1000, 7, 2500, 333].into_iter().cycle().take(60) {
            st.put(&bytes(at, at + n)).unwrap();
            at += n;
            assert_eq!((st.to, st.from), (at, at.saturating_sub(1000)));
            let mut out = vec![0; (st.to - st.from) as usize];
            st.get(st.from, &mut out).unwrap();
            assert!(out == bytes(st.from, st.to), "at {at}");
        }
        st.restart(70_000);
        st.put(&bytes(70_000, 70_100)).unwrap();
        let mut out = [0; 50];
        st.get(70_050, &mut out).unwrap();
        assert_eq!(out[..], bytes(70_050, 70_100)[..]);
    }

    #[test]
    fn a_read_takes_what_is_there_waits_for_what_comes_or_asks() {
        let mut s = State {
            store: Some(store(1000)),
            demuxing: true,
            ahead: 1000,
            ..State::default()
        };
        s.store.as_mut().unwrap().put(&bytes(0, 1500)).unwrap(); // holds 500 to 1500
        assert_eq!(s.decide(600, 700, true), Read::Now(100));
        assert_eq!(s.decide(1400, 1600, true), Read::Wait, "the rest is coming");
        assert_eq!(s.decide(1600, 1700, false), Read::Wait, "the next fragment's header");
        assert_eq!(s.decide(1600, 1700, true), Read::Ask, "a jump, and the line's speed is not known");
        (s.came, s.took_s) = (1000.0, 1.0);
        assert_eq!(s.decide(1600, 1700, true), Read::Wait, "there within a quarter of a second");
        assert_eq!(s.decide(1900, 2000, true), Read::Ask);
        assert_eq!(s.decide(499, 510, false), Read::Ask, "let go already");
        s.eos = true;
        assert_eq!(s.decide(1400, 1600, false), Read::Now(100));
        assert_eq!(s.decide(1500, 1600, false), Read::End);
        (s.eos, s.asked) = (false, Some(9000));
        assert_eq!(s.decide(600, 700, false), Read::Wait);
    }

    type Asked = Arc<Mutex<Vec<(u64, u64)>>>;

    /// A server of one stream that writes down the requests, from where to where; an open one goes to the end.
    /// Request number `no` (from 0) is refused.
    fn serve(data: Vec<u8>, no: &'static [usize]) -> (String, Asked) {
        use std::io::{Read as _, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/v", l.local_addr().unwrap().port());
        let asked = Arc::new(Mutex::new(vec![]));
        let (list, data) = (asked.clone(), Arc::new(data));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (list, data, mut c) = (list.clone(), data.clone(), c);
                std::thread::spawn(move || {
                    let mut head = vec![];
                    let mut b = [0; 1];
                    while !head.ends_with(b"\r\n\r\n") && c.read(&mut b).is_ok_and(|n| n == 1) {
                        head.push(b[0]);
                    }
                    let head = String::from_utf8_lossy(&head).to_lowercase();
                    let range = head.split("range: bytes=").nth(1).and_then(|r| r.lines().next()?.split_once('-'));
                    let number = |n: Option<&str>| n.and_then(|n| n.parse::<usize>().ok());
                    let from = number(range.map(|r| r.0)).unwrap_or(0);
                    let to = number(range.map(|r| r.1)).map_or(data.len(), |n| (n + 1).min(data.len()));
                    let n = {
                        let mut l = list.lock().unwrap();
                        l.push((from as u64, to as u64));
                        l.len() - 1
                    };
                    if no.contains(&n) {
                        let _ = write!(c, "HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        return;
                    }
                    let _ = write!(
                        c,
                        "HTTP/1.1 206 Partial Content\r\naccept-ranges: bytes\r\ncontent-length: {}\r\ncontent-range: bytes {from}-{}/{}\r\nconnection: close\r\n\r\n",
                        to - from,
                        to - 1,
                        data.len()
                    );
                    let _ = c.write_all(&data[from..to]);
                });
            }
        });
        (url, asked)
    }

    /// The element alone, pulled from as a demuxer does.
    struct Alone {
        all: Vec<u8>,
        asked: Asked,
        k: Kept,
        pad: gst::Pad,
    }

    impl Alone {
        fn new(part: u64, no: &'static [usize]) -> Alone {
            gst::init().unwrap();
            register();
            let all = bytes(0, 6_000_000);
            let (url, asked) = serve(all.clone(), no);
            let k = gst::Element::make_from_uri(gst::URIType::Src, &format!("{SCHEME}{url}"), None).unwrap();
            let k = k.downcast::<Kept>().unwrap();
            k.http().unwrap().set_property("proxy", "");
            let size = Size {
                ahead: 1_000_000,
                behind: 1_500_000, // the source's blocks grow to 0.5 MB
                part,
            };
            k.keep(size, false).unwrap();
            let pad = k.static_pad("src").unwrap();
            pad.activate_mode(gst::PadMode::Pull, true).unwrap();
            k.set_state(gst::State::Playing).unwrap();
            Alone { all, asked, k, pad }
        }
        fn ring(&self) -> &RingImp {
            self.k.imp().ring.get().unwrap().imp()
        }
        fn get(&self, at: u64, n: u32) {
            let b = self.pad.range(at, n).unwrap();
            let m = b.map_readable().unwrap();
            let end = (at as usize + n as usize).min(self.all.len());
            assert!(m.as_slice() == &self.all[at as usize..end], "at {at}");
        }
        fn jump(&self, at: u64) {
            self.ring().src_event(&self.pad, gst::event::FlushStart::new());
            self.ring().src_event(&self.pad, gst::event::FlushStop::new(true));
            self.get(at, 4096);
        }
        fn asked(&self) -> Vec<(u64, u64)> {
            self.asked.lock().unwrap().clone()
        }
        /// As a demuxer reads on, from `at` to the end.
        fn rest(&self, mut at: u64) {
            while at < 6_000_000 {
                self.get(at, 65_536);
                at += 65_536;
            }
            assert!(self.pad.range(6_000_000, 10).is_err());
        }
    }

    impl Drop for Alone {
        fn drop(&mut self) {
            let _ = self.k.set_state(gst::State::Null);
        }
    }

    /// Every byte is right, and only a place outside the ring asks.
    #[test]
    fn the_source_asks_only_for_what_it_does_not_hold() {
        let s = Alone::new(0, &[]);
        s.get(0, 100);
        let end = s.pad.range(5_999_000, 1000).unwrap();
        assert!(end.map_readable().unwrap().iter().all(|b| *b == 0), "the type finder");
        s.ring().lock().demuxing = true;
        for n in 0..20 {
            s.get(n * 65_536, 65_536);
        }
        s.jump(900_000);
        s.jump(1_300_000);
        s.jump(860_000);
        assert_eq!(s.asked(), [(0, 6_000_000)], "one request so far");
        s.jump(4_000_000);
        s.get(4_004_096, 65_536);
        s.jump(3_990_000);
        s.rest(3_994_096);
        assert_eq!(s.asked()[1..], [(4_000_000, 6_000_000), (3_990_000, 6_000_000)]);
    }

    /// The same in parts: one after the other, each once, and after a jump on from there.
    #[test]
    fn the_source_asks_for_one_part_after_the_other() {
        const M: u64 = 1_000_000;
        let s = Alone::new(M, &[]);
        assert_eq!(
            s.pad.query_duration::<gst::format::Bytes>().map(|n| *n),
            Some(6 * M),
            "the whole stream's, at once"
        );
        s.ring().lock().demuxing = true;
        for n in 0..40 {
            s.get(n * 65_536, 65_536);
        }
        s.jump(2_300_000);
        let first = s.asked();
        assert!((3..=4).contains(&first.len()), "{first:?}");
        assert!(
            first.iter().enumerate().all(|(n, r)| *r == (n as u64 * M, (n as u64 + 1) * M)),
            "{first:?}"
        );
        s.jump(4_500_000);
        s.rest(4_504_096);
        assert_eq!(s.asked()[first.len()..], [(4_500_000, 5_500_000), (5_500_000, 6 * M)]);
        // Jumps and parts at once: no byte is wrong and nothing waits for ever.
        for n in 0..200u64 {
            s.jump(n * 1_234_567 % 5_900_000);
        }
    }

    /// One refusal of a later part is not noticed; a place jumped to that is refused is an error at once.
    #[test]
    fn a_refused_part_is_asked_for_again() {
        const M: u64 = 1_000_000;
        let s = Alone::new(M, &[2, 3, 4]);
        s.ring().lock().demuxing = true;
        for n in 0..50 {
            s.get(n * 65_536, 65_536);
        }
        assert_eq!(
            s.asked()[1..6],
            [(M, 2 * M), (2 * M, 3 * M), (2 * M, 3 * M), (2 * M, 3 * M), (2 * M, 3 * M)]
        );
        let s = Alone::new(M, &[1]);
        s.ring().lock().demuxing = true;
        s.get(0, 100);
        s.ring().src_event(&s.pad, gst::event::FlushStart::new());
        s.ring().src_event(&s.pad, gst::event::FlushStop::new(true));
        // Another thread asks: the error closes the pipeline in the player, which ends the wait.
        std::thread::scope(|t| {
            let read = t.spawn(|| s.pad.range(4 * M, 100).is_err());
            std::thread::sleep(Duration::from_millis(300));
            let _ = s.k.set_state(gst::State::Null);
            assert!(read.join().unwrap());
        });
        let places: Vec<u64> = s.asked().iter().map(|r| r.0).filter(|a| *a == 4 * M).collect();
        assert!(places.len() <= 1, "{places:?}");
    }

    #[test]
    fn the_length_is_read_from_the_answers_header() {
        gst::init().unwrap();
        let h = |k: &str, v: &str| {
            let all = gst::Structure::builder("response-headers").field(k, v).build();
            whole(&gst::Structure::builder("http-headers").field("response-headers", all).build())
        };
        assert_eq!(h("Content-Range", "bytes 0-9/1234"), Some(1234));
        assert_eq!(h("content-range", "bytes 0-9/1234"), Some(1234));
        assert_eq!(h("Content-Range", "bytes 0-9/*"), None);
        assert_eq!(h("Content-Length", "10"), None);
    }
}
