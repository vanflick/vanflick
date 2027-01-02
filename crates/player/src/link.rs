//! Recognises a YouTube video link in text the user copied, and rebuilds it as a canonical watch URL; and sorts what
//! `play` is given into a YouTube link or direct media (a local file or a plain media address). Only that rebuilt
//! URL ever leaves the app (to the extractor); the rest of the clipboard is never kept, logged or sent anywhere.

/// An address taken apart: host (lower case, no port), path, query and fragment.
struct Address<'a> {
    host: String,
    path: &'a str,
    query: &'a str,
    fragment: &'a str,
}

impl<'a> Address<'a> {
    /// None for anything but one word of a sensible length.
    fn of(text: &'a str) -> Option<Address<'a>> {
        let t = text.trim();
        if t.is_empty() || t.len() > 2048 || t.contains(char::is_whitespace) {
            return None;
        }
        let rest = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")).unwrap_or(t);
        let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
        Some(Address {
            host,
            path,
            query,
            fragment,
        })
    }
    fn param(&self, name: &str) -> Option<&'a str> {
        param(self.query, name)
    }
    /// The full site's hosts (youtu.be has only videos).
    fn is_site(&self) -> bool {
        matches!(
            &*self.host,
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
        )
    }
}

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then_some(v)
    })
}

/// `https://www.youtube.com/watch?v=<id>` (plus `&t=<seconds>` when the link starts part-way), or None.
pub fn canonical(text: &str) -> Option<String> {
    let a = Address::of(text)?;
    let id = if a.host == "youtu.be" {
        a.path.split('/').next()
    } else if a.is_site() {
        let mut parts = a.path.split('/');
        match parts.next() {
            Some("watch") => a.param("v"),
            Some("shorts" | "live" | "embed") => parts.next(),
            _ => None,
        }
    } else {
        None
    }?;
    if !is_video_id(id) {
        return None;
    }
    let start = a
        .param("t")
        .or_else(|| a.param("start"))
        .or_else(|| param(a.fragment, "t"))
        .and_then(seconds)
        .filter(|s| *s > 0);
    Some(match start {
        Some(s) => format!("{}&t={s}", watch(id)),
        None => watch(id),
    })
}

