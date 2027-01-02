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
use crate::feeds::{self, FeedVideo, Loaded};
use crate::options::Prefs;
use crate::rows::{FIELDS, Row, Source};
use crate::settings::Settings;
use crate::table::{ListKind, MAX_ROWS, Table};
use crate::tableview::table;
use crate::{brand, ffi, link, locate, player, rpc, tableview, ytsearch};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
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
    /// The player process died: the play request that goes on where the video was (`resume`, Space).
    lost: Option<Value>,
    settings: Settings,
    /// The last volume above 0, which the sign over the picture turns back on.
    audible: f64,
    /// Set to stop a running extractor job (history, Watch Later, the extractor's search) when a video starts playing:
    /// the extractor never runs during playback. Search pages through curl are not stopped.
    search_cancel: Option<Arc<AtomicBool>>,
    /// Fetching the table's details (enrich.rs). The table itself has a lock of its own (tableview.rs), taken after
    /// this one and never the other way round.
    fetcher: Fetcher,
    /// The search listed in the window, when the list is a search.
    window_search: Option<WindowSearch>,
    /// The listed new videos, history or Watch Later reached the number asked for, so there may be more: said in the
    /// window, since those lists have no further pages.
    list_limit: Option<usize>,
    /// What of the window's list could not be loaded, for the line under the table.
    list_missing: Option<String>,
    /// YouTube's visitor id from the last search answer, sent with the next request as a browser does (memory only).
    visitor: Option<String>,
}

/// What the player was asked to play and where it is, as it says itself: kept here so that a player process that dies
/// does not take the place in the video with it. A lock of its own, held for a moment only.
struct Place {
    params: Value,
    at_s: f64,
}
static PLACE: Mutex<Option<Place>> = Mutex::new(None);
/// The loaded video is live, so it has no place to go on from elsewhere.
static LIVE: AtomicBool = AtomicBool::new(false);

impl Place {
    /// The play request that goes on from here.
    fn request(&self) -> Value {
        let mut p = self.params.clone();
        p["start_s"] = json!(self.at_s);
        p
    }
}

/// Something about the playing video changed that a play request can carry (null: back to the app's own choice).
fn place_set(key: &str, value: Value) {
    if let Some(p) = PLACE.lock().unwrap().as_mut() {
        p.params[key] = value;
    }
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
            "stream": null, "buffering": false, "hardware_decoder": false, "decoders": [], "frames": null, "audio": null, "sync": null, "sound": null, "loaded": null, "last_seek": null,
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
        if p.hosted.load(Relaxed) || ffi::video_window_id().is_some() {
            // The window is the app's: its number and visibility come from here.
            v["window_id"] = json!(ffi::video_window_id());
            v["window_on_screen"] = json!(ffi::video_view().3);
        }
    }
    v["resume_s"] = json!(c.lost.as_ref().map(|l| l["start_s"].clone()));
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
    if v["refused"] == true {
        c.resolved_cache.retain(|(k, _, _)| *k != key); // the next play asks for new addresses
        return;
    }
    let Ok(r) = serde_json::from_value::<crate::extractor::Resolved>(v["resolved"].clone()) else {
        return;
    };
    // Signed in, the answer is the account's (it can describe a private video): into the row only, never the cache.
    let cache = (!c.settings.signin.enabled).then(crate::cache::path);
    seed_from_play(&r, cache.as_deref());
    let expires = r.expires_at().unwrap_or(now_unix() + 3600);
    if expires > now_unix() + 600 {
        c.resolved_cache.retain(|(k, _, e)| *k != key && *e > now_unix() + 600);
        c.resolved_cache.push((key, v["resolved"].clone(), expires));
    }
}

/// Stop the video: its player process ends and its window closes.
fn stop_locked(c: &mut Ctl) {
    end_player(c);
    c.lost = None;
    tableview::set_playing(None);
    ffi::video_hide();
}

