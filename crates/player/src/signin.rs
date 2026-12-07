//! Sign-in with the owner's YouTube cookie, for history and Watch Later. Off by default (`signin.enabled` in the
//! settings). The cookie lives only in the macOS login Keychain: `signin set` reads it from standard input and stores
//! it; the extractor gets it over a socket for each run (extractor.rs). It is never written to a file or a log, never
//! printed, and never sent over the control socket or MCP.
use crate::brand;
use crate::settings::Settings;
use std::ffi::{CString, c_char, c_int};

unsafe extern "C" {
    fn vf_keychain_set(service: *const c_char, account: *const c_char, label: *const c_char, data: *const u8, len: usize) -> c_int;
    fn vf_keychain_get(service: *const c_char, account: *const c_char, out: *mut *mut u8, len: *mut usize) -> c_int;
    fn vf_keychain_free(p: *mut u8, len: usize);
    fn vf_keychain_delete(service: *const c_char, account: *const c_char) -> c_int;
}

const ACCOUNT: &str = "youtube";
const NOT_FOUND: c_int = -25300; // errSecItemNotFound
const INTERACTION_NOT_ALLOWED: c_int = -25308; // errSecInteractionNotAllowed: the login Keychain is locked here

/// A Keychain status in words.
fn why(st: c_int) -> String {
    match st {
        INTERACTION_NOT_ALLOWED => {
            "the login Keychain is locked in this session (over SSH, for example); run this in the desktop session".into()
        }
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

/// The stored cookie, if any.
pub fn load() -> Result<Option<Cookie>, String> {
    let mut p: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    let st = unsafe { vf_keychain_get(service().as_ptr(), account().as_ptr(), &mut p, &mut len) };
    if st == NOT_FOUND {
        return Ok(None);
    }
    if st != 0 {
        return Err(format!("could not read the cookie from the Keychain: {}", why(st)));
    }
    let bytes = unsafe { std::slice::from_raw_parts(p, len) };
    let text = String::from_utf8_lossy(bytes).into_owned();
    unsafe { vf_keychain_free(p, len) };
    Ok(Some(Cookie(text)))
}

/// Remove the stored cookie. Ok(false) when there was none.
pub fn remove() -> Result<bool, String> {
    match unsafe { vf_keychain_delete(service().as_ptr(), account().as_ptr()) } {
        0 => Ok(true),
        NOT_FOUND => Ok(false),
        st => Err(format!("could not remove the cookie: {}", why(st))),
    }
}

/// The cookie for an extractor run: only when sign-in is turned on in the settings and a cookie is stored.
pub fn for_extractor(settings: &Settings) -> Option<Cookie> {
    if !settings.signin.enabled {
        return None;
    }
    load().ok().flatten()
}

/// Why history and Watch Later are not available, if they are not.
pub fn unavailable(settings: &Settings) -> Option<String> {
    if !settings.signin.enabled {
        return Some(format!(
            "sign-in is off: set signin.enabled = true in your settings and store a cookie with `{} signin set`",
            brand::COMMAND
        ));
    }
    match load() {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!("no cookie stored: run `{} signin set` and paste it", brand::COMMAND)),
        Err(e) => Some(e),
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
    fn refuses_cookies_without_a_session() {
        assert!(normalize("PREF=f6=4").is_err());
        assert!(normalize("").is_err());
    }
}
