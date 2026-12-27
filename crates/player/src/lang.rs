//! Languages by their code ("en-US", "ja"): the name in the system's language, and what a filter's word matches. The
//! names come from macOS (Core Foundation's locale data).
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

type CFRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFLocaleIdentifier: CFRef;
    fn CFLocaleCopyPreferredLanguages() -> CFRef;
    fn CFArrayGetCount(a: CFRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFRef, i: isize) -> CFRef;
    fn CFLocaleCreate(alloc: CFRef, id: CFRef) -> CFRef;
    fn CFLocaleCopyDisplayNameForPropertyValue(locale: CFRef, key: CFRef, value: CFRef) -> CFRef;
    fn CFStringCreateWithBytes(alloc: CFRef, bytes: *const u8, len: isize, encoding: u32, external: u8) -> CFRef;
    fn CFStringGetCString(s: CFRef, buf: *mut u8, size: isize, encoding: u32) -> u8;
    fn CFRelease(p: CFRef);
}

const UTF8: u32 = 0x0800_0100;

/// A Core Foundation object this module owns, released when dropped.
struct Owned(CFRef);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: from a Create or Copy function, released once.
            unsafe { CFRelease(self.0) }
        }
    }
}

fn cf(s: &str) -> Owned {
    // SAFETY: valid UTF-8 of the given length.
    Owned(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
}

/// The locale names are written in: `id`, or the first of the system's preferred languages. (The current locale would
/// not do: in an app it follows the languages the app itself is translated to.)
fn locale(id: Option<&str>) -> Owned {
    // SAFETY: the array owns its strings and lives until the locale is made; null results are checked.
    unsafe {
        if let Some(id) = id {
            return Owned(CFLocaleCreate(std::ptr::null(), cf(id).0));
        }
        let all = Owned(CFLocaleCopyPreferredLanguages());
        if all.0.is_null() || CFArrayGetCount(all.0) == 0 {
            return locale(Some("en"));
        }
        Owned(CFLocaleCreate(std::ptr::null(), CFArrayGetValueAtIndex(all.0, 0)))
    }
}

fn name_in(l: &Owned, code: &str) -> Option<String> {
    let c = cf(code);
    if l.0.is_null() || c.0.is_null() {
        return None;
    }
    let mut buf = [0u8; 256];
    // SAFETY: live objects; the buffer's size is given, and the text in it ends with a NUL.
    unsafe {
        let n = Owned(CFLocaleCopyDisplayNameForPropertyValue(l.0, kCFLocaleIdentifier, c.0));
        if n.0.is_null() || CFStringGetCString(n.0, buf.as_mut_ptr(), buf.len() as isize, UTF8) == 0 {
            return None;
        }
    }
    let end = buf.iter().position(|&b| b == 0)?;
    String::from_utf8(buf[..end].to_vec()).ok().filter(|s| !s.is_empty())
}

struct Names {
    /// In the system's language, a country by its code: "English (US)", as YouTube writes it and short enough for a cell.
    shown: String,
    /// In lower case, for the filter: as shown, and in full in the system's language and in English.
    lower: [String; 3],
}

/// The names of a code, looked up once: a table has few languages and draws them often.
fn names(code: &str) -> &'static Names {
    static KNOWN: LazyLock<Mutex<HashMap<Box<str>, &'static Names>>> = LazyLock::new(Default::default);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = known.get(code) {
        return n;
    }
    let l = locale(None);
    let system = name_in(&l, code).unwrap_or_else(|| code.to_string());
    let shown = match code.split_once('-') {
        Some((language, country)) if country.len() == 2 => name_in(&l, language).map(|n| format!("{n} ({})", country.to_uppercase())),
        _ => None,
    }
    .unwrap_or_else(|| system.clone());
    let english = name_in(&locale(Some("en")), code).unwrap_or_default();
    let n: &'static Names = Box::leak(Box::new(Names {
        lower: [shown.to_lowercase(), system.to_lowercase(), english.to_lowercase()],
        shown,
    }));
    known.insert(code.into(), n);
    n
}

/// "Japanese" for "ja", in the system's language; the code itself when macOS has no name for it.
pub fn name(code: &str) -> &'static str {
    &names(code).shown
}

/// The language without its region or script: "en" of "en-US".
pub fn base(code: &str) -> &str {
    code.split('-').next().unwrap_or(code)
}

/// A code as YouTube gives it, with today's code for the languages it still names by an old one ("iw" is Hebrew, "he").
/// None when it is no language code.
pub fn canonical(code: &str) -> Option<String> {
    let first = base(code);
    let ok = (2..=3).contains(&first.len()) && code.len() <= 20 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok || first.eq_ignore_ascii_case("und") {
        return None;
    }
    let now = match first {
        "iw" => "he",
        "in" => "id",
        "ji" => "yi",
        x => x,
    };
    Some(format!("{now}{}", &code[first.len()..]))
}

/// Whether a filter's word (in lower case) means this language. Two letters, or a code with a region, are a code:
/// "en" is every English and never "French", "en-us" only that one. Anything else is part of a name, in the
/// system's language or in English. `exact`: the whole code or the whole name.
pub fn matches(code: &str, word: &str, exact: bool) -> bool {
    let lower = code.to_ascii_lowercase();
    let wanted = canonical(word).unwrap_or_default();
    if lower == wanted {
        return true;
    }
    let n = &names(code).lower;
    if exact {
        return n.iter().any(|x| x == word);
    }
    let is_code = word.is_ascii() && (word.len() == 2 || (!wanted.is_empty() && word.contains('-')));
    if is_code {
        return lower
            .strip_prefix(wanted.as_str())
            .is_some_and(|rest| !wanted.is_empty() && rest.starts_with('-'));
    }
    n.iter().any(|x| x.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_system() {
        let en = locale(Some("en"));
        assert_eq!(name_in(&en, "ja").as_deref(), Some("Japanese"));
        assert_eq!(name_in(&en, "en-US").as_deref(), Some("English (United States)"));
        assert_eq!(name_in(&locale(Some("de")), "ja").as_deref(), Some("Japanisch"));
        assert!(!name("ja").is_empty() && name("en-US").ends_with(" (US)"));
    }

    #[test]
    fn old_codes_and_what_is_no_code() {
        assert_eq!(canonical("iw").as_deref(), Some("he"));
        assert_eq!(canonical("pt-BR").as_deref(), Some("pt-BR"));
        assert_eq!(canonical("es-419").as_deref(), Some("es-419"));
        for bad in ["", "und", "x", "english", "en US", "a.en"] {
            assert_eq!(canonical(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_word_is_a_code_or_part_of_a_name() {
        assert!(matches("ja", "ja", false) && matches("ja", "japanese", false) && matches("ja", "japan", false));
        assert!(matches("en-US", "en", false) && matches("en", "en", false) && matches("en-US", "english", false));
        assert!(!matches("fr", "en", false), "French contains \"en\", but en is a code");
        assert!(!matches("en", "en-us", false) && matches("en-US", "en-us", false));
        assert!(matches("he", "iw", false));
        assert!(!matches("en-US", "en", true) && matches("en-US", "en-us", true) && matches("ja", "japanese", true));
        assert!(matches("en-US", "united states", false));
    }
}