/// Ask the player to stop and wait until its process is gone (it is killed if it does not exit within 3 s). The video
/// window stays, for the next player.
fn end_player(c: &mut Ctl) {
    note_watched(crate::watched::end());
    remember_locked(c);
    c.loaded_key = None;
    let Some(mut p) = c.player.take() else { return };
    PLAYER_GEN.fetch_add(1, Relaxed); // what it still says is not shown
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

/// The watched list changed with the video that plays: so does its row, wherever it is listed.
fn note_watched(s: crate::watched::Stepped) {
    match s {
        Ok(None) => {}
        Ok(Some((id, w))) => update_row(&id, |r| r.watched = Some(Box::new(w))),
        Err(e) => log(&e),
    }
}

/// Counts players started and ended, so an old player's events never change a newer player's video.
static PLAYER_GEN: AtomicU64 = AtomicU64::new(0);

/// The player's events (JSON lines on its standard output): show the video in the app's window, its shape, or a message
/// over it.
fn read_player_events(out: ChildStdout, generation: u64, hosted: Arc<AtomicBool>) {
    for line in std::io::BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if PLAYER_GEN.load(Relaxed) != generation {
            break;
        }
        match v.get("event").and_then(Value::as_str) {
            Some("show") => {
                let ctx = v.get("context").and_then(Value::as_u64).unwrap_or(0) as u32;
                if ctx == 0 {
                    continue;
                }
                hosted.store(true, Relaxed);
                ffi::video_show(ctx, v["title"].as_str().unwrap_or(""), v["aspect"].as_f64());
                wake_view();
                std::thread::spawn(push_menu_state);
            }
            Some("shape") => ffi::video_shape(v["aspect"].as_f64().unwrap_or(0.0)),
            Some("at") => {
                if let Some(s) = v["position_s"].as_f64() {
                    note_watched(crate::watched::at(s, v["length_s"].as_f64().unwrap_or(0.0)));
                    if let Some(p) = PLACE.lock().unwrap().as_mut() {
                        p.at_s = s;
                    }
                    let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
                    if v.get("length_s").is_some() {
                        ffi::bar_at(s, n("length_s"), n("from_s"), n("to_s"));
                    }
                }
            }
            Some("jump") => ffi::video_jump(v["text"].as_str().unwrap_or(""), v["forward"] == true),
            Some("state") => {
                let state = v["state"].as_str().unwrap_or("");
                ffi::bar_state(state, v["speed"].as_f64().unwrap_or(1.0));
                note_watched(crate::watched::state(state));
            }
            Some("about") => {
                LIVE.store(v["live"] == true, Relaxed);
                ffi::bar_about(&v.to_string());
                crate::watched::about(&v);
            }
            Some("failed") => {
                tableview::set_playing(None);
                ffi::bar_state("", 1.0);
            }
            Some("message") => ffi::video_message(v.get("text").and_then(Value::as_str).unwrap_or("")),
            Some("notice") => {
                ffi::video_notice(v.get("text").and_then(Value::as_str), v["sound"] == true, v["signin"] == true);
            }
            Some("sound") => {
                ffi::video_sound(v.get("state").and_then(Value::as_str).unwrap_or(""));
                std::thread::spawn(push_menu_state); // the Mute item's tick
            }
            _ => {
                if let Some(e) = v.get("error").and_then(Value::as_str) {
                    log(&format!("player: {e}"));
                }
            }
        }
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
    let mut params = with_links_start(params);
    let codec = params.get("codec").and_then(Value::as_str).unwrap_or("auto").to_string();
    if !["auto", "vp9", "h264", "av1"].contains(&codec.as_str()) {
        return Err(format!("unknown codec {codec}"));
    }
    // The cache keeps every stream the extractor listed, so one entry per link serves every codec and quality.
    let key = match &source {
        link::Source::YouTube(u) => Some(u.to_string()),
        link::Source::Direct { .. } => None,
    };
    // The video's window says from now on what becomes of it; the results stay as they are.
    let id = key.as_deref().and_then(link::video_id);
    // `goes_on`: the same showing of the video, in a new player process (not for clients).
    let mut take = |k: &str| params.as_object_mut().and_then(|o| o.remove(k)) == Some(json!(true));
    let (resume, goes_on) = (take("resume"), take("goes_on"));
    let mut from = None;
    if let Some(id) = id.filter(|_| resume && params["start_s"].is_null()) {
        note_watched(crate::watched::flush()); // it may be the one that plays
        from = crate::watched::resume_at(id).inspect_err(|e| log(e)).ok().flatten();
        if let Some(s) = from {
            params["start_s"] = json!(s);
        }
    }
    let params = &params;
    let (title, aspect) = match (&source, id.and_then(|i| table().row(i).cloned())) {
        (_, Some(r)) => (r.title().to_string(), r.is_short().then_some(9.0 / 16.0)),
        (link::Source::Direct { title, .. }, None) => (title.clone(), None),
        _ => (String::new(), None),
    };
    let mut c = ctl().lock().unwrap();
    ffi::video_open(&window_title(&title), aspect);
    ffi::video_message(&match from {
        Some(s) => format!("Going on from {}…", crate::rows::clock_down(s)),
        None => "Loading…".into(),
    });
    tableview::set_playing(id); // before the player can say that it failed
    let started = start_video(&mut c, params, key.clone(), &title, goes_on);
    if started.is_err() {
        tableview::set_playing(None);
        ffi::video_message("This video could not be played.");
    }
    drop(c);
    std::thread::spawn(push_menu_state);
    started
}

/// A play request with the start time its link names (`&t=90`), when it names none itself.
fn with_links_start(params: &Value) -> Value {
    let mut p = params.clone();
    if p["start_s"].is_null()
        && let Some(s) = p["url"].as_str().and_then(link::canonical).and_then(|u| link::start_seconds(&u))
    {
        p["start_s"] = json!(s);
    }
    p
}

/// The video window's title for a video's.
fn window_title(title: &str) -> String {
    match title {
        "" => brand::DISPLAY_NAME.to_string(),
        t => format!("{t} — {}", brand::DISPLAY_NAME),
    }
}

/// Have the player play what `play` was given; `key` is the link in the cache of resolved streams.
fn start_video(c: &mut Ctl, params: &Value, key: Option<String>, title: &str, goes_on: bool) -> Result<Value, String> {
    // `mute` mutes this video only. The app's own mute changes only with the volume method (or the settings at start):
    // a muted test play once left every later video silent, clicked results included.
    let mute = play_mute(params, c.prefs.mute);
    c.error = None;
    c.lost = None;
    {
        let mut kept = params.clone();
        kept["mute"] = json!(mute);
        let at_s = params.get("start_s").and_then(Value::as_f64).unwrap_or(0.0);
        *PLACE.lock().unwrap() = Some(Place { params: kept, at_s });
        LIVE.store(false, Relaxed); // until the player knows better
        let id = key.as_deref().and_then(link::video_id);
        note_watched(crate::watched::begin(id, title, at_s, goes_on));
    }
    if let Some(cancel) = c.search_cancel.take() {
        cancel.store(true, Relaxed); // an extractor job still running stops now
    }
    // One player per video: a new video replaces the old one in the same player process, so its window stays.
    if c.player.as_mut().is_some_and(|p| p.child.try_wait().ok().flatten().is_some()) {
        end_player(c);
    }
    if c.player.is_none() {
        let p = start_player(c)?;
        c.player = Some(p);
    }
    remember_locked(c); // the video being replaced
    let mut fwd = params.clone();
    fwd["mute"] = json!(mute);
    fwd["options"] = c.prefs.to_json();
    let now = now_unix();
    // With sign-in on, only an answer for the account is used again: another one came without it (an expired sign-in,
    // Deny), and the person may have signed in since.
    let fits = |r: &Value| !c.settings.signin.enabled || r["signed_in"] == true;
    if let Some(k) = &key
        && let Some((_, r, _)) = c.resolved_cache.iter().find(|(ck, r, e)| ck == k && *e > now + 600 && fits(r))
    {
        fwd["resolved"] = r.clone();
    }
    c.loaded_key = key;
    let p = c.player.as_ref().expect("player started");
    player_call(p, "volume", json!({"volume": c.prefs.volume, "mute": mute}))?;
    player_call(p, "play", fwd)?;
    Ok(status_of(c))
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
    note_audible(&mut c);
    if changed.contains(&"mute") {
        place_set("mute", json!(c.prefs.mute));
    }
    if changed.contains(&"keep_on_top") {
        ffi::video_on_top(c.prefs.keep_on_top);
    }
    if changed.contains(&"remember_watched") {
        crate::watched::remember(c.prefs.remember_watched);
    }
    if changed.contains(&"codec") {
        place_set("codec", Value::Null); // the menu's codec replaces the one asked for this video
    }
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
            let chosen = st.pointer("/stream/audio_chosen").cloned();
            end_player(&mut c); // the window stays for the new one
            drop(c);
            play(&json!({"url": url, "start_s": at, "mute": muted, "audio_chosen": chosen, "goes_on": true}))?;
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
        _ if cmd.starts_with("pick:") => pick(&cmd[5..], None),
        _ if cmd.starts_with("begin:") => pick(&cmd[6..], Some(0.0)),
        // The video that plays, said under its title; or a row's, said above the table.
        "browser" => match handle("open_in_browser", &json!({})) {
            Ok(v) => {
                if let Some(note) = v["note"].as_str() {
                    ffi::video_notice(Some(note), false, false);
                }
            }
            Err((_, e)) => {
                log(&format!("{cmd}: {e}"));
                ffi::video_notice(Some(&e), false, false);
            }
        },
        _ if cmd.starts_with("browser:") => match handle("open_in_browser", &json!({"video": &cmd[8..]})) {
            Ok(v) => ffi::library_info(v["note"].as_str().unwrap_or("")),
            Err((_, e)) => {
                log(&format!("browser: {e}")); // not which video
                ffi::library_info(&e);
            }
        },
        "watched" => from_window("watched", &json!({"show": true})),
        "watched:clear" => from_window("watched", &json!({"action": "clear"})),
        _ if cmd.starts_with("forget:") => {
            let ids: Vec<&str> = cmd[7..].split(',').collect();
            from_window("watched", &json!({"action": "remove", "ids": ids}));
        }
        // The bar: a place in seconds, and a volume.
        _ if cmd.starts_with("goto:") => {
            if let Ok(s) = cmd[5..].parse::<f64>() {
                from_window("seek", &json!({"position_s": s}));
            }
        }
        _ if cmd.starts_with("volume:") => {
            if let Ok(v) = cmd[7..].parse::<f64>() {
                from_window("volume", &json!({"volume": v, "mute": false}));
            }
        }
        "cache:clear" => from_window("cache", &json!({"action": "clear"})),
        "more:20" => load_more(&json!({"more": true, "limit": 20})),
        "more:100" => load_more(&json!({"more": true, "limit": 100})),
        "sound:on" => sound_on(),
        "signin" => sign_in(),
        // This video's mute, which a play request may have set apart from the app's own.
        "set:mute=toggle" => {
            let muted = {
                let c = ctl().lock().unwrap();
                let st = c.player.as_ref().map(|_| status_of(&c));
                st.and_then(|s| s["muted"].as_bool()).unwrap_or(c.prefs.mute)
            };
            from_window("volume", &json!({"mute": !muted}));
        }
        _ if cmd.starts_with("audio:") => {
            if let Err((_, e)) = handle("audio_language", &json!({"language": &cmd[6..]})) {
                log(&format!("{cmd}: {e}"));
                ffi::video_notice(Some(&e), true, false);
            }
        }
        "details:start" => from_window("enrich", &json!({"action": "start"})),
        // The button beside the filter bar: the search field's words, with the limits YouTube understands.
        "limits" => match ffi::library_query() {
            Some(q) => from_window("search", &json!({"query": q, "youtube_filter": true, "show": true})),
            None => ffi::library_info("Type what to search for in the search field first"),
        },
        _ if cmd.starts_with("view:") => {
            let Some((action, name)) = cmd[5..].split_once(':') else { return };
            match handle("view", &json!({"action": action, "name": name})) {
                Ok(_) if action == "save" => ffi::library_info(&format!("Saved the view \u{201c}{name}\u{201d}")),
                Ok(_) if action == "delete" => ffi::library_info(&format!("Deleted the view \u{201c}{name}\u{201d}")),
                Ok(_) => {}
                Err((_, e)) => ffi::library_info(&e),
            }
        }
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

/// The sign-in window, while it is open: its Chrome's process id (0 until it is known).
static SIGNING_IN: Mutex<Option<u32>> = Mutex::new(None);

/// Sign In, from the line under the video's title or the menu: `signin browser` in a process of its own (browser.rs),
/// whose end is waited for here. Nothing in the app restarts: each play reads the stored cookie.
fn sign_in() {
    let (enabled, dir) = {
        let c = ctl().lock().unwrap();
        (c.settings.signin.enabled, c.config_dir.clone())
    };
    // Under the video's title, where the button was, else in the results window.
    let say = |text: &str, again: bool| match ffi::video_window_id() {
        Some(_) => ffi::video_notice(Some(text), false, again),
        None => {
            ffi::window_message(text);
            show_window();
        }
    };
    if !enabled {
        return say(
            "Sign-in is off: set signin.enabled = true in your settings, then open the app again.",
            false,
        );
    }
    {
        let mut s = SIGNING_IN.lock().unwrap();
        if let Some(pid) = *s {
            return ffi::activate(pid); // open already: to the front
        }
        *s = Some(0);
    }
    say("Sign in to YouTube in the Chrome window that opens.", false);
    let display = ffi::key_display().to_string();
    let run = || -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .args(["signin", "browser", "--from-app", "--display", &display, "--config-dir"])
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        // The window's process id, then the result over several lines.
        let mut out = BufReader::new(child.stdout.take().ok_or("no output")?);
        let mut line = String::new();
        let _ = out.read_line(&mut line);
        let first: Value = serde_json::from_str(&line).unwrap_or_default();
        if let Some(pid) = first["pid"].as_u64() {
            *SIGNING_IN.lock().unwrap() = Some(pid as u32);
            ffi::activate(pid as u32);
            line.clear();
        }
        let _ = out.read_to_string(&mut line);
        let result: Value = serde_json::from_str(&line).unwrap_or_default();
        match child.wait().map_err(|e| e.to_string())?.success() {
            true => Ok(()),
            false => Err(result["error"].as_str().unwrap_or("Signing in did not work.").to_string()),
        }
    };
    let done = run();
    *SIGNING_IN.lock().unwrap() = None;
    match done {
        Ok(()) => {
            log("signed in");
            say("Signed in. The next video plays with your account.", false);
        }
        Err(e) => {
            log(&format!("sign-in: {e}"));
            say(&e, true);
        }
    }
}

/// The sign over the picture was clicked: unmute, and bring a volume of 0 back to the last one above it.
fn sound_on() {
    let volume = {
        let c = ctl().lock().unwrap();
        if c.prefs.volume > 0.0 { c.prefs.volume } else { c.audible }
    };
    from_window("volume", &json!({"mute": false, "volume": volume}));
}

fn note_audible(c: &mut Ctl) {
    if c.prefs.volume > 0.0 {
        c.audible = c.prefs.volume;
    }
}

static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// A menu command as a control method: "toggle", "jump:back" (by the chosen step), "seek:-10" (by seconds), "set:<option>=<value>" ("toggle" flips a
/// true/false option; numbers stay numbers).
fn parse_command(cmd: &str, current: &Value) -> Option<(String, Value)> {
    if cmd == "toggle" {
        return Some(("toggle".into(), json!({})));
    }
    // `[` and `]` go by the chosen step, the arrows always by 10 s; "held": a key that repeats.
    let (cmd, held) = match cmd.strip_suffix(":held") {
        Some(c) => (c, true),
        None => (cmd, false),
    };
    if let Some(d) = cmd.strip_prefix("jump:") {
        return Some(("jump".into(), json!({"direction": d, "held": held})));
    }
    if let Some(d) = cmd.strip_prefix("seek:") {
        let by = d.parse::<f64>().ok()?;
        let direction = if by < 0.0 { "back" } else { "forward" };
        return Some(("jump".into(), json!({"direction": direction, "by_s": by.abs(), "held": held})));
    }
    let (key, val) = cmd.strip_prefix("set:")?.split_once('=')?;
    let v = match val {
        "toggle" => json!(!current.get(key)?.as_bool()?),
        _ if matches!(key, "volume" | "speed" | "jump_step_s") => json!(val.parse::<f64>().ok()?),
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
    let mut state = menu_state(&c.prefs, &c.settings, st.as_ref(), hw_codecs());
    // Play/Pause goes on with a video whose player died.
    state["loaded"] = json!(st.is_some() || c.lost.is_some());
    state["has_page"] = json!(loaded_video(&c).is_some());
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
    let step = crate::jump::words(prefs.jump_step_s);
    titles["jump:back"] = json!(format!("Jump Back {step}"));
    titles["jump:forward"] = json!(format!("Jump Forward {step}"));
    let mut options = prefs.to_json();
    if let Some(m) = status.and_then(|s| s.get("muted")).filter(|m| m.is_boolean()) {
        options["mute"] = m.clone(); // this video's
    }
    json!({
        "loaded": status.is_some(),
        "options": options,
        "titles": titles,
        "audio": status.map(audio_items).unwrap_or_default(),
        "stats": status.map(stats_lines),
    })
}

/// The Audio Language menu: [command, title, playing] per language, the original first, then by name. Empty when there is
/// nothing to choose.
fn audio_items(s: &Value) -> Vec<Value> {
    let tracks = s.pointer("/stream/audio_tracks").and_then(Value::as_array);
    let Some(tracks) = tracks.filter(|t| t.len() > 1) else {
        return vec![];
    };
    let text = |t: &Value, k: &str| t[k].as_str().unwrap_or_default().to_string();
    let order = |t: &Value| match t["kind"].as_str() {
        Some("original") => 0,
        Some("described") => 2,
        _ => 1,
    };
    let c = crate::collate::Collator::new();
    let mut l: Vec<_> = tracks.iter().map(|t| (order(t), c.key(&text(t, "name")), t)).collect();
    l.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| c.cmp(&a.1, &b.1)));
    l.iter()
        .map(|(_, _, t)| {
            let kind = t["kind"].as_str().map(|k| format!(" ({k})")).unwrap_or_default();
            json!([
                format!("audio:{}", text(t, "language")),
                format!("{}{kind}", text(t, "name")),
                t["playing"]
            ])
        })
        .collect()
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
    /// A query, and YouTube's search parameters for it (the limits sent with `youtube_filter`).
    Query(String, Option<String>),
}

/// YouTube's search parameters as YouTube writes them (base64).
fn valid_params(p: &str) -> bool {
    (2..=200).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b))
}

