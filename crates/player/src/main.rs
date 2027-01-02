//! The one binary: the player app (`app`) and its command line (every other command), which talks to the app over the
//! control socket. Output is JSON on stdout; exit codes: 0 ok, 1 the operation failed, 2 usage, 3 the app is not running.
mod app;
mod audio;
mod brand;
mod browser;
mod cache;
mod collate;
mod elsewhere;
mod engine;
mod enrich;
mod extractor;
mod feeds;
mod ffi;
mod filter;
mod jump;
mod lang;
mod layout;
mod link;
mod locate;
mod mcp;
mod mp4index;
mod net;
mod options;
mod place;
mod player;
mod recovery;
mod ring;
mod rows;
mod rpc;
mod settings;
mod signin;
mod sqlite;
mod start;
mod sync;
mod table;
mod tableview;
mod timing;
mod views;
mod watchdog;
mod watched;
mod ytdlp;
mod ytsearch;

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

pub struct Global {
    pub socket: PathBuf,
    pub config_dir: PathBuf,
}

/// Print one JSON answer. A closed standard output (`| head`) is not an error worth a panic: CLI commands end there by
/// SIGPIPE like any Unix tool (`quiet_broken_pipe`), and where SIGPIPE is ignored the write error is dropped.
fn out(v: &Value) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{}", serde_json::to_string_pretty(v).unwrap_or_default()).and_then(|()| o.flush());
}

/// Command-line commands end quietly when their reader goes away, with the usual status (killed by SIGPIPE, 141 in a
/// shell), instead of Rust's default: SIGPIPE ignored, so `println!` panics on the broken pipe and the process aborts
/// with a crash report. The app and the player keep it ignored: a client that hangs up must not kill them.
fn quiet_broken_pipe() {
    // SAFETY: restoring the default disposition of one signal; no handler runs Rust code.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

fn fail(code: u8, msg: impl Into<String>) -> ExitCode {
    out(&json!({"error": msg.into()}));
    ExitCode::from(code)
}

fn usage() -> ExitCode {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "usage: {} <command> [args] [--socket <path>] [--config-dir <dir>]   ({} schema lists every command)",
        brand::COMMAND,
        brand::COMMAND
    );
    ExitCode::from(2)
}

/// Pull `--name value` out of args.
fn take_opt(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    if i + 1 >= args.len() {
        return None;
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Some(v)
}
fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    let n = args.len();
    args.retain(|a| a != name);
    args.len() != n
}

fn log_path() -> PathBuf {
    settings::log_dir().join("app.log")
}

/// Start the app in the background when no app answers on the socket, and wait until it listens.
pub fn ensure_app(g: &Global) -> Result<(), String> {
    if rpc::call(&g.socket, "status", json!({}), Duration::from_secs(5)).is_ok() {
        return Ok(());
    }
    let exe = own_exe()?;
    let log = log_path();
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| format!("{}: {e}", log.display()))?;
    use std::os::unix::process::CommandExt;
    Command::new(exe)
        .arg("app")
        .arg("--socket")
        .arg(&g.socket)
        .arg("--config-dir")
        .arg(&g.config_dir)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(f.try_clone().map_err(|e| e.to_string())?)
        .stderr(f)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("could not start the app: {e}"))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(100));
        if rpc::call(&g.socket, "status", json!({}), Duration::from_secs(2)).is_ok() {
            return Ok(());
        }
    }
    Err(format!("the app did not start; see {}", log.display()))
}

/// This binary's real path (a `vanflick` on PATH may be a symbolic link into the app bundle).
fn own_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(std::fs::canonicalize(&exe).unwrap_or(exe))
}

/// Whether this binary runs from inside an app bundle (<Name>.app/Contents/MacOS/...).
fn bundled() -> bool {
    own_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// Started from Finder or the Dock. When an app already runs (started from the command line), hand it the copied link
/// and exit; otherwise run the app, which reads the clipboard once it is up.
fn dock_launch(g: &Global) -> ExitCode {
    if rpc::call(&g.socket, "status", json!({}), Duration::from_secs(2)).is_ok() {
        if let Some(url) = ffi::clipboard_text().and_then(|t| link::canonical(&t)) {
            let _ = rpc::call(
                &g.socket,
                "play",
                json!({"url": url, "start_s": link::start_seconds(&url), "resume": true}),
                Duration::from_secs(10),
            );
        }
        return ExitCode::SUCCESS;
    }
    match load_settings(g) {
        Ok(l) => match app::run(l.settings, g.socket.clone(), g.config_dir.clone(), true, true) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(1, e),
        },
        Err(e) => fail(1, e),
    }
}

