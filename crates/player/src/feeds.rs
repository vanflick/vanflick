//! Subscriptions without an account: each channel's public feed (YouTube's Atom feed of its latest videos), fetched with
//! the system's `curl` as a short-lived process. Channels live in the settings folder, one file per channel in
//! `channels.d/`, written by `add channel`; the app only reads them.
use serde::Serialize;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A video from a channel's feed.
#[derive(Debug, Clone, Serialize)]
pub struct FeedVideo {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    /// RFC 3339, as the feed gives it.
    pub published: String,
    #[serde(skip)]
    pub published_unix: i64,
    pub url: String,
}

/// A channel's feed as fetched: its title, its videos, or why it could not be read.
#[derive(Debug, Clone, Serialize)]
pub struct Channel {
    pub channel_id: String,
    pub title: Option<String>,
    pub error: Option<String>,
    #[serde(skip)]
    pub videos: Vec<FeedVideo>,
}

/// YouTube channel ids are "UC" and 22 characters of base64url.
pub fn valid_channel_id(id: &str) -> bool {
    id.len() == 24 && id.starts_with("UC") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Fetch a web page with the system's curl (HTTPS only, bounded time and size).
pub fn fetch(url: &str, timeout_s: u64) -> Result<String, String> {
    if !url.starts_with("https://www.youtube.com/") {
        return Err(format!("not a YouTube address: {url}"));
    }
    #[cfg(debug_assertions)]
    if let Some(answer) = replay(url) {
        return answer;
    }
    let (route, proxy_args) = crate::net::curl_args(url);
    let out = crate::net::other_program(&mut Command::new("/usr/bin/curl"))
        .args(&proxy_args)
        .args(["-fsSL", "--proto", "=https", "--max-filesize", "8000000", "--max-time"])
        .arg(timeout_s.to_string())
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("could not start curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let why = err.trim().strip_prefix("curl: ").unwrap_or(err.trim());
        if let Some(m) = crate::net::explain(&route, why) {
            return Err(format!("could not fetch {url}: {m}"));
        }
        return Err(format!(
            "could not fetch {url} ({}{}{why})",
            out.status,
            if why.is_empty() { "" } else { ": " }
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| "the page is not text".into())
}

/// Debug builds only: answers from the folder in <PREFIX>_FEED_REPLAY, never a real request (as ytsearch.rs). A channel
/// has <channel id>.xml, or <channel id>.fail with curl's words for a failure; every other one has feed.xml.
#[cfg(debug_assertions)]
fn replay(url: &str) -> Option<Result<String, String>> {
    let dir = std::path::PathBuf::from(std::env::var_os(crate::brand::env_var("FEED_REPLAY"))?);
    let id = url.rsplit('=').next().unwrap_or_default();
    if let Ok(why) = std::fs::read_to_string(dir.join(format!("{id}.fail"))) {
        return Some(Err(format!("could not fetch {url} ({})", why.trim())));
    }
    let own = dir.join(format!("{id}.xml"));
    let file = if own.exists() { own } else { dir.join("feed.xml") };
    Some(std::fs::read_to_string(file).map_err(|e| format!("no saved feed: {e}")))
}

/// The channel id behind a channel address: /channel/UC… directly, otherwise read from the channel page (an @handle,
/// /c/ or /user/ address).
pub fn channel_id_of(url: &str) -> Result<String, String> {
    let u = url.trim();
    if valid_channel_id(u) {
        return Ok(u.to_string());
    }
    let u = if let Some(h) = u.strip_prefix('@') {
        format!("https://www.youtube.com/@{h}")
    } else {
        u.to_string()
    };
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))
        .ok_or_else(|| format!("not a channel address: {u}"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !matches!(host, "www.youtube.com" | "youtube.com" | "m.youtube.com") {
        return Err(format!("not a YouTube channel address: {u}"));
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    if let Some(id) = path.strip_prefix("channel/") {
        let id = id.split('/').next().unwrap_or("");
        return if valid_channel_id(id) {
            Ok(id.to_string())
        } else {
            Err(format!("not a channel id: {id}"))
        };
    }
    let first = path.split('/').next().unwrap_or("");
    if !(first.starts_with('@') || first == "c" || first == "user") || path.is_empty() {
        return Err(format!("not a channel address: {u}"));
    }
    let page = fetch(&format!("https://www.youtube.com/{path}"), 20)?;
    id_in_page(&page).ok_or_else(|| "the channel page does not name its channel id".into())
}

/// The channel id in a channel page: its canonical link, else its metadata.
pub fn id_in_page(page: &str) -> Option<String> {
    for marker in [
        "<link rel=\"canonical\" href=\"https://www.youtube.com/channel/",
        "\"externalId\":\"",
        "\"channelId\":\"",
    ] {
        if let Some(i) = page.find(marker) {
            let id: String = page[i + marker.len()..].chars().take(24).collect();
            if valid_channel_id(&id) {
                return Some(id);
            }
        }
    }
    None
}

pub fn feed_url(channel_id: &str) -> String {
    format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}")
}

/// Read one channel's feed.
pub fn fetch_channel(channel_id: &str) -> Channel {
    let mut c = Channel {
        channel_id: channel_id.to_string(),
        title: None,
        error: None,
        videos: vec![],
    };
    if !valid_channel_id(channel_id) {
        c.error = Some(format!("not a channel id: {channel_id}"));
        return c;
    }
    match fetch(&feed_url(channel_id), 15) {
        // A web page in place of the feed (a consent or sign-in page) is not a channel without videos.
        Ok(xml) if !xml.contains("<feed") => c.error = Some("YouTube's answer is not a channel's feed".into()),
        Ok(xml) => {
            c.title = feed_title(&xml);
            c.videos = parse_feed(&xml, channel_id);
        }
        Err(e) => c.error = Some(e),
    }
    c
}

/// Read every channel's feed, four at a time.
pub fn fetch_all(channel_ids: &[String]) -> Vec<Channel> {
    let mut out = Vec::with_capacity(channel_ids.len());
    for chunk in channel_ids.chunks(4) {
        let handles: Vec<_> = chunk
            .iter()
            .cloned()
            .map(|id| std::thread::spawn(move || fetch_channel(&id)))
            .collect();
        out.extend(handles.into_iter().filter_map(|h| h.join().ok()));
    }
    out
}

/// How many of the channels asked for could not be loaded, and why (the reason most of them share, in plain words).
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub channels: usize,
    pub failed: usize,
    pub why: String,
}

impl Loaded {
    pub fn of(channels: &[Channel]) -> Loaded {
        let mut reasons: Vec<(String, usize)> = vec![];
        for why in channels.iter().filter_map(|c| c.error.as_deref()).map(plain) {
            match reasons.iter_mut().find(|r| r.0 == why) {
                Some(r) => r.1 += 1,
                None => reasons.push((why, 1)),
            }
        }
        Loaded {
            channels: channels.len(),
            failed: reasons.iter().map(|r| r.1).sum(),
            // Of reasons as frequent as each other, the first channel's.
            why: reasons.into_iter().rev().max_by_key(|r| r.1).map(|r| r.0).unwrap_or_default(),
        }
    }

    pub fn none(&self) -> bool {
        self.channels > 0 && self.failed == self.channels
    }

    /// "2 of 5 channels could not be loaded", or None when every one was.
    pub fn missing(&self) -> Option<String> {
        let s = if self.channels == 1 { "" } else { "s" };
        (self.failed > 0).then(|| format!("{} of {} channel{s} could not be loaded", self.failed, self.channels))
    }
}

/// Why a feed could not be fetched, for the window: without the address and curl's error numbers.
fn plain(error: &str) -> String {
    let Some(rest) = error.strip_prefix("could not fetch ").and_then(|r| r.split_once(' ')) else {
        return error.to_string();
    };
    let why = rest.1;
    if why.starts_with("the proxy ") {
        return why.to_string();
    }
    let curl = |code: &str| why.contains(&format!("({code}) "));
    if curl("6") || curl("7") {
        "no connection to YouTube".into()
    } else if curl("28") {
        "YouTube did not answer in time".into()
    } else if let Some((_, status)) = why.split_once("returned error: ") {
        format!("YouTube answered with error {}", status.trim_end_matches(')'))
    } else {
        why.trim_start_matches('(').trim_end_matches(')').to_string()
    }
}

/// Videos published in the last `days` days across channels, newest first, at most `limit`.
pub fn recent(channels: &[Channel], days: u32, limit: usize) -> Vec<FeedVideo> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() as i64;
    let since = now - i64::from(days) * 86_400;
    let mut v: Vec<FeedVideo> = channels
        .iter()
        .flat_map(|c| c.videos.iter().filter(|x| x.published_unix >= since).cloned())
        .collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.published_unix));
    v.truncate(limit);
    v
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let i = s.find(open)? + open.len();
    let j = s[i..].find(close)? + i;
    Some(&s[i..j])
}

