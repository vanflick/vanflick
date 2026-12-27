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
use crate::extractor::SearchResult;
use serde::Deserialize;
use std::io::{BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
/// The web client's version, as yt-dlp sends it. YouTube accepts a version for many months; update it with yt-dlp's.
const CLIENT_VERSION: &str = "2.20260114.08.00";
/// YouTube's search filter for videos only (yt-dlp's `ytsearch` sends the same).
const VIDEOS_ONLY: &str = "EgIQAfABAQ==";
const TIMEOUT_S: u64 = 20;

/// What to fetch: the first page of a query, or the page after a continuation token.
pub enum Want<'a> {
    Query(&'a str),
    After(&'a str),
}

/// One page: its videos in YouTube's order, the token for the next page (None at the end), and what it cost.
pub struct Page {
    pub results: Vec<SearchResult>,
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
        Want::Query(q) => serde_json::json!({"context": context, "query": q, "params": VIDEOS_ONLY}),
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
    let _lane = LANE.lock().unwrap_or_else(|e| e.into_inner());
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
        Want::Query(_) => "first".to_string(),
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
    badges: Vec<Badge>,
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
                results.extend(
                    is.contents
                        .into_iter()
                        .filter_map(|i| i.video_renderer)
                        .filter_map(Video::into_result),
                );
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

impl Video {
    fn into_result(self) -> Option<SearchResult> {
        let url = crate::link::canonical(&format!("https://www.youtube.com/watch?v={}", self.video_id))?;
        let owner = if self.owner_text.runs.is_empty() {
            &self.long_byline_text
        } else {
            &self.owner_text
        };
        let channel_id = owner
            .runs
            .first()
            .and_then(|r| r.navigation_endpoint.as_ref()?.browse_endpoint.as_ref()?.browse_id.clone());
        let live = self
            .badges
            .iter()
            .any(|b| b.metadata_badge_renderer.as_ref().and_then(|m| m.style.as_deref()) == Some("BADGE_STYLE_TYPE_LIVE_NOW"));
        let views_text = self.view_count_text.string().unwrap_or_default();
        Some(SearchResult {
            title: self.title.string().unwrap_or_default(),
            channel: owner.string(),
            channel_id,
            duration_s: self.length_text.string().and_then(|t| seconds(&t)),
            views: if live { None } else { count(&views_text) },
            live,
            id: self.video_id,
            url,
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

/// "1,234,567 views" as 1234567; "No views" as 0; None without a number.
pub fn count(t: &str) -> Option<u64> {
    if t.starts_with("No ") {
        return Some(0);
    }
    let digits: String = t.split_whitespace().next()?.chars().filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str, title: &str, extra: &str) -> String {
        format!(
            r#"{{"videoRenderer": {{"videoId": "{id}", "title": {{"runs": [{{"text": "{title}"}}]}},
                "ownerText": {{"runs": [{{"text": "A Channel", "navigationEndpoint": {{"browseEndpoint": {{"browseId": "UCaaaaaaaaaaaaaaaaaaaaaa"}}}}}}]}},
                "thumbnail": {{"thumbnails": [{{"url": "x", "width": 1}}]}} {extra}}}}}"#
        )
    }

    #[test]
    fn first_page_videos_and_next_token() {
        let items = [
            video("aaaaaaaaaaa", "One", r#", "lengthText": {"simpleText": "1:02:03"}, "viewCountText": {"simpleText": "1,234 views"}"#),
            r#"{"shelfRenderer": {"title": {"simpleText": "Shorts"}}}"#.to_string(),
            video(
                "bbbbbbbbbbb",
                "Two",
                r#", "viewCountText": {"runs": [{"text": "197"}, {"text": " watching"}]}, "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_LIVE_NOW"}}]"#,
            ),
        ]
        .join(",");
        let j = format!(
            r#"{{"responseContext": {{"visitorData": "Cgt2aXNpdG9yaWQxMjM%3D"}}, "estimatedResults": "100",
               "contents": {{"twoColumnSearchResultsRenderer": {{"primaryContents": {{"sectionListRenderer": {{"contents": [
                 {{"itemSectionRenderer": {{"contents": [{items}]}}}},
                 {{"continuationItemRenderer": {{"trigger": "CONTINUATION_TRIGGER_ON_ITEM_SHOWN",
                   "continuationEndpoint": {{"continuationCommand": {{"token": "EpMDEgZtYWhsZXIa_next-page"}}}}}}}}]}}}}}}}}}}"#
        );
        let r: Response = serde_json::from_str(&j).unwrap();
        let p = r.into_page().unwrap();
        assert_eq!(p.results.len(), 2);
        assert_eq!(p.results[0].title, "One");
        assert_eq!(p.results[0].duration_s, Some(3723.0));
        assert_eq!(p.results[0].views, Some(1234));
        assert_eq!(p.results[0].channel.as_deref(), Some("A Channel"));
        assert_eq!(p.results[0].channel_id.as_deref(), Some("UCaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(p.results[0].url, "https://www.youtube.com/watch?v=aaaaaaaaaaa");
        assert!(p.results[1].live && p.results[1].views.is_none() && p.results[1].duration_s.is_none());
        assert_eq!(p.next.as_deref(), Some("EpMDEgZtYWhsZXIa_next-page"));
        assert_eq!(p.visitor.as_deref(), Some("Cgt2aXNpdG9yaWQxMjM%3D"));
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
        assert_eq!(p.results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Appended"]);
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
        let b: serde_json::Value = serde_json::from_str(&request_body(&Want::Query("a \"b\""))).unwrap();
        assert_eq!(b["query"], "a \"b\"");
        assert_eq!(b["params"], VIDEOS_ONLY);
        let b: serde_json::Value = serde_json::from_str(&request_body(&Want::After("EpMDEgZtYWhsZXIa_next"))).unwrap();
        assert_eq!(b["continuation"], "EpMDEgZtYWhsZXIa_next");
        assert!(b.get("query").is_none());
        assert!(valid_token("EpMDEgZtYWhsZXIa_next-page%3D"));
        assert!(!valid_token("short") && !valid_token("EpMDEgZtYWhsZXIa next") && !valid_token("EpMDEgZtYWhsZXIa\"\\n"));
        assert_eq!(seconds("4:05"), Some(245.0));
        assert_eq!(seconds("LIVE"), None);
        assert_eq!(count("6,147,364 views"), Some(6147364));
        assert_eq!(count("No views"), Some(0));
        assert_eq!(count(""), None);
    }
}