fn client(g: &Global, method: &str, params: Value) -> ExitCode {
    match rpc::call(&g.socket, method, params, Duration::from_secs(30)) {
        Ok(v) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(None) => fail(3, format!("the app is not running (no answer on {})", g.socket.display())),
        Err(Some(e)) => fail(1, e),
    }
}

fn play(g: &Global, mut args: Vec<String>) -> ExitCode {
    let codec = take_opt(&mut args, "--codec");
    let start = take_opt(&mut args, "--start");
    let mute = take_flag(&mut args, "--mute");
    let no_wait = take_flag(&mut args, "--no-wait");
    let resume = take_flag(&mut args, "--resume");
    let [url] = args.as_slice() else { return usage() };
    let mut params = json!({"url": url});
    if let Some(c) = codec {
        params["codec"] = json!(c);
    }
    if let Some(s) = start {
        match s.parse::<f64>() {
            Ok(v) => params["start_s"] = json!(v),
            Err(_) => return fail(2, format!("--start takes seconds, not {s}")),
        }
    }
    if mute {
        params["mute"] = json!(true);
    }
    if resume {
        params["resume"] = json!(true);
    }
    if let Err(e) = ensure_app(g) {
        return fail(1, e);
    }
    if let Err(e) = rpc::call(&g.socket, "play", params, Duration::from_secs(10)) {
        return fail(1, e.unwrap_or_else(|| "the app stopped answering".into()));
    }
    if no_wait {
        return client(g, "status", json!({}));
    }
    // Wait until the video plays (or fails): resolving takes a few seconds.
    let t0 = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let s = match rpc::call(&g.socket, "status", json!({}), Duration::from_secs(5)) {
            Ok(s) => s,
            Err(e) => return fail(1, e.unwrap_or_else(|| "the app stopped answering".into())),
        };
        let state = s.get("state").and_then(Value::as_str).unwrap_or("");
        let frames = s.pointer("/frames/enqueued").and_then(Value::as_i64).unwrap_or(0);
        // Audio only has no frames: the sound reaching the sink is enough.
        let sound = s.pointer("/options/audio_only").and_then(Value::as_bool) == Some(true)
            && s.pointer("/audio/buffers").and_then(Value::as_i64).unwrap_or(0) > 0;
        if (state == "playing" && (frames > 0 || sound)) || state == "error" || state == "ended" || t0.elapsed() > Duration::from_secs(180)
        {
            out(&s);
            return if state == "error" { ExitCode::from(1) } else { ExitCode::SUCCESS };
        }
    }
}

fn search(g: &Global, mut args: Vec<String>) -> ExitCode {
    let limit = take_opt(&mut args, "--limit");
    let cursor = take_opt(&mut args, "--cursor");
    let more = take_flag(&mut args, "--more");
    let show = take_flag(&mut args, "--show");
    let youtube_filter = take_flag(&mut args, "--youtube-filter");
    // One of: a query, --cursor (an earlier answer's next), --more (the next page of the window's search).
    let mut params = match (args.is_empty(), cursor, more) {
        (false, None, false) => json!({"query": args.join(" ")}),
        (true, Some(c), false) => json!({"cursor": c}),
        (true, None, true) => json!({"more": true}),
        _ => return usage(),
    };
    params["show"] = json!(show);
    if youtube_filter {
        params["youtube_filter"] = json!(true);
    }
    if let Some(l) = limit {
        match l.parse::<u32>() {
            Ok(n) => params["limit"] = json!(n),
            Err(_) => return fail(2, format!("--limit takes a number, not {l}")),
        }
    }
    if let Err(e) = ensure_app(g) {
        return fail(1, e);
    }
    match rpc::call(&g.socket, "search", params, Duration::from_secs(120)) {
        Ok(v) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(1, e.unwrap_or_else(|| "the app stopped answering".into())),
    }
}

