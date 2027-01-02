//! The app's own copy of yt-dlp: the official standalone macOS build (the folder build, `yt-dlp_macos.zip`) from
//! yt-dlp's nightly channel by default, or its stable channel, kept in the app's data folder (never the settings
//! folder, which the app never writes) and kept up to date by the app itself. docs/yt-dlp.md has the reasons and the
//! measurements.
//!
//! Layout of `<data folder>/yt-dlp/`:
//!   versions/<tag>.<time>/   one unpacked build each (at most the current one and the one before it)
//!   current, previous        symbolic links into versions/, each swapped in one rename
//!   state.json               what is installed and the last update check
//!   run.lock                 held shared by every extractor run of the own copy; a swap takes it exclusively
//!   update.lock              held by the one update running
//!   failure                  the time of the last failure that looks like a YouTube change (any process writes it)
//!
//! An update downloads the release's `SHA2-256SUMS` and the build, verifies the build against it (and against the
//! digest the releases API gives), unpacks it, runs `--version`, and only then swaps `current`, while no extractor run
//! holds `run.lock`. The build before it stays as `previous`, and comes back if the new one does not answer
//! `--version` through `current`. The extractor runs the build through its real path (versions/...), so a swap never
//! changes the files under a running extractor.
use crate::settings::Extractor as ExtractorSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The build that is downloaded: the folder build starts in about 0.2 s; the one-file build unpacks itself on every run
/// (about 7 s) for the same memory (docs/yt-dlp.md).
pub const ARTIFACT: &str = "yt-dlp_macos.zip";
/// The program inside it.
pub const EXE: &str = "yt-dlp_macos";
const SUMS: &str = "SHA2-256SUMS";
/// The only command name for which the own copy is used: the default. Any other value of `extractor.command` (a path,
/// or another program's name) is the user's own choice and is used as before.
pub const DEFAULT_COMMAND: &str = "yt-dlp";
pub const UPDATE_VALUES: &[&str] = &["nightly", "stable", "off"];
pub const DAY_S: u64 = 86_400;
pub const HOUR_S: u64 = 3_600;
/// How long a swap waits for running extractors to finish before it gives up until the next check.
const SWAP_WAIT: Duration = Duration::from_secs(600);
/// `--version` of a newly unpacked build: its first start is slow while macOS checks the new files.
const VERSION_LIMIT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Channel {
    Nightly,
    Stable,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Nightly => "nightly",
            Channel::Stable => "stable",
        }
    }
    /// The GitHub repository whose releases are the channel.
    pub fn repo(self) -> &'static str {
        match self {
            Channel::Nightly => "yt-dlp/yt-dlp-nightly-builds",
            Channel::Stable => "yt-dlp/yt-dlp",
        }
    }
}

/// `extractor.update`: the channel to follow, or None when self-update is off.
pub fn channel(update: &str) -> Result<Option<Channel>, String> {
    match update {
        "nightly" => Ok(Some(Channel::Nightly)),
        "stable" => Ok(Some(Channel::Stable)),
        "off" => Ok(None),
        other => Err(format!("extractor.update is {other:?}; use one of {}", UPDATE_VALUES.join(", "))),
    }
}

/// The channel to use and keep the own copy on, when these settings use the own copy at all: `extractor.command` is
/// the default and `extractor.update` is not off.
pub fn wanted(s: &ExtractorSettings) -> Option<Channel> {
    if s.command.trim() != DEFAULT_COMMAND {
        return None;
    }
    channel(&s.update).ok().flatten()
}

pub fn dir() -> PathBuf {
    crate::settings::data_dir().join("yt-dlp")
}

