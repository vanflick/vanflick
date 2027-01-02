//! Subscriptions without an account: each channel's public feed (YouTube's Atom feed of its latest videos), fetched with
//! the system's `curl` as a short-lived process. Channels live in the settings folder, one file per channel in
//! `channels.d/`, written by `add channel`; the app only reads them. What each feed gave when it last loaded is kept in the
//! app's data folder (`new-videos.json`), so a day on which YouTube answers with errors still has a list (docs/feed.md).
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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
    /// Its videos are those of an earlier answer, from then (seconds since 1970).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_from: Option<i64>,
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
    // The test counts what was asked for.
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("asked.txt")) {
        let _ = std::io::Write::write_all(&mut f, format!("{id}\n").as_bytes());
    }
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
        kept_from: None,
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

/// Read every channel's feed, four at a time. When all four fail for a reason that has nothing to do with the channel (no
/// connection, YouTube's own errors), the others are not asked: they would fail too, and only add to the load.
pub fn fetch_all(channel_ids: &[String]) -> Vec<Channel> {
    let mut out: Vec<Channel> = Vec::with_capacity(channel_ids.len());
    for chunk in channel_ids.chunks(4) {
        let last = &out[out.len().saturating_sub(4)..];
        if !last.is_empty() && last.iter().all(Channel::youtubes_trouble) {
            let why = format!("{NOT_ASKED}{}", plain(last[0].error.as_deref().unwrap_or_default()));
            out.extend(channel_ids[out.len()..].iter().map(|id| Channel {
                channel_id: id.clone(),
                title: None,
                error: Some(why.clone()),
                kept_from: None,
                videos: vec![],
            }));
            break;
        }
        let handles: Vec<_> = chunk
            .iter()
            .cloned()
            .map(|id| std::thread::spawn(move || fetch_channel(&id)))
            .collect();
        out.extend(handles.into_iter().filter_map(|h| h.join().ok()));
    }
    out
}

const NOT_ASKED: &str = "not asked, since those before it failed: ";

impl Channel {
    /// It failed, and not because of the channel: worth asking again later.
    pub fn youtubes_trouble(&self) -> bool {
        self.error.as_deref().is_some_and(|e| {
            let why = plain(e);
            why.starts_with("no connection")
                || why.starts_with("YouTube did not answer")
                || why.starts_with("the proxy ")
                || ["error 403", "error 429", "error 5"].iter().any(|s| why.contains(s))
        })
    }
}

/// The app's file with each channel's videos as its feed last gave them.
pub fn kept_path() -> PathBuf {
    crate::settings::data_dir().join("new-videos.json")
}

const KEPT_VERSION: u64 = 1;

/// The kept answers by channel id; nothing when there is no file, or none this version can read.
fn read_kept(path: &Path) -> Value {
    let v: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if v["version"] == KEPT_VERSION {
        v["channels"].clone()
    } else {
        Value::Null
    }
}

/// A channel as it was kept: its name, its videos and when they were read.
fn from_kept(id: &str, all: &Value) -> Option<Channel> {
    let k = all.get(id)?;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let videos = k["videos"].as_array()?.iter().filter_map(|v| {
        let (id_, published) = (text(&v[0]), text(&v[3]));
        Some(FeedVideo {
            url: crate::link::canonical(&format!("https://www.youtube.com/watch?v={id_}"))?,
            id: id_,
            title: text(&v[1]),
            channel: text(&v[2]),
            channel_id: id.to_string(),
            published_unix: unix_time(&published).unwrap_or(0),
            published,
        })
    });
    Some(Channel {
        channel_id: id.to_string(),
        title: k["title"].as_str().map(str::to_string),
        error: None,
        kept_from: Some(k["at"].as_i64()?),
        videos: videos.collect(),
    })
}

/// These channels' videos: their feeds (of `only` these, when given), and for a feed that fails what it last gave. What
/// loaded is kept for the next time. Err: the file could not be written.
pub fn load(path: &Path, ids: &[String], only: Option<&[String]>) -> (Vec<Channel>, Result<(), String>) {
    let asked: Vec<String> = ids.iter().filter(|i| only.is_none_or(|o| o.contains(i))).cloned().collect();
    let mut channels = fetch_all(&asked);
    let loaded = channels.iter().any(|c| c.error.is_none());
    let old = if asked.len() < ids.len() || channels.iter().any(|c| c.error.is_some()) {
        read_kept(path)
    } else {
        Value::Null
    };
    for c in channels.iter_mut().filter(|c| c.error.is_some()) {
        if let Some(k) = from_kept(&c.channel_id, &old) {
            (c.title, c.videos, c.kept_from) = (k.title, k.videos, k.kept_from);
        }
    }
    channels.extend(ids.iter().filter(|i| !asked.contains(i)).filter_map(|i| from_kept(i, &old)));
    let kept = if loaded { write_kept(path, &channels) } else { Ok(()) };
    (channels, kept)
}

