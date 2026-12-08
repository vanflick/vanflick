//! The app: the control socket, the Dock behaviour, search and the player process. AppKit runs on the main thread (for
//! the Dock icon and the app's window: a search field, a list of videos and a short hint); the socket runs on its own
//! threads.
//!
//! Playback runs in a separate player process (player.rs, the same binary), started for a video and ended when the
//! video stops or its window closes. A process gives back everything it held when it exits, which GStreamer cannot do
//! in place: its plugins, type system and caches stay for the life of a process, and the memory a video leaves behind is
//! too fragmented for malloc to return. So the app itself never loads GStreamer and stays at its idle footprint between
//! videos (docs/memory.md).
use crate::extractor::{MAX_RESULTS, SearchResult, YtDlp};
use crate::feeds::{self, FeedVideo};
use crate::settings::Settings;
use crate::{brand, ffi, link, locate, player, rpc};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Player {
    child: Child,
    /// Held open for the player's life: when the app goes away, the player sees end of input and exits.
    _stdin: ChildStdin,
    socket: PathBuf,
}

struct Ctl {
    player: Option<Player>,
    /// Why the last player ended, when it did not end because it was asked to.
    error: Option<String>,
    volume: f64,
    mute: bool,
    socket: PathBuf,
    config_dir: PathBuf,
    /// Streams resolved earlier in this session, by link and codec, kept until YouTube's addresses expire, so playing
    /// the same video again does not run the extractor again (fewer requests to YouTube).
    resolved_cache: Vec<(String, Value, u64)>,
    /// The cache key of the video the player has loaded.
    loaded_key: Option<String>,
    settings: Settings,
    /// Set to stop a running search when a video starts playing (the extractor never runs during playback).
    search_cancel: Option<Arc<AtomicBool>>,
    /// The watch links of the videos listed in the window, in order (for picking one by its row).
    listed: Vec<String>,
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
            "video_id": null, "position_s": null, "duration_s": null, "volume": c.volume, "muted": c.mute,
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
    }
    v["memory"] = memory;
    let tools = locate::tools(&c.settings.extractor);
    v["located"] = tools.to_json();
    v["yt_dlp"] = crate::ytdlp::status(&c.settings.extractor, &tools);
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
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = p.child.kill();
    let _ = p.child.wait();
    let _ = std::fs::remove_file(&p.socket);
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
        .spawn()
        .map_err(|e| format!("could not start the player: {e}"))?;
    let stdin = child.stdin.take().ok_or("no pipe to the player")?;
    let mut p = Player {
        child,
        _stdin: stdin,
        socket,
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
    let key = match &source {
        link::Source::YouTube(u) => Some(format!("{u} {codec}")),
        link::Source::Direct { .. } => None,
    };
    let mut c = ctl().lock().unwrap();
    // `mute` mutes this video only. The app's own mute changes only with the volume method (or the settings at start):
    // a muted test play once left every later video silent, clicked results included.
    let mute = play_mute(params, c.mute);
    c.error = None;
    if let Some(cancel) = c.search_cancel.take() {
        cancel.store(true, Relaxed); // a search still running stops now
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
    let now = now_unix();
    if let Some(k) = &key
        && let Some((_, r, _)) = c.resolved_cache.iter().find(|(ck, _, e)| ck == k && *e > now + 600)
    {
        fwd["resolved"] = r.clone();
    }
    c.loaded_key = key;
    let p = c.player.as_ref().expect("player started");
    player_call(p, "volume", json!({"volume": c.volume, "mute": mute}))?;
    player_call(p, "play", fwd)?;
    ffi::window_hide(); // the hint, if it was showing
    Ok(status_of(&c))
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
pub fn row_text(r: &SearchResult) -> String {
    let mut t = r.title.clone();
    if let Some(ch) = &r.channel {
        t.push_str(&format!("  ·  {ch}"));
    }
    if r.live {
        t.push_str("  ·  live");
    } else if let Some(d) = r.duration_s {
        t.push_str(&format!("  ·  {}", clock(d)));
    }
    t
}

/// Before an extractor job in the app (search, history, Watch Later): refuse while a video plays, so the extractor's
/// memory never stacks on playback, and register a flag that a video starting meanwhile sets to stop the job.
fn begin_extractor_job() -> Result<(Settings, Arc<AtomicBool>), String> {
    let mut c = ctl().lock().unwrap();
    if let Some(p) = &c.player {
        let state = player_call(p, "status", json!({}))
            .ok()
            .and_then(|s| s.get("state").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        if matches!(state.as_str(), "playing" | "stalled" | "loading" | "resolving") {
            return Err("this runs only while no video plays: pause or stop it first".into());
        }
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

/// Search YouTube with the extractor, as its own short-lived process. Refused while a video plays, so the extractor's
/// memory never stacks on top of playback; a video started during a search stops the search.
fn search(params: &Value) -> Result<Value, String> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .ok_or("search needs query")?
        .trim()
        .to_string();
    if query.is_empty() {
        return Err("search needs a query".into());
    }
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, MAX_RESULTS as u64) as u32;
    let show = params.get("show").and_then(Value::as_bool).unwrap_or(false);
    let (settings, cancel) = begin_extractor_job()?;
    if show {
        ffi::window_message("Searching…");
        show_window();
    }
    let res = YtDlp(&settings.extractor).search(&query, limit, Some(&cancel));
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
    if show || ffi::window_visible() {
        let lines: Vec<String> = results.iter().map(row_text).collect();
        ffi::library_set(Some(&query), &lines);
        ffi::window_message(if results.is_empty() { "No videos found" } else { "" });
    }
    c.listed = results.iter().map(|r| r.url.clone()).collect();
    Ok(json!({
        "query": query,
        "results": results,
        "extractor_ms": run.ms,
        "extractor_peak_mb": run.peak_mb.map(|m| (m * 10.0).round() / 10.0),
    }))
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
    let (v, videos) = feed_json(&dir, params)?;
    let mut c = ctl().lock().unwrap();
    if show || ffi::window_visible() {
        let lines: Vec<String> = videos
            .iter()
            .map(|x| format!("{}  ·  {}  ·  {}", x.title, x.channel, ago(x.published_unix)))
            .collect();
        ffi::library_set(Some(""), &lines);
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
    c.listed = videos.iter().map(|x| x.url.clone()).collect();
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
    let (settings, cancel) = begin_extractor_job()?;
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
    if show || ffi::window_visible() {
        let lines: Vec<String> = results.iter().map(row_text).collect();
        ffi::library_set(Some(""), &lines);
        ffi::window_message(if results.is_empty() { "Nothing here" } else { "" });
    }
    ctl().lock().unwrap().listed = results.iter().map(|r| r.url.clone()).collect();
    Ok(json!({"list": method, "results": results, "extractor_ms": run.ms}))
}

/// Play the video in the window's list at `row`.
fn pick(row: usize) {
    let url = ctl().lock().unwrap().listed.get(row).cloned();
    if let Some(url) = url {
        let _ = handle("play", &json!({"url": url}));
    }
}

fn forward(method: &str, params: &Value) -> Result<Value, String> {
    let c = ctl().lock().unwrap();
    let p = c.player.as_ref().ok_or("nothing is playing")?;
    player_call(p, method, params.clone())?;
    Ok(status_of(&c))
}

fn quit() {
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
                c.volume = v.clamp(0.0, 1.0);
            }
            if let Some(m) = params.get("mute").and_then(Value::as_bool) {
                c.mute = m;
            }
            if let Some(p) = &c.player {
                player_call(p, "volume", params.clone()).map_err(fail)?;
            }
            Ok(status_of(&c))
        }
        "stop" => {
            let mut c = ctl().lock().unwrap();
            stop_locked(&mut c);
            c.error = None;
            Ok(status_of(&c))
        }
        "status" => Ok(status_of(&ctl().lock().unwrap())),
        "schema" => Ok(rpc::schema()),
        "quit" => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(100)); // let the answer go out first
                quit();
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
                quit();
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
            let _ = handle("play", &json!({"url": url, "start_s": start}));
        }
        None => {
            let c = ctl().lock().unwrap();
            match &c.player {
                Some(p) => {
                    ffi::yield_activation(p.child.id());
                    let _ = player_call(p, "show", json!({}));
                }
                None => {
                    let dir = c.config_dir.clone();
                    // The hint is for an empty window: over a list (search results left from before) it covered the
                    // rows, so it is shown only when nothing is listed.
                    let empty = c.listed.is_empty();
                    drop(c);
                    ffi::window_message(if empty { copy_hint() } else { String::new() }.as_str());
                    show_window();
                    if has_subscriptions(&dir) {
                        let _ = handle("feed", &json!({"show": true}));
                    }
                }
            }
        }
    }
}

