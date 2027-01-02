//! The rows of a list of videos (search results first; the feed, history and Watch Later use the same rows), keyed by
//! video id. A row holds what YouTube's search page already gave, and the details fetched later (enrich.rs) in groups
//! that cost nothing until they are filled.
//!
//! `FIELDS` is the row schema, written once: the JSON of a row, the control protocol's schema, the filter's field
//! names and units (filter.rs), sorting, the text a table cell shows and the text copied into a spreadsheet all come
//! from it.
use serde_json::{Value, json};
use std::borrow::Cow;

/// What a field holds, which decides how it is filtered, sorted, shown and written in JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// A whole number (views, likes): filter values take k, m and b (`1m` is a million).
    Count,
    /// A plain number.
    Number,
    /// A time: JSON as RFC 3339, shown as "2026-12-08 14:13" in this Mac's time zone. Filter values are dates or
    /// relative times (`7days`).
    Date,
    /// Seconds: shown as 1:02:03; filter values take h, m and s (`20m`), a bare number is minutes.
    Seconds,
    Bool,
    /// Several texts (tags, badges, caption languages): a filter term matches when one of them does.
    List,
    /// A language code ("en-US") in JSON; its name in the system's language in a cell, a copy and the sort. The filter
    /// takes either (lang.rs).
    Language,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Count => "count",
            Kind::Number => "number",
            Kind::Date => "date",
            Kind::Seconds => "seconds",
            Kind::Bool => "bool",
            Kind::List => "list",
            Kind::Language => "language",
        }
    }
}

/// Where a field's value comes from, so the scheduler knows which request fills it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// YouTube's search page (or the list the row came from): known as soon as the row is listed.
    Search,
    /// InnerTube `player` (WEB client, masked): fetched for every loaded row.
    Details,
    /// InnerTube `next` (masked): comments and subscribers, fetched only while a column, the filter or the sort uses them.
    Social,
    /// InnerTube `player` (IOS client, metadata only): captions and formats, fetched only while used.
    Streams,
    /// Worked out from other fields.
    Computed,
    /// The watched list on this Mac (watched.rs); nothing is fetched for it.
    Watched,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Search => "search",
            Source::Details => "details",
            Source::Social => "social",
            Source::Streams => "streams",
            Source::Computed => "computed",
            Source::Watched => "watched",
        }
    }
    /// A bit for `Row::unavailable` and `Row::failed` (only the fetched sources have one).
    pub fn bit(self) -> u8 {
        match self {
            Source::Details => 1,
            Source::Social => 2,
            Source::Streams => 4,
            Source::Search | Source::Computed | Source::Watched => 0,
        }
    }
    /// Fetched only while something uses the field (a shown column, the filter or the sort).
    pub fn on_demand(self) -> bool {
        matches!(self, Source::Social | Source::Streams)
    }
}

/// A value read from a row. `Unknown` is a value not fetched yet (or that YouTube does not give for this video): it
/// matches no filter term and sorts last.
#[derive(Clone, Debug, PartialEq)]
pub enum Val<'a> {
    Unknown,
    Text(Cow<'a, str>),
    Num(f64),
    /// Seconds since 1970 and the UTC offset in minutes it was given with.
    Date(i64, i16),
    Bool(bool),
    List(Vec<Cow<'a, str>>),
}

/// One field of the row schema.
pub struct Field {
    pub name: &'static str,
    /// Other names the filter accepts.
    pub aliases: &'static [&'static str],
    /// The column's title.
    pub title: &'static str,
    pub kind: Kind,
    pub source: Source,
    pub description: &'static str,
    /// Shown in a new table.
    pub shown: bool,
    pub get: fn(&Row, i64) -> Val<'_>,
}

fn t(s: &str) -> Val<'_> {
    Val::Text(Cow::Borrowed(s))
}
fn opt_t(s: &Option<Box<str>>) -> Val<'_> {
    s.as_deref().map_or(Val::Unknown, t)
}
fn opt_n<T: Into<f64> + Copy>(n: Option<T>) -> Val<'static> {
    n.map_or(Val::Unknown, |n| Val::Num(n.into()))
}
fn opt_b(b: Option<bool>) -> Val<'static> {
    b.map_or(Val::Unknown, Val::Bool)
}
fn list(s: &str) -> Val<'_> {
    Val::List(s.split('\n').filter(|x| !x.is_empty()).map(Cow::Borrowed).collect())
}
fn u64f(n: Option<u64>) -> Val<'static> {
    n.map_or(Val::Unknown, |n| Val::Num(n as f64))
}