fn executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The own copy's program through the `current` link, when one is installed and the settings use it.
pub fn own_exe(s: &ExtractorSettings) -> Option<PathBuf> {
    wanted(s)?;
    let p = dir().join("current").join(EXE);
    executable(&p).then_some(p)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// One installed build.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Installed {
    pub channel: String,
    /// The release's tag (the nightly tag carries the time: 2026.12.07.232651).
    pub tag: String,
    /// What the build's `--version` printed.
    pub version: String,
    pub sha256: String,
    /// The folder under versions/.
    pub folder: String,
    pub installed_unix: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub current: Option<Installed>,
    pub previous: Option<Installed>,
    pub last_check_unix: u64,
    pub last_check_channel: Option<String>,
    /// "daily", "failure", "first copy", "channel changed" or "manual".
    pub last_check_reason: Option<String>,
    /// What came of it: "up to date", "installed <version>", "failed: ...".
    pub last_check: Option<String>,
    /// A tag that was rolled back; it is not installed again (a newer one is).
    pub rejected_tag: Option<String>,
}

pub fn load_state(d: &Path) -> State {
    std::fs::read(d.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_state(d: &Path, st: &State) -> Result<(), String> {
    let tmp = d.join(format!(".state.json.{}", std::process::id()));
    let body = serde_json::to_vec_pretty(st).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, d.join("state.json")).map_err(|e| format!("state.json: {e}"))
}

pub fn lock_file(d: &Path, name: &str) -> Option<File> {
    std::fs::create_dir_all(d).ok()?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(d.join(name))
        .ok()
}

pub fn flock(f: &File, op: i32) -> bool {
    // SAFETY: flock on a descriptor this File owns.
    unsafe { libc::flock(f.as_raw_fd(), op) == 0 }
}

/// Held by an extractor run of the own copy for as long as it runs: no swap happens meanwhile. Dropping it releases
/// the lock (closing the file does).
pub struct RunGuard(#[allow(dead_code)] File);

/// Take `run.lock` shared. A swap holds it exclusively only for a few renames, so this waits at most 3 s, and runs
/// without it rather than block a search or a video on an update.
pub fn run_guard() -> Option<RunGuard> {
    let f = lock_file(&dir(), "run.lock")?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if flock(&f, libc::LOCK_SH | libc::LOCK_NB) {
            return Some(RunGuard(f));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Whether an update is running now (in any process).
pub fn updating() -> bool {
    let Ok(f) = File::open(dir().join("update.lock")) else {
        return false;
    };
    !flock(&f, libc::LOCK_EX | libc::LOCK_NB) // closing f releases it again
}

/// A failure that may come from a change on YouTube's side, which a newer yt-dlp may already handle: the extractor
/// failed (not cancelled, not timed out, not missing), other than a bot check, which a newer build does not change.
pub fn looks_like_youtube_change(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("the extractor failed") && !e.contains("not a bot") && !e.contains("confirm you")
}

/// Note a failure that looks like a YouTube change (an extractor error, or the server refusing a stream before its
/// first frame). The app's update scheduler sees it and checks for a newer build, at most once an hour.
pub fn note_failure(kind: &str) {
    let d = dir();
    if std::fs::create_dir_all(&d).is_err() {
        return;
    }
    let tmp = d.join(format!(".failure.{}", std::process::id()));
    if std::fs::write(&tmp, format!("{} {kind}\n", now_unix())).is_ok() {
        let _ = std::fs::rename(&tmp, d.join("failure"));
    }
}

/// When the last such failure was noted.
pub fn failure_unix(d: &Path) -> Option<u64> {
    let s = std::fs::read_to_string(d.join("failure")).ok()?;
    s.split_whitespace().next()?.parse().ok()
}

/// Whether to check for a newer build now, and why. At most one check a day; after a failure that looks like a YouTube
/// change, one more, at most once an hour; with no copy yet (a failed first download), once an hour; a channel just
/// changed in the settings, at once.
pub fn due(now: u64, st: &State, want: Channel, have_copy: bool, failure: Option<u64>) -> Option<&'static str> {
    // A last check in the future (the clock went back) does not stop checks.
    let since = if st.last_check_unix > now {
        u64::MAX
    } else {
        now - st.last_check_unix
    };
    if !have_copy {
        return (since >= HOUR_S).then_some("first copy");
    }
    let on = st.current.as_ref().map(|c| c.channel.as_str());
    if on != Some(want.name()) {
        let tried = st.last_check_channel.as_deref() == Some(want.name());
        return (!tried || since >= HOUR_S).then_some("channel changed");
    }
    if failure.is_some_and(|f| f > st.last_check_unix) && since >= HOUR_S {
        return Some("failure");
    }
    (since >= DAY_S).then_some("daily")
}

/// The latest release of a channel: its tag and where its build and checksums are.
#[derive(Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub zip_url: String,
    /// "sha256:<hex>", when the releases API gives one.
    pub zip_digest: Option<String>,
    pub sums_url: String,
}

/// Read the releases API's answer for the latest release. Only downloads from the channel's own release are accepted.
pub fn parse_release(v: &Value, ch: Channel) -> Result<Release, String> {
    let tag = v.get("tag_name").and_then(Value::as_str).ok_or("the release has no tag")?;
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_') {
        return Err(format!("unexpected release tag {tag:?}"));
    }
    let prefix = format!("https://github.com/{}/releases/download/{tag}/", ch.repo());
    let assets = v.get("assets").and_then(Value::as_array).ok_or("the release lists no files")?;
    let find = |name: &str| {
        assets
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(name))
            .ok_or(format!("the release {tag} has no {name}"))
    };
    let url = |a: &Value, name: &str| -> Result<String, String> {
        let u = a.get("browser_download_url").and_then(Value::as_str).unwrap_or_default();
        if u == format!("{prefix}{name}") {
            Ok(u.to_string())
        } else {
            Err(format!("unexpected download address for {name}: {u}"))
        }
    };
    let zip = find(ARTIFACT)?;
    let sums = find(SUMS)?;
    Ok(Release {
        tag: tag.to_string(),
        zip_url: url(zip, ARTIFACT)?,
        zip_digest: zip.get("digest").and_then(Value::as_str).map(str::to_string),
        sums_url: url(sums, SUMS)?,
    })
}