/// The canonical URL of a video id.
fn watch(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// What was put into the search box (or given to `search`).
#[derive(Debug, PartialEq)]
pub enum Typed {
    /// A video's link, as `canonical` writes it.
    Link(String),
    /// A word shaped like a video id, which may be one: the canonical URL it would have.
    MaybeId(String),
    /// A YouTube link that names no video, and what to say about it.
    NoVideo(&'static str),
    Words,
}

pub fn typed(text: &str) -> Typed {
    if let Some(url) = canonical(text) {
        return Typed::Link(url);
    }
    let t = text.trim();
    if is_video_id(t) && !is_plain_word(t) {
        return Typed::MaybeId(watch(t));
    }
    let Some(a) = Address::of(t) else { return Typed::Words };
    // "youtube.com" alone may be meant as words.
    let bare = a.path.is_empty() && a.query.is_empty();
    if bare || !(a.is_site() || a.host == "youtu.be") {
        return Typed::Words;
    }
    let first = a.path.split('/').next().unwrap_or("");
    Typed::NoVideo(match first {
        "playlist" => "Playlist links are not supported: paste the link of one video",
        "watch" if a.param("v").is_none() && a.param("list").is_some() => "Playlist links are not supported: paste the link of one video",
        "channel" | "c" | "user" => "Channel links are not supported here: paste the link of one video",
        _ if first.starts_with('@') => "Channel links are not supported here: paste the link of one video",
        "watch" | "shorts" | "live" | "embed" => "This YouTube link has no valid video ID: it may be cut off",
        _ if a.host == "youtu.be" => "This YouTube link has no valid video ID: it may be cut off",
        _ => "This YouTube link names no video: paste the link of one video",
    })
}

/// A word as people write them: letters in one case (or with a capital first) and hyphens. About one video id in
/// 4,600 looks like this, so such a word is searched for without asking first whether it is a video.
fn is_plain_word(t: &str) -> bool {
    let all = |f: fn(&u8) -> bool, s: &str| s.bytes().all(|b| b == b'-' || f(&b));
    let first_is_letter = t.as_bytes()[0].is_ascii_alphabetic();
    first_is_letter && (all(u8::is_ascii_lowercase, &t[1..]) || all(u8::is_ascii_uppercase, t))
}

/// The video's id in a canonical URL made by `canonical`.
pub fn video_id(url: &str) -> Option<&str> {
    url.strip_prefix("https://www.youtube.com/watch?v=")?.get(..11)
}

/// What `play` was given.
#[derive(Debug, PartialEq)]
pub enum Source {
    /// A YouTube video: its canonical watch link, resolved by the extractor.
    YouTube(String),
    /// Media GStreamer opens itself, with no extractor: a local file (as a file:// URI) or a plain http(s) media
    /// address. The title is the file name.
    Direct { uri: String, title: String },
}

/// Sort a `play` argument into a YouTube link or direct media. Local files must exist and be given as an absolute path
/// or a file:// URI.
pub fn source(input: &str) -> Result<Source, String> {
    let t = input.trim();
    if let Some(u) = canonical(t) {
        return Ok(Source::YouTube(u));
    }
    let name = |p: &str| p.rsplit('/').find(|s| !s.is_empty()).unwrap_or(p).to_string();
    if t.starts_with("https://") || t.starts_with("http://") {
        let path = t.split(['?', '#']).next().unwrap_or(t);
        return Ok(Source::Direct {
            uri: t.to_string(),
            title: name(path),
        });
    }
    let path = match t.strip_prefix("file://") {
        Some(p) => percent_decode(p),
        None => t.to_string(),
    };
    if !path.starts_with('/') {
        return Err(format!("not a YouTube link, a web address or an absolute file path: {t}"));
    }
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("no such file: {path}"));
    }
    Ok(Source::Direct {
        uri: file_uri(&path),
        title: name(&path),
    })
}

/// A file:// URI for an absolute path, with everything outside the unreserved set percent-encoded.
pub fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The start offset from a canonical URL made by `canonical`, in seconds.
pub fn start_seconds(url: &str) -> Option<u64> {
    url.split_once("&t=").and_then(|(_, s)| s.parse().ok())
}

