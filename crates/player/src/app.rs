//! The app: the control socket, the Dock behaviour, search and the player process. AppKit runs on the main thread (for
//! the Dock icon and the app's window: a search field, a list of videos and a short hint); the socket runs on its own
//! threads.
//!
//! Playback runs in a separate player process (player.rs, the same binary), started for a video and ended when the
//! video stops or its window closes. A process gives back everything it held when it exits, which GStreamer cannot do
//! in place: its plugins, type system and caches stay for the life of a process, and the memory a video leaves behind is
//! too fragmented for malloc to return. So the app itself never loads GStreamer and stays at its idle footprint between
//! videos (docs/memory.md).
//!
//! The video window is the app's too: the player renders into a Core Animation context that the app's window hosts
//! (presenter.m), so the menu bar, the Playback menu and the video's context menu belong to the app, a regular app.
//! The player says what to show as JSON lines on its standard output (read by `read_player_events`).
use crate::extractor::{MAX_RESULTS, SearchResult, YtDlp};
use crate::feeds::{self, FeedVideo};
use crate::options::Prefs;
use crate::rows::{FIELDS, Row};
use crate::settings::Settings;
use crate::table::{ListKind, MAX_ROWS, Table};
use crate::{brand, ffi, link, locate, player, rpc, ytsearch};
use serde_json::{Value, json};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Player {
    child: Child,
    /// Held open for the player's life: when the app goes away, the player sees end of input and exits.
    _stdin: ChildStdin,
    socket: PathBuf,
    /// The app's window shows this player's picture (else the player has a window of its own, the fallback).
    hosted: Arc<AtomicBool>,
}

struct Ctl {
    player: Option<Player>,
    /// Why the last player ended, when it did not end because it was asked to.
    error: Option<String>,
    /// The playback options (options.rs): volume, mute, quality and the rest, remembered in the state file.
    prefs: Prefs,
    socket: PathBuf,
    config_dir: PathBuf,
    /// Streams resolved earlier in this session, by link and codec, kept until YouTube's addresses expire, so playing
    /// the same video again does not run the extractor again (fewer requests to YouTube).
    resolved_cache: Vec<(String, Value, u64)>,
    /// The cache key of the video the player has loaded.
    loaded_key: Option<String>,
    settings: Settings,
    /// Set to stop a running extractor job (history, Watch Later, the extractor's search) when a video starts playing:
    /// the extractor never runs during playback. Search pages through curl are not stopped.
    search_cancel: Option<Arc<AtomicBool>>,
    /// The rows listed in the window (table.rs), found by video id; its generation counts the lists put in the window,
    /// so a page that loads after its list was replaced is dropped.
    table: Table,
    /// The search listed in the window, when the list is a search.
    window_search: Option<WindowSearch>,
    /// YouTube's visitor id from the last search answer, sent with the next request as a browser does (memory only).
    visitor: Option<String>,
}

static CTL: OnceLock<Arc<Mutex<Ctl>>> = OnceLock::new();
/// (running from inside an app bundle, started from Finder or the Dock with no command)
static LAUNCH: OnceLock<(bool, bool)> = OnceLock::new();
fn ctl() -> &'static Arc<Mutex<Ctl>> {
    CTL.get().expect("controller initialised")
}

fn player_call(p: &Player, method: &str, params: Value) -> Result<Value, String> {
    rpc::call(&p.socket, method, params, Duration::from_secs(10))
        .map_err(|e| e.unwrap_or_else(|| "the player process is not answering".into()))
}

/// The app's status: the player's own when a video is loaded, with the app's pid and both processes' memory.
fn status_of(c: &Ctl) -> Value {
    let idle = || {
        json!({
            "state": if c.error.is_some() { "error" } else { "idle" }, "error": c.error, "url": null, "title": null,
            "video_id": null, "position_s": null, "duration_s": null, "volume": c.prefs.volume, "muted": c.prefs.mute,
            "stream": null, "buffering": false, "hardware_decoder": false, "decoders": [], "frames": null, "audio": null,
            "stall": null, "stalls": 0, "last_stall": null, "recoveries": 0, "last_recovery": null, "window_id": null, "window_on_screen": false,
        })
    };
    let mut v = match &c.player {
        Some(p) => player_call(p, "status", json!({})).unwrap_or_else(|_| {
            let mut v = idle();
            v["state"] = json!("resolving"); // still starting
            v
        }),
        None => idle(),
    };
    let mut memory = player::memory();
    if let Some(p) = &c.player {
        v["player_pid"] = json!(p.child.id());
        memory["player"] = v.get("memory").cloned().unwrap_or(Value::Null);
        if p.hosted.load(Relaxed) {
            // The window is the app's: its number and visibility come from here.
            v["window_id"] = json!(ffi::video_window_id());
            v["window_on_screen"] = json!(ffi::video_view().3);
        }
    }
    v["options"] = c.prefs.to_json();
    v.as_object_mut().map(|o| o.remove("hosted"));
    v["memory"] = memory;
    let tools = locate::tools(&c.settings.extractor);
    v["located"] = tools.to_json();
    v["yt_dlp"] = crate::ytdlp::status(&c.settings.extractor, &tools);
    v["network"] = crate::net::status();
    v["pid"] = json!(std::process::id());
    v
}

