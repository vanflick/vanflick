//! Sign-in with the person's YouTube cookie: plays go into the account's history, and its lists can be read. Off by
//! default (`signin.enabled` in the settings). The cookie lives only in the macOS login Keychain: `signin browser`
//! (browser.rs) or `signin set` stores it; the extractor gets it over a socket for each run (extractor.rs), and what
//! YouTube changed in it is kept (`keep`). It is never written to a file or a log, never printed, and never sent over the
//! control socket or MCP.
//!
//! macOS lets only the build that stored an entry read it without a question, and no other build replace it. So each
//! build has an entry of its own, and the installer has the old build hand the cookie to the new one (`hand_over`).
//! docs/signin.md has the whole of it.
use crate::brand;
use crate::settings::Settings;
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError, TryLockError};

unsafe extern "C" {
    fn vf_keychain_set(service: *const c_char, account: *const c_char, label: *const c_char, data: *const u8, len: usize) -> c_int;
    fn vf_keychain_get(service: *const c_char, account: *const c_char, ask: c_int, out: *mut *mut u8, len: *mut usize) -> c_int;
    fn vf_keychain_free(p: *mut u8, len: usize);
    fn vf_keychain_delete(service: *const c_char, account: *const c_char) -> c_int;
    fn vf_keychain_accounts(service: *const c_char) -> *mut c_char;
    fn vf_own_code_hash(out: *mut c_char) -> c_int;
    fn vf_runs_build(pid: c_int, path: *const c_char, identifier: *const c_char) -> c_int;
}

/// The entry of builds before each had its own; the others' names go on with the build's hash.
const ACCOUNT: &str = "youtube";
const NOT_FOUND: c_int = -25300; // errSecItemNotFound
const INTERACTION_NOT_ALLOWED: c_int = -25308; // errSecInteractionNotAllowed: the login Keychain is locked here
const CANCELED: c_int = -128; // errSecUserCanceled: Deny
const AUTH_FAILED: c_int = -25293; // errSecAuthFailed: this build may not read it
const DUPLICATE: c_int = -25299; // errSecDuplicateItem
const INVALID_OWNER_EDIT: c_int = -25244; // errSecInvalidOwnerEdit: an entry another build stored

/// A Keychain status in words.
fn why(st: c_int) -> String {
    match st {
        INTERACTION_NOT_ALLOWED => {
            "the login Keychain is locked in this session (over SSH, for example); run this in the desktop session".into()
        }
        CANCELED | AUTH_FAILED => "macOS was not given permission".into(),
        DUPLICATE | INVALID_OWNER_EDIT => format!(
            "another build of {0} stored it, and macOS does not let this one change it; delete \"{0} YouTube sign-in cookie\" in the Keychain Access app",
            brand::DISPLAY_NAME
        ),
        st => format!("OSStatus {st}"),
    }
}

fn service() -> CString {
    CString::new(format!("{}.youtube-cookie", brand::BUNDLE_ID)).unwrap_or_default()
}
/// This build's own entry.
fn account() -> &'static CString {
    static OWN: OnceLock<CString> = OnceLock::new();
    OWN.get_or_init(|| {
        let mut hex = [0u8; 41];
        let known = unsafe { vf_own_code_hash(hex.as_mut_ptr().cast()) } == 0;
        let hash = CStr::from_bytes_until_nul(&hex).ok().and_then(|h| h.to_str().ok());
        let name = match hash.filter(|_| known) {
            Some(h) => format!("{ACCOUNT}-{h}"),
            None => ACCOUNT.into(),
        };
        CString::new(name).unwrap_or_default()
    })
}

/// The entries of other builds, the newest first.
fn others() -> Vec<CString> {
    let p = unsafe { vf_keychain_accounts(service().as_ptr()) };
    if p.is_null() {
        return Vec::new();
    }
    let all = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { libc::free(p.cast()) };
    let names = all.lines().filter_map(|l| CString::new(l).ok());
    names.filter(|n| n != account()).collect()
}

fn wipe(s: &mut str) {
    // SAFETY: zero bytes are valid UTF-8.
    unsafe { s.as_bytes_mut().fill(0) };
}