/// The SHA-256 the checksum file gives for `name` ("<hex>  <name>" lines).
pub fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hex, file) = l.trim().split_once(char::is_whitespace)?;
        let ok = file.trim_start().trim_start_matches('*') == name && hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit());
        ok.then(|| hex.to_ascii_lowercase())
    })
}

#[repr(C)]
struct Sha256Ctx([u32; 26]); // CC_SHA256_CTX: count[2], hash[8], wbuf[16]

unsafe extern "C" {
    fn CC_SHA256_Init(c: *mut Sha256Ctx) -> i32;
    fn CC_SHA256_Update(c: *mut Sha256Ctx, data: *const u8, len: u32) -> i32;
    fn CC_SHA256_Final(md: *mut u8, c: *mut Sha256Ctx) -> i32;
}

/// SHA-256 of a file in hex, read in small pieces (CommonCrypto, part of the system).
pub fn sha256_file(p: &Path) -> Result<String, String> {
    let mut f = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut ctx = Sha256Ctx([0; 26]);
    let mut buf = vec![0u8; 64 * 1024];
    // SAFETY: ctx is a CC_SHA256_CTX-sized buffer; data pointers and lengths come from live slices.
    unsafe { CC_SHA256_Init(&mut ctx) };
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", p.display()))?;
        if n == 0 {
            break;
        }
        unsafe { CC_SHA256_Update(&mut ctx, buf.as_ptr(), n as u32) };
    }
    let mut md = [0u8; 32];
    unsafe { CC_SHA256_Final(md.as_mut_ptr(), &mut ctx) };
    Ok(md.iter().map(|b| format!("{b:02x}")).collect())
}

/// curl for one address, with the route to it (net.rs).
fn curl(url: &str) -> (crate::net::Route, Command) {
    let mut c = Command::new("/usr/bin/curl");
    let (route, proxy_args) = crate::net::curl_args(url);
    crate::net::other_program(&mut c)
        .args(&proxy_args)
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "-A",
        ])
        .arg(format!("{}-updater", crate::brand::COMMAND))
        .stdin(Stdio::null());
    (route, c)
}

/// curl's last words, or the proxy's part in them.
fn curl_failure(route: &crate::net::Route, stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    let why = err.trim();
    crate::net::explain(route, why.strip_prefix("curl: ").unwrap_or(why)).unwrap_or_else(|| why.to_string())
}