/// The row schema. Order is the default column order.
pub const FIELDS: &[Field] = &[
    Field {
        name: "rank",
        aliases: &["#"],
        title: "#",
        kind: Kind::Number,
        source: Source::Search,
        description: "Place in YouTube's order for this list (1 is first).",
        shown: true,
        get: |r, _| Val::Num(f64::from(r.rank) + 1.0),
    },
    Field {
        name: "title",
        aliases: &[],
        title: "Title",
        kind: Kind::Text,
        source: Source::Search,
        description: "The video's original title once its details are fetched, else the title the list showed (which YouTube may have translated). Free text in the filter searches both.",
        shown: true,
        get: |r, _| t(r.title()),
    },
    Field {
        name: "title_search",
        aliases: &["translated", "translation"],
        title: "Title (as listed)",
        kind: Kind::Text,
        source: Source::Details,
        description: "The title as the list showed it, when YouTube translated it (it differs from the original); empty when it does not; unknown until the details are fetched.",
        shown: false,
        get: |r, _| match &r.details {
            None => Val::Unknown,
            Some(d) if *d.title == *r.title => t(""),
            Some(_) => t(&r.title),
        },
    },
    Field {
        name: "channel",
        aliases: &["author", "ch"],
        title: "Channel",
        kind: Kind::Text,
        source: Source::Search,
        description: "The channel's name. A Shorts shelf does not give it: a Short's comes with its details.",
        shown: true,
        get: |r, _| r.channel().map_or(Val::Unknown, t),
    },
    Field {
        name: "handle",
        aliases: &[],
        title: "Handle",
        kind: Kind::Text,
        source: Source::Search,
        description: "The channel's @handle, from the list or from the details.",
        shown: false,
        get: |r, _| r.handle().map_or(Val::Unknown, t),
    },
    Field {
        name: "verified",
        aliases: &[],
        title: "Verified",
        kind: Kind::Bool,
        source: Source::Search,
        description: "The channel has YouTube's verified (or official artist) badge. A list that does not say (a Shorts shelf, a channel's feed) leaves it to the request that gives the subscribers, made only while this field is used.",
        shown: false,
        get: |r, _| opt_b(r.verified()),
    },
    Field {
        name: "duration_s",
        aliases: &["length", "len", "duration"],
        title: "Length",
        kind: Kind::Seconds,
        source: Source::Search,
        description: "Length in seconds; unknown for a stream that is live now.",
        shown: true,
        get: |r, _| opt_n(r.duration_s.or(r.details.as_ref().and_then(|d| d.duration_s))),
    },
    Field {
        name: "language",
        aliases: &["lang", "audio"],
        title: "Language",
        kind: Kind::Language,
        source: Source::Streams,
        description: "The language of the video's original sound, as a code (\"en-US\", \"ja\"): of the track YouTube marks as the original, else inferred from its automatic captions (language_source says which). Not known when neither says it.",
        shown: true,
        get: |r, _| r.language().map_or(Val::Unknown, |(l, _)| t(l)),
    },
    Field {
        name: "language_source",
        aliases: &["lang_source"],
        title: "Language from",
        kind: Kind::Text,
        source: Source::Streams,
        description: "How the language is known: \"original track\" (YouTube marks the original sound track) or \"automatic captions\" (inferred: their language follows what YouTube hears, and can be wrong, for music above all).",
        shown: false,
        get: |r, _| r.language().map_or(Val::Unknown, |(_, from)| t(from.name())),
    },
    Field {
        name: "dubs",
        aliases: &["dubbed"],
        title: "Dubs",
        kind: Kind::Number,
        source: Source::Streams,
        description: "How many other languages the video's sound comes in; fetched only while used.",
        shown: false,
        get: |r, _| opt_n(r.streams.as_ref().and_then(|s| s.dubs)),
    },
    Field {
        name: "views",
        aliases: &["view"],
        title: "Views",
        kind: Kind::Count,
        source: Source::Search,
        description: "View count. Exact from a video's search row and from its details; a Short's search row gives it rounded (\"7.5K\") until its details are fetched (views_exact).",
        shown: true,
        get: |r, _| u64f(r.views()),
    },
    Field {
        name: "views_exact",
        aliases: &[],
        title: "Views exact",
        kind: Kind::Bool,
        source: Source::Search,
        description: "Whether views is the exact count (false: rounded, as a Short's search row gives it).",
        shown: false,
        get: |r, _| {
            if r.views().is_none() {
                Val::Unknown
            } else {
                Val::Bool(r.details.as_ref().is_some_and(|d| d.views.is_some()) || !r.views_rounded)
            }
        },
    },
    Field {
        name: "watching",
        aliases: &[],
        title: "Watching",
        kind: Kind::Count,
        source: Source::Search,
        description: "People watching now, for a stream that is live.",
        shown: false,
        get: |r, _| u64f(r.watching),
    },
    Field {
        name: "published",
        aliases: &["date", "uploaded"],
        title: "Published",
        kind: Kind::Date,
        source: Source::Details,
        description: "Publish date and time, to the second. For a stream, when it went (or goes) live: YouTube's publish date falls before the start or after the end of a stream.",
        shown: true,
        get: |r, _| r.published().map_or(Val::Unknown, |(u, o)| Val::Date(u, o)),
    },
    Field {
        name: "age",
        aliases: &[],
        title: "Age",
        kind: Kind::Text,
        source: Source::Search,
        description: "How old the list said the video is (\"3 days ago\"), as YouTube wrote it.",
        shown: false,
        get: |r, _| opt_t(&r.age),
    },
    Field {
        name: "likes",
        aliases: &["like"],
        title: "Likes",
        kind: Kind::Count,
        source: Source::Details,
        description: "Like count (unknown when the channel hides it).",
        shown: true,
        get: |r, _| u64f(r.details.as_ref().and_then(|d| d.likes)),
    },
    Field {
        name: "views_per_day",
        aliases: &["vpd"],
        title: "Views/day",
        kind: Kind::Number,
        source: Source::Computed,
        description: "Views divided by days since publishing (at least one day).",
        shown: false,
        get: |r, now| match (r.views(), r.published()) {
            (Some(v), Some((p, _))) => Val::Num(v as f64 / (((now - p) as f64) / 86400.0).max(1.0)),
            _ => Val::Unknown,
        },
    },
    Field {
        name: "likes_per_100_views",
        aliases: &["like_rate", "lpv"],
        title: "Likes/100 views",
        kind: Kind::Number,
        source: Source::Computed,
        description: "Likes for every 100 views.",
        shown: false,
        get: |r, _| match (r.details.as_ref().and_then(|d| d.likes), r.views()) {
            (Some(l), Some(v)) if v > 0 => Val::Num(l as f64 * 100.0 / v as f64),
            _ => Val::Unknown,
        },
    },
    Field {
        name: "live",
        aliases: &[],
        title: "Live",
        kind: Kind::Bool,
        source: Source::Search,
        description: "Live now.",
        shown: false,
        get: |r, _| Val::Bool(r.live || r.details.as_ref().is_some_and(|d| d.live_now)),
    },
    Field {
        name: "short",
        aliases: &["shorts"],
        title: "Short",
        kind: Kind::Bool,
        source: Source::Search,
        description: "A Short (listed in a Shorts shelf, or marked as one in its details).",
        shown: false,
        get: |r, _| Val::Bool(r.is_short()),
    },
    Field {
        name: "live_start",
        aliases: &["start"],
        title: "Live start",
        kind: Kind::Date,
        source: Source::Details,
        description: "When a stream went live, or is scheduled to (also from the list for an upcoming stream).",
        shown: false,
        get: |r, _| {
            r.details
                .as_ref()
                .and_then(|d| d.live_start)
                .or(r.upcoming.map(|u| (u, 0)))
                .map_or(Val::Unknown, |(u, o)| Val::Date(u, o))
        },
    },
    Field {
        name: "live_end",
        aliases: &["end"],
        title: "Live end",
        kind: Kind::Date,
        source: Source::Details,
        description: "When a stream ended.",
        shown: false,
        get: |r, _| {
            r.details
                .as_ref()
                .and_then(|d| d.live_end)
                .map_or(Val::Unknown, |(u, o)| Val::Date(u, o))
        },
    },
    Field {
        name: "category",
        aliases: &["cat"],
        title: "Category",
        kind: Kind::Text,
        source: Source::Details,
        description: "YouTube's category (\"Travel & Events\").",
        shown: false,
        get: |r, _| r.details.as_ref().map_or(Val::Unknown, |d| opt_t(&d.category)),
    },
    Field {
        name: "tags",
        aliases: &["tag", "keywords"],
        title: "Tags",
        kind: Kind::List,
        source: Source::Details,
        description: "The uploader's tags (keywords).",
        shown: false,
        get: |r, _| r.details.as_ref().map_or(Val::Unknown, |d| list(&d.tags)),
    },
    Field {
        name: "snippet",
        aliases: &[],
        title: "Snippet",
        kind: Kind::Text,
        source: Source::Search,
        description: "The lines of the description the list showed.",
        shown: false,
        get: |r, _| opt_t(&r.snippet),
    },
    Field {
        name: "description",
        aliases: &["desc"],
        title: "Description",
        kind: Kind::Text,
        source: Source::Details,
        description: "The full description.",
        shown: false,
        get: |r, _| r.details.as_ref().map_or(Val::Unknown, |d| t(&d.description)),
    },
    Field {
        name: "badges",
        aliases: &["badge"],
        title: "Badges",
        kind: Kind::List,
        source: Source::Search,
        description: "The badges the list showed (New, 4K, CC, LIVE, ...).",
        shown: false,
        get: |r, _| list(&r.badges),
    },
    Field {
        name: "chapters",
        aliases: &["chapter"],
        title: "Chapters",
        kind: Kind::List,
        source: Source::Search,
        description: "The chapters the list showed, each as \"0:00 Title\"; a number in the filter compares their count (chapters:>5).",
        shown: false,
        get: |r, _| list(&r.chapters),
    },
    Field {
        name: "comments",
        aliases: &["comment"],
        title: "Comments",
        kind: Kind::Count,
        source: Source::Social,
        description: "Comment count, as YouTube rounds it (\"112K\"); fetched only while used.",
        shown: false,
        get: |r, _| u64f(r.social.as_ref().and_then(|s| s.comments)),
    },
    Field {
        name: "subscribers",
        aliases: &["subs"],
        title: "Subscribers",
        kind: Kind::Count,
        source: Source::Social,
        description: "The channel's subscribers, as YouTube rounds them (\"1.66M\"); fetched only while used, kept per channel.",
        shown: false,
        get: |r, _| u64f(r.social.as_ref().and_then(|s| s.subscribers)),
    },
    Field {
        name: "captions",
        aliases: &["caption", "subtitles", "cc"],
        title: "Captions",
        kind: Kind::List,
        source: Source::Streams,
        description: "Caption languages (\"en\", \"ja (auto)\" for automatic ones); fetched only while used.",
        shown: false,
        get: |r, _| r.streams.as_ref().map_or(Val::Unknown, |s| list(&s.captions)),
    },
    Field {
        name: "resolution",
        aliases: &["res", "height"],
        title: "Resolution",
        kind: Kind::Number,
        source: Source::Streams,
        description: "Height of the highest video stream (2160 for 4K); fetched only while used. The filter takes 1080, 1080p, 4k.",
        shown: false,
        get: |r, _| r.streams.as_ref().map_or(Val::Unknown, |s| opt_n(s.height)),
    },
    Field {
        name: "fps",
        aliases: &["framerate"],
        title: "FPS",
        kind: Kind::Number,
        source: Source::Streams,
        description: "Highest frame rate; fetched only while used.",
        shown: false,
        get: |r, _| r.streams.as_ref().map_or(Val::Unknown, |s| opt_n(s.fps)),
    },
    Field {
        name: "codecs",
        aliases: &["codec"],
        title: "Codecs",
        kind: Kind::List,
        source: Source::Streams,
        description: "Codecs of the video and audio streams (av1, vp9, h264, opus, aac); fetched only while used.",
        shown: false,
        get: |r, _| r.streams.as_ref().map_or(Val::Unknown, |s| list(&s.codecs)),
    },
    Field {
        name: "id",
        aliases: &[],
        title: "Video id",
        kind: Kind::Text,
        source: Source::Search,
        description: "The video's id.",
        shown: false,
        get: |r, _| t(&r.id),
    },
    Field {
        name: "url",
        aliases: &[],
        title: "Link",
        kind: Kind::Text,
        source: Source::Search,
        description: "A plain watch link, ready for play.",
        shown: false,
        get: |r, _| Val::Text(Cow::Owned(r.url())),
    },
    Field {
        name: "channel_id",
        aliases: &[],
        title: "Channel id",
        kind: Kind::Text,
        source: Source::Search,
        description: "The channel's id, from the list or from the details.",
        shown: false,
        get: |r, _| r.channel_id().map_or(Val::Unknown, t),
    },
    Field {
        name: "checked",
        aliases: &[],
        title: "Details fetched",
        kind: Kind::Date,
        source: Source::Details,
        description: "When the details were fetched (views and likes are fetched again after a day).",
        shown: false,
        get: |r, _| r.details.as_ref().map_or(Val::Unknown, |d| Val::Date(d.fetched, 0)),
    },
    Field {
        name: "watched",
        aliases: &[],
        title: "Watched",
        kind: Kind::Bool,
        source: Source::Watched,
        description: "The video is in the watched list: it was played in this app (is:watched, !is:watched).",
        shown: false,
        get: |r, _| Val::Bool(r.watched.is_some()),
    },
    Field {
        name: "percent_watched",
        aliases: &["percent", "progress"],
        title: "% Watched",
        kind: Kind::Number,
        source: Source::Watched,
        description: "How far the video was watched in this app, in percent; 100 when it was seen to the end.",
        shown: false,
        get: |r, _| opt_n(r.watched.as_ref().and_then(|w| w.percent())),
    },
    Field {
        name: "stopped_at",
        aliases: &["stopped"],
        title: "Stopped at",
        kind: Kind::Seconds,
        source: Source::Watched,
        description: "Where the video was stopped the last time; playing it from the table goes on there.",
        shown: false,
        get: |r, _| opt_n(r.watched.as_ref().and_then(|w| w.at_s).map(f64::floor)),
    },
    Field {
        name: "last_watched",
        aliases: &["watched_on"],
        title: "Last watched",
        kind: Kind::Date,
        source: Source::Watched,
        description: "When the video was last watched in this app.",
        shown: false,
        get: |r, _| r.watched.as_ref().map_or(Val::Unknown, |w| Val::Date(w.last, 0)),
    },
    Field {
        name: "finished",
        aliases: &[],
        title: "Finished",
        kind: Kind::Bool,
        source: Source::Watched,
        description: "The video was seen to the end: the last 5 percent, but at least 30 seconds and at most 3 minutes; only the last 5 percent of one under 2 minutes.",
        shown: false,
        get: |r, _| opt_b(r.watched.as_ref().map(|w| w.finished())),
    },
    Field {
        name: "times_watched",
        aliases: &["times"],
        title: "Times",
        kind: Kind::Count,
        source: Source::Watched,
        description: "How often the video was watched in this app.",
        shown: false,
        get: |r, _| opt_n(r.watched.as_ref().map(|w| w.times)),
    },
];