fn write_kept(path: &Path, channels: &[Channel]) -> Result<(), String> {
    let now = crate::rows::now_unix();
    let of = |c: &Channel| {
        let v: Vec<Value> = c.videos.iter().map(|v| json!([v.id, v.title, v.channel, v.published])).collect();
        json!({"at": c.kept_from.unwrap_or(now), "title": c.title, "videos": v})
    };
    let all: serde_json::Map<String, Value> = channels
        .iter()
        .filter(|c| c.error.is_none() || c.kept_from.is_some())
        .map(|c| (c.channel_id.clone(), of(c)))
        .collect();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    // The command line writes it too, so each process has a temporary file of its own.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let text = json!({"version": KEPT_VERSION, "channels": all}).to_string();
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// How long to wait before asking again after the first failure, the second, and so on; after the last one only New Videos
/// itself asks. Debug builds take other pauses from <PREFIX>_FEED_PAUSES ("1,2": seconds).
pub fn pause_after(failures: usize) -> Option<Duration> {
    #[cfg(debug_assertions)]
    if let Ok(t) = std::env::var(crate::brand::env_var("FEED_PAUSES")) {
        return t.split(',').nth(failures)?.trim().parse().ok().map(Duration::from_secs_f64);
    }
    [5, 15, 45, 120, 360].get(failures).map(|m| Duration::from_secs(m * 60))
}

/// How many of the channels asked for could not be loaded, and why (the reason most of them share, in plain words).
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub channels: usize,
    pub failed: usize,
    pub why: String,
    /// When the videos listed for a channel that failed were read, the oldest of them; None: there are none.
    pub kept_from: Option<i64>,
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
            kept_from: channels
                .iter()
                .filter(|c| c.error.is_some() && !c.videos.is_empty())
                .filter_map(|c| c.kept_from)
                .min(),
        }
    }

    pub fn none(&self) -> bool {
        self.channels > 0 && self.failed == self.channels
    }

    /// "2 of 5 channels could not be loaded", or None when every one was.
    pub fn missing(&self) -> Option<String> {
        let s = if self.channels == 1 { "" } else { "s" };
        let kept = if self.kept_from.is_some() {
            " (what they had before is listed)"
        } else {
            ""
        };
        (self.failed > 0).then(|| format!("{} of {} channel{s} could not be loaded{kept}", self.failed, self.channels))
    }
}

/// Why a feed could not be fetched, for the window: without the address and curl's error numbers.
fn plain(error: &str) -> String {
    let error = error.strip_prefix(NOT_ASKED).unwrap_or(error);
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
            kept_from: None,
            videos: vec![],
        }
    }

    #[test]
    fn a_feed_that_fails_keeps_what_it_had() {
        let dir = std::env::temp_dir().join(format!("vf-feed-test-{}", std::process::id()));
        let path = dir.join("new-videos.json");
        let id = "UCSMOQeBJ2RAnuFungnQOxLg";
        let good = Channel {
            title: Some("Blender".into()),
            videos: parse_feed(FEED, id),
            ..channel(None)
        };
        write_kept(&path, &[good]).unwrap();
        let k = from_kept(id, &read_kept(&path)).unwrap();
        assert_eq!((k.videos.len(), k.title.as_deref()), (1, Some("Blender")));
        assert_eq!(k.videos[0].published_unix, 1_795_542_598);
        assert_eq!(k.videos[0].title, "PAINT features & Bye 2026! — #294");
        let l = Loaded::of(&[Channel {
            error: Some("x".into()),
            ..k
        }]);
        assert!(l.none() && l.kept_from.is_some());
        assert_eq!(
            l.missing().unwrap(),
            "1 of 1 channel could not be loaded (what they had before is listed)"
        );
        // Another version's file is no list, and no error.
        std::fs::write(&path, r#"{"version": 99, "channels": {}}"#).unwrap();
        assert_eq!(read_kept(&path), Value::Null);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_youtubes_own_trouble_is_asked_again() {
        let e =
            |why: &str| channel(Some(&format!("could not fetch https://www.youtube.com/x (exit status: 22: {why})"))).youtubes_trouble();
        assert!(e("(22) The requested URL returned error: 503"));
        assert!(e("(22) The requested URL returned error: 429"));
        assert!(e("(6) Could not resolve host: www.youtube.com"));
        assert!(!e("(22) The requested URL returned error: 404"), "the channel is gone");
        assert!(!channel(Some("not a channel id: x")).youtubes_trouble());
        assert!(!channel(None).youtubes_trouble());
        assert_eq!(
            plain(&format!("{NOT_ASKED}YouTube answered with error 503")),
            "YouTube answered with error 503"
        );
        let p: Vec<_> = (0..6).map(pause_after).collect();
        assert!(p[..5].windows(2).all(|w| w[0] < w[1]) && p[5].is_none(), "{p:?}");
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