/// New videos from the subscribed channels. Read here unless --show asks the app to list them in its window.
fn feed(g: &Global, mut args: Vec<String>) -> ExitCode {
    let days = take_opt(&mut args, "--days");
    let limit = take_opt(&mut args, "--limit");
    let show = take_flag(&mut args, "--show");
    if !args.is_empty() {
        return usage();
    }
    let mut params = json!({"show": show});
    for (name, v) in [("days", days), ("limit", limit)] {
        if let Some(v) = v {
            match v.parse::<u32>() {
                Ok(n) => params[name] = json!(n),
                Err(_) => return fail(2, format!("--{name} takes a number, not {v}")),
            }
        }
    }
    if show {
        if let Err(e) = ensure_app(g) {
            return fail(1, e);
        }
        return match rpc::call(&g.socket, "feed", params, Duration::from_secs(60)) {
            Ok(v) => {
                out(&v);
                ExitCode::SUCCESS
            }
            Err(e) => fail(1, e.unwrap_or_else(|| "the app stopped answering".into())),
        };
    }
    match app::feed_json(&g.config_dir, &params, None) {
        Ok((v, ..)) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(1, e),
    }
}

/// History or Watch Later through the app (the extractor runs there, never while a video plays).
fn account_list(g: &Global, cmd: &str, mut args: Vec<String>) -> ExitCode {
    let limit = take_opt(&mut args, "--limit");
    let show = take_flag(&mut args, "--show");
    if !args.is_empty() {
        return usage();
    }
    let mut params = json!({"show": show});
    if let Some(l) = limit {
        match l.parse::<u32>() {
            Ok(n) => params["limit"] = json!(n),
            Err(_) => return fail(2, format!("--limit takes a number, not {l}")),
        }
    }
    if let Err(e) = ensure_app(g) {
        return fail(1, e);
    }
    match rpc::call(&g.socket, &cmd.replace('-', "_"), params, Duration::from_secs(120)) {
        Ok(v) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(1, e.unwrap_or_else(|| "the app stopped answering".into())),
    }
}

/// watched [--limit <n>] [--offset <n>] [--show] | watched remove <id or link>... | watched clear: the watched list, through
/// the app, whose window then changes with it, or from the file when no app runs.
fn watched_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let mut params = json!({"action": "list"});
    for (flag, key) in [("--limit", "limit"), ("--offset", "offset")] {
        if let Some(v) = take_opt(&mut args, flag) {
            match v.parse::<u32>() {
                Ok(n) => params[key] = json!(n),
                Err(_) => return fail(2, format!("{flag} takes a number, not {v}")),
            }
        }
    }
    let show = take_flag(&mut args, "--show");
    match args.first().map(String::as_str) {
        None => {}
        Some("list" | "clear") if args.len() == 1 => params["action"] = json!(args[0]),
        Some("remove") if args.len() > 1 => {
            params = json!({"action": "remove", "ids": args[1..]});
        }
        _ => return usage(),
    }
    if show {
        params["show"] = json!(true);
        if let Err(e) = ensure_app(g) {
            return fail(1, e);
        }
    }
    let answer = match rpc::call(&g.socket, "watched", params.clone(), Duration::from_secs(30)) {
        Err(None) => load_settings(g).and_then(|l| {
            let prefs = options::Prefs::load(&options::state_path(), options::Prefs::from_settings(&l.settings));
            watched::set_up(prefs.remember_watched, l.settings.watched.keep_days);
            watched::purge_old()?;
            Ok(watched::method(&params)?.0)
        }),
        r => r.map_err(Option::unwrap_or_default),
    };
    match answer {
        Ok(v) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(1, e),
    }
}

/// On standard error, so a terminal does not seem to hang while macOS waits for an answer.
fn say_asking() {
    eprintln!("{}", signin::asking_text());
}