fn is_video_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `90`, `90s`, `1m30s`, `1h2m3s`.
fn seconds(t: &str) -> Option<u64> {
    if let Ok(n) = t.parse::<u64>() {
        return Some(n);
    }
    let (mut total, mut num) = (0u64, String::new());
    for c in t.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: u64 = num.parse().ok()?;
            num.clear();
            let unit = match c {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
            total = total.checked_add(n.checked_mul(unit)?)?;
        }
    }
    num.is_empty().then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        assert_eq!(
            source("https://youtu.be/aqz-KE-bpKQ").unwrap(),
            Source::YouTube("https://www.youtube.com/watch?v=aqz-KE-bpKQ".into())
        );
        assert_eq!(
            source("https://example.org/media/bbb.webm?x=1").unwrap(),
            Source::Direct {
                uri: "https://example.org/media/bbb.webm?x=1".into(),
                title: "bbb.webm".into()
            }
        );
        assert!(source("relative/file.mp4").is_err());
        assert!(source("/no/such/file.mp4").is_err());
        assert_eq!(file_uri("/a b/c#d.mp4"), "file:///a%20b/c%23d.mp4");
        assert_eq!(percent_decode("/a%20b"), "/a b");
    }
    const W: &str = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";

    #[test]
    fn recognises_every_link_form() {
        for l in [
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            "  https://youtube.com/watch?v=aqz-KE-bpKQ&feature=share\n",
            "https://m.youtube.com/watch?v=aqz-KE-bpKQ",
            "https://music.youtube.com/watch?v=aqz-KE-bpKQ&si=abc",
            "https://youtu.be/aqz-KE-bpKQ?si=abc",
            "youtu.be/aqz-KE-bpKQ",
            "https://www.youtube.com/shorts/aqz-KE-bpKQ",
            "https://www.youtube.com/live/aqz-KE-bpKQ?feature=share",
            "https://www.youtube.com/embed/aqz-KE-bpKQ",
            "www.youtube.com/watch?app=desktop&v=aqz-KE-bpKQ",
            "http://youtube.com/watch/?v=aqz-KE-bpKQ#comments",
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=PL0123456789&index=3",
        ] {
            assert_eq!(canonical(l).as_deref(), Some(W), "{l}");
        }
    }

    #[test]
    fn keeps_a_start_time() {
        assert_eq!(canonical("https://youtu.be/aqz-KE-bpKQ?t=90").unwrap(), format!("{W}&t=90"));
        assert_eq!(
            canonical("https://www.youtube.com/watch?v=aqz-KE-bpKQ&t=1m30s").unwrap(),
            format!("{W}&t=90")
        );
        for (t, s) in [
            ("watch?v=aqz-KE-bpKQ&t=1500s", 1500),
            ("watch?t=1500&v=aqz-KE-bpKQ", 1500),
            ("watch?v=aqz-KE-bpKQ&t=25m", 1500),
            ("watch?v=aqz-KE-bpKQ&t=1h2m3s", 3723),
            ("embed/aqz-KE-bpKQ?start=42", 42),
            ("watch?v=aqz-KE-bpKQ#t=1m30s", 90),
        ] {
            assert_eq!(canonical(&format!("youtube.com/{t}")).unwrap(), format!("{W}&t={s}"), "{t}");
        }
        // A time that makes no sense is no time, and the video is still found.
        for t in ["0", "abc", "9999999999999999999h", "99999999999999999h", "1x", ""] {
            assert_eq!(canonical(&format!("youtu.be/aqz-KE-bpKQ?t={t}")).as_deref(), Some(W), "{t}");
        }
        assert_eq!(super::start_seconds(&format!("{W}&t=90")), Some(90));
    }

    #[test]
    fn what_was_typed() {
        assert_eq!(typed(" youtu.be/aqz-KE-bpKQ?t=90 "), Typed::Link(format!("{W}&t=90")));
        assert_eq!(typed(" aqz-KE-bpKQ "), Typed::MaybeId(W.into()));
        for t in ["windows2000", "GoodMorning", "12345678901", "-abcdefghij", "_abcdefghij"] {
            assert!(matches!(typed(t), Typed::MaybeId(_)), "{t}");
        }
        for t in [
            "",
            "programming",
            "Programming",
            "PROGRAMMING",
            "hello-world",
            "night walks",
            "aqz-KE-bpK",
            "aqz-KE-bpKQ tokyo",
            "how to youtu.be/aqz-KE-bpKQ",
            "youtube.com",
            "youtube",
            "example.com/@name",
            "散歩散歩散歩散歩散歩散",
        ] {
            assert_eq!(typed(t), Typed::Words, "{t}");
        }
        let says = |t: &str, word: &str| {
            let Typed::NoVideo(m) = typed(t) else { panic!("{t}") };
            assert!(m.contains(word), "{t}: {m}");
        };
        says("https://www.youtube.com/playlist?list=PL0123456789", "Playlist");
        says("youtube.com/watch?list=PL0123456789", "Playlist");
        says("https://www.youtube.com/@channel/videos", "Channel");
        says("m.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa", "Channel");
        says("https://www.youtube.com/c/name", "Channel");
        says("https://www.youtube.com/watch?v=short", "no valid video ID");
        says("https://youtu.be/short", "no valid video ID");
        says("https://www.youtube.com/feed/trending", "names no video");
    }

    #[test]
    fn refuses_everything_else() {
        for t in [
            "",
            "hello world",
            "https://www.youtube.com/playlist?list=PL0123456789",
            "https://www.youtube.com/@channel",
            "https://example.com/watch?v=aqz-KE-bpKQ",
            "https://www.youtube.com.evil.example/watch?v=aqz-KE-bpKQ",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ and more text",
            "file:///etc/passwd",
        ] {
            assert_eq!(canonical(t), None, "{t}");
        }
    }
}