/// The JSON type of a field's value.
fn json_type(k: Kind) -> Value {
    match k {
        Kind::Text | Kind::Language => json!({"type": "string"}),
        Kind::Count => json!({"type": "integer", "minimum": 0}),
        Kind::Number | Kind::Seconds => json!({"type": "number"}),
        Kind::Date => json!({"type": "string", "format": "date-time"}),
        Kind::Bool => json!({"type": "boolean"}),
        Kind::List => json!({"type": "array", "items": {"type": "string"}}),
    }
}

/// The JSON Schema of a row, from FIELDS (`only`: these fields; None: all). Unknown values are left out of a row.
pub fn row_schema(only: Option<&[usize]>) -> Value {
    let mut props = serde_json::Map::new();
    for (i, f) in FIELDS.iter().enumerate() {
        if only.is_some_and(|o| !o.contains(&i)) {
            continue;
        }
        let mut t = json_type(f.kind);
        t["description"] = json!(format!("{} [{}]", f.description, f.source.name()));
        props.insert(f.name.to_string(), t);
    }
    json!({"type": "object", "required": ["id", "url"], "description": "One video (rows.rs). A field whose value is not known yet is left out.", "properties": props})
}

/// Every field, for a table view and the protocol: name, aliases, column title, kind, source, whether it is fetched
/// only while used, and whether a new table shows it.
pub fn fields_json() -> Value {
    json!(
        FIELDS
            .iter()
            .map(
                |f| json!({"name": f.name, "aliases": f.aliases, "title": f.title, "kind": f.kind.name(), "source": f.source.name(),
            "on_demand": f.source.on_demand(), "shown": f.shown, "description": f.description})
            )
            .collect::<Vec<_>>()
    )
}

