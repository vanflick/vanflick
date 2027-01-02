//! The player process: one playback session, started by the app (app.rs) for a video and ended when the video stops,
//! so everything playback held (GStreamer's plugins and caches, the decoder service, the layer, malloc's fragmented
//! pages) goes back to the system with it. AppKit runs on the main thread; the app talks to this process over a private
//! control socket with the same methods as the public one, plus `view` and `options`.
//!
//! The picture: the display layer sits in a Core Animation context that the app shows in its own video window
//! (presenter.m), so the window, the menu bar and the context menu are the app's. The player tells the app what to show
//! as JSON lines on its standard output: {"event": "show", "context": <id>, "title": ...} and {"event": "message",
//! "text": ...}, {"event": "shape", "aspect": ...} with the first frame, and {"event": "failed"} when the video cannot be
//! played. Where the system offers no such context, the player shows a window of its own, as before.
use crate::engine::{Options, Session, State};
use crate::extractor::{Extractor, Notice, Part, Request, Resolved, Track, Want, YtDlp};
use crate::jump::Jump;
use crate::link::{self, Source};
use crate::options::Prefs;
use crate::settings::Settings;
use crate::start;
use crate::{brand, ffi, rpc};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

struct Ctl {
    settings: Settings,
    session: Option<Session>,
    resolved: Option<Resolved>,
    url: Option<String>,
    resolving: bool,
    /// Sign-in is on, but this video was asked for without the account: why, for the line under the title.
    no_account: Option<String>,
    /// Signing in (again) would help, so the line offers it.
    offer_signin: bool,
    /// YouTube refused this video's streams to the account: the rest of this play goes without it.
    account_refused: bool,
    generation: u64,
    error: Option<String>,
    volume: f64,
    mute: bool,
    socket: PathBuf,
    /// The playback options the app sent (options.rs); restarts use them too.
    prefs: Prefs,
    /// A codec asked for by this video's play request (play --codec), until an options change replaces it.
    play_codec: Option<String>,
    /// The sound's language chosen for this video (`audio_language`); None: the original first. Every play starts there.
    language: Option<String>,
    /// Where the running session was asked to start: until it gets there its position says less.
    start_s: f64,
    /// New answers asked of YouTube for this play, after refused addresses (start.rs).
    answers: u32,
    /// The jump under way: key presses that add up (jump.rs).
    jump: Option<Jump>,
    /// YouTube refused this video's addresses to the end: the app must not keep them for the next play.
    refused: bool,
}

static CTL: OnceLock<Arc<Mutex<Ctl>>> = OnceLock::new();
/// Show the player's own window when a video cannot be played, even if it is not open yet (Dock launches).
static SHOW_ERRORS: OnceLock<bool> = OnceLock::new();
/// Exit status that tells the app the person asked to quit (Q in the window), not just to stop.
pub const EXIT_QUIT: i32 = 3;
fn ctl() -> &'static Arc<Mutex<Ctl>> {
    CTL.get().expect("controller initialised")
}

/// One event line for the app on standard output.
fn emit(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Show the video: in the app's window (hosted), or in the player's own window (fallback). An empty title keeps it.
/// `aspect`: the video's width over its height, when it is known already.
fn show(title: &str, aspect: Option<f64>) {
    match ffi::remote_context_id() {
        Some(id) => emit(json!({"event": "show", "context": id, "title": title, "aspect": aspect})),
        None => ffi::window_show(title),
    }
}

/// A short line over the picture ("" hides it), wherever the video is shown.
pub fn message(text: &str) {
    match ffi::remote_context_id() {
        Some(_) => emit(json!({"event": "message", "text": text})),
        None => ffi::window_message(text),
    }
}

/// The video cannot be played: say so where it would be, whose window stays until it is closed or another video plays.
pub fn failed() {
    failed_with("This video could not be played.");
}

/// The same, with a line of its own.
fn failed_with(text: &str) {
    message(text);
    if ffi::remote_context_id().is_some() {
        emit(json!({"event": "failed"}));
    }
}

/// The line under the window's title, the app's window only: that the video plays without the account, and about its
/// sound ("" takes it away).
fn say_notice(c: &Ctl) {
    let sound = notice_text(c);
    let about_sound = sound.is_some();
    let lines: Vec<String> = c.no_account.clone().into_iter().chain(sound).collect();
    let signin = c.no_account.is_some() && c.offer_signin;
    emit(json!({"event": "notice", "text": lines.join(" "), "sound": about_sound, "signin": signin}));
}

fn notice_text(c: &Ctl) -> Option<String> {
    let codecs = want_codecs(&c.settings, &c.prefs, c.play_codec.as_deref());
    let n = c
        .resolved
        .as_ref()?
        .notice(&want(&codecs, &c.settings, &c.prefs, c.language.as_deref()))?;
    let name = |l: &str| language_name(l);
    Some(match n {
        Notice::LowResolution { language, height, dubs } => format!(
            "The original sound{} comes only with a {height}p picture. Dubbed languages play at up to {dubs}p.",
            language.map(|l| format!(", {},", name(&l))).unwrap_or_default()
        ),
        Notice::DubOnly { language } => format!(
            "This is a dub ({}): the original sound does not come at this quality or frame rate.",
            name(&language)
        ),
        Notice::NoOriginal { language } => format!(
            "YouTube does not say which sound is the original. This one ({}) may be a dub.",
            name(&language)
        ),
    })
}

/// A sound language's name in the system's language; yt-dlp's "-desc" marks a described track.
fn language_name(code: &str) -> String {
    let code = code.strip_suffix("-desc").unwrap_or(code);
    ffi::language_name(code).unwrap_or_else(|| code.to_string())
}

/// The sound sign over the picture: "on" (no sign), "off" (muted, or the volume is 0) or "no_track"; None until it is
/// known whether the video has sound. A lock of its own, never held while taking another, so the engine's bus thread can
/// report here while the controller waits for that thread to end.
struct Sound {
    track: Option<bool>,
    volume: f64,
    muted: bool,
    said: Option<&'static str>,
}

static SOUND: Mutex<Sound> = Mutex::new(Sound {
    track: None,
    volume: 1.0,
    muted: false,
    said: None,
});

impl Sound {
    fn state(&self) -> Option<&'static str> {
        Some(match self.track? {
            false => "no_track",
            true if self.muted || self.volume <= 0.0 => "off",
            true => "on",
        })
    }
}