/// signin browser (sign in in a throwaway Chrome window) | set (the cookie from standard input into the Keychain) |
/// status | hand-over (to another build, at installation) | remove. The cookie is never printed, and none of these makes
/// macOS ask anything.
fn signin_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let signin = load_settings(g).map(|l| l.settings.signin).unwrap_or_default();
    let answer = |r: Result<Value, String>| match r {
        Ok(v) => {
            out(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(1, e),
    };
    let account = take_opt(&mut args, "--account").or(signin.account);
    let minutes = take_opt(&mut args, "--minutes").map_or(Ok(10), |m| m.parse::<u64>());
    let display = take_opt(&mut args, "--display").map_or(Ok(0), |d| d.parse::<u32>());
    let (from_app, own) = (take_flag(&mut args, "--from-app"), take_flag(&mut args, "--own"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["browser"] => {
            let (Ok(minutes), Ok(display)) = (minutes, display) else {
                return usage();
            };
            answer(browser::run(&browser::Ask {
                account: account.as_deref(),
                minutes: minutes.clamp(1, 60),
                display,
                from_app,
            }))
        }
        ["set"] => {
            use std::io::{IsTerminal, Read};
            if std::io::stdin().is_terminal() {
                eprintln!("Paste the cookie (a cookies.txt export or a Cookie header), then press Control-D:");
            }
            let mut input = String::with_capacity(64 * 1024);
            if let Err(e) = std::io::stdin().read_to_string(&mut input) {
                return fail(1, format!("could not read standard input: {e}"));
            }
            let parsed = signin::normalize(&input);
            // SAFETY: zero bytes are valid UTF-8; the string is dropped right after.
            unsafe { input.as_bytes_mut().fill(0) };
            answer(parsed.and_then(|c| {
                signin::store(&c)?;
                Ok(json!({"stored": true, "cookies": c.count(), "enabled": signin.enabled, "where": "macOS login Keychain"}))
            }))
        }
        [] | ["status"] => answer(signin::status().map(|(c, other)| {
            json!({"enabled": signin.enabled, "stored": c.is_some(), "cookies": c.as_ref().map(|c| c.count()),
                "stored_by_another_build": other})
        })),
        ["hand-over", to] => answer(signin::hand_over(std::path::Path::new(to))),
        ["remove"] => answer(signin::remove(true, !own).map(|removed| json!({"removed": removed}))),
        _ => usage(),
    }
}

/// yt-dlp status (what the app would use and the last update check, read here; no app needed) | yt-dlp update
/// [--force] (check the channel now and install a newer build; the app runs this itself, at most daily).
fn ytdlp_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let force = take_flag(&mut args, "--force");
    let reason = take_opt(&mut args, "--reason").unwrap_or_else(|| "manual".into());
    let l = match load_settings(g) {
        Ok(l) => l,
        Err(e) => return fail(1, e),
    };
    let s = &l.settings.extractor;
    match args.first().map(String::as_str).unwrap_or("status") {
        "status" => {
            let tools = locate::tools(s);
            if let Ok(f) = &tools.extractor
                && f.via != locate::OWN_COPY
            {
                ytdlp::remember_other_version(&f.path);
            }
            out(&ytdlp::status(s, &tools));
            ExitCode::SUCCESS
        }
        "update" => {
            let Some(want) = ytdlp::wanted(s) else {
                return fail(
                    1,
                    if s.update == "off" {
                        "self-update is off (extractor.update = \"off\")".to_string()
                    } else {
                        format!(
                            "extractor.command is {:?}; the own copy is used only when it is {:?}",
                            s.command,
                            ytdlp::DEFAULT_COMMAND
                        )
                    },
                );
            };
            match ytdlp::update(want, &reason, force) {
                Ok(v) => {
                    out(&v);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(1, e),
            }
        }
        _ => usage(),
    }
}

fn seek(g: &Global, args: Vec<String>) -> ExitCode {
    let [a] = args.as_slice() else { return usage() };
    let params = if a.starts_with('+') || a.starts_with('-') {
        match a.parse::<f64>() {
            Ok(d) => json!({"delta_s": d}),
            Err(_) => return fail(2, format!("seek takes seconds: {a}")),
        }
    } else {
        match a.parse::<f64>() {
            Ok(p) => json!({"position_s": p}),
            Err(_) => return fail(2, format!("seek takes seconds: {a}")),
        }
    };
    client(g, "seek", params)
}

/// jump forward|back [--by <seconds>]: as `]` and `[` in the video window.
fn jump(g: &Global, mut args: Vec<String>) -> ExitCode {
    let mut params = json!({});
    if let Some(v) = take_opt(&mut args, "--by") {
        match v.parse::<f64>() {
            Ok(n) => params["by_s"] = json!(n),
            Err(_) => return fail(2, format!("--by takes seconds: {v}")),
        }
    }
    match args.as_slice() {
        [d] if d == "forward" || d == "back" => params["direction"] = json!(d),
        _ => return usage(),
    }
    client(g, "jump", params)
}

fn volume(g: &Global, mut args: Vec<String>) -> ExitCode {
    let mut params = json!({});
    if take_flag(&mut args, "--mute") {
        params["mute"] = json!(true);
    }
    if take_flag(&mut args, "--unmute") {
        params["mute"] = json!(false);
    }
    if let Some(v) = args.first() {
        match v.parse::<f64>() {
            Ok(v) => params["volume"] = json!(v),
            Err(_) => return fail(2, format!("volume takes 0 to 1: {v}")),
        }
    }
    client(g, "volume", params)
}

/// options [--quality auto|2160|...|360] [--fps auto|30] [--codec auto|av1|vp9|h264] [--audio-only on|off]
/// [--buffer small|normal|large] [--hw-decode on|off] [--speed <0.25..4>] [--volume <0..1>] [--mute|--unmute] [--keep-on-top on|off]
/// [--jump-step 2|5|10|15|30|60|300] [--remember-watched on|off] [--reset]
/// With no option, prints the current ones (status.options).
fn options_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let mut params = json!({});
    if take_flag(&mut args, "--reset") {
        params["reset"] = json!(true);
    }
    if take_flag(&mut args, "--mute") {
        params["mute"] = json!(true);
    }
    if take_flag(&mut args, "--unmute") {
        params["mute"] = json!(false);
    }
    for (flag, key) in [
        ("--quality", "quality"),
        ("--fps", "fps"),
        ("--codec", "codec"),
        ("--buffer", "buffer"),
        ("--jump-step", "jump_step_s"),
    ] {
        if let Some(v) = take_opt(&mut args, flag) {
            params[key] = json!(v);
        }
    }
    for (flag, key) in [
        ("--audio-only", "audio_only"),
        ("--hw-decode", "hw_decode"),
        ("--keep-on-top", "keep_on_top"),
        ("--remember-watched", "remember_watched"),
    ] {
        if let Some(v) = take_opt(&mut args, flag) {
            params[key] = match v.as_str() {
                "on" | "true" | "yes" => json!(true),
                "off" | "false" | "no" => json!(false),
                _ => return fail(2, format!("{flag} takes on or off, not {v}")),
            };
        }
    }
    for (flag, key) in [("--speed", "speed"), ("--volume", "volume")] {
        if let Some(v) = take_opt(&mut args, flag) {
            match v.parse::<f64>() {
                Ok(n) => params[key] = json!(n),
                Err(_) => return fail(2, format!("{flag} takes a number, not {v}")),
            }
        }
    }
    if !args.is_empty() {
        return usage();
    }
    if let Err(e) = ensure_app(g) {
        return fail(1, e);
    }
    client(g, "options", params)
}

/// Load the settings, and use their network.proxy in this process (net.rs).
fn load_settings(g: &Global) -> Result<settings::Loaded, String> {
    let l = settings::load(&g.config_dir)?;
    net::configure(&l.settings.network.proxy)?;
    Ok(l)
}

fn main() -> ExitCode {
    net::init(); // first: takes the proxy variables out of the environment while this is the only thread
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let socket = take_opt(&mut args, "--socket").map(PathBuf::from);
    let config_dir = take_opt(&mut args, "--config-dir").map(PathBuf::from);
    let g = Global {
        socket: rpc::socket_path(socket.as_deref()),
        config_dir: settings::folder(config_dir.as_deref()),
    };
    args.retain(|a| !a.starts_with("-psn_")); // older macOS adds a process serial number when Finder starts an app
    let _ = load_settings(&g); // network.proxy for every command; a broken settings file is reported where it matters
    if args.is_empty() {
        return if bundled() { dock_launch(&g) } else { usage() };
    }
    let cmd = args.remove(0);
    if cmd != "app" && cmd != "player" {
        quiet_broken_pipe();
    }
    match cmd.as_str() {
        "app" => {
            let loaded = match load_settings(&g) {
                Ok(l) => l,
                Err(e) => return fail(1, e),
            };
            match app::run(loaded.settings, g.socket.clone(), g.config_dir.clone(), bundled(), false) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(1, e),
            }
        }
        "player" => {
            let show_errors = take_flag(&mut args, "--show-errors");
            let loaded = match load_settings(&g) {
                Ok(l) => l,
                Err(e) => return fail(1, e),
            };
            match player::run(loaded.settings, g.socket.clone(), show_errors) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(1, e),
            }
        }
        "play" => play(&g, args),
        "pause" | "resume" | "toggle" | "stop" | "status" | "quit" => client(&g, &cmd, json!({})),
        "seek" => seek(&g, args),
        "jump" => jump(&g, args),
        "search" => search(&g, args),
        "feed" => feed(&g, args),
        "history" | "watch-later" => account_list(&g, &cmd, args),
        // open-in-browser [<link or id>]: that video's page, else the one of the video that is loaded.
        "open-in-browser" => match args.as_slice() {
            [] => client(&g, "open_in_browser", json!({})),
            [v] => client(&g, "open_in_browser", json!({"video": v})),
            _ => usage(),
        },
        "watched" => watched_cmd(&g, args),
        "signin" => signin_cmd(&g, args),
        "yt-dlp" => ytdlp_cmd(&g, args),
        "volume" => volume(&g, args),
        "options" => options_cmd(&g, args),
        "audio-language" => match args.as_slice() {
            [] => client(&g, "audio_language", json!({})),
            [l] => client(&g, "audio_language", json!({"language": l})),
            _ => usage(),
        },
        "table" => table_cmd(&g, args),
        "rows" => rows_cmd(&g, args),
        "copy" => copy_cmd(&g, args),
        "enrich" => match args.as_slice() {
            [] => client(&g, "enrich", json!({"action": "status"})),
            [a] if ["start", "stop", "status"].contains(&a.as_str()) => client(&g, "enrich", json!({"action": a})),
            _ => usage(),
        },
        "cache" => match args.as_slice() {
            [] => client(&g, "cache", json!({"action": "status"})),
            [a] if a == "status" || a == "clear" => client(&g, "cache", json!({"action": a})),
            _ => usage(),
        },
        "view" => view_cmd(&g, args),
        "schema" => {
            out(&rpc::schema());
            ExitCode::SUCCESS
        }
        "mcp" => mcp::run(&g),
        "resolve" => {
            let codec = take_opt(&mut args, "--codec");
            let [url] = args.as_slice() else { return usage() };
            let l = match load_settings(&g) {
                Ok(l) => l,
                Err(e) => return fail(1, e),
            };
            let codecs = player::codec_order(&l.settings, codec.as_deref());
            use extractor::Extractor;
            let cookie = signin::for_extractor(&l.settings, say_asking).unwrap_or_else(|e| {
                eprintln!("without your account: {e}");
                None
            });
            let r = extractor::YtDlp(&l.settings.extractor).resolve(&extractor::Request {
                url,
                codecs: &codecs,
                max_height: l.settings.player.max_height,
                max_fps: None,
                cookies: cookie.as_ref(),
                mark_watched: true,
            });
            if let Some(c) = &cookie {
                signin::keep(c);
            }
            match r {
                Ok(r) => {
                    out(&serde_json::to_value(&r).unwrap_or_default());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(1, e),
            }
        }
        "codecs" => {
            let l = match load_settings(&g) {
                Ok(l) => l,
                Err(e) => return fail(1, e),
            };
            let hw: BTreeMap<&str, bool> = ["vp9", "h264", "av1"].into_iter().map(|c| (c, player::hw_supported(c))).collect();
            out(&json!({"hardware_decode": hw, "auto_order": player::codec_order(&l.settings, None)}));
            ExitCode::SUCCESS
        }
        "config" => {
            let sub = args.first().map(String::as_str).unwrap_or("show");
            match sub {
                "path" => {
                    out(&json!({"folder": g.config_dir, "exists": g.config_dir.is_dir(), "computer_name": settings::computer_name()}));
                    ExitCode::SUCCESS
                }
                "show" => match load_settings(&g) {
                    Ok(l) => {
                        let mut v = json!({"folder": g.config_dir, "files": l.files, "settings": serde_json::to_value(&l.settings).unwrap_or_default()});
                        let tools = locate::tools(&l.settings.extractor);
                        v["located"] = tools.to_json();
                        v["yt_dlp"] = ytdlp::status(&l.settings.extractor, &tools);
                        v["network"] = net::status();
                        if args.iter().any(|a| a == "--origin") {
                            v["origin"] = json!(l.origin);
                        }
                        out(&v);
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(1, e),
                },
                _ => usage(),
            }
        }
        "add" => add(&g, args),
        "list" => {
            let [kind] = args.as_slice() else { return usage() };
            match settings::list(&g.config_dir, kind) {
                Ok(v) => {
                    out(&json!(v));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(1, e),
            }
        }
        "version" | "--version" => {
            out(
                &json!({"name": brand::DISPLAY_NAME, "command": brand::COMMAND, "version": env!("CARGO_PKG_VERSION"),
                "bundle_id": brand::BUNDLE_ID, "gstreamer": gstreamer_version()}),
            );
            ExitCode::SUCCESS
        }
        "help" | "--help" | "-h" => {
            out(&rpc::schema());
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}

/// "a,b:90,-c" as a list of names (the caller reads widths and minus signs).
fn list_arg(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// `table`: set up the window's table (sort, filter, columns, resort, visible rows) and print its state.
fn table_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let sort = take_opt(&mut args, "--sort");
    let filter = take_opt(&mut args, "--filter");
    let columns = take_opt(&mut args, "--columns");
    let visible = take_opt(&mut args, "--visible");
    let resort = take_flag(&mut args, "--resort");
    let reset = take_flag(&mut args, "--reset");
    let select = take_opt(&mut args, "--select");
    if !args.is_empty() {
        return usage();
    }
    let mut p = json!({});
    if let Some(s) = sort {
        p["sort"] = json!(list_arg(&s));
    }
    if let Some(f) = filter {
        p["filter"] = json!(f);
    }
    if let Some(c) = columns {
        let mut cols = vec![];
        // "default": the columns of a new table, which the protocol asks for with an empty list.
        for item in list_arg(&c).into_iter().filter(|_| c.trim() != "default") {
            match item.split_once(':') {
                Some((f, w)) => match w.parse::<u32>() {
                    Ok(w) => cols.push(json!({"field": f, "width": w})),
                    Err(_) => return fail(2, format!("--columns: {item} (a width is a number of points)")),
                },
                None => cols.push(json!(item)),
            }
        }
        p["columns"] = json!(cols);
    }
    if let Some(v) = visible {
        match v
            .split_once('-')
            .and_then(|(a, z)| Some((a.parse::<u64>().ok()?, z.parse::<u64>().ok()?)))
        {
            Some((a, z)) => p["visible"] = json!([a, z]),
            None => return fail(2, format!("--visible takes <first>-<last>, not {v}")),
        }
    }
    if resort {
        p["resort"] = json!(true);
    }
    if reset {
        p["reset"] = json!(true);
    }
    if let Some(ids) = select {
        p["select"] = json!(list_arg(&ids));
    }
    client(g, "table", p)
}

/// `view`: save, load, list or delete saved views through the app; `export` copies one into the settings folder.
fn view_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let no_commit = take_flag(&mut args, "--no-commit");
    match args.as_slice() {
        [a] if a == "list" => client(g, "view", json!({"action": "list"})),
        [a, name] if ["save", "load", "delete"].contains(&a.as_str()) => client(g, "view", json!({"action": a, "name": name})),
        [a, name] if a == "export" => match views::export(&views::dir(), &g.config_dir, name) {
            Ok(path) => {
                let committed = !no_commit && commit(&g.config_dir, &path, "view");
                out(&json!({"exported": path, "committed": committed}));
                ExitCode::SUCCESS
            }
            Err(e) => fail(1, e),
        },
        _ => usage(),
    }
}

/// `rows`: the window's table rows in the shown order.
fn rows_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let offset = take_opt(&mut args, "--offset");
    let limit = take_opt(&mut args, "--limit");
    let fields = take_opt(&mut args, "--fields");
    let cells = take_flag(&mut args, "--cells");
    if !args.is_empty() {
        return usage();
    }
    let mut p = json!({"cells": cells});
    for (name, v) in [("offset", offset), ("limit", limit)] {
        if let Some(v) = v {
            match v.parse::<u32>() {
                Ok(n) => p[name] = json!(n),
                Err(_) => return fail(2, format!("--{name} takes a number, not {v}")),
            }
        }
    }
    if let Some(f) = fields {
        p["fields"] = json!(list_arg(&f));
    }
    client(g, "rows", p)
}

/// `copy`: rows as tab-separated text (printed as it is, ready for pbcopy or a spreadsheet).
fn copy_cmd(g: &Global, mut args: Vec<String>) -> ExitCode {
    let ids = take_opt(&mut args, "--ids");
    let all = take_flag(&mut args, "--all");
    let selected = take_flag(&mut args, "--selected");
    let p = match (ids, all, selected, args.is_empty()) {
        (Some(i), false, false, true) => json!({"ids": list_arg(&i)}),
        (None, true, false, true) => json!({"all": true}),
        (None, false, true, true) => json!({"selected": true}),
        _ => return usage(),
    };
    match rpc::call(&g.socket, "copy", p, Duration::from_secs(30)) {
        Ok(v) => {
            use std::io::Write;
            let mut o = std::io::stdout().lock();
            let _ = o
                .write_all(v["text"].as_str().unwrap_or_default().as_bytes())
                .and_then(|()| o.flush());
            ExitCode::SUCCESS
        }
        Err(None) => fail(3, format!("the app is not running (no answer on {})", g.socket.display())),
        Err(Some(e)) => fail(1, e),
    }
}

fn gstreamer_version() -> String {
    let (a, b, c, _) = gstreamer::version();
    format!("{a}.{b}.{c}")
}

fn add(g: &Global, mut args: Vec<String>) -> ExitCode {
    let no_commit = take_flag(&mut args, "--no-commit");
    if args.is_empty() {
        return usage();
    }
    let kind = args.remove(0);
    let mut values = BTreeMap::new();
    while !args.is_empty() {
        let k = args.remove(0);
        let Some(name) = k.strip_prefix("--") else {
            return fail(2, format!("expected --field value, got {k}"));
        };
        if args.is_empty() {
            return fail(2, format!("--{name} needs a value"));
        }
        values.insert(name.to_string(), args.remove(0));
    }
    if kind == "channel" && !values.contains_key("channel_id") {
        let Some(url) = values.get("url").cloned() else {
            return fail(2, "channel needs --url (a channel address, an @handle or a channel id)");
        };
        match feeds::channel_id_of(&url) {
            Ok(id) => {
                if !values.contains_key("title") {
                    let c = feeds::fetch_channel(&id);
                    if let Some(t) = c.title {
                        values.insert("title".into(), t);
                    }
                }
                values.insert("channel_id".into(), id);
            }
            Err(e) => return fail(1, e),
        }
    }
    match settings::add(&g.config_dir, &kind, &values) {
        Err(e) => fail(1, e),
        Ok(path) => {
            let committed = !no_commit && commit(&g.config_dir, &path, &kind);
            out(&json!({"added": path, "committed": committed}));
            ExitCode::SUCCESS
        }
    }
}

/// When the settings folder is a git repository, commit the new file (and nothing else). Never pushes.
fn commit(dir: &Path, path: &Path, kind: &str) -> bool {
    let git = |a: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(a)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if !git(&["rev-parse", "--is-inside-work-tree"]) {
        return false;
    }
    let rel = path.strip_prefix(dir).unwrap_or(path).to_string_lossy().to_string();
    git(&["add", "--", &rel]) && git(&["commit", "-m", &format!("add {kind}: {rel}"), "--", &rel])
}
