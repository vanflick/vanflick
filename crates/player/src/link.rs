//! Recognises a YouTube video link in text the user copied, and rebuilds it as a canonical watch URL; and sorts what
//! `play` is given into a YouTube link or direct media (a local file or a plain media address). Only that rebuilt
//! URL ever leaves the app (to the extractor); the rest of the clipboard is never kept, logged or sent anywhere.

/// `https://www.youtube.com/watch?v=<id>` (plus `&t=<seconds>` when the link starts part-way), or None.
pub fn canonical(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() || t.len() > 2048 || t.contains(char::is_whitespace) {
        return None;
    }
    let rest = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")).unwrap_or(t);
    let (host, path_query) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or("");
    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    let path = path.split('#').next().unwrap_or("");
    let query = query.split('#').next().unwrap_or("");
    let param = |name: &str| {
        query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == name).then_some(v)
        })
    };
    let id = match host {
        "youtu.be" => path.split('/').next(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            let mut parts = path.split('/');
            match parts.next() {
                Some("watch") => param("v"),
                Some("shorts") | Some("live") | Some("embed") => parts.next(),
                _ => None,
            }
        }
        _ => None,
    }?;
    if !is_video_id(id) {
        return None;
    }
    let start = param("t").and_then(seconds).filter(|s| *s > 0);
    Some(match start {
        Some(s) => format!("https://www.youtube.com/watch?v={id}&t={s}"),
        None => format!("https://www.youtube.com/watch?v={id}"),
    })
}

/// The video's id in a canonical URL made by `canonical`.
pub fn video_id(url: &str) -> Option<&str> {
    url.strip_prefix("https://www.youtube.com/watch?v=")?.get(..11)
}

/// The start offset from a canonical URL made by `canonical`, in seconds.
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
            total += n * match c {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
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
        assert_eq!(super::start_seconds(&format!("{W}&t=90")), Some(90));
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