/// One line in the app's log (`app.log`).
fn log(line: &str) {
    crate::settings::log_line("app.log", "app", line);
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Keep the player's resolved streams for the video it has loaded, while they stay valid for 10 more minutes.
fn remember_locked(c: &mut Ctl) {
    let (Some(p), Some(key)) = (&c.player, c.loaded_key.clone()) else {
        return;
    };
    let Ok(v) = player_call(p, "resolved", json!({})) else { return };
    let Ok(r) = serde_json::from_value::<crate::extractor::Resolved>(v["resolved"].clone()) else {
        return;
    };
    let expires = r.expires_at().unwrap_or(now_unix() + 3600);
    if expires > now_unix() + 600 {
        c.resolved_cache.retain(|(k, _, e)| *k != key && *e > now_unix() + 600);
        c.resolved_cache.push((key, v["resolved"].clone(), expires));
    }
}

/// Ask the player to stop and wait until its process is gone (it is killed if it does not exit within 3 s).
fn stop_locked(c: &mut Ctl) {
    remember_locked(c);
    c.loaded_key = None;
    let Some(mut p) = c.player.take() else { return };
    let _ = rpc::call(&p.socket, "stop", json!({}), Duration::from_secs(2));
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if p.child.try_wait().ok().flatten().is_some() {
            let _ = std::fs::remove_file(&p.socket);
            ffi::video_hide();
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = p.child.kill();
    let _ = p.child.wait();
    let _ = std::fs::remove_file(&p.socket);
    ffi::video_hide();
}

/// Counts players started, so the end of an old player's events never hides a newer player's video.
static PLAYER_GEN: AtomicU64 = AtomicU64::new(0);

/// The player's events (JSON lines on its standard output): show the video in the app's window, or a message over it.
/// When the player exits, its window goes away.
fn read_player_events(out: ChildStdout, generation: u64, hosted: Arc<AtomicBool>) {
    for line in std::io::BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        match v.get("event").and_then(Value::as_str) {
            Some("show") => {
                let ctx = v.get("context").and_then(Value::as_u64).unwrap_or(0) as u32;
                if ctx == 0 {
                    continue;
                }
                hosted.store(true, Relaxed);
                ffi::video_show(ctx, v.get("title").and_then(Value::as_str).unwrap_or(""));
                wake_view();
                std::thread::spawn(push_menu_state);
            }
            Some("message") => ffi::video_message(v.get("text").and_then(Value::as_str).unwrap_or("")),
            _ => {
                if let Some(e) = v.get("error").and_then(Value::as_str) {
                    log(&format!("player: {e}"));
                }
            }
        }
    }
    if PLAYER_GEN.load(Relaxed) == generation {
        ffi::video_hide();
        std::thread::spawn(push_menu_state);
    }
}

/// The video view changed (size, scale, on screen): the view thread tells the player, newest state only.
static VIEW: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn wake_view() {
    *VIEW.0.lock().unwrap() = true;
    VIEW.1.notify_one();
}

fn view_sender() {
    loop {
        {
            let mut dirty = VIEW.0.lock().unwrap();
            while !*dirty {
                dirty = VIEW.1.wait(dirty).unwrap();
            }
            *dirty = false;
        }
        let socket = {
            let c = ctl().lock().unwrap();
            c.player.as_ref().filter(|p| p.hosted.load(Relaxed)).map(|p| p.socket.clone())
        };
        let Some(socket) = socket else { continue };
        let (w, h, scale, on) = ffi::video_view();
        let _ = rpc::call(
            &socket,
            "view",
            json!({"width": w, "height": h, "scale": scale, "on_screen": on}),
            Duration::from_secs(2),
        );
    }
}

/// Start a player process on a private socket next to the app's and wait until it answers.
fn start_player(c: &Ctl) -> Result<Player, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let socket = c.socket.with_extension("player.sock");
    let _ = std::fs::remove_file(&socket);
    let mut cmd = Command::new(exe);
    // The player runs the extractor too: with the PATH that has its folder and Deno's, it finds both at once.
    cmd.env("PATH", &locate::tools(&c.settings.extractor).child_path);
    cmd.arg("player")
        .arg("--socket")
        .arg(&socket)
        .arg("--config-dir")
        .arg(&c.config_dir);
    if LAUNCH.get().is_some_and(|l| l.0) {
        cmd.arg("--show-errors");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start the player: {e}"))?;
    let stdin = child.stdin.take().ok_or("no pipe to the player")?;
    let stdout = child.stdout.take().ok_or("no pipe from the player")?;
    let hosted = Arc::new(AtomicBool::new(false));
    let generation = PLAYER_GEN.fetch_add(1, Relaxed) + 1;
    {
        let hosted = hosted.clone();
        std::thread::spawn(move || read_player_events(stdout, generation, hosted));
    }
    let mut p = Player {
        child,
        _stdin: stdin,
        socket,
        hosted,
    };
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        if rpc::call(&p.socket, "status", json!({}), Duration::from_secs(2)).is_ok() {
            return Ok(p);
        }
        if let Ok(Some(s)) = p.child.try_wait() {
            return Err(format!("the player did not start ({s})"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = p.child.kill();
    let _ = p.child.wait();
    Err("the player did not start in time".into())
}

fn play(params: &Value) -> Result<Value, String> {
    let url = params.get("url").and_then(Value::as_str).ok_or("play needs url")?;
    let source = link::source(url)?;
    let codec = params.get("codec").and_then(Value::as_str).unwrap_or("auto");
    if !["auto", "vp9", "h264", "av1"].contains(&codec) {
        return Err(format!("unknown codec {codec}"));
    }
    // The cache keeps every stream the extractor listed, so one entry per link serves every codec and quality.
    let key = match &source {
        link::Source::YouTube(u) => Some(u.to_string()),
        link::Source::Direct { .. } => None,
    };
    let mut c = ctl().lock().unwrap();
    // `mute` mutes this video only. The app's own mute changes only with the volume method (or the settings at start):
    // a muted test play once left every later video silent, clicked results included.
    let mute = play_mute(params, c.prefs.mute);
    c.error = None;
    if let Some(cancel) = c.search_cancel.take() {
        cancel.store(true, Relaxed); // an extractor job still running stops now
    }
    // One player per video: a new video replaces the old one in the same player process, so its window stays.
    if c.player.as_mut().is_some_and(|p| p.child.try_wait().ok().flatten().is_some()) {
        stop_locked(&mut c);
    }
    if c.player.is_none() {
        let p = start_player(&c)?;
        c.player = Some(p);
    }
    remember_locked(&mut c); // the video being replaced
    let mut fwd = params.clone();
    fwd["mute"] = json!(mute);
    fwd["options"] = c.prefs.to_json();
    let now = now_unix();
    if let Some(k) = &key
        && let Some((_, r, _)) = c.resolved_cache.iter().find(|(ck, _, e)| ck == k && *e > now + 600)
    {
        fwd["resolved"] = r.clone();
    }
    c.loaded_key = key;
    let p = c.player.as_ref().expect("player started");
    player_call(p, "volume", json!({"volume": c.prefs.volume, "mute": mute}))?;
    player_call(p, "play", fwd)?;
    ffi::window_hide(); // the hint, if it was showing
    let v = status_of(&c);
    drop(c);
    std::thread::spawn(push_menu_state);
    Ok(v)
}

/// Change playback options (options.rs), remember them in the state file, and apply them to the loaded video:
/// volume and mute in place, the others by picking the streams again and restarting at the current position.
fn set_options(params: &Value) -> Result<Value, String> {
    let mut p = params.clone();
    let reset = p
        .as_object_mut()
        .and_then(|o| o.remove("reset"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut c = ctl().lock().unwrap();
    let changed = if reset {
        let base = Prefs::from_settings(&c.settings).to_json();
        c.prefs.apply(&base)?
    } else {
        c.prefs.apply(&p)?
    };
    let saved = c.prefs.save(&crate::options::state_path());
    if let Err(e) = &saved {
        log(&format!("could not save the playback options: {e}"));
    }
    let mut applied = json!({});
    // Back to hardware decoding: a new player process, because the software decoder's memory (about 190 MB at 1080p)
    // stays in the old one until it exits (docs/playback-options.md).
    if changed.contains(&"hw_decode") && c.prefs.hw_decode && c.player.is_some() {
        let st = status_of(&c);
        if let Some(url) = st.get("url").and_then(Value::as_str).map(str::to_string) {
            let at = st.get("position_s").and_then(Value::as_f64).unwrap_or(0.0);
            let muted = st.get("muted").and_then(Value::as_bool).unwrap_or(c.prefs.mute);
            stop_locked(&mut c);
            drop(c);
            play(&json!({"url": url, "start_s": at, "mute": muted}))?;
            c = ctl().lock().unwrap();
            for k in &changed {
                applied[*k] = json!("now");
            }
        }
    }
    if !changed.is_empty() && applied.as_object().is_some_and(|o| o.is_empty()) {
        match &c.player {
            Some(pl) => {
                let r = player_call(pl, "options", json!({"options": c.prefs.to_json()}))?;
                applied = r.get("applied").cloned().unwrap_or(json!({}));
            }
            None => {
                for k in &changed {
                    applied[*k] = json!("next video");
                }
            }
        }
    }
    let mut v = status_of(&c);
    v["changed"] = json!(changed);
    v["applied"] = applied;
    v["saved"] = json!(saved.is_ok());
    drop(c);
    std::thread::spawn(push_menu_state);
    Ok(v)
}

/// A command from the Playback menu or the video's context menu (presenter.m).
fn menu_command(cmd: &str) {
    match cmd {
        "menu:open" => {
            if !MENU_OPEN.swap(true, Relaxed) {
                std::thread::spawn(|| {
                    // Stats stay current while a menu is open; nothing runs while they are closed.
                    while MENU_OPEN.load(Relaxed) {
                        push_menu_state();
                        std::thread::sleep(Duration::from_secs(1));
                    }
                });
            }
        }
        "menu:close" => MENU_OPEN.store(false, Relaxed),
        _ if cmd.starts_with("pick:") => pick(&cmd[5..]),
        _ => {
            let current = ctl().lock().unwrap().prefs.to_json();
            if let Some((method, params)) = parse_command(cmd, &current) {
                if let Err((_, e)) = handle(&method, &params) {
                    log(&format!("{cmd}: {e}"));
                }
                push_menu_state();
            }
        }
    }
}

static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// A menu command as a control method: "toggle", "seek:-10" (by seconds), "set:<option>=<value>" ("toggle" flips a
/// true/false option; numbers stay numbers).
fn parse_command(cmd: &str, current: &Value) -> Option<(String, Value)> {
    if cmd == "toggle" {
        return Some(("toggle".into(), json!({})));
    }
    if let Some(d) = cmd.strip_prefix("seek:") {
        return Some(("seek".into(), json!({"delta_s": d.parse::<f64>().ok()?})));
    }
    let (key, val) = cmd.strip_prefix("set:")?.split_once('=')?;
    let v = match val {
        "toggle" => json!(!current.get(key)?.as_bool()?),
        _ if matches!(key, "volume" | "speed") => json!(val.parse::<f64>().ok()?),
        _ => json!(val),
    };
    Some(("options".into(), json!({ key: v })))
}

extern "C" fn on_menu_command(cmd: *const std::ffi::c_char) {
    if cmd.is_null() {
        return;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(cmd) }.to_string_lossy().into_owned();
    std::thread::spawn(move || menu_command(&s));
}

/// Which codecs this Mac decodes in hardware (asked once; VideoToolbox answers without loading a decoder).
fn hw_codecs() -> &'static [(String, bool)] {
    static HW: OnceLock<Vec<(String, bool)>> = OnceLock::new();
    HW.get_or_init(|| {
        ["av1", "vp9", "h264"]
            .iter()
            .map(|c| (c.to_string(), player::hw_supported(c)))
            .collect()
    })
}

/// Send the menus their state: the options, titles that depend on this Mac, and the Stats lines.
fn push_menu_state() {
    let c = ctl().lock().unwrap();
    let st = c.player.as_ref().map(|_| status_of(&c));
    let state = menu_state(&c.prefs, &c.settings, st.as_ref(), hw_codecs());
    drop(c);
    ffi::menu_state(&state.to_string());
}

/// The menus' state (presenter.m `vf_menu_state`): {"loaded", "options", "titles": {command: title}, "stats": [lines]}.
fn menu_state(prefs: &Prefs, settings: &Settings, status: Option<&Value>, hw: &[(String, bool)]) -> Value {
    let hw_of = |c: &str| hw.iter().any(|(n, h)| n == c && *h);
    let auto = crate::player::codec_order_with(settings, None, &hw_of)
        .into_iter()
        .next()
        .unwrap_or_default();
    let name = |c: &str| match c {
        "av1" => "AV1",
        "vp9" => "VP9",
        "h264" => "H.264",
        _ => "",
    };
    // Measured (docs/memory.md): with hardware decoding VP9 takes the least memory, then H.264; AV1 costs
    // about 70 MB more. Software decoding costs CPU instead (docs/playback-options.md).
    let codec_title = |c: &str| match (c, hw_of(c)) {
        ("vp9", true) => "VP9 (hardware, lightest)".to_string(),
        ("av1", true) => "AV1 (hardware, more memory)".to_string(),
        (c, true) => format!("{} (hardware)", name(c)),
        (c, false) => format!("{} (software, more CPU)", name(c)),
    };
    let device = status.and_then(|s| s.pointer("/audio/device_name")).and_then(Value::as_str);
    let mut titles = json!({
        "set:quality=auto": format!("Auto (up to {}p)", settings.player.max_height),
        "set:fps=auto": "Auto (up to 60 fps)",
        "set:codec=auto": format!("Auto ({} on this Mac)", name(&auto)),
        "info:output": match device {
            Some(d) => format!("Output: System default ({d})"),
            None => "Output: System default".to_string(),
        },
    });
    for c in ["av1", "vp9", "h264"] {
        titles[format!("set:codec={c}")] = json!(codec_title(c));
    }
    json!({
        "loaded": status.is_some(),
        "options": prefs.to_json(),
        "titles": titles,
        "stats": status.map(stats_lines),
    })
}

/// The Stats lines: what status already knows, in words.
fn stats_lines(s: &Value) -> Vec<String> {
    let num = |p: &str| s.pointer(p).and_then(Value::as_f64);
    let text = |p: &str| s.pointer(p).and_then(Value::as_str);
    let mut l = vec![];
    let state = text("/state").unwrap_or("idle");
    match (num("/position_s"), num("/duration_s")) {
        (Some(p), Some(d)) => l.push(format!("{state}: {} of {}", clock(p), clock(d))),
        (Some(p), None) => l.push(format!("{state}: {}", clock(p))),
        _ => l.push(state.to_string()),
    }
    if s.pointer("/options/audio_only").and_then(Value::as_bool) == Some(true) {
        l.push("Video: off (audio only)".into());
    } else if let (Some(w), Some(h)) = (num("/stream/width"), num("/stream/height")) {
        let fps = num("/stream/fps").map(|f| format!(", {f:.0} fps")).unwrap_or_default();
        l.push(format!("Video: {w:.0}×{h:.0}{fps}, {}", text("/stream/vcodec").unwrap_or("?")));
    }
    if let Some(d) = s.get("decoders").and_then(Value::as_array).filter(|d| !d.is_empty()) {
        let names: Vec<&str> = d.iter().filter_map(Value::as_str).collect();
        let kind = if s.get("hardware_decoder").and_then(Value::as_bool) == Some(true) {
            "hardware"
        } else {
            "software"
        };
        l.push(format!("Decoder: {} ({kind})", names.join(", ")));
    }
    if let (Some(shown), Some(dropped)) = (num("/frames/displayed"), num("/frames/dropped")) {
        l.push(format!("Frames: {shown:.0} shown, {dropped:.0} dropped"));
    }
    let app = num("/memory/footprint_mb");
    let pl = num("/memory/player/footprint_mb");
    if let Some(a) = app {
        l.push(match pl {
            Some(p) => format!("Memory: app {a:.1} MB, player {p:.1} MB"),
            None => format!("Memory: app {a:.1} MB"),
        });
    }
    let level = match (num("/audio/level_db"), text("/audio/silent")) {
        (_, Some(why)) => format!("silent ({why})"),
        (Some(db), None) => format!("{db:.1} dB"),
        (None, None) => "no level yet".into(),
    };
    match text("/audio/device_name") {
        Some(d) => l.push(format!("Sound: {level} on {d}")),
        None => l.push(format!("Sound: {level}")),
    }
    let speed = num("/options/speed").unwrap_or(1.0);
    l.push(format!("Speed {speed}×, buffer {}", text("/options/buffer").unwrap_or("normal")));
    l
}

/// Whether a video starts muted: its play request's `mute` when given, else the app's mute.
fn play_mute(params: &Value, app_mute: bool) -> bool {
    params.get("mute").and_then(Value::as_bool).unwrap_or(app_mute)
}

/// "1:23:45" or "4:05" from seconds.
fn clock(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// One row of the window's list: title, channel and length.
pub fn row_text(r: &Row) -> String {
    let mut t = r.title().to_string();
    if let Some(ch) = &r.channel {
        t.push_str(&format!("  ·  {ch}"));
    }
    if r.live {
        t.push_str("  ·  live");
    } else if let Some(d) = r.duration_s.or(r.details.as_ref().and_then(|d| d.duration_s)) {
        t.push_str(&format!("  ·  {}", clock(f64::from(d))));
    } else if let Some((p, _)) = r.listed_published {
        t.push_str(&format!("  ·  {}", ago(p)));
    }
    t
}

/// The window's lines and video ids for the shown rows from position `from` on.
fn window_rows(t: &Table, from: usize) -> Vec<(String, String)> {
    (from..t.len())
        .filter_map(|p| t.row_at(p))
        .map(|r| (row_text(r), r.id.to_string()))
        .collect()
}

/// A row from the extractor's lists (its search, history, Watch Later).
fn row_of(r: &SearchResult) -> Row {
    Row {
        id: r.id.as_str().into(),
        title: r.title.as_str().into(),
        channel: r.channel.as_deref().map(Into::into),
        channel_id: r.channel_id.as_deref().map(Into::into),
        duration_s: r.duration_s.map(|d| d as u32),
        views: r.views,
        live: r.live,
        ..Default::default()
    }
}

/// A row from a channel's feed, which gives the exact publish time.
fn row_of_feed(v: &FeedVideo) -> Row {
    Row {
        id: v.id.as_str().into(),
        title: v.title.as_str().into(),
        channel: Some(v.channel.as_str().into()),
        channel_id: Some(v.channel_id.as_str().into()),
        listed_published: Some((v.published_unix, 0)),
        ..Default::default()
    }
}

/// Rows as a search answer gives them: the fields a list knows (rows.rs, source "search").
fn rows_json(rows: &[Row]) -> Value {
    let now = crate::rows::now_unix();
    let fields = crate::rows::list_fields();
    json!(rows.iter().map(|r| r.to_json(Some(&fields), now)).collect::<Vec<_>>())
}

/// Whether a video is playing or about to (paused and ended do not count).
fn playing_now(c: &Ctl) -> bool {
    let Some(p) = &c.player else { return false };
    let state = player_call(p, "status", json!({}))
        .ok()
        .and_then(|s| s.get("state").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    matches!(state.as_str(), "playing" | "stalled" | "loading" | "resolving")
}

/// Why an extractor job does not run now: it waits until no video plays.
fn waits_for_playback(what: &str) -> String {
    format!("{what} needs yt-dlp, which never runs while a video plays: pause or stop the video first")
}

/// Before an extractor job in the app (history, Watch Later, the extractor's search): refuse while a video plays, so
/// the extractor's memory never stacks on playback, and register a flag that a video starting meanwhile sets to stop
/// the job. `what` names the job in the refusal.
fn begin_extractor_job(what: &str) -> Result<(Settings, Arc<AtomicBool>), String> {
    let mut c = ctl().lock().unwrap();
    if playing_now(&c) {
        return Err(waits_for_playback(what));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    c.search_cancel = Some(cancel.clone());
    Ok((c.settings.clone(), cancel))
}

fn end_extractor_job(cancel: &Arc<AtomicBool>) {
    let mut c = ctl().lock().unwrap();
    if c.search_cancel.as_ref().is_some_and(|x| Arc::ptr_eq(x, cancel)) {
        c.search_cancel = None;
    }
}

/// Videos one search answer may ask for (the table's "Load up to 100 more").
const MAX_SEARCH_LIMIT: u64 = 100;
/// Pages fetched in one answer at most (with `limit`, or past pages that hold no new video).
const MAX_PAGES_PER_CALL: u32 = 10;

/// Where a search continues: `skip` videos into the page fetched by `token`, or by the query itself (the first page).
/// Written as "<skip>.<token>" or "<skip>~<query in hex>"; clients treat it as opaque.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    pub skip: usize,
    pub at: CursorAt,
}
#[derive(Debug, Clone, PartialEq)]
pub enum CursorAt {
    Token(String),
    Query(String),
}

impl Cursor {
    pub fn encode(&self) -> String {
        match &self.at {
            CursorAt::Token(t) => format!("{}.{t}", self.skip),
            CursorAt::Query(q) => format!("{}~{}", self.skip, q.bytes().map(|b| format!("{b:02x}")).collect::<String>()),
        }
    }
    pub fn decode(s: &str) -> Option<Cursor> {
        let i = s.find(['.', '~'])?;
        let skip = s[..i].parse().ok()?;
        let rest = &s[i + 1..];
        let at = if s.as_bytes()[i] == b'.' {
            ytsearch::valid_token(rest).then(|| CursorAt::Token(rest.to_string()))?
        } else {
            let bytes = (0..rest.len())
                .step_by(2)
                .map(|j| rest.get(j..j + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
                .collect::<Option<Vec<u8>>>()?;
            CursorAt::Query(String::from_utf8(bytes).ok().filter(|q| !q.trim().is_empty())?)
        };
        Some(Cursor { skip, at })
    }
}

/// The search listed in the window, so scrolling to its end can load the next page into it.
struct WindowSearch {
    query: String,
    next: Option<Cursor>,
    pages: u32,
    /// The list's generation when this search filled it; a page that comes back after the list changed is dropped.
    generation: u64,
}

/// Search YouTube: its search API through curl, one request per page of about 20 videos (ytsearch.rs), the extractor
/// only when the answer is not a search page. Pages are fetched while a video plays too (one request at a time, at
/// background priority); the extractor's search waits until no video plays, and says so.
///
/// What to fetch: `query` (the first page), `cursor` (the page an earlier answer's `next` points to), or `more` (the
/// next page of the search listed in the window). A page that continues the window's search is appended to the list,
/// without the videos already in it, until MAX_LISTED.
fn search(params: &Value) -> Result<Value, String> {
    let more = params.get("more").and_then(Value::as_bool).unwrap_or(false);
    let query = params.get("query").and_then(Value::as_str).map(str::trim).filter(|q| !q.is_empty());
    let cursor = params.get("cursor").and_then(Value::as_str);
    if [more, query.is_some(), cursor.is_some()].iter().filter(|x| **x).count() != 1 {
        return Err("search needs one of: query, cursor, more".into());
    }
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l.clamp(1, MAX_SEARCH_LIMIT) as usize);
    let show = params.get("show").and_then(Value::as_bool).unwrap_or(false);
    // Where to start, whether it continues the window's search, and the query when known.
    let (start, continues, known_query) = {
        let c = ctl().lock().unwrap();
        let window_next = c
            .window_search
            .as_ref()
            .and_then(|w| w.next.clone().map(|n| (n, w.query.clone(), w.generation)));
        if more {
            let (n, q, g) = window_next.ok_or("nothing more to load: the window lists no search with another page")?;
            (n, Some(g), Some(q))
        } else if let Some(cur) = cursor {
            let cur = Cursor::decode(cur).ok_or("not a search cursor (use an answer's next)")?;
            match window_next {
                Some((n, q, g)) if n == cur => (cur, Some(g), Some(q)),
                _ => {
                    let q = match &cur.at {
                        CursorAt::Query(q) => Some(q.clone()),
                        CursorAt::Token(_) => None,
                    };
                    (cur, None, q)
                }
            }
        } else {
            let q = query.expect("checked").to_string();
            (
                Cursor {
                    skip: 0,
                    at: CursorAt::Query(q.clone()),
                },
                None,
                Some(q),
            )
        }
    };
    // Search pages are small requests through curl, so they run during playback too: one at a time, at background
    // priority while a video plays (ytsearch.rs). Only the extractor's search waits until no video plays.
    let (settings, background) = {
        let c = ctl().lock().unwrap();
        (c.settings.clone(), playing_now(&c))
    };
    let cancel = Arc::new(AtomicBool::new(false));
    if show && continues.is_none() {
        ffi::window_message("Searching…");
        show_window();
    }
    // Videos the window's list holds already count as seen when this page continues it.
    let (visitor, known) = {
        let c = ctl().lock().unwrap();
        let known: std::collections::HashSet<Box<str>> = if continues.is_some() {
            c.table.ids().map(Into::into).collect()
        } else {
            Default::default()
        };
        (c.visitor.clone(), known)
    };
    let fetched = fetch_pages(&start, limit, visitor.as_deref(), &known, &cancel, background);
    drop(known);
    let (mut results, next, requests, ms, visitor) = match fetched {
        Ok(x) => x,
        // Not a search page (YouTube changed it): the extractor's search, first page only.
        Err(ytsearch::Error::Shape(why)) if continues.is_none() && start.skip == 0 && matches!(start.at, CursorAt::Query(_)) => {
            log(&format!("search page not read ({why}); using the extractor"));
            let q = known_query.clone().unwrap_or_default();
            return search_with_extractor(&settings, &q, limit.unwrap_or(20).min(MAX_RESULTS as usize) as u32, show);
        }
        Err(e) => {
            let e = e.to_string();
            log(&format!("search failed: {e}"));
            if continues.is_some() {
                ffi::library_footer(Some(&format!("Could not load more: {e}")), false);
            } else if show {
                ffi::window_message(&format!("The search failed: {e}"));
            }
            return Err(e);
        }
    };
    let mut c = ctl().lock().unwrap();
    if visitor.is_some() {
        c.visitor = visitor;
    }
    let mut next = next;
    let appended = continues.is_some_and(|g| g == c.table.generation && c.window_search.is_some());
    if appended {
        let capped;
        (results, next, capped) = take_new(&c.table, results, next);
        let shown_before = c.table.len();
        c.table.append(results.clone());
        let w = c.window_search.as_mut().expect("checked");
        w.next = next.clone();
        w.pages += 1;
        ffi::library_append(&window_rows(&c.table, shown_before));
        set_footer(&c, next.is_some(), capped);
    } else if continues.is_some() {
        // The list changed while this page loaded (another search, a feed): the page is not wanted any more.
        return Err("the window's list changed while the page loaded".into());
    } else if show || ffi::window_visible() {
        // A new list in the window. A search that is not shown leaves the window's list (and its rows) as they are.
        let q = known_query.clone().unwrap_or_default();
        replace_list(&mut c, ListKind::Search(q.clone()), results.clone());
        c.window_search = Some(WindowSearch {
            query: q.clone(),
            next: next.clone(),
            pages: 1,
            generation: c.table.generation,
        });
        ffi::library_set(Some(&q), &window_rows(&c.table, 0));
        ffi::window_message(if results.is_empty() { "No videos found" } else { "" });
        if !results.is_empty() {
            set_footer(&c, next.is_some(), false);
        }
    }
    let page = match (appended, &start.at) {
        (true, _) => c.window_search.as_ref().map(|w| w.pages),
        (false, CursorAt::Query(_)) if start.skip == 0 => Some(1),
        _ => None,
    };
    Ok(json!({
        "query": known_query,
        "results": rows_json(&results),
        "next": next.map(|n| n.encode()),
        "page": page,
        "listed": c.table.loaded(),
        "requests": requests,
        "search_ms": ms,
        "source": "youtube",
    }))
}

/// The row under the list: a page can still be loaded (nothing shown until the end is near), the end, or the cap.
/// Scrolling loads more only in YouTube's order: while the list is sorted or filtered, new rows would land out of
/// order at its end, so the row says so instead (the table view's "Load 20 more" buttons do it on purpose).
fn set_footer(c: &Ctl, more: bool, capped: bool) {
    let sorted = !c.table.sort().is_empty() || !c.table.filter_text().is_empty();
    if capped {
        let t = format!("The first {MAX_ROWS} videos are listed; a narrower search finds others");
        ffi::library_footer(Some(&t), false);
    } else if more && sorted {
        let t = c.table.summary()["text"].as_str().unwrap_or_default().to_string();
        ffi::library_footer(Some(&format!("{t} · sorted or filtered: more results load on request")), false);
    } else if more {
        ffi::library_footer(None, true);
    } else {
        ffi::library_footer(Some("End of results"), false);
    }
}

/// What a page adds to the window's list: the videos it does not hold yet, up to MAX_ROWS. A full list, or a page with
/// nothing new, ends the paging (so a search that keeps returning the same videos cannot ask again and again). Returns
/// the videos to add, the cursor after them, and whether the cap ended it.
fn take_new(table: &Table, mut results: Vec<Row>, mut next: Option<Cursor>) -> (Vec<Row>, Option<Cursor>, bool) {
    results.retain(|r| !table.contains(&r.id));
    let room = MAX_ROWS.saturating_sub(table.loaded());
    let capped = results.len() > room || (results.len() == room && next.is_some());
    results.truncate(room);
    if capped || results.is_empty() {
        next = None;
    }
    (results, next, capped)
}

/// Fetch from `start` until `limit` videos (or one page with a video not in `known`, without a limit). Returns the
/// videos, the cursor after them, the request count, the time and YouTube's visitor id.
#[allow(clippy::type_complexity)]
fn fetch_pages(
    start: &Cursor,
    limit: Option<usize>,
    visitor: Option<&str>,
    known: &std::collections::HashSet<Box<str>>,
    cancel: &Arc<AtomicBool>,
    background: bool,
) -> Result<(Vec<Row>, Option<Cursor>, u32, u128, Option<String>), ytsearch::Error> {
    let t0 = Instant::now();
    let mut visitor = visitor.map(str::to_string);
    let mut at = start.at.clone();
    let mut skip = start.skip;
    let mut results: Vec<Row> = Vec::new();
    let mut requests = 0;
    loop {
        let want = match &at {
            CursorAt::Query(q) => ytsearch::Want::Query(q, None),
            CursorAt::Token(t) => ytsearch::Want::After(t),
        };
        let page = ytsearch::fetch(&want, visitor.as_deref(), Some(cancel), background)?;
        requests += 1;
        if page.visitor.is_some() {
            visitor = page.visitor;
        }
        let page_len = page.results.len();
        let mut taken = skip;
        for r in page.results.into_iter().skip(skip) {
            if limit.is_some_and(|l| results.len() >= l) {
                break;
            }
            taken += 1;
            if !known.contains(&r.id) && !results.iter().any(|x| x.id == r.id) {
                results.push(r);
            }
        }
        let next = if taken < page_len {
            Some(Cursor { skip: taken, at }) // the limit ended inside this page: continue inside it
        } else {
            page.next.map(|t| Cursor {
                skip: 0,
                at: CursorAt::Token(t),
            })
        };
        let done = match limit {
            Some(l) => results.len() >= l,
            None => !results.is_empty(),
        };
        match next {
            // Without a limit, a page of videos already listed is skipped, but only twice in a row.
            Some(n) if !done && requests < if limit.is_some() { MAX_PAGES_PER_CALL } else { 3 } => {
                skip = n.skip;
                at = n.at;
            }
            next => return Ok((results, next, requests, t0.elapsed().as_millis(), visitor)),
        }
    }
}

/// The extractor's search (yt-dlp's `ytsearch`), used when YouTube's answer is not a search page: one list, no paging.
fn search_with_extractor(settings: &Settings, query: &str, limit: u32, show: bool) -> Result<Value, String> {
    let (_, cancel) = begin_extractor_job("This search (YouTube's answer could not be read)").inspect_err(|e| {
        if show {
            ffi::window_message(e);
        }
    })?;
    let res = YtDlp(&settings.extractor).search(query, limit, Some(&cancel));
    end_extractor_job(&cancel);
    let mut c = ctl().lock().unwrap();
    let (results, run) = match res {
        Ok(r) => r,
        Err(e) => {
            log(&format!("search failed: {e}"));
            if crate::ytdlp::looks_like_youtube_change(&e) {
                crate::ytdlp::note_failure("search");
            }
            if show {
                ffi::window_message(&format!("The search failed: {e}"));
            }
            return Err(e);
        }
    };
    let rows: Vec<Row> = results.iter().map(row_of).collect();
    if show || ffi::window_visible() {
        replace_list(&mut c, ListKind::Search(query.to_string()), rows.clone());
        c.window_search = Some(WindowSearch {
            query: query.to_string(),
            next: None,
            pages: 1,
            generation: c.table.generation,
        });
        ffi::library_set(Some(query), &window_rows(&c.table, 0));
        ffi::window_message(if results.is_empty() { "No videos found" } else { "" });
    }
    Ok(json!({
        "query": query,
        "results": rows_json(&rows),
        "next": null,
        "page": 1,
        "listed": c.table.loaded(),
        "requests": null,
        "search_ms": run.ms,
        "source": "extractor",
        "extractor_ms": run.ms,
        "extractor_peak_mb": run.peak_mb.map(|m| (m * 10.0).round() / 10.0),
    }))
}

/// A new list in the window (a search, the feed, an account list): its rows, a new generation, no search to continue.
fn replace_list(c: &mut Ctl, kind: ListKind, rows: Vec<Row>) {
    c.table.replace(kind, rows);
    c.window_search = None;
}

/// "3 h ago", "2 d ago" from a time in seconds since 1970.
fn ago(unix: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(unix);
    let s = (now - unix).max(0);
    match s {
        0..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86400),
    }
}

/// New videos from the subscribed channels (the settings folder's `channels.d/`): each channel's public feed, read with
/// curl, nothing signed in. Returns the JSON answer and the videos.
pub fn feed_json(config_dir: &Path, params: &Value) -> Result<(Value, Vec<FeedVideo>), String> {
    let days = params.get("days").and_then(Value::as_u64).unwrap_or(7).clamp(1, 365) as u32;
    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 500) as usize;
    let subs = crate::settings::list(config_dir, "channel")?;
    let ids: Vec<String> = subs
        .iter()
        .filter_map(|e| e.get("channel_id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let channels = feeds::fetch_all(&ids);
    let videos = feeds::recent(&channels, days, limit);
    let v = json!({"days": days, "channels": channels, "videos": videos});
    Ok((v, videos))
}

fn feed(params: &Value) -> Result<Value, String> {
    let show = params.get("show").and_then(Value::as_bool).unwrap_or(false);
    let dir = ctl().lock().unwrap().config_dir.clone();
    let (v, videos) = feed_json(&dir, params).inspect_err(|e| {
        if show {
            ffi::window_message(&format!("New videos could not be listed: {e}"));
            show_window();
        }
    })?;
    let mut c = ctl().lock().unwrap();
    if show || ffi::window_visible() {
        // The links behind the rows change only with the rows: a list that is not shown leaves both as they were, so a
        // click on a row always plays that row's video.
        replace_list(&mut c, ListKind::Feed, videos.iter().map(row_of_feed).collect());
        ffi::library_set(Some(""), &window_rows(&c.table, 0));
        let msg = if v["channels"].as_array().is_none_or(|a| a.is_empty()) {
            format!("No subscriptions yet: {} add channel --url <channel address>", brand::COMMAND)
        } else if videos.is_empty() {
            "No new videos".to_string()
        } else {
            String::new()
        };
        ffi::window_message(&msg);
        if show {
            show_window();
        }
    }
    Ok(v)
}

/// Whether any channel is subscribed (one file in `channels.d/` is enough).
fn has_subscriptions(dir: &Path) -> bool {
    crate::settings::list(dir, "channel").is_ok_and(|l| !l.is_empty())
}

/// History or Watch Later with the sign-in cookie, like search: the extractor as its own process, never while a video
/// plays, and only when sign-in is on and a cookie is stored.
fn account_list(method: &str, params: &Value) -> Result<Value, String> {
    let (url, title) = match method {
        "history" => ("https://www.youtube.com/feed/history", "History"),
        _ => ("https://www.youtube.com/playlist?list=WL", "Watch Later"),
    };
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, MAX_RESULTS as u64) as u32;
    let show = params.get("show").and_then(Value::as_bool).unwrap_or(false);
    let (settings, cancel) = begin_extractor_job(title).inspect_err(|e| {
        if show {
            ffi::window_message(e);
            show_window();
        }
    })?;
    if let Some(why) = crate::signin::unavailable(&settings) {
        end_extractor_job(&cancel);
        if show {
            ffi::window_message(&why);
            show_window();
        }
        return Err(why);
    }
    if show {
        ffi::window_message(&format!("Loading {title}…"));
        show_window();
    }
    let res = match crate::signin::for_extractor(&settings) {
        Some(cookie) => YtDlp(&settings.extractor).account_list(url, limit, cookie.as_str(), Some(&cancel)),
        None => Err("no cookie stored".into()),
    };
    end_extractor_job(&cancel);
    let (results, run) = res.inspect_err(|e| {
        log(&format!("{title} failed: {e}"));
        if crate::ytdlp::looks_like_youtube_change(e) {
            crate::ytdlp::note_failure("account list");
        }
        if show {
            ffi::window_message(&format!("{title} could not be loaded: {e}"));
        }
    })?;
    let rows: Vec<Row> = results.iter().map(row_of).collect();
    if show || ffi::window_visible() {
        let mut c = ctl().lock().unwrap();
        let kind = if method == "history" {
            ListKind::History
        } else {
            ListKind::WatchLater
        };
        replace_list(&mut c, kind, rows.clone()); // with the rows only, as in feed
        ffi::library_set(Some(""), &window_rows(&c.table, 0));
        ffi::window_message(if results.is_empty() { "Nothing here" } else { "" });
    }
    Ok(json!({"list": method, "results": rows_json(&rows), "extractor_ms": run.ms}))
}

/// A request from the window, a menu or the Dock: nobody reads its answer, so a failure is logged (the method itself
/// says it in the window).
fn from_window(method: &str, params: &Value) {
    if let Err((_, e)) = handle(method, params) {
        log(&format!("{method} from the window: {e}"));
    }
}

/// Play a video of the window's list, named by its id (never by its row: the list may have changed since it was shown).
fn pick(id: &str) {
    let url = ctl().lock().unwrap().table.row(id).map(Row::url);
    match url {
        Some(url) => from_window("play", &json!({"url": url})),
        None => log(&format!("pick: {id} is no longer listed")),
    }
}

/// Show the table's rows in the window's list again (after its sort or filter changed), keeping the search field.
fn show_table(c: &Ctl) {
    if c.table.kind.is_none() {
        return;
    }
    ffi::library_set(None, &window_rows(&c.table, 0));
    let more = c
        .window_search
        .as_ref()
        .is_some_and(|w| w.next.is_some() && w.generation == c.table.generation);
    if c.table.loaded() > 0 {
        set_footer(c, more, c.table.is_full() && more);
    }
}

/// How the table is set up: the list, columns, sort, filter, what is fetched only while used, the summary and every
/// field.
fn table_state(t: &Table) -> Value {
    let mut v = t.view_json();
    v["columns"] = json!(
        t.columns()
            .iter()
            .map(|c| {
                let f = &FIELDS[c.field];
                let mut o = json!({"field": f.name, "title": f.title});
                if let Some(w) = c.width {
                    o["width"] = json!(w);
                }
                o
            })
            .collect::<Vec<_>>()
    );
    v["list"] = t.kind.as_ref().map_or(Value::Null, ListKind::to_json);
    v["on_demand"] = json!(t.on_demand_sources().iter().map(|s| s.name()).collect::<Vec<_>>());
    v["summary"] = t.summary();
    v["fields"] = crate::rows::fields_json();
    v
}

/// The `table` method: set any of sort, filter, columns and visible, or resort; all checked before anything changes.
fn table_method(params: &Value) -> Result<Value, String> {
    let sort = params.get("sort").map(crate::table::parse_sort).transpose()?;
    let columns = params.get("columns").map(crate::table::parse_columns).transpose()?;
    let filter = params.get("filter").map(|f| f.as_str().ok_or("filter must be text")).transpose()?;
    if let Some(f) = filter {
        crate::filter::parse(f).map_err(|e| format!("filter: {e}"))?;
    }
    let visible = match params.get("visible") {
        Some(v) => match v.as_array().map(|a| a.iter().map(Value::as_u64).collect::<Option<Vec<u64>>>()) {
            Some(Some(a)) if a.len() == 2 => Some((a[0] as usize, a[1] as usize)),
            _ => return Err("visible is [first, last]".into()),
        },
        None => None,
    };
    let resort = params.get("resort").and_then(Value::as_bool).unwrap_or(false);
    let mut c = ctl().lock().unwrap();
    let reorder = sort.is_some() || filter.is_some() || resort;
    if let Some(cols) = columns {
        c.table.set_columns(cols);
    }
    if let Some(s) = sort {
        c.table.set_sort(s);
    }
    if let Some(f) = filter {
        c.table.set_filter(f).map_err(|e| format!("filter: {e}"))?;
    }
    if resort {
        c.table.resort();
    }
    if let Some((a, z)) = visible {
        c.table.set_visible(a, z);
    }
    if reorder {
        show_table(&c);
    }
    Ok(table_state(&c.table))
}

/// The `rows` method: shown rows from `offset`, as JSON values or cell texts.
fn rows_method(params: &Value) -> Result<Value, String> {
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100).clamp(1, MAX_ROWS as u64) as usize;
    let cells = params.get("cells").and_then(Value::as_bool).unwrap_or(false);
    let c = ctl().lock().unwrap();
    let fields: Vec<usize> = match params.get("fields").and_then(Value::as_array) {
        Some(a) => a
            .iter()
            .map(|n| n.as_str().and_then(crate::rows::field).ok_or_else(|| format!("unknown field {n}")))
            .collect::<Result<_, _>>()?,
        None => {
            let mut f: Vec<usize> = c.table.columns().iter().map(|c| c.field).collect();
            for n in ["id", "url"] {
                let i = crate::rows::field(n).expect("a field");
                if !f.contains(&i) {
                    f.push(i);
                }
            }
            f
        }
    };
    let now = crate::rows::now_unix();
    let rows: Vec<Value> = (offset..c.table.len().min(offset + limit))
        .filter_map(|p| c.table.row_at(p))
        .map(|r| {
            if cells {
                json!(
                    fields
                        .iter()
                        .map(|&f| crate::rows::cell_text(&r.get(f, now), FIELDS[f].kind))
                        .collect::<Vec<_>>()
                )
            } else {
                r.to_json(Some(&fields), now)
            }
        })
        .collect();
    Ok(json!({
        "rows": rows,
        "offset": offset,
        "fields": fields.iter().map(|&f| FIELDS[f].name).collect::<Vec<_>>(),
        "summary": c.table.summary(),
    }))
}

/// The `copy` method: rows as tab-separated text for a spreadsheet.
fn copy_method(params: &Value) -> Result<Value, String> {
    let c = ctl().lock().unwrap();
    let ids: Vec<String> = if params.get("all").and_then(Value::as_bool) == Some(true) {
        c.table.shown().map(|r| r.id.to_string()).collect()
    } else {
        params
            .get("ids")
            .and_then(Value::as_array)
            .ok_or("copy needs ids or all")?
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or("ids are video ids"))
            .collect::<Result<_, _>>()?
    };
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let text = c.table.copy(&refs);
    Ok(json!({"rows": text.lines().count().saturating_sub(1), "text": text}))
}

fn forward(method: &str, params: &Value) -> Result<Value, String> {
    let c = ctl().lock().unwrap();
    let p = c.player.as_ref().ok_or("nothing is playing")?;
    player_call(p, method, params.clone())?;
    Ok(status_of(&c))
}

fn quit(why: &str) {
    log(&format!("quitting: {why}"));
    {
        let mut c = ctl().lock().unwrap();
        stop_locked(&mut c);
        let _ = std::fs::remove_file(&c.socket);
    }
    ffi::app_quit();
}

pub fn handle(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let fail = |e: String| (-32000, e);
    match method {
        "play" => play(params).map_err(fail),
        "search" => search(params).map_err(fail),
        "feed" => feed(params).map_err(fail),
        "history" | "watch_later" => account_list(method, params).map_err(fail),
        "pause" | "resume" | "toggle" => forward(method, params).map_err(fail),
        "seek" => {
            let pos = params.get("position_s").and_then(Value::as_f64);
            let delta = params.get("delta_s").and_then(Value::as_f64);
            if pos.is_none() == delta.is_none() {
                return Err((-32602, "seek needs exactly one of position_s or delta_s".into()));
            }
            forward(method, params).map_err(fail)
        }
        "volume" => {
            let mut c = ctl().lock().unwrap();
            if let Some(v) = params.get("volume").and_then(Value::as_f64) {
                c.prefs.volume = v.clamp(0.0, 1.0);
            }
            if let Some(m) = params.get("mute").and_then(Value::as_bool) {
                c.prefs.mute = m;
            }
            if let Err(e) = c.prefs.save(&crate::options::state_path()) {
                log(&format!("could not save the playback options: {e}"));
            }
            if let Some(p) = &c.player {
                player_call(p, "volume", params.clone()).map_err(fail)?;
            }
            let v = status_of(&c);
            drop(c);
            std::thread::spawn(push_menu_state);
            Ok(v)
        }
        "options" => set_options(params).map_err(fail),
        "table" => table_method(params).map_err(fail),
        "rows" => rows_method(params).map_err(fail),
        "copy" => copy_method(params).map_err(fail),
        "stop" => {
            let mut c = ctl().lock().unwrap();
            stop_locked(&mut c);
            c.error = None;
            let v = status_of(&c);
            drop(c);
            std::thread::spawn(push_menu_state);
            Ok(v)
        }
        "status" => Ok(status_of(&ctl().lock().unwrap())),
        "schema" => Ok(rpc::schema()),
        "quit" => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(100)); // let the answer go out first
                quit("asked to (quit)");
            });
            Ok(json!({"quitting": true}))
        }
        _ => Err((-32601, format!("unknown method {method}"))),
    }
}

/// Notice a player that ended by itself: its window was closed (a normal stop), Q was pressed (quit the app too), or it
/// failed (kept as the error until the next play or stop).
fn watch_player() {
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let mut c = ctl().lock().unwrap();
        let Some(p) = c.player.as_mut() else { continue };
        let Ok(Some(status)) = p.child.try_wait() else { continue };
        let socket = p.socket.clone();
        c.player = None;
        let _ = std::fs::remove_file(&socket);
        match status.code() {
            Some(0) => {}
            Some(player::EXIT_QUIT) => {
                drop(c);
                quit("Q in the player's window");
                return;
            }
            _ => c.error = Some(format!("the player process ended unexpectedly ({status})")),
        }
    }
}

