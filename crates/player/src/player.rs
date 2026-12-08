//! The player process: the video window and one playback session, started by the app (app.rs) for a video and ended
//! when the video stops, so everything playback held (GStreamer's plugins and caches, the decoder service, the layer,
//! malloc's fragmented pages) goes back to the system with it. AppKit runs on the main thread; the app talks to this
//! process over a private control socket with the same methods as the public one.
use crate::engine::{Options, Session, State};
use crate::extractor::{Extractor, Request, Resolved, YtDlp};
use crate::link::{self, Source};
use crate::settings::Settings;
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
    generation: u64,
    error: Option<String>,
    volume: f64,
    mute: bool,
    socket: PathBuf,
}

static CTL: OnceLock<Arc<Mutex<Ctl>>> = OnceLock::new();
/// Show a message in the window when a video cannot be played even if the window is not open yet (Dock launches).
static SHOW_ERRORS: OnceLock<bool> = OnceLock::new();
/// Exit status that tells the app the person asked to quit (Q in the window), not just to stop.
pub const EXIT_QUIT: i32 = 3;
fn ctl() -> &'static Arc<Mutex<Ctl>> {
    CTL.get().expect("controller initialised")
}

/// Codecs to ask for: the requested one, or (auto) the settings order filtered to what this Mac decodes in hardware.
pub fn codec_order(settings: &Settings, requested: Option<&str>) -> Vec<String> {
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
        "state": "idle", "error": c.error, "url": c.url, "title": null, "video_id": null,
        "position_s": null, "duration_s": null, "volume": c.volume, "muted": c.mute,
        "stream": null, "buffering": false, "hardware_decoder": false, "decoders": [], "frames": null, "audio": null,
        "stall": null, "stalls": 0, "last_stall": null, "recoveries": 0, "last_recovery": null, "memory": memory(), "pid": std::process::id(), "window_id": ffi::window_id(), "window_on_screen": ffi::window_on_screen(),
    });
    if let Some(r) = &c.resolved {
        v["title"] = json!(r.title);
        v["video_id"] = json!(r.id);
        v["duration_s"] = json!(r.duration_s);
        v["stream"] = json!({
            "vcodec": r.vcodec, "video_format": r.video_format, "audio_format": r.audio_format,
            "width": r.width, "height": r.height, "fps": r.fps,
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
        v["volume"] = json!(vol);
        v["muted"] = json!(mute);
    } else if c.error.is_some() {
        v["state"] = json!("error");
    }
    v
}

fn stop_locked(c: &mut Ctl) {
    c.generation += 1;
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
    let (settings, mute) = {
        let mut c = ctl().lock().unwrap();
        stop_locked(&mut c);
        if let Some(m) = params.get("mute").and_then(Value::as_bool) {
            c.mute = m;
        }
        c.resolving = true;
        c.error = None;
        c.resolved = None;
        c.url = Some(url.clone());
        gen_now = c.generation;
        (c.settings.clone(), c.mute)
    };
    std::thread::spawn(move || {
        let codecs = codec_order(&settings, codec.as_deref());
        let res = match (cached, &source) {
            (Some(r), _) => Ok(r),
            (None, Source::Direct { uri, title }) => Ok(Resolved::direct(uri, title)),
            (None, Source::YouTube(u)) => {
                let cookie = crate::signin::for_extractor(&settings);
                YtDlp(&settings.extractor).resolve(&Request {
                    url: u,
                    codecs: &codecs,
                    max_height: settings.player.max_height,
                    cookies: cookie.as_ref().map(|c| c.as_str()),
                })
            }
        };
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
                if SHOW_ERRORS.get().is_some_and(|s| *s) || ffi::window_visible() {
                    ffi::window_message("This video could not be played.");
                    ffi::window_show(brand::DISPLAY_NAME);
                }
                c.error = Some(e)
            }
            Ok(r) => {
                let o = Options {
                    volume: c.volume,
                    mute,
                    lookahead_ms: settings.player.lookahead_ms,
                    start_s,
                    stall_after_s: settings.player.stall_after_s,
                };
                match Session::start(&r, &o) {
                    Ok(s) => {
                        ffi::window_message("");
                        ffi::window_show(&format!("{} — {}", r.title, brand::DISPLAY_NAME));
                        c.session = Some(s);
                    }
                    Err(e) => c.error = Some(e),
                }
                c.resolved = Some(r);
            }
        }
    });
    Ok(status_of(&ctl().lock().unwrap()))
}

/// Start the loaded video again at `start_s` with a new pipeline, from the streams already resolved (the extractor does
/// not run again). Used after the end: resume, toggle and seek all land here then.
fn restart_locked(c: &mut Ctl, start_s: f64) -> Result<(), String> {
    let r = c.resolved.clone().ok_or("nothing to restart")?;
    let (volume, mute) = c.session.as_ref().map(|s| s.volume()).unwrap_or((c.volume, c.mute));
    if let Some(s) = c.session.take() {
        drop(s); // stops the pipeline and releases the presenter first
    }
    let o = Options {
        volume,
        mute,
        lookahead_ms: c.settings.player.lookahead_ms,
        start_s,
        stall_after_s: c.settings.player.stall_after_s,
    };
    c.session = Some(Session::start(&r, &o)?);
    Ok(())
}

/// Whether the loaded video has played to its end.
fn ended(c: &Ctl) -> bool {
    c.session.as_ref().is_some_and(|s| s.state() == State::Ended)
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
            drop(c);
            with_session(|s| {
                let target = pos.unwrap_or_else(|| s.position().unwrap_or(0.0) + delta.unwrap_or(0.0));
                s.seek(target).map(|_| ())
            })
            .map_err(fail)
        }
        "volume" => {
            let vol = params.get("volume").and_then(Value::as_f64);
            let mute = params.get("mute").and_then(Value::as_bool);
            let mut c = ctl().lock().unwrap();
            if let Some(v) = vol {
                c.volume = v.clamp(0.0, 1.0);
            }
            if let Some(m) = mute {
                c.mute = m;
            }
            if let Some(s) = &c.session {
                s.set_volume(vol, mute);
            }
            Ok(status_of(&c))
        }
        // Stopping ends this process: the app starts a new one for the next video.
        "stop" | "quit" => {
            exit_soon(0);
            Ok(json!({"quitting": true}))
        }
        "show" => {
            ffi::window_show("");
            Ok(status_of(&ctl().lock().unwrap()))
        }
        "status" => Ok(status_of(&ctl().lock().unwrap())),
        // Private (the app's cache): the loaded link and its resolved streams, addresses included.
        "resolved" => {
            let c = ctl().lock().unwrap();
            Ok(json!({"url": c.url, "resolved": c.resolved}))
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
            ffi::EV_SEEK_BY => handle("seek", &json!({"delta_s": value})),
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
    let _ = CTL.set(Arc::new(Mutex::new(Ctl {
        settings,
        session: None,
        resolved: None,
        url: None,
        resolving: false,
        generation: 0,
        error: None,
        volume,
        mute,
        socket: sock.clone(),
    })));
    ffi::app_init(brand::DISPLAY_NAME, w, h, on_window_event, true);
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
