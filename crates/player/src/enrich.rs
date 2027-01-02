//! The details of a listed video, fetched after the row is listed: three small InnerTube requests through the system's
//! curl, each asking only for the fields it reads (an `X-Goog-FieldMask` header), never through yt-dlp.
//!
//! - **details:** `player` with the WEB client: publish date and time to the second, likes, category, live start and
//!   end, Shorts, tags, the original title, the full description, and the channel, which a Shorts shelf does not give
//!   (about 1.4 KB).
//! - **social:** `next`: the comment count and the channel's subscribers, both rounded as YouTube shows them, and
//!   whether the channel is verified.
//! - **streams:** `player` with the IOS client: caption languages, the formats' heights, frame rates and codecs, and the
//!   sound tracks' languages with the mark of the original (the WEB client's answer has no formats or captions).
//!   Only metadata is read: no stream address is asked for or kept.
//!
//! A refusal (HTTP 429 or 403, a bot check, Google's "sorry" page) stops all fetching and is reported; nothing retries
//! around it or switches to another client to get past it. The scheduler (app.rs) runs one request at a time, within a
//! shared budget (`Budget`), at background priority while a video plays.
use crate::rows::{self, Details, Row, Social, Source, Streams, parse_count, parse_rfc3339};
use crate::table::Table;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const PLAYER: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const NEXT: &str = "https://www.youtube.com/youtubei/v1/next?prettyPrint=false";
const WEB_VERSION: &str = "2.20260114.08.00";
/// yt-dlp's IOS client, as its source lists it; update with yt-dlp's.
const IOS_VERSION: &str = "21.26.4";
const IOS_AGENT: &str = "com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const TIMEOUT_S: u64 = 20;

const DETAILS_MASK: &str = "playabilityStatus.status,playabilityStatus.reason,videoDetails.videoId,videoDetails.title,\
videoDetails.lengthSeconds,videoDetails.keywords,videoDetails.shortDescription,videoDetails.viewCount,\
videoDetails.isLiveContent,videoDetails.isLive,videoDetails.author,videoDetails.channelId,\
microformat.playerMicroformatRenderer.ownerProfileUrl,microformat.playerMicroformatRenderer.publishDate,\
microformat.playerMicroformatRenderer.uploadDate,microformat.playerMicroformatRenderer.likeCount,\
microformat.playerMicroformatRenderer.category,microformat.playerMicroformatRenderer.isShortsEligible,\
microformat.playerMicroformatRenderer.liveBroadcastDetails";
const SOCIAL_MASK: &str = "contents.twoColumnWatchNextResults.results.results.contents.videoSecondaryInfoRenderer.owner.\
videoOwnerRenderer.subscriberCountText,contents.twoColumnWatchNextResults.results.results.contents.\
videoSecondaryInfoRenderer.owner.videoOwnerRenderer.badges.metadataBadgeRenderer.style,engagementPanels.engagementPanelSectionListRenderer.panelIdentifier,\
engagementPanels.engagementPanelSectionListRenderer.header.engagementPanelTitleHeaderRenderer.contextualInfo";
const STREAMS_MASK: &str = "playabilityStatus.status,playabilityStatus.reason,streamingData.adaptiveFormats.mimeType,\
streamingData.adaptiveFormats.height,streamingData.adaptiveFormats.fps,streamingData.formats.mimeType,\
streamingData.formats.height,streamingData.formats.fps,captions.playerCaptionsTracklistRenderer.captionTracks.languageCode,\
captions.playerCaptionsTracklistRenderer.captionTracks.kind,streamingData.adaptiveFormats.audioTrack.id,\
streamingData.adaptiveFormats.audioTrack.displayName";

/// What one request brought.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Details(Details),
    /// The comment count (None when YouTube shows none) and the channel's subscribers.
    Social(Social),
    Streams(Streams),
    /// YouTube answered, but not for this video (removed, private): not asked again this session.
    Unavailable(String),
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// YouTube refused (a rate limit, a bot check): everything stops until started again by hand.
    Refused(String),
    /// Stopped on purpose.
    Cancelled,
    /// Anything else (the network, an answer that could not be read): this video is skipped.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Refused(s) | Error::Other(s) => f.write_str(s),
            Error::Cancelled => f.write_str("stopped"),
        }
    }
}

