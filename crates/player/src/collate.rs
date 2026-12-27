//! Text order as this Mac's language and region settings sort it (Core Foundation's localized comparison: case and
//! width ignored, numbers in text compared as numbers, so "Part 2" comes before "Part 10").
use std::cmp::Ordering;
use std::ffi::c_void;

type CFRef = *const c_void;

#[repr(C)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(alloc: CFRef, bytes: *const u8, len: isize, encoding: u32, external: u8) -> CFRef;
    fn CFStringGetLength(s: CFRef) -> isize;
    fn CFStringCompareWithOptionsAndLocale(a: CFRef, b: CFRef, range: CFRange, options: usize, locale: CFRef) -> isize;
    fn CFLocaleCopyCurrent() -> CFRef;
    fn CFRelease(p: CFRef);
}

const UTF8: u32 = 0x0800_0100;
const CASE_INSENSITIVE: usize = 1;
const NONLITERAL: usize = 16;
const LOCALIZED: usize = 32;
const NUMERICALLY: usize = 64;
const WIDTH_INSENSITIVE: usize = 256;

/// A text ready to compare (a CFString), released when dropped.
pub struct Key(CFRef);

impl Drop for Key {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: created by CFStringCreateWithBytes and released once.
            unsafe { CFRelease(self.0) }
        }
    }
}

/// Compares texts in the current locale's order.
pub struct Collator {
    locale: CFRef,
}

impl Drop for Collator {
    fn drop(&mut self) {
        if !self.locale.is_null() {
            // SAFETY: copied by CFLocaleCopyCurrent and released once.
            unsafe { CFRelease(self.locale) }
        }
    }
}

impl Collator {
    pub fn new() -> Collator {
        // SAFETY: returns a retained locale (or null), released in Drop.
        Collator {
            locale: unsafe { CFLocaleCopyCurrent() },
        }
    }

    pub fn key(&self, s: &str) -> Key {
        // SAFETY: the bytes are valid UTF-8 of the given length; a null result is handled in cmp.
        Key(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    pub fn cmp(&self, a: &Key, b: &Key) -> Ordering {
        if a.0.is_null() || b.0.is_null() {
            return a.0.is_null().cmp(&b.0.is_null()).reverse();
        }
        // SAFETY: both are live CFStrings; the range covers all of a.
        let r = unsafe {
            let range = CFRange {
                location: 0,
                length: CFStringGetLength(a.0),
            };
            CFStringCompareWithOptionsAndLocale(
                a.0,
                b.0,
                range,
                CASE_INSENSITIVE | NONLITERAL | LOCALIZED | NUMERICALLY | WIDTH_INSENSITIVE,
                self.locale,
            )
        };
        r.cmp(&0)
    }

    #[cfg(test)]
    pub fn cmp_str(&self, a: &str, b: &str) -> Ordering {
        self.cmp(&self.key(a), &self.key(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_case_sort_as_people_expect() {
        let c = Collator::new();
        assert_eq!(c.cmp_str("Part 2", "Part 10"), Ordering::Less);
        assert_eq!(c.cmp_str("apple", "Banana"), Ordering::Less);
        assert_eq!(c.cmp_str("ABC", "abc"), Ordering::Equal);
        assert_eq!(c.cmp_str("zebra", "Äpfel"), Ordering::Greater);
    }
}
