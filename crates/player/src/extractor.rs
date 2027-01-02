//! Extractor interface: turns a page URL into stream URLs. The only implementation runs yt-dlp (which uses Deno for
//! YouTube's challenges) as a separate, short-lived process, once per video, never during playback.
use crate::settings::Extractor as ExtractorSettings;
use crate::signin::Cookie;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolved {
    pub id: String,
    pub title: String,
    pub duration_s: Option<f64>,
    pub video_url: String,
    /// Separate audio stream (DASH); None when the video stream carries audio.
    pub audio_url: Option<String>,
    pub video_format: String,
    pub audio_format: Option<String>,
    pub vcodec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub extractor_ms: u128,
    /// Peak physical footprint of the extractor process, when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extractor_peak_mb: Option<f64>,
    /// Every plain-HTTPS stream the extractor listed (same lifetime as the chosen ones), so a change of quality, frame
    /// rate, codec or audio only picks again here (`pick`) without asking YouTube again. Empty for direct media.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<Format>,
    /// The video's details from the same answer, which the app keeps in the table's cache (no request of its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Meta>,
    /// The video's chapters, from the same answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<Chapter>,
    /// Asked with the stored sign-in, which YouTube no longer accepts: this is the answer anybody gets.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signin_expired: bool,
    /// The answer YouTube gave the signed-in account.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_in: bool,
    /// YouTube did not take the view into the account's history.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_in_history: bool,
}

/// A chapter: where it starts, and its name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chapter {
    pub at_s: f64,
    pub title: String,
}

/// The details yt-dlp's answer for a played video already holds: what the table fetches otherwise (enrich.rs).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Meta {
    pub timestamp: Option<i64>,
    /// A stream's start (scheduled or actual).
    pub release_timestamp: Option<i64>,
    pub live_status: Option<String>,
    pub view_count: Option<u64>,
    pub like_count: Option<u64>,
    pub comment_count: Option<u64>,
    pub channel_follower_count: Option<u64>,
    pub channel: Option<String>,
    pub channel_id: Option<String>,
    /// The channel's @handle (yt-dlp's `uploader_id`).
    pub handle: Option<String>,
    /// Said only when it is (yt-dlp leaves the field out otherwise).
    pub channel_is_verified: Option<bool>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub description: String,
    /// Caption languages: the uploaded ones, then YouTube's automatic one in the video's own language as "xx (auto)".
    pub captions: Vec<String>,
}

/// One stream from yt-dlp's `formats`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Format {
    pub id: String,
    pub url: String,
    /// "none" for audio-only streams.
    pub vcodec: String,
    /// "none" for video-only streams.
    pub acodec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    /// Total bit rate in kb/s, when known.
    pub tbr: Option<f64>,
    /// Language of the sound, when the extractor knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// yt-dlp's mark for the sound track: 10 the original, 5 the video's default, -1 any other (a dub, or a video with
    /// one track), -10 a described one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_preference: Option<i64>,
    /// When YouTube starts to serve this stream (seconds since 1970), from the extractor: YouTube refuses it (403) for as
    /// long as the advertisement before the video would take. yt-dlp's own downloads wait for it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_at: Option<u64>,
    /// The most bytes one request should ask for, when the extractor says so: YouTube sends more than that at twice the
    /// pace of playback only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u64>,
}

/// The `language_preference` of the original track.
pub const ORIGINAL: i64 = 10;
/// The `language_preference` of the track YouTube plays by default, on a video that marks no original.
const DEFAULT: i64 = 5;
/// The `language_preference` of a described track (its language ends in "-desc").
const DESCRIBED: i64 = -10;

/// One language a video's sound comes in. Its language code names it: yt-dlp gives a described track a code of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub language: String,
    /// "original", "dubbed" or "described"; None when the video marks no track as the original.
    pub kind: Option<&'static str>,
}

/// Something about the chosen sound the person should be told (player.rs puts it in words).
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// The original comes only in a single stream at `height`; dubs go with a picture of up to `dubs`.
    LowResolution { language: Option<String>, height: u32, dubs: u32 },
    /// A dub plays although nobody chose it: no stream with the original fits the quality and frame-rate caps.
    DubOnly { language: String },
    /// Sound in several languages, none marked as the original or as YouTube's default.
    NoOriginal { language: String },
}

impl Format {
    fn has_video(&self) -> bool {
        !self.vcodec.is_empty() && self.vcodec != "none"
    }
    pub fn has_audio(&self) -> bool {
        !self.acodec.is_empty() && self.acodec != "none"
    }
    /// How much this sound track is wanted; no mark counts as -1, as in yt-dlp's own order.
    fn track(&self) -> i64 {
        self.language_preference.unwrap_or(-1)
    }
    /// The YouTube client whose answer listed this stream (the address's `c` parameter); "" when it does not say.
    fn client(&self) -> &str {
        let q = self.url.split_once('?').map_or("", |(_, q)| q);
        q.split('&').find_map(|kv| kv.strip_prefix("c=")).unwrap_or_default()
    }
    /// Not from the client whose streams YouTube sometimes refuses for good past their first part (yt-dlp issue 18323;
    /// measured in docs/watchdog.md). The same stream usually comes from another client in the same answer.
    fn is_steady(&self) -> bool {
        self.client() != "VISIONOS"
    }
    /// The volume-compressed copy of a track ("251-drc", "251-drc-1").
    fn is_drc(&self) -> bool {
        self.id.split('-').any(|p| p == "drc")
    }
}

/// Which of a video's addresses: the sound's own, or the picture's (a single stream, and sound only, count as this one).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Part {
    Sound,
    Picture,
}

/// What to pick: codecs in preference order, the height and frame-rate caps, or sound only.
pub struct Want<'a> {
    pub codecs: &'a [String],
    pub max_height: u32,
    pub max_fps: Option<u32>,
    pub audio_only: bool,
    /// The language chosen for this video (a `Track`'s); None: the original first.
    pub language: Option<&'a str>,
}

impl Want<'_> {
    fn fits(&self, f: &Format) -> bool {
        f.height.is_some_and(|h| h <= self.max_height) && self.max_fps.is_none_or(|cap| f.fps.unwrap_or(0.0) <= cap as f64 + 0.5)
    }
}

/// Whether a stream's vcodec is the named codec (the same prefixes as `codec_filter`).
fn is_codec(vcodec: &str, codec: &str) -> bool {
    match codec {
        "vp9" => vcodec.starts_with("vp09") || vcodec.starts_with("vp9"),
        "h264" => vcodec.starts_with("avc1"),
        "av1" => vcodec.starts_with("av01"),
        _ => false,
    }
}