impl Cursor {
    pub fn encode(&self) -> String {
        match &self.at {
            CursorAt::Token(t) => format!("{}.{t}", self.skip),
            CursorAt::Query(q, p) => {
                let hex: String = q.bytes().map(|b| format!("{b:02x}")).collect();
                match p {
                    Some(p) => format!("{}~{hex}!{p}", self.skip),
                    None => format!("{}~{hex}", self.skip),
                }
            }
        }
    }
    pub fn decode(s: &str) -> Option<Cursor> {
        let i = s.find(['.', '~'])?;
        let skip = s[..i].parse().ok()?;
        let rest = &s[i + 1..];
        let at = if s.as_bytes()[i] == b'.' {
            ytsearch::valid_token(rest).then(|| CursorAt::Token(rest.to_string()))?
        } else {
            let (hex, params) = match rest.split_once('!') {
                Some((h, p)) => (h, Some(p.to_string()).filter(|p| valid_params(p))?.into()),
                None => (rest, None),
            };
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|j| hex.get(j..j + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
                .collect::<Option<Vec<u8>>>()?;
            CursorAt::Query(String::from_utf8(bytes).ok().filter(|q| !q.trim().is_empty())?, params)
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
    /// The next page is on its way (one at a time).
    loading: bool,
    /// Why the last page did not come. Scrolling asks no more by itself then; the Load buttons still do.
    load_error: Option<String>,
    /// The list is full (MAX_ROWS) and YouTube has more.
    capped: bool,
    /// What the search button beside the filter sent to YouTube, and what it kept here.
    limits: Option<String>,
    /// The video that was asked for by its link or id, the list's first row: its link, with the start time in it.
    named: Option<String>,
    /// The list is that video alone (a link was given), not the results of a search.
    alone: bool,
    /// What the window says about that video, or about an id that gave none.
    note: Option<String>,
}

/// A video asked for by its link or id.
struct Named {
    row: Row,
    /// Its canonical link, with the start time when the one given had it.
    url: String,
    /// Why YouTube says that it does not play, when it does.
    objection: Option<String>,
}

impl Named {
    fn note(&self) -> Option<String> {
        let start = link::start_seconds(&self.url).map(|s| format!("Plays from {}", clock(s as f64)));
        let objection = self.objection.as_ref().map(|o| format!("YouTube says about this video: {o}"));
        let said: Vec<String> = start.into_iter().chain(objection).collect();
        (!said.is_empty()).then(|| said.join(" · "))
    }
    fn to_json(&self) -> Value {
        json!({
            "url": self.url,
            "start_s": link::start_seconds(&self.url),
            "objection": self.objection,
            "details": self.row.to_json(None, crate::rows::now_unix()),
        })
    }
}

/// What looking a link or an id up came to, when YouTube answered: the video, or what to say instead. `sure`: the text
/// was a link, so there is nothing else to look for; a word that only looks like an id is searched for as well, and when
/// no video has it, nothing needs saying. Err: not to be listed, and nothing more is to be asked.
fn look_up(url: &str, sure: bool) -> Result<Result<Named, Option<String>>, String> {
    use crate::enrich::{Error, Found};
    let id = link::video_id(url).ok_or("not a video's link")?;
    let (visitor, background) = {
        let mut c = ctl().lock().unwrap();
        // Counted with the table's requests, but not kept waiting behind them.
        c.fetcher.budget.take(Instant::now());
        (c.visitor.clone(), playing_now(&c))
    };
    match crate::enrich::look_up(id, visitor.as_deref(), background) {
        Ok(Found::Video(d, objection)) => {
            let keep = |k: crate::cache::Cache| k.put_details(id, &d);
            let _ = crate::cache::Cache::open(&crate::cache::path())
                .and_then(keep)
                .inspect_err(|e| log(e));
            let key = (Box::from(id), Source::Details);
            let mut c = ctl().lock().unwrap();
            c.fetcher.tried.remove(&key);
            c.fetcher.gone.remove(&key);
            Ok(Ok(Named {
                row: Row {
                    id: id.into(),
                    title: d.title.clone(),
                    details: Some(d),
                    ..Default::default()
                },
                url: url.to_string(),
                objection,
            }))
        }
        Ok(Found::Closed(why) | Found::Nothing(why)) if sure => Err(format!("YouTube does not show this video: {why}")),
        Ok(Found::Closed(why)) => Ok(Err(Some(format!("YouTube does not show the video with this ID: {why}")))),
        Ok(Found::Nothing(_)) => Ok(Err(None)),
        Err(Error::Refused(why)) => {
            stop_fetcher(&mut ctl().lock().unwrap(), &why, Source::Details, id);
            Err(why)
        }
        Err(e) if sure => Err(format!("This video could not be looked up: {e}")),
        Err(e) => Ok(Err(Some(format!("Whether this is a video's ID could not be looked up: {e}")))),
    }
}

/// Search YouTube: its search API through curl, one request per page of about 20 videos (ytsearch.rs), the extractor
/// only when the answer is not a search page. Pages are fetched while a video plays too (one request at a time, at
/// background priority); the extractor's search waits until no video plays, and says so.
///
/// A YouTube link as the query lists that one video, and a word shaped like a video id lists the video with that id, when
/// there is one, above the search's results (link.rs `typed`).
///
/// What to fetch: `query` (the first page), `cursor` (the page an earlier answer's `next` points to), or `more` (the
/// next page of the search listed in the window). A page that continues the window's search is appended to the list,
/// without the videos already in it, until MAX_LISTED.
fn search(params: &Value) -> Result<Value, String> {
    let t0 = Instant::now();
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
    let (named, note, asked, alone) = match query.map_or(link::Typed::Words, link::typed) {
        link::Typed::Words => (None, None, 0, false),
        typed => {
            if show {
                ffi::window_message("Looking this video up…");
                show_window();
            }
            let found = match &typed {
                link::Typed::Link(url) => look_up(url, true),
                link::Typed::MaybeId(url) => look_up(url, false),
                link::Typed::NoVideo(why) => Err(why.to_string()),
                link::Typed::Words => unreachable!("handled above"),
            };
            let alone = matches!(typed, link::Typed::Link(_));
            match found {
                Ok(Ok(n)) => (Some(n), None, 1, alone),
                Ok(Err(note)) => (None, note, 1, alone),
                Err(e) => {
                    log(&format!("a link was not listed: {e}"));
                    if show {
                        ffi::window_message(&e);
                    }
                    return Err(e);
                }
            }
        }
    };
    // The search button beside the filter: YouTube gets the limits of the search's filter and sort it understands.
    let limits = if params.get("youtube_filter").and_then(Value::as_bool) == Some(true) {
        let t = table();
        // The search's own, even when another list is shown: a filter typed for the history never goes to YouTube.
        let (f, sort) = t.search_limits();
        let sort: Vec<(usize, bool)> = sort.iter().map(|k| (k.field, k.descending)).collect();
        Some(crate::filter::youtube_limits(f, &sort, crate::rows::now_unix()))
    } else {
        None
    };
    let (start, continues, known_query) = {
        let mut c = ctl().lock().unwrap();
        let window_next = c
            .window_search
            .as_ref()
            .and_then(|w| w.next.clone().map(|n| (n, w.query.clone(), w.generation)));
        let found = if more {
            let (n, q, g) = window_next.ok_or("nothing more to load: the window lists no search with another page")?;
            (n, Some(g), Some(q))
        } else if let Some(cur) = cursor {
            let cur = Cursor::decode(cur).ok_or("not a search cursor (use an answer's next)")?;
            match window_next {
                Some((n, q, g)) if n == cur => (cur, Some(g), Some(q)),
                _ => {
                    let q = match &cur.at {
                        CursorAt::Query(q, _) => Some(q.clone()),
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
                    at: CursorAt::Query(q.clone(), limits.as_ref().and_then(|l| l.params.clone())),
                },
                None,
                Some(q),
            )
        };
        if found.1.is_some()
            && let Some(w) = c.window_search.as_mut()
        {
            if std::mem::replace(&mut w.loading, true) {
                return Err("the next page is already loading".into());
            }
            w.load_error = None;
            push_status(&c);
        }
        found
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
            table().ids().map(Into::into).collect()
        } else {
            named.iter().map(|n| n.row.id.clone()).collect()
        };
        (c.visitor.clone(), known)
    };
    // The video asked for is one of the `limit`.
    let limit = limit.map(|l| l - usize::from(named.is_some()));
    let fetched = if alone {
        Ok((vec![], None, 0, t0.elapsed().as_millis(), None))
    } else if limit == Some(0) {
        Ok((vec![], Some(start.clone()), 0, t0.elapsed().as_millis(), None))
    } else {
        fetch_pages(&start, limit, visitor.as_deref(), &known, &cancel, background)
    };
    drop(known);
    let (mut results, next, requests, ms, visitor) = match fetched {
        Ok(x) => x,
        // Not a search page (YouTube changed it): the extractor's search, first page only.
        Err(ytsearch::Error::Shape(why)) if continues.is_none() && start.skip == 0 && matches!(start.at, CursorAt::Query(..)) => {
            log(&format!("search page not read ({why}); using the extractor"));
            let q = known_query.clone().unwrap_or_default();
            let limit = limit.unwrap_or(20).min(MAX_RESULTS as usize) as u32;
            return search_with_extractor(&settings, &q, limit, show, named, note);
        }
        Err(e) => {
            let e = e.to_string();
            log(&format!("search failed: {e}"));
            if continues.is_some() {
                let mut c = ctl().lock().unwrap();
                if let Some(w) = c.window_search.as_mut().filter(|w| Some(w.generation) == continues) {
                    w.loading = false;
                    w.load_error = Some(e.clone());
                }
                push_status(&c);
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
    if let Some(n) = &named {
        results.insert(0, n.row.clone());
    }
    let mut next = next;
    let appended = continues.is_some_and(|g| g == table().generation && c.window_search.is_some());
    if appended {
        let capped;
        (results, next, capped) = take_new(&table(), results, next);
        let mut rows = results.clone();
        seed_from_cache(&mut c, &mut rows);
        table().append(rows);
        kick_fetcher(&mut c);
        let w = c.window_search.as_mut().expect("checked");
        w.next = next.clone();
        w.pages += 1;
        w.loading = false;
        w.capped = capped;
        ffi::library_sync(None);
        push_status(&c);
    } else if continues.is_some() {
        // The list changed while this page loaded (another search, a feed): the page is not wanted any more.
        return Err("the window's list changed while the page loaded".into());
    } else if show || ffi::window_visible() {
        // A new list in the window. A search that is not shown leaves the window's list (and its rows) as they are.
        list_search(
            &mut c,
            results.clone(),
            WindowSearch {
                query: known_query.clone().unwrap_or_default(),
                next: next.clone(),
                pages: 1,
                generation: 0,
                loading: false,
                load_error: None,
                capped: false,
                limits: limits.as_ref().filter(|_| !alone).map(|l| l.text()),
                named: named.as_ref().map(|n| n.url.clone()),
                alone,
                note: named.as_ref().map_or(note, Named::note),
            },
            show,
        );
    }
    let page = match (appended, &start.at) {
        (true, _) => c.window_search.as_ref().map(|w| w.pages),
        (false, CursorAt::Query(..)) if start.skip == 0 => Some(1),
        _ => None,
    };
    Ok(json!({
        "query": known_query,
        "results": rows_json(&results),
        "next": next.map(|n| n.encode()),
        "page": page,
        "listed": table().loaded(),
        "requests": requests + asked,
        "search_ms": ms,
        "source": "youtube",
        "named": named.map(|n| n.to_json()),
        "youtube_filter": limits.map(|l| json!({"params": l.params, "sent": l.sent, "local_only": l.local, "text": l.text()})),
    }))
}

/// A search's first results in the window, in place of its list. The video asked for by its link or id is their first
/// row: kept on top, selected, and with the keyboard on it, so Return plays it.
fn list_search(c: &mut Ctl, rows: Vec<Row>, mut w: WindowSearch, show: bool) {
    let (query, empty, named) = (w.query.clone(), rows.is_empty(), w.named.is_some());
    replace_list(c, ListKind::Search(query.clone()), rows);
    w.generation = table().generation;
    if named {
        table().pin_first();
    }
    c.window_search = Some(w);
    ffi::library_sync(Some(&query));
    ffi::window_message(if empty { "No videos found" } else { "" });
    if named && show {
        ffi::library_focus_rows();
    }
    push_status(c);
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
            CursorAt::Query(q, p) => ytsearch::Want::Query(q, p.as_deref()),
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
/// `named`: the video asked for by its id, listed first; `note`: what to say about an id that gave none.
fn search_with_extractor(
    settings: &Settings,
    query: &str,
    limit: u32,
    show: bool,
    named: Option<Named>,
    note: Option<String>,
) -> Result<Value, String> {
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
    let mut rows: Vec<Row> = results.iter().map(row_of).collect();
    if let Some(n) = &named {
        rows.retain(|r| r.id != n.row.id);
        rows.insert(0, n.row.clone());
    }
    if show || ffi::window_visible() {
        list_search(
            &mut c,
            rows.clone(),
            WindowSearch {
                query: query.to_string(),
                next: None,
                pages: 1,
                generation: 0,
                loading: false,
                load_error: None,
                capped: false,
                limits: None,
                named: named.as_ref().map(|n| n.url.clone()),
                alone: false,
                note: named.as_ref().map_or(note, Named::note),
            },
            show,
        );
    }
    Ok(json!({
        "query": query,
        "results": rows_json(&rows),
        "next": null,
        "page": 1,
        "listed": table().loaded(),
        "requests": null,
        "search_ms": run.ms,
        "source": "extractor",
        "named": named.map(|n| n.to_json()),
        "extractor_ms": run.ms,
        "extractor_peak_mb": run.peak_mb.map(|m| (m * 10.0).round() / 10.0),
    }))
}

/// A new list in the window (a search, the feed, an account list): its rows, a new generation, no search to continue.
fn replace_list(c: &mut Ctl, kind: ListKind, mut rows: Vec<Row>) {
    seed_from_cache(c, &mut rows);
    table().replace(kind, rows);
    c.window_search = None;
    c.list_limit = None;
    c.list_missing = None;
    kick_fetcher(c);
}

/// New videos from the subscribed channels (the settings folder's `channels.d/`): each channel's public feed, read with
/// curl, nothing signed in (`only`: these channels' feeds, the others as they were kept). Returns the JSON answer, the
/// channels, the videos, and how many channels could not be loaded.
pub fn feed_json(config_dir: &Path, params: &Value, only: Option<&[String]>) -> Result<(Value, Vec<FeedVideo>, FeedAnswer), String> {
    let days = params.get("days").and_then(Value::as_u64).unwrap_or(7).clamp(1, 365) as u32;
    let limit = feed_limit(params);
    let subs = crate::settings::list(config_dir, "channel")?;
    let ids: Vec<String> = subs
        .iter()
        .filter_map(|e| e.get("channel_id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let (channels, kept) = feeds::load(&feeds::kept_path(), &ids, only);
    let videos = feeds::recent(&channels, days, limit);
    let mut v = json!({"days": days, "channels": channels, "videos": videos});
    for c in v["channels"].as_array_mut().into_iter().flatten() {
        if let Some(t) = c["kept_from"].as_i64() {
            c["kept_from"] = json!(crate::rows::rfc3339(t, 0));
        }
    }
    let loaded = Loaded::of(&channels);
    let none = loaded.none();
    let again = channels.iter().filter(|c| c.error.is_some() && (none || c.youtubes_trouble()));
    let again = again.map(|c| c.channel_id.clone()).collect();
    Ok((v, videos, FeedAnswer { loaded, again, kept }))
}

/// What came of asking for the feeds.
pub struct FeedAnswer {
    loaded: Loaded,
    /// The channels worth asking again later.
    again: Vec<String>,
    /// Whether what loaded could be kept for the next time.
    kept: Result<(), String>,
}

fn feed_limit(params: &Value) -> usize {
    params.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 500) as usize
}

/// Asking again after YouTube's trouble: how often it failed in a row, and which waiting thread is the newest (an older
/// one does nothing when it wakes).
static FEED_AGAIN: Mutex<(usize, u64)> = Mutex::new((0, 0));

fn feed(params: &Value) -> Result<Value, String> {
    {
        let mut a = FEED_AGAIN.lock().unwrap();
        a.1 += 1; // asked now, so nothing that waits has to
        if feeds::pause_after(a.0).is_none() {
            a.0 = 0; // it had given up: from the shortest pause again
        }
    }
    feed_once(params, None)
}

/// Ask for the feeds (`only` these, when it is asked again by itself) and list what came.
fn feed_once(params: &Value, only: Option<Vec<String>>) -> Result<Value, String> {
    let by_itself = only.is_some();
    let show = !by_itself && params.get("show").and_then(Value::as_bool).unwrap_or(false);
    let dir = ctl().lock().unwrap().config_dir.clone();
    let (v, videos, FeedAnswer { loaded, again, kept }) = feed_json(&dir, params, only.as_deref()).inspect_err(|e| {
        if show {
            ffi::window_message(&format!("New videos could not be listed: {e}"));
            show_window();
        }
    })?;
    if let Err(e) = kept {
        log(&format!("the new videos could not be kept: {e}"));
    }
    if let Some(m) = loaded.missing() {
        log(&format!("feed: {m}: {}", loaded.why));
    }
    let listing = show || ffi::window_visible();
    if !listing {
        return Ok(v);
    }
    let mut c = ctl().lock().unwrap();
    if by_itself && !matches!(table().kind, None | Some(ListKind::Feed)) {
        return Ok(v); // another list is there by now
    }
    let nothing = loaded.none() && videos.is_empty();
    let listed = matches!(table().kind, None | Some(ListKind::Feed));
    let next = ask_again_later(params, again, listed || !nothing);
    let message = feed_message(&loaded, videos.is_empty(), next);
    if nothing {
        // As a search that failed: what is listed stays, and the window says why nothing new came.
        drop(c);
        ffi::window_message(&message);
        if show {
            show_window();
        }
        return Ok(v);
    }
    // The same videos as are listed stay as they are, with the place in the list and what is selected.
    let same = {
        let t = table();
        matches!(t.kind, Some(ListKind::Feed)) && t.ids().eq(videos.iter().map(|v| v.id.as_str()))
    };
    if !same {
        let selected: Vec<String> = match by_itself {
            true => table().selected().into_iter().map(str::to_string).collect(),
            false => vec![],
        };
        // The links behind the rows change only with the rows: a list that is not shown leaves both as they were, so a
        // click on a row always plays that row's video.
        replace_list(&mut c, ListKind::Feed, videos.iter().map(row_of_feed).collect());
        table().select(&selected.iter().map(String::as_str).collect::<Vec<_>>());
    }
    c.list_limit = Some(feed_limit(params)).filter(|&l| videos.len() >= l);
    c.list_missing = loaded.missing();
    ffi::library_sync(Some(""));
    push_status(&c);
    ffi::window_message(&message);
    if show {
        show_window();
    }
    Ok(v)
}

/// Ask these channels again after a pause that grows with each failure, while New Videos is listed (`wanted`). Returns when.
fn ask_again_later(params: &Value, channels: Vec<String>, wanted: bool) -> Option<i64> {
    let mut a = FEED_AGAIN.lock().unwrap();
    if channels.is_empty() {
        a.0 = 0;
        return None;
    }
    let pause = feeds::pause_after(a.0).filter(|_| wanted)?;
    a.0 += 1;
    a.1 += 1;
    let ticket = a.1;
    let params = params.clone();
    // Only while there is something to ask again; it sleeps.
    std::thread::spawn(move || {
        std::thread::sleep(pause);
        let wanted = matches!(table().kind, None | Some(ListKind::Feed));
        if FEED_AGAIN.lock().unwrap().1 == ticket && wanted && ffi::window_visible() {
            let _ = feed_once(&params, Some(channels)).inspect_err(|e| log(&format!("feed: {e}")));
        }
    });
    Some(crate::rows::now_unix() + pause.as_secs() as i64)
}

/// "23:56", with the date when it is another day's.
fn clock_time(unix: i64) -> String {
    let (t, today) = (crate::rows::local_minute(unix), crate::rows::local_minute(crate::rows::now_unix()));
    if t[..10] == today[..10] { t[11..].into() } else { t }
}

/// What the window says in place of the new videos, or above those from before; nothing when new ones are listed (the line
/// under the table then has the channels that failed). "No new videos" only when every channel's feed was read.
/// `next`: when they are asked for again.
fn feed_message(l: &Loaded, empty: bool, next: Option<i64>) -> String {
    let again = next.map_or(String::new(), |t| format!(" Next try at {}.", clock_time(t)));
    match l {
        _ if l.none() => {
            let from = l.kept_from.filter(|_| !empty).map(clock_time);
            let from = from.map_or(String::new(), |t| format!(" Listed are those from {t}."));
            format!("New videos could not be loaded: {}.{from}{again}", l.why)
        }
        _ if !empty => String::new(),
        Loaded { channels: 0, .. } => format!("No subscriptions yet: {} add channel --url <channel address>", brand::COMMAND),
        Loaded { failed: 0, .. } => "No new videos".into(),
        _ => format!(
            "Nothing new in the channels that loaded; {}: {}.{again}",
            l.missing().unwrap_or_default(),
            l.why
        ),
    }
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
    #[cfg(debug_assertions)]
    if let Some(results) = account_replay(method, limit) {
        if show {
            show_window();
        }
        return Ok(list_account(method, limit, &results, show, 0, None));
    }
    let (settings, cancel) = begin_extractor_job(title).inspect_err(|e| {
        if show {
            ffi::window_message(e);
            show_window();
        }
    })?;
    // Debug builds with a made-up account: whatever the settings' extractor says, without a sign-in.
    let set = |k| std::env::var_os(brand::env_var(k)).is_some();
    let made_up = cfg!(debug_assertions) && set("ACCOUNT_REPLAY") && !set("KEYCHAIN_REPLAY");
    let say = |text: &str| {
        if show {
            ffi::window_message(text);
            show_window();
        }
    };
    let cookie = match made_up {
        true => None,
        false => match crate::signin::for_list(&settings, || say(&crate::signin::asking_text())) {
            Ok(c) => Some(c),
            Err(why) => {
                end_extractor_job(&cancel);
                say(&why);
                return Err(why);
            }
        },
    };
    if show {
        ffi::window_message(&format!("Loading {title}…"));
        show_window();
    }
    let cookie = cookie.unwrap_or_else(|| crate::signin::Cookie::new(String::new()));
    let res = YtDlp(&settings.extractor).account_list(url, limit, &cookie, Some(&cancel));
    crate::signin::keep(&cookie);
    drop(cookie);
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
    Ok(list_account(method, limit, &results, show, run.ms, run.problem))
}

/// Put an account list into the window (when it is shown) and give the answer. From here on nothing is signed in: the
/// rows' details are fetched as any other list's, and kept in the cache by video id with no word of the list.
/// `problem`: what the extractor warned of although it listed something.
fn list_account(method: &str, limit: u32, results: &[SearchResult], show: bool, ms: u128, problem: Option<String>) -> Value {
    let rows: Vec<Row> = results.iter().map(row_of).collect();
    if show || ffi::window_visible() {
        let mut c = ctl().lock().unwrap();
        let kind = if method == "history" {
            ListKind::History
        } else {
            ListKind::WatchLater
        };
        replace_list(&mut c, kind, rows.clone()); // with the rows only, as in feed
        c.list_limit = Some(limit as usize).filter(|&l| rows.len() >= l);
        c.list_missing = problem.map(|p| format!("This list may be incomplete: {p}"));
        ffi::library_sync(Some(""));
        push_status(&c);
        ffi::window_message(if results.is_empty() { "Nothing here" } else { "" });
    }
    json!({"list": method, "results": rows_json(&rows), "extractor_ms": ms})
}

/// The `watched` method: the watched list (watched.rs), and the window with it.
fn watched_method(params: &Value) -> Result<Value, String> {
    use crate::watched;
    note_watched(watched::flush()); // the place of the video that plays
    watched::purge_old()?;
    let show = params["show"] == true;
    let mut p = params.clone();
    if show && p["limit"].is_null() {
        p["limit"] = json!(MAX_ROWS);
    }
    let (v, rows) = watched::method(&p).inspect_err(|e| {
        if show {
            ffi::window_message(e);
            show_window();
        }
    })?;
    match p["action"].as_str().unwrap_or("list") {
        "list" if show => list_watched(rows, v["total"].as_u64().unwrap_or(0) as usize),
        "list" => {}
        "remove" => forget_rows(&watched::ids_of(&p)?),
        _ => {
            let all: Vec<String> = table().ids().map(str::to_string).collect();
            forget_rows(&all);
        }
    }
    Ok(v)
}

/// The watched list in the window.
fn list_watched(rows: Vec<Row>, total: usize) {
    let mut c = ctl().lock().unwrap();
    let (n, on) = (rows.len(), crate::watched::remembers());
    replace_list(&mut c, ListKind::Watched, rows);
    let cut = (n < total).then(|| format!("The last {n} of {total} are listed"));
    let off = (!on && n > 0).then(|| "What you watch now is not remembered".to_string());
    c.list_missing = Some(cut.into_iter().chain(off).collect::<Vec<_>>().join(" · ")).filter(|t| !t.is_empty());
    ffi::library_sync(Some(""));
    push_status(&c);
    ffi::window_message(match (n, on) {
        (0, true) => "Nothing watched yet. A video is listed here once it has played for 10 seconds.",
        (0, false) => "What you watch is not remembered (Remember Watched Videos in the menu is off).",
        _ => "",
    });
    show_window();
}

/// These entries are gone: out of the watched list in the window; rows of other lists stay, without what it said.
fn forget_rows(ids: &[String]) {
    let c = ctl().lock().unwrap();
    if matches!(table().kind, Some(ListKind::Watched)) {
        table().remove(ids);
        ffi::library_sync(None);
        push_status(&c);
        if table().loaded() == 0 {
            ffi::window_message("Nothing is in the list any more.");
        }
    } else {
        for id in ids {
            update_row(id, |r| r.watched = None);
        }
    }
}

/// Debug builds only: a made-up account's list from the folder in <PREFIX>_ACCOUNT_REPLAY (`history.json`,
/// `watch_later.json`, as the extractor answers), so the window can be tested without signing in. A list without its file
/// is asked of the settings' extractor (a stand-in, in a test), so its failures can be tested too.
#[cfg(debug_assertions)]
fn account_replay(method: &str, limit: u32) -> Option<Vec<SearchResult>> {
    let dir = std::env::var_os(brand::env_var("ACCOUNT_REPLAY"))?;
    let text = std::fs::read_to_string(Path::new(&dir).join(format!("{method}.json"))).ok()?;
    let v = serde_json::from_str(&text).unwrap_or(Value::Null);
    Some(crate::extractor::parse_search(&v).into_iter().take(limit as usize).collect())
}

/// A request from the window, a menu or the Dock: nobody reads its answer, so a failure is logged (the method itself
/// says it in the window).
fn from_window(method: &str, params: &Value) {
    if let Err((_, e)) = handle(method, params) {
        log(&format!("{method} from the window: {e}"));
    }
}

/// The next page for the window. It says "Loading more…" from the click on, so it hears back even when nothing was
/// asked (a page already on its way, or no list to continue).
fn load_more(params: &Value) {
    if let Err((_, e)) = handle("search", params) {
        log(&format!("search from the window: {e}"));
        push_status(&ctl().lock().unwrap());
    }
}

/// Play a video of the window's list, named by its id: the row's own video, whatever is listed by the time this runs.
/// The one listed for its link starts where that link says, another one goes on where it was stopped; `start_s` comes first.
fn pick(id: &str, start_s: Option<f64>) {
    let named = ctl().lock().unwrap().window_search.as_ref().and_then(|w| w.named.clone());
    let named = named.filter(|u| link::video_id(u) == Some(id));
    match named.or_else(|| link::canonical(&format!("https://www.youtube.com/watch?v={id}"))) {
        Some(url) => from_window("play", &json!({"url": url, "start_s": start_s, "resume": true})),
        None => log("pick: not a video id"),
    }
}

/// Show the table's rows in the window's list again (after its sort or filter changed), keeping the search field.
fn show_table(c: &Ctl) {
    ffi::library_sync(None);
    push_status(c);
}

/// The window changed the table by itself (a sort, the filter, the columns): fetch what is used now, and say how it
/// stands. On a thread of its own, since the controller's lock can be held for seconds (a video starting) and the
/// window never waits for it; one such thread at a time, for the newest state.
pub fn table_changed() {
    static WAITING: AtomicBool = AtomicBool::new(false);
    if WAITING.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        let mut c = ctl().lock().unwrap();
        WAITING.store(false, Relaxed);
        kick_fetcher(&mut c);
        push_status(&c);
    });
}

/// What the window says under and beside the table, sent when something changed (no timer): the counts, the rows out
/// of order, the fetcher's progress or why it stopped, paging, and which buttons apply.
fn window_status(c: &Ctl, t: &Table) -> Value {
    let stale = t.stale();
    let w = c.window_search.as_ref().filter(|w| w.generation == t.generation);
    let more = w.is_some_and(|w| w.next.is_some());
    let paging = match w {
        Some(w) if w.loading => "Loading more…".to_string(),
        Some(w) if w.load_error.is_some() => format!("Could not load more: {}", w.load_error.as_deref().unwrap_or_default()),
        Some(w) if w.capped => format!("The first {MAX_ROWS} videos are listed; a narrower search finds others"),
        Some(w) if w.alone => String::new(),
        Some(w) if w.next.is_none() && t.loaded() > 0 => "End of results".to_string(),
        None => c.list_limit.map(|l| format!("The first {l} are listed")).unwrap_or_default(),
        _ => String::new(),
    };
    let stopped = c
        .fetcher
        .stopped
        .as_ref()
        .and_then(|s| s["reason"].as_str())
        .filter(|_| t.fetches());
    let details = match stopped {
        Some(why) => format!("Details stopped: {why}"),
        None if !t.fetches() => String::new(),
        None if c.fetcher.paused => "Details paused".into(),
        None if c.fetcher.cancel.is_some() => {
            let used = crate::enrich::Wants::of(&t.used_fields());
            let left: usize = crate::enrich::pending(t, used, &c.fetcher.tried, &c.fetcher.channels, crate::rows::now_unix())
                .iter()
                .sum();
            let minutes = (left as f64 / crate::enrich::PER_HOUR * 60.0).round();
            match left {
                0 => String::new(),
                _ if minutes >= 2.0 => format!("Fetching details: {left} to go, about {minutes:.0} min"),
                _ => format!("Fetching details: {left} to go"),
            }
        }
        None => String::new(),
    };
    json!({
        // A link's video is shown whether or not an earlier filter matches it, so no count of matches.
        "summary": if w.is_some_and(|w| w.alone) && t.pinned() { "1 video".into() } else { t.counts_text(&t.counts()) },
        "filter_notice": t.filter_notice(),
        "out_of_order": stale,
        "named": w.and_then(|w| w.note.as_deref()),
        "missing": c.list_missing,
        "details": details,
        "details_stopped": t.fetches() && (stopped.is_some() || c.fetcher.paused),
        "paging": paging,
        "more": more,
        "loading": w.is_some_and(|w| w.loading),
        // Scrolling to the end loads the next page: only in YouTube's order, and not after a page that failed.
        "loads_by_scrolling": more && !t.arranged() && w.is_some_and(|w| w.load_error.is_none()),
        "youtube_limits": w.and_then(|w| w.limits.clone()),
    })
}

fn push_status(c: &Ctl) {
    if !ffi::library_enabled() {
        return;
    }
    let t = table();
    if t.kind.is_some() {
        let s = window_status(c, &t).to_string();
        drop(t);
        ffi::library_status(&s);
    }
}

/// Change one row, and redraw the cells that changed.
fn update_row(id: &str, f: impl FnOnce(&mut Row)) {
    let mut t = table();
    let changed = t.update_cells(id, f);
    let generation = t.generation;
    drop(t);
    if let Some((row, cells)) = changed.filter(|c| c.1 != 0) {
        ffi::library_cells(generation, row, cells);
    }
}

/// Whether missing details are on their way: empty cells look different when they are not.
fn set_fetching(on: bool) {
    table().fetching = on;
    ffi::library_sync(None);
}

/// How the table is set up: the list, columns, sort, filter, selection, what is fetched only while used, the summary,
/// what the window says under it, and every field.
fn table_state(c: &Ctl) -> Value {
    let t = table();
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
    v["selected"] = json!(t.selected());
    v["playing"] = json!(tableview::playing());
    v["summary"] = t.summary();
    v["window"] = window_status(c, &t);
    v["fields"] = crate::rows::fields_json();
    v
}

/// The `table` method: reset, then set any of sort, filter, columns, visible and select, or resort; all checked before
/// anything changes.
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
    let reset = params.get("reset").and_then(Value::as_bool).unwrap_or(false);
    let select: Option<Vec<&str>> = match params.get("select") {
        Some(v) => Some(
            v.as_array()
                .and_then(|a| a.iter().map(Value::as_str).collect())
                .ok_or("select is a list of video ids")?,
        ),
        None => None,
    };
    let mut c = ctl().lock().unwrap();
    let changes = columns.is_some() || sort.is_some() || filter.is_some() || select.is_some() || resort || reset;
    {
        let mut t = table();
        if reset {
            t.reset();
        }
        if let Some(cols) = columns {
            t.set_columns(cols);
        }
        if let Some(s) = sort {
            t.set_sort(s);
        }
        if let Some(f) = filter {
            t.set_filter(f).map_err(|e| format!("filter: {e}"))?;
        }
        if resort {
            t.resort();
        }
        if let Some((a, z)) = visible {
            t.set_visible(a, z);
        }
        if let Some(ids) = select {
            t.select(&ids);
        }
        crate::layout::touch(t.revision);
    }
    kick_fetcher(&mut c); // a column, the filter or the sort may use fields fetched only while used
    if changes {
        show_table(&c);
    }
    Ok(table_state(&c))
}

/// The `rows` method: shown rows from `offset`, as JSON values or cell texts.
fn rows_method(params: &Value) -> Result<Value, String> {
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100).clamp(1, MAX_ROWS as u64) as usize;
    let cells = params.get("cells").and_then(Value::as_bool).unwrap_or(false);
    let t = table();
    let fields: Vec<usize> = match params.get("fields").and_then(Value::as_array) {
        Some(a) => a
            .iter()
            .map(|n| n.as_str().and_then(crate::rows::field).ok_or_else(|| format!("unknown field {n}")))
            .collect::<Result<_, _>>()?,
        None => {
            let mut f: Vec<usize> = t.columns().iter().map(|c| c.field).collect();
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
    let shown = || (offset..t.len().min(offset + limit)).filter_map(|p| t.row_at(p));
    let rows: Vec<Value> = shown()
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
    let mut v = json!({
        "rows": rows,
        "offset": offset,
        "fields": fields.iter().map(|&f| FIELDS[f].name).collect::<Vec<_>>(),
        "summary": t.summary(),
    });
    if cells {
        let states = |r: &Row| fields.iter().map(|&f| r.cell_state(f, now, t.loading()).name()).collect::<Vec<_>>();
        v["states"] = json!(shown().map(states).collect::<Vec<_>>());
    }
    Ok(v)
}

/// The `copy` method: rows as tab-separated text for a spreadsheet.
fn copy_method(params: &Value) -> Result<Value, String> {
    let t = table();
    let on = |k: &str| params.get(k).and_then(Value::as_bool) == Some(true);
    let ids: Vec<String> = if on("all") {
        t.shown().map(|r| r.id.to_string()).collect()
    } else if on("selected") {
        t.selected().into_iter().map(str::to_string).collect()
    } else {
        params
            .get("ids")
            .and_then(Value::as_array)
            .ok_or("copy needs ids, selected or all")?
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or("ids are video ids"))
            .collect::<Result<_, _>>()?
    };
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let text = t.copy(&refs);
    Ok(json!({"rows": text.lines().count().saturating_sub(1), "text": text}))
}

// ---- Fetching the table's details (enrich.rs): one request at a time, on a thread that exists only while there is
// work, within the shared budget; a refusal stops it until it is started again by hand.

/// The fetcher's state, kept with the controller.
#[derive(Default)]
struct Fetcher {
    /// The running worker's own stop flag; None when no worker runs (one ends by itself when nothing is left). A
    /// worker that was told to stop may still be finishing its request, but it no longer counts: a new one can start.
    cancel: Option<Arc<AtomicBool>>,
    /// Why it stopped by itself (a refusal, failures in a row); it stays stopped until `enrich start`.
    stopped: Option<Value>,
    /// Stopped with `enrich stop`.
    paused: bool,
    budget: crate::enrich::Budget,
    /// Videos and sources tried this session that brought nothing (not available, failed): not asked again.
    tried: std::collections::HashSet<(Box<str>, crate::rows::Source)>,
    /// Those of `tried` that YouTube answered with nothing (the others failed), for the cells of a later list.
    gone: std::collections::HashSet<(Box<str>, crate::rows::Source)>,
    /// Channels' subscribers, so other videos of a channel need no request for them (also kept in the cache).
    channels: Channels,
    current: Option<(String, crate::rows::Source)>,
    /// Counts cache clears: a worker reopens its connection when it changed (it never writes into a removed file).
    cache_generation: u64,
    done: [u64; 3],
    from_cache: u64,
    unavailable: u64,
    failed: u64,
    failures_in_a_row: u32,
    last_error: Option<String>,
}

/// After this many failed requests in a row (not refusals: the network, unreadable answers) the fetcher stops too.
const FAILURES_TO_STOP: u32 = 3;

/// The original sound's language and the number of dubs in yt-dlp's answer: the original track, else the automatic
/// captions (yt-dlp gives a lone track their language, unmarked). A described track ("en-desc") is no language of its
/// own.
pub fn spoken_in(formats: &[crate::extractor::Format], captions: &[String]) -> (Option<(Box<str>, crate::rows::LanguageFrom)>, u32) {
    let tracks = formats.iter().filter(|f| f.has_audio()).filter_map(|f| {
        let l = f.language.as_deref()?;
        (!l.ends_with("-desc")).then_some((l, f.language_preference == Some(crate::extractor::ORIGINAL)))
    });
    crate::rows::spoken(tracks, captions.iter().filter_map(|c| c.strip_suffix(" (auto)")))
}

/// What yt-dlp's answer for a played video already says goes into the table's cache, and into its row when listed:
/// the details, exact comment and subscriber counts, captions and the formats. No request of its own.
fn seed_from_play(r: &crate::extractor::Resolved, cache: Option<&Path>) {
    use crate::rows::{Details, Social, Streams};
    let Some(m) = &r.meta else { return };
    if r.id.is_empty() {
        return;
    }
    let now = crate::rows::now_unix();
    let stream = matches!(m.live_status.as_deref(), Some("is_live" | "was_live" | "is_upcoming" | "post_live"));
    let d = Details {
        fetched: now,
        title: r.title.as_str().into(),
        published: m.timestamp.map(|t| (t, 0)),
        likes: m.like_count,
        views: m.view_count,
        duration_s: r.duration_s.map(|d| d as u32).filter(|&d| d > 0),
        category: m.category.as_deref().map(Into::into),
        tags: m.tags.join("\n").into(),
        description: m.description.as_str().into(),
        live_start: if stream { m.release_timestamp.map(|t| (t, 0)) } else { None },
        live_end: None,
        live_now: m.live_status.as_deref() == Some("is_live"),
        short: false,
        channel: m.channel.as_deref().map(Into::into),
        channel_id: m.channel_id.as_deref().map(Into::into),
        handle: m.handle.as_deref().map(Into::into),
        channel_asked: m.channel.is_some() && m.channel_id.is_some(),
    };
    let social = Social {
        fetched: now,
        comments: m.comment_count,
        subscribers: m.channel_follower_count,
        verified: m.channel_is_verified,
        verified_asked: false,
    };
    let mut codecs: Vec<&str> = vec![];
    for f in &r.formats {
        for c in [&f.vcodec, &f.acodec] {
            let name = match c.as_str() {
                x if x.starts_with("av01") => "av1",
                x if x.starts_with("vp09") || x == "vp9" => "vp9",
                x if x.starts_with("avc1") => "h264",
                x if x.starts_with("opus") => "opus",
                x if x.starts_with("mp4a") => "aac",
                _ => continue,
            };
            if !codecs.contains(&name) {
                codecs.push(name);
            }
        }
    }
    let (language, dubs) = spoken_in(&r.formats, &m.captions);
    let mut streams = Streams {
        // An answer that does not say it leaves the language to the table's own request.
        language_asked: language.is_some(),
        language,
        dubs: Some(dubs),
        fetched: now,
        captions: m.captions.join("\n").into(),
        height: r.formats.iter().filter_map(|f| f.height).max(),
        fps: r.formats.iter().filter_map(|f| f.fps).map(|f| f.round() as u32).max(),
        codecs: codecs.join("\n").into(),
    };
    if let Some(path) = cache {
        let kept = crate::cache::Cache::open(path).and_then(|k| {
            k.put_details(&r.id, &d)?;
            k.put_social(&r.id, &social)?;
            if r.formats.is_empty() {
                return Ok(());
            }
            if !streams.language_asked
                && let Some(old) = k.get(&r.id, now)?.streams.filter(|s| s.language_asked)
            {
                (streams.language, streams.dubs, streams.language_asked) = (old.language, old.dubs, true);
            }
            k.put_streams(&r.id, &streams)
        });
        if let Err(e) = kept {
            log(&e);
        }
    }
    let has_formats = !r.formats.is_empty();
    update_row(&r.id, |row| {
        // Keep the short flag a search or the details gave (yt-dlp does not say).
        let short = row.details.as_ref().is_some_and(|x| x.short);
        let mut d = Details { short, ..d };
        // The same for the channel, when this answer lacks it.
        if let Some(old) = row.details.as_mut().filter(|_| !d.channel_asked) {
            d.channel = d.channel.take().or(old.channel.take());
            d.channel_id = d.channel_id.take().or(old.channel_id.take());
            d.handle = d.handle.take().or(old.handle.take());
            d.channel_asked = old.channel_asked;
        }
        let badge = row.social.as_ref().map(|x| (x.verified, x.verified_asked)).unwrap_or_default();
        row.details = Some(Box::new(d));
        row.social = Some(Box::new(Social {
            verified: social.verified.or(badge.0),
            verified_asked: badge.1,
            ..social
        }));
        if has_formats {
            // The language the table's own request gave stays when this answer does not say it.
            if !streams.language_asked
                && let Some(old) = row.streams.take().filter(|s| s.language_asked)
            {
                (streams.language, streams.dubs, streams.language_asked) = (old.language, old.dubs, true);
            }
            row.streams = Some(Box::new(streams));
        }
    });
}

/// Fill rows from what this Mac knows (no request): whether and how far they were watched, and from the cache what was fetched in the last 30 days, and channels' subscribers. Before they
/// are listed, so the sort and the filter place them by what the cache knows.
fn seed_from_cache(c: &mut Ctl, rows: &mut [Row]) {
    if rows.is_empty() {
        return;
    }
    if let Err(e) = crate::watched::known(rows) {
        log(&e);
    }
    let cache = crate::cache::Cache::open(&crate::cache::path()).inspect_err(|e| log(e)).ok();
    let now = crate::rows::now_unix();
    for r in rows {
        c.fetcher.from_cache += u64::from(seed_row(r, cache.as_ref(), &mut c.fetcher.channels, now));
        for source in [Source::Details, Source::Social, Source::Streams] {
            let key = (r.id.clone(), source);
            if c.fetcher.gone.contains(&key) {
                r.unavailable |= source.bit();
            } else if c.fetcher.tried.contains(&key) {
                r.failed |= source.bit();
            }
        }
    }
}

type Channels = std::collections::HashMap<Box<str>, u64>;

/// Fill one row from the cache. Whether the cache had the video itself (its channel's known subscribers alone do not
/// count).
fn seed_row(r: &mut Row, cache: Option<&crate::cache::Cache>, channels: &mut Channels, now: i64) -> bool {
    let e = cache.and_then(|k| k.get(&r.id, now).ok()).unwrap_or_default();
    let had = e.details.is_some() || e.social.is_some() || e.streams.is_some();
    r.details = e.details.map(Box::new).or(r.details.take());
    r.social = e.social.map(Box::new).or(r.social.take());
    r.streams = e.streams.map(Box::new).or(r.streams.take());
    // After the details: a Short's channel comes from them.
    if let Some(s) = r.channel_id().and_then(|ch| known_subscribers(ch, cache, channels, now))
        && r.social.as_ref().is_none_or(|x| x.subscribers.is_none())
    {
        r.learn_channel(Some(s), None);
    }
    had
}

/// A channel's subscribers when some video's request already gave them: from this session, else from the cache.
fn known_subscribers(ch: &str, cache: Option<&crate::cache::Cache>, channels: &mut Channels, now: i64) -> Option<u64> {
    if let Some(&n) = channels.get(ch) {
        return Some(n);
    }
    let n = cache?.channel(ch, now).ok()??;
    channels.insert(ch.into(), n);
    Some(n)
}

/// Every listed row of a channel gets what one video's request said about the channel.
fn share_channel(channels: &mut Channels, ch: &str, subscribers: Option<u64>, verified: Option<bool>) {
    if let Some(n) = subscribers {
        channels.insert(ch.into(), n);
    }
    if subscribers.is_none() && verified.is_none() {
        return;
    }
    let same: Vec<Box<str>> = table()
        .rows()
        .iter()
        .filter(|r| r.channel_id() == Some(ch))
        .map(|r| r.id.clone())
        .collect();
    for id in same {
        update_row(&id, |r| r.learn_channel(subscribers, verified));
    }
}

/// A row's details came, and with them perhaps its channel (a Short's): its subscribers need no request when they are
/// known, and those this row already had serve the channel's other videos.
fn channel_arrived(id: &str, cache: Option<&crate::cache::Cache>, channels: &mut Channels, now: i64) {
    let (ch, own) = {
        let t = table();
        let Some(r) = t.row(id) else { return };
        let Some(ch) = r.channel_id() else { return };
        let own = r.social.as_ref().and_then(|s| Some((s.subscribers?, s.fetched)));
        (ch.to_string(), own)
    };
    if let Some(n) = known_subscribers(&ch, cache, channels, now) {
        if own.is_none() {
            update_row(id, |r| r.learn_channel(Some(n), None));
        }
    } else if let Some((n, at)) = own {
        if let Some(k) = cache {
            let _ = k.put_channel(&ch, n, at).inspect_err(|e| log(e));
        }
        share_channel(channels, &ch, Some(n), None);
    }
}

/// Start the worker when there is something to fetch and nothing stopped it.
fn kick_fetcher(c: &mut Ctl) {
    let f = &c.fetcher;
    let t = table();
    if f.cancel.is_some() || f.stopped.is_some() || f.paused || t.loaded() == 0 || !t.fetches() {
        return;
    }
    let w = crate::enrich::Wants::of(&t.used_fields());
    if crate::enrich::next_job(&t, w, &f.tried, &f.channels, crate::rows::now_unix()).is_none() {
        return;
    }
    drop(t);
    let cancel = Arc::new(AtomicBool::new(false));
    c.fetcher.cancel = Some(cancel.clone());
    std::thread::spawn(move || fetch_worker(cancel));
}

/// The worker: picks the next request, waits for the budget, fetches, and puts the answer into the row (by id) and
/// the cache. Ends when nothing is left, when stopped, or at a refusal.
fn fetch_worker(cancel: Arc<AtomicBool>) {
    use crate::enrich::{Error, Outcome};
    let open = || crate::cache::Cache::open(&crate::cache::path()).inspect_err(|e| log(e)).ok();
    let mut cache_generation = ctl().lock().unwrap().fetcher.cache_generation;
    let mut cache = open();
    loop {
        let (id, source, visitor, background) = {
            let mut c = ctl().lock().unwrap();
            let now = crate::rows::now_unix();
            let job = if cancel.load(Relaxed) {
                None
            } else {
                let t = table();
                let w = crate::enrich::Wants::of(&t.used_fields());
                let next = |t: &Table| crate::enrich::next_job(t, w, &c.fetcher.tried, &c.fetcher.channels, now);
                t.fetches().then(|| next(&t)).flatten()
            };
            let Some((id, source)) = job else {
                // Only the current worker clears the state: one told to stop may end after a new one started.
                if c.fetcher.cancel.as_ref().is_some_and(|x| Arc::ptr_eq(x, &cancel)) {
                    c.fetcher.cancel = None;
                    c.fetcher.current = None;
                    push_status(&c);
                }
                return;
            };
            c.fetcher.current = Some((id.clone(), source));
            let background = playing_now(&c);
            (id, source, c.visitor.clone(), background)
        };
        // The budget: one request at a time, about 500 an hour for all three requests.
        loop {
            let w = ctl().lock().unwrap().fetcher.budget.wait(Instant::now());
            if w.is_zero() || cancel.load(Relaxed) {
                break;
            }
            std::thread::sleep(w.min(Duration::from_millis(250)));
        }
        if cancel.load(Relaxed) {
            continue; // ends at the top
        }
        ctl().lock().unwrap().fetcher.budget.take(Instant::now());
        let res = crate::enrich::fetch(source, &id, visitor.as_deref(), &cancel, background);
        let mut c = ctl().lock().unwrap();
        if c.fetcher.cache_generation != cache_generation {
            drop(cache.take()); // closed before the new file is made
            cache = open();
            cache_generation = c.fetcher.cache_generation;
        }
        let key = (Box::from(id.as_str()), source);
        match res {
            Ok(Outcome::Details(d)) => {
                if let Some(k) = &cache {
                    let _ = k.put_details(&id, &d).inspect_err(|e| log(e));
                }
                update_row(&id, |r| r.details = Some(Box::new(d)));
                channel_arrived(&id, cache.as_ref(), &mut c.fetcher.channels, crate::rows::now_unix());
                c.fetcher.done[0] += 1;
                c.fetcher.failures_in_a_row = 0;
            }
            Ok(Outcome::Social(s)) => {
                let chan = table().row(&id).and_then(|r| r.channel_id().map(str::to_string));
                if let Some(k) = &cache {
                    let _ = k.put_social(&id, &s).inspect_err(|e| log(e));
                    if let (Some(ch), Some(n)) = (&chan, s.subscribers) {
                        let _ = k.put_channel(ch, n, s.fetched).inspect_err(|e| log(e));
                    }
                }
                if let Some(ch) = &chan {
                    share_channel(&mut c.fetcher.channels, ch, s.subscribers, s.verified);
                }
                update_row(&id, |r| r.social = Some(Box::new(s)));
                c.fetcher.done[1] += 1;
                c.fetcher.failures_in_a_row = 0;
            }
            Ok(Outcome::Streams(s)) => {
                if let Some(k) = &cache {
                    let _ = k.put_streams(&id, &s).inspect_err(|e| log(e));
                }
                update_row(&id, |r| r.streams = Some(Box::new(s)));
                c.fetcher.done[2] += 1;
                c.fetcher.failures_in_a_row = 0;
            }
            Ok(Outcome::Unavailable(why)) => {
                c.fetcher.tried.insert(key.clone());
                c.fetcher.gone.insert(key);
                update_row(&id, |r| r.unavailable |= source.bit());
                c.fetcher.unavailable += 1;
                c.fetcher.last_error = Some(format!("{id}: {why}"));
            }
            Err(Error::Cancelled) => {}
            Err(Error::Refused(why)) => {
                stop_fetcher(&mut c, &why, source, &id);
                return;
            }
            Err(Error::Other(why)) => {
                c.fetcher.tried.insert(key);
                update_row(&id, |r| r.failed |= source.bit());
                c.fetcher.failed += 1;
                c.fetcher.failures_in_a_row += 1;
                c.fetcher.last_error = Some(format!("{id}: {why}"));
                if c.fetcher.failures_in_a_row >= FAILURES_TO_STOP {
                    let why = format!("{FAILURES_TO_STOP} requests in a row failed, the last: {why}");
                    stop_fetcher(&mut c, &why, source, &id);
                    return;
                }
            }
        }
        push_status(&c);
    }
}

/// Stop by itself: say why (log, the window's footer, `enrich` status) and stay stopped until started again by hand.
fn stop_fetcher(c: &mut Ctl, why: &str, source: crate::rows::Source, id: &str) {
    // Without the video: the list may be the history.
    log(&format!("details stopped ({}): {why}", source.name()));
    c.fetcher.stopped = Some(json!({"reason": why, "source": source.name(), "video_id": id, "unix_s": crate::rows::now_unix()}));
    if let Some(x) = c.fetcher.cancel.take() {
        x.store(true, Relaxed);
    }
    c.fetcher.current = None;
    set_fetching(false);
    push_status(c);
}

/// The fetcher's progress, for `enrich` (the socket has no push: clients poll).
fn fetcher_status(c: &mut Ctl) -> Value {
    let now = crate::rows::now_unix();
    let t = table();
    let w = crate::enrich::Wants::of(&t.used_fields());
    let f = &mut c.fetcher;
    let state = if f.cancel.is_some() {
        "running"
    } else if f.stopped.is_some() {
        "stopped"
    } else if f.paused {
        "paused"
    } else {
        "idle"
    };
    let p = match t.fetches() {
        true => crate::enrich::pending(&t, w, &f.tried, &f.channels, now),
        false => [0; 3],
    };
    let wait = f.budget.wait(Instant::now());
    json!({
        "state": state,
        "stopped": f.stopped,
        "current": f.current.as_ref().map(|(id, s)| json!({"video_id": id, "source": s.name()})),
        "pending": {"details": p[0], "social": p[1], "streams": p[2]},
        "done": {"details": f.done[0], "social": f.done[1], "streams": f.done[2], "from_cache": f.from_cache,
            "unavailable": f.unavailable, "failed": f.failed},
        "requests_last_hour": f.budget.last_hour(),
        "per_hour": crate::enrich::PER_HOUR,
        "next_request_in_s": (wait.as_secs_f64() * 10.0).round() / 10.0,
        "on_demand": w.sources().iter().map(|s| s.name()).collect::<Vec<_>>(),
        "last_error": f.last_error,
    })
}

/// The `enrich` method: start (also after a refusal, and trying again what failed), stop, or status.
fn enrich_method(params: &Value) -> Result<Value, String> {
    let action = params.get("action").and_then(Value::as_str).unwrap_or("status");
    let mut c = ctl().lock().unwrap();
    match action {
        "start" => {
            c.fetcher.stopped = None;
            c.fetcher.paused = false;
            c.fetcher.tried.clear();
            c.fetcher.gone.clear();
            c.fetcher.failures_in_a_row = 0;
            table().clear_tried();
            set_fetching(true);
            kick_fetcher(&mut c);
            push_status(&c);
        }
        "stop" => {
            c.fetcher.paused = true;
            if let Some(x) = c.fetcher.cancel.take() {
                x.store(true, Relaxed);
            }
            c.fetcher.current = None;
            set_fetching(false);
            push_status(&c);
        }
        "status" => {}
        _ => return Err(format!("enrich takes start, stop or status, not {action}")),
    }
    Ok(fetcher_status(&mut c))
}

/// The `view` method: save the table's columns, sort and filter under a name, load one, list them, or delete one.
fn view_method(params: &Value) -> Result<Value, String> {
    let action = params.get("action").and_then(Value::as_str).unwrap_or("list");
    let name = params.get("name").and_then(Value::as_str);
    let need = || name.ok_or_else(|| format!("view {action} needs a name"));
    let mut c = ctl().lock().unwrap();
    let data = crate::views::dir();
    match action {
        "save" => {
            let view = table().view_json();
            let path = crate::views::save(&data, need()?, &view)?;
            Ok(json!({"saved": path, "view": view}))
        }
        "load" => {
            let v = crate::views::find(&data, &c.config_dir, need()?)?;
            {
                let mut t = table();
                t.apply_view(&v)?;
                crate::layout::touch(t.revision);
            }
            kick_fetcher(&mut c);
            show_table(&c);
            Ok(table_state(&c))
        }
        "delete" => Ok(json!({"deleted": crate::views::delete(&data, need()?)?})),
        "list" => Ok(json!({"views": crate::views::list(&data, &c.config_dir)})),
        _ => Err(format!("view takes save, load, list or delete, not {action}")),
    }
}

/// The `cache` method: status, or clear (also the menu's Clear Table Cache).
fn cache_method(params: &Value) -> Result<Value, String> {
    let action = params.get("action").and_then(Value::as_str).unwrap_or("status");
    let path = crate::cache::path();
    let mut c = ctl().lock().unwrap();
    match action {
        "clear" => {
            crate::cache::clear(&path)?;
            c.fetcher.channels.clear();
            c.fetcher.cache_generation += 1;
            log("table cache cleared");
        }
        "status" => {}
        _ => return Err(format!("cache takes status or clear, not {action}")),
    }
    drop(c);
    let (videos, channels) = if path.exists() {
        crate::cache::Cache::open(&path)?.counts()?
    } else {
        (0, 0)
    };
    let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
    Ok(json!({"path": path, "videos": videos, "channels": channels, "bytes": bytes, "keep_days": crate::cache::KEEP_S / 86400}))
}

fn forward(method: &str, params: &Value) -> Result<Value, String> {
    let c = ctl().lock().unwrap();
    let p = c.player.as_ref().ok_or("nothing is playing")?;
    player_call(p, method, params.clone())?;
    Ok(status_of(&c))
}

/// The YouTube video in the video window, by its id, and the one whose player died there.
fn loaded_video(c: &Ctl) -> Option<String> {
    let lost = || c.lost.as_ref().and_then(|l| link::canonical(l["url"].as_str()?));
    let key = c.loaded_key.clone().filter(|_| c.player.is_some()).or_else(lost)?;
    link::video_id(&key).map(str::to_string)
}

/// The `open_in_browser` method: a video's YouTube page in the browser of the settings (elsewhere.rs), at the place where
/// the video is, and the app paused before it opens, so two sounds never play together.
fn open_in_browser(params: &Value) -> Result<Value, String> {
    use crate::elsewhere;
    let asked = match params["video"].as_str().map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => Some(
            link::canonical(v)
                .or_else(|| link::canonical(&format!("https://www.youtube.com/watch?v={v}")))
                .ok_or("not a YouTube video's link or ID")?,
        ),
        None => None,
    };
    let (browser, loaded, status) = {
        let c = ctl().lock().unwrap();
        let status = c.player.as_ref().map(|_| status_of(&c));
        (c.settings.browser.clone(), loaded_video(&c), status)
    };
    let id = match &asked {
        Some(url) => link::video_id(url).map(str::to_string),
        None => loaded.clone(),
    };
    let id = id.ok_or("No YouTube video is open.")?;
    let plan = elsewhere::plan(&browser)?; // before anything is paused
    let state = status.as_ref().and_then(|s| s["state"].as_str()).unwrap_or("").to_string();
    let named = asked.as_deref().and_then(link::start_seconds).map(|s| s as f64);
    note_watched(crate::watched::flush());
    let at_s = if named.is_some() {
        named
    } else if loaded.as_deref() == Some(id.as_str()) {
        // Until the first picture, the place it was asked to start at. A video that is over starts at its beginning.
        let place = || PLACE.lock().unwrap().as_ref().map(|p| p.at_s);
        let length = status.as_ref().and_then(|s| s["duration_s"].as_f64());
        let at = status.as_ref().and_then(|s| s["position_s"].as_f64()).or_else(place);
        at.filter(|_| state != "ended" && !LIVE.load(Relaxed))
            .filter(|at| length.is_none_or(|l| *at < l - 1.0))
    } else {
        crate::watched::resume_at(&id)?
    };
    let playing = matches!(state.as_str(), "playing" | "stalled" | "loading" | "resolving");
    if playing && forward("pause", &json!({})).is_err() {
        // Nothing to pause yet: YouTube is still asked for its streams. It would begin to play beside the browser.
        handle("stop", &json!({})).map_err(|e| e.1)?;
    }
    let url = elsewhere::page(&id, at_s);
    if let Err(e) = elsewhere::open(&plan, &url) {
        if playing {
            let _ = forward("resume", &json!({}));
        }
        return Err(e);
    }
    if plan.profile.is_some() {
        // The second start of Chrome that carried the link has ended by now, and with it its place in front.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(1200));
            ffi::activate_app(elsewhere::CHROME_ID);
        });
    }
    Ok(json!({"url": url, "browser": plan.browser, "profile": plan.profile, "paused": playing, "note": plan.note}))
}

/// Play the video whose player process died from where it was.
fn go_on() -> Result<Value, String> {
    let mut lost = ctl().lock().unwrap().lost.take().ok_or("nothing is playing")?;
    lost["goes_on"] = json!(true);
    play(&lost)
}

fn quit(why: &str) {
    log(&format!("quitting: {why}"));
    crate::layout::flush();
    {
        let mut c = ctl().lock().unwrap();
        if let Some(x) = c.fetcher.cancel.take() {
            x.store(true, Relaxed);
        }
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
        "watched" => watched_method(params).map_err(fail),
        "open_in_browser" => open_in_browser(params).map_err(fail),
        "resume" | "toggle" if ctl().lock().unwrap().lost.is_some() => go_on().map_err(fail),
        "pause" | "resume" | "toggle" => forward(method, params).map_err(fail),
        "seek" => {
            let pos = params.get("position_s").and_then(Value::as_f64);
            let delta = params.get("delta_s").and_then(Value::as_f64);
            if pos.is_none() == delta.is_none() {
                return Err((-32602, "seek needs exactly one of position_s or delta_s".into()));
            }
            forward(method, params).map_err(fail)
        }
        "jump" => {
            let way = match params.get("direction").and_then(Value::as_str) {
                Some("forward") => 1.0,
                Some("back") => -1.0,
                _ => return Err((-32602, "jump needs direction: forward or back".into())),
            };
            let by = match params.get("by_s") {
                None => f64::from(ctl().lock().unwrap().prefs.jump_step_s),
                Some(v) => match v.as_f64().filter(|b| *b > 0.0 && *b <= 86_400.0) {
                    Some(b) => b,
                    None => return Err((-32602, "by_s must be seconds above 0".into())),
                },
            };
            forward(method, &json!({"delta_s": way * by, "held": params["held"]})).map_err(fail)
        }
        "volume" => {
            let mut c = ctl().lock().unwrap();
            if let Some(v) = params.get("volume").and_then(Value::as_f64) {
                c.prefs.volume = v.clamp(0.0, 1.0);
            }
            if let Some(m) = params.get("mute").and_then(Value::as_bool) {
                c.prefs.mute = m;
                place_set("mute", json!(m));
            }
            note_audible(&mut c);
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
        "audio_language" => {
            let v = forward(method, params).map_err(fail);
            if let Ok(s) = &v {
                place_set("audio_chosen", s["stream"]["audio_chosen"].clone());
            }
            std::thread::spawn(push_menu_state);
            v
        }
        "table" => table_method(params).map_err(fail),
        "rows" => rows_method(params).map_err(fail),
        "copy" => copy_method(params).map_err(fail),
        "enrich" => enrich_method(params).map_err(fail),
        "cache" => cache_method(params).map_err(fail),
        "view" => view_method(params).map_err(fail),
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

/// Notice a player that ended by itself: its own window was closed (a normal stop), Q was pressed (quit the app too), or
/// it failed (kept as the error, in the video's window too, until the next play or stop).
fn watch_player() {
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let mut c = ctl().lock().unwrap();
        let Some(p) = c.player.as_mut() else { continue };
        let Ok(Some(status)) = p.child.try_wait() else { continue };
        let socket = p.socket.clone();
        c.player = None;
        let _ = std::fs::remove_file(&socket);
        note_watched(crate::watched::end());
        tableview::set_playing(None);
        ffi::bar_state("", 1.0);
        match status.code() {
            Some(0) => ffi::video_hide(),
            Some(player::EXIT_QUIT) => {
                drop(c);
                quit("Q in the player's window");
                return;
            }
            _ => {
                let place = PLACE.lock().unwrap().take();
                let at = place.as_ref().map_or(0.0, |p| p.at_s);
                ffi::video_message(&format!(
                    "The player stopped unexpectedly at {}. Press Space to go on from there.",
                    clock(at)
                ));
                log(&format!(
                    "the player process ended unexpectedly ({status}) at {at:.1} s of the video"
                ));
                c.lost = place.map(|p| p.request());
                c.error = Some(format!(
                    "the player process ended unexpectedly ({status}); resume goes on from {at:.1} s"
                ));
            }
        }
        drop(c);
        push_menu_state();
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

/// Whether the video with this link is loaded and not over, so a click on the Dock icon does not start it again.
fn is_loaded(url: &str) -> bool {
    let c = ctl().lock().unwrap();
    let (Some(p), Some(id)) = (&c.player, link::video_id(url)) else {
        return false;
    };
    c.loaded_key.as_deref().and_then(link::video_id) == Some(id)
        && player_call(p, "status", json!({})).is_ok_and(|s| !matches!(s["state"].as_str(), Some("ended" | "error")))
}

/// The Dock behaviour: play the YouTube link on the clipboard, replacing what plays; otherwise bring the results back as
/// they were left, with a short hint when nothing is listed. Only the rebuilt link leaves the app.
fn clipboard_action() {
    let url = ffi::clipboard_text().and_then(|t| link::canonical(&t));
    match url.filter(|u| !is_loaded(u)) {
        Some(url) => {
            let start = link::start_seconds(&url);
            from_window("play", &json!({"url": url, "start_s": start, "resume": true}));
        }
        None => {
            let dir = {
                let c = ctl().lock().unwrap();
                if let Some(p) = c
                    .player
                    .as_ref()
                    .filter(|p| !p.hosted.load(Relaxed) && ffi::video_window_id().is_none())
                {
                    // The player's own window (the fallback).
                    ffi::yield_activation(p.child.id());
                    let _ = player_call(p, "show", json!({}));
                }
                c.config_dir.clone()
            };
            // A listed search stays; the new videos take the place of an empty list or an older one of theirs.
            let (empty, feed) = {
                let t = table();
                (t.loaded() == 0, matches!(t.kind, Some(ListKind::Feed)))
            };
            if empty {
                ffi::window_message(&copy_hint());
            }
            show_window();
            if (empty || feed) && has_subscriptions(&dir) {
                from_window("feed", &json!({"show": true}));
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
            let direction = if value < 0.0 { "back" } else { "forward" };
            from_window("jump", &json!({"direction": direction, "by_s": value.abs()}));
        }
        ffi::EV_SEARCH => {
            if let Some(q) = ffi::library_query() {
                from_window("search", &json!({"query": q, "show": true}));
            }
        }
        ffi::EV_MORE => {
            load_more(&json!({"more": true}));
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
        _ => {} // closing the results window changes nothing: a video goes on playing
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
    tableview::init(&config_dir);
    crate::layout::start();
    let keep_on_top = prefs.keep_on_top;
    crate::watched::set_up(prefs.remember_watched, settings.watched.keep_days);
    if settings.watched.keep_days > 0 {
        std::thread::spawn(|| crate::watched::purge_old().inspect_err(|e| log(e)));
    }
    let signin = settings.signin.enabled;
    let browser = crate::elsewhere::short_name(&settings.browser);
    let audible = [prefs.volume, settings.player.volume.clamp(0.0, 1.0)]
        .into_iter()
        .find(|v| *v > 0.0)
        .unwrap_or(1.0);
    let _ = CTL.set(Arc::new(Mutex::new(Ctl {
        player: None,
        error: None,
        prefs,
        socket: sock.clone(),
        config_dir,
        resolved_cache: Vec::new(),
        loaded_key: None,
        lost: None,
        settings,
        audible,
        search_cancel: None,
        fetcher: Fetcher::default(),
        window_search: None,
        list_limit: None,
        list_missing: None,
        visitor: None,
    })));
    ffi::offer_signin(signin); // before the menus are made
    ffi::browser_name(&browser);
    ffi::app_init(brand::DISPLAY_NAME, w, h, on_window_event, false);
    ffi::window_set_size(w, h);
    ffi::set_command_handler(on_menu_command);
    ffi::set_placer(&crate::place::PLACER);
    ffi::video_on_top(keep_on_top);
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
    fn no_new_videos_only_when_every_channel_loaded() {
        let of = |channels, failed, empty| {
            let why = if failed > 0 { "no connection to YouTube" } else { "" };
            feed_message(
                &Loaded {
                    channels,
                    failed,
                    why: why.into(),
                    kept_from: None,
                },
                empty,
                None,
            )
        };
        assert_eq!(of(3, 0, true), "No new videos");
        assert_eq!(of(3, 0, false), "");
        assert_eq!(of(3, 2, false), "", "the line under the table counts them");
        assert_eq!(of(3, 3, true), "New videos could not be loaded: no connection to YouTube.");
        assert_eq!(
            of(3, 2, true),
            "Nothing new in the channels that loaded; 2 of 3 channels could not be loaded: no connection to YouTube."
        );
        assert!(of(0, 0, true).starts_with("No subscriptions yet"));
        let now = crate::rows::now_unix();
        let l = Loaded {
            channels: 62,
            failed: 62,
            why: "YouTube answered with error 503".into(),
            kept_from: Some(now - 9 * 86400),
        };
        let said = feed_message(&l, false, Some(now));
        assert!(
            said.starts_with("New videos could not be loaded: YouTube answered with error 503. Listed are those from 20"),
            "{said}"
        );
        assert!(said.ends_with(&format!(" Next try at {}.", clock_time(now))), "{said}");
        assert_eq!(clock_time(now).len(), 5, "today's has no date");
    }

    #[test]
    fn menu_commands_become_control_methods() {
        let cur = Prefs::from_settings(&Settings::default()).to_json();
        let p = |c: &str| parse_command(c, &cur);
        assert_eq!(p("toggle"), Some(("toggle".into(), json!({}))));
        let jump = |direction, by: Option<f64>, held| {
            let mut v = json!({"direction": direction, "held": held});
            if let Some(b) = by {
                v["by_s"] = json!(b);
            }
            Some(("jump".to_string(), v))
        };
        assert_eq!(p("seek:-10"), jump("back", Some(10.0), false));
        assert_eq!(p("seek:10:held"), jump("forward", Some(10.0), true));
        assert_eq!(p("jump:back"), jump("back", None, false));
        assert_eq!(p("jump:forward:held"), jump("forward", None, true));
        assert_eq!(p("set:jump_step_s=30"), Some(("options".into(), json!({"jump_step_s": 30.0}))));
        assert_eq!(p("set:quality=720"), Some(("options".into(), json!({"quality": "720"}))));
        assert_eq!(p("set:speed=1.5"), Some(("options".into(), json!({"speed": 1.5}))));
        assert_eq!(p("set:audio_only=toggle"), Some(("options".into(), json!({"audio_only": true}))));
        assert_eq!(p("set:hw_decode=toggle"), Some(("options".into(), json!({"hw_decode": false}))));
        assert_eq!(p("set:keep_on_top=toggle"), Some(("options".into(), json!({"keep_on_top": true}))));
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
    fn a_video_whose_player_died_goes_on_as_it_was_asked_for() {
        let p = Place {
            params: json!({"url": "u", "codec": "h264", "mute": true, "start_s": 5.0, "audio_chosen": "it"}),
            at_s: 83.5,
        };
        let want = json!({"url": "u", "codec": "h264", "mute": true, "start_s": 83.5, "audio_chosen": "it"});
        assert_eq!(p.request(), want);
    }

    #[test]
    fn the_language_menu_lists_the_original_first() {
        let t = |l: &str, n: &str, k: Value, p: bool| json!({"language": l, "name": n, "kind": k, "playing": p});
        let st = |tracks: Vec<Value>| json!({"muted": true, "stream": {"audio_tracks": tracks}});
        let en = || t("en", "English", json!("original"), false);
        let all = st(vec![
            t("en-desc", "English", json!("described"), false),
            t("es", "Spanish", json!("dubbed"), true),
            t("de", "German", json!("dubbed"), false),
            en(),
        ]);
        let s = Settings::default();
        let prefs = Prefs::from_settings(&s);
        let m = menu_state(&prefs, &s, Some(&all), &[]);
        assert_eq!(
            m["audio"],
            json!([
                ["audio:en", "English (original)", false],
                ["audio:de", "German (dubbed)", false],
                ["audio:es", "Spanish (dubbed)", true],
                ["audio:en-desc", "English (described)", false],
            ])
        );
        assert_eq!(m["options"]["mute"], true, "the video's own mute, not the app's");
        assert_eq!(menu_state(&prefs, &s, Some(&st(vec![en()])), &[])["audio"], json!([]));
        assert_eq!(menu_state(&prefs, &s, None, &[])["audio"], json!([]));
    }

    #[test]
    fn a_link_starts_where_it_says() {
        let start = |p: Value| with_links_start(&p)["start_s"].clone();
        assert_eq!(start(json!({"url": "https://youtu.be/aaaaaaaaaaa?t=1m30s"})), 90);
        assert_eq!(start(json!({"url": "https://youtu.be/aaaaaaaaaaa?t=90", "start_s": null})), 90);
        assert_eq!(start(json!({"url": "https://youtu.be/aaaaaaaaaaa?t=90", "start_s": 0})), 0);
        assert_eq!(start(json!({"url": "https://youtu.be/aaaaaaaaaaa"})), Value::Null);
        assert_eq!(start(json!({"url": "/a/file.webm?t=90"})), Value::Null);
    }

    #[test]
    fn what_the_window_says_about_a_named_video() {
        let named = |url: &str, objection: Option<&str>| Named {
            row: result("aaaaaaaaaaa"),
            url: url.into(),
            objection: objection.map(Into::into),
        };
        let w = "https://www.youtube.com/watch?v=aaaaaaaaaaa";
        assert_eq!(named(w, None).note(), None);
        let n = named(&format!("{w}&t=1500"), Some("Sign in to confirm your age"));
        assert_eq!(
            n.note().as_deref(),
            Some("Plays from 25:00 · YouTube says about this video: Sign in to confirm your age")
        );
        let j = n.to_json();
        assert_eq!((&j["start_s"], &j["details"]["id"]), (&json!(1500), &json!("aaaaaaaaaaa")));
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
            at: CursorAt::Query("mahler 5 \"Adagietto\" ü".into(), None),
        };
        assert_eq!(Cursor::decode(&q.encode()), Some(q));
        let p = Cursor {
            skip: 3,
            at: CursorAt::Query("tokyo".into(), Some("EgQIAxgC".into())),
        };
        assert_eq!(p.encode(), "3~746f6b796f!EgQIAxgC");
        assert_eq!(Cursor::decode(&p.encode()), Some(p));
        assert_eq!(Cursor::decode("3~746f6b796f!bad params"), None);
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

    /// Subscribers are fetched once per channel, so a Short finds them under the channel its details name.
    #[test]
    fn a_shorts_subscribers_come_from_its_channel() {
        use crate::enrich::{Wants, needs};
        use crate::rows::Details;
        let dir = std::env::temp_dir().join(format!("vf-seed-test-{}", std::process::id()));
        let path = dir.join("c.sqlite");
        let now = crate::rows::now_unix();
        let subs = Wants {
            subscribers: true,
            ..Default::default()
        };
        {
            let k = crate::cache::Cache::open(&path).unwrap();
            let d = Details {
                fetched: now,
                channel: Some("Fetched".into()),
                channel_id: Some("UCfetched".into()),
                channel_asked: true,
                ..Default::default()
            };
            k.put_details("sssssssss01", &d).unwrap();
            k.put_channel("UCfetched", 1000, now).unwrap();
            let mut channels = Channels::new();
            let mut r = result("sssssssss01");
            assert!(seed_row(&mut r, Some(&k), &mut channels, now));
            assert_eq!(r.channel(), Some("Fetched"));
            assert_eq!(r.social.as_ref().and_then(|s| s.subscribers), Some(1000));
            assert!(!needs(&r, Source::Social, subs, &channels, now), "no request");
            let mut unseen = result("sssssssss02");
            assert!(!seed_row(&mut unseen, Some(&k), &mut channels, now));
            assert!(needs(&unseen, Source::Social, subs, &channels, now));

            // The same in the window's list, where the channel arrives later, with the details.
            table().replace(ListKind::Search("q".into()), vec![result("sssssssss03"), result("sssssssss04")]);
            let arrive = |id: &str, channels: &mut Channels| {
                update_row(id, |r| {
                    r.details = Some(Box::new(Details {
                        channel_id: Some("UCother".into()),
                        ..Default::default()
                    }))
                });
                channel_arrived(id, Some(&k), channels, now);
            };
            update_row("sssssssss03", |r| {
                r.social = Some(Box::new(crate::rows::Social {
                    fetched: now,
                    subscribers: Some(7),
                    ..Default::default()
                }))
            });
            arrive("sssssssss03", &mut channels);
            assert_eq!(channels.get("UCother"), Some(&7), "what a video had serves its channel");
            assert_eq!(k.channel("UCother", now).unwrap(), Some(7));
            arrive("sssssssss04", &mut channels);
            let of = |id: &str| table().row(id).and_then(|r| r.social.as_ref()?.subscribers);
            assert_eq!(of("sssssssss04"), Some(7));
            share_channel(&mut channels, "UCother", Some(8), Some(true));
            assert_eq!((of("sssssssss03"), of("sssssssss04")), (Some(8), Some(8)));
            assert_eq!(table().row("sssssssss04").unwrap().verified(), Some(true));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_played_video_gives_its_language() {
        use crate::rows::LanguageFrom::{Captions, Original};
        let f = |language: &str, preference: i64| crate::extractor::Format {
            acodec: "opus".into(),
            vcodec: "none".into(),
            language: (!language.is_empty()).then(|| language.to_string()),
            language_preference: Some(preference),
            ..Default::default()
        };
        let auto = |l: &[&str]| l.iter().map(|l| format!("{l} (auto)")).collect::<Vec<_>>();
        let dubbed = [f("de-DE", -1), f("en-US", 10), f("en-US-desc", -10), f("ja", -1)];
        assert_eq!(
            spoken_in(&dubbed, &auto(&["de", "en", "ja"])),
            (Some(("en-US".into(), Original)), 2)
        );
        // yt-dlp itself takes a lone track's language from the automatic captions: still an inference.
        assert_eq!(spoken_in(&[f("ja", -1)], &auto(&["ja"])), (Some(("ja".into(), Captions)), 0));
        assert_eq!(
            spoken_in(&[f("", -1)], &["en".to_string()]),
            (None, 0),
            "uploaded captions say nothing"
        );
    }

    /// A signed-in answer can describe a private video, so it stays out of the file; a signed-out one is kept.
    #[test]
    fn a_signed_in_play_is_not_cached() {
        let dir = std::env::temp_dir().join(format!("vf-play-test-{}", std::process::id()));
        let path = dir.join("c.sqlite");
        let r: crate::extractor::Resolved = serde_json::from_value(json!({
            "id": "ppppppppp01", "title": "Mine", "duration_s": 5.0, "video_url": "", "audio_url": null, "video_format": "",
            "audio_format": null, "vcodec": "", "width": null, "height": null, "fps": null, "extractor_ms": 0,
            "meta": {"like_count": 3}
        }))
        .unwrap();
        seed_from_play(&r, None);
        assert!(!path.exists());
        seed_from_play(&r, Some(&path));
        let kept = crate::cache::Cache::open(&path)
            .unwrap()
            .get("ppppppppp01", crate::rows::now_unix())
            .unwrap();
        assert_eq!(kept.details.unwrap().likes, Some(3));
        std::fs::remove_dir_all(&dir).unwrap();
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