/// The fields a list itself gives (source "search"): what a search answer holds for each video.
pub fn list_fields() -> Vec<usize> {
    FIELDS
        .iter()
        .enumerate()
        .filter(|(_, f)| f.source == Source::Search)
        .map(|(i, _)| i)
        .collect()
}

/// A field by its name or one of its aliases (any case).
pub fn field(name: &str) -> Option<usize> {
    let n = name.to_ascii_lowercase();
    FIELDS.iter().position(|f| f.name == n || f.aliases.contains(&n.as_str()))
}

/// One video in a list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: Box<str>,
    /// YouTube's order in this list, from 0.
    pub rank: u32,
    /// The title as the list showed it.
    pub title: Box<str>,
    pub channel: Option<Box<str>>,
    pub channel_id: Option<Box<str>>,
    pub handle: Option<Box<str>>,
    pub verified: Option<bool>,
    pub duration_s: Option<u32>,
    pub views: Option<u64>,
    /// The list gave the views rounded (a Short's "7.5K views").
    pub views_rounded: bool,
    pub watching: Option<u64>,
    pub live: bool,
    pub short: bool,
    /// An upcoming stream's scheduled start.
    pub upcoming: Option<i64>,
    /// The publish time when the list itself gives it (a channel's feed does).
    pub listed_published: Option<(i64, i16)>,
    pub age: Option<Box<str>>,
    pub snippet: Option<Box<str>>,
    /// One badge per line.
    pub badges: Box<str>,
    /// One chapter per line, "0:00 Title".
    pub chapters: Box<str>,
    pub details: Option<Box<Details>>,
    pub social: Option<Box<Social>>,
    pub streams: Option<Box<Streams>>,
    /// What the watched list on this Mac says about it.
    pub watched: Option<Box<Watched>>,
    /// Sources (`Source::bit`) YouTube answered with nothing for this video (removed, private): never known.
    pub unavailable: u8,
    /// Sources whose request failed this session: not known, and not asked again until `enrich start`.
    pub failed: u8,
}

/// Why a cell shows what it shows: a value, or one of three kinds of no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellState {
    Known = 0,
    /// Its request is still to come.
    Loading = 1,
    /// Not known, and nothing is fetching it (the fetcher stopped, its request failed, or the answer does not say it).
    Unknown = 2,
    /// YouTube gives no such value for this video (hidden likes, a live stream's length).
    Unavailable = 3,
}

impl CellState {
    pub fn name(self) -> &'static str {
        match self {
            CellState::Known => "known",
            CellState::Loading => "loading",
            CellState::Unknown => "unknown",
            CellState::Unavailable => "unavailable",
        }
    }
}