/// Pick streams from `formats`: the one rule for the first start and every later change (`format_selector` only makes
/// yt-dlp accept the video). The sound is the original track first, then Opus, then the normal track before its
/// volume-compressed copy (DRC), then from a client whose streams are served reliably, then the highest bit rate; a dub is never taken for its codec or bit rate. It goes with
/// each video codec in order, as the best video within the caps, then with any video; best is the highest resolution,
/// then frame rate, then the client, then bit rate. A single stream with both is taken when there is no such pair, or when the separate
/// sound is only a dub and the single stream is not. A chosen language leaves only the sound in that language. Returns
/// (video or the single stream, separate audio); for audio only, the sound alone.
pub fn pick(formats: &[Format], w: &Want) -> Option<(Format, Option<Format>)> {
    let bits = |f: &Format| (f.tbr.unwrap_or(0.0) * 1000.0) as u64;
    let key = |f: &Format| {
        (
            f.height.unwrap_or(0),
            (f.fps.unwrap_or(0.0) * 1000.0) as u64,
            f.is_steady(),
            bits(f),
        )
    };
    let audio_key = |f: &Format| (f.track(), f.acodec.starts_with("opus"), !f.is_drc(), f.is_steady(), bits(f));
    // Separate sound in a known language, while the single stream carries a more wanted track.
    let dub = |a: &Format, single: &Format| a.language.is_some() && a.track() < single.track();
    let sounds = || {
        let wanted = |f: &&Format| w.language.is_none_or(|l| f.language.as_deref() == Some(l));
        formats.iter().filter(|f| f.has_audio()).filter(wanted)
    };
    let audio = sounds().filter(|f| !f.has_video()).max_by_key(|f| audio_key(f));
    let singles = sounds().filter(|f| f.has_video());
    if w.audio_only {
        let single = singles.max_by_key(|f| audio_key(f));
        return match (audio, single) {
            (Some(a), Some(s)) if dub(a, s) => Some(s),
            (a, s) => a.or(s),
        }
        .map(|a| (a.clone(), None));
    }
    let single = singles.filter(|f| w.fits(f)).max_by_key(|f| (f.track(), key(f)));
    // Video-only streams: a single stream with its own sound would bring a second audio track.
    let videos = || formats.iter().filter(|f| f.has_video() && !f.has_audio() && w.fits(f));
    let video = w
        .codecs
        .iter()
        .find_map(|c| videos().filter(|f| is_codec(&f.vcodec, c)).max_by_key(|f| key(f)))
        .or_else(|| videos().max_by_key(|f| key(f)));
    match (video, audio, single) {
        (Some(_), Some(a), Some(s)) if dub(a, s) => Some((s.clone(), None)),
        (Some(v), Some(a), _) => Some((v.clone(), Some(a.clone()))),
        (_, _, Some(s)) => Some((s.clone(), None)),
        // The video has no sound at all: its picture alone.
        (Some(v), None, None) if !formats.iter().any(Format::has_audio) => Some((v.clone(), None)),
        _ => None,
    }
}

impl Resolved {
    /// Choose streams again from the listed formats (see `pick`). False, and nothing changes, when there is no list or
    /// nothing in it fits.
    pub fn repick(&mut self, w: &Want) -> bool {
        let Some((v, a)) = pick(&self.formats, w) else { return false };
        self.video_url = v.url.clone();
        self.video_format = v.id.clone();
        self.vcodec = v.vcodec.clone();
        self.width = v.width;
        self.height = v.height;
        self.fps = v.fps;
        self.audio_url = a.as_ref().map(|a| a.url.clone());
        self.audio_format = a.map(|a| a.id);
        if w.audio_only {
            self.audio_format = Some(v.id);
        }
        true
    }

    /// When YouTube starts to serve the chosen streams (seconds since 1970), if the extractor said.
    pub fn available_at(&self) -> Option<u64> {
        let chosen = |f: &&Format| f.url == self.video_url || self.audio_url.as_ref() == Some(&f.url);
        self.formats.iter().filter(chosen).filter_map(|f| f.available_at).max()
    }

    /// The same picture and the same sound language from another client's streams in the same answer, after YouTube
    /// refused the chosen address of `part`; that client's streams of the kind leave the list. None when there is no such
    /// stream: then only a new answer helps.
    pub fn without_refused(&self, part: Part, w: &Want) -> Option<Resolved> {
        let url = match part {
            Part::Sound => self.audio_url.as_ref().unwrap_or(&self.video_url),
            Part::Picture => &self.video_url,
        };
        let bad = self.formats.iter().find(|f| f.url == *url)?;
        let kind = |f: &Format| (f.client().to_string(), f.has_video(), f.has_audio());
        let refused = kind(bad);
        let mut r = self.clone();
        r.formats.retain(|f| kind(f) != refused);
        let as_before = |r: &Resolved| {
            r.audio_url.is_some() == self.audio_url.is_some() && r.audio_language() == self.audio_language() && r.height == self.height
        };
        (r.repick(w) && as_before(&r)).then_some(r)
    }

    /// The listed stream the sound comes from.
    /// The bit rate of stream `id`, in kb/s, when the extractor said it.
    pub fn kbps(&self, id: &str) -> Option<f64> {
        self.formats.iter().find(|f| f.id == id)?.tbr
    }

    fn audio_track(&self) -> Option<&Format> {
        let id = self.audio_format.as_ref().unwrap_or(&self.video_format);
        self.formats.iter().find(|f| f.id == *id && f.has_audio())
    }

    /// Language of the playing sound track, when known.
    pub fn audio_language(&self) -> Option<&str> {
        self.audio_track()?.language.as_deref()
    }

    /// Whether the playing sound track is the original one; None when the video marks none (one track, usually).
    pub fn audio_original(&self) -> Option<bool> {
        let track = self.audio_track()?;
        self.formats
            .iter()
            .any(|f| f.has_audio() && f.track() >= ORIGINAL)
            .then(|| track.track() >= ORIGINAL)
    }

    /// Whether the chosen streams have sound; None when nothing is listed (direct media: the pipeline finds out).
    pub fn has_sound(&self) -> Option<bool> {
        (!self.formats.is_empty()).then(|| self.audio_url.is_some() || self.audio_track().is_some())
    }

    /// The languages this video's sound comes in, the original first, then in the order listed.
    pub fn tracks(&self) -> Vec<Track> {
        let mut best: Vec<(&str, i64)> = vec![];
        for f in self.formats.iter().filter(|f| f.has_audio()) {
            let Some(l) = f.language.as_deref() else { continue };
            match best.iter_mut().find(|(k, _)| *k == l) {
                Some(b) => b.1 = b.1.max(f.track()),
                None => best.push((l, f.track())),
            }
        }
        best.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
        let marked = best.first().is_some_and(|(_, t)| *t >= ORIGINAL);
        best.into_iter()
            .map(|(l, t)| Track {
                language: l.to_string(),
                kind: match t {
                    ORIGINAL.. => Some("original"),
                    _ if t <= DESCRIBED => Some("described"),
                    _ => marked.then_some("dubbed"),
                },
            })
            .collect()
    }

    /// What to say about the sound `w` led to. Nothing for sound only, or about a dub that was chosen.
    pub fn notice(&self, w: &Want) -> Option<Notice> {
        let playing = self.audio_track().filter(|_| !w.audio_only)?;
        let language = playing.language.clone();
        match self.audio_original() {
            Some(true) if playing.has_video() => {
                let dubs = self.formats.iter().any(|f| f.has_audio() && !f.has_video() && f.language.is_some());
                let best = self.formats.iter().filter(|f| f.has_video() && !f.has_audio() && w.fits(f));
                let (height, dubs) = (playing.height?, best.filter_map(|f| f.height).max().filter(|_| dubs)?);
                (dubs > height).then_some(Notice::LowResolution { language, height, dubs })
            }
            Some(false) if w.language.is_none() => Some(Notice::DubOnly { language: language? }),
            None if w.language.is_none() && playing.track() < DEFAULT && self.tracks().len() > 1 => {
                Some(Notice::NoOriginal { language: language? })
            }
            _ => None,
        }
    }
}

impl Resolved {
    /// Media GStreamer opens itself (a local file or a plain media address): no extractor, nothing known in advance.
    pub fn direct(uri: &str, title: &str) -> Resolved {
        Resolved {
            id: String::new(),
            title: title.to_string(),
            duration_s: None,
            video_url: uri.to_string(),
            audio_url: None,
            video_format: "direct".into(),
            audio_format: None,
            vcodec: String::new(),
            width: None,
            height: None,
            fps: None,
            extractor_ms: 0,
            extractor_peak_mb: None,
            formats: Vec::new(),
            meta: None,
            chapters: vec![],
            signin_expired: false,
            signed_in: false,
            not_in_history: false,
        }
    }