/// Change what is known about the sound, and tell the app when the sign changes with it.
fn sound(f: impl FnOnce(&mut Sound)) {
    let mut s = SOUND.lock().unwrap();
    f(&mut s);
    let now = s.state();
    if now != s.said {
        s.said = now;
        emit(json!({"event": "sound", "state": now}));
    }
}

/// The pipeline found out whether the video has a sound track (engine.rs).
pub fn sound_track(has: bool) {
    sound(|s| s.track = Some(has));
}

/// Tell the app where the video is, so it can go on from there should this process die (app.rs `Place`).
pub fn at(position_s: f64) {
    emit(json!({"event": "at", "position_s": position_s}));
}

/// The same with the video's length and what is loaded, for the bar over the picture.
pub fn at_in(position_s: f64, length_s: Option<f64>, loaded: Option<(f64, f64)>) {
    let (from_s, to_s) = loaded.unwrap_or((0.0, 0.0));
    emit(json!({"event": "at", "position_s": position_s, "length_s": length_s.unwrap_or(0.0), "from_s": from_s, "to_s": to_s}));
}

/// What the video does now (engine.rs, when it changes): playing, paused, ended, loading.
pub fn state_is(state: State, speed: f64) {
    emit(json!({"event": "state", "state": state, "speed": speed}));
}

/// The new video's length and chapters, and whether it is live, for the bar; what else the watched list keeps of it.
fn say_about(r: &Resolved) {
    let live = r.meta.as_ref().and_then(|m| m.live_status.as_deref()) == Some("is_live");
    let chapters: Vec<Value> = r.chapters.iter().map(|c| json!([c.at_s, c.title])).collect();
    let m = r.meta.as_ref();
    let language = m.and_then(|m| crate::app::spoken_in(&r.formats, &m.captions).0);
    emit(
        json!({"event": "about", "live": live, "length_s": r.duration_s, "chapters": chapters, "id": r.id, "title": r.title,
        "channel": m.and_then(|m| m.channel.as_deref()), "channel_id": m.and_then(|m| m.channel_id.as_deref()), "language": language}),
    );
}

/// What to pick for this video: the play request's codec, else the chosen codec, else the settings order (auto).
fn want_codecs(settings: &Settings, prefs: &Prefs, play_codec: Option<&str>) -> Vec<String> {
    codec_order(settings, play_codec.or(Some(prefs.codec.as_str())))
}

/// The session options from the settings and the chosen playback options.
fn session_options(settings: &Settings, prefs: &Prefs, volume: f64, mute: bool, start_s: f64) -> Options {
    Options {
        volume,
        mute,
        lookahead_ms: settings.player.lookahead_ms,
        start_s,
        // No picture to watch with sound only.
        stall_after_s: if prefs.audio_only { 0.0 } else { settings.player.stall_after_s },
        audio_only: prefs.audio_only,
        buffer: crate::options::buffer_limits(&prefs.buffer),
        hw_decode: prefs.hw_decode,
        speed: prefs.speed,
        // The smallest buffer is for the least of everything: no file either.
        jump_step: (prefs.buffer != "small").then_some(prefs.jump_step_s),
        line_shown: false,
    }
}

fn want<'a>(codecs: &'a [String], settings: &Settings, prefs: &Prefs, language: Option<&'a str>) -> Want<'a> {
    Want {
        codecs,
        max_height: prefs.max_height(settings),
        max_fps: prefs.fps,
        audio_only: prefs.audio_only,
        language,
    }
}

/// Choose this video's streams again from the formats the extractor listed, for the current options and the chosen
/// language (no new request). False, and nothing changes, when none fits.
fn repick(r: &mut Resolved, settings: &Settings, prefs: &Prefs, play_codec: Option<&str>, language: Option<&str>) -> bool {
    let codecs = want_codecs(settings, prefs, play_codec);
    r.repick(&want(&codecs, settings, prefs, language))
}

/// Codecs to ask for: the requested one, or (auto) the settings order filtered to what this Mac decodes in hardware.
pub fn codec_order(settings: &Settings, requested: Option<&str>) -> Vec<String> {
    codec_order_with(settings, requested, &hw_supported)
}

/// `codec_order` with the hardware answer given (tests, and the app's cached answer).
pub fn codec_order_with(settings: &Settings, requested: Option<&str>, hw_supported: &dyn Fn(&str) -> bool) -> Vec<String> {
    match requested {
        Some(c) if c != "auto" => vec![c.to_string()],
        _ => {
            let hw: Vec<String> = settings.player.codecs.iter().filter(|c| hw_supported(c)).cloned().collect();
            if hw.is_empty() { settings.player.codecs.clone() } else { hw }
        }
    }
}

pub fn hw_supported(codec: &str) -> bool {
    match codec {
        "vp9" => ffi::hw_decode_supported(b"vp09"),
        "av1" => ffi::hw_decode_supported(b"av01"),
        "h264" => ffi::hw_decode_supported(b"avc1"),
        _ => false,
    }
}