/// Show the app's window, building its search field and list the first time (not at start, which keeps idle low).
fn show_window() {
    ffi::library_enable();
    ffi::window_show(brand::DISPLAY_NAME);
}

/// The message shown when the app is clicked without a YouTube link on the clipboard.
pub fn copy_hint() -> String {
    format!("Copy a YouTube link, then click {}", brand::DISPLAY_NAME)
}

/// The Dock behaviour: play the YouTube link on the clipboard, replacing what plays; otherwise show a short hint when
/// idle, or just bring the video window forward when something is playing. Only the rebuilt link leaves the app.
fn clipboard_action() {
    match ffi::clipboard_text().and_then(|t| link::canonical(&t)) {
        Some(url) => {
            let start = link::start_seconds(&url);
            from_window("play", &json!({"url": url, "start_s": start}));
        }
        None => {
            let c = ctl().lock().unwrap();
            match &c.player {
                Some(p) if p.hosted.load(Relaxed) => ffi::video_front(),
                Some(p) => {
                    ffi::yield_activation(p.child.id());
                    let _ = player_call(p, "show", json!({}));
                }
                None => {
                    let dir = c.config_dir.clone();
                    // The hint is for an empty window: over a list (search results left from before) it covered the
                    // rows, so it is shown only when nothing is listed.
                    let empty = c.table.loaded() == 0;
                    drop(c);
                    ffi::window_message(if empty { copy_hint() } else { String::new() }.as_str());
                    show_window();
                    if has_subscriptions(&dir) {
                        from_window("feed", &json!({"show": true}));
                    }
                }
            }
        }
    }
}