/// Cookie text in the Netscape cookies.txt format, wiped from memory when dropped.
pub struct Cookie {
    text: String,
    /// What the extractor wrote back when it ended: the cookies as YouTube left them.
    back: Mutex<String>,
}
impl Cookie {
    pub fn new(text: String) -> Cookie {
        Cookie {
            text,
            back: Mutex::default(),
        }
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    /// How many cookies it holds.
    pub fn count(&self) -> usize {
        self.entries().count()
    }
    fn entries(&self) -> impl Iterator<Item = &str> {
        self.text.lines().filter(|l| is_entry(l))
    }
    fn has(&self, name: &str) -> bool {
        self.entries().any(|l| l.split('\t').nth(5) == Some(name))
    }
    pub fn came_back(&self, text: String) {
        let mut b = self.back.lock().unwrap_or_else(PoisonError::into_inner);
        wipe(&mut b);
        *b = text;
    }
    /// The cookies as YouTube left them, when they differ and still are a sign-in. YouTube takes LOGIN_INFO away when it
    /// ends the session; the cookie stays as it was then.
    fn refreshed(&self) -> Option<Cookie> {
        let b = self.back.lock().unwrap_or_else(PoisonError::into_inner);
        if !b.lines().any(is_entry) {
            return None;
        }
        let new = normalize(&b).ok()?;
        let sorted = |c: &Cookie| {
            let mut l: Vec<String> = c.entries().map(str::to_string).collect();
            l.sort();
            l
        };
        let signed_in = new.has("LOGIN_INFO") || !self.has("LOGIN_INFO");
        (signed_in && sorted(&new) != sorted(self)).then_some(new)
    }
}
impl Drop for Cookie {
    fn drop(&mut self) {
        wipe(&mut self.text);
        wipe(self.back.get_mut().unwrap_or_else(PoisonError::into_inner));
    }
}

fn is_entry(line: &str) -> bool {
    !line.starts_with('#') && line.split('\t').count() == 7
}

/// The domains whose cookies are kept (YouTube's own, and Google's account cookies YouTube reads).
fn wanted(domain: &str) -> bool {
    let d = domain.trim_start_matches('.');
    d == "youtube.com" || d.ends_with(".youtube.com") || d == "google.com"
}

/// Turn what the person pasted into cookies.txt text: either a cookies.txt export (only YouTube and Google lines are
/// kept) or a Cookie request header ("NAME=value; NAME2=value2", as copied from a browser's developer tools).
pub fn normalize(input: &str) -> Result<Cookie, String> {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    let mut n = 0;
    // cookies.txt marks HttpOnly cookies with a "#HttpOnly_" prefix; those lines are entries, not comments.
    let lines = || input.lines().map(|l| l.strip_prefix("#HttpOnly_").unwrap_or(l));
    if lines().any(is_entry) {
        for l in lines() {
            if is_entry(l) && wanted(l.split('\t').next().unwrap_or("")) {
                out.push_str(l.trim_end_matches('\r'));
                out.push('\n');
                n += 1;
            }
        }
    } else {
        let header = input.trim();
        let header = header
            .strip_prefix("Cookie:")
            .or_else(|| header.strip_prefix("cookie:"))
            .unwrap_or(header);
        for pair in header.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else { continue };
            if k.is_empty() || k.contains(char::is_whitespace) || v.contains(['\t', '\n']) {
                continue;
            }
            out.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{k}\t{v}\n"));
            n += 1;
        }
    }
    if n == 0 {
        return Err("no YouTube cookies found: paste a cookies.txt export or a Cookie header".into());
    }
    let c = Cookie::new(out);
    if !["SAPISID", "__Secure-3PAPISID", "__Secure-1PSID", "SID"].iter().any(|n| c.has(n)) {
        return Err("these cookies hold no signed-in session (no SAPISID or SID); copy them while signed in".into());
    }
    Ok(c)
}

/// Held while the stored cookie changes, by any process of this person's (an app, its player, the command line).
fn changing() -> Option<std::fs::File> {
    let f = crate::ytdlp::lock_file(&crate::settings::data_dir(), "signin.lock")?;
    crate::ytdlp::flock(&f, libc::LOCK_EX).then_some(f)
}

/// Store the cookie in the login Keychain as this build's own, replacing its earlier one. macOS asks nothing for that.
pub fn store(c: &Cookie) -> Result<(), String> {
    let _lock = changing();
    let _one = READING.lock().unwrap_or_else(PoisonError::into_inner);
    write(c)
}