/// This process's physical footprint now and its lifetime peak.
pub fn memory() -> Value {
    match ffi::footprint(std::process::id() as i32) {
        Some((now, peak)) => json!({"footprint_mb": mb(now), "peak_mb": mb(peak)}),
        None => json!({}),
    }
}
fn mb(b: u64) -> f64 {
    (b as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

fn status_of(c: &Ctl) -> Value {
    let mut v = json!({
        "state": "idle", "error": c.error, "no_account": c.no_account, "url": c.url, "title": null, "video_id": null,
        "position_s": null, "duration_s": null, "volume": c.volume, "muted": c.mute,
        "stream": null, "buffering": false, "hardware_decoder": false, "decoders": [], "frames": null, "audio": null, "sync": null, "loaded": null, "last_seek": null,
        "stall": null, "stalls": 0, "last_stall": null, "recoveries": 0, "last_recovery": null, "memory": memory(), "pid": std::process::id(), "window_id": ffi::window_id(), "window_on_screen": ffi::window_on_screen(),
        "sound": SOUND.lock().unwrap().state(),
        "hosted": ffi::remote_context_id().is_some(), "options": c.prefs.to_json(),
    });
    if let Some(r) = &c.resolved {
        v["title"] = json!(r.title);
        v["video_id"] = json!(r.id);
        v["duration_s"] = json!(r.duration_s);
        v["stream"] = json!({
            "vcodec": r.vcodec, "video_format": r.video_format, "audio_format": r.audio_format,
            "audio_language": r.audio_language(), "audio_original": r.audio_original(),
            "width": r.width, "height": r.height, "fps": r.fps,
            "audio_tracks": tracks_json(r), "audio_chosen": c.language, "notice": notice_text(c),
            "extractor_ms": r.extractor_ms, "extractor_peak_mb": r.extractor_peak_mb.map(|m| (m * 10.0).round() / 10.0),
        });
    }
    if c.resolving {
        v["state"] = json!("resolving");
    } else if let Some(s) = &c.session {
        let snap = s.snapshot();
        let (vol, mute) = s.volume();
        v["state"] = json!(snap.state);
        if snap.stall.is_some() && snap.state == State::Playing {
            v["state"] = json!("stalled"); // playing, but the picture has stopped (watchdog.rs)
        }
        v["stall"] = json!(snap.stall);
        v["stalls"] = json!(snap.stalls);
        v["last_stall"] = json!(snap.last_stall);
        v["recoveries"] = json!(snap.recoveries);
        v["last_recovery"] = json!(snap.last_recovery);
        if snap.error.is_some() {
            v["error"] = json!(snap.error);
        }
        v["position_s"] = json!(snap.position_s.map(|p| (p * 1000.0).round() / 1000.0));
        if snap.duration_s.is_some() {
            v["duration_s"] = json!(snap.duration_s);
        }
        v["buffering"] = json!(s.is_buffering());
        v["hardware_decoder"] = json!(snap.hardware_decoder);
        v["decoders"] = json!(snap.decoders);
        v["frames"] = json!(snap.frames);
        v["audio"] = json!(snap.audio);
        v["sync"] = json!(snap.sync);
        v["loaded"] = json!(snap.loaded);
        v["last_seek"] = json!(snap.last_seek);
        v["volume"] = json!(vol);
        v["muted"] = json!(mute);
    } else if c.error.is_some() {
        v["state"] = json!("error");
    }
    v
}

/// The languages the video's sound comes in, for status and the menu.
fn tracks_json(r: &Resolved) -> Value {
    let playing = r.audio_language();
    json!(
        r.tracks()
            .iter()
            .map(|Track { language, kind }| json!({
                "language": language, "name": language_name(language), "kind": kind,
                "playing": playing == Some(language.as_str()),
            }))
            .collect::<Vec<_>>()
    )
}

fn stop_locked(c: &mut Ctl) {
    c.generation += 1;
    c.jump = None;
    c.resolving = false;
    if let Some(s) = c.session.take() {
        drop(s); // stops the pipeline and joins its threads
    }
}

fn play(params: &Value) -> Result<Value, String> {
    let url = params.get("url").and_then(Value::as_str).ok_or("play needs url")?.to_string();
    let source = link::source(&url)?;
    // The app hands back streams it resolved earlier for this link (see app.rs), so the extractor need not run again.
    let cached: Option<Resolved> = params.get("resolved").and_then(|r| serde_json::from_value(r.clone()).ok());
    let codec = params.get("codec").and_then(Value::as_str).map(str::to_string);
    if let Some(c) = &codec
        && !["auto", "vp9", "h264", "av1"].contains(&c.as_str())
    {
        return Err(format!("unknown codec {c}"));
    }
    let start_s = params.get("start_s").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
    let gen_now;
    let (settings, prefs) = {
        let mut c = ctl().lock().unwrap();
        stop_locked(&mut c);
        if let Some(o) = params.get("options") {
            c.prefs.apply(o)?;
        }
        c.play_codec = codec.clone().filter(|c| c != "auto");
        // Private: the app starts the same video in a new player process (hardware decoding back on).
        c.language = params.get("audio_chosen").and_then(Value::as_str).map(str::to_string);
        c.start_s = start_s;
        if let Some(m) = params.get("mute").and_then(Value::as_bool) {
            c.mute = m;
        }
        c.resolving = true;
        c.error = None;
        c.no_account = None;
        (c.offer_signin, c.account_refused) = (false, false);
        c.resolved = None;
        (c.answers, c.refused) = (0, false);
        c.url = Some(url.clone());
        let (volume, muted) = (c.volume, c.mute);
        sound(|s| (s.track, s.volume, s.muted, s.said) = (None, volume, muted, Some(""))); // said again in any case
        at(start_s); // after the last word of the video before
        emit(json!({"event": "state", "state": ""})); // no bar over the picture until this one is there
        emit(json!({"event": "notice", "text": null})); // a new video: also forgets a line the person closed
        gen_now = c.generation;
        (c.settings.clone(), c.prefs.clone())
    };
    std::thread::spawn(move || {
        let play_codec = codec.filter(|c| c != "auto");
        let codecs = want_codecs(&settings, &prefs, play_codec.as_deref());
        let res = match (cached, &source) {
            (Some(r), _) => Ok(r),
            (None, Source::Direct { uri, title }) => Ok(Resolved::direct(uri, title)),
            (None, Source::YouTube(u)) => {
                let Some(res) = ask_youtube(u, &settings, &prefs, &codecs, gen_now, true) else {
                    return;
                };
                res
            }
        };
        let res = res.map(|mut r| {
            let language = ctl().lock().unwrap().language.clone();
            repick(&mut r, &settings, &prefs, play_codec.as_deref(), language.as_deref());
            until_served(&r, &|| ctl().lock().unwrap().generation == gen_now);
            r
        });
        let mut c = ctl().lock().unwrap();
        if c.generation != gen_now {
            return; // replaced or stopped while resolving
        }
        c.resolving = false;
        match res {
            Err(e) => {
                crate::settings::log_line("player.log", "player", &format!("could not resolve {url}: {e}"));
                if crate::ytdlp::looks_like_youtube_change(&e) {
                    crate::ytdlp::note_failure("resolve");
                }
                // Hosted, the app's window is open already, with the video's title.
                let hosted = ffi::remote_context_id().is_some();
                if !hosted && (SHOW_ERRORS.get().is_some_and(|s| *s) || ffi::window_visible()) {
                    show(brand::DISPLAY_NAME, None);
                }
                failed();
                c.error = Some(e);
                if c.no_account.is_some() {
                    say_notice(&c); // perhaps why
                }
            }
            Ok(mut r) => {
                repick(&mut r, &settings, &prefs, play_codec.as_deref(), c.language.as_deref());
                if let Some(has) = r.has_sound() {
                    sound_track(has);
                }
                let o = session_options(&settings, &prefs, c.volume, c.mute, start_s);
                say_about(&r); // first: the session knows better how long it is
                match Session::start(&r, &o) {
                    Ok(s) => {
                        let aspect = r.width.zip(r.height).filter(|_| !prefs.audio_only);
                        let aspect = aspect.map(|(w, h)| f64::from(w) / f64::from(h.max(1)));
                        show(&format!("{} — {}", r.title, brand::DISPLAY_NAME), aspect);
                        message(if prefs.audio_only { "Audio only" } else { "" });
                        c.session = Some(s);
                    }
                    Err(e) => {
                        failed();
                        c.error = Some(e)
                    }
                }
                if r.signin_expired {
                    c.no_account = Some(
                        "Your YouTube sign-in has expired. This video plays without your account, so it is not in your history.".into(),
                    );
                    c.offer_signin = true;
                } else if r.not_in_history {
                    c.no_account = Some("YouTube did not add this video to your history.".into());
                }
                c.resolved = Some(r);
                say_notice(&c);
            }
        }
    });
    Ok(status_of(&ctl().lock().unwrap()))
}

/// Start the loaded video again at `start_s` with a new pipeline, from the streams already resolved (the extractor does
/// not run again). Used after the end: resume, toggle and seek all land here then.
fn restart_locked(c: &mut Ctl, start_s: f64) -> Result<(), String> {
    restart_saying(c, start_s, None)
}

/// The same; `line` stays over the picture until the first frame.
fn restart_saying(c: &mut Ctl, start_s: f64, line: Option<&str>) -> Result<(), String> {
    let r = c.resolved.clone().ok_or("nothing to restart")?;
    crate::settings::log_line(
        "player.log",
        "player",
        &format!("restarting the stream at {start_s:.1} s ({})", r.video_format),
    );
    let (volume, mute) = c.session.as_ref().map(|s| s.volume()).unwrap_or((c.volume, c.mute));
    let carried = c.session.as_ref().map(|s| s.outputs());
    if let Some(s) = c.session.take() {
        drop(s); // stops the pipeline and releases the presenter first
    }
    let line = line.filter(|_| !c.prefs.audio_only); // no frame would take it away
    let mut o = session_options(&c.settings, &c.prefs, volume, mute, start_s);
    o.line_shown = line.is_some();
    if let Some(l) = line {
        message(l);
    }
    let s = Session::start(&r, &o)?;
    if let Some(o) = carried {
        s.add_outputs(o);
    }
    c.session = Some(s);
    c.start_s = start_s;
    if line.is_none() {
        message(if c.prefs.audio_only { "Audio only" } else { "" });
    }
    Ok(())
}

/// Ask YouTube (the extractor) for the video's streams, with the account when sign-in is on. None when play `generation`
/// was replaced or stopped before that.
fn ask_youtube(
    url: &str,
    settings: &Settings,
    prefs: &Prefs,
    codecs: &[String],
    generation: u64,
    mark_watched: bool,
) -> Option<Result<Resolved, String>> {
    // macOS may ask the person first, and waits: say so instead of "Loading…", unless another video took over.
    let current = || ctl().lock().unwrap().generation == generation;
    let asked = std::cell::Cell::new(false);
    let cookie = crate::signin::for_extractor(settings, || {
        if current() {
            asked.set(true);
            message(&crate::signin::asking_text());
        }
    });
    if !current() {
        return None; // replaced or stopped meanwhile: not resolved, so not in the account's history either
    }
    if asked.get() {
        message("Loading…");
    }
    let cookie = cookie.unwrap_or_else(|why| {
        crate::settings::log_line("player.log", "player", &format!("playing without the account: {why}"));
        let mut c = ctl().lock().unwrap();
        if c.generation == generation {
            c.no_account = Some("Playing without your account (not in your history): macOS did not allow the sign-in.".into());
            c.offer_signin = true; // which stores a cookie this build may read
        }
        None
    });
    let resolve = |cookies, mark_watched| {
        YtDlp(&settings.extractor).resolve(&Request {
            url,
            codecs,
            max_height: prefs.max_height(settings),
            max_fps: prefs.fps,
            cookies,
            mark_watched,
        })
    };
    let Some(cookie) = cookie else {
        let mut c = ctl().lock().unwrap();
        if settings.signin.enabled && c.generation == generation && c.no_account.is_none() {
            c.no_account =
                Some("You are not signed in to YouTube. This video plays without your account, so it is not in your history.".into());
            c.offer_signin = true;
        }
        drop(c);
        return Some(resolve(None, mark_watched));
    };
    let r = resolve(Some(&cookie), mark_watched);
    crate::signin::keep(&cookie);
    match r {
        Err(e) if start::no_stream_for_account(&e) && current() => {
            let line = format!("no stream for the account, asking without it: {e}");
            crate::settings::log_line("player.log", "player", &line);
            let r = resolve(None, false);
            let mut c = ctl().lock().unwrap();
            if r.is_ok() && c.generation == generation {
                c.account_refused = true;
                // yt-dlp reports the view before it looks for a stream, or not at all: it does not say which.
                c.no_account = Some(
                    "YouTube gave your account no stream that plays here. This video plays without it and may not be in your history."
                        .into(),
                );
            }
            Some(r)
        }
        r => Some(r),
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Sleep for `secs`, or until `current` says no.
fn pause_while(secs: f64, current: &dyn Fn() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
    while std::time::Instant::now() < until && current() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Wait until YouTube serves the chosen streams (start.rs); asked before that, it refuses them.
fn until_served(r: &Resolved, current: &dyn Fn() -> bool) {
    let secs = start::wait_s(r.available_at(), now_unix());
    if secs > 0 {
        let line = format!("YouTube serves this video in {secs} s (the time of its advertisement); waiting");
        crate::settings::log_line("player.log", "player", &line);
        pause_while(secs as f64, current);
    }
}

/// YouTube refuses an address of session `id` for good (engine.rs, which has closed its pipeline): go on elsewhere. In a
/// thread of its own, since the controller waits for the calling one to end. `at_s`: where the video was, once it played.
pub fn refused(id: u64, part: Part, at_s: Option<f64>, why: String) {
    std::thread::spawn(move || take_over(id, part, at_s, &why));
}

fn take_over(id: u64, part: Part, at_s: Option<f64>, why: &str) {
    let current = || ctl().lock().unwrap().session.as_ref().is_some_and(|s| s.id() == id);
    let mut c = ctl().lock().unwrap();
    if c.session.as_ref().is_none_or(|s| s.id() != id) {
        return; // another video, or a restart, took its place
    }
    let Some(r) = c.resolved.clone() else { return };
    c.start_s = at_s.unwrap_or(c.start_s);
    let at_s = c.start_s;
    let (mut settings, prefs, language) = (c.settings.clone(), c.prefs.clone(), c.language.clone());
    // An expired sign-in gives nothing, and with it YouTube refuses more (docs/watchdog.md). What YouTube refuses the
    // account it may serve without it, so a new answer is asked for that way.
    if r.signin_expired || r.signed_in || c.account_refused {
        settings.signin.enabled = false;
    }
    let (was_signed_in, not_in_history) = (r.signed_in, r.not_in_history);
    let what = match part {
        Part::Sound => "the sound of this video",
        Part::Picture if prefs.audio_only => "the sound of this video",
        Part::Picture => "this video",
    };
    let codecs = want_codecs(&settings, &prefs, c.play_codec.as_deref());
    let w = want(&codecs, &settings, &prefs, language.as_deref());
    let youtube = c.url.clone().filter(|u| matches!(link::source(u), Ok(Source::YouTube(_))));
    let who = if youtube.is_some() { "YouTube" } else { "The server" };
    let line = format!("{who} refused {what}. Trying again…");
    message(&line);
    let (next, how) = match (r.without_refused(part, &w), start::pause_before_answer(c.answers)) {
        (Some(other), _) => {
            drop(c);
            (Ok(other), "another_stream")
        }
        (None, Some(pause)) if youtube.is_some() => {
            c.answers += 1;
            let generation = c.generation;
            drop(c);
            pause_while(pause, &current);
            if !current() {
                return;
            }
            let url = youtube.unwrap_or_default();
            // The view is in the account's history already.
            let Some(new) = ask_youtube(&url, &settings, &prefs, &codecs, generation, false) else {
                return;
            };
            let new = new.map(|mut n| {
                n.repick(&w);
                n.signin_expired |= r.signin_expired; // left out of this answer, and of the next one
                n
            });
            (new, "new_addresses")
        }
        _ => {
            drop(c);
            (Err(why.to_string()), "given_up")
        }
    };
    if let Ok(r) = &next {
        until_served(r, &current);
    }
    let mut c = ctl().lock().unwrap();
    let Some((before, paused)) = c
        .session
        .as_ref()
        .filter(|s| s.id() == id)
        .map(|s| (s.recoveries(), s.is_user_paused()))
    else {
        return;
    };
    let gone_on = next.and_then(|r| {
        let (video, audio) = (r.video_format.clone(), r.audio_format.clone());
        if was_signed_in && !r.signed_in {
            c.account_refused = true;
            // The first answer put it there, before YouTube refused anything; yt-dlp offers no later moment.
            c.no_account = Some(match not_in_history {
                true => "YouTube refused this video to your account. It plays without it and is not in your history.".into(),
                false => "YouTube refused this video to your account. It plays on without it; your history has it already.".into(),
            });
        }
        c.resolved = Some(r);
        restart_saying(&mut c, at_s, Some(&line))?;
        Ok((video, audio))
    });
    match gone_on {
        Ok((video, audio)) => {
            let v = json!({
                "kind": "stream_refused", "trigger": "pipeline", "unix_s": now_unix(), "position_s": at_s, "error": why,
                "refused": if part == Part::Sound { "sound" } else { "picture" }, "went_on_with": how,
                "video_format": video, "audio_format": audio,
            });
            crate::settings::log_line("player.log", "player", &format!("{who} refused {what}; going on; {v}"));
            if let Some(s) = &c.session {
                s.note_recovery(before, v);
                if paused {
                    let _ = s.pause();
                }
            }
            say_notice(&c);
        }
        Err(e) => {
            let text = format!("{who} refused {what}: {e}");
            crate::settings::log_line("player.log", "player", &format!("playback failed: {text}"));
            c.refused = true;
            match &c.session {
                Some(s) => s.fail(text),
                None => c.error = Some(text),
            }
            failed_with(&format!("{who} refused {what}. Try again later."));
        }
    }
}

/// Restart the loaded video with the streams chosen now, where it is; paused stays paused.
fn restart_in_place(c: &mut Ctl) -> Result<(), String> {
    let s = c.session.as_ref().ok_or("nothing is playing")?;
    let paused = s.state() == State::Paused;
    let at = match s.state() {
        State::Ended => 0.0,
        // A session that has not reached its start position yet goes on from there, not from 0.
        _ => s.position().unwrap_or(0.0).max(c.start_s),
    };
    restart_locked(c, at)?;
    if paused && let Some(s) = &c.session {
        s.pause()?;
    }
    say_notice(c);
    Ok(())
}

/// The language the sound should play in, for this video only: one of its tracks', or "original". Without `language`
/// it changes nothing.
fn set_language(params: &Value) -> Result<Value, String> {
    let mut c = ctl().lock().unwrap();
    let Some(asked) = params.get("language").and_then(Value::as_str) else {
        return Ok(status_of(&c));
    };
    let mut r = c.resolved.clone().ok_or("no video is loaded")?;
    let language = find_track(&r.tracks(), asked)?;
    let before = (r.video_format.clone(), r.audio_format.clone());
    let (settings, prefs, pc) = (c.settings.clone(), c.prefs.clone(), c.play_codec.clone());
    if !repick(&mut r, &settings, &prefs, pc.as_deref(), Some(&language)) {
        return Err(format!("{} does not come at this quality or frame rate", language_name(&language)));
    }
    let same = before == (r.video_format.clone(), r.audio_format.clone());
    c.language = Some(language);
    c.resolved = Some(r);
    if same || c.session.is_none() {
        say_notice(&c); // a dub that plays already is a choice now
    } else {
        restart_in_place(&mut c)?;
    }
    Ok(status_of(&c))
}

/// The track `asked` names: "original", or a language as listed (any case).
fn find_track(tracks: &[Track], asked: &str) -> Result<String, String> {
    let found = match asked {
        "original" => tracks.iter().find(|t| t.kind == Some("original")),
        _ => tracks.iter().find(|t| t.language.eq_ignore_ascii_case(asked)),
    };
    found.map(|t| t.language.clone()).ok_or_else(|| {
        let listed: Vec<&str> = tracks.iter().map(|t| t.language.as_str()).collect();
        match listed.is_empty() {
            true => "this video lists no sound languages".to_string(),
            false => format!("this video's sound does not come in {asked}; it comes in {}", listed.join(", ")),
        }
    })
}

/// Apply changed playback options to the loaded video: volume and mute in place; the others pick the streams again
/// from the listed formats and restart at the current position (paused stays paused). Returns how each was applied.
fn apply_options(params: &Value) -> Result<Value, String> {
    let mut c = ctl().lock().unwrap();
    let changed = c.prefs.apply(params.get("options").unwrap_or(&json!({})))?;
    if changed.contains(&"codec") {
        c.play_codec = None; // the menu's codec replaces the one this video was asked with
    }
    let mut applied = serde_json::Map::new();
    let restart: Vec<&str> = changed.iter().copied().filter(|k| !crate::options::IN_PLACE.contains(k)).collect();
    if changed.contains(&"volume") || changed.contains(&"mute") {
        // Only what changed: a new volume leaves a video muted by its play request muted.
        let vol = changed.contains(&"volume").then_some(c.prefs.volume);
        let mute = changed.contains(&"mute").then_some(c.prefs.mute);
        c.volume = vol.unwrap_or(c.volume);
        c.mute = mute.unwrap_or(c.mute);
        sound(|s| (s.volume, s.muted) = (vol.unwrap_or(s.volume), mute.unwrap_or(s.muted)));
        if let Some(s) = &c.session {
            s.set_volume(vol, mute);
        }
    }
    for k in changed.iter().filter(|k| crate::options::IN_PLACE.contains(k)) {
        applied.insert(k.to_string(), json!(if c.session.is_some() { "now" } else { "next video" }));
    }
    if !restart.is_empty() {
        let live = c.session.is_some() && c.resolved.is_some();
        let mut fits = true;
        if live {
            let (settings, prefs, pc, lang) = (c.settings.clone(), c.prefs.clone(), c.play_codec.clone(), c.language.clone());
            if let Some(r) = c.resolved.as_mut() {
                fits = r.formats.is_empty() || repick(r, &settings, &prefs, pc.as_deref(), lang.as_deref());
            }
            restart_in_place(&mut c)?;
        }
        for k in restart {
            // Streams that would fit the new caps may not exist in the chosen language: this video keeps its own.
            let now = live && (fits || !["quality", "fps", "codec", "audio_only"].contains(&k));
            applied.insert(k.to_string(), json!(if now { "now" } else { "next video" }));
        }
    }
    let mut v = status_of(&c);
    v["applied"] = Value::Object(applied);
    Ok(v)
}

/// The system's default output changed: move the sound there, keeping the position. The audio sink alone is swapped
/// when it can be (a gap of tens of milliseconds); otherwise the stream restarts at its position.
extern "C" fn on_output_changed(device: u32) {
    std::thread::spawn(move || {
        let mut c = ctl().lock().unwrap();
        let Some(s) = &c.session else { return };
        if s.audio_device().as_deref() == Some(device.to_string().as_str()) {
            return; // already there
        }
        let name = ffi::audio_device_name(device).unwrap_or_default();
        match s.reroute_audio(device) {
            Ok(_) => {}
            Err(why) => {
                let from = s.audio_device();
                let t0 = std::time::Instant::now();
                let (paused, at) = (s.state() == State::Paused, s.position().unwrap_or(0.0));
                crate::settings::log_line(
                    "player.log",
                    "player",
                    &format!("sound: the default output is now {name} ({device}); restarting the stream there ({why})"),
                );
                if restart_locked(&mut c, at).is_ok()
                    && let Some(s) = &c.session
                {
                    if paused {
                        let _ = s.pause();
                    }
                    s.note_output_restart(from, device, t0.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
    });
}

/// Whether the loaded video has played to its end.
fn ended(c: &Ctl) -> bool {
    c.session.as_ref().is_some_and(|s| s.state() == State::Ended)
}

/// A clock for the presses of a jump.
fn now_s() -> f64 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Jump by `delta_s` seconds from where the video is, or add that to the jump under way (jump.rs): a later press leads to
/// one more seek once the keys rest, done by a thread that lives as long as the jump.
fn jump(params: &Value) -> Result<Value, String> {
    let by = params.get("delta_s").and_then(Value::as_f64).ok_or("jump needs delta_s")?;
    let held = params.get("held").and_then(Value::as_bool).unwrap_or(false);
    let mut c = ctl().lock().unwrap();
    let s = c.session.as_ref().ok_or("nothing is playing")?;
    let length = s.duration();
    // A video that is over is at its end, and one that has not reached its start position yet is as good as there.
    let at = match ended(&c) {
        true => length.unwrap_or(0.0),
        false => s.position().unwrap_or(0.0).max(c.start_s),
    };
    let first = c.jump.is_none();
    let Some(j) = Jump::press(c.jump.clone(), now_s(), at, length, by, held) else {
        return Ok(status_of(&c));
    };
    emit(json!({"event": "jump", "text": j.label(by), "forward": by > 0.0}));
    c.jump = Some(j);
    go_to_target(&mut c)?;
    if first {
        let generation = c.generation;
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let mut c = ctl().lock().unwrap();
                if c.generation != generation {
                    return; // another video, perhaps with a jump of its own
                }
                if c.jump.as_ref().is_none_or(|j| j.over(now_s())) {
                    c.jump = None;
                    return;
                }
                if let Err(e) = go_to_target(&mut c) {
                    crate::settings::log_line("player.log", "player", &format!("jump: {e}"));
                }
            }
        });
    }
    Ok(status_of(&c))
}

/// Do the seek the jump under way is due, if any.
fn go_to_target(c: &mut Ctl) -> Result<(), String> {
    let moving = c.session.as_ref().is_some_and(|s| s.is_seeking()) && !c.prefs.audio_only;
    let Some(to) = c.jump.as_mut().and_then(|j| j.due(now_s(), moving)) else {
        return Ok(());
    };
    if ended(c) {
        return restart_locked(c, to);
    }
    c.start_s = 0.0;
    c.session.as_ref().ok_or("nothing is playing")?.seek(to).map(|_| ())
}

fn with_session(f: impl FnOnce(&Session) -> Result<(), String>) -> Result<Value, String> {
    let c = ctl().lock().unwrap();
    let s = c.session.as_ref().ok_or("nothing is playing")?;
    f(s)?;
    Ok(status_of(&c))
}

/// Stop playback (the pipeline and the presenter are released in order) and end the process.
fn exit_now(code: i32) -> ! {
    {
        let mut c = ctl().lock().unwrap();
        stop_locked(&mut c);
        let _ = std::fs::remove_file(&c.socket);
    }
    std::process::exit(code)
}

/// Answer first, then exit.
fn exit_soon(code: i32) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        exit_now(code);
    });
}

pub fn handle(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let fail = |e: String| (-32000, e);
    match method {
        "play" => play(params).map_err(fail),
        "pause" => with_session(|s| s.pause()).map_err(fail),
        "resume" | "toggle" if ended(&ctl().lock().unwrap()) => {
            let mut c = ctl().lock().unwrap();
            restart_locked(&mut c, 0.0).map_err(fail)?;
            Ok(status_of(&c))
        }
        "resume" => with_session(|s| s.resume()).map_err(fail),
        "toggle" => with_session(|s| if s.is_playing() { s.pause() } else { s.resume() }).map_err(fail),
        "seek" => {
            let pos = params.get("position_s").and_then(Value::as_f64);
            let delta = params.get("delta_s").and_then(Value::as_f64);
            if pos.is_none() == delta.is_none() {
                return Err((-32602, "seek needs exactly one of position_s or delta_s".into()));
            }
            let mut c = ctl().lock().unwrap();
            if ended(&c) {
                let end = c.session.as_ref().and_then(|s| s.duration()).unwrap_or(0.0);
                let target = pos.unwrap_or(end + delta.unwrap_or(0.0)).clamp(0.0, (end - 0.5).max(0.0));
                restart_locked(&mut c, target).map_err(fail)?;
                return Ok(status_of(&c));
            }
            c.jump = None;
            c.start_s = 0.0; // from here on the position alone says where the video is
            drop(c);
            with_session(|s| {
                let target = pos.unwrap_or_else(|| s.position().unwrap_or(0.0) + delta.unwrap_or(0.0));
                s.seek(target).map(|_| ())
            })
            .map_err(fail)
        }
        "jump" => jump(params).map_err(fail),
        "volume" => {
            let vol = params.get("volume").and_then(Value::as_f64);
            let mute = params.get("mute").and_then(Value::as_bool);
            let mut c = ctl().lock().unwrap();
            if let Some(v) = vol {
                c.volume = v.clamp(0.0, 1.0);
                c.prefs.volume = c.volume; // so the next options change is compared with what plays
            }
            if let Some(m) = mute {
                c.mute = m;
                c.prefs.mute = m;
            }
            if let Some(s) = &c.session {
                s.set_volume(vol, mute);
            }
            let (volume, muted) = (c.volume, c.mute);
            sound(|s| (s.volume, s.muted) = (volume, muted));
            Ok(status_of(&c))
        }
        // Stopping ends this process: the app starts a new one for the next video.
        "stop" | "quit" => {
            exit_soon(0);
            Ok(json!({"quitting": true}))
        }
        "show" => {
            show("", None);
            Ok(status_of(&ctl().lock().unwrap()))
        }
        // Private (the app's video window): its size in points, backing scale and whether it is on screen.
        "view" => {
            let n = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            let on = params.get("on_screen").and_then(Value::as_bool).unwrap_or(false);
            ffi::remote_set_view(n("width"), n("height"), n("scale"), on);
            Ok(json!({"ok": true}))
        }
        // Private: the app's playback options changed (options.rs); applied to the loaded video.
        "options" => apply_options(params).map_err(fail),
        "audio_language" => set_language(params).map_err(fail),
        "status" => Ok(status_of(&ctl().lock().unwrap())),
        // Private (the app's cache): the loaded link and its resolved streams, addresses included.
        "resolved" => {
            let c = ctl().lock().unwrap();
            Ok(json!({"url": c.url, "resolved": c.resolved.as_ref().filter(|_| !c.refused), "refused": c.refused}))
        }
        _ => Err((-32601, format!("unknown method {method}"))),
    }
}

/// A control method handler: (method, params) to a result or a JSON-RPC error (code, message).
pub type Handler = fn(&str, &Value) -> Result<Value, (i64, String)>;

/// Serve newline-delimited JSON-RPC requests on one connection with `handler`.
pub fn serve_conn(stream: UnixStream, handler: Handler) {
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Err(e) => rpc::err(&Value::Null, -32700, e.to_string()),
            Ok(req) => {
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                match req.get("method").and_then(Value::as_str) {
                    None => rpc::err(&id, -32600, "no method"),
                    Some(m) => {
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        match handler(m, &params) {
                            Ok(r) => rpc::ok(&id, r),
                            Err((code, msg)) => rpc::err(&id, code, msg),
                        }
                    }
                }
            }
        };
        if writeln!(w, "{resp}").is_err() {
            break;
        }
    }
}

/// Listen on a socket only this user can open; refuses when another process already answers there.
pub fn bind(sock: &Path) -> Result<UnixListener, String> {
    if UnixStream::connect(sock).is_ok() {
        return Err(format!("the app is already running (socket {})", sock.display()));
    }
    let _ = std::fs::remove_file(sock);
    let l = UnixListener::bind(sock).map_err(|e| format!("cannot listen on {}: {e}", sock.display()))?;
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(l)
}

extern "C" fn on_window_event(event: i32, value: f64) {
    std::thread::spawn(move || {
        let _ = match event {
            ffi::EV_CLOSE => exit_now(0), // closing the window stops the video
            ffi::EV_QUIT => exit_now(EXIT_QUIT),
            ffi::EV_TOGGLE => handle("toggle", &json!({})),
            ffi::EV_SEEK_BY => handle("jump", &json!({"delta_s": value})),
            ffi::EV_SHAPE if ffi::remote_context_id().is_some() => {
                emit(json!({"event": "shape", "aspect": value}));
                Ok(Value::Null)
            }
            _ => Ok(Value::Null),
        };
    });
}

/// Run the player in this process (main thread) on a private socket. Returns only on a startup error. It ends when the
/// video stops, when its window closes, or when the app that started it goes away (its standard input closes).
pub fn run(settings: Settings, sock: PathBuf, show_errors: bool) -> Result<(), String> {
    let listener = bind(&sock)?;
    let _ = SHOW_ERRORS.set(show_errors);
    gstreamer::init().map_err(|e| format!("GStreamer: {e}"))?;
    let (w, h) = (settings.window.width.max(160), settings.window.height.max(90));
    let (volume, mute) = (settings.player.volume.clamp(0.0, 1.0), settings.player.mute);
    let settings_copy = settings.clone();
    let _ = CTL.set(Arc::new(Mutex::new(Ctl {
        settings,
        session: None,
        resolved: None,
        url: None,
        resolving: false,
        no_account: None,
        offer_signin: false,
        account_refused: false,
        generation: 0,
        error: None,
        volume,
        mute,
        socket: sock.clone(),
        prefs: Prefs {
            volume,
            mute,
            ..Prefs::from_settings(&settings_copy)
        },
        play_codec: None,
        language: None,
        start_s: 0.0,
        answers: 0,
        jump: None,
        refused: false,
    })));
    ffi::app_init(brand::DISPLAY_NAME, w, h, on_window_event, true);
    ffi::watch_default_output(on_output_changed);
    ffi::window_set_size(w, h);
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || serve_conn(s, handle));
        }
    });
    std::thread::spawn(|| {
        let mut sink = [0u8; 64];
        use std::io::Read;
        while std::io::stdin().read(&mut sink).is_ok_and(|n| n > 0) {}
        exit_now(0);
    });
    ffi::app_run();
    exit_now(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_shows_only_for_a_video_with_sound() {
        let s = |track, volume, muted| {
            Sound {
                track,
                volume,
                muted,
                said: None,
            }
            .state()
        };
        assert_eq!(s(Some(true), 1.0, false), Some("on"));
        assert_eq!(s(Some(true), 1.0, true), Some("off"));
        assert_eq!(s(Some(true), 0.0, false), Some("off"));
        assert_eq!(
            s(Some(false), 1.0, true),
            Some("no_track"),
            "muted, but there is nothing to turn on"
        );
        assert_eq!(s(None, 1.0, true), None, "not known yet");
    }

    #[test]
    fn a_language_is_found_by_its_code_or_as_the_original() {
        let t = |l: &str, kind| Track { language: l.into(), kind };
        let l = [t("en-US", Some("original")), t("pt-BR", Some("dubbed"))];
        assert_eq!(find_track(&l, "original").unwrap(), "en-US");
        assert_eq!(find_track(&l, "pt-br").unwrap(), "pt-BR");
        assert!(find_track(&l, "fr").unwrap_err().contains("en-US, pt-BR"));
        assert!(find_track(&[t("it", None)], "original").is_err(), "nothing is marked");
        assert!(find_track(&[], "en").is_err());
    }
}