/// From InnerTube `player` (WEB): everything a row needs beyond the search page, about 1.4 KB per video.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Details {
    /// When fetched (seconds since 1970).
    pub fetched: i64,
    /// The original title.
    pub title: Box<str>,
    pub published: Option<(i64, i16)>,
    pub likes: Option<u64>,
    pub views: Option<u64>,
    pub duration_s: Option<u32>,
    pub category: Option<Box<str>>,
    /// One tag per line.
    pub tags: Box<str>,
    pub description: Box<str>,
    pub live_start: Option<(i64, i16)>,
    pub live_end: Option<(i64, i16)>,
    pub live_now: bool,
    pub short: bool,
    /// The channel, for rows whose list does not give it (a Shorts shelf).
    pub channel: Option<Box<str>>,
    pub channel_id: Option<Box<str>>,
    pub handle: Option<Box<str>>,
    /// The request asked for the channel. False in entries cached by versions that did not: a row that needs the channel
    /// gets its details once more (`Row::channel_to_come`).
    pub channel_asked: bool,
}

/// From InnerTube `next`: counts YouTube shows rounded.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Social {
    pub fetched: i64,
    pub comments: Option<u64>,
    pub subscribers: Option<u64>,
    /// The channel's verified badge.
    pub verified: Option<bool>,
    /// The request asked for the badge (false in older cache entries and in what a play gives).
    pub verified_asked: bool,
}

/// From InnerTube `player` (IOS), metadata only: caption languages and the formats' sizes and codecs.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Streams {
    pub fetched: i64,
    /// One language per line.
    pub captions: Box<str>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    /// One codec per line.
    pub codecs: Box<str>,
    /// The original sound's language, and how it is known.
    pub language: Option<(Box<str>, LanguageFrom)>,
    /// How many other languages the sound comes in.
    pub dubs: Option<u32>,
    /// The request asked for the sound tracks. False in entries cached by versions that did not: they are fetched once
    /// more while the language is used.
    pub language_asked: bool,
}

/// An entry of the watched list (watched.rs), without what the row has already.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Watched {
    /// When it was last watched (seconds since 1970).
    pub last: i64,
    /// Where it stopped, and how long it is; None for a live stream.
    pub at_s: Option<f64>,
    pub length_s: Option<f64>,
    pub times: u32,
    pub language: Option<(Box<str>, LanguageFrom)>,
}

/// How a video's language is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageFrom {
    /// YouTube marks the original sound track.
    Original,
    /// Inferred from the automatic captions, which follow what is spoken.
    Captions,
}

impl LanguageFrom {
    pub fn name(self) -> &'static str {
        match self {
            LanguageFrom::Original => "original track",
            LanguageFrom::Captions => "automatic captions",
        }
    }
}

/// The original sound's language and the number of dubs, from the sound tracks (language, marked as the original) and
/// the automatic captions' languages. A dubbed video has automatic captions for every dub, so captions say something
/// only when they are in one language and the sound is too. Uploaded captions say nothing: they are often translations.
pub fn spoken<'a>(
    tracks: impl IntoIterator<Item = (&'a str, bool)>,
    auto_captions: impl IntoIterator<Item = &'a str>,
) -> (Option<(Box<str>, LanguageFrom)>, u32) {
    let mut langs: Vec<String> = vec![];
    let mut original = None;
    for (l, marked) in tracks {
        let Some(l) = crate::lang::canonical(l) else { continue };
        if marked && original.is_none() {
            original = Some((l.as_str().into(), LanguageFrom::Original));
        }
        if !langs.contains(&l) {
            langs.push(l);
        }
    }
    let dubs = langs.len().saturating_sub(1) as u32;
    if original.is_none() && dubs == 0 {
        let mut auto: Vec<&str> = auto_captions.into_iter().collect();
        auto.sort();
        auto.dedup();
        if let [one] = auto.as_slice() {
            original = crate::lang::canonical(one).map(|l| (l.into(), LanguageFrom::Captions));
        }
    }
    (original, dubs)
}

