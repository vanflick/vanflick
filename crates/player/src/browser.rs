//! `signin browser`: sign in to YouTube in a throwaway Chrome, and put its YouTube cookies straight into the Keychain.
//!
//! A process of its own, started by the command line or by the app's Sign In button, and gone when it is done, so the
//! app keeps no memory for it. It starts the installed Google Chrome a second time with an empty profile in a folder only
//! this user can open, and opens one private window on Google's sign-in page. The person signs in there; nothing here
//! reads or fills in the page. Once YouTube shows its signed-in page, the tab goes to youtube.com/robots.txt, as yt-dlp
//! advises (no YouTube page runs that would renew the cookies), the youtube.com cookies are read through Chrome's own
//! DevTools connection and stored, Chrome is closed and the folder deleted. The everyday Chrome and its profiles are never
//! touched. docs/signin.md.
//!
//! On standard output: one JSON line when the window is open ({"event": "window", "pid", "x", "y", "width", "height"}),
//! then the result. Never a cookie or a page's address.
use crate::{brand, ffi, signin};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A signal asked this process to end: it closes Chrome and deletes the profile first.
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Relaxed);
}

const SIGN_IN: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F";
const CLOSED: &str = "The sign-in window was closed before you were signed in. Nothing was changed.";

pub struct Ask<'a> {
    /// The address Google's page starts with.
    pub account: Option<&'a str>,
    pub minutes: u64,
    /// The display to open on (its CoreGraphics id); 0 for the built-in one.
    pub display: u32,
    /// Started by the app: end when it ends.
    pub from_app: bool,
}

/// Debug builds only: <PREFIX>_SIGNIN_STUB answers every page here ("ok", "rejected", "hold"), in a Chrome without a
/// window, so nothing goes to Google or YouTube.
fn stub() -> Option<String> {
    std::env::var(brand::env_var("SIGNIN_STUB")).ok().filter(|_| cfg!(debug_assertions))
}

fn find_chrome() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut places: Vec<PathBuf> = ["/Applications".into(), home.join("Applications")]
        .iter()
        .map(|d: &PathBuf| d.join("Google Chrome.app/Contents/MacOS/Google Chrome"))
        .collect();
    // Debug builds only: the one to use in a test, or a path without one.
    if let Some(p) = std::env::var_os(brand::env_var("CHROME")).filter(|_| cfg!(debug_assertions)) {
        places = vec![p.into()];
    }
    places
        .into_iter()
        .find(|p| p.exists())
        .ok_or_else(|| "Signing in needs Google Chrome, which is not installed. Get it from google.com/chrome, then try again.".into())
}

/// The throwaway Chrome: closed, and its folder deleted, however this ends.
struct Chrome {
    child: Child,
    folder: PathBuf,
}
impl Drop for Chrome {
    fn drop(&mut self) {
        // SAFETY: a signal to our own child, which has not been waited for.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let t0 = Instant::now();
        while matches!(self.child.try_wait(), Ok(None)) && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its helpers may still write for a moment.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.folder).is_ok() || !self.folder.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("could not delete {}", self.folder.display());
    }
}

/// Sign in. Returns how many cookies were stored and the sites whose sessions Chrome tied to this Mac.
pub fn run(ask: &Ask) -> Result<Value, String> {
    let exe = find_chrome()?;
    let data = crate::settings::data_dir();
    let lock = crate::ytdlp::lock_file(&data, "signin-window.lock").ok_or("the data folder cannot be written")?;
    if !crate::ytdlp::flock(&lock, libc::LOCK_EX | libc::LOCK_NB) {
        return Err("The sign-in window is open already.".into());
    }
    // SAFETY: the handler only sets a flag. A reader of our output that went away must not end us before the clean-up.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
    }
    let folder = data.join("signin-window");
    let _ = std::fs::remove_dir_all(&folder); // left by one that was killed
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut chrome = open(&exe, &folder)?;
    let parent = std::os::unix::process::parent_id();
    let gone = || STOP.load(Relaxed) || (ask.from_app && std::os::unix::process::parent_id() != parent);
    let cookies = sign_in(&mut chrome, ask, &gone);
    drop(chrome);
    let (cookie, tied) = cookies?;
    signin::store(&cookie)?;
    if stub().is_none() {
        let _ = signin::remove(false, true); // an earlier build's is of no use any more; it may stay when macOS refuses
    }
    Ok(json!({"stored": true, "cookies": cookie.count(), "where": "macOS login Keychain", "tied_to_this_chrome": tied}))
}