/// The feed's own title (the channel name), from the part before the first entry.
pub fn feed_title(xml: &str) -> Option<String> {
    let head = xml.split("<entry>").next()?;
    between(head, "<title>", "</title>").map(unescape)
}

/// The videos in an Atom feed.
pub fn parse_feed(xml: &str, channel_id: &str) -> Vec<FeedVideo> {
    let channel = feed_title(xml).unwrap_or_default();
    xml.split("<entry>")
        .skip(1)
        .filter_map(|e| {
            let id = between(e, "<yt:videoId>", "</yt:videoId>")?.trim().to_string();
            let url = crate::link::canonical(&format!("https://www.youtube.com/watch?v={id}"))?;
            let published = between(e, "<published>", "</published>")?.trim().to_string();
            Some(FeedVideo {
                title: between(e, "<title>", "</title>").map(unescape).unwrap_or_default(),
                channel: between(e, "<name>", "</name>").map(unescape).unwrap_or_else(|| channel.clone()),
                channel_id: channel_id.to_string(),
                published_unix: unix_time(&published).unwrap_or(0),
                published,
                id,
                url,
            })
        })
        .collect()
}

/// XML text with its five named entities and numeric references decoded.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';').filter(|&j| j <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..j];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Seconds since 1970 from an RFC 3339 time such as 2026-11-24T17:49:58+00:00.
pub fn unix_time(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut secs = days * 86_400 + h * 3600 + mi * 60 + s;
    if !t.ends_with('Z') && t.len() >= 25 {
        let tz = &t[t.len() - 6..]; // "+01:00"
        let sign = match tz.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let off = tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60;
        secs -= sign * off;
    }
    Some(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns="http://www.w3.org/2005/Atom">
 <title>Blender</title>
 <entry>
  <yt:videoId>x-IFZHHKrW8</yt:videoId>
  <title>PAINT features &amp; Bye 2026! &#8212; #294</title>
  <author><name>Blender</name></author>
  <published>2026-11-24T17:49:58+00:00</published>
 </entry>
 <entry>
  <yt:videoId>not-a-video-id-at-all</yt:videoId>
  <title>bad</title>
  <published>2026-11-20T00:00:00+00:00</published>
 </entry>
</feed>"#;

    fn channel(error: Option<&str>) -> Channel {
        Channel {
            channel_id: "UCSMOQeBJ2RAnuFungnQOxLg".into(),
            title: None,
            error: error.map(str::to_string),
            videos: vec![],
        }
    }

    #[test]
    fn counts_the_channels_that_failed_and_says_why() {
        let gone = "could not fetch https://www.youtube.com/feeds/videos.xml?channel_id=x (exit status: 22: (22) The requested URL returned error: 404)";
        let offline = "could not fetch https://www.youtube.com/feeds/videos.xml?channel_id=x (exit status: 6: (6) Could not resolve host: www.youtube.com)";
        let l = Loaded::of(&[channel(None), channel(Some(gone)), channel(Some(offline)), channel(Some(offline))]);
        assert_eq!((l.failed, l.none(), l.why.as_str()), (3, false, "no connection to YouTube"));
        assert_eq!(l.missing().as_deref(), Some("3 of 4 channels could not be loaded"));
        let l = Loaded::of(&[channel(Some(gone)), channel(Some(offline))]);
        assert_eq!((l.none(), l.why.as_str()), (true, "YouTube answered with error 404"));
        let l = Loaded::of(&[channel(None)]);
        assert_eq!((l.none(), l.missing()), (false, None));
        assert!(!Loaded::of(&[]).none(), "no subscriptions is not a failure");
    }

    #[test]
    fn reasons_are_plain() {
        let of = |why: &str| plain(&format!("could not fetch https://www.youtube.com/x{why}"));
        assert_eq!(of(" (exit status: 28: (28) Operation timed out)"), "YouTube did not answer in time");
        assert_eq!(
            of(": the proxy http://proxy.example:1 from HTTPS_PROXY did not answer ((7) Failed to connect)"),
            "the proxy http://proxy.example:1 from HTTPS_PROXY did not answer ((7) Failed to connect)"
        );
        assert_eq!(plain("not a channel id: x"), "not a channel id: x");
    }

    #[test]
    fn parses_a_feed() {
        let v = parse_feed(FEED, "UCSMOQeBJ2RAnuFungnQOxLg");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].title, "PAINT features & Bye 2026! — #294");
        assert_eq!(v[0].url, "https://www.youtube.com/watch?v=x-IFZHHKrW8");
        assert_eq!(v[0].published_unix, 1_795_542_598);
        assert_eq!(feed_title(FEED).as_deref(), Some("Blender"));
    }

    #[test]
    fn times_with_offsets() {
        assert_eq!(unix_time("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(unix_time("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(unix_time("1969-12-31T19:00:00-05:00"), Some(0));
        assert_eq!(unix_time("2000-03-01T00:00:00Z"), Some(951_868_800));
    }

    #[test]
    fn channel_ids_and_addresses() {
        assert!(valid_channel_id("UCSMOQeBJ2RAnuFungnQOxLg"));
        assert!(!valid_channel_id("UCSMOQeBJ2RAnuFungnQOxL"));
        assert_eq!(
            channel_id_of("https://www.youtube.com/channel/UCSMOQeBJ2RAnuFungnQOxLg/videos").unwrap(),
            "UCSMOQeBJ2RAnuFungnQOxLg"
        );
        assert!(channel_id_of("https://example.com/@x").is_err());
        assert!(channel_id_of("https://www.youtube.com/watch?v=aqz-KE-bpKQ").is_err());
        let page = r#"<link rel="canonical" href="https://www.youtube.com/channel/UCSMOQeBJ2RAnuFungnQOxLg">"#;
        assert_eq!(id_in_page(page).as_deref(), Some("UCSMOQeBJ2RAnuFungnQOxLg"));
    }
}
