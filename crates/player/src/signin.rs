//! Sign-in with the owner's YouTube cookie, for history and Watch Later. Off by default (`signin.enabled` in the
//! settings). The cookie lives only in the macOS login Keychain: `signin set` reads it from standard input and stores
//! it; the extractor gets it over a socket for each run (extractor.rs). It is never written to a file or a log, never
//! printed, and never sent over the control socket or MCP.
use crate::brand;
use crate::settings::Settings;
use std::ffi::{CString, c_char, c_int};
use std::sync::{Mutex, PoisonError, TryLockError};

unsafe extern "C" {
    fn vf_keychain_set(service: *const c_char, account: *const c_char, label: *const c_char, data: *const u8, len: usize) -> c_int;
    fn vf_keychain_get(service: *const c_char, account: *const c_char, ask: c_int, out: *mut *mut u8, len: *mut usize) -> c_int;
    fn vf_keychain_free(p: *mut u8, len: usize);
    fn vf_keychain_delete(service: *const c_char, account: *const c_char) -> c_int;
}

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
            "an earlier build of {0} stored the entry and this one may not replace it; delete \"{0} YouTube sign-in cookie\" in the Keychain Access app, then run `{1} signin set` again",
            brand::DISPLAY_NAME,
            brand::COMMAND
        ),
        st => format!("OSStatus {st}"),
    }
}

fn service() -> CString {
    CString::new(format!("{}.youtube-cookie", brand::BUNDLE_ID)).unwrap_or_default()
}
fn account() -> CString {
    CString::new(ACCOUNT).unwrap_or_default()
}

/// Cookie text in the Netscape cookies.txt format, wiped from memory when dropped.
pub struct Cookie(String);
impl Cookie {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// How many cookies it holds.
    pub fn count(&self) -> usize {
        self.0.lines().filter(|l| is_entry(l)).count()
    }
}
impl Drop for Cookie {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8; the string is dropped right after.
        unsafe { self.0.as_bytes_mut().fill(0) };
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
    let c = Cookie(out);
    let names: Vec<&str> = c.0.lines().filter(|l| is_entry(l)).filter_map(|l| l.split('\t').nth(5)).collect();
    if !names
        .iter()
        .any(|n| matches!(*n, "SAPISID" | "__Secure-3PAPISID" | "__Secure-1PSID" | "SID"))
    {
        return Err("these cookies hold no signed-in session (no SAPISID or SID); copy them while signed in".into());
    }
    Ok(c)
}

/// Store the cookie in the login Keychain, replacing any earlier one.
pub fn store(c: &Cookie) -> Result<(), String> {
    let label = CString::new(format!("{} YouTube sign-in cookie", brand::DISPLAY_NAME)).unwrap_or_default();
    let b = c.as_str().as_bytes();
    let st = unsafe { vf_keychain_set(service().as_ptr(), account().as_ptr(), label.as_ptr(), b.as_ptr(), b.len()) };
    if st == 0 {
        Ok(())
    } else {
        Err(format!("the Keychain refused the cookie: {}", why(st)))
    }
}

/// One read of the stored cookie. `ask`: macOS may open its own window and ask the person; without it, what it would
/// have asked about is an error at once.
fn read(ask: bool) -> Result<Option<Cookie>, c_int> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os(brand::env_var("KEYCHAIN_REPLAY")) {
        return replay(std::path::Path::new(&dir), ask);
    }
    let mut p: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    let st = unsafe { vf_keychain_get(service().as_ptr(), account().as_ptr(), ask.into(), &mut p, &mut len) };
    match st {
        0 => {}
        NOT_FOUND => return Ok(None),
        st => return Err(st),
    }
    let bytes = unsafe { std::slice::from_raw_parts(p, len) };
    let text = String::from_utf8_lossy(bytes).into_owned();
    unsafe { vf_keychain_free(p, len) };
    Ok(Some(Cookie(text)))
}

/// Debug builds only: a made-up Keychain that always asks. The person's answer is the file `answer` in the folder in
/// <PREFIX>_KEYCHAIN_REPLAY, waited for: "deny", or the cookie that Allow would give.
#[cfg(debug_assertions)]
fn replay(dir: &std::path::Path, ask: bool) -> Result<Option<Cookie>, c_int> {
    if !ask {
        return Err(AUTH_FAILED);
    }
    loop {
        match std::fs::read_to_string(dir.join("answer")) {
            Ok(t) if t == "deny" => return Err(CANCELED),
            Ok(t) => return Ok(Some(Cookie(t))),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

/// One read at a time: macOS's permission to ask is a switch for the whole process, and one window is enough.
static READING: Mutex<()> = Mutex::new(());

/// The stored cookie, if any. macOS may ask the person whether this build may read it and then waits for the answer, for
/// as long as it takes; `asking` is called before that, so the window can say so.
pub fn load(asking: impl Fn()) -> Result<Option<Cookie>, String> {
    let _one = READING.try_lock().unwrap_or_else(|e| match e {
        TryLockError::Poisoned(p) => p.into_inner(),
        TryLockError::WouldBlock => {
            asking(); // another read waits for the same answer
            READING.lock().unwrap_or_else(PoisonError::into_inner)
        }
    });
    load_with(read, asking).map_err(|st| format!("could not read the cookie from the Keychain: {}", why(st)))
}

/// Quietly first; only when macOS would have to ask, say so and let it.
fn load_with<T>(read: impl Fn(bool) -> Result<T, c_int>, asking: impl Fn()) -> Result<T, c_int> {
    read(false).or_else(|_| {
        asking();
        read(true)
    })
}

/// Remove the stored cookie. Ok(false) when there was none.
pub fn remove() -> Result<bool, String> {
    match unsafe { vf_keychain_delete(service().as_ptr(), account().as_ptr()) } {
        0 => Ok(true),
        NOT_FOUND => Ok(false),
        st => Err(format!("could not remove the cookie: {}", why(st))),
    }
}

/// What the window says while macOS waits for the person's answer.
pub fn asking_text() -> String {
    format!(
        "macOS is asking whether {} may use your YouTube sign-in. Answer it to go on.",
        brand::DISPLAY_NAME
    )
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
            "sign-in is off: set signin.enabled = true in your settings and store a cookie with `{} signin set`",
            brand::COMMAND
        )),
        None => Err(format!("no cookie stored: run `{} signin set` and paste it", brand::COMMAND)),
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
    fn refuses_cookies_without_a_session() {
        assert!(normalize("PREF=f6=4").is_err());
        assert!(normalize("").is_err());
    }
}