    /// When YouTube's stream addresses stop working (their `expire` parameter, seconds since 1970), if they say.
    pub fn expires_at(&self) -> Option<u64> {
        let q = self.video_url.split_once('?')?.1;
        q.split('&').find_map(|kv| kv.strip_prefix("expire=")?.parse().ok())
    }
}

pub struct Request<'a> {
    pub url: &'a str,
    /// Codec names in preference order (vp9, h264, av1), already filtered to what this Mac decodes in hardware.
    pub codecs: &'a [String],
    pub max_height: u32,
    /// Highest frame rate, when capped.
    pub max_fps: Option<u32>,
    /// The sign-in cookies, when sign-in is on.
    pub cookies: Option<&'a Cookie>,
    /// Signed in: put the view into the account's history. Not when the same play asks for new addresses.
    pub mark_watched: bool,
}

pub trait Extractor {
    fn resolve(&self, req: &Request) -> Result<Resolved, String>;
}

pub struct YtDlp<'a>(pub &'a ExtractorSettings);

/// yt-dlp vcodec prefix filter for each codec name.
pub fn codec_filter(codec: &str) -> Option<&'static str> {
    match codec {
        "vp9" => Some("[vcodec~='^(vp0?9)']"),
        "h264" => Some("[vcodec^=avc1]"),
        "av1" => Some("[vcodec^=av01]"),
        _ => None,
    }
}

/// The format selector: each preferred codec as separate video + audio over plain HTTPS, then any video + audio, then a
/// single stream, then the picture alone (a video without sound), within the height and (when set) frame-rate caps.
/// `pick` then decides from the whole list, by the same order; no audio codec is asked for here, since yt-dlp would take
/// a dub in Opus over the original in AAC.
pub fn format_selector(codecs: &[String], max_height: u32, max_fps: Option<u32>) -> String {
    let fps = max_fps.map(|f| format!("[fps<=?{f}]")).unwrap_or_default();
    let mut alts: Vec<String> = codecs
        .iter()
        .filter_map(|c| codec_filter(c))
        .map(|f| format!("bv{f}[height<={max_height}]{fps}[protocol=https]+ba[protocol=https]"))
        .collect();
    alts.push(format!("bv[height<={max_height}]{fps}[protocol=https]+ba[protocol=https]"));
    alts.push(format!("b[height<={max_height}]{fps}[protocol=https]"));
    alts.push(format!("bv[height<={max_height}]{fps}[protocol=https]"));
    alts.join("/")
}

/// Only http(s) page URLs are passed on, and never as an option.
pub fn check_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(())
    } else {
        Err(format!("not a web address: {url}"))
    }
}

/// One finished extractor run: its JSON output, how long it took and its own peak footprint.
pub struct Run {
    pub json: Value,
    pub ms: u128,
    /// Why its list is not what the account holds, when it only warned (`list_problem`).
    pub problem: Option<String>,
    /// It warned that the sign-in cookie is no longer valid.
    pub expired: bool,
    /// It warned that the view could not be put into the account's history.
    pub unmarked: bool,
    pub peak_mb: Option<f64>,
}

impl YtDlp<'_> {
    /// Run the extractor once with `args` (the settings' extra arguments come after them), wait for it within the time
    /// limit, and parse its JSON. `cancel` stops it early (a video started playing). `cookies` (sign-in) reach it over
    /// one end of a socket pair as its descriptor 3 (`--cookies /dev/fd/3`), never through a file; what it writes back
    /// there when it ends, the cookies as YouTube left them, goes into `Cookie::came_back`.
    pub fn run(&self, args: &[&str], cancel: Option<&AtomicBool>, cookies: Option<&Cookie>) -> Result<Run, String> {
        let t0 = Instant::now();
        let tools = crate::locate::tools(self.0);
        let found = tools.extractor.as_ref().map_err(|e| match crate::ytdlp::updating() {
            true => format!("yt-dlp is still being downloaded (first start); try again in a minute. {e}"),
            false => e.clone(),
        })?;
        // The own copy: no update swaps it while this runs, and it runs from its real folder (versions/...), so a swap
        // right after it starts does not change the files under it (ytdlp.rs).
        let _guard = (found.via == crate::locate::OWN_COPY).then(crate::ytdlp::run_guard);
        let real = (found.via == crate::locate::OWN_COPY)
            .then(|| std::fs::canonicalize(&found.path).ok())
            .flatten();
        let exe = real.as_ref().unwrap_or(&found.path);
        let mut cmd = Command::new(exe);
        cmd.env("PATH", &tools.child_path); // so yt-dlp finds Deno (locate.rs)
        // Its connections all go to YouTube (the stream addresses it returns are fetched by the player, not here).
        let (route, proxy_args) = crate::net::ytdlp_args(crate::net::STATUS_URL);
        crate::net::other_program(&mut cmd).args(&proxy_args);
        let pair = match cookies {
            Some(_) => Some(UnixStream::pair().map_err(|e| format!("socket pair: {e}"))?),
            None => None,
        };
        if let Some((_, theirs)) = &pair {
            let fd = theirs.as_raw_fd();
            cmd.arg("--cookies").arg("/dev/fd/3");
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // The settings' extra arguments go before the `--` that ends the options (after it they would be taken for
        // links), and after ours, so they can override them.
        let end = args.iter().position(|a| *a == "--").unwrap_or(args.len());
        cmd.args(&args[..end])
            .args(&self.0.args)
            .args(&args[end..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start the extractor ({}): {e}", exe.display()))?;
        let pid = child.id() as i32;
        let cookie_t = match (pair, cookies) {
            (Some((mut ours, theirs)), Some(cookie)) => {
                drop(theirs); // the child holds its own copy as descriptor 3
                let text = cookie.as_str().to_string();
                Some(std::thread::spawn(move || {
                    let _ = ours.write_all(text.as_bytes());
                    let mut text = text;
                    // SAFETY: zero bytes are valid UTF-8; the string is dropped right after.
                    unsafe { text.as_bytes_mut().fill(0) };
                    let _ = ours.shutdown(std::net::Shutdown::Write);
                    let mut sink = [0u8; 4096];
                    let mut back = Vec::with_capacity(64 * 1024); // not moved while it grows, so nothing stays behind
                    while let Ok(n) = ours.read(&mut sink)
                        && n > 0
                    {
                        if back.len() + n <= back.capacity() {
                            back.extend_from_slice(&sink[..n]);
                        }
                    }
                    sink.fill(0);
                    String::from_utf8(back).unwrap_or_default()
                }))
            }
            _ => None,
        };
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let out_t = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = out.read_to_end(&mut s);
            s
        });
        let err_t = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        let deadline = t0 + Duration::from_secs(self.0.timeout_secs);
        let mut peak: u64 = 0;
        let status = loop {
            if let Some((_, p)) = crate::ffi::footprint(pid) {
                peak = peak.max(p);
            }
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if cancel.is_some_and(|c| c.load(Relaxed)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("cancelled: a video started playing".into());
                }
                Ok(None) if Instant::now() > deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("the extractor took longer than {} s", self.0.timeout_secs));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(e.to_string()),
            }
        };
        let out = out_t.join().unwrap_or_default();
        let err = err_t.join().unwrap_or_default();
        // Also after a failure about the video: YouTube may have changed the cookies before it.
        if let (Some(t), Some(c)) = (cookie_t, cookies)
            && let Ok(back) = t.join()
            && status.code().is_some()
        {
            c.came_back(back);
        }
        if !status.success() {
            let tail: String = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").to_string();
            if let Some(m) = crate::net::explain(&route, &tail) {
                return Err(format!("the extractor could not reach YouTube: {m}"));
            }
            return Err(format!("the extractor failed ({status}): {tail}"));
        }
        let json: Value = serde_json::from_slice(&out).map_err(|e| format!("extractor output is not JSON: {e}"))?;
        Ok(Run {
            json,
            ms: t0.elapsed().as_millis(),
            problem: list_problem(&err),
            expired: err.lines().any(|l| l.starts_with("WARNING: ") && l.contains(EXPIRED)),
            unmarked: err.lines().any(|l| l.starts_with("WARNING: ") && l.contains(UNMARKED)),
            peak_mb: (peak > 0).then(|| peak as f64 / 1_048_576.0),
        })
    }

    /// Search YouTube for `query` and return up to `limit` videos (titles and channels only, no stream addresses).
    pub fn search(&self, query: &str, limit: u32, cancel: Option<&AtomicBool>) -> Result<(Vec<SearchResult>, Run), String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("search needs a query".into());
        }
        let term = format!("ytsearch{}:{q}", limit.clamp(1, MAX_RESULTS));
        let mut run = self.run(&["--no-warnings", "--flat-playlist", "-J", "--", &term], cancel, None)?;
        let results = parse_search(&run.json);
        run.json = Value::Null;
        Ok((results, run))
    }
}