extern "C" fn on_window_event(event: i32, value: f64) {
    std::thread::spawn(move || match event {
        ffi::EV_QUIT => quit(),
        ffi::EV_SEARCH => {
            if let Some(q) = ffi::library_query() {
                let _ = handle("search", &json!({"query": q, "show": true}));
            }
        }
        ffi::EV_PICK => pick(value.max(0.0) as usize),
        ffi::EV_HISTORY => {
            let _ = handle("history", &json!({"show": true}));
        }
        ffi::EV_WATCH_LATER => {
            let _ = handle("watch_later", &json!({"show": true}));
        }
        ffi::EV_FEED => {
            let _ = handle("feed", &json!({"show": true}));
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
    use std::os::unix::process::CommandExt;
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
            // SAFETY: setpriority is async-signal-safe. Darwin's background band lowers CPU, disk and network priority.
            unsafe {
                cmd.pre_exec(|| {
                    libc::setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG);
                    Ok(())
                });
            }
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

/// setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG) from <sys/resource.h>.
const PRIO_DARWIN_PROCESS: i32 = 4;
const PRIO_DARWIN_BG: i32 = 0x1000;

/// Run the app in this process (main thread). Returns only on a startup error.
///
/// `bundled`: the binary runs from inside an app bundle, so a click on its Dock icon plays the copied link.
/// `dock_launch`: it was started with no command (from Finder or the Dock), so it reads the clipboard at launch too.
pub fn run(settings: Settings, sock: PathBuf, config_dir: PathBuf, bundled: bool, dock_launch: bool) -> Result<(), String> {
    let listener = player::bind(&sock)?;
    let _ = LAUNCH.set((bundled, dock_launch));
    let (w, h) = (settings.window.width.max(160), settings.window.height.max(90));
    let extractor_settings = settings.extractor.clone();
    let (volume, mute) = (settings.player.volume.clamp(0.0, 1.0), settings.player.mute);
    let _ = CTL.set(Arc::new(Mutex::new(Ctl {
        player: None,
        error: None,
        volume,
        mute,
        socket: sock.clone(),
        config_dir,
        resolved_cache: Vec::new(),
        loaded_key: None,
        settings,
        search_cancel: None,
        listed: Vec::new(),
    })));
    ffi::app_init(brand::DISPLAY_NAME, w, h, on_window_event, false);
    ffi::window_set_size(w, h);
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
}