/// The request for a video and a source: URL, body, headers.
pub fn request(source: Source, id: &str, visitor: Option<&str>) -> (&'static str, String, Vec<String>) {
    let web = serde_json::json!({"client": {"clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "en"}});
    let mut headers = vec![
        "Content-Type: application/json".to_string(),
        "Origin: https://www.youtube.com".to_string(),
    ];
    if let Some(v) = visitor.filter(|v| crate::ytsearch::valid_token(v)) {
        headers.push(format!("X-Goog-Visitor-Id: {v}"));
    }
    let (url, body, mask) = match source {
        Source::Social => (NEXT, serde_json::json!({"context": web, "videoId": id}), SOCIAL_MASK),
        Source::Streams => {
            let ios = serde_json::json!({"client": {"clientName": "IOS", "clientVersion": IOS_VERSION, "deviceMake": "Apple",
                "deviceModel": "iPhone16,2", "osName": "iPhone", "osVersion": "18.3.2.22D82", "userAgent": IOS_AGENT, "hl": "en"}});
            headers.push(format!("User-Agent: {IOS_AGENT}"));
            headers.push("X-YouTube-Client-Name: 5".into());
            headers.push(format!("X-YouTube-Client-Version: {IOS_VERSION}"));
            (
                PLAYER,
                serde_json::json!({"context": ios, "videoId": id, "contentCheckOk": true, "racyCheckOk": true}),
                STREAMS_MASK,
            )
        }
        _ => (
            PLAYER,
            serde_json::json!({"context": web, "videoId": id, "contentCheckOk": true, "racyCheckOk": true}),
            DETAILS_MASK,
        ),
    };
    if source != Source::Streams {
        headers.push("X-YouTube-Client-Name: 1".into());
        headers.push(format!("X-YouTube-Client-Version: {WEB_VERSION}"));
    }
    headers.push(format!("X-Goog-FieldMask: {mask}"));
    (url, body.to_string(), headers)
}

/// Fetch one source for one video. `background`: curl runs at background priority (a video plays).
pub fn fetch(source: Source, id: &str, visitor: Option<&str>, cancel: &AtomicBool, background: bool) -> Result<Outcome, Error> {
    let (code, text) = ask(source, id, visitor, cancel, background)?;
    parse(source, code, &text, rows::now_unix())
}

/// The HTTP status and the answer for one source of one video.
fn ask(source: Source, id: &str, visitor: Option<&str>, cancel: &AtomicBool, background: bool) -> Result<(u16, String), Error> {
    #[cfg(debug_assertions)]
    if let Some(r) = replay(source, id) {
        return r.map(|text| (200, text));
    }
    let (url, body, headers) = request(source, id, visitor);
    post(url, &body, &headers, cancel, background)
}

/// What YouTube says about one video that somebody named by its link or id.
#[derive(Debug, PartialEq)]
pub enum Found {
    /// Its details, and why YouTube says it does not play (another country, an age check), when it does.
    Video(Box<Details>, Option<String>),
    /// It exists, but YouTube gives nothing of it (private).
    Closed(String),
    /// No such video: removed, or never there (YouTube answers both alike).
    Nothing(String),
}

/// Look one video up: the same request that fills a listed row's details, so its row needs none of its own.
pub fn look_up(id: &str, visitor: Option<&str>, background: bool) -> Result<Found, Error> {
    let (code, text) = ask(Source::Details, id, visitor, &AtomicBool::new(false), background)?;
    found(code, &text, rows::now_unix())
}

/// What the WEB client is told of every video without the site's own player: no objection to the video itself.
const RELOAD: &str = "page needs to be reloaded";

fn found(code: u16, text: &str, now: i64) -> Result<Found, Error> {
    let outcome = parse(Source::Details, code, text, now)?;
    let p = serde_json::from_str::<PlayerAnswer>(text).unwrap_or_default().playability_status;
    Ok(match outcome {
        Outcome::Details(d) if !d.title.is_empty() => {
            let plays = matches!(&*p.status, "" | "OK" | "LIVE_STREAM_OFFLINE") || p.reason.is_empty() || p.reason.contains(RELOAD);
            Found::Video(Box::new(d), (!plays).then_some(p.reason))
        }
        _ => {
            let why = if p.reason.is_empty() {
                "Video unavailable".into()
            } else {
                p.reason
            };
            if p.status == "ERROR" {
                Found::Nothing(why)
            } else {
                Found::Closed(why)
            }
        }
    })
}

/// One POST through curl (net.rs routes it): the HTTP status and the body (small: the answers are masked).
fn post(url: &str, body: &str, headers: &[String], cancel: &AtomicBool, background: bool) -> Result<(u16, String), Error> {
    let _lane = crate::ytsearch::lane();
    let mut cmd = Command::new("/usr/bin/curl");
    if background {
        crate::net::background(&mut cmd);
    }
    let (route, proxy_args) = crate::net::curl_args(url);
    crate::net::other_program(&mut cmd)
        .args(&proxy_args)
        .args([
            "-sS",
            "--compressed",
            "--proto",
            "=https",
            "--max-filesize",
            "2000000",
            "--max-time",
        ])
        .arg(TIMEOUT_S.to_string())
        .args(["-w", "\n%{http_code}"]);
    for h in headers {
        cmd.args(["-H", h]);
    }
    let mut child = cmd
        .args(["--data-binary", "@-", "--", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Other(format!("could not start curl: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped");
    let body = body.to_string();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let r = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let e = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if cancel.load(Relaxed) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Cancelled);
            }
            Ok(None) if t0.elapsed() > Duration::from_secs(TIMEOUT_S + 5) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Other("curl did not finish".into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(Error::Other(e.to_string())),
        }
    };
    let _ = w.join();
    let mut text = r.join().unwrap_or_default();
    let err = e.join().unwrap_or_default();
    if !status.success() {
        let why = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").trim();
        let why = why.strip_prefix("curl: ").unwrap_or(why);
        return Err(Error::Other(match crate::net::explain(&route, why) {
            Some(m) => format!("could not reach YouTube: {m}"),
            None => format!("could not reach YouTube ({why})"),
        }));
    }
    let code = match text.rfind('\n') {
        Some(i) => {
            let c = text[i + 1..].trim().parse().unwrap_or(0);
            text.truncate(i);
            c
        }
        None => 0,
    };
    Ok((code, text))
}

/// Read an answer: a refusal, a video that is not available, or the source's fields.
pub fn parse(source: Source, code: u16, text: &str, now: i64) -> Result<Outcome, Error> {
    if code == 429 || code == 403 {
        return Err(Error::Refused(format!("YouTube refused the request (HTTP {code})")));
    }
    if text.contains("google.com/sorry") || text.contains("confirm you’re not a bot") || text.contains("confirm you're not a bot") {
        return Err(Error::Refused("YouTube asks to confirm this is not a bot".into()));
    }
    if code != 200 {
        return Err(Error::Other(format!("YouTube answered HTTP {code}")));
    }
    let bad = |e: serde_json::Error| Error::Other(format!("the answer could not be read: {e}"));
    match source {
        Source::Social => {
            let r: NextAnswer = serde_json::from_str(text).map_err(bad)?;
            Ok(Outcome::Social(r.into_social(now)))
        }
        Source::Streams => {
            let r: PlayerAnswer = serde_json::from_str(text).map_err(bad)?;
            if let Some(o) = r.refusal_or_gone(r.streaming_data.is_none() && r.captions.is_none()) {
                return o;
            }
            Ok(Outcome::Streams(r.into_streams(now)))
        }
        _ => {
            let r: PlayerAnswer = serde_json::from_str(text).map_err(bad)?;
            if let Some(o) = r.refusal_or_gone(r.video_details.is_none()) {
                return o;
            }
            Ok(Outcome::Details(r.into_details(now)))
        }
    }
}

// ---- Answers, reduced to what is read

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PlayerAnswer {
    playability_status: Playability,
    video_details: Option<VideoDetails>,
    microformat: Microformat,
    streaming_data: Option<StreamingData>,
    captions: Option<Captions>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Playability {
    status: String,
    reason: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VideoDetails {
    title: String,
    length_seconds: Option<String>,
    keywords: Vec<String>,
    short_description: String,
    view_count: Option<String>,
    is_live: bool,
    author: Option<String>,
    channel_id: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Microformat {
    player_microformat_renderer: MicroRenderer,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct MicroRenderer {
    publish_date: Option<String>,
    upload_date: Option<String>,
    like_count: Option<String>,
    category: Option<String>,
    is_shorts_eligible: bool,
    /// The channel's page, "http://www.youtube.com/@handle".
    owner_profile_url: Option<String>,
    live_broadcast_details: Option<LiveDetails>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LiveDetails {
    is_live_now: bool,
    start_timestamp: Option<String>,
    end_timestamp: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct StreamingData {
    formats: Vec<Format>,
    adaptive_formats: Vec<Format>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Format {
    mime_type: String,
    height: Option<u32>,
    fps: Option<u32>,
    audio_track: Option<AudioTrack>,
}
/// Given only when the video has several: `{"id": "en-US.4", "displayName": "English (US) original"}`, a dub's id ends
/// in another number (".10" for an automatic one).
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AudioTrack {
    id: String,
    display_name: String,
}
impl AudioTrack {
    /// The language, and whether YouTube marks it as the original.
    fn read(&self) -> (&str, bool) {
        let (language, kind) = self.id.split_once('.').unwrap_or((&self.id, ""));
        (language, kind == "4" || self.display_name.ends_with(" original"))
    }
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Captions {
    player_captions_tracklist_renderer: Tracklist,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Tracklist {
    caption_tracks: Vec<Track>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Track {
    language_code: String,
    kind: Option<String>,
}

impl PlayerAnswer {
    /// A bot check is a refusal; no data with any other status means the video is not available.
    fn refusal_or_gone(&self, missing: bool) -> Option<Result<Outcome, Error>> {
        let p = &self.playability_status;
        // Only the bot check is a refusal. Other sign-in demands (an age gate, a private or members-only video) are
        // about this video: it is skipped, and the rest go on.
        let reason = p.reason.to_lowercase().replace('’', "'");
        if p.status == "LOGIN_REQUIRED" && reason.contains("not a bot") {
            return Some(Err(Error::Refused(format!("YouTube asks to sign in: {}", p.reason))));
        }
        if missing {
            let why = if p.reason.is_empty() { p.status.clone() } else { p.reason.clone() };
            return Some(Ok(Outcome::Unavailable(if why.is_empty() { "no details".into() } else { why })));
        }
        None
    }

    fn into_details(self, now: i64) -> Details {
        let v = self.video_details.unwrap_or_default();
        let m = self.microformat.player_microformat_renderer;
        let live = m.live_broadcast_details.unwrap_or_default();
        let date = |s: &Option<String>| s.as_deref().and_then(parse_rfc3339);
        Details {
            fetched: now,
            title: v.title.into(),
            published: date(&m.publish_date).or(date(&m.upload_date)),
            likes: m.like_count.and_then(|l| l.parse().ok()),
            views: v.view_count.and_then(|c| c.parse().ok()),
            duration_s: v.length_seconds.and_then(|l| l.parse().ok()).filter(|&l: &u32| l > 0),
            category: m.category.map(Into::into),
            tags: v.keywords.join("\n").into(),
            description: v.short_description.into(),
            live_start: date(&live.start_timestamp),
            live_end: date(&live.end_timestamp),
            live_now: live.is_live_now || v.is_live,
            short: m.is_shorts_eligible,
            channel: v.author.filter(|a| !a.trim().is_empty()).map(Into::into),
            channel_id: v.channel_id.filter(|c| !c.is_empty()).map(Into::into),
            handle: m
                .owner_profile_url
                .and_then(|u| u.rsplit('/').next().filter(|h| h.len() > 1 && h.starts_with('@')).map(Into::into)),
            channel_asked: true,
        }
    }

    fn into_streams(self, now: i64) -> Streams {
        let sd = self.streaming_data.unwrap_or_default();
        let all: Vec<&Format> = sd.formats.iter().chain(sd.adaptive_formats.iter()).collect();
        let mut codecs: Vec<&'static str> = vec![];
        for f in &all {
            if let Some(c) = codec_name(&f.mime_type)
                && !codecs.contains(&c)
            {
                codecs.push(c);
            }
        }
        let captions = self
            .captions
            .map(|c| c.player_captions_tracklist_renderer.caption_tracks)
            .unwrap_or_default();
        let auto = captions.iter().filter(|t| t.kind.as_deref() == Some("asr"));
        let (language, dubs) = rows::spoken(
            all.iter().filter_map(|f| f.audio_track.as_ref()).map(AudioTrack::read),
            auto.map(|t| t.language_code.as_str()),
        );
        let mut langs: Vec<String> = vec![];
        for t in captions {
            let l = if t.kind.as_deref() == Some("asr") {
                format!("{} (auto)", t.language_code)
            } else {
                t.language_code
            };
            if !l.is_empty() && !langs.contains(&l) {
                langs.push(l);
            }
        }
        Streams {
            fetched: now,
            captions: langs.join("\n").into(),
            height: all.iter().filter_map(|f| f.height).max(),
            fps: all.iter().filter_map(|f| f.fps).max(),
            codecs: codecs.join("\n").into(),
            language,
            dubs: all.iter().any(|f| f.mime_type.starts_with("audio/")).then_some(dubs),
            language_asked: true,
        }
    }
}

/// "av1", "vp9", "h264", "opus", "aac" from a MIME type such as `video/webm; codecs="vp09.00.50.08"`.
fn codec_name(mime: &str) -> Option<&'static str> {
    let c = mime.split("codecs=\"").nth(1)?.trim_end_matches('"');
    Some(match c {
        _ if c.starts_with("av01") => "av1",
        _ if c.starts_with("vp09") || c == "vp9" => "vp9",
        _ if c.starts_with("avc1") => "h264",
        _ if c.starts_with("opus") => "opus",
        _ if c.starts_with("mp4a") => "aac",
        _ if c.starts_with("ec-3") || c.starts_with("ac-3") => "dolby",
        _ => return None,
    })
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NextAnswer {
    contents: NextContents,
    engagement_panels: Vec<Panel>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NextContents {
    two_column_watch_next_results: TwoCol,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TwoCol {
    results: Results1,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Results1 {
    results: Results2,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Results2 {
    contents: Vec<NextItem>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NextItem {
    video_secondary_info_renderer: Option<Secondary>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Secondary {
    owner: Owner,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Owner {
    video_owner_renderer: OwnerRenderer,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct OwnerRenderer {
    subscriber_count_text: Option<SimpleText>,
    badges: Vec<Badge>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Badge {
    metadata_badge_renderer: BadgeStyle,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BadgeStyle {
    style: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SimpleText {
    simple_text: Option<String>,
    accessibility: Option<Accessibility>,
    runs: Vec<Run>,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Accessibility {
    accessibility_data: Label,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Label {
    label: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Run {
    text: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Panel {
    engagement_panel_section_list_renderer: PanelInner,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PanelInner {
    panel_identifier: String,
    header: PanelHeader,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PanelHeader {
    engagement_panel_title_header_renderer: TitleHeader,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TitleHeader {
    contextual_info: Option<SimpleText>,
}

impl SimpleText {
    fn text(&self) -> String {
        self.simple_text
            .clone()
            .unwrap_or_else(|| self.runs.iter().map(|r| r.text.as_str()).collect())
    }
}

impl NextAnswer {
    fn into_social(self, now: i64) -> Social {
        let owner = self
            .contents
            .two_column_watch_next_results
            .results
            .results
            .contents
            .into_iter()
            .find_map(|i| Some(i.video_secondary_info_renderer?.owner.video_owner_renderer));
        // No badge means not verified, as in the search page; no owner in the answer means it does not say.
        let verified = owner.as_ref().map(|o| {
            o.badges
                .iter()
                .any(|b| b.metadata_badge_renderer.style.starts_with("BADGE_STYLE_TYPE_VERIFIED"))
        });
        let subs = owner.and_then(|o| o.subscriber_count_text).and_then(|t| {
            // The spoken label ("1.66 million subscribers") is more precise than "1.66M" when both are there.
            let label = t
                .accessibility
                .as_ref()
                .map(|a| a.accessibility_data.label.clone())
                .unwrap_or_default();
            parse_count(&label).or_else(|| parse_count(&t.text())).map(|c| c.0)
        });
        let comments = self
            .engagement_panels
            .into_iter()
            .find(|p| p.engagement_panel_section_list_renderer.panel_identifier == "engagement-panel-comments-section")
            .and_then(|p| {
                p.engagement_panel_section_list_renderer
                    .header
                    .engagement_panel_title_header_renderer
                    .contextual_info
            })
            .and_then(|t| parse_count(&t.text()).map(|c| c.0));
        Social {
            fetched: now,
            comments,
            subscribers: subs,
            verified,
            verified_asked: true,
        }
    }
}

/// Debug builds only: answers saved earlier, from the folder in <PREFIX>_ENRICH_REPLAY (`<source>-<id>.json`, or
/// `<source>.json` for every video, whose "TITLE" is replaced by the video id), so the table can be filled without
/// asking YouTube. A missing file is an error, never a real request.
#[cfg(debug_assertions)]
fn replay(source: Source, id: &str) -> Option<Result<String, Error>> {
    let dir = std::path::PathBuf::from(std::env::var_os(crate::brand::env_var("ENRICH_REPLAY"))?);
    let name = source.name();
    let text = std::fs::read_to_string(dir.join(format!("{name}-{id}.json")))
        .or_else(|_| std::fs::read_to_string(dir.join(format!("{name}.json"))).map(|t| t.replace("TITLE", id)));
    std::thread::sleep(Duration::from_millis(150)); // about a real request
    Some(text.map_err(|_| Error::Other(format!("no saved answer {name}-{id}.json"))))
}

// ---- What to fetch next, and how fast

/// One request at a time, within about 500 an hour for all three requests together: a burst of up to 30 (the rows on
/// screen), then one every 7.2 s, and never two within a second.
pub struct Budget {
    tokens: f64,
    last: Instant,
    last_request: Option<Instant>,
    /// When each request of the last hour was sent, for the count.
    sent: std::collections::VecDeque<Instant>,
}

pub const PER_HOUR: f64 = 500.0;
const BURST: f64 = 30.0;
const MIN_GAP: Duration = Duration::from_secs(1);

/// The least time between two requests; debug builds take a longer one from <PREFIX>_ENRICH_MIN_GAP_S (for tests that
/// must space their real requests further apart).
fn min_gap() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(s) = std::env::var(crate::brand::env_var("ENRICH_MIN_GAP_S"))
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
    {
        return Duration::from_secs_f64(s.max(1.0));
    }
    MIN_GAP
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            tokens: BURST,
            last: Instant::now(),
            last_request: None,
            sent: Default::default(),
        }
    }
}

impl Budget {
    fn refill(&mut self, now: Instant) {
        let dt = now.duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + dt * PER_HOUR / 3600.0).min(BURST);
        self.last = now;
        while self
            .sent
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(3600))
        {
            self.sent.pop_front();
        }
    }
    /// How long until the next request may go.
    pub fn wait(&mut self, now: Instant) -> Duration {
        self.refill(now);
        // Debug builds fed saved answers send nothing to YouTube, so they need no budget.
        #[cfg(debug_assertions)]
        if std::env::var_os(crate::brand::env_var("ENRICH_REPLAY")).is_some() {
            return Duration::ZERO;
        }
        let token = if self.tokens >= 1.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((1.0 - self.tokens) * 3600.0 / PER_HOUR)
        };
        let gap = self
            .last_request
            .map_or(Duration::ZERO, |l| min_gap().saturating_sub(now.duration_since(l)));
        token.max(gap)
    }
    pub fn take(&mut self, now: Instant) {
        self.refill(now);
        self.tokens -= 1.0;
        self.last_request = Some(now);
        self.sent.push_back(now);
    }
    pub fn last_hour(&mut self) -> usize {
        self.refill(Instant::now());
        self.sent.len()
    }
}

/// Views and likes are fetched again after a day.
pub const REFRESH_S: i64 = 86400;

/// What the table uses of the sources fetched only while used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wants {
    pub comments: bool,
    pub subscribers: bool,
    /// Asked only for rows whose list does not say.
    pub verified: bool,
    pub streams: bool,
    /// The language or the dubs, which streams cached by earlier versions do not have.
    pub language: bool,
}

impl Wants {
    pub fn of(fields: &[usize]) -> Wants {
        let has = |n: &str| fields.iter().any(|&f| rows::FIELDS[f].name == n);
        Wants {
            comments: has("comments"),
            subscribers: has("subscribers"),
            verified: has("verified"),
            streams: fields.iter().any(|&f| rows::FIELDS[f].source == Source::Streams),
            language: has("language") || has("language_source") || has("dubs"),
        }
    }
    pub fn sources(&self) -> Vec<Source> {
        let mut v = vec![];
        if self.comments || self.subscribers || self.verified {
            v.push(Source::Social);
        }
        if self.streams {
            v.push(Source::Streams);
        }
        v
    }
}

/// Whether a row needs this source fetched now. A channel's subscribers already known (`channels`) need no request.
pub fn needs(r: &Row, s: Source, w: Wants, channels: &HashMap<Box<str>, u64>, now: i64) -> bool {
    match s {
        Source::Details => r.details.as_ref().is_none_or(|d| now - d.fetched > REFRESH_S) || r.channel_to_come(),
        Source::Social => {
            let comments_missing = r.social.as_ref().is_none_or(|x| x.fetched == 0);
            let subs_missing =
                r.social.as_ref().is_none_or(|x| x.subscribers.is_none()) && r.channel_id().is_none_or(|c| !channels.contains_key(c));
            let badge_missing = r.verified().is_none() && r.social.as_ref().is_none_or(|x| !x.verified_asked);
            (w.comments && comments_missing) || (w.subscribers && subs_missing && comments_missing) || (w.verified && badge_missing)
        }
        Source::Streams => w.streams && r.streams.as_ref().is_none_or(|s| w.language && !s.language_asked),
        _ => false,
    }
}

/// The next request: the rows on screen first (details, then what is fetched only while used), then every loaded
/// row the same way, shown rows in their order before the rest. A video and source tried this session is not asked
/// again.
pub fn next_job(
    t: &Table,
    w: Wants,
    tried: &HashSet<(Box<str>, Source)>,
    channels: &HashMap<Box<str>, u64>,
    now: i64,
) -> Option<(String, Source)> {
    let visible = t.visible_ids();
    let shown: Vec<&str> = t.shown().map(|r| &*r.id).collect();
    let rest: Vec<&str> = t.ids().filter(|id| !shown.contains(id)).collect();
    let mut sources = vec![Source::Details];
    sources.extend(w.sources());
    for group in [&visible, &shown, &rest] {
        for s in &sources {
            for id in group.iter() {
                let Some(r) = t.row(id) else { continue };
                if needs(r, *s, w, channels, now) && !tried.contains(&(Box::from(*id), *s)) {
                    return Some((id.to_string(), *s));
                }
            }
        }
    }
    None
}

/// How many requests each source still needs among the loaded rows.
pub fn pending(t: &Table, w: Wants, tried: &HashSet<(Box<str>, Source)>, channels: &HashMap<Box<str>, u64>, now: i64) -> [usize; 3] {
    let mut n = [0; 3];
    for r in t.rows() {
        for (i, s) in [Source::Details, Source::Social, Source::Streams].into_iter().enumerate() {
            if needs(r, s, w, channels, now) && !tried.contains(&(r.id.clone(), s)) {
                n[i] += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::ListKind;

    /// Details are asked for signed out, whatever list the video is in: a request is made from its id alone.
    #[test]
    fn requests_carry_no_account() {
        for source in [Source::Details, Source::Social, Source::Streams] {
            let (url, body, headers) = request(source, "aaaaaaaaaaa", Some("CgtWaXNpdG9ySWQxMjM0"));
            let all = format!("{url}\n{body}\n{}", headers.join("\n")).to_lowercase();
            for word in ["cookie", "authorization", "sapisid", "authuser", "goog-pageid"] {
                assert!(!all.contains(word), "{word} in the {} request", source.name());
            }
        }
    }

    #[test]
    fn a_video_named_by_its_link() {
        let answer = |status: &str, reason: &str, video: &str| {
            let a = format!(r#"{{"playabilityStatus": {{"status": "{status}", "reason": "{reason}"}}{video}}}"#);
            found(200, &a, 100)
        };
        let video = r#", "videoDetails": {"videoId": "aaaaaaaaaaa", "title": "A walk", "lengthSeconds": "60"}"#;
        let note = |r| match r {
            Ok(Found::Video(d, note)) if &*d.title == "A walk" => note,
            x => panic!("{x:?}"),
        };
        assert_eq!(note(answer("UNPLAYABLE", "The page needs to be reloaded.", video)), None);
        assert_eq!(note(answer("OK", "", video)), None);
        assert_eq!(note(answer("LIVE_STREAM_OFFLINE", "Premieres in 2 hours", video)), None);
        let abroad = "The uploader has not made this video available in your country";
        assert_eq!(note(answer("UNPLAYABLE", abroad, video)).as_deref(), Some(abroad));
        let private = "This video is private";
        assert_eq!(answer("LOGIN_REQUIRED", private, ""), Ok(Found::Closed(private.into())));
        assert_eq!(
            answer("LOGIN_REQUIRED", private, r#", "videoDetails": {"videoId": "aaaaaaaaaaa"}"#),
            Ok(Found::Closed(private.into())),
            "an answer without a title names no video"
        );
        assert_eq!(
            answer("ERROR", "This video is unavailable", ""),
            Ok(Found::Nothing("This video is unavailable".into()))
        );
        assert!(matches!(
            answer("LOGIN_REQUIRED", "Sign in to confirm you're not a bot", ""),
            Err(Error::Refused(_))
        ));
        assert!(matches!(found(429, "", 0), Err(Error::Refused(_))));
    }

    #[test]
    fn details_from_a_masked_player_answer() {
        let a = r#"{"playabilityStatus": {"status": "UNPLAYABLE", "reason": "The page needs to be reloaded."},
            "videoDetails": {"videoId": "aaaaaaaaaaa", "title": "【4K】東京 散歩", "lengthSeconds": "2395", "keywords": ["tokyo", "walk"],
                "shortDescription": "A walk.\nSecond line.", "viewCount": "2027", "isLiveContent": false},
            "microformat": {"playerMicroformatRenderer": {"category": "People & Blogs", "publishDate": "2026-12-26T05:35:50-08:00",
                "uploadDate": "2026-12-26T05:35:50-08:00", "isShortsEligible": false, "likeCount": "29"}}}"#;
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, a, 100) else {
            panic!("details")
        };
        assert_eq!(&*d.title, "【4K】東京 散歩");
        assert_eq!(d.published, parse_rfc3339("2026-12-26T05:35:50-08:00"));
        assert_eq!((d.likes, d.views, d.duration_s), (Some(29), Some(2027), Some(2395)));
        assert_eq!(d.category.as_deref(), Some("People & Blogs"));
        assert_eq!(&*d.tags, "tokyo\nwalk");
        assert_eq!(&*d.description, "A walk.\nSecond line.");
        assert!(!d.short && d.live_start.is_none() && d.fetched == 100);
    }

    #[test]
    fn a_past_stream_and_a_short() {
        let a = r#"{"videoDetails": {"title": "Stream", "lengthSeconds": "2713", "isLiveContent": true},
            "microformat": {"playerMicroformatRenderer": {"publishDate": "2026-12-07T13:27:31-08:00",
                "liveBroadcastDetails": {"isLiveNow": false, "startTimestamp": "2026-12-07T20:32:35+00:00", "endTimestamp": "2026-12-07T21:24:40+00:00"}}}}"#;
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, a, 0) else {
            panic!("details")
        };
        assert_eq!(d.live_start, parse_rfc3339("2026-12-07T20:32:35+00:00"));
        assert_eq!(d.live_end, parse_rfc3339("2026-12-07T21:24:40+00:00"));
        let r = Row {
            id: "aaaaaaaaaaa".into(),
            details: Some(Box::new(d)),
            ..Default::default()
        };
        assert_eq!(
            r.published(),
            parse_rfc3339("2026-12-07T20:32:35+00:00"),
            "a stream shows its live start"
        );
        let s = r#"{"videoDetails": {"title": "S", "lengthSeconds": "11"}, "microformat": {"playerMicroformatRenderer": {"isShortsEligible": true}}}"#;
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, s, 0) else {
            panic!("details")
        };
        assert!(d.short);
    }

    #[test]
    fn the_details_give_the_channel() {
        let (_, _, h) = request(Source::Details, "aaaaaaaaaaa", None);
        let mask = h.iter().find_map(|x| x.strip_prefix("X-Goog-FieldMask: ")).unwrap();
        for f in [
            "videoDetails.author",
            "videoDetails.channelId",
            "microformat.playerMicroformatRenderer.ownerProfileUrl",
        ] {
            assert!(mask.split(',').any(|m| m == f), "{f} is not asked for");
        }
        let a = r#"{"videoDetails": {"title": "S", "lengthSeconds": "59", "viewCount": "7512", "author": "A Channel", "channelId": "UCaaaaaaaaaaaaaaaaaaaaaa"},
            "microformat": {"playerMicroformatRenderer": {"isShortsEligible": true, "ownerProfileUrl": "http://www.youtube.com/@AChannel"}}}"#;
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, a, 0) else {
            panic!("details")
        };
        assert_eq!(d.channel.as_deref(), Some("A Channel"));
        assert_eq!(d.channel_id.as_deref(), Some("UCaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(d.handle.as_deref(), Some("@AChannel"));
        let none = r#"{"videoDetails": {"title": "S", "author": ""},
            "microformat": {"playerMicroformatRenderer": {"ownerProfileUrl": "http://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa"}}}"#;
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, none, 0) else {
            panic!("details")
        };
        assert!(d.channel.is_none() && d.channel_id.is_none() && d.handle.is_none() && d.channel_asked);
    }

    #[test]
    fn details_cached_without_a_channel_are_fetched_once_more() {
        // A cache entry as earlier versions wrote it.
        let old: Details = serde_json::from_str(r#"{"fetched": 100, "title": "S", "likes": 5, "short": true}"#).unwrap();
        let mut r = Row {
            id: "sssssssss01".into(),
            short: true,
            details: Some(Box::new(old)),
            ..Default::default()
        };
        let (w, ch) = (Wants::default(), HashMap::new());
        let state = |r: &Row| r.cell_state(rows::field("channel").unwrap(), 100, true);
        assert!(needs(&r, Source::Details, w, &ch, 100));
        assert_eq!(state(&r), rows::CellState::Loading);
        // The new answer names no channel either: not asked again, after a restart (through the cache's JSON) too.
        let Ok(Outcome::Details(d)) = parse(Source::Details, 200, r#"{"videoDetails": {"title": "S"}}"#, 100) else {
            panic!("details")
        };
        r.details = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert!(!needs(&r, Source::Details, w, &ch, 100), "once only");
        assert_eq!(state(&r), rows::CellState::Unavailable);
        // A row whose list gave the channel keeps its cached details.
        let listed = Row {
            channel: Some("A".into()),
            channel_id: Some("UCa".into()),
            details: Some(Box::new(Details {
                fetched: 100,
                ..Default::default()
            })),
            ..Default::default()
        };
        assert!(!needs(&listed, Source::Details, w, &ch, 100));
    }

    #[test]
    fn the_verified_badge_is_asked_for_only_where_the_list_does_not_say() {
        let badge = |style: &str| {
            format!(
                r#"{{"contents": {{"twoColumnWatchNextResults": {{"results": {{"results": {{"contents": [{{"videoSecondaryInfoRenderer": {{"owner":
                {{"videoOwnerRenderer": {{"badges": [{{"metadataBadgeRenderer": {{"style": "{style}"}}}}]}}}}}}}}]}}}}}}}}}}"#
            )
        };
        let social = |a: &str| match parse(Source::Social, 200, a, 7) {
            Ok(Outcome::Social(s)) => s,
            x => panic!("{x:?}"),
        };
        assert_eq!(social(&badge("BADGE_STYLE_TYPE_VERIFIED_ARTIST")).verified, Some(true));
        assert_eq!(social(&badge("BADGE_STYLE_TYPE_OTHER")).verified, Some(false));
        assert_eq!(social("{}").verified, None);
        let w = Wants::of(&[rows::field("verified").unwrap()]);
        assert_eq!(w.sources(), [Source::Social]);
        let ch = HashMap::new();
        let mut r = Row {
            verified: Some(false),
            ..Default::default()
        };
        assert!(!needs(&r, Source::Social, w, &ch, 0), "the search page said");
        r.verified = None;
        assert!(needs(&r, Source::Social, w, &ch, 0));
        assert!(!needs(&r, Source::Social, Wants::default(), &ch, 0), "only while used");
        r.social = Some(Box::new(social("{}")));
        assert!(!needs(&r, Source::Social, w, &ch, 0), "once only");
    }

    #[test]
    fn refusals_stop_and_missing_videos_do_not() {
        assert!(matches!(parse(Source::Details, 429, "", 0), Err(Error::Refused(_))));
        assert!(matches!(parse(Source::Social, 403, "", 0), Err(Error::Refused(_))));
        assert!(matches!(
            parse(Source::Details, 200, "<a href=\"https://www.google.com/sorry/index\">", 0),
            Err(Error::Refused(_))
        ));
        let bot = r#"{"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"}}"#;
        assert!(matches!(parse(Source::Details, 200, bot, 0), Err(Error::Refused(_))));
        let age = r#"{"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"}}"#;
        assert_eq!(
            parse(Source::Details, 200, age, 0),
            Ok(Outcome::Unavailable("Sign in to confirm your age".into())),
            "an age gate is not a refusal"
        );
        let curly = r#"{"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"}}"#;
        assert!(matches!(parse(Source::Streams, 200, curly, 0), Err(Error::Refused(_))));
        let gone = r#"{"playabilityStatus": {"status": "ERROR", "reason": "Video unavailable"}}"#;
        assert_eq!(
            parse(Source::Details, 200, gone, 0),
            Ok(Outcome::Unavailable("Video unavailable".into()))
        );
        assert!(matches!(parse(Source::Details, 500, "", 0), Err(Error::Other(_))));
        assert!(matches!(parse(Source::Details, 200, "not json", 0), Err(Error::Other(_))));
    }

    #[test]
    fn social_counts_from_a_masked_next_answer() {
        let a = r#"{"contents": {"twoColumnWatchNextResults": {"results": {"results": {"contents": [{},
              {"videoSecondaryInfoRenderer": {"owner": {"videoOwnerRenderer": {"subscriberCountText": {
                 "accessibility": {"accessibilityData": {"label": "1.66 million subscribers"}}, "simpleText": "1.66M subscribers"}}}}}]}}}},
            "engagementPanels": [{"engagementPanelSectionListRenderer": {"panelIdentifier": "engagement-panel-structured-description"}},
              {"engagementPanelSectionListRenderer": {"panelIdentifier": "engagement-panel-comments-section",
                 "header": {"engagementPanelTitleHeaderRenderer": {"contextualInfo": {"runs": [{"text": "112K"}]}}}}}]}"#;
        let Ok(Outcome::Social(s)) = parse(Source::Social, 200, a, 7) else {
            panic!("social")
        };
        assert_eq!((s.comments, s.subscribers, s.fetched), (Some(112_000), Some(1_660_000), 7));
        let Ok(Outcome::Social(s)) = parse(Source::Social, 200, "{}", 7) else {
            panic!("social")
        };
        assert_eq!(
            (s.comments, s.subscribers),
            (None, None),
            "comments off and hidden subscribers are unknown"
        );
    }

    #[test]
    fn streams_read_metadata_only() {
        let a = r#"{"playabilityStatus": {"status": "OK"}, "streamingData": {"adaptiveFormats": [
              {"mimeType": "video/webm; codecs=\"vp09.00.50.08\"", "height": 2160, "fps": 24},
              {"mimeType": "video/mp4; codecs=\"av01.0.12M.08\"", "height": 2160, "fps": 24},
              {"mimeType": "video/mp4; codecs=\"avc1.640028\"", "height": 1080, "fps": 24},
              {"mimeType": "audio/mp4; codecs=\"mp4a.40.2\""}, {"mimeType": "audio/webm; codecs=\"opus\""}]},
            "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [{"languageCode": "en"}, {"languageCode": "ja", "kind": "asr"}]}}}"#;
        let Ok(Outcome::Streams(s)) = parse(Source::Streams, 200, a, 0) else {
            panic!("streams")
        };
        assert_eq!((s.height, s.fps), (Some(2160), Some(24)));
        assert_eq!(&*s.codecs, "vp9\nav1\nh264\naac\nopus");
        assert_eq!(&*s.captions, "en\nja (auto)");
    }

    /// A streams answer: sound tracks as (id, name), and automatic captions' languages. Names as YouTube writes them.
    fn sound(tracks: &[(&str, &str)], auto: &[&str], uploaded: &[&str]) -> Streams {
        let mut formats = vec![serde_json::json!({"mimeType": "video/mp4; codecs=\"avc1.640028\"", "height": 1080})];
        if tracks.is_empty() {
            formats.push(serde_json::json!({"mimeType": "audio/webm; codecs=\"opus\""}));
        }
        for (id, name) in tracks {
            for codec in ["opus", "mp4a.40.2"] {
                formats.push(serde_json::json!({"mimeType": format!("audio/webm; codecs=\"{codec}\""), "audioTrack": {"id": id, "displayName": name}}));
            }
        }
        let captions: Vec<_> = uploaded
            .iter()
            .map(|l| serde_json::json!({"languageCode": l}))
            .chain(auto.iter().map(|l| serde_json::json!({"languageCode": l, "kind": "asr"})))
            .collect();
        let a = serde_json::json!({"playabilityStatus": {"status": "OK"}, "streamingData": {"adaptiveFormats": formats},
            "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": captions}}});
        match parse(Source::Streams, 200, &a.to_string(), 5) {
            Ok(Outcome::Streams(s)) => s,
            x => panic!("{x:?}"),
        }
    }

    #[test]
    fn the_language_is_the_original_tracks_or_inferred_or_not_known() {
        use rows::LanguageFrom::{Captions, Original};
        let read = |s: Streams| (s.language.map(|(l, from)| (l.to_string(), from)), s.dubs);
        let known = |l: &str, from| Some((l.to_string(), from));
        // Dubbed: automatic captions come in every dub's language, so only the mark tells.
        let tracks = [
            ("de-DE.10", "German (DE)"),
            ("en-US.4", "English (US) original"),
            ("ja.10", "Japanese"),
        ];
        assert_eq!(
            read(sound(&tracks, &["de", "en", "ja"], &["en"])),
            (known("en-US", Original), Some(2))
        );
        assert_eq!(
            read(sound(&[("ja.3", "Japanese original"), ("en.3", "English")], &[], &[])),
            (known("ja", Original), Some(1)),
            "the name marks it too"
        );
        assert_eq!(
            read(sound(&[("de.10", "German"), ("ja.10", "Japanese")], &["de"], &[])),
            (None, Some(1)),
            "dubs with no original marked: no guess"
        );
        // One sound track carries no language; the automatic captions follow what is spoken.
        assert_eq!(read(sound(&[], &["ja"], &["en", "de"])), (known("ja", Captions), Some(0)));
        assert_eq!(read(sound(&[], &["iw"], &[])), (known("he", Captions), Some(0)));
        assert_eq!(read(sound(&[], &["ja", "en"], &[])), (None, Some(0)), "two languages say nothing");
        assert_eq!(
            read(sound(&[], &[], &["en"])),
            (None, Some(0)),
            "uploaded captions can be translations"
        );
        assert_eq!(read(sound(&[], &[], &[])), (None, Some(0)), "music");
    }

    #[test]
    fn streams_cached_without_the_language_are_fetched_once_more() {
        let old: Streams = serde_json::from_str(r#"{"fetched": 100, "captions": "en (auto)", "height": 1080, "codecs": "vp9"}"#).unwrap();
        let mut r = Row {
            streams: Some(Box::new(old)),
            ..Default::default()
        };
        let ch = HashMap::new();
        let f = |n: &str| rows::field(n).unwrap();
        let (language, captions) = (Wants::of(&[f("language")]), Wants::of(&[f("captions")]));
        assert_eq!(language.sources(), [Source::Streams]);
        assert_eq!(Wants::of(&[f("dubs")]), language);
        assert!(needs(&r, Source::Streams, language, &ch, 100));
        assert!(!needs(&r, Source::Streams, captions, &ch, 100), "nothing uses the language");
        assert_eq!(r.cell_state(f("language"), 100, true), rows::CellState::Loading);
        assert_eq!(r.cell_state(f("fps"), 100, true), rows::CellState::Unavailable);
        // The new answer does not say it: not known, and not asked again, after a restart (through the cache's JSON) too.
        let s = sound(&[], &[], &["en"]);
        r.streams = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(
            !needs(&r, Source::Streams, language, &ch, 100 + 10 * REFRESH_S),
            "once only, and never refreshed"
        );
        assert_eq!(r.cell_state(f("language"), 100, true), rows::CellState::Unknown);
        assert!(r.note(f("language")).starts_with("Not known"));
        let s = sound(&[("ja.4", "Japanese original")], &[], &[]);
        assert_eq!(serde_json::from_str::<Streams>(&serde_json::to_string(&s).unwrap()).unwrap(), s);
    }

    #[test]
    fn requests_are_masked_and_carry_no_stream_fields() {
        let (url, body, h) = request(Source::Details, "aaaaaaaaaaa", None);
        assert!(url.contains("/player"));
        assert!(body.contains("\"WEB\"") && body.contains("aaaaaaaaaaa"));
        assert!(h.iter().any(|x| x.starts_with("X-Goog-FieldMask: ") && x.contains("likeCount")));
        let (_, body, h) = request(Source::Streams, "aaaaaaaaaaa", None);
        assert!(body.contains("\"IOS\""));
        let mask = h.iter().find(|x| x.starts_with("X-Goog-FieldMask")).unwrap();
        assert!(
            !mask.contains("url") && !mask.contains("signatureCipher"),
            "no stream addresses are asked for"
        );
        let (url, _, _) = request(Source::Social, "aaaaaaaaaaa", None);
        assert!(url.contains("/next"));
    }

    #[test]
    fn the_budget_allows_a_burst_then_paces() {
        let mut b = Budget::default();
        let t0 = Instant::now();
        let mut at = t0;
        let mut burst = 0;
        // One request a second while tokens last: 30, plus what refills meanwhile.
        while b.wait(at).is_zero() {
            b.take(at);
            burst += 1;
            at += Duration::from_secs(1);
        }
        assert!((30..=36).contains(&burst), "{burst}");
        let w = b.wait(at);
        assert!(w <= Duration::from_secs_f64(3600.0 / PER_HOUR), "then one every 7.2 s: {w:?}");
        b.take(at);
        assert!(b.wait(at) >= MIN_GAP, "never two within a second");
    }

    #[test]
    fn visible_rows_first_then_the_rest_and_never_twice() {
        let mut t = Table::new();
        let rows: Vec<Row> = (0..40)
            .map(|i| Row {
                id: format!("v{i:02}aaaaaaaa").into(),
                title: "t".into(),
                ..Default::default()
            })
            .collect();
        t.replace(ListKind::Search("q".into()), rows);
        t.set_visible(30, 35);
        let mut tried = HashSet::new();
        let ch = HashMap::new();
        let social = Wants {
            comments: true,
            ..Default::default()
        };
        assert_eq!(
            next_job(&t, Wants::default(), &tried, &ch, 0),
            Some(("v30aaaaaaaa".into(), Source::Details))
        );
        for i in 30..=35 {
            tried.insert((Box::from(format!("v{i:02}aaaaaaaa").as_str()), Source::Details));
        }
        assert_eq!(
            next_job(&t, social, &tried, &ch, 0),
            Some(("v30aaaaaaaa".into(), Source::Social)),
            "on screen: what is used next"
        );
        for i in 30..=35 {
            tried.insert((Box::from(format!("v{i:02}aaaaaaaa").as_str()), Source::Social));
        }
        assert_eq!(
            next_job(&t, social, &tried, &ch, 0),
            Some(("v00aaaaaaaa".into(), Source::Details)),
            "then every row's details"
        );
        // Fresh details are not fetched again; a day later they are.
        t.update("v00aaaaaaaa", |r| {
            r.details = Some(Box::new(Details {
                fetched: 0,
                channel_asked: true,
                ..Default::default()
            }))
        });
        assert_eq!(
            next_job(&t, Wants::default(), &tried, &ch, 10),
            Some(("v01aaaaaaaa".into(), Source::Details))
        );
        assert_eq!(
            next_job(&t, Wants::default(), &tried, &ch, REFRESH_S + 1),
            Some(("v00aaaaaaaa".into(), Source::Details))
        );
    }

    #[test]
    fn known_subscribers_need_no_request() {
        let r = Row {
            id: "aaaaaaaaaaa".into(),
            channel_id: Some("UCa".into()),
            ..Default::default()
        };
        let subs = Wants {
            subscribers: true,
            ..Default::default()
        };
        let mut ch = HashMap::new();
        assert!(needs(&r, Source::Social, subs, &ch, 0));
        ch.insert(Box::from("UCa"), 5);
        assert!(!needs(&r, Source::Social, subs, &ch, 0));
        assert!(
            needs(&r, Source::Social, Wants { comments: true, ..subs }, &ch, 0),
            "comments are per video"
        );
        assert!(!needs(&r, Source::Streams, subs, &ch, 0), "streams only while used");
    }
}