/// One request to the releases API: the channel's latest release.
fn latest_release(ch: Channel) -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", ch.repo());
    let (route, mut c) = curl(&url);
    let out = c
        .args(["--max-time", "30", "-H", "Accept: application/vnd.github+json", &url])
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("could not run curl: {e}"))?;
    if !out.status.success() {
        let why = curl_failure(&route, &out.stderr);
        return Err(format!("could not read the latest {} release ({why})", ch.name()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("the releases API answer is not JSON: {e}"))?;
    parse_release(&v, ch)
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let (route, mut c) = curl(url);
    let out = c
        .args(["--max-time", "900", "--retry", "2", "-o"])
        .arg(to)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("could not run curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("download of {url} failed ({})", curl_failure(&route, &out.stderr)))
    }
}

/// Run `<exe> --version` within the time limit; the first line it prints.
pub fn run_version(exe: &Path, limit: Duration) -> Result<String, String> {
    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", exe.display()))?;
    let mut out = child.stdout.take().ok_or("no output pipe")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if t0.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {} s", limit.as_secs()));
            }
        }
    };
    let text = reader.join().unwrap_or_default();
    let line = text.lines().next().unwrap_or("").trim().to_string();
    if status.success() && !line.is_empty() {
        Ok(line)
    } else {
        Err(format!("exited with {status}"))
    }
}

/// Point the link `name` at `target` (relative to `d`) in one rename, so a reader sees the old or the new one.
fn set_link(d: &Path, name: &str, target: &Path) -> Result<(), String> {
    let tmp = d.join(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, d.join(name)).map_err(|e| format!("{name}: {e}"))
}

/// The folder a link points at, relative to `d` (versions/<folder>).
fn link_target(d: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_link(d.join(name)).ok()
}