pub const MAX_RESULTS: u32 = 50;

impl YtDlp<'_> {
    /// The videos of an account list (history, Watch Later) with the sign-in cookies, newest first, at most `limit`.
    pub fn account_list(
        &self,
        url: &str,
        limit: u32,
        cookies: &Cookie,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<SearchResult>, Run), String> {
        check_url(url)?;
        let items = format!("1:{}", limit.clamp(1, MAX_RESULTS));
        // With its warnings: yt-dlp only warns when the sign-in has expired, then lists nothing and ends well.
        let args = ["--flat-playlist", "-J", "--playlist-items", &items, "--", url];
        let mut run = self.run(&args, cancel, Some(cookies))?;
        if !run.json["entries"].is_array() {
            return Err("the extractor's answer has no list".into());
        }
        let results = parse_search(&run.json);
        if results.is_empty()
            && let Some(why) = run.problem.take()
        {
            return Err(why);
        }
        run.json = Value::Null;
        Ok((results, run))
    }
}

/// What yt-dlp's warning says when YouTube no longer accepts the cookie.
const EXPIRED: &str = "cookies are no longer valid";
/// And when it could not put the view into the history ("Unable to mark watched", "... fully watched").
const UNMARKED: &str = "Unable to mark ";

/// The warning that means a list is not what the account holds, in plain words. Others (an old yt-dlp, a missing
/// JavaScript runtime) say nothing about the list.
fn list_problem(stderr: &str) -> Option<String> {
    let said = |w: &str| stderr.lines().filter_map(|l| l.strip_prefix("WARNING: ")).find(|l| l.contains(w));
    if said(EXPIRED).is_some() {
        return Some(format!("your YouTube sign-in has expired. {}", crate::signin::how_to_sign_in()));
    }
    [
        "may not extract correctly",
        "YouTube said: ERROR",
        "Failed to resolve",
        "Incomplete data",
        "Unable to download",
    ]
    .iter()
    .find_map(|w| said(w))
    .map(|l| l.trim().to_string())
}

/// One search result.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub id: String,
    pub title: String,
    pub channel: Option<String>,
    pub channel_id: Option<String>,
    pub duration_s: Option<f64>,
    pub views: Option<u64>,
    pub live: bool,
    /// A plain watch link rebuilt from the id, ready for `play`.
    pub url: String,
}

