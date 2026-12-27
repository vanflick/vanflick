//! Search pages from YouTube's own search API (the one its web page uses), one request per page of about 20 videos,
//! fetched with the system's curl as a short-lived process and read as it arrives. The next page continues the
//! previous one with the continuation token YouTube returns, so a page costs one request however deep the list is.
//!
//! Measured against the extractor (docs/search.md): yt-dlp fetches a client config page before the first search page
//! and cannot continue a search, so its page n costs a new process and n + 1 requests, about 1.6 s and 72 MB for the
//! first page. Here a page is one request, about 0.4 s, and curl's 4 MB.
//!
//! Nothing routes around a refusal: an HTTP error (a rate limit or a bot check) is reported as it is, not retried and
//! not sent to the extractor instead.
use crate::rows::{Row, parse_count};
use serde::Deserialize;
use std::io::{BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
/// The web client's version, as yt-dlp sends it. YouTube accepts a version for many months; update it with yt-dlp's.
const CLIENT_VERSION: &str = "2.20260114.08.00";
const TIMEOUT_S: u64 = 20;

/// What to fetch: the first page of a query, or the page after a continuation token.
pub enum Want<'a> {
    /// A query, and YouTube's own search filter for it (`params`, base64; none: everything, Shorts included).
    Query(&'a str, Option<&'a str>),
    After(&'a str),
}

/// One page: its videos in YouTube's order, the token for the next page (None at the end), and what it cost.
pub struct Page {
    pub results: Vec<Row>,
    pub next: Option<String>,
    /// YouTube's visitor id for this session, sent back with the following pages as a browser would.
    pub visitor: Option<String>,
    pub ms: u128,
}

/// Why a page could not be read. `Shape` means the answer came but was not a search page: YouTube changed its format,
/// so the caller may fall back to the extractor. Everything else (HTTP errors included) is reported as it is.
#[derive(Debug)]
pub enum Error {
    Shape(String),
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Shape(s) | Error::Other(s) => f.write_str(s),
        }
    }
}

/// The request body for a first page or a continuation.
pub fn request_body(want: &Want) -> String {
    let context = serde_json::json!({"client": {"clientName": "WEB", "clientVersion": CLIENT_VERSION, "hl": "en"}});
    match want {
        Want::Query(q, None) => serde_json::json!({"context": context, "query": q}),
        Want::Query(q, Some(p)) => serde_json::json!({"context": context, "query": q, "params": p}),
        Want::After(t) => serde_json::json!({"context": context, "continuation": t}),
    }
    .to_string()
}

/// A continuation token as YouTube writes them (URL-safe or plain base64, sometimes percent-escaped).
pub fn valid_token(t: &str) -> bool {
    (16..=4096).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=%+/".contains(&b))
}