fn open(exe: &Path, folder: &Path) -> Result<(Chrome, u16), String> {
    // A free port for Chrome's DevTools connection, on this Mac only.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_err(|e| e.to_string())?
        .port();
    let mut cmd = Command::new(exe);
    cmd.env_clear();
    for k in ["HOME", "USER", "TMPDIR"] {
        cmd.envs(std::env::var_os(k).map(|v| (k, v)));
    }
    cmd.arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", folder.display()))
        .args(["--no-first-run", "--no-default-browser-check", "--no-startup-window"])
        .args(stub().map(|_| "--headless=new"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| format!("Chrome did not start: {e}"))?;
    let folder = folder.to_path_buf();
    Ok((Chrome { child, folder }, port))
}

fn sign_in((chrome, port): &mut (Chrome, u16), ask: &Ask, gone: &dyn Fn() -> bool) -> Result<(signin::Cookie, Vec<String>), String> {
    let mut dev = DevTools::connect(*port, gone)?;
    let context = dev.call("Target.createBrowserContext", json!({"disposeOnDetach": true}), "")?["browserContextId"].clone();
    let (x, y, width, height) = ffi::signin_frame(ask.display);
    let tab = json!({"url": "about:blank", "browserContextId": context, "newWindow": true,
        "left": x, "top": y, "width": width, "height": height});
    let tab = dev.call("Target.createTarget", tab, "")?["targetId"].clone();
    let session = dev.call("Target.attachToTarget", json!({"targetId": tab, "flatten": true}), "")?["sessionId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if stub().is_some() {
        dev.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]}), &session)?;
    }
    let account = ask
        .account
        .map(|a| format!("&Email={0}&login_hint={0}", percent(a)))
        .unwrap_or_default();
    dev.call("Page.navigate", json!({"url": format!("{SIGN_IN}{account}")}), &session)?;
    if stub().is_none() {
        // Chrome may place a new window where it likes; then to the front, which macOS allows while the app is in front.
        let window = dev.call("Browser.getWindowForTarget", json!({"targetId": tab}), "")?["windowId"].clone();
        let bounds = json!({"windowId": window, "bounds": {"left": x, "top": y, "width": width, "height": height}});
        let _ = dev.call("Browser.setWindowBounds", bounds, "");
        let _ = dev.call("Page.bringToFront", json!({}), &session);
        ffi::activate(chrome.child.id());
    }
    let line = json!({"event": "window", "pid": chrome.child.id(), "x": x, "y": y, "width": width, "height": height});
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}").and_then(|_| out.flush());

    let end = Instant::now() + Duration::from_secs(ask.minutes * 60);
    while !signed_in(&mut dev, &context)? {
        if Instant::now() > end {
            return Err(format!(
                "Nobody signed in within {} minutes, so the window was closed. Nothing was changed.",
                ask.minutes
            ));
        }
        pause(if stub().is_some() { 0.2 } else { 1.5 }, gone)?;
    }
    let rest = if stub().is_some() { 0.2 } else { 3.0 };
    pause(rest, gone)?; // the page sets its last cookies
    let _ = dev.call("Network.enableDeviceBoundSessions", json!({"enable": true}), &session);
    dev.call("Page.navigate", json!({"url": "https://www.youtube.com/robots.txt"}), &session)?;
    pause(rest, gone)?;
    let text = cookies_txt(&dev.call("Storage.getCookies", json!({"browserContextId": context}), "")?);
    let cookie = signin::normalize(&text);
    wipe(text.into_bytes());
    // The private window goes first, so the session is not open in any browser any more.
    let _ = dev.call("Target.disposeBrowserContext", json!({"browserContextId": context}), "");
    dev.tied.sort();
    dev.tied.dedup();
    Ok((cookie?, dev.tied))
}