extern "C" fn on_window_event(event: i32, value: f64) {
    if event == ffi::EV_VIDEO_VIEW {
        wake_view(); // frequent while resizing: no thread per event
        return;
    }
    std::thread::spawn(move || match event {
        ffi::EV_QUIT => quit("Quit in the menu or the Dock, or Q in the window"),
        // The video window's own keys and close button (the menus send the same through menu_command).
        ffi::EV_VIDEO_CLOSE => {
            from_window("stop", &json!({}));
        }
        ffi::EV_TOGGLE => {
            from_window("toggle", &json!({}));
        }
        ffi::EV_SEEK_BY => {
            from_window("seek", &json!({"delta_s": value}));
        }
        ffi::EV_SEARCH => {
            if let Some(q) = ffi::library_query() {
                from_window("search", &json!({"query": q, "show": true}));
            }
        }
        ffi::EV_MORE => {
            from_window("search", &json!({"more": true}));
        }
        ffi::EV_HISTORY => {
            from_window("history", &json!({"show": true}));
        }
        ffi::EV_WATCH_LATER => {
            from_window("watch_later", &json!({"show": true}));
        }
        ffi::EV_FEED => {
            from_window("feed", &json!({"show": true}));
        }
        ffi::EV_LAUNCHED if LAUNCH.get().is_some_and(|l| l.1) => clipboard_action(),
        ffi::EV_REOPEN if LAUNCH.get().is_some_and(|l| l.0) => clipboard_action(),
        _ => {} // the app's own window only shows the hint; closing it changes nothing
    });
}