impl Row {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.id)
    }
    /// The original title once known, else the listed one.
    pub fn is_short(&self) -> bool {
        self.short || self.details.as_ref().is_some_and(|d| d.short)
    }
    pub fn title(&self) -> &str {
        self.details.as_ref().map_or(&self.title, |d| &d.title)
    }
    /// The channel's name: the list's (which can name several collaborating channels), else the details'.
    pub fn channel(&self) -> Option<&str> {
        self.channel.as_deref().or_else(|| self.details.as_ref()?.channel.as_deref())
    }
    pub fn channel_id(&self) -> Option<&str> {
        self.channel_id.as_deref().or_else(|| self.details.as_ref()?.channel_id.as_deref())
    }
    pub fn handle(&self) -> Option<&str> {
        self.handle.as_deref().or_else(|| self.details.as_ref()?.handle.as_deref())
    }
    pub fn verified(&self) -> Option<bool> {
        self.verified.or_else(|| self.social.as_ref()?.verified)
    }
    /// What a request for another video of the same channel said about the channel.
    pub fn learn_channel(&mut self, subscribers: Option<u64>, verified: Option<bool>) {
        if subscribers.is_some() || verified.is_some() {
            let s = self.social.get_or_insert_default();
            s.subscribers = subscribers.or(s.subscribers);
            s.verified = verified.or(s.verified);
        }
    }
    /// The details were cached before they gave the channel, and nothing else gives it: they are fetched again, once.
    pub fn channel_to_come(&self) -> bool {
        self.details.as_ref().is_some_and(|d| !d.channel_asked) && (self.channel().is_none() || self.channel_id().is_none())
    }
    /// The original sound's language, and how it is known.
    pub fn language(&self) -> Option<(&str, LanguageFrom)> {
        let own = self.streams.as_ref().and_then(|s| s.language.as_ref());
        let kept = || self.watched.as_ref()?.language.as_ref();
        own.or_else(kept).map(|(l, from)| (&**l, *from))
    }
    /// More about a cell, for its tooltip and VoiceOver: how sure the language is. Only `has_note` fields have one.
    pub fn note(&self, f: usize) -> &'static str {
        if !has_note(f) {
            return "";
        }
        match self.language() {
            Some((_, LanguageFrom::Original)) => "YouTube marks this as the original sound track",
            Some((_, LanguageFrom::Captions)) => "Inferred from YouTube's automatic captions, which can be wrong",
            None if self.streams.as_ref().is_some_and(|s| s.language_asked) => {
                "Not known: YouTube marks no original sound track, and no automatic captions tell the language"
            }
            None => "",
        }
    }
    pub fn views(&self) -> Option<u64> {
        self.details.as_ref().and_then(|d| d.views).or(self.views)
    }
    /// When the video was published (from the details, or from the list when it says); for a stream, when it went live (YouTube's publish date of a stream falls
    /// before its start or after its end).
    pub fn published(&self) -> Option<(i64, i16)> {
        match &self.details {
            Some(d) => d.live_start.or(d.published).or(self.listed_published),
            None => self.listed_published,
        }
    }

    /// A value by field index.
    pub fn get(&self, f: usize, now: i64) -> Val<'_> {
        (FIELDS[f].get)(self, now)
    }

    /// Why the field's cell is empty, or that it is known. `fetching`: the fetcher runs or will (not stopped, not paused).
    pub fn cell_state(&self, f: usize, now: i64, fetching: bool) -> CellState {
        if self.get(f, now) != Val::Unknown {
            return CellState::Known;
        }
        let source = match FIELDS[f].source {
            Source::Computed => Source::Details,
            // The details give these too when the list did not.
            Source::Search
                if matches!(
                    FIELDS[f].name,
                    "duration_s" | "views" | "views_exact" | "channel" | "channel_id" | "handle"
                ) =>
            {
                Source::Details
            }
            Source::Search if FIELDS[f].name == "verified" => Source::Social,
            s => s,
        };
        let sound = matches!(FIELDS[f].name, "language" | "language_source" | "dubs");
        let fetched = match source {
            Source::Details if matches!(FIELDS[f].name, "channel" | "channel_id" | "handle") => {
                self.details.is_some() && !self.channel_to_come()
            }
            Source::Details => self.details.is_some(),
            Source::Social if FIELDS[f].name == "verified" => self.social.as_ref().is_some_and(|s| s.verified_asked),
            Source::Social => self.social.as_ref().is_some_and(|s| s.fetched != 0),
            Source::Streams => self.streams.as_ref().is_some_and(|s| s.language_asked || !sound),
            Source::Search | Source::Computed | Source::Watched => true,
        };
        if fetched && sound && FIELDS[f].name != "dubs" {
            // The video has a language; YouTube's answer just does not say which.
            CellState::Unknown
        } else if fetched || self.unavailable & source.bit() != 0 {
            CellState::Unavailable
        } else if fetching && self.failed & source.bit() == 0 {
            CellState::Loading
        } else {
            CellState::Unknown
        }
    }

    /// The row as JSON: the given fields (all when None), unknown ones left out.
    pub fn to_json(&self, fields: Option<&[usize]>, now: i64) -> Value {
        let mut o = serde_json::Map::new();
        let all: Vec<usize>;
        let fs = match fields {
            Some(f) => f,
            None => {
                all = (0..FIELDS.len()).collect();
                &all
            }
        };
        for &f in fs {
            let v = json_value(&self.get(f, now));
            if !v.is_null() {
                o.insert(FIELDS[f].name.to_string(), v);
            }
        }
        Value::Object(o)
    }
}