/// Remove unpacked builds that neither link points at. Only under the exclusive run lock.
fn prune(d: &Path) {
    let keep: Vec<PathBuf> = ["current", "previous"]
        .iter()
        .filter_map(|n| link_target(d, n))
        .filter_map(|t| t.file_name().map(PathBuf::from))
        .collect();
    if let Ok(rd) = std::fs::read_dir(d.join("versions")) {
        for e in rd.flatten() {
            if !keep.iter().any(|k| k.as_os_str() == e.file_name()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// Wait until no extractor run holds the run lock, then hold it exclusively.
fn exclusive_run_lock(d: &Path, wait: Duration) -> Result<File, String> {
    let f = lock_file(d, "run.lock").ok_or("could not open run.lock")?;
    let t0 = Instant::now();
    loop {
        if flock(&f, libc::LOCK_EX | libc::LOCK_NB) {
            return Ok(f);
        }
        if t0.elapsed() > wait {
            return Err("an extractor kept running; the new build waits for the next check".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Check the channel for a newer build and install it. One update at a time across processes; the result is recorded
/// in state.json as the last check. `force` installs the latest build even when it is the one installed.
pub fn update(want: Channel, reason: &str, force: bool) -> Result<Value, String> {
    let d = dir();
    let ulock = lock_file(&d, "update.lock").ok_or_else(|| format!("could not write to {}", d.display()))?;
    if !flock(&ulock, libc::LOCK_EX | libc::LOCK_NB) {
        return Err("another update is running".into());
    }
    let mut st = load_state(&d);
    let res = check_and_install(&d, &mut st, want, force);
    st.last_check_unix = now_unix();
    st.last_check_channel = Some(want.name().to_string());
    st.last_check_reason = Some(reason.to_string());
    st.last_check = Some(match &res {
        Ok(v) => v["result"].as_str().unwrap_or("done").to_string(),
        Err(e) => format!("failed: {e}"),
    });
    save_state(&d, &st)?;
    drop(ulock);
    res
}

fn check_and_install(d: &Path, st: &mut State, want: Channel, force: bool) -> Result<Value, String> {
    let rel = latest_release(want)?;
    let on_it = st
        .current
        .as_ref()
        .is_some_and(|c| c.channel == want.name() && c.tag == rel.tag && executable(&d.join("current").join(EXE)));
    if on_it && !force {
        return Ok(json!({"result": "up to date", "tag": rel.tag, "channel": want.name()}));
    }
    if st.rejected_tag.as_deref() == Some(rel.tag.as_str()) && !force {
        return Ok(json!({"result": format!("{} was rolled back; waiting for a newer build", rel.tag), "tag": rel.tag}));
    }

    // Download and verify in a staging folder of this update's own (only the update lock's holder writes there).
    let stage = d.join(format!("staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("staging-") {
                let _ = std::fs::remove_dir_all(e.path()); // left by an update that was stopped
            }
        }
    }
    std::fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let staged = install_staged(d, &stage, &rel, want);
    let _ = std::fs::remove_dir_all(&stage);
    let new = staged?;

    swap_in(d, st, &new, SWAP_WAIT).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(d.join("versions").join(&new.folder));
    })?;
    confirm_or_roll_back(d, st, &new, VERSION_LIMIT)?;
    Ok(json!({"result": format!("installed {}", new.version), "tag": new.tag, "channel": want.name(), "version": new.version}))
}

/// Make `new` (unpacked in versions/) the current build while no extractor runs, keeping the current one as previous.
fn swap_in(d: &Path, st: &mut State, new: &Installed, wait: Duration) -> Result<(), String> {
    let _lock = exclusive_run_lock(d, wait)?;
    let had = link_target(d, "current");
    if let Some(old) = &had {
        set_link(d, "previous", old)?;
    }
    set_link(d, "current", &Path::new("versions").join(&new.folder))?;
    if had.is_some() {
        st.previous = st.current.take();
    }
    st.current = Some(new.clone());
    save_state(d, st)?;
    prune(d);
    Ok(())
}

/// Run the new build through `current`, the way the extractor runs it. When it does not answer `--version`, the build
/// before it comes back (or none, falling back to the PATH search), and its tag is not installed again.
fn confirm_or_roll_back(d: &Path, st: &mut State, new: &Installed, limit: Duration) -> Result<(), String> {
    let Err(e) = run_version(&d.join("current").join(EXE), limit) else {
        return Ok(());
    };
    let _lock = exclusive_run_lock(d, SWAP_WAIT)?;
    match link_target(d, "previous") {
        Some(prev) if st.previous.is_some() => {
            set_link(d, "current", &prev)?;
            let _ = std::fs::remove_file(d.join("previous"));
            st.current = st.previous.take();
        }
        _ => {
            let _ = std::fs::remove_file(d.join("current"));
            st.current = None;
        }
    }
    st.rejected_tag = Some(new.tag.clone());
    save_state(d, st)?;
    prune(d);
    Err(format!("{} did not answer --version ({e}); rolled back", new.tag))
}

/// Download, verify and unpack the release into versions/, and run its `--version` there (its final place).
fn install_staged(d: &Path, stage: &Path, rel: &Release, want: Channel) -> Result<Installed, String> {
    let sums_path = stage.join(SUMS);
    download(&rel.sums_url, &sums_path)?;
    let sums = std::fs::read_to_string(&sums_path).map_err(|e| format!("{SUMS}: {e}"))?;
    let expected = sum_for(&sums, ARTIFACT).ok_or(format!("{SUMS} of {} has no line for {ARTIFACT}", rel.tag))?;
    let zip = stage.join(ARTIFACT);
    download(&rel.zip_url, &zip)?;
    let got = sha256_file(&zip)?;
    if got != expected {
        return Err(format!(
            "{ARTIFACT} of {} does not match {SUMS} (got {got}, expected {expected})",
            rel.tag
        ));
    }
    if let Some(digest) = &rel.zip_digest
        && digest.strip_prefix("sha256:").is_some_and(|h| !h.eq_ignore_ascii_case(&got))
    {
        return Err(format!(
            "{ARTIFACT} of {} does not match the releases API's digest {digest}",
            rel.tag
        ));
    }
    let installed_unix = now_unix();
    let folder = format!("{}.{installed_unix}", rel.tag);
    let versions = d.join("versions");
    std::fs::create_dir_all(&versions).map_err(|e| format!("{}: {e}", versions.display()))?;
    let partial = versions.join(format!(".{folder}.partial"));
    let _ = std::fs::remove_dir_all(&partial);
    let unpacked = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(&zip)
        .arg(&partial)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("could not run ditto: {e}"))?;
    let exe = partial.join(EXE);
    if !unpacked.success() || !executable(&exe) {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("{ARTIFACT} of {} did not unpack to a program {EXE}", rel.tag));
    }
    let vdir = versions.join(&folder);
    std::fs::rename(&partial, &vdir).map_err(|e| format!("{}: {e}", vdir.display()))?;
    let version = run_version(&vdir.join(EXE), VERSION_LIMIT).map_err(|e| {
        let _ = std::fs::remove_dir_all(&vdir);
        format!("{} does not run ({e})", rel.tag)
    })?;
    Ok(Installed {
        channel: want.name().to_string(),
        tag: rel.tag.clone(),
        version,
        sha256: got,
        folder,
        installed_unix,
    })
}

/// The version of a yt-dlp found outside the own copy (Homebrew, PATH), read once per program by the app's scheduler
/// thread, so status never waits for it.
static OTHER_VERSION: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

pub fn remember_other_version(exe: &Path) {
    if OTHER_VERSION.lock().unwrap().as_ref().is_some_and(|(p, _)| p == exe) {
        return;
    }
    if let Ok(v) = run_version(exe, Duration::from_secs(30)) {
        *OTHER_VERSION.lock().unwrap() = Some((exe.to_path_buf(), v));
    }
}

/// What status shows about yt-dlp: the program in use and how it was found, its version, the channel, the setting,
/// the own copy and the last update check.
pub fn status(s: &ExtractorSettings, tools: &crate::locate::Tools) -> Value {
    let d = dir();
    let st = load_state(&d);
    let found = tools.extractor.as_ref().ok();
    let own = found.is_some_and(|f| f.via == crate::locate::OWN_COPY);
    let version = if own {
        st.current.as_ref().map(|c| c.version.clone())
    } else {
        let other = OTHER_VERSION.lock().unwrap();
        other
            .as_ref()
            .filter(|(p, _)| found.is_some_and(|f| &f.path == p))
            .map(|(_, v)| v.clone())
    };
    json!({
        "path": found.map(|f| f.path.display().to_string()),
        "found_by": found.map(|f| f.via),
        "version": version,
        "channel": if own { st.current.as_ref().map(|c| c.channel.clone()) } else { None },
        "update": s.update,
        "self_update": wanted(s).is_some(),
        "own_copy": {
            "folder": d.display().to_string(),
            "current": st.current,
            "previous": st.previous,
        },
        "last_check_unix": (st.last_check_unix > 0).then_some(st.last_check_unix),
        "last_check": st.last_check,
        "last_check_reason": st.last_check_reason,
        "updating": updating(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(channel: &str) -> Option<Installed> {
        Some(Installed {
            channel: channel.into(),
            tag: "2026.12.07.232651".into(),
            ..Default::default()
        })
    }

    #[test]
    fn checks_once_a_day_and_after_a_failure_once_an_hour() {
        let now = 10 * DAY_S;
        let mut st = State {
            current: installed("nightly"),
            last_check_unix: now - 600,
            last_check_channel: Some("nightly".into()),
            ..Default::default()
        };
        let n = Channel::Nightly;
        assert_eq!(due(now, &st, n, true, None), None);
        // A failure 10 minutes after the last check: not yet, the hour has not passed.
        assert_eq!(due(now, &st, n, true, Some(now)), None);
        st.last_check_unix = now - HOUR_S;
        assert_eq!(due(now, &st, n, true, Some(now)), Some("failure"));
        // A failure from before the last check does not count again.
        assert_eq!(due(now, &st, n, true, Some(now - 2 * HOUR_S)), None);
        st.last_check_unix = now - DAY_S;
        assert_eq!(due(now, &st, n, true, None), Some("daily"));
        // The clock went back: check rather than wait for it.
        st.last_check_unix = now + 5;
        assert_eq!(due(now, &st, n, true, None), Some("daily"));
    }

    #[test]
    fn no_copy_or_a_new_channel_checks_at_once_then_hourly() {
        let now = 10 * DAY_S;
        let st = State::default();
        assert_eq!(due(now, &st, Channel::Nightly, false, None), Some("first copy"));
        let tried = State {
            last_check_unix: now - 60,
            ..Default::default()
        };
        assert_eq!(
            due(now, &tried, Channel::Nightly, false, None),
            None,
            "a failed first download waits an hour"
        );
        let mut st = State {
            current: installed("nightly"),
            last_check_unix: now - 60,
            last_check_channel: Some("nightly".into()),
            ..Default::default()
        };
        assert_eq!(due(now, &st, Channel::Stable, true, None), Some("channel changed"));
        st.last_check_channel = Some("stable".into());
        assert_eq!(due(now, &st, Channel::Stable, true, None), None, "tried that channel a minute ago");
    }

    #[test]
    fn reads_the_release_and_refuses_other_addresses() {
        let tag = "2026.12.07.232651";
        let base = format!("https://github.com/yt-dlp/yt-dlp-nightly-builds/releases/download/{tag}");
        let mut v = json!({"tag_name": tag, "assets": [
            {"name": "yt-dlp_macos", "browser_download_url": format!("{base}/yt-dlp_macos")},
            {"name": ARTIFACT, "browser_download_url": format!("{base}/{ARTIFACT}"), "digest": "sha256:ab"},
            {"name": SUMS, "browser_download_url": format!("{base}/{SUMS}")}]});
        let r = parse_release(&v, Channel::Nightly).unwrap();
        assert_eq!(r.tag, tag);
        assert_eq!(r.zip_url, format!("{base}/{ARTIFACT}"));
        assert_eq!(r.zip_digest.as_deref(), Some("sha256:ab"));
        assert!(
            parse_release(&v, Channel::Stable).is_err(),
            "a nightly address is not the stable channel's"
        );
        v["assets"][1]["browser_download_url"] = json!("https://example.com/yt-dlp_macos.zip");
        assert!(parse_release(&v, Channel::Nightly).is_err());
        v["tag_name"] = json!("../x");
        assert!(parse_release(&v, Channel::Nightly).is_err());
    }

    #[test]
    fn finds_the_checksum_line() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  yt-dlp_macos\n{b}  yt-dlp_macos.zip\n{a}  yt-dlp_macos_legacy\n");
        assert_eq!(sum_for(&sums, ARTIFACT), Some("b".repeat(64)));
        assert_eq!(sum_for(&sums, "yt-dlp_macos"), Some(a.clone()));
        assert_eq!(sum_for(&sums, "missing"), None);
        assert_eq!(sum_for("abc  yt-dlp_macos.zip", ARTIFACT), None, "not a SHA-256");
    }

    #[test]
    fn sha256_matches_a_known_value() {
        let p = std::env::temp_dir().join(format!("ytdlp-sha-{}", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn only_youtube_looking_failures_count() {
        assert!(looks_like_youtube_change(
            "the extractor failed (exit status: 1): ERROR: [youtube] x: Requested format is not available"
        ));
        assert!(!looks_like_youtube_change(
            "the extractor failed (exit status: 1): ERROR: Sign in to confirm you're not a bot"
        ));
        assert!(!looks_like_youtube_change("cancelled: a video started playing"));
        assert!(!looks_like_youtube_change("the extractor took longer than 90 s"));
    }

    #[test]
    fn own_copy_only_for_the_default_command() {
        let mut s = ExtractorSettings::default();
        assert_eq!(s.update, "nightly");
        assert_eq!(wanted(&s), Some(Channel::Nightly));
        s.update = "stable".into();
        assert_eq!(wanted(&s), Some(Channel::Stable));
        s.update = "off".into();
        assert_eq!(wanted(&s), None);
        s.update = "nightly".into();
        s.command = "/opt/custom/yt-dlp".into();
        assert_eq!(wanted(&s), None, "a path in the settings wins");
        assert!(channel("weekly").is_err());
    }

    /// A fake build in versions/<folder> whose `--version` prints `answer`, or fails when it is None.
    fn fake_build(d: &Path, folder: &str, answer: Option<&str>) -> Installed {
        let v = d.join("versions").join(folder);
        std::fs::create_dir_all(&v).unwrap();
        let body = match answer {
            Some(a) => format!("#!/bin/sh\necho {a}\n"),
            None => "#!/bin/sh\nexit 1\n".to_string(),
        };
        std::fs::write(v.join(EXE), body).unwrap();
        std::fs::set_permissions(v.join(EXE), std::fs::Permissions::from_mode(0o755)).unwrap();
        Installed {
            channel: "nightly".into(),
            tag: folder.into(),
            version: answer.unwrap_or("").into(),
            folder: folder.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_build_that_does_not_run_is_rolled_back() {
        let d = std::env::temp_dir().join(format!("ytdlp-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut st = State::default();
        let a = fake_build(&d, "a", Some("2026.12.01"));
        swap_in(&d, &mut st, &a, Duration::from_secs(1)).unwrap();
        confirm_or_roll_back(&d, &mut st, &a, Duration::from_secs(5)).unwrap();
        assert_eq!(st.current.as_ref().unwrap().tag, "a");
        assert!(st.previous.is_none());
        let b = fake_build(&d, "b", None);
        swap_in(&d, &mut st, &b, Duration::from_secs(1)).unwrap();
        assert_eq!(link_target(&d, "previous").unwrap(), PathBuf::from("versions/a"));
        let e = confirm_or_roll_back(&d, &mut st, &b, Duration::from_secs(5)).unwrap_err();
        assert!(e.contains("rolled back"), "{e}");
        assert_eq!(link_target(&d, "current").unwrap(), PathBuf::from("versions/a"));
        assert!(link_target(&d, "previous").is_none());
        assert_eq!(st.current.as_ref().unwrap().tag, "a");
        assert_eq!(st.rejected_tag.as_deref(), Some("b"));
        assert!(!d.join("versions/b").exists(), "the failed build is removed");
        assert_eq!(
            run_version(&d.join("current").join(EXE), Duration::from_secs(5)).unwrap(),
            "2026.12.01"
        );
        assert_eq!(load_state(&d).current.unwrap().tag, "a", "state.json says the same");
        // A first build that fails leaves no copy: the PATH search takes over.
        let mut fresh = State::default();
        let e2 = std::env::temp_dir().join(format!("ytdlp-rollback-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&e2);
        let c = fake_build(&e2, "c", None);
        swap_in(&e2, &mut fresh, &c, Duration::from_secs(1)).unwrap();
        assert!(confirm_or_roll_back(&e2, &mut fresh, &c, Duration::from_secs(5)).is_err());
        assert!(fresh.current.is_none() && link_target(&e2, "current").is_none());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&e2);
    }

    #[test]
    fn a_swap_waits_for_a_running_extractor() {
        let d = std::env::temp_dir().join(format!("ytdlp-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut st = State::default();
        let a = fake_build(&d, "a", Some("1"));
        let reader = lock_file(&d, "run.lock").unwrap();
        assert!(flock(&reader, libc::LOCK_SH | libc::LOCK_NB));
        let e = swap_in(&d, &mut st, &a, Duration::from_millis(100)).unwrap_err();
        assert!(e.contains("kept running"), "{e}");
        assert!(link_target(&d, "current").is_none());
        drop(reader);
        swap_in(&d, &mut st, &a, Duration::from_secs(1)).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn links_swap_and_prune_keeps_two() {
        let d = std::env::temp_dir().join(format!("ytdlp-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for v in ["a", "b", "c"] {
            std::fs::create_dir_all(d.join("versions").join(v)).unwrap();
        }
        set_link(&d, "current", Path::new("versions/b")).unwrap();
        set_link(&d, "previous", Path::new("versions/a")).unwrap();
        set_link(&d, "current", Path::new("versions/c")).unwrap();
        assert_eq!(link_target(&d, "current").unwrap(), PathBuf::from("versions/c"));
        set_link(&d, "previous", Path::new("versions/b")).unwrap();
        prune(&d);
        let mut left: Vec<String> = std::fs::read_dir(d.join("versions"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, vec!["b", "c"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