/// Find the extractor and Deno once at start-up, so the first search does not wait for it, and say what was found.
fn locate_at_start(s: &crate::settings::Extractor) {
    let t = locate::tools(s);
    match (&t.extractor, &t.deno) {
        (Ok(e), Some(d)) => log(&format!(
            "extractor {} (found by {}), deno {} (found by {})",
            e.path.display(),
            e.via,
            d.path.display(),
            d.via
        )),
        (Ok(e), None) => log(&format!(
            "extractor {} (found by {}); deno not found, so YouTube extraction may fail",
            e.path.display(),
            e.via
        )),
        (Err(e), _) => log(e),
    }
}

/// Keeps the app's own copy of yt-dlp up to date (ytdlp.rs): every 15 s it reads the update state and the failure note
/// (two small files) and, when a check is due, runs `<command> yt-dlp update` as a child process at background priority
/// (low CPU, disk and network priority, so it never slows a search or a video) and waits for it. The download, the
/// checksum and the unpacking happen in that child, so none of it stays in the app's memory. With self-update off or an
/// extractor.command of the user's own, it only reads that program's version once, for status.
fn ytdlp_scheduler(s: crate::settings::Extractor, config_dir: PathBuf) {
    std::thread::sleep(Duration::from_secs(2)); // after start-up and the first request
    let Some(want) = crate::ytdlp::wanted(&s) else {
        if let Ok(f) = &locate::tools(&s).extractor {
            crate::ytdlp::remember_other_version(&f.path);
        }
        return;
    };
    let d = crate::ytdlp::dir();
    loop {
        let have = crate::ytdlp::own_exe(&s).is_some();
        if !have && let Ok(f) = &locate::tools(&s).extractor {
            crate::ytdlp::remember_other_version(&f.path); // the fallback in use until the copy is there
        }
        let st = crate::ytdlp::load_state(&d);
        if let Some(reason) = crate::ytdlp::due(now_unix(), &st, want, have, crate::ytdlp::failure_unix(&d)) {
            log(&format!("checking for a newer yt-dlp ({} channel, {reason})", want.name()));
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(brand::COMMAND));
            let mut cmd = Command::new(exe);
            cmd.args(["yt-dlp", "update", "--reason", reason, "--config-dir"])
                .arg(&config_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            crate::net::background(&mut cmd);
            match cmd.output() {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout);
                    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    let said = v
                        .get("result")
                        .or_else(|| v.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or("no answer");
                    log(&format!("yt-dlp update: {said}"));
                }
                Err(e) => log(&format!("could not run the yt-dlp update: {e}")),
            }
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

/// Run the app in this process (main thread). Returns only on a startup error.
///
/// `bundled`: the binary runs from inside an app bundle, so a click on its Dock icon plays the copied link.
/// `dock_launch`: it was started with no command (from Finder or the Dock), so it reads the clipboard at launch too.
pub fn run(settings: Settings, sock: PathBuf, config_dir: PathBuf, bundled: bool, dock_launch: bool) -> Result<(), String> {
    let listener = player::bind(&sock)?;
    let _ = LAUNCH.set((bundled, dock_launch));
    let (w, h) = (settings.window.width.max(160), settings.window.height.max(90));
    let extractor_settings = settings.extractor.clone();
    let prefs = Prefs::load(&crate::options::state_path(), Prefs::from_settings(&settings));
    let _ = CTL.set(Arc::new(Mutex::new(Ctl {
        player: None,
        error: None,
        prefs,
        socket: sock.clone(),
        config_dir,
        resolved_cache: Vec::new(),
        loaded_key: None,
        settings,
        search_cancel: None,
        table: Table::new(),
        window_search: None,
        visitor: None,
    })));
    ffi::app_init(brand::DISPLAY_NAME, w, h, on_window_event, false);
    ffi::window_set_size(w, h);
    ffi::set_command_handler(on_menu_command);
    std::thread::spawn(view_sender);
    let es = extractor_settings.clone();
    // The socket thread finds the extractor first (off the main thread, and without a thread of its own); requests wait
    // in the socket's queue meanwhile.
    std::thread::spawn(move || {
        locate_at_start(&es);
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || player::serve_conn(s, handle));
        }
    });
    std::thread::spawn(watch_player);
    let dir = ctl().lock().unwrap().config_dir.clone();
    std::thread::spawn(move || ytdlp_scheduler(extractor_settings, dir));
    ffi::app_run();
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_commands_become_control_methods() {
        let cur = Prefs::from_settings(&Settings::default()).to_json();
        let p = |c: &str| parse_command(c, &cur);
        assert_eq!(p("toggle"), Some(("toggle".into(), json!({}))));
        assert_eq!(p("seek:-10"), Some(("seek".into(), json!({"delta_s": -10.0}))));
        assert_eq!(p("set:quality=720"), Some(("options".into(), json!({"quality": "720"}))));
        assert_eq!(p("set:speed=1.5"), Some(("options".into(), json!({"speed": 1.5}))));
        assert_eq!(p("set:audio_only=toggle"), Some(("options".into(), json!({"audio_only": true}))));
        assert_eq!(p("set:hw_decode=toggle"), Some(("options".into(), json!({"hw_decode": false}))));
        assert_eq!(p("info:output"), None);
        assert_eq!(p("set:nothing=toggle"), None);
    }

    #[test]
    fn menu_state_names_hardware_codecs_and_stats() {
        let s = Settings::default();
        let hw = vec![("av1".to_string(), false), ("vp9".to_string(), true), ("h264".to_string(), true)];
        let st = json!({"state": "playing", "position_s": 61.0, "duration_s": 635.0,
            "stream": {"width": 1920, "height": 1080, "fps": 60.0, "vcodec": "vp09.00.41.08"},
            "decoders": ["vtdechw0"], "hardware_decoder": true, "frames": {"displayed": 3600, "dropped": 2},
            "memory": {"footprint_mb": 12.8, "player": {"footprint_mb": 40.2}},
            "audio": {"level_db": -12.04, "silent": null, "device_name": "Speakers"},
            "options": {"speed": 1.0, "buffer": "normal", "audio_only": false}});
        let m = menu_state(&Prefs::from_settings(&s), &s, Some(&st), &hw);
        assert_eq!(m["titles"]["set:codec=vp9"], "VP9 (hardware, lightest)");
        assert_eq!(m["titles"]["set:codec=av1"], "AV1 (software, more CPU)");
        assert_eq!(m["titles"]["set:codec=auto"], "Auto (VP9 on this Mac)");
        assert_eq!(m["titles"]["info:output"], "Output: System default (Speakers)");
        let lines: Vec<String> = serde_json::from_value(m["stats"].clone()).unwrap();
        assert_eq!(lines[0], "playing: 1:01 of 10:35");
        assert!(lines.contains(&"Video: 1920×1080, 60 fps, vp09.00.41.08".to_string()));
        assert!(lines.contains(&"Frames: 3600 shown, 2 dropped".to_string()));
        assert!(lines.contains(&"Sound: -12.0 dB on Speakers".to_string()));
        assert!(lines.contains(&"Memory: app 12.8 MB, player 40.2 MB".to_string()));
        assert_eq!(menu_state(&Prefs::from_settings(&s), &s, None, &hw)["loaded"], false);
    }

    #[test]
    fn a_muted_play_mutes_only_that_video() {
        // `play --mute` (a test, a script) does not carry over to the next video: a click on a result or the Dock sends
        // no mute, and plays with the app's own mute.
        assert!(play_mute(&json!({"url": "u", "mute": true}), false));
        assert!(!play_mute(&json!({"url": "u"}), false));
        assert!(!play_mute(&json!({"url": "u", "mute": false}), true));
        assert!(
            play_mute(&json!({"url": "u"}), true),
            "muted with the volume method: every video starts muted"
        );
    }

    #[test]
    fn cursors_round_trip_and_refuse_junk() {
        let t = Cursor {
            skip: 0,
            at: CursorAt::Token("EpMDEgZtYWhsZXIa_next-page%3D".into()),
        };
        assert_eq!(t.encode(), "0.EpMDEgZtYWhsZXIa_next-page%3D");
        assert_eq!(Cursor::decode(&t.encode()), Some(t));
        let q = Cursor {
            skip: 5,
            at: CursorAt::Query("mahler 5 \"Adagietto\" ü".into()),
        };
        assert_eq!(Cursor::decode(&q.encode()), Some(q));
        for junk in [
            "",
            "x.EpMDEgZtYWhsZXIa_next",
            "3",
            "3.short",
            "3~zz",
            "3~6",
            "3~",
            "1.EpMDEgZtYWhsZXIa next",
        ] {
            assert_eq!(Cursor::decode(junk), None, "{junk}");
        }
    }

    fn result(id: &str) -> Row {
        Row {
            id: id.into(),
            title: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_page_adds_only_new_videos_up_to_the_cap() {
        let next = Some(Cursor {
            skip: 0,
            at: CursorAt::Token("EpMDEgZtYWhsZXIa_next".into()),
        });
        let mut listed = Table::new();
        listed.replace(ListKind::Search("q".into()), vec![result("a"), result("b")]);
        let (r, n, capped) = take_new(&listed, vec![result("b"), result("c")], next.clone());
        assert_eq!(r.iter().map(|x| &*x.id).collect::<Vec<_>>(), ["c"]);
        assert!(n.is_some() && !capped);
        // Nothing new: the paging ends rather than asking again.
        let (r, n, capped) = take_new(&listed, vec![result("a")], next.clone());
        assert!(r.is_empty() && n.is_none() && !capped);
        // Near the cap: what fits, then the end.
        let mut full = Table::new();
        full.replace(
            ListKind::Search("q".into()),
            (0..MAX_ROWS - 1).map(|i| result(&format!("v{i}"))).collect(),
        );
        let (r, n, capped) = take_new(&full, vec![result("x"), result("y")], next.clone());
        assert_eq!(r.len(), 1);
        assert!(n.is_none() && capped);
        // Exactly full with no more pages is simply the end.
        let (r, n, capped) = take_new(&full, vec![result("x")], None);
        assert!(r.len() == 1 && n.is_none() && !capped);
    }
}