/// One request to YouTube at a time from the app's small lookups (search pages), so a burst never stacks curl
/// processes on a playing video.
static LANE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Wait for the lane and hold it for one request (search pages here, the table's details in enrich.rs).
pub fn lane() -> std::sync::MutexGuard<'static, ()> {
    LANE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Fetch one page. `cancel` stops it early. `background`: a video plays, so curl runs at background priority.
pub fn fetch(want: &Want, visitor: Option<&str>, cancel: Option<&AtomicBool>, background: bool) -> Result<Page, Error> {
    let other = Error::Other;
    if let Want::After(t) = want
        && !valid_token(t)
    {
        return Err(other("not a search cursor".into()));
    }
    let t0 = Instant::now();
    #[cfg(debug_assertions)]
    if let Some(page) = replay(want) {
        return page;
    }
    let _lane = lane();
    let mut cmd = Command::new("/usr/bin/curl");
    if background {
        crate::net::background(&mut cmd);
    }
    let (route, proxy_args) = crate::net::curl_args(ENDPOINT);
    crate::net::other_program(&mut cmd)
        .args(&proxy_args)
        .args([
            "-fsS",
            "--compressed",
            "--proto",
            "=https",
            "--max-filesize",
            "8000000",
            "--max-time",
        ])
        .arg(TIMEOUT_S.to_string())
        .args(["-H", "Content-Type: application/json", "-H", "X-YouTube-Client-Name: 1"])
        .args(["-H", &format!("X-YouTube-Client-Version: {CLIENT_VERSION}")])
        .args(["-H", "Origin: https://www.youtube.com"]);
    if let Some(v) = visitor.filter(|v| valid_token(v)) {
        cmd.args(["-H", &format!("X-Goog-Visitor-Id: {v}")]);
    }
    let mut child = cmd
        .args(["--data-binary", "@-", "--", ENDPOINT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| other(format!("could not start curl: {e}")))?;
    // The body (the query) goes in on standard input, never on the command line.
    let body = request_body(want);
    let mut stdin = child.stdin.take().expect("piped");
    let write_t = std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });
    let (out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    // Read as it arrives, keeping only the few fields used: the page is about 400 KB of JSON, the result a few KB.
    let parse_t = std::thread::spawn(move || serde_json::from_reader::<_, Response>(BufReader::with_capacity(32 * 1024, out)));
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if cancel.is_some_and(|c| c.load(Relaxed)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other("cancelled".into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(other(e.to_string())),
        }
    };
    let _ = write_t.join();
    let parsed = parse_t.join().map_err(|_| other("the search answer could not be read".into()))?;
    let err = err_t.join().unwrap_or_default();
    if !status.success() {
        let why = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").trim();
        let why = why.strip_prefix("curl: ").unwrap_or(why);
        if let Some(m) = crate::net::explain(&route, why) {
            return Err(other(format!("the search could not reach YouTube: {m}")));
        }
        return Err(other(format!("YouTube did not answer the search ({why})")));
    }
    let resp = parsed.map_err(|e| Error::Shape(format!("the search answer is not JSON: {e}")))?;
    let mut page = resp
        .into_page()
        .ok_or_else(|| Error::Shape("the answer is not a search page".into()))?;
    page.ms = t0.elapsed().as_millis();
    Ok(page)
}

/// Debug builds only: answers saved earlier, from the folder in <PREFIX>_SEARCH_REPLAY, so the list's paging can be
/// tried without asking YouTube again. `first.json` answers a query; a continuation token is answered by the file named
/// after its FNV-1a hash in hex.
#[cfg(debug_assertions)]
fn replay(want: &Want) -> Option<Result<Page, Error>> {
    let dir = std::path::PathBuf::from(std::env::var_os(crate::brand::env_var("SEARCH_REPLAY"))?);
    let name = match want {
        Want::Query(..) => "first".to_string(),
        Want::After(t) => format!(
            "{:016x}",
            t.bytes()
                .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
        ),
    };
    let Ok(f) = std::fs::File::open(dir.join(format!("{name}.json"))) else {
        return Some(Err(Error::Other(format!("no saved answer {name}.json")))); // never a real request instead
    };
    std::thread::sleep(Duration::from_millis(400)); // about a real request
    let r = serde_json::from_reader::<_, Response>(BufReader::new(f)).map_err(|e| Error::Shape(e.to_string()));
    Some(r.and_then(|r| r.into_page().ok_or_else(|| Error::Shape("not a search page".into()))))
}

// ---- The answer, reduced to what is read. Every other field is skipped while parsing, never kept.

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Response {
    response_context: Ctx,
    contents: Option<Contents>,
    on_response_received_commands: Vec<Cmd>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Ctx {
    visitor_data: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Contents {
    two_column_search_results_renderer: Option<TwoColumn>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TwoColumn {
    primary_contents: Primary,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Primary {
    section_list_renderer: Option<SectionList>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SectionList {
    contents: Vec<Section>,
}
/// Only an appended page counts. Other commands (a "reload" with another search's results) are skipped.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Cmd {
    append_continuation_items_action: Option<Append>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Append {
    continuation_items: Vec<Section>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Section {
    item_section_renderer: Option<ItemSection>,
    continuation_item_renderer: Option<ContinuationItem>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ItemSection {
    contents: Vec<Item>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Item {
    video_renderer: Option<Video>,
    /// The Shorts shelf: a grid of Shorts at its place in the results.
    grid_shelf_view_model: Option<Grid>,
    reel_shelf_renderer: Option<Reels>,
    shorts_lockup_view_model: Option<Short>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Grid {
    contents: Vec<Item>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Reels {
    items: Vec<Item>,
}
/// A Short in a shelf: its id, title, and views and age as one rounded line ("7.5K views · 1d ago").
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Short {
    entity_id: String,
    on_tap: OnTap,
    overlay_metadata: Overlay,
    accessibility_text: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct OnTap {
    innertube_command: Tap,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Tap {
    reel_watch_endpoint: Option<Reel>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Reel {
    video_id: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Overlay {
    primary_text: Content,
    secondary_text: Content,
    second_row: SecondRow,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SecondRow {
    metadata_parts: Vec<Part>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Part {
    text: Content,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Content {
    content: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ContinuationItem {
    continuation_endpoint: Endpoint,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Endpoint {
    continuation_command: Option<Token>,
    browse_endpoint: Option<Browse>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Token {
    token: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Browse {
    browse_id: Option<String>,
    canonical_base_url: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Video {
    video_id: String,
    title: Text,
    owner_text: Text,
    long_byline_text: Text,
    length_text: Text,
    view_count_text: Text,
    published_time_text: Text,
    badges: Vec<Badge>,
    owner_badges: Vec<Badge>,
    detailed_metadata_snippets: Vec<Snippet>,
    expandable_metadata: Option<Expandable>,
    upcoming_event_data: Option<Upcoming>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Snippet {
    snippet_text: Text,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Upcoming {
    start_time: Option<String>,
}
/// The chapters a search row shows.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Expandable {
    expandable_metadata_renderer: ExpandableInner,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExpandableInner {
    expanded_content: Expanded,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Expanded {
    horizontal_card_list_renderer: Cards,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Cards {
    cards: Vec<Card>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Card {
    macro_markers_list_item_renderer: Option<Marker>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Marker {
    title: Text,
    time_description: Text,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Text {
    simple_text: Option<String>,
    runs: Vec<TextRun>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TextRun {
    text: String,
    navigation_endpoint: Option<Endpoint>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Badge {
    metadata_badge_renderer: Option<BadgeInner>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BadgeInner {
    style: Option<String>,
    label: Option<String>,
}

impl Text {
    fn string(&self) -> Option<String> {
        let s = match &self.simple_text {
            Some(s) => s.clone(),
            None => self.runs.iter().map(|r| r.text.as_str()).collect(),
        };
        (!s.trim().is_empty()).then(|| s.trim().to_string())
    }
}

impl Response {
    /// None when the answer has neither a first page nor an appended page (not a search page).
    fn into_page(self) -> Option<Page> {
        let sections = match self.contents.and_then(|c| c.two_column_search_results_renderer) {
            Some(tc) => tc.primary_contents.section_list_renderer?.contents,
            None => {
                self.on_response_received_commands
                    .into_iter()
                    .find_map(|c| c.append_continuation_items_action)?
                    .continuation_items
            }
        };
        let mut results = Vec::new();
        let mut next = None;
        for s in sections {
            if let Some(is) = s.item_section_renderer {
                for i in is.contents {
                    i.collect(&mut results);
                }
            }
            if let Some(t) = s
                .continuation_item_renderer
                .and_then(|c| c.continuation_endpoint.continuation_command)
            {
                next = t.token.filter(|t| valid_token(t));
            }
        }
        Some(Page {
            results,
            next,
            visitor: self.response_context.visitor_data,
            ms: 0,
        })
    }
}

impl Item {
    /// The videos and Shorts in this item, in YouTube's order. Channels, playlists and the "People also watched" shelves
    /// are not results of the search and are left out.
    fn collect(self, out: &mut Vec<Row>) {
        if let Some(v) = self.video_renderer.and_then(Video::into_row) {
            out.push(v);
        }
        if let Some(s) = self.shorts_lockup_view_model.and_then(Short::into_row) {
            out.push(s);
        }
        for i in self.grid_shelf_view_model.map(|g| g.contents).unwrap_or_default() {
            i.collect(out);
        }
        for i in self.reel_shelf_renderer.map(|r| r.items).unwrap_or_default() {
            i.collect(out);
        }
    }
}

fn valid_id(id: &str) -> bool {
    crate::link::canonical(&format!("https://www.youtube.com/watch?v={id}")).is_some()
}

fn boxed(s: Option<String>) -> Option<Box<str>> {
    s.map(String::into_boxed_str)
}

impl Video {
    fn into_row(self) -> Option<Row> {
        if !valid_id(&self.video_id) {
            return None;
        }
        let owner = if self.owner_text.runs.is_empty() {
            &self.long_byline_text
        } else {
            &self.owner_text
        };
        let browse = owner
            .runs
            .first()
            .and_then(|r| r.navigation_endpoint.as_ref()?.browse_endpoint.as_ref());
        let channel_id = browse.and_then(|b| b.browse_id.clone());
        let handle = browse
            .and_then(|b| b.canonical_base_url.as_deref()?.strip_prefix("/").map(str::to_string))
            .filter(|h| h.starts_with('@'));
        let style = |b: &Badge| b.metadata_badge_renderer.as_ref().and_then(|m| m.style.clone()).unwrap_or_default();
        let live = self.badges.iter().any(|b| style(b) == "BADGE_STYLE_TYPE_LIVE_NOW");
        let verified = self.owner_badges.iter().any(|b| style(b).starts_with("BADGE_STYLE_TYPE_VERIFIED"));
        let badges: Vec<String> = self
            .badges
            .iter()
            .filter_map(|b| b.metadata_badge_renderer.as_ref()?.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        let views_text = self.view_count_text.string().unwrap_or_default();
        let (views, watching) = if live || views_text.contains("watching") {
            (None, parse_count(&views_text).map(|c| c.0))
        } else {
            (parse_count(&views_text).map(|c| c.0), None)
        };
        let chapters: Vec<String> = self
            .expandable_metadata
            .map(|e| e.expandable_metadata_renderer.expanded_content.horizontal_card_list_renderer.cards)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| {
                let m = c.macro_markers_list_item_renderer?;
                let title = m.title.string()?;
                Some(match m.time_description.string() {
                    Some(t) => format!("{t} {title}"),
                    None => title,
                })
            })
            .collect();
        let snippet: Vec<String> = self
            .detailed_metadata_snippets
            .iter()
            .filter_map(|s| s.snippet_text.string())
            .collect();
        Some(Row {
            title: self.title.string().unwrap_or_default().into(),
            channel: boxed(owner.string()),
            channel_id: boxed(channel_id),
            handle: boxed(handle),
            verified: Some(verified),
            duration_s: self.length_text.string().and_then(|t| seconds(&t)).map(|s| s as u32),
            views,
            watching,
            live,
            upcoming: self.upcoming_event_data.and_then(|u| u.start_time?.parse().ok()),
            age: boxed(self.published_time_text.string()),
            snippet: boxed((!snippet.is_empty()).then(|| snippet.join(" "))),
            badges: badges.join("\n").into(),
            chapters: chapters.join("\n").into(),
            id: self.video_id.into(),
            ..Default::default()
        })
    }
}

impl Short {
    fn into_row(self) -> Option<Row> {
        let id = match self.on_tap.innertube_command.reel_watch_endpoint {
            Some(r) if !r.video_id.is_empty() => r.video_id,
            _ => self.entity_id.strip_prefix("shorts-shelf-item-")?.to_string(),
        };
        if !valid_id(&id) {
            return None;
        }
        let o = self.overlay_metadata;
        // "7.5K views · 1d ago" (newer pages), or "7.5K views" alone.
        let line = o
            .second_row
            .metadata_parts
            .into_iter()
            .map(|p| p.text.content)
            .collect::<Vec<_>>()
            .join(" · ");
        let line = if line.is_empty() { o.secondary_text.content } else { line };
        let mut parts = line.split(" · ");
        let views = parts.next().and_then(parse_count);
        let age = parts.next().map(str::trim).filter(|a| !a.is_empty()).map(str::to_string);
        // The accessibility text has the same as words: "<title>, 7.5 thousand views, 1 day ago - play Short".
        let age = age.or_else(|| {
            let t = self.accessibility_text.strip_suffix(" - play Short")?;
            t.rsplit(", ").next().filter(|a| a.ends_with(" ago")).map(str::to_string)
        });
        Some(Row {
            title: o.primary_text.content.trim().into(),
            views: views.map(|v| v.0),
            views_rounded: views.is_some_and(|v| v.1),
            short: true,
            age: boxed(age),
            id: id.into(),
            ..Default::default()
        })
    }
}

/// "1:23:45" or "4:05" in seconds.
pub fn seconds(t: &str) -> Option<f64> {
    let mut s = 0u64;
    for part in t.trim().split(':') {
        s = s * 60 + part.parse::<u64>().ok()?;
    }
    Some(s as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str, title: &str, extra: &str) -> String {
        format!(
            r#"{{"videoRenderer": {{"videoId": "{id}", "title": {{"runs": [{{"text": "{title}"}}]}},
                "ownerText": {{"runs": [{{"text": "A Channel", "navigationEndpoint": {{"browseEndpoint": {{"browseId": "UCaaaaaaaaaaaaaaaaaaaaaa", "canonicalBaseUrl": "/@AChannel"}}}}}}]}},
                "thumbnail": {{"thumbnails": [{{"url": "x", "width": 1}}]}} {extra}}}}}"#
        )
    }

    fn page(items: &str) -> Page {
        let j = format!(
            r#"{{"responseContext": {{"visitorData": "Cgt2aXNpdG9yaWQxMjM%3D"}}, "estimatedResults": "100",
               "contents": {{"twoColumnSearchResultsRenderer": {{"primaryContents": {{"sectionListRenderer": {{"contents": [
                 {{"itemSectionRenderer": {{"contents": [{items}]}}}},
                 {{"continuationItemRenderer": {{"trigger": "CONTINUATION_TRIGGER_ON_ITEM_SHOWN",
                   "continuationEndpoint": {{"continuationCommand": {{"token": "EpMDEgZtYWhsZXIa_next-page"}}}}}}}}]}}}}}}}}}}"#
        );
        serde_json::from_str::<Response>(&j).unwrap().into_page().unwrap()
    }

    #[test]
    fn first_page_videos_and_next_token() {
        let items = [
            video("aaaaaaaaaaa", "One", r#", "lengthText": {"simpleText": "1:02:03"}, "viewCountText": {"simpleText": "1,234 views"}"#),
            r#"{"shelfRenderer": {"title": {"simpleText": "People also watched"}, "content": {"verticalListRenderer": {"items": [{"videoRenderer": {"videoId": "zzzzzzzzzzz"}}]}}}}"#.to_string(),
            r#"{"channelRenderer": {"channelId": "UCbbbbbbbbbbbbbbbbbbbbbb"}}"#.to_string(),
            video(
                "bbbbbbbbbbb",
                "Two",
                r#", "viewCountText": {"runs": [{"text": "197"}, {"text": " watching"}]}, "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE"}}]"#,
            ),
        ]
        .join(",");
        let p = page(&items);
        assert_eq!(p.results.len(), 2, "shelves of other videos and channels are not results");
        let one = &p.results[0];
        assert_eq!(&*one.title, "One");
        assert_eq!(one.duration_s, Some(3723));
        assert_eq!(one.views, Some(1234));
        assert_eq!(one.channel.as_deref(), Some("A Channel"));
        assert_eq!(one.channel_id.as_deref(), Some("UCaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(one.handle.as_deref(), Some("@AChannel"));
        assert_eq!(one.url(), "https://www.youtube.com/watch?v=aaaaaaaaaaa");
        let two = &p.results[1];
        assert!(two.live && two.views.is_none() && two.duration_s.is_none());
        assert_eq!(two.watching, Some(197));
        assert_eq!(&*two.badges, "LIVE");
        assert_eq!(p.next.as_deref(), Some("EpMDEgZtYWhsZXIa_next-page"));
        assert_eq!(p.visitor.as_deref(), Some("Cgt2aXNpdG9yaWQxMjM%3D"));
    }

    #[test]
    fn the_free_fields_of_a_search_row() {
        let extra = r#", "publishedTimeText": {"simpleText": "11 hours ago"},
            "viewCountText": {"simpleText": "2,027 views"},
            "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_SIMPLE", "label": "New"}}, {"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_SIMPLE", "label": "4K"}}],
            "ownerBadges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_VERIFIED", "tooltip": "Verified"}}],
            "detailedMetadataSnippets": [{"snippetText": {"runs": [{"text": "A walk through "}, {"text": "the city"}, {"text": " at night ..."}]}}],
            "expandableMetadata": {"expandableMetadataRenderer": {"expandedContent": {"horizontalCardListRenderer": {"cards": [
                {"macroMarkersListItemRenderer": {"title": {"runs": [{"text": "Intro"}]}, "timeDescription": {"runs": [{"text": "0:00"}]}}},
                {"macroMarkersListItemRenderer": {"title": {"runs": [{"text": "Station"}]}, "timeDescription": {"runs": [{"text": "4:10"}]}}}]}}}}"#;
        let up = r#", "upcomingEventData": {"startTime": "1798400000"}"#;
        let p = page(&[video("aaaaaaaaaaa", "Walk", extra), video("bbbbbbbbbbb", "Soon", up)].join(","));
        let r = &p.results[0];
        assert_eq!(r.age.as_deref(), Some("11 hours ago"));
        assert_eq!(r.views, Some(2027));
        assert_eq!(&*r.badges, "New\n4K");
        assert_eq!(r.verified, Some(true));
        assert_eq!(r.snippet.as_deref(), Some("A walk through the city at night ..."));
        assert_eq!(&*r.chapters, "0:00 Intro\n4:10 Station");
        assert_eq!(p.results[1].verified, Some(false));
        assert_eq!(p.results[1].upcoming, Some(1798400000));
    }

    #[test]
    fn shorts_in_a_shelf_keep_their_place() {
        let short = |id: &str, title: &str, line: &str| {
            format!(
                r#"{{"shortsLockupViewModel": {{"entityId": "shorts-shelf-item-{id}", "accessibilityText": "{title}, 7.5 thousand views, 1 day ago - play Short",
                    "onTap": {{"innertubeCommand": {{"reelWatchEndpoint": {{"videoId": "{id}"}}}}}},
                    "overlayMetadata": {{"primaryText": {{"content": "{title}"}}, "secondRow": {{"metadataParts": [{{"text": {{"content": "{line}"}}}}]}}}}}}}}"#
            )
        };
        let shelf = format!(
            r#"{{"gridShelfViewModel": {{"header": {{"sectionHeaderViewModel": {{"headline": {{"content": "Shorts"}}}}}}, "contents": [{}, {}]}}}}"#,
            short("sssssssss01", "Short one", "7.5K views · 1d ago"),
            short("sssssssss02", "Short two", "21 views")
        );
        let items = [video("aaaaaaaaaaa", "Before", ""), shelf, video("bbbbbbbbbbb", "After", "")].join(",");
        let p = page(&items);
        let ids: Vec<&str> = p.results.iter().map(|r| &*r.id).collect();
        assert_eq!(ids, ["aaaaaaaaaaa", "sssssssss01", "sssssssss02", "bbbbbbbbbbb"]);
        let s = &p.results[1];
        assert!(s.short && s.views_rounded);
        assert_eq!(s.views, Some(7500));
        assert_eq!(s.age.as_deref(), Some("1d ago"));
        assert_eq!(&*s.title, "Short one");
        let s2 = &p.results[2];
        assert_eq!((s2.views, s2.views_rounded), (Some(21), false));
        assert_eq!(
            s2.age.as_deref(),
            Some("1 day ago"),
            "from the accessibility text when the line has no age"
        );
    }

    #[test]
    fn continuation_page_skips_reload_commands_and_ends() {
        // A "reload" command carries another search's page; only the appended items count. No token: the end.
        let j = format!(
            r#"{{"onResponseReceivedCommands": [
                 {{"reloadContinuationItemsCommand": {{"continuationItems": [{{"itemSectionRenderer": {{"contents": [{}]}}}}]}}}},
                 {{"appendContinuationItemsAction": {{"continuationItems": [{{"itemSectionRenderer": {{"contents": [{}]}}}}]}}}}]}}"#,
            video("ccccccccccc", "Reloaded", ""),
            video("ddddddddddd", "Appended", "")
        );
        let p = serde_json::from_str::<Response>(&j).unwrap().into_page().unwrap();
        assert_eq!(p.results.iter().map(|r| &*r.title).collect::<Vec<_>>(), ["Appended"]);
        assert!(p.next.is_none());
    }

    #[test]
    fn other_answers_are_not_pages() {
        assert!(
            serde_json::from_str::<Response>(r#"{"error": {"code": 400}}"#)
                .unwrap()
                .into_page()
                .is_none()
        );
    }

    #[test]
    fn bodies_tokens_and_numbers() {
        let b: serde_json::Value = serde_json::from_str(&request_body(&Want::Query("a \"b\"", None))).unwrap();
        assert_eq!(b["query"], "a \"b\"");
        assert!(b.get("params").is_none(), "no filter: Shorts are results too");
        let b: serde_json::Value = serde_json::from_str(&request_body(&Want::Query("a", Some("EgIQAQ%3D%3D")))).unwrap();
        assert_eq!(b["params"], "EgIQAQ%3D%3D");
        let b: serde_json::Value = serde_json::from_str(&request_body(&Want::After("EpMDEgZtYWhsZXIa_next"))).unwrap();
        assert_eq!(b["continuation"], "EpMDEgZtYWhsZXIa_next");
        assert!(b.get("query").is_none());
        assert!(valid_token("EpMDEgZtYWhsZXIa_next-page%3D"));
        assert!(!valid_token("short") && !valid_token("EpMDEgZtYWhsZXIa next") && !valid_token("EpMDEgZtYWhsZXIa\"\\n"));
        assert_eq!(seconds("4:05"), Some(245.0));
        assert_eq!(seconds("LIVE"), None);
    }
}