fn write(c: &Cookie) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(dir) = replay_dir() {
        return std::fs::write(dir.join("answer"), c.as_str()).map_err(|e| e.to_string());
    }
    let label = CString::new(format!("{} YouTube sign-in cookie", brand::DISPLAY_NAME)).unwrap_or_default();
    let b = c.as_str().as_bytes();
    let st = unsafe { vf_keychain_set(service().as_ptr(), account().as_ptr(), label.as_ptr(), b.as_ptr(), b.len()) };
    if st != 0 {
        return Err(format!("the Keychain refused the cookie: {}", why(st)));
    }
    match read(account(), false) {
        Ok(Some(r)) if r.as_str() == c.as_str() => Ok(()),
        _ => Err("the Keychain took the cookie but does not give it back".into()),
    }
}

/// After an extractor run: keep what YouTube changed in the cookie, as a browser would. Two runs at once may both bring
/// changes, and the person may have signed in again meanwhile: only the first change to the cookie a run was given counts.
pub fn keep(given: &Cookie) {
    let Some(new) = given.refreshed() else { return };
    let _lock = changing();
    let _one = READING.lock().unwrap_or_else(PoisonError::into_inner);
    #[cfg(debug_assertions)]
    let now = match replay_dir() {
        Some(d) => Ok(std::fs::read_to_string(d.join("answer")).ok().map(Cookie::new)),
        None => read(account(), false),
    };
    #[cfg(not(debug_assertions))]
    let now = read(account(), false);
    if !now.is_ok_and(|n| n.is_some_and(|n| n.as_str() == given.as_str())) {
        return;
    }
    if let Err(e) = write(&new) {
        crate::settings::log_line("player.log", "player", &format!("could not keep the refreshed sign-in: {e}"));
    }
}

/// One read of an entry. `ask`: macOS may open its own window and ask the person; without it, what it would have asked
/// about is an error at once.
fn read(account: &CStr, ask: bool) -> Result<Option<Cookie>, c_int> {
    let mut p: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    let st = unsafe { vf_keychain_get(service().as_ptr(), account.as_ptr(), ask.into(), &mut p, &mut len) };
    match st {
        0 => {}
        NOT_FOUND => return Ok(None),
        st => return Err(st),
    }
    let bytes = unsafe { std::slice::from_raw_parts(p, len) };
    let text = String::from_utf8_lossy(bytes).into_owned();
    unsafe { vf_keychain_free(p, len) };
    Ok(Some(Cookie::new(text)))
}

#[cfg(debug_assertions)]
fn replay_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(brand::env_var("KEYCHAIN_REPLAY")).map(Into::into)
}