/// A value in JSON: dates as RFC 3339 with the offset they came with.
pub fn json_value(v: &Val) -> Value {
    match v {
        Val::Unknown => Value::Null,
        Val::Text(s) => json!(s),
        Val::Num(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(*n as i64),
        Val::Num(n) => json!((n * 1000.0).round() / 1000.0),
        Val::Date(u, o) => json!(rfc3339(*u, *o)),
        Val::Bool(b) => json!(b),
        Val::List(l) => json!(l),
    }
}

/// The text a cell shows and a copy carries: dates as "2026-12-08 14:13" in this Mac's time zone, seconds as 1:02:03,
/// numbers without separators (a spreadsheet reads them as numbers), lists joined with ", ", unknown as "".
pub fn cell_text(v: &Val, kind: Kind) -> String {
    match v {
        Val::Unknown => String::new(),
        Val::Text(s) if kind == Kind::Language => crate::lang::name(s).to_string(),
        Val::Text(s) => s.to_string(),
        Val::Num(n) if kind == Kind::Seconds => clock(*n),
        Val::Num(n) if n.fract() == 0.0 => format!("{}", *n as i64),
        Val::Num(n) => format!("{n:.2}"),
        Val::Date(u, _) => local_minute(*u),
        Val::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
        Val::List(l) => l.join(", "),
    }
}

/// A column's width in points when nobody set one.
pub fn default_width(f: usize) -> u32 {
    match FIELDS[f].name {
        "rank" => 40,
        // The columns shown at first fit the window's first width together (855 points).
        "title" => 230,
        "channel" => 120,
        "language" => 90,
        "title_search" => 290,
        "snippet" | "description" | "tags" | "chapters" | "url" => 260,
        "likes_per_100_views" => 110,
        "captions" | "category" | "handle" | "codecs" | "channel_id" => 140,
        "comments" | "subscribers" | "resolution" => 95,
        _ => match FIELDS[f].kind {
            Kind::Date => 130,
            Kind::Seconds | Kind::Bool => 75,
            Kind::Text | Kind::List | Kind::Language => 110,
            Kind::Count | Kind::Number => 85,
        },
    }
}

/// Whether a field's cells can say more (`Row::note`).
pub fn has_note(f: usize) -> bool {
    FIELDS[f].kind == Kind::Language
}

/// Numbers and lengths line up on the right.
pub fn right_aligned(f: usize) -> bool {
    matches!(FIELDS[f].kind, Kind::Count | Kind::Number | Kind::Seconds)
}

/// The same of a position, which is not rounded up: what was reached.
pub fn clock_down(secs: f64) -> String {
    clock(secs.floor())
}

/// "1:23:45" or "4:05".
pub fn clock(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Civil date from days since 1970 (Howard Hinnant's algorithm).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970 of a civil date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// "2026-12-26T05:35:50-08:00".
pub fn rfc3339(unix: i64, offset_min: i16) -> String {
    let local = unix + i64::from(offset_min) * 60;
    let (y, mo, d) = civil(local.div_euclid(86400));
    let s = local.rem_euclid(86400);
    let off = if offset_min == 0 {
        "Z".to_string()
    } else {
        let a = offset_min.unsigned_abs();
        format!("{}{:02}:{:02}", if offset_min < 0 { '-' } else { '+' }, a / 60, a % 60)
    };
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}{off}", s / 3600, s / 60 % 60, s % 60)
}

/// Parse RFC 3339 ("2026-12-26T05:35:50-08:00", "...Z", fractions ignored) into seconds and the offset in minutes.
pub fn parse_rfc3339(s: &str) -> Option<(i64, i16)> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let off: i64 = match rest {
        "Z" | "z" | "" => 0,
        r if r.len() == 6 && (r.starts_with('+') || r.starts_with('-')) && &r[3..4] == ":" => {
            let v = r[1..3].parse::<i64>().ok()? * 60 + r[4..6].parse::<i64>().ok()?;
            if r.starts_with('-') { -v } else { v }
        }
        _ => return None,
    };
    let unix = days_from_civil(y, mo as u32, d as u32) * 86400 + h * 3600 + mi * 60 + se - off * 60;
    Some((unix, off as i16))
}

/// This Mac's UTC offset in seconds at a moment (its time zone, daylight saving included).
pub fn local_offset(unix: i64) -> i64 {
    // SAFETY: localtime_r writes only into the struct it is given.
    unsafe {
        let t: libc::time_t = unix as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff as i64
    }
}

/// "2026-12-08 14:13" in this Mac's time zone.
pub fn local_minute(unix: i64) -> String {
    let local = unix + local_offset(unix);
    let (y, m, d) = civil(local.div_euclid(86400));
    let s = local.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", s / 3600, s / 60 % 60)
}

/// The start of the local day containing `unix`.
pub fn local_day_start(unix: i64) -> i64 {
    let off = local_offset(unix);
    let local = unix + off;
    local - local.rem_euclid(86400) - off
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A count as YouTube writes it, exact or rounded: "1,234 views", "No views", "93 watching", "7.5K", "1.66M
/// subscribers", "1.66 million subscribers", "112K". Returns the number and whether it was rounded.
pub fn parse_count(t: &str) -> Option<(u64, bool)> {
    let t = t.trim();
    if t.starts_with("No ") || t.eq_ignore_ascii_case("no") {
        return Some((0, false));
    }
    let mut words = t.split_whitespace();
    let first = words.next()?;
    let num: String = first.chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    if num.is_empty() {
        return None;
    }
    let suffix = first.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ',');
    let mult = match suffix.to_ascii_lowercase().as_str() {
        "k" => 1e3,
        "m" => 1e6,
        "b" => 1e9,
        "" => match words.next().map(str::to_ascii_lowercase).as_deref() {
            Some("thousand") => 1e3,
            Some("million") => 1e6,
            Some("billion") => 1e9,
            _ => 1.0,
        },
        _ => return None,
    };
    let n: f64 = num.parse().ok()?;
    Some(((n * mult).round() as u64, mult > 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_has_a_unique_name() {
        let mut names: Vec<&str> = FIELDS
            .iter()
            .flat_map(|f| std::iter::once(f.name).chain(f.aliases.iter().copied()))
            .collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n, "a field name or alias is used twice");
        assert_eq!(field("LENGTH"), field("duration_s"));
        assert!(field("nonsense").is_none());
    }

    #[test]
    fn counts_as_youtube_writes_them() {
        assert_eq!(parse_count("1,234 views"), Some((1234, false)));
        assert_eq!(parse_count("No views"), Some((0, false)));
        assert_eq!(parse_count("93 watching"), Some((93, false)));
        assert_eq!(parse_count("7.5K views"), Some((7500, true)));
        assert_eq!(parse_count("1.66M subscribers"), Some((1_660_000, true)));
        assert_eq!(parse_count("1.66 million subscribers"), Some((1_660_000, true)));
        assert_eq!(parse_count("112K"), Some((112_000, true)));
        assert_eq!(parse_count("2B views"), Some((2_000_000_000, true)));
        assert_eq!(parse_count("views"), None);
        assert_eq!(parse_count(""), None);
    }

    #[test]
    fn dates_round_trip_with_their_offset() {
        let (u, o) = parse_rfc3339("2026-12-26T05:35:50-08:00").unwrap();
        assert_eq!(o, -480);
        assert_eq!(u, parse_rfc3339("2026-12-26T13:35:50Z").unwrap().0);
        assert_eq!(rfc3339(u, o), "2026-12-26T05:35:50-08:00");
        assert_eq!(rfc3339(u, 0), "2026-12-26T13:35:50Z");
        assert_eq!(
            parse_rfc3339("2026-12-07T20:32:35+00:00"),
            Some((parse_rfc3339("2026-12-07T20:32:35Z").unwrap().0, 0))
        );
        assert_eq!(
            parse_rfc3339("2026-12-07T20:32:35.123Z").map(|x| x.0),
            parse_rfc3339("2026-12-07T20:32:35Z").map(|x| x.0)
        );
        assert!(parse_rfc3339("yesterday").is_none());
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock(245.0), "4:05");
    }

    #[test]
    fn stream_dates_use_the_live_start() {
        let mut r = Row {
            id: "aaaaaaaaaaa".into(),
            title: "T".into(),
            ..Default::default()
        };
        assert_eq!(r.get(field("published").unwrap(), 0), Val::Unknown);
        let start = parse_rfc3339("2026-12-07T20:32:35+00:00").unwrap();
        r.details = Some(Box::new(Details {
            title: "Original".into(),
            published: parse_rfc3339("2026-12-07T13:27:31-08:00"),
            live_start: Some(start),
            ..Default::default()
        }));
        assert_eq!(r.get(field("published").unwrap(), 0), Val::Date(start.0, 0));
        assert_eq!(r.title(), "Original");
        assert_eq!(r.get(field("title_search").unwrap(), 0), t("T"));
    }

    #[test]
    fn an_empty_cell_says_why() {
        let f = |n: &str| field(n).unwrap();
        let mut r = Row {
            id: "aaaaaaaaaaa".into(),
            ..Default::default()
        };
        assert_eq!(r.cell_state(f("title"), 0, true), CellState::Known);
        assert_eq!(r.cell_state(f("likes"), 0, true), CellState::Loading);
        assert_eq!(r.cell_state(f("likes"), 0, false), CellState::Unknown, "the fetcher stopped");
        assert_eq!(
            r.cell_state(f("length"), 0, true),
            CellState::Loading,
            "the details give a length too"
        );
        assert_eq!(
            r.cell_state(f("snippet"), 0, true),
            CellState::Unavailable,
            "only the list gives it"
        );
        assert_eq!(r.cell_state(f("vpd"), 0, true), CellState::Loading, "computed from the details");
        r.failed = Source::Details.bit();
        assert_eq!(
            r.cell_state(f("likes"), 0, true),
            CellState::Unknown,
            "a failed request is not asked again"
        );
        r.failed = 0;
        r.unavailable = Source::Details.bit();
        assert_eq!(r.cell_state(f("likes"), 0, true), CellState::Unavailable);
        assert_eq!(r.cell_state(f("captions"), 0, true), CellState::Loading, "another source");
        r.unavailable = 0;
        r.details = Some(Box::default());
        assert_eq!(r.cell_state(f("likes"), 0, true), CellState::Unavailable, "hidden likes");
        r.social = Some(Box::new(Social {
            subscribers: Some(5),
            ..Default::default()
        }));
        assert_eq!(r.cell_state(f("subs"), 0, true), CellState::Known);
        assert_eq!(
            r.cell_state(f("comments"), 0, true),
            CellState::Loading,
            "subscribers came from the channel"
        );
    }

    #[test]
    fn a_shorts_channel_comes_with_its_details() {
        let f = |n: &str| field(n).unwrap();
        let listed = Row {
            channel: Some("Listed".into()),
            verified: Some(false),
            ..Default::default()
        };
        assert_eq!(
            (listed.channel(), listed.verified()),
            (Some("Listed"), Some(false)),
            "before any details"
        );
        // As a Shorts shelf lists it: no channel at all.
        let mut r = Row {
            id: "sssssssss01".into(),
            short: true,
            ..Default::default()
        };
        for n in ["channel", "channel_id", "handle", "verified"] {
            assert_eq!(
                r.cell_state(f(n), 0, true),
                CellState::Loading,
                "{n}: not known yet, rather than not available"
            );
            assert_eq!(r.cell_state(f(n), 0, false), CellState::Unknown, "{n}: the fetcher stopped");
        }
        let mut d = Details {
            channel: Some("Fetched".into()),
            channel_id: Some("UCfetched".into()),
            handle: Some("@fetched".into()),
            channel_asked: true,
            ..Default::default()
        };
        r.details = Some(Box::new(d.clone()));
        let j = r.to_json(None, 0);
        assert_eq!(
            (&j["channel"], &j["channel_id"], &j["handle"]),
            (&json!("Fetched"), &json!("UCfetched"), &json!("@fetched"))
        );
        // What the list gave stays: it can name several collaborating channels.
        r.channel = Some("One and Two".into());
        assert_eq!((r.channel(), r.channel_id()), (Some("One and Two"), Some("UCfetched")));
        // Fetched, and YouTube names no channel.
        r.channel = None;
        d = Details {
            channel_asked: true,
            ..Default::default()
        };
        r.details = Some(Box::new(d));
        assert_eq!(r.cell_state(f("channel"), 0, true), CellState::Unavailable);
        // The verified badge comes with the subscribers.
        r.social = Some(Box::new(Social {
            fetched: 1,
            verified: Some(true),
            verified_asked: true,
            ..Default::default()
        }));
        assert_eq!(r.get(f("verified"), 0), Val::Bool(true));
    }

    #[test]
    fn a_language_is_a_code_in_json_and_a_name_in_a_cell() {
        let f = |n: &str| field(n).unwrap();
        let mut r = Row {
            streams: Some(Box::new(Streams {
                language: Some(("ja".into(), LanguageFrom::Captions)),
                dubs: Some(0),
                language_asked: true,
                ..Default::default()
            })),
            ..Default::default()
        };
        let j = r.to_json(None, 0);
        assert_eq!(
            (&j["language"], &j["language_source"], &j["dubs"]),
            (&json!("ja"), &json!("automatic captions"), &json!(0))
        );
        assert_eq!(cell_text(&r.get(f("language"), 0), Kind::Language), crate::lang::name("ja"));
        assert!(r.note(f("language")).starts_with("Inferred"));
        assert_eq!(r.note(f("title")), "");
        r.streams = Some(Box::new(Streams {
            language: Some(("en-US".into(), LanguageFrom::Original)),
            ..Default::default()
        }));
        assert_eq!(r.to_json(None, 0)["language_source"], "original track");
        assert!(r.note(f("language")).contains("original"));
        r.streams = None;
        assert_eq!(
            (r.note(f("language")), r.cell_state(f("language"), 0, true)),
            ("", CellState::Loading)
        );
        let at = |n: &str| FIELDS.iter().filter(|f| f.shown).position(|f| f.name == n).unwrap();
        assert_eq!(at("language"), at("duration_s") + 1, "shown beside the length");
        let first: u32 = (0..FIELDS.len()).filter(|&i| FIELDS[i].shown).map(default_width).sum();
        assert!(first <= 855, "the columns shown at first fit the window: {first}");
        assert!(FIELDS.len() < 63, "the window keeps a bit per field");
    }

    #[test]
    fn json_leaves_out_unknown_fields() {
        let r = Row {
            id: "aaaaaaaaaaa".into(),
            title: "T".into(),
            views: Some(5),
            ..Default::default()
        };
        let j = r.to_json(None, 0);
        assert_eq!(j["id"], "aaaaaaaaaaa");
        assert_eq!(j["views"], 5);
        assert_eq!(j["url"], "https://www.youtube.com/watch?v=aaaaaaaaaaa");
        assert!(j.get("likes").is_none());
        assert_eq!(j["live"], false);
    }
}