fn wipe(mut b: Vec<u8>) {
    b.fill(0);
    std::hint::black_box(&b);
}

/// Wait, unless this is to end.
fn pause(secs: f64, gone: &dyn Fn() -> bool) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if gone() {
            return Err("Signing in was stopped. Nothing was changed.".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Whether the window is on YouTube, signed in. An error when it was closed or Google refuses.
fn signed_in(dev: &mut DevTools, context: &Value) -> Result<bool, String> {
    let targets = dev.call("Target.getTargets", json!({}), "")?;
    let pages: Vec<&str> = targets["targetInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["browserContextId"] == *context && t["type"] == "page")
        .filter_map(|t| t["url"].as_str())
        .collect();
    if pages.is_empty() {
        return Err(CLOSED.into());
    }
    for p in &pages {
        refusal(p)?;
    }
    if !pages.iter().any(|p| p.starts_with("https://www.youtube.com/")) {
        return Ok(false);
    }
    let all = dev.call("Storage.getCookies", json!({"browserContextId": context}), "")?;
    let has = |n: &str| youtube(&all).any(|c| c["name"] == n);
    Ok(has("LOGIN_INFO") && (has("SAPISID") || has("__Secure-3PAPISID")))
}

/// Google's pages that end a sign-in.
fn refusal(url: &str) -> Result<(), String> {
    let page = url.split(['?', '#']).next().unwrap_or_default();
    if page.starts_with("https://accounts.google.com/") && (page.contains("/rejected") || page.contains("disallowed")) {
        return Err("Google did not let this window sign in. Nothing was changed.".into());
    }
    if page.starts_with("https://www.google.com/sorry") {
        return Err("Google asks whether this is a robot, so signing in was stopped. Nothing was changed.".into());
    }
    Ok(())
}

fn youtube(all: &Value) -> impl Iterator<Item = &Value> {
    all["cookies"].as_array().into_iter().flatten().filter(|c| {
        let d = c["domain"].as_str().unwrap_or_default();
        d == "youtube.com" || d.ends_with(".youtube.com")
    })
}

/// The youtube.com cookies, as a cookies.txt.
fn cookies_txt(all: &Value) -> String {
    let yes = |b: bool| if b { "TRUE" } else { "FALSE" };
    let mut out = String::with_capacity(64 * 1024); // not moved while it grows, so nothing stays behind
    for c in youtube(all) {
        let s = |k: &str| c[k].as_str().unwrap_or_default();
        let expires = c["expires"].as_f64().filter(|e| *e > 0.0 && c["session"] != true).unwrap_or(0.0);
        let fields = [
            s("domain"),
            yes(s("domain").starts_with('.')),
            s("path"),
            yes(c["secure"] == true),
            &format!("{expires:.0}"),
            s("name"),
            s("value"),
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Chrome's DevTools connection: a WebSocket on this Mac, one request at a time.
struct DevTools<'a> {
    s: TcpStream,
    buf: Vec<u8>,
    id: u64,
    gone: &'a dyn Fn() -> bool,
    /// Sites whose session cookies Chrome renews with a key only this Mac has (Device Bound Session Credentials).
    tied: Vec<String>,
}

impl<'a> DevTools<'a> {
    fn connect(port: u16, gone: &'a dyn Fn() -> bool) -> Result<DevTools<'a>, String> {
        let end = Instant::now() + Duration::from_secs(30);
        let path = loop {
            if let Some(p) = address(port) {
                break p;
            }
            if Instant::now() > end {
                return Err("Chrome did not start.".into());
            }
            pause(0.2, gone)?;
        };
        let lost = |e: std::io::Error| format!("no connection to Chrome: {e}");
        let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(lost)?;
        s.set_read_timeout(Some(Duration::from_millis(200))).map_err(lost)?;
        // 16 bytes, as the protocol wants them; they only matter to proxies in between, and there is none.
        let key = format!("{}==", "A".repeat(22));
        let hello = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        s.write_all(hello.as_bytes()).map_err(lost)?;
        let mut d = DevTools {
            s,
            buf: Vec::new(),
            id: 0,
            gone,
            tied: Vec::new(),
        };
        loop {
            if let Some(at) = d.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let ok = d.buf.starts_with(b"HTTP/1.1 101");
                d.buf.drain(..at + 4);
                return ok.then_some(d).ok_or_else(|| "Chrome refused the connection.".into());
            }
            d.more(end)?;
        }
    }

    fn more(&mut self, end: Instant) -> Result<(), String> {
        if (self.gone)() {
            return Err("Signing in was stopped. Nothing was changed.".into());
        }
        let mut part = [0u8; 16 * 1024];
        let r = self.s.read(&mut part);
        let out = match r {
            Ok(0) => Err(CLOSED.to_string()),
            Ok(n) => {
                self.buf.extend_from_slice(&part[..n]);
                Ok(())
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => match Instant::now() > end {
                true => Err("Chrome does not answer.".into()),
                false => Ok(()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(()),
            Err(_) => Err(CLOSED.to_string()),
        };
        part.fill(0);
        out
    }

    fn send(&mut self, op: u8, body: &[u8]) -> Result<(), String> {
        self.s.write_all(&frame(op, body)).map_err(|_| CLOSED.to_string())
    }

    fn call(&mut self, method: &str, params: Value, session: &str) -> Result<Value, String> {
        let id = self.post(method, params, session)?;
        let end = Instant::now() + Duration::from_secs(30);
        let mut message = Vec::new();
        loop {
            let Some((op, last, body)) = take_frame(&mut self.buf) else {
                self.more(end)?;
                continue;
            };
            match op {
                8 => return Err(CLOSED.into()),
                9 => self.send(10, &body)?,
                0..=2 => {
                    message.extend_from_slice(&body);
                    wipe(body);
                    if !last {
                        continue;
                    }
                    let v: Value = serde_json::from_slice(&message).unwrap_or_default();
                    message.fill(0);
                    message.clear();
                    if v["id"] == id {
                        return match v["error"]["message"].as_str() {
                            Some(e) => Err(format!("Chrome: {method}: {e}")),
                            None => Ok(v["result"].clone()),
                        };
                    }
                    self.event(&v)?;
                }
                _ => {}
            }
        }
    }

    fn post(&mut self, method: &str, params: Value, session: &str) -> Result<u64, String> {
        self.id += 1;
        let mut m = json!({"id": self.id, "method": method, "params": params});
        if !session.is_empty() {
            m["sessionId"] = json!(session);
        }
        self.send(1, m.to_string().as_bytes())?;
        Ok(self.id)
    }

    fn event(&mut self, v: &Value) -> Result<(), String> {
        match v["method"].as_str() {
            Some("Network.deviceBoundSessionsAdded") => {
                let all = v["params"]["sessions"].as_array().into_iter().flatten();
                self.tied.extend(all.filter_map(|s| s["key"]["site"].as_str().map(str::to_string)));
            }
            Some("Fetch.requestPaused") => {
                if let Some(how) = stub() {
                    let (status, headers) = stub_answer(&how, v["params"]["request"]["url"].as_str().unwrap_or_default());
                    let p = json!({"requestId": v["params"]["requestId"], "responseCode": status, "responseHeaders": headers});
                    self.post("Fetch.fulfillRequest", p, v["sessionId"].as_str().unwrap_or_default())?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// What the made-up Google and YouTube answer, in tests.
fn stub_answer(how: &str, url: &str) -> (u16, Value) {
    let h = |n: &str, v: &str| json!({"name": n, "value": v});
    let html = h("Content-Type", "text/html");
    let google = url.starts_with("https://accounts.google.com/ServiceLogin");
    match how {
        "rejected" if google => (302, json!([h("Location", "https://accounts.google.com/v3/signin/rejected")])),
        "ok" if google => (302, json!([h("Location", "https://www.youtube.com/")])),
        "ok" if url == "https://www.youtube.com/" => {
            let c = |n: &str, more: &str| h("Set-Cookie", &format!("{n}=dummy; Domain=.youtube.com; Path=/; Secure{more}"));
            (200, json!([html, c("SAPISID", "; Max-Age=86400"), c("LOGIN_INFO", "; HttpOnly")]))
        }
        _ => (200, json!([html])),
    }
}

/// The DevTools connection's path, once Chrome answers.
fn address(port: u16) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        s,
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut all = Vec::new();
    let mut part = [0u8; 4096];
    loop {
        let n = s.read(&mut part).ok().filter(|n| *n > 0)?;
        all.extend_from_slice(&part[..n]);
        let text = String::from_utf8_lossy(&all);
        let body = text.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str::<Value>(b).ok());
        if let Some(v) = body {
            let url = v["webSocketDebuggerUrl"].as_str()?.to_string();
            return Some(url.splitn(4, '/').nth(3).map(|p| format!("/{p}")).unwrap_or_default());
        }
    }
}

/// One WebSocket message to Chrome. The protocol wants a mask; one of zeros leaves the bytes as they are.
fn frame(op: u8, body: &[u8]) -> Vec<u8> {
    let mut f = vec![0x80 | op];
    match body.len() {
        n @ 0..=125 => f.push(0x80 | n as u8),
        n @ 126..=65_535 => {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(body);
    f
}

/// The first whole frame in `buf` (its kind, whether it ends the message, its bytes), taken out of it.
fn take_frame(buf: &mut Vec<u8>) -> Option<(u8, bool, Vec<u8>)> {
    let (first, short) = (*buf.first()?, (*buf.get(1)? & 0x7f) as usize);
    let (head, len): (usize, usize) = match short {
        126 => (4, u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?) as usize),
        127 => (10, u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?) as usize),
        n => (2, n),
    };
    let end = head.checked_add(len)?;
    let body = buf.get(head..end)?.to_vec();
    buf[..end].fill(0);
    buf.drain(..end);
    Some((first & 0x0f, first & 0x80 != 0, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_of_every_length_are_read_whole() {
        for n in [0usize, 5, 125, 126, 300, 65_535, 65_536, 70_000] {
            let body = vec![7u8; n];
            let mut f = frame(1, &body);
            // Chrome sends the same without a mask.
            let head = f.len() - n - 4;
            f.drain(head..head + 4);
            f[1] &= 0x7f;
            let whole = f.clone();
            let mut part = whole[..whole.len() - 1].to_vec();
            assert!(take_frame(&mut part).is_none(), "{n}: not whole yet");
            f.extend_from_slice(b"\x89\x00");
            assert_eq!(take_frame(&mut f), Some((1, true, body)), "{n}");
            assert_eq!(take_frame(&mut f), Some((9, true, Vec::new())), "the next one");
            assert!(f.is_empty());
        }
    }

    #[test]
    fn only_youtubes_cookies_are_taken() {
        let c = |domain: &str, name: &str, session: bool| json!({"domain": domain, "name": name, "value": "v", "path": "/", "secure": true, "expires": 1.9e9, "session": session});
        let all = json!({"cookies": [c(".youtube.com", "SAPISID", false), c(".google.com", "SID", false),
            c("www.youtube.com", "LOGIN_INFO", true), c("notyoutube.com", "x", false)]});
        let t = cookies_txt(&all);
        assert_eq!(
            t,
            ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tv\nwww.youtube.com\tFALSE\t/\tTRUE\t0\tLOGIN_INFO\tv\n"
        );
        assert_eq!(signin::normalize(&t).unwrap().count(), 2);
    }

    #[test]
    fn google_refusing_ends_it() {
        assert!(refusal("https://accounts.google.com/v3/signin/rejected?x=1").is_err());
        assert!(refusal("https://www.google.com/sorry/index?x").is_err());
        assert!(refusal("https://accounts.google.com/v3/signin/challenge/pwd?then=/rejected").is_ok());
        assert_eq!(percent("a.b+c@example.com"), "a.b%2Bc%40example.com");
    }
}