/// Videos out of yt-dlp's flat search playlist; entries that are not videos (channels, playlists) are skipped.
pub fn parse_search(info: &Value) -> Vec<SearchResult> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    info.get("entries")
        .and_then(Value::as_array)
        .map(|es| {
            es.iter()
                .filter_map(|e| {
                    let id = s(e, "id")?;
                    let url = crate::link::canonical(&format!("https://www.youtube.com/watch?v={id}"))?;
                    Some(SearchResult {
                        title: s(e, "title").unwrap_or_default(),
                        channel: s(e, "channel").or_else(|| s(e, "uploader")),
                        channel_id: s(e, "channel_id"),
                        duration_s: e.get("duration").and_then(Value::as_f64),
                        views: e.get("view_count").and_then(Value::as_u64),
                        live: s(e, "live_status").is_some_and(|l| l == "is_live"),
                        id,
                        url,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Extractor for YtDlp<'_> {
    fn resolve(&self, req: &Request) -> Result<Resolved, String> {
        check_url(req.url)?;
        let selector = format_selector(req.codecs, req.max_height, req.max_fps);
        let mut args = vec!["--no-playlist", "-J", "-f", &selector];
        if req.cookies.is_none() {
            args.push("--no-warnings"); // with the sign-in, yt-dlp only warns when it has expired
        }
        if req.cookies.is_some() && req.mark_watched {
            args.push("--mark-watched"); // signed in: the view goes into the account's history
        }
        args.extend(["--", req.url]);
        let run = self.run(&args, None, req.cookies)?;
        let mut r = parse(&run.json)?;
        // yt-dlp's choice stands only when its list has nothing that fits.
        r.repick(&Want {
            codecs: req.codecs,
            max_height: req.max_height,
            max_fps: req.max_fps,
            audio_only: false,
            language: None,
        });
        r.signin_expired = run.expired;
        r.signed_in = req.cookies.is_some() && !run.expired;
        r.not_in_history = r.signed_in && req.mark_watched && run.unmarked;
        r.extractor_ms = run.ms;
        r.extractor_peak_mb = run.peak_mb;
        Ok(r)
    }
}

/// Pick the stream URLs out of yt-dlp's JSON (`requested_formats` for video + audio, else the single format).
pub fn parse(info: &Value) -> Result<Resolved, String> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let (video, audio) = match info.get("requested_formats").and_then(Value::as_array) {
        Some(rf) if !rf.is_empty() => {
            let v = rf
                .iter()
                .find(|f| s(f, "vcodec").is_some_and(|c| c != "none"))
                .ok_or("no video stream chosen")?;
            let a = rf
                .iter()
                .find(|f| s(f, "vcodec").as_deref() == Some("none") && s(f, "acodec").is_some_and(|c| c != "none"));
            (v.clone(), a.cloned())
        }
        _ => (info.clone(), None),
    };
    let video_url = s(&video, "url").ok_or("the chosen video format has no URL")?;
    let formats = parse_formats(info);
    // The picture alone is for a video without sound, not for one whose sound comes only in a form not played here.
    let sound = |f: &Value| s(f, "acodec").is_some_and(|c| c != "none");
    let listed = info.get("formats").and_then(Value::as_array).is_some_and(|l| l.iter().any(sound));
    if listed && audio.is_none() && !sound(&video) && !formats.iter().any(Format::has_audio) {
        return Err("this video's sound is not offered as a plain stream".into());
    }
    Ok(Resolved {
        id: s(info, "id").unwrap_or_default(),
        title: s(info, "title").unwrap_or_default(),
        duration_s: info.get("duration").and_then(Value::as_f64),
        video_url,
        audio_url: audio.as_ref().and_then(|a| s(a, "url")),
        video_format: s(&video, "format_id").unwrap_or_default(),
        audio_format: audio.as_ref().and_then(|a| s(a, "format_id")),
        vcodec: s(&video, "vcodec").unwrap_or_default(),
        width: video.get("width").and_then(Value::as_u64).map(|v| v as u32),
        height: video.get("height").and_then(Value::as_u64).map(|v| v as u32),
        fps: video.get("fps").and_then(Value::as_f64),
        extractor_ms: 0,
        extractor_peak_mb: None,
        formats,
        meta: Some(parse_meta(info)),
        chapters: parse_chapters(info),
        signin_expired: false,
        signed_in: false,
        not_in_history: false,
    })
}

/// yt-dlp's `chapters`, in order. Two at least: one alone divides nothing.
fn parse_chapters(info: &Value) -> Vec<Chapter> {
    let list = info
        .get("chapters")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut l: Vec<Chapter> = list
        .iter()
        .filter_map(|c| {
            let at_s = c.get("start_time").and_then(Value::as_f64).filter(|s| *s >= 0.0)?;
            let title = c.get("title").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            Some(Chapter { at_s, title })
        })
        .collect();
    l.sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
    l.dedup_by(|a, b| a.at_s == b.at_s);
    if l.len() < 2 { vec![] } else { l }
}

fn parse_meta(info: &Value) -> Meta {
    let n = |k: &str| info.get(k).and_then(Value::as_u64);
    let i = |k: &str| info.get(k).and_then(Value::as_i64);
    let text = |k: &str| info.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let keys = |k: &str| -> Vec<String> {
        info.get(k)
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let mut captions: Vec<String> = keys("subtitles").into_iter().filter(|l| l != "live_chat").collect();
    // yt-dlp lists every language YouTube would translate to as automatic; the original track is marked "-orig".
    captions.extend(
        keys("automatic_captions")
            .into_iter()
            .filter_map(|l| l.strip_suffix("-orig").map(|l| format!("{l} (auto)"))),
    );
    Meta {
        timestamp: i("timestamp"),
        release_timestamp: i("release_timestamp"),
        live_status: info.get("live_status").and_then(Value::as_str).map(str::to_string),
        view_count: n("view_count"),
        like_count: n("like_count"),
        comment_count: n("comment_count"),
        channel_follower_count: n("channel_follower_count"),
        channel: text("channel").or_else(|| text("uploader")),
        channel_id: text("channel_id"),
        handle: text("uploader_id").filter(|h| h.starts_with('@')),
        channel_is_verified: info.get("channel_is_verified").and_then(Value::as_bool),
        category: info.pointer("/categories/0").and_then(Value::as_str).map(str::to_string),
        tags: info
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default(),
        description: info.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
        captions,
    }
}

/// The plain-HTTPS streams in yt-dlp's `formats` (HLS, DASH manifests and storyboards are left out).
fn parse_formats(info: &Value) -> Vec<Format> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let u = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).map(|n| n as u32);
    info.get("formats")
        .and_then(Value::as_array)
        .map(|fs| {
            fs.iter()
                .filter(|f| f.get("protocol").and_then(Value::as_str) == Some("https"))
                .filter_map(|f| {
                    let url = f.get("url").and_then(Value::as_str)?.to_string();
                    let x = Format {
                        id: s(f, "format_id"),
                        url,
                        vcodec: s(f, "vcodec"),
                        acodec: s(f, "acodec"),
                        width: u(f, "width"),
                        height: u(f, "height"),
                        fps: f.get("fps").and_then(Value::as_f64),
                        tbr: f.get("tbr").and_then(Value::as_f64),
                        language: f.get("language").and_then(Value::as_str).map(str::to_string),
                        language_preference: f.get("language_preference").and_then(Value::as_i64),
                        available_at: f.get("available_at").and_then(Value::as_u64),
                        part: f.pointer("/downloader_options/http_chunk_size").and_then(Value::as_u64),
                    };
                    (x.has_video() || x.has_audio()).then_some(x)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_follows_codec_order_and_falls_back() {
        let sel = format_selector(&["vp9".into(), "h264".into()], 1080, None);
        assert!(format_selector(&["vp9".into()], 720, Some(30)).contains("[height<=720][fps<=?30]"));
        let parts: Vec<&str> = sel.split('/').collect();
        assert!(parts[0].contains("vp0?9") && parts[0].contains("height<=1080"));
        assert!(parts[1].contains("avc1"));
        assert!(parts[parts.len() - 2].starts_with("b["));
        assert!(parts.last().unwrap().starts_with("bv[") && !parts.last().unwrap().contains('+'));
        assert!(!sel.contains("acodec"), "an audio codec would put a dub before the original");
    }

    #[test]
    fn reads_chapters_in_order() {
        use serde_json::json;
        let c = |v: Value| parse_chapters(&json!({ "chapters": v }));
        let l = c(json!([
            {"start_time": 90.5, "end_time": 200, "title": "Walk"},
            {"start_time": 0, "end_time": 90.5, "title": " Intro "},
            {"title": "no time"}
        ]));
        assert_eq!(
            l.iter().map(|c| (c.at_s, c.title.as_str())).collect::<Vec<_>>(),
            [(0.0, "Intro"), (90.5, "Walk")]
        );
        assert!(
            c(json!([{"start_time": 0, "title": "All"}])).is_empty(),
            "one chapter divides nothing"
        );
        assert!(c(Value::Null).is_empty());
        assert!(parse_chapters(&json!({})).is_empty());
    }

    #[test]
    fn parses_dash_pair_and_single_stream() {
        let j: Value = serde_json::json!({"id":"x","title":"T","duration":10.0,"requested_formats":[
            {"format_id":"303","vcodec":"vp09.00.51.08","acodec":"none","url":"https://v.example.com/v","width":1920,"height":1080,"fps":60.0},
            {"format_id":"251","vcodec":"none","acodec":"opus","url":"https://v.example.com/a"}]});
        let r = parse(&j).unwrap();
        assert_eq!(
            (r.video_format.as_str(), r.audio_format.as_deref(), r.height),
            ("303", Some("251"), Some(1080))
        );
        let single: Value =
            serde_json::json!({"id":"y","title":"S","format_id":"18","vcodec":"avc1","acodec":"mp4a","url":"https://v.example.com/s"});
        let r = parse(&single).unwrap();
        assert!(r.audio_url.is_none());
    }

    fn f(id: &str, vcodec: &str, acodec: &str, h: Option<u32>, fps: f64, tbr: f64) -> Format {
        Format {
            id: id.into(),
            url: format!("https://v.example.com/{id}"),
            vcodec: vcodec.into(),
            acodec: acodec.into(),
            width: h.map(|h| h * 16 / 9),
            height: h,
            fps: Some(fps),
            tbr: Some(tbr),
            ..Default::default()
        }
    }

    fn sample() -> Vec<Format> {
        vec![
            f("251", "none", "opus", None, 0.0, 130.0),
            f("140", "none", "mp4a.40.2", None, 0.0, 129.0),
            f("303", "vp09.00.41.08", "none", Some(1080), 60.0, 4000.0),
            f("248", "vp09.00.40.08", "none", Some(1080), 30.0, 2500.0),
            f("247", "vp09.00.31.08", "none", Some(720), 30.0, 1500.0),
            f("299", "avc1.64002a", "none", Some(1080), 60.0, 5000.0),
            f("399", "av01.0.09M.08", "none", Some(1080), 60.0, 2000.0),
            f("315", "vp09.00.51.08", "none", Some(2160), 60.0, 18000.0),
            f("18", "avc1.42001E", "mp4a.40.2", Some(360), 30.0, 500.0),
        ]
    }

    #[test]
    fn picks_by_codec_order_and_caps() {
        let fs = sample();
        let pick_ids = |codecs: &[&str], h: u32, fps: Option<u32>, audio_only: bool| {
            let codecs: Vec<String> = codecs.iter().map(|c| c.to_string()).collect();
            let (v, a) = pick(
                &fs,
                &Want {
                    codecs: &codecs,
                    max_height: h,
                    max_fps: fps,
                    audio_only,
                    language: None,
                },
            )
            .unwrap();
            (v.id, a.map(|a| a.id))
        };
        assert_eq!(pick_ids(&["vp9", "h264"], 1080, None, false), ("303".into(), Some("251".into())));
        assert_eq!(pick_ids(&["vp9"], 2160, None, false), ("315".into(), Some("251".into())));
        assert_eq!(pick_ids(&["vp9"], 1080, Some(30), false), ("248".into(), Some("251".into())));
        assert_eq!(pick_ids(&["av1", "vp9"], 1080, None, false), ("399".into(), Some("251".into())));
        assert_eq!(
            pick_ids(&["h264"], 720, None, false),
            ("247".into(), Some("251".into())),
            "no H.264 at 720: any video"
        );
        assert_eq!(
            pick_ids(&["vp9"], 360, None, false),
            ("18".into(), None),
            "only the single stream fits"
        );
        assert_eq!(pick_ids(&["vp9"], 1080, None, true), ("251".into(), None), "audio only: Opus");
        assert!(
            pick(
                &fs,
                &Want {
                    codecs: &[],
                    max_height: 144,
                    max_fps: None,
                    audio_only: false,
                    language: None,
                }
            )
            .is_none()
        );
    }

    #[test]
    fn repick_changes_streams_without_the_extractor() {
        let j: Value = serde_json::json!({"id":"x","title":"T","requested_formats":[
            {"format_id":"303","vcodec":"vp09.00.41.08","acodec":"none","url":"https://v.example.com/303","height":1080},
            {"format_id":"251","vcodec":"none","acodec":"opus","url":"https://v.example.com/251"}],
            "formats": [
            {"format_id":"sb0","protocol":"mhtml","vcodec":"none","acodec":"none","url":"https://i.example.com/sb"},
            {"format_id":"96","protocol":"m3u8_native","vcodec":"avc1","acodec":"mp4a","url":"https://m.example.com/96"},
            {"format_id":"251","protocol":"https","vcodec":"none","acodec":"opus","url":"https://v.example.com/251","tbr":130.0},
            {"format_id":"303","protocol":"https","vcodec":"vp09.00.41.08","acodec":"none","url":"https://v.example.com/303","height":1080,"fps":60.0},
            {"format_id":"247","protocol":"https","vcodec":"vp09.00.31.08","acodec":"none","url":"https://v.example.com/247","height":720,"fps":30.0}]});
        let mut r = parse(&j).unwrap();
        assert_eq!(r.formats.len(), 3, "only plain HTTPS streams are kept");
        let codecs = vec!["vp9".to_string()];
        assert!(r.repick(&Want {
            codecs: &codecs,
            max_height: 720,
            max_fps: None,
            audio_only: false,
            language: None,
        }));
        assert_eq!(
            (r.video_format.as_str(), r.height, r.video_url.as_str()),
            ("247", Some(720), "https://v.example.com/247")
        );
        assert!(r.repick(&Want {
            codecs: &codecs,
            max_height: 1080,
            max_fps: None,
            audio_only: true,
            language: None,
        }));
        assert_eq!((r.video_url.as_str(), r.audio_url.as_deref()), ("https://v.example.com/251", None));
        assert!(!Resolved::direct("file:///a.mp4", "a").repick(&Want {
            codecs: &codecs,
            max_height: 1080,
            max_fps: None,
            audio_only: false,
            language: None,
        }));
    }

    #[test]
    fn an_expired_sign_in_is_told_and_one_play_is_one_view() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("vf-expired-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (fake, said) = (dir.join("extractor"), dir.join("args"));
        let warning = "WARNING: [youtube] The provided YouTube account cookies are no longer valid.";
        let script = format!(
            "#!/bin/sh\necho \"$@\" > '{}'\necho '{warning}' >&2\necho '{{\"id\":\"y\",\"url\":\"https://v.example.com/s\"}}'\n",
            said.display()
        );
        std::fs::write(&fake, script).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let settings = ExtractorSettings {
            command: fake.display().to_string(),
            ..Default::default()
        };
        let made_up = Cookie::new("# made up\n".into());
        let ask = |mark_watched| {
            let r = YtDlp(&settings)
                .resolve(&Request {
                    url: "https://v.example.com/w",
                    codecs: &[],
                    max_height: 1080,
                    max_fps: None,
                    cookies: Some(&made_up),
                    mark_watched,
                })
                .unwrap();
            assert!(!r.signed_in, "an expired sign-in is none");
            (r.signin_expired, std::fs::read_to_string(&said).unwrap().contains("--mark-watched"))
        };
        assert_eq!(ask(true), (true, true));
        assert_eq!(ask(false), (true, false), "new addresses for the same play");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two clients list the same streams, as YouTube's answer did on 2027-01-01.
    fn two_clients() -> Resolved {
        let u = |id: &str, c: &str| format!("https://v.example.com/{id}?c={c}&itag=1");
        let sound = |id: &str, c: &str, lang: &str, pref: i64| Format {
            url: u(id, c),
            language: Some(lang.into()),
            language_preference: Some(pref),
            available_at: (c == "TVHTML5").then_some(1_000),
            ..f(id, "none", "opus", None, 0.0, 128.0)
        };
        let mut picture = f("248", "vp09.00.40.08", "none", Some(1080), 30.0, 2000.0);
        (picture.url, picture.available_at) = (u("248", "TVHTML5"), Some(1_000));
        let mut r = Resolved::direct("", "T");
        r.formats = vec![
            sound("251-8", "TVHTML5", "zh", ORIGINAL),
            sound("251-4", "VISIONOS", "en", -1),
            sound("251-9", "VISIONOS", "zh", ORIGINAL),
            picture,
        ];
        r
    }

    #[test]
    fn a_refused_sound_goes_on_in_the_same_language_from_the_other_client() {
        let codecs = ["vp9".to_string()];
        let w = Want {
            codecs: &codecs,
            max_height: 1080,
            max_fps: None,
            audio_only: false,
            language: None,
        };
        let mut r = two_clients();
        assert!(r.repick(&w));
        assert_eq!(r.audio_format.as_deref(), Some("251-8"), "of two alike, the client served reliably");
        assert_eq!(r.available_at(), Some(1_000));
        let next = r.without_refused(Part::Sound, &w).unwrap();
        assert_eq!((next.video_format.as_str(), next.audio_format.as_deref()), ("248", Some("251-9")));
        assert!(next.without_refused(Part::Sound, &w).is_none(), "never the English dub instead");
        assert!(r.without_refused(Part::Picture, &w).is_none(), "no other client has the picture");
    }

    /// yt-dlp's answer for a made-up video: `audio` as (id, codec, language, language_preference, kb/s), beside the usual
    /// video-only streams and a single stream (18) whose sound is `single`'s language and mark. yt-dlp's own choice is
    /// the first audio stream, to show that `pick` decides.
    fn answer(audio: &[(&str, &str, &str, i64, f64)], single: (&str, i64)) -> Resolved {
        let url = |id: &str| format!("https://v.example.com/{id}");
        let video = |id: &str, vcodec: &str, h: u32, fps: f64, tbr: f64| {
            serde_json::json!({"format_id": id, "protocol": "https", "url": url(id), "vcodec": vcodec, "acodec": "none",
                "height": h, "fps": fps, "tbr": tbr})
        };
        let mut formats: Vec<Value> = audio
            .iter()
            .map(|(id, acodec, lang, pref, tbr)| {
                serde_json::json!({"format_id": id, "protocol": "https", "url": url(id), "vcodec": "none", "acodec": acodec,
                    "language": lang, "language_preference": pref, "tbr": tbr})
            })
            .collect();
        let chosen = formats.first().cloned();
        formats.extend([
            video("303", "vp09.00.41.08", 1080, 60.0, 4000.0),
            video("247", "vp09.00.31.08", 720, 30.0, 1500.0),
            video("299", "avc1.64002a", 1080, 60.0, 5000.0),
            serde_json::json!({"format_id": "18", "protocol": "https", "url": url("18"), "vcodec": "avc1.42001E",
                "acodec": "mp4a.40.2", "language": single.0, "language_preference": single.1, "height": 360, "fps": 30.0, "tbr": 500.0}),
        ]);
        let mut j = serde_json::json!({"id": "x", "title": "T", "formats": formats});
        match chosen {
            Some(a) => j["requested_formats"] = serde_json::json!([video("303", "vp09.00.41.08", 1080, 60.0, 4000.0), a]),
            None => j["url"] = serde_json::json!(url("18")),
        }
        parse(&j).unwrap()
    }

    /// The (video, audio) format ids after choosing again.
    fn repicked(r: &mut Resolved, codecs: &[&str], max_height: u32, audio_only: bool) -> (String, Option<String>) {
        let codecs: Vec<String> = codecs.iter().map(|c| c.to_string()).collect();
        assert!(r.repick(&Want {
            codecs: &codecs,
            max_height,
            max_fps: None,
            audio_only,
            language: None,
        }));
        (r.video_format.clone(), r.audio_format.clone())
    }

    fn ids(v: &str, a: &str) -> (String, Option<String>) {
        (v.into(), Some(a.into()))
    }

    /// Dubs in two languages with a higher bit rate than the original, which also comes volume-compressed.
    const DUBBED: &[(&str, &str, &str, i64, f64)] = &[
        ("251-0", "opus", "ml", -1, 134.1),
        ("251-1", "opus", "it", -1, 131.3),
        ("251-drc", "opus", "en-US", 10, 128.9),
        ("251-2", "opus", "en-US", 10, 128.8),
        ("140-2", "mp4a.40.2", "en-US", 10, 129.5),
        ("140-0", "mp4a.40.2", "ml", -1, 129.5),
    ];

    #[test]
    fn the_original_language_wins_over_dubs_at_every_choice() {
        let mut r = answer(DUBBED, ("ml", -1));
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251-2"), "the first start");
        assert_eq!(repicked(&mut r, &["vp9"], 720, false), ids("247", "251-2"), "another quality");
        assert_eq!(repicked(&mut r, &["h264"], 1080, false), ids("299", "251-2"), "another codec");
        assert_eq!(repicked(&mut r, &["vp9"], 1080, true), ids("251-2", "251-2"), "audio only");
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251-2"), "back to the picture");
        // Played again from the app's kept streams.
        let mut r: Resolved = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251-2"), "a replay");
    }

    #[test]
    fn the_original_wins_over_the_audio_codec() {
        let mut r = answer(
            &[("251-0", "opus", "ml", -1, 134.1), ("140-1", "mp4a.40.2", "en", 10, 129.5)],
            ("ml", -1),
        );
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "140-1"));
        assert_eq!(repicked(&mut r, &["vp9"], 1080, true), ids("140-1", "140-1"));
    }

    #[test]
    fn a_compressed_original_beats_a_dub_but_not_the_normal_track() {
        let mut r = answer(
            &[("251-0", "opus", "ml", -1, 134.1), ("251-drc", "opus", "en", 10, 128.9)],
            ("ml", -1),
        );
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251-drc"));
        // Nothing marked: the normal track, although the compressed one has the higher bit rate.
        let mut r = answer(
            &[("251-drc-0", "opus", "en", -1, 129.0), ("251", "opus", "en", -1, 128.0)],
            ("en", -1),
        );
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251"));
    }

    #[test]
    fn a_single_stream_is_chosen_by_language_too() {
        // No separate sound: of the single streams, the original, even at a lower resolution.
        let mut r = answer(&[], ("en", 10));
        r.formats.push(Format {
            id: "22".into(),
            height: Some(720),
            language: Some("ml".into()),
            language_preference: Some(-1),
            ..r.formats.last().unwrap().clone()
        });
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ("18".into(), None));
        assert_eq!(repicked(&mut r, &["vp9"], 1080, true), ids("18", "18"));
        // Separate sound only as dubs: the single stream in the original language.
        let dubs = &[("251-0", "opus", "ml", -1, 134.1)];
        let mut r = answer(dubs, ("en", 10));
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ("18".into(), None));
        assert_eq!(repicked(&mut r, &["vp9"], 1080, true), ids("18", "18"));
        // Separate sound with no language given is not known to be a dub: the picture keeps its quality.
        let mut r = answer(dubs, ("en", 10));
        r.formats[0].language = None;
        assert_eq!(repicked(&mut r, &["vp9"], 1080, false), ids("303", "251-0"));
    }

    #[test]
    fn tells_the_playing_track() {
        let mut r = answer(DUBBED, ("ml", -1));
        assert_eq!(
            (r.audio_language(), r.audio_original()),
            (Some("ml"), Some(false)),
            "yt-dlp's choice here"
        );
        repicked(&mut r, &["vp9"], 1080, false);
        assert_eq!((r.audio_language(), r.audio_original()), (Some("en-US"), Some(true)));
        repicked(&mut r, &["vp9"], 360, false);
        assert_eq!(
            (r.video_format.as_str(), r.audio_language(), r.audio_original()),
            ("18", Some("ml"), Some(false))
        );
        // The app hands the same streams back for a replay.
        let r: Resolved = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(r.audio_original(), Some(false));
        let r = answer(&[("251", "opus", "en", -1, 128.0)], ("en", -1));
        assert_eq!((r.audio_language(), r.audio_original()), (Some("en"), None), "no track is marked");
        let d = Resolved::direct("file:///a.mp4", "a");
        assert_eq!((d.audio_language(), d.audio_original()), (None, None));
    }

    /// `repicked` with a chosen language; None when nothing fits (and nothing changed).
    fn in_language(r: &mut Resolved, language: &str, max_height: u32, audio_only: bool) -> Option<(String, Option<String>)> {
        let codecs = ["vp9".to_string()];
        let before = r.clone();
        let ok = r.repick(&Want {
            codecs: &codecs,
            max_height,
            max_fps: None,
            audio_only,
            language: Some(language),
        });
        if !ok {
            assert_eq!((&r.video_url, &r.audio_url), (&before.video_url, &before.audio_url));
        }
        ok.then(|| (r.video_format.clone(), r.audio_format.clone()))
    }

    #[test]
    fn a_chosen_language_holds_at_every_choice() {
        let mut r = answer(DUBBED, ("ml", -1));
        assert_eq!(in_language(&mut r, "it", 1080, false), Some(ids("303", "251-1")));
        assert_eq!(in_language(&mut r, "it", 720, false), Some(ids("247", "251-1")), "another quality");
        assert_eq!(in_language(&mut r, "it", 1080, true), Some(ids("251-1", "251-1")), "audio only");
        assert_eq!(in_language(&mut r, "ml", 1080, false), Some(ids("303", "251-0")));
        assert_eq!(
            in_language(&mut r, "ml", 360, false),
            Some(("18".into(), None)),
            "its single stream"
        );
        assert_eq!(in_language(&mut r, "it", 360, false), None, "no picture that small to go with it");
        assert_eq!(in_language(&mut r, "fr", 1080, false), None);
        assert_eq!(
            in_language(&mut r, "en-US", 1080, false),
            Some(ids("303", "251-2")),
            "back to the original"
        );
        assert_eq!(r.audio_original(), Some(true));
        // The original is only in the single stream: a dub gives the higher resolution, choosing the original gives it up.
        let mut r = answer(&[("251-0", "opus", "ml", -1, 134.1)], ("en", 10));
        assert_eq!(in_language(&mut r, "ml", 1080, false), Some(ids("303", "251-0")));
        assert_eq!(in_language(&mut r, "en", 1080, false), Some(("18".into(), None)));
    }

    #[test]
    fn an_expired_sign_in_is_not_an_empty_list() {
        let old = "WARNING: Your yt-dlp version (2026.01.01) is older than 90 days!\n";
        assert_eq!(list_problem(old), None);
        let expired = format!("{old}WARNING: [youtube:tab] history: The provided YouTube account cookies are no longer valid. They have");
        assert!(list_problem(&expired).unwrap().contains("sign-in has expired"));
        let said = "WARNING: [youtube:tab] WL: YouTube said: ERROR - Unknown error.";
        assert_eq!(
            list_problem(said).as_deref(),
            Some("[youtube:tab] WL: YouTube said: ERROR - Unknown error.")
        );
    }

    #[test]
    fn lists_the_languages_with_the_original_first() {
        let of = |r: &Resolved| r.tracks().into_iter().map(|t| (t.language, t.kind)).collect::<Vec<_>>();
        let t = |l: &str, k| (l.to_string(), k);
        let r = answer(DUBBED, ("ml", -1));
        assert_eq!(
            of(&r),
            [t("en-US", Some("original")), t("ml", Some("dubbed")), t("it", Some("dubbed"))]
        );
        let r = answer(
            &[("251-0", "opus", "en-desc", -10, 134.1), ("251-1", "opus", "en", 10, 131.3)],
            ("en", 10),
        );
        assert_eq!(of(&r), [t("en", Some("original")), t("en-desc", Some("described"))]);
        let r = answer(&[("251-0", "opus", "ml", -1, 134.1), ("251-1", "opus", "it", 5, 131.3)], ("it", 5));
        assert_eq!(of(&r), [t("it", None), t("ml", None)], "nothing marked: nothing is called a dub");
        assert_eq!(of(&answer(&[("251", "opus", "en", -1, 128.0)], ("en", -1))).len(), 1);
        assert!(of(&Resolved::direct("file:///a.mp4", "a")).is_empty());
    }

    #[test]
    fn says_what_the_original_costs_and_when_a_dub_plays() {
        let codecs = ["vp9".to_string()];
        let said = |r: &mut Resolved, max_height: u32, audio_only: bool, language: Option<&str>| {
            let w = Want {
                codecs: &codecs,
                max_height,
                max_fps: None,
                audio_only,
                language,
            };
            assert!(r.repick(&w));
            r.notice(&w)
        };
        let mut r = answer(&[("251-0", "opus", "ml", -1, 134.1)], ("en", 10));
        let low = Some(Notice::LowResolution {
            language: Some("en".into()),
            height: 360,
            dubs: 1080,
        });
        assert_eq!(said(&mut r, 1080, false, None), low);
        assert_eq!(said(&mut r, 1080, false, Some("en")), low);
        assert_eq!(said(&mut r, 1080, false, Some("ml")), None, "a chosen dub");
        assert_eq!(said(&mut r, 360, false, None), None, "no more was asked for");
        assert_eq!(said(&mut r, 1080, true, None), None, "no picture to lose");
        // Every picture that fits comes with a dub.
        let mut r = answer(DUBBED, ("ml", -1));
        assert_eq!(said(&mut r, 1080, false, None), None);
        let dub = Some(Notice::DubOnly { language: "ml".into() });
        assert_eq!(said(&mut r, 360, false, None), dub);
        assert_eq!(said(&mut r, 360, false, Some("ml")), None);
        // Several languages with nothing marked, against one language, and against YouTube's own default.
        let two = |mark| {
            answer(
                &[("251-0", "opus", "ml", mark, 134.1), ("251-1", "opus", "it", -1, 131.3)],
                ("it", -1),
            )
        };
        assert_eq!(
            said(&mut two(-1), 1080, false, None),
            Some(Notice::NoOriginal { language: "ml".into() })
        );
        assert_eq!(said(&mut two(5), 1080, false, None), None);
        assert_eq!(
            said(&mut answer(&[("251", "opus", "en", -1, 128.0)], ("en", -1)), 1080, false, None),
            None
        );
    }

    #[test]
    fn knows_a_video_without_sound() {
        assert_eq!(answer(DUBBED, ("ml", -1)).has_sound(), Some(true));
        assert_eq!(Resolved::direct("file:///a.mp4", "a").has_sound(), None, "the pipeline finds out");
        let mut r = answer(DUBBED, ("ml", -1));
        r.formats.retain(|f| !f.has_audio());
        repicked(&mut r, &["vp9"], 1080, false);
        assert_eq!((r.video_format.as_str(), r.has_sound()), ("303", Some(false)));
        // Sound that comes only as HLS is not "no sound": refused, as before.
        let v = |sound: &str| {
            let p = serde_json::json!({"format_id": "303", "protocol": "https", "url": "https://v.example.com/303", "vcodec": "vp9",
                "acodec": "none", "height": 1080});
            serde_json::json!({"id": "x", "requested_formats": [p], "formats": [p,
                {"format_id": "233", "protocol": "m3u8_native", "url": "https://v.example.com/233", "vcodec": "none", "acodec": sound}]})
        };
        assert!(parse(&v("mp4a.40.5")).is_err());
        assert_eq!(parse(&v("none")).unwrap().has_sound(), Some(false));
    }

    #[test]
    fn a_played_videos_answer_names_its_channel() {
        let m = parse_meta(
            &serde_json::json!({"channel": "A Channel", "channel_id": "UCa", "uploader_id": "@AChannel", "channel_is_verified": true}),
        );
        assert_eq!((m.channel.as_deref(), m.channel_id.as_deref()), (Some("A Channel"), Some("UCa")));
        assert_eq!((m.handle.as_deref(), m.channel_is_verified), (Some("@AChannel"), Some(true)));
        let m = parse_meta(&serde_json::json!({"uploader": "Someone", "uploader_id": "UCb"}));
        assert_eq!(
            (m.channel.as_deref(), m.handle, m.channel_is_verified),
            (Some("Someone"), None, None)
        );
    }

    #[test]
    fn reads_when_stream_addresses_expire() {
        let mut r = Resolved::direct("https://rr1.example.com/videoplayback?expire=1796600000&ip=x", "t");
        assert_eq!(r.expires_at(), Some(1_796_600_000));
        r.video_url = "file:///tmp/a.webm".into();
        assert_eq!(r.expires_at(), None);
    }

    #[test]
    fn search_keeps_videos_and_rebuilds_links() {
        let j: Value = serde_json::json!({"entries": [
            {"id": "aqz-KE-bpKQ", "title": "Big Buck Bunny", "channel": "Blender", "channel_id": "UCSMOQeBJ2RAnuFungnQOxLg", "duration": 635.0, "view_count": 5},
            {"id": "UCSMOQeBJ2RAnuFungnQOxLg", "title": "a channel", "_type": "url"},
            {"title": "no id"}]});
        let r = parse_search(&j);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].url, "https://www.youtube.com/watch?v=aqz-KE-bpKQ");
        assert_eq!((r[0].channel.as_deref(), r[0].views), (Some("Blender"), Some(5)));
    }

    #[test]
    fn refuses_non_web_addresses() {
        assert!(check_url("--exec=rm").is_err());
        assert!(check_url("file:///etc/passwd").is_err());
        assert!(check_url("https://www.youtube.com/watch?v=x").is_ok());
    }
}