/// Debug builds only: a made-up Keychain that always asks. The person's answer is the file `answer` in the folder in
/// <PREFIX>_KEYCHAIN_REPLAY, waited for: "deny", or the cookie that Allow would give. Storing writes that file.
#[cfg(debug_assertions)]
fn replay(dir: &std::path::Path, ask: bool) -> Result<Option<Cookie>, c_int> {
    if !ask {
        return Err(AUTH_FAILED);
    }
    loop {
        match std::fs::read_to_string(dir.join("answer")) {
            Ok(t) if t == "deny" => return Err(CANCELED),
            Ok(t) if t == "none" => return Ok(None),
            Ok(t) => return Ok(Some(Cookie::new(t))),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

/// One use of the Keychain at a time: macOS's permission to ask is a switch for the whole process, and one window is
/// enough.
static READING: Mutex<()> = Mutex::new(());

/// The stored cookie, if any: this build's own, which macOS gives without a question, else the newest one another build
/// left. For that one macOS may ask the person and then waits for the answer, for as long as it takes; `asking` is called
/// before that, so the window can say so. Once given, it becomes this build's own.
pub fn load(asking: impl Fn()) -> Result<Option<Cookie>, String> {
    let _one = READING.try_lock().unwrap_or_else(|e| match e {
        TryLockError::Poisoned(p) => p.into_inner(),
        TryLockError::WouldBlock => {
            asking(); // another read waits for the same answer
            READING.lock().unwrap_or_else(PoisonError::into_inner)
        }
    });
    let words = |st| format!("could not read the cookie from the Keychain: {}", why(st));
    #[cfg(debug_assertions)]
    if let Some(dir) = replay_dir() {
        return load_with(|ask| replay(&dir, ask), &asking).map_err(words);
    }
    if let Some(c) = load_with(|ask| read(account(), ask), &asking).map_err(words)? {
        return Ok(Some(c));
    }
    let Some(other) = others().into_iter().next() else {
        return Ok(None);
    };
    let c = load_with(|ask| read(&other, ask), &asking).map_err(words)?;
    if let Some(c) = &c {
        let _ = write(c); // else macOS asks again next time
    }
    Ok(c)
}

/// Quietly first; only when macOS would have to ask, say so and let it.
fn load_with<T>(read: impl Fn(bool) -> Result<T, c_int>, asking: impl Fn()) -> Result<T, c_int> {
    read(false).or_else(|_| {
        asking();
        read(true)
    })
}

/// What is stored, without a question: this build's own cookie, and whether another build left one.
pub fn status() -> Result<(Option<Cookie>, bool), String> {
    let _one = READING.lock().unwrap_or_else(PoisonError::into_inner);
    let own = read(account(), false).map_err(|st| format!("could not read the cookie from the Keychain: {}", why(st)))?;
    Ok((own, !others().is_empty()))
}

/// Remove this build's stored cookie (`own`) and those of other builds (`others`). Ok(false) when there was none. It
/// never asks: what macOS refuses (another build's entry, often) is an error here.
pub fn remove(own: bool, others: bool) -> Result<bool, String> {
    let _lock = changing();
    let _one = READING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut which = if own { vec![account().clone()] } else { Vec::new() };
    if others {
        which.extend(self::others());
    }
    let mut removed = false;
    let mut refused = None;
    for a in &which {
        match unsafe { vf_keychain_delete(service().as_ptr(), a.as_ptr()) } {
            0 => removed = true,
            NOT_FOUND => {}
            st => refused = Some(format!("could not remove the cookie: {}", why(st))),
        }
    }
    refused.map_or(Ok(removed), Err)
}

/// Give the stored cookie to another build, at installation: start it as `signin set` and write the cookie into its
/// standard input, once macOS says that this process runs the unchanged program at `to` and that it calls itself this
/// app. Nothing is asked, and this build keeps its own. Returns whether it was given and, when not, why not.
///
/// Without an Apple certificate anyone can sign a program with this app's identifier, so that check keeps the cookie from
/// a wrong or damaged file, not from a program made to take it (docs/signin.md).
pub fn hand_over(to: &Path) -> Result<Value, String> {
    let not = |why: &str| Ok(json!({"handed_over": false, "why": why}));
    let cookie = match status()? {
        (Some(c), _) => c,
        (None, true) => return not("macOS lets only an earlier build read the stored sign-in"),
        (None, false) => return not("no sign-in is stored"),
    };
    let exe = match to.extension().is_some_and(|e| e == "app") {
        true => to.join("Contents/MacOS").join(brand::COMMAND),
        false => to.to_path_buf(),
    };
    let exe = std::fs::canonicalize(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let mut cmd = Command::new(&exe);
    cmd.args(["signin", "set"]).env_clear();
    for k in ["HOME", "USER", &brand::env_var("DATA_DIR")] {
        cmd.envs(std::env::var_os(k).map(|v| (k, v)));
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", exe.display()))?;
    let text = |s: &std::ffi::OsStr| CString::new(s.as_encoded_bytes()).unwrap_or_default();
    let (path, id) = (text(exe.as_os_str()), CString::new(brand::BUNDLE_ID).unwrap_or_default());
    let other = unsafe { vf_runs_build(child.id() as c_int, path.as_ptr(), id.as_ptr()) };
    if other != 0 {
        let _ = child.kill();
        let _ = child.wait();
        if other == 3 {
            return not("it is the same build, which has the sign-in already");
        }
        return Err(format!("{} is not an unchanged build of {}", exe.display(), brand::DISPLAY_NAME));
    }
    // SAFETY: a build that ends before it has read everything is an error below, not the end of this process.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let sent = child.stdin.take().map(|mut i| i.write_all(cookie.as_str().as_bytes()));
    drop(cookie);
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !matches!(sent, Some(Ok(()))) || !out.status.success() {
        let said: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let said = said["error"].as_str().unwrap_or("it did not say why").to_string();
        return Err(format!("the other build did not store the cookie: {said}"));
    }
    Ok(json!({"handed_over": true}))
}

/// What the window says while macOS waits for the person's answer.
pub fn asking_text() -> String {
    format!(
        "macOS is asking whether {} may use your YouTube sign-in. Answer it to go on.",
        brand::DISPLAY_NAME
    )
}

/// Where to sign in again, in words for a window.
pub fn how_to_sign_in() -> String {
    format!("Choose Sign In to YouTube… in the {} menu.", brand::DISPLAY_NAME)
}

/// The cookie for a video or a list: only when sign-in is turned on in the settings and a cookie is stored. An error when
/// one may be stored but macOS did not give it (the person pressed Deny, or the Keychain is locked).
pub fn for_extractor(settings: &Settings, asking: impl Fn()) -> Result<Option<Cookie>, String> {
    if !settings.signin.enabled {
        return Ok(None);
    }
    load(asking)
}

/// The cookie for history and Watch Later, or why they are not available.
pub fn for_list(settings: &Settings, asking: impl Fn()) -> Result<Cookie, String> {
    match for_extractor(settings, asking)? {
        Some(c) => Ok(c),
        None if !settings.signin.enabled => Err(format!(
            "sign-in is off: set signin.enabled = true in your settings, then choose Sign In to YouTube… in the {} menu",
            brand::DISPLAY_NAME
        )),
        None => Err(format!("you are not signed in. {}", how_to_sign_in())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_youtube_lines_of_a_cookies_txt() {
        let txt = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tabc\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tx\n.example.com\tTRUE\t/\tTRUE\t0\tother\ty\n";
        let c = normalize(txt).unwrap();
        assert_eq!(c.count(), 2);
        assert!(!c.as_str().contains("example.com"));
    }

    #[test]
    fn reads_a_cookies_txt_whose_lines_are_all_httponly() {
        let txt = "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tx\n";
        let c = normalize(txt).unwrap();
        assert_eq!(c.count(), 2);
        assert!(c.as_str().contains(".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc"));
    }

    #[test]
    fn turns_a_cookie_header_into_entries() {
        let c = normalize("Cookie: SAPISID=abc; PREF=f6=40000000; bad pair; =x").unwrap();
        assert_eq!(c.count(), 2);
        assert!(c.as_str().contains(".youtube.com\tTRUE\t/\tTRUE\t0\tPREF\tf6=40000000"));
    }

    #[test]
    fn says_that_macos_asks_only_when_it_has_to() {
        let asked = std::cell::Cell::new(0);
        let asking = || asked.set(asked.get() + 1);
        assert_eq!(load_with(|_| Ok(1), asking), Ok(1));
        assert_eq!(asked.get(), 0, "readable without a question");
        assert_eq!(load_with(|ask| if ask { Ok(1) } else { Err(AUTH_FAILED) }, asking), Ok(1));
        assert_eq!(asked.get(), 1, "said before macOS asks");
        let deny = |ask| Err::<(), _>(if ask { CANCELED } else { AUTH_FAILED });
        assert_eq!(load_with(deny, asking), Err(CANCELED));
        assert!(why(CANCELED).contains("permission"));
    }

    #[test]
    fn keeps_what_youtube_changed_but_not_a_sign_out() {
        let l = |n: &str, v: &str| format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{n}\t{v}\n");
        let given = normalize(&(l("SAPISID", "a") + &l("LOGIN_INFO", "b") + &l("SIDCC", "1"))).unwrap();
        let back = |t: String| {
            given.came_back(format!("# Netscape HTTP Cookie File\n# This file is generated by yt-dlp.\n\n{t}"));
            given.refreshed().map(|c| c.as_str().to_string())
        };
        assert_eq!(back(l("LOGIN_INFO", "b") + &l("SAPISID", "a") + &l("SIDCC", "1")), None, "the same");
        let new = back(l("SAPISID", "a") + &l("LOGIN_INFO", "b") + &l("SIDCC", "2")).unwrap();
        assert!(new.contains("SIDCC\t2") && !new.contains("SIDCC\t1"));
        assert_eq!(back(l("SAPISID", "a") + &l("SIDCC", "2")), None, "signed out by YouTube");
        assert_eq!(back(String::new()), None, "nothing came back");
    }

    #[test]
    fn each_build_has_an_entry_of_its_own() {
        let a = account().to_str().unwrap();
        assert!(a.strip_prefix("youtube-").is_some_and(|h| h.len() == 40), "{a}");
    }

    #[test]
    fn refuses_cookies_without_a_session() {
        assert!(normalize("PREF=f6=4").is_err());
        assert!(normalize("").is_err());
    }
}
