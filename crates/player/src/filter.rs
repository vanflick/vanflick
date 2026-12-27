//! The table's filter: one line typed in the style of the Everything search tool, applied locally to the loaded rows.
//!
//! - A space between terms means AND; `|` means OR and binds before AND (`a b|c` is a AND (b OR c)); `!` negates a
//!   term; a lone `and` between terms is ignored.
//! - A plain word or a "quoted phrase" searches the titles (the original and the listed one) and the channel's name.
//! - `field:value` (or `field=value`) compares one field: text and list fields contain the value; numbers, counts,
//!   lengths and dates compare with `field:>v`, `field>v`, `>=`, `<`, `<=`, or a range `a..b` (either end may be left
//!   out). `field:unknown` matches rows whose value is not known yet; `is:live` is `live:yes`; `has:captions` matches
//!   rows where the field is known and not empty.
//! - A language is a code or a name: `language:en` is every English, `language:en-us` one, `language:japanese` a name in
//!   the system's language or in English.
//! - Units follow the field: lengths take h, m and s (`20m`, `1h30m`, `1:30:00`; a bare number is minutes); counts take
//!   k, m and b (`1m` is a million); dates are `2026`, `2026-12`, `2026-12-08`, `today`, `yesterday`, or relative
//!   (`7days`, `2weeks`, `3months`, `1year`, `24h`): `published:7days` and `published>7days` are the last seven days,
//!   `published<7days` older than that. Resolution takes 1080, 1080p and 4k.
//!
//! A row whose value is not known yet is never counted as a match, not even under `!`: each row is a match, not a
//! match, or unknown (three-valued logic), and the counts say how many of each.
use crate::rows::{self, FIELDS, Kind, Row, Val};

/// A filter that did not parse: where (in characters from 0) and why.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub position: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} (at character {})", self.message, self.position + 1)
    }
}

/// The answer for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    Yes,
    No,
    Unknown,
}

impl Truth {
    fn not(self) -> Truth {
        match self {
            Truth::Yes => Truth::No,
            Truth::No => Truth::Yes,
            Truth::Unknown => Truth::Unknown,
        }
    }
    fn of(b: bool) -> Truth {
        if b { Truth::Yes } else { Truth::No }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Op {
    /// Contains (text, list) or equals (numbers, bools, a date's day or month).
    Is,
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
    Range(Option<Bound>, Option<Bound>),
}

/// A compared value, already in the field's unit. A date is an interval [from, to).
#[derive(Debug, Clone, PartialEq)]
enum Bound {
    Num(f64),
    Interval(i64, i64),
    /// A time ago ("7days"): from then until now. `>` and `:` mean since then, `<` before then.
    Since(i64),
}

#[derive(Debug, Clone, PartialEq)]
enum Test {
    /// Free text: the titles and the channel contain it (already in lower case).
    Text(String),
    Unknown(usize),
    Has(usize),
    Str(usize, Op, String),
    /// A language by its code or (part of) its name; true: the whole of it.
    Language(usize, bool, String),
    Num(usize, Op, Bound),
    /// A list's number of entries.
    Count(usize, Op, Bound),
    Bool(usize, bool),
}

#[derive(Debug, Clone, PartialEq)]
struct Term {
    negated: bool,
    test: Test,
}

/// A parsed filter: AND of ORs of terms.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Filter {
    all: Vec<Vec<Term>>,
}

/// How many rows match, do not match, and are not known yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    pub matching: usize,
    pub not_matching: usize,
    pub unknown: usize,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// The fields the filter reads (so the fetcher fills the ones fetched only while used).
    pub fn fields(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .all
            .iter()
            .flatten()
            .filter_map(|t| match &t.test {
                Test::Text(_) => None,
                Test::Unknown(f)
                | Test::Has(f)
                | Test::Str(f, ..)
                | Test::Language(f, ..)
                | Test::Num(f, ..)
                | Test::Count(f, ..)
                | Test::Bool(f, _) => Some(*f),
            })
            .collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn eval(&self, r: &Row, now: i64) -> Truth {
        let mut out = Truth::Yes;
        for group in &self.all {
            let mut g = Truth::No;
            for t in group {
                let mut v = t.test.eval(r, now);
                if t.negated {
                    v = v.not();
                }
                if v == Truth::Yes {
                    g = Truth::Yes;
                    break;
                }
                if v == Truth::Unknown {
                    g = Truth::Unknown;
                }
            }
            match g {
                Truth::No => return Truth::No,
                Truth::Unknown => out = Truth::Unknown,
                Truth::Yes => {}
            }
        }
        out
    }

    pub fn counts<'a>(&self, rows: impl IntoIterator<Item = &'a Row>, now: i64) -> Counts {
        let mut c = Counts::default();
        for r in rows {
            match self.eval(r, now) {
                Truth::Yes => c.matching += 1,
                Truth::No => c.not_matching += 1,
                Truth::Unknown => c.unknown += 1,
            }
        }
        c
    }
}

fn contains_ci(hay: &str, needle_lower: &str) -> bool {
    if hay.is_ascii() && needle_lower.is_ascii() {
        return hay.to_ascii_lowercase().contains(needle_lower);
    }
    hay.to_lowercase().contains(needle_lower)
}

fn cmp_num(op: &Op, x: f64, b: &Bound) -> bool {
    let n = match b {
        Bound::Num(n) => *n,
        Bound::Interval(..) | Bound::Since(_) => return false,
    };
    match op {
        Op::Is | Op::Eq => x == n,
        Op::Gt => x > n,
        Op::Ge => x >= n,
        Op::Lt => x < n,
        Op::Le => x <= n,
        Op::Range(..) => false,
    }
}

fn cmp_date(op: &Op, x: i64, b: &Bound) -> bool {
    let (from, to) = match b {
        Bound::Interval(a, z) => (*a, *z),
        Bound::Since(a) => return if matches!(op, Op::Lt | Op::Le) { x < *a } else { x >= *a },
        Bound::Num(_) => return false,
    };
    match op {
        Op::Is | Op::Eq => x >= from && x < to,
        Op::Gt => x >= to,
        Op::Ge => x >= from,
        Op::Lt => x < from,
        Op::Le => x < to,
        Op::Range(..) => false,
    }
}

fn in_range(lo: &Option<Bound>, hi: &Option<Bound>, x: f64) -> bool {
    let low = match lo {
        Some(Bound::Num(n)) => x >= *n,
        Some(Bound::Interval(a, _)) | Some(Bound::Since(a)) => x >= *a as f64,
        None => true,
    };
    let high = match hi {
        Some(Bound::Num(n)) => x <= *n,
        Some(Bound::Interval(_, z)) => x < *z as f64,
        Some(Bound::Since(a)) => x <= *a as f64,
        None => true,
    };
    low && high
}

impl Test {
    fn eval(&self, r: &Row, now: i64) -> Truth {
        match self {
            Test::Text(n) => {
                if contains_ci(r.title(), n) || contains_ci(&r.title, n) {
                    return Truth::Yes;
                }
                r.channel().map_or(Truth::Unknown, |c| Truth::of(contains_ci(c, n)))
            }
            Test::Unknown(f) => Truth::of(r.get(*f, now) == Val::Unknown),
            Test::Has(f) => match r.get(*f, now) {
                Val::Unknown => Truth::Unknown,
                Val::Text(s) => Truth::of(!s.is_empty()),
                Val::List(l) => Truth::of(!l.is_empty()),
                Val::Bool(b) => Truth::of(b),
                Val::Num(n) => Truth::of(n != 0.0),
                Val::Date(..) => Truth::Yes,
            },
            Test::Str(f, op, needle) => match r.get(*f, now) {
                Val::Unknown => Truth::Unknown,
                Val::Text(s) => Truth::of(match op {
                    Op::Eq => s.to_lowercase() == *needle,
                    _ => contains_ci(&s, needle),
                }),
                Val::List(l) => Truth::of(l.iter().any(|s| match op {
                    Op::Eq => s.to_lowercase() == *needle,
                    _ => contains_ci(s, needle),
                })),
                _ => Truth::No,
            },
            Test::Language(f, exact, word) => match r.get(*f, now) {
                Val::Text(code) => Truth::of(crate::lang::matches(&code, word, *exact)),
                _ => Truth::Unknown,
            },
            Test::Count(f, op, b) => match r.get(*f, now) {
                Val::List(l) => {
                    let n = l.len() as f64;
                    Truth::of(match op {
                        Op::Range(lo, hi) => in_range(lo, hi, n),
                        _ => cmp_num(op, n, b),
                    })
                }
                _ => Truth::Unknown,
            },
            Test::Num(f, op, b) => match r.get(*f, now) {
                Val::Unknown => Truth::Unknown,
                Val::Num(x) => Truth::of(match op {
                    Op::Range(lo, hi) => in_range(lo, hi, x),
                    _ => cmp_num(op, x, b),
                }),
                Val::Date(x, _) => Truth::of(match op {
                    Op::Range(lo, hi) => in_range(lo, hi, x as f64),
                    _ => cmp_date(op, x, b),
                }),
                _ => Truth::No,
            },
            Test::Bool(f, want) => match r.get(*f, now) {
                Val::Bool(b) => Truth::of(b == *want),
                Val::Unknown => Truth::Unknown,
                _ => Truth::No,
            },
        }
    }
}

// ---- What YouTube's own search can do of it

/// The part of a filter (and the sort) that YouTube's search understands, as its search parameters (`params`, the
/// base64 of a small protobuf, as YouTube's web page sends it), with a description of each term sent and of the terms
/// kept local. YouTube's limits are coarser (upload date: hour, day, week, month, year; length: under 4, 4 to 20, over
/// 20 minutes), so the local filter still applies to what comes back.
#[derive(Debug, Default, PartialEq)]
pub struct YouTubeLimits {
    pub params: Option<String>,
    pub sent: Vec<String>,
    pub local: Vec<String>,
}

impl YouTubeLimits {
    /// What the window says after such a search: what YouTube was asked for, and what only this Mac applies.
    pub fn text(&self) -> String {
        let sent = match self.sent.as_slice() {
            [] => "YouTube was asked for no limit".to_string(),
            s => format!("YouTube was asked for: {}", s.join(", ")),
        };
        match self.local.as_slice() {
            [] => sent,
            l => format!("{sent}. Applied here only: {}", l.join(", ")),
        }
    }
}

/// `sort`: the sort keys as (field, descending); YouTube takes one, and only two kinds.
pub fn youtube_limits(f: &Filter, sort: &[(usize, bool)], now: i64) -> YouTubeLimits {
    let mut out = YouTubeLimits::default();
    let (mut upload, mut duration) = (0u64, 0u64);
    let mut features: Vec<u64> = vec![];
    let field = |n: &str| rows::field(n).unwrap_or(usize::MAX);
    for group in &f.all {
        // Only a plain term ANDed with the rest can be sent; ORs and NOTs stay local.
        let [t] = group.as_slice() else {
            out.local.push("an OR group".into());
            continue;
        };
        if t.negated {
            out.local.push("a NOT term".into());
            continue;
        }
        let since = |b: &Bound| match b {
            Bound::Since(a) => Some(now - a),
            Bound::Interval(a, _) => Some(now - a),
            Bound::Num(_) => None,
        };
        let sent = |what: &str, out: &mut YouTubeLimits| out.sent.push(what.to_string());
        match &t.test {
            Test::Text(t) => out.local.push(format!("the text \"{t}\"")),
            Test::Num(fi, op, b) if *fi == field("published") && matches!(op, Op::Is | Op::Gt | Op::Ge) => match since(b) {
                Some(ago) => {
                    // YouTube's windows: the last hour, day, week, month, year; the smallest that holds the filter's.
                    let windows = [
                        (3600, 1, "uploaded in the last hour"),
                        (86400, 2, "uploaded today"),
                        (604_800, 3, "uploaded this week"),
                        (2_678_400, 4, "uploaded this month"),
                        (31_622_400, 5, "uploaded this year"),
                    ];
                    let (code, name) = windows.iter().find(|w| ago <= w.0).map_or((0, ""), |w| (w.1, w.2));
                    if code > 0 {
                        upload = code;
                        sent(name, &mut out);
                    } else {
                        out.local.push("a publish date older than a year".into());
                    }
                }
                None => out.local.push("a publish date".into()),
            },
            Test::Num(fi, op, b) if *fi == field("duration_s") => {
                let (lo, hi) = match (op, b) {
                    (Op::Lt | Op::Le, Bound::Num(n)) => (0.0, *n),
                    (Op::Gt | Op::Ge, Bound::Num(n)) => (*n, f64::INFINITY),
                    (Op::Range(lo, hi), _) => (
                        match lo {
                            Some(Bound::Num(n)) => *n,
                            _ => 0.0,
                        },
                        match hi {
                            Some(Bound::Num(n)) => *n,
                            _ => f64::INFINITY,
                        },
                    ),
                    _ => (0.0, f64::INFINITY),
                };
                let (code, name) = if hi <= 240.0 {
                    (1, "under 4 minutes")
                } else if lo >= 1200.0 {
                    (2, "over 20 minutes")
                } else if lo >= 240.0 && hi <= 1200.0 {
                    (3, "4 to 20 minutes")
                } else {
                    (0, "")
                };
                if code > 0 {
                    duration = code;
                    sent(name, &mut out);
                } else {
                    out.local.push("a length YouTube's groups do not fit".into());
                }
            }
            Test::Bool(fi, true) if *fi == field("live") => {
                features.push(8);
                sent("live", &mut out);
            }
            Test::Num(fi, Op::Ge | Op::Gt | Op::Is | Op::Eq, Bound::Num(h)) if *fi == field("resolution") => {
                if *h >= 2160.0 {
                    features.push(14);
                    sent("4K", &mut out);
                } else if *h >= 720.0 {
                    features.push(4);
                    sent("HD", &mut out);
                } else {
                    out.local.push("a resolution".into());
                }
            }
            // has:captions stays local: it matches automatic captions too, which YouTube's Subtitles/CC filter leaves out.
            Test::Str(fi, _, v) if *fi == field("badges") && (v == "4k" || v == "cc") => {
                features.push(if v == "4k" { 14 } else { 5 });
                sent(if v == "4k" { "4K" } else { "subtitles/CC" }, &mut out);
            }
            _ => out.local.push(FIELDS[t.test.field().unwrap_or(0)].name.to_string()),
        }
    }
    let mut sort_code = 0;
    for (i, &(fi, descending)) in sort.iter().enumerate() {
        if i == 0 && descending && fi == field("published") {
            out.sent.push("newest first".into());
            sort_code = 2;
        } else if i == 0 && descending && fi == field("views") {
            out.sent.push("most viewed first".into());
            sort_code = 3;
        } else {
            out.local.push(format!("the sort by {}", FIELDS[fi].title.to_lowercase()));
        }
    }
    // SearchParams { 1: sort, 2: Filters { 1: upload date, 3: duration, features as booleans } }
    let mut filters: Vec<u8> = vec![];
    let varint = |buf: &mut Vec<u8>, field: u64, v: u64| {
        buf.push((field << 3) as u8);
        let mut v = v;
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                buf.push(b);
                break;
            }
            buf.push(b | 0x80);
        }
    };
    if upload > 0 {
        varint(&mut filters, 1, upload);
    }
    if duration > 0 {
        varint(&mut filters, 3, duration);
    }
    features.sort();
    features.dedup();
    for feat in features {
        varint(&mut filters, feat, 1);
    }
    let mut msg: Vec<u8> = vec![];
    if sort_code > 0 {
        varint(&mut msg, 1, sort_code);
    }
    if !filters.is_empty() {
        msg.push(0x12);
        msg.push(filters.len() as u8);
        msg.extend(&filters);
    }
    if !msg.is_empty() {
        out.params = Some(base64(&msg));
    }
    out
}

impl Test {
    fn field(&self) -> Option<usize> {
        match self {
            Test::Text(_) => None,
            Test::Unknown(f)
            | Test::Has(f)
            | Test::Str(f, ..)
            | Test::Language(f, ..)
            | Test::Num(f, ..)
            | Test::Count(f, ..)
            | Test::Bool(f, _) => Some(*f),
        }
    }
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

// ---- Parsing

/// One whitespace-separated piece of the input: its start (in characters) and text, or a `|`.
#[derive(Debug)]
enum Tok {
    Bar(usize),
    /// `end`: just after its last character.
    Word {
        pos: usize,
        end: usize,
        raw: String,
        quoted_all: bool,
    },
}

fn tokenize(input: &str) -> Result<Vec<Tok>, ParseError> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '|' {
            out.push(Tok::Bar(i));
            i += 1;
            continue;
        }
        let start = i;
        let mut raw = String::new();
        let mut in_quote: Option<usize> = None;
        let mut quoted_all = c == '"';
        while i < chars.len() {
            let c = chars[i];
            if in_quote.is_some() {
                if c == '"' {
                    in_quote = None;
                } else {
                    raw.push(c);
                }
                i += 1;
                continue;
            }
            if c.is_whitespace() || c == '|' {
                break;
            }
            if c == '"' {
                in_quote = Some(i);
                if i != start && !(i == start + 1 && chars[start] == '!') {
                    quoted_all = false;
                }
                // A quote marks where text ends and operators can no longer start: keep a marker.
                raw.push('\u{1}');
            } else {
                raw.push(c);
            }
            i += 1;
        }
        if let Some(q) = in_quote {
            return Err(ParseError {
                position: q,
                message: "this quote is not closed".into(),
            });
        }
        if quoted_all && chars[start] == '!' {
            quoted_all = true;
        }
        out.push(Tok::Word {
            pos: start,
            end: i,
            raw,
            quoted_all,
        });
    }
    Ok(out)
}

/// Parse a filter. An empty or blank filter matches every row.
pub fn parse(input: &str) -> Result<Filter, ParseError> {
    let toks = tokenize(input)?;
    let mut all: Vec<Vec<Term>> = vec![];
    let mut group: Vec<Term> = vec![];
    let mut want_term = false; // after a `|`
    let mut last_bar = 0;
    for tok in toks {
        match tok {
            Tok::Bar(p) => {
                if group.is_empty() {
                    return Err(ParseError {
                        position: p,
                        message: "| needs a term on its left".into(),
                    });
                }
                if want_term {
                    return Err(ParseError {
                        position: p,
                        message: "two | in a row".into(),
                    });
                }
                want_term = true;
                last_bar = p;
            }
            Tok::Word { pos, raw, quoted_all, .. } => {
                if !want_term && !quoted_all && raw.eq_ignore_ascii_case("and") {
                    continue; // "a and b" is "a b"
                }
                let term = parse_term(pos, &raw, quoted_all)?;
                if !want_term && !group.is_empty() {
                    all.push(std::mem::take(&mut group));
                }
                group.push(term);
                want_term = false;
            }
        }
    }
    if want_term {
        return Err(ParseError {
            position: last_bar,
            message: "| needs a term on its right".into(),
        });
    }
    if !group.is_empty() {
        all.push(group);
    }
    Ok(Filter { all })
}

fn parse_term(pos: usize, raw: &str, quoted_all: bool) -> Result<Term, ParseError> {
    let mut negated = false;
    let mut s = raw;
    let mut p = pos;
    while let Some(r) = s.strip_prefix('!') {
        negated = !negated;
        s = r;
        p += 1;
    }
    let err = |at: usize, m: String| ParseError { position: at, message: m };
    if s.is_empty() {
        return Err(err(pos, "! needs a term after it".into()));
    }
    let text = |x: &str| x.replace('\u{1}', "").to_lowercase();
    if quoted_all {
        let t = text(s);
        if t.is_empty() {
            return Err(err(p, "an empty phrase".into()));
        }
        return Ok(Term {
            negated,
            test: Test::Text(t),
        });
    }
    // field, then an operator: ':' and/or one of > >= < <= =
    let name_end = s.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '#')).unwrap_or(s.len());
    let rest = &s[name_end..];
    let starts_op = rest.starts_with([':', '>', '<', '=']);
    if name_end == 0 || !starts_op {
        return Ok(Term {
            negated,
            test: Test::Text(text(s)),
        });
    }
    let name = &s[..name_end];
    let value_at = |consumed: usize| p + s[..consumed].chars().count();
    let lname = name.to_ascii_lowercase();
    if lname == "is" || lname == "has" {
        let Some(v) = rest.strip_prefix(':') else {
            return Err(err(value_at(name_end), format!("{lname} takes a field: {lname}:live")));
        };
        let f = rows::field(v).ok_or_else(|| err(value_at(name_end + 1), format!("unknown field {v}")))?;
        if lname == "is" {
            if FIELDS[f].kind != Kind::Bool {
                return Err(err(
                    value_at(name_end + 1),
                    format!("is: takes a yes-or-no field ({} is not one)", FIELDS[f].name),
                ));
            }
            return Ok(Term {
                negated,
                test: Test::Bool(f, true),
            });
        }
        return Ok(Term {
            negated,
            test: Test::Has(f),
        });
    }
    let Some(f) = rows::field(name) else {
        return Err(err(
            p,
            format!("unknown field {name} (put the term in quotes to search for the text)"),
        ));
    };
    let mut r = rest.strip_prefix(':').unwrap_or(rest);
    let op = if let Some(x) = r.strip_prefix(">=") {
        r = x;
        Op::Ge
    } else if let Some(x) = r.strip_prefix("<=") {
        r = x;
        Op::Le
    } else if let Some(x) = r.strip_prefix('>') {
        r = x;
        Op::Gt
    } else if let Some(x) = r.strip_prefix('<') {
        r = x;
        Op::Lt
    } else if let Some(x) = r.strip_prefix('=') {
        r = x;
        Op::Eq
    } else {
        Op::Is
    };
    let at = value_at(s.len() - r.len()); // r is the end of s
    let value = r.replace('\u{1}', "");
    if value.is_empty() {
        return Err(err(at, format!("{} needs a value", FIELDS[f].name)));
    }
    if value.eq_ignore_ascii_case("unknown") && !r.contains('\u{1}') {
        return Ok(Term {
            negated,
            test: Test::Unknown(f),
        });
    }
    let kind = FIELDS[f].kind;
    let fname = FIELDS[f].name;
    // A range a..b (numbers, counts, lengths and dates; list fields compare their count).
    if let Some((a, b)) = value.split_once("..") {
        if op != Op::Is {
            return Err(err(at, "a range takes no other operator".into()));
        }
        if matches!(kind, Kind::Text | Kind::Bool | Kind::Language) {
            return Err(err(at, format!("{fname} is not a number or a date, so it takes no range")));
        }
        let one = |x: &str, at: usize| -> Result<Option<Bound>, ParseError> {
            if x.is_empty() {
                return Ok(None);
            }
            bound(f, x).map(Some).map_err(|m| err(at, m))
        };
        let lo = one(a, at)?;
        let hi = one(b, at + a.chars().count() + 2)?;
        if lo.is_none() && hi.is_none() {
            return Err(err(at, "a range needs at least one end".into()));
        }
        let range = Op::Range(lo, hi);
        let test = if kind == Kind::List {
            Test::Count(f, range, Bound::Num(0.0))
        } else {
            Test::Num(f, range, Bound::Num(0.0))
        };
        return Ok(Term { negated, test });
    }
    let test = match kind {
        Kind::Text => {
            if !matches!(op, Op::Is | Op::Eq) {
                return Err(err(at, format!("{fname} is text: use {fname}:word")));
            }
            Test::Str(f, op, value.to_lowercase())
        }
        Kind::Language => {
            if !matches!(op, Op::Is | Op::Eq) {
                return Err(err(at, format!("{fname} is a code or a name: use {fname}:ja or {fname}:japanese")));
            }
            Test::Language(f, op == Op::Eq, value.to_lowercase())
        }
        Kind::List => {
            if matches!(op, Op::Is | Op::Eq) {
                Test::Str(f, op, value.to_lowercase())
            } else {
                let n: f64 = value
                    .parse()
                    .map_err(|_| err(at, format!("{fname} compares its number of entries: {fname}:>3")))?;
                Test::Count(f, op, Bound::Num(n))
            }
        }
        Kind::Bool => {
            if !matches!(op, Op::Is | Op::Eq) {
                return Err(err(at, format!("{fname} is yes or no")));
            }
            let b = match value.to_ascii_lowercase().as_str() {
                "yes" | "true" | "1" | "y" => true,
                "no" | "false" | "0" | "n" => false,
                _ => return Err(err(at, format!("{fname} takes yes or no, not {value}"))),
            };
            Test::Bool(f, b)
        }
        Kind::Count | Kind::Number | Kind::Seconds | Kind::Date => Test::Num(f, op, bound(f, &value).map_err(|m| err(at, m))?),
    };
    Ok(Term { negated, test })
}

// ---- Terms written by the column headers' menus

/// The filter line with a header menu's `term` for `field`: it takes the place of the field's own terms, and goes at
/// the end. None only removes them. OR groups are left alone (the menu did not write them).
pub fn with_term(input: &str, field: usize, term: Option<&str>) -> Result<String, ParseError> {
    parse(input)?;
    // The pieces between bars: a group is one word, or several joined by `|`.
    let mut groups: Vec<Vec<(usize, usize, String, bool)>> = vec![];
    let mut joined = false;
    for t in tokenize(input)? {
        match t {
            Tok::Bar(_) => joined = true,
            Tok::Word { raw, quoted_all, .. } if !joined && !quoted_all && raw.eq_ignore_ascii_case("and") => {}
            Tok::Word { pos, end, raw, quoted_all } => {
                match groups.last_mut().filter(|_| joined) {
                    Some(g) => g.push((pos, end, raw, quoted_all)),
                    None => groups.push(vec![(pos, end, raw, quoted_all)]),
                }
                joined = false;
            }
        }
    }
    let chars: Vec<char> = input.chars().collect();
    let mut parts: Vec<String> = vec![];
    for g in &groups {
        let own = match g.as_slice() {
            [(pos, _, raw, q)] => parse_term(*pos, raw, *q)?.test.field() == Some(field),
            _ => false,
        };
        if let (false, Some(first), Some(last)) = (own, g.first(), g.last()) {
            parts.push(chars[first.0..last.1].iter().collect());
        }
    }
    parts.extend(term.map(str::to_string));
    Ok(parts.join(" "))
}

/// The name a header menu writes for a field: short and in words.
pub fn term_name(field: usize) -> &'static str {
    match FIELDS[field].name {
        "duration_s" => "length",
        n => n,
    }
}

/// The terms a column's header menu offers, as (title, term). `value`: that column's value in the selected row, which
/// text and list columns filter by.
pub fn presets(field: usize, value: Option<&Val>) -> Vec<(String, String)> {
    let n = term_name(field);
    let f = &FIELDS[field];
    let at_least =
        |steps: &[&str]| -> Vec<(String, String)> { steps.iter().map(|s| (format!("At Least {s}"), format!("{n}>={s}"))).collect() };
    // A value as a quoted term; a quote inside it cannot be written, and a long text is not a useful filter.
    let quoted = |s: &str| {
        let s = s.trim();
        (!s.is_empty() && !s.contains('"') && !s.contains('\n') && s.chars().count() <= 60).then(|| s.to_string())
    };
    let mut v = match f.kind {
        Kind::Count => match f.name {
            "views" | "subscribers" => at_least(&["1k", "10k", "100k", "1m"]),
            _ => at_least(&["10", "100", "1k", "10k"]),
        },
        Kind::Number => match f.name {
            "rank" => vec![("First 20".into(), format!("{n}<=20")), ("First 100".into(), format!("{n}<=100"))],
            "resolution" => at_least(&["720p", "1080p", "4k"]),
            "fps" => at_least(&["50"]),
            "likes_per_100_views" => at_least(&["1", "3", "5"]),
            _ => at_least(&["100", "1000", "10000"]),
        },
        Kind::Seconds => vec![
            ("Under 4 Minutes".into(), format!("{n}<4m")),
            ("4 to 20 Minutes".into(), format!("{n}:4m..20m")),
            ("Over 20 Minutes".into(), format!("{n}>20m")),
            ("Over 1 Hour".into(), format!("{n}>1h")),
        ],
        Kind::Date => vec![
            ("Today".into(), format!("{n}:today")),
            ("Last 7 Days".into(), format!("{n}:7days")),
            ("Last 30 Days".into(), format!("{n}:30days")),
            ("Last Year".into(), format!("{n}:1year")),
            ("Older Than a Year".into(), format!("{n}<1year")),
        ],
        Kind::Bool => vec![("Yes".into(), format!("{n}:yes")), ("No".into(), format!("{n}:no"))],
        Kind::Text => match value {
            Some(Val::Text(s)) => quoted(s).map_or(vec![], |s| {
                vec![
                    (format!("Only \u{201c}{s}\u{201d}"), format!("{n}=\"{s}\"")),
                    (format!("Not \u{201c}{s}\u{201d}"), format!("!{n}=\"{s}\"")),
                ]
            }),
            _ => vec![],
        },
        // The language in every region: "en" from captions and "en-US" from a track belong together.
        Kind::Language => match value {
            Some(Val::Text(code)) if crate::lang::canonical(code).is_some() => {
                let (base, name) = (crate::lang::base(code), crate::lang::name(crate::lang::base(code)));
                vec![
                    (format!("Only {name}"), format!("{n}:{base}")),
                    (format!("Not {name}"), format!("!{n}:{base}")),
                ]
            }
            _ => vec![],
        },
        Kind::List => {
            let mut v = vec![
                ("Has Any".to_string(), format!("has:{n}")),
                ("Has None".to_string(), format!("!has:{n}")),
            ];
            if let Some(Val::List(l)) = value {
                v.extend(
                    l.iter()
                        .filter_map(|s| quoted(s))
                        .take(6)
                        .map(|s| (format!("Has \u{201c}{s}\u{201d}"), format!("{n}=\"{s}\""))),
                );
            }
            v
        }
    };
    if f.source != rows::Source::Search || matches!(f.name, "duration_s" | "views") {
        v.push(("No Value Yet".into(), format!("{n}:unknown")));
    }
    v
}

/// A value in a field's unit.
fn bound(f: usize, v: &str) -> Result<Bound, String> {
    let fd = &FIELDS[f];
    let bad = |what: &str| format!("{} takes {what}, not {v}", fd.name);
    match fd.kind {
        Kind::Count => count(v).map(Bound::Num).ok_or_else(|| bad("a count like 500, 10k or 1.5m")),
        Kind::Number if fd.name == "resolution" => resolution(v).map(Bound::Num).ok_or_else(|| bad("a height like 1080, 1080p or 4k")),
        Kind::Number => number(v).map(Bound::Num).ok_or_else(|| bad("a number")),
        Kind::Seconds => length(v)
            .map(Bound::Num)
            .ok_or_else(|| bad("a length like 20m, 1h30m, 90s or 1:30:00")),
        Kind::Date => date(v, rows::now_unix()).ok_or_else(|| bad("a date like 2026-12-08, 2026-12, today, or a time ago like 7days")),
        Kind::List => number(v).map(Bound::Num).ok_or_else(|| bad("a number of entries")),
        Kind::Text | Kind::Bool | Kind::Language => Err(format!("{} takes no range", fd.name)),
    }
}

fn number(v: &str) -> Option<f64> {
    let n: f64 = v.parse().ok()?;
    n.is_finite().then_some(n)
}

/// "500", "10k", "1.5m", "2b".
fn count(v: &str) -> Option<f64> {
    let l = v.to_ascii_lowercase();
    let (num, mult) = match l.chars().last()? {
        'k' => (&l[..l.len() - 1], 1e3),
        'm' => (&l[..l.len() - 1], 1e6),
        'b' => (&l[..l.len() - 1], 1e9),
        _ => (&l[..], 1.0),
    };
    Some(number(&num.replace(',', ""))? * mult)
}

fn resolution(v: &str) -> Option<f64> {
    match v.to_ascii_lowercase().as_str() {
        "4k" | "uhd" => Some(2160.0),
        "8k" => Some(4320.0),
        "hd" => Some(720.0),
        "fullhd" | "fhd" => Some(1080.0),
        s => number(s.trim_end_matches('p')),
    }
}

/// "20m", "1h30m", "90s", "1:30", "1:02:03", or a bare number of minutes; in seconds.
fn length(v: &str) -> Option<f64> {
    let l = v.to_ascii_lowercase();
    if l.contains(':') {
        let mut s = 0.0;
        for part in l.split(':') {
            s = s * 60.0 + number(part)?;
        }
        return Some(s);
    }
    if let Some(n) = number(&l) {
        return Some(n * 60.0);
    }
    let mut total = 0.0;
    let mut num = String::new();
    let mut any = false;
    for c in l.chars() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let n = number(&num)?;
        num.clear();
        total += n * match c {
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        any = true;
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(total)
}

/// A date as an interval [from, to) in seconds: "2026", "2026-12", "2026-12-08" (days in this Mac's time zone),
/// "today", "yesterday"; or a time ago ("7days", "2weeks", "3months", "1year", "24h", "30min").
fn date(v: &str, now: i64) -> Option<Bound> {
    let iv = |a: i64, z: i64| Some(Bound::Interval(a, z));
    let l = v.to_ascii_lowercase();
    let today = rows::local_day_start(now);
    match l.as_str() {
        "today" => return iv(today, today + 86400),
        "yesterday" => return iv(rows::local_day_start(today - 43200), today),
        _ => {}
    }
    let digits_end = l.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(l.len());
    if digits_end > 0 && digits_end < l.len() && !l[digits_end..].starts_with('-') {
        let n = number(&l[..digits_end])?;
        let unit = match &l[digits_end..] {
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "min" | "mins" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            "w" | "wk" | "week" | "weeks" => 7.0 * 86400.0,
            "mo" | "month" | "months" => 30.0 * 86400.0,
            "y" | "yr" | "year" | "years" => 365.0 * 86400.0,
            _ => return None,
        };
        return Some(Bound::Since(now - (n * unit) as i64));
    }
    let parts: Vec<&str> = l.split('-').collect();
    let local = |y: i64, m: u32, d: u32| {
        let midnight_utc = rows::days_from_civil(y, m, d) * 86400;
        midnight_utc - rows::local_offset(midnight_utc)
    };
    match parts.as_slice() {
        [y] if y.len() == 4 => {
            let y: i64 = y.parse().ok()?;
            iv(local(y, 1, 1), local(y + 1, 1, 1))
        }
        [y, m] if y.len() == 4 => {
            let (y, m): (i64, u32) = (y.parse().ok()?, m.parse().ok()?);
            if !(1..=12).contains(&m) {
                return None;
            }
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            iv(local(y, m, 1), local(ny, nm, 1))
        }
        [y, m, d] if y.len() == 4 => {
            let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
            if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                return None;
            }
            let a = local(y, m, d);
            iv(a, a + 86400 + (rows::local_offset(a) - rows::local_offset(a + 86400)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{Details, Row, Social};

    fn row(id: &str, title: &str) -> Row {
        Row {
            id: id.into(),
            title: title.into(),
            channel: Some("Some Channel".into()),
            ..Default::default()
        }
    }

    fn eval(f: &str, r: &Row) -> Truth {
        parse(f).unwrap_or_else(|e| panic!("{f}: {e}")).eval(r, rows::now_unix())
    }

    #[test]
    fn and_or_not_and_phrases() {
        let r = row("aaaaaaaaaaa", "Tokyo night walk in Shinjuku");
        assert_eq!(eval("tokyo walk", &r), Truth::Yes);
        assert_eq!(eval("tokyo osaka", &r), Truth::No);
        assert_eq!(eval("osaka|tokyo walk", &r), Truth::Yes);
        assert_eq!(eval("tokyo and walk", &r), Truth::Yes, "a lone and is ignored");
        assert_eq!(eval("!osaka", &r), Truth::Yes);
        assert_eq!(eval("!tokyo", &r), Truth::No);
        assert_eq!(eval("\"night walk\"", &r), Truth::Yes);
        assert_eq!(eval("\"walk night\"", &r), Truth::No);
        assert_eq!(eval("SOME", &r), Truth::Yes, "the channel too, any case");
        assert_eq!(eval("", &r), Truth::Yes);
        // | binds before AND: a b|c is a AND (b OR c)
        assert_eq!(eval("osaka walk|tokyo", &r), Truth::No);
    }

    #[test]
    fn a_shorts_channel_is_searched_once_its_details_give_it() {
        let mut r = Row {
            channel: None,
            ..row("sssssssss01", "Short one")
        };
        assert_eq!(eval("short", &r), Truth::Yes);
        assert_eq!(eval("fetched", &r), Truth::Unknown, "its channel may still contain it");
        assert_eq!(eval("!fetched", &r), Truth::Unknown);
        r.details = Some(Box::new(Details {
            title: "Short one".into(),
            channel: Some("Fetched Channel".into()),
            ..Default::default()
        }));
        assert_eq!(eval("fetched", &r), Truth::Yes);
        assert_eq!(eval("channel:fetched", &r), Truth::Yes);
        assert_eq!(eval("other", &r), Truth::No);
    }

    #[test]
    fn unknown_is_never_a_match_even_negated() {
        let r = row("aaaaaaaaaaa", "x");
        assert_eq!(eval("likes>100", &r), Truth::Unknown);
        assert_eq!(eval("!likes>100", &r), Truth::Unknown);
        assert_eq!(eval("likes:unknown", &r), Truth::Yes);
        assert_eq!(eval("!likes:unknown", &r), Truth::No);
        assert_eq!(eval("likes>100 | x", &r), Truth::Yes, "an OR with a match is a match");
        assert_eq!(eval("likes>100 nothere", &r), Truth::No, "an AND with a no is a no");
        let rows = vec![
            Row {
                details: Some(Box::new(Details {
                    likes: Some(500),
                    title: "a".into(),
                    ..Default::default()
                })),
                ..row("aaaaaaaaaaa", "a")
            },
            Row {
                details: Some(Box::new(Details {
                    likes: Some(5),
                    title: "b".into(),
                    ..Default::default()
                })),
                ..row("bbbbbbbbbbb", "b")
            },
            row("ccccccccccc", "c"),
        ];
        let c = parse("likes>100").unwrap().counts(&rows, 0);
        assert_eq!(
            c,
            Counts {
                matching: 1,
                not_matching: 1,
                unknown: 1
            }
        );
        let c = parse("!likes>100").unwrap().counts(&rows, 0);
        assert_eq!(
            c,
            Counts {
                matching: 1,
                not_matching: 1,
                unknown: 1
            }
        );
    }

    #[test]
    fn a_language_by_its_code_or_its_name() {
        use crate::rows::{LanguageFrom, Streams};
        let r = |l: Option<&str>| Row {
            streams: Some(Box::new(Streams {
                language: l.map(|l| (l.into(), LanguageFrom::Original)),
                language_asked: true,
                ..Default::default()
            })),
            ..row("aaaaaaaaaaa", "x")
        };
        let (ja, us, none) = (r(Some("ja")), r(Some("en-US")), r(None));
        for f in [
            "language:ja",
            "language:japanese",
            "language=Japanese",
            "lang:JA",
            "!language:en",
            "has:language",
        ] {
            assert_eq!(eval(f, &ja), Truth::Yes, "{f}");
        }
        for f in [
            "language:en",
            "language:english",
            "language:en-us",
            "language=\"english (united states)\"",
        ] {
            assert_eq!(
                (eval(f, &us), eval(f, &ja), eval(f, &none)),
                (Truth::Yes, Truth::No, Truth::Unknown),
                "{f}"
            );
        }
        assert_eq!(
            (eval("language:unknown", &none), eval("language:unknown", &ja)),
            (Truth::Yes, Truth::No)
        );
        assert!(parse("language>en").is_err() && parse("language:a..b").is_err());
        let f = rows::field("language").unwrap();
        assert_eq!(parse("language:ja").unwrap().fields(), [f]);
        let terms: Vec<String> = presets(f, Some(&us.get(f, 0))).into_iter().map(|t| t.1).collect();
        assert_eq!(terms, ["language:en", "!language:en", "language:unknown"]);
    }

    #[test]
    fn units_follow_the_field() {
        let r = Row {
            duration_s: Some(25 * 60),
            views: Some(1_500_000),
            ..row("aaaaaaaaaaa", "x")
        };
        assert_eq!(eval("length>20m", &r), Truth::Yes);
        assert_eq!(eval("length:>20", &r), Truth::Yes, "a bare length is minutes");
        assert_eq!(eval("len<1h", &r), Truth::Yes);
        assert_eq!(eval("duration:20m..30m", &r), Truth::Yes);
        assert_eq!(eval("length:0:30:00..", &r), Truth::No);
        assert_eq!(eval("views>1m", &r), Truth::Yes, "1m is a million for views");
        assert_eq!(eval("views:1m..2m", &r), Truth::Yes);
        assert_eq!(eval("views<=1.5m", &r), Truth::Yes);
        assert_eq!(eval("views>1.5m", &r), Truth::No);
        assert_eq!(eval("views:..10k", &r), Truth::No);
    }

    #[test]
    fn dates_and_relative_dates() {
        let now = rows::now_unix();
        let mut d = Details {
            title: "x".into(),
            ..Default::default()
        };
        d.published = Some((now - 3 * 86400, 0));
        let r = Row {
            details: Some(Box::new(d)),
            ..row("aaaaaaaaaaa", "x")
        };
        assert_eq!(eval("published:7days", &r), Truth::Yes);
        assert_eq!(eval("published>7days", &r), Truth::Yes);
        assert_eq!(eval("published<7days", &r), Truth::No);
        assert_eq!(eval("date<2days", &r), Truth::Yes);
        let year = rows::civil((now + rows::local_offset(now)).div_euclid(86400)).0;
        let Some(Bound::Interval(jan1, _)) = date(&year.to_string(), now) else {
            panic!("a year is an interval")
        };
        assert_eq!(
            eval(&format!("published:{year}"), &r),
            if now - 3 * 86400 >= jan1 { Truth::Yes } else { Truth::No }
        );
        assert_eq!(eval("published>2000-01-01", &r), Truth::Yes);
        assert_eq!(eval("published:2000..2001", &r), Truth::No);
        assert_eq!(eval("published:unknown", &row("bbbbbbbbbbb", "y")), Truth::Yes);
    }

    #[test]
    fn lists_bools_and_has() {
        let r = Row {
            badges: "New\n4K".into(),
            chapters: "0:00 Intro\n1:00 Walk\n9:00 End".into(),
            live: false,
            short: true,
            social: Some(Box::new(Social {
                comments: Some(10),
                ..Default::default()
            })),
            ..row("aaaaaaaaaaa", "x")
        };
        assert_eq!(eval("badge:4k", &r), Truth::Yes);
        assert_eq!(eval("badges=new", &r), Truth::Yes);
        assert_eq!(eval("chapters:>2", &r), Truth::Yes);
        assert_eq!(eval("chapters:walk", &r), Truth::Yes);
        assert_eq!(eval("is:short", &r), Truth::Yes);
        assert_eq!(eval("!is:live", &r), Truth::Yes);
        assert_eq!(eval("short:no", &r), Truth::No);
        assert_eq!(eval("has:chapters", &r), Truth::Yes);
        assert_eq!(eval("has:captions", &r), Truth::Unknown);
        assert_eq!(eval("tags:tokyo", &r), Truth::Unknown);
        assert_eq!(eval("comments>=10", &r), Truth::Yes);
    }

    #[test]
    fn resolution_and_fields_read() {
        let f = parse("res>=4k fps:60 subs>1m tokyo").unwrap();
        let names: Vec<&str> = f.fields().iter().map(|&i| FIELDS[i].name).collect();
        assert_eq!(names.len(), 3);
        assert!(names.contains(&"resolution") && names.contains(&"fps") && names.contains(&"subscribers"));
    }

    #[test]
    fn youtube_gets_the_limits_it_understands() {
        let now = rows::now_unix();
        let y = |f: &str, sort: Option<(&str, bool)>| {
            youtube_limits(
                &parse(f).unwrap(),
                &sort.iter().map(|(n, d)| (rows::field(n).unwrap(), *d)).collect::<Vec<_>>(),
                now,
            )
        };
        assert_eq!(y("", None), YouTubeLimits::default());
        let l = y("tokyo", Some(("likes", true)));
        assert!(l.params.is_none() && l.sent.is_empty());
        assert_eq!(
            l.local,
            ["the text \"tokyo\"", "the sort by likes"],
            "nothing that stays local goes unsaid"
        );
        assert_eq!(
            l.text(),
            "YouTube was asked for no limit. Applied here only: the text \"tokyo\", the sort by likes"
        );
        // Filters { type: video } is EgIQAQ== as yt-dlp sends it; here: upload date this week (1: 3), over 20 minutes (3: 2).
        let l = y("tokyo published:7days length>20m", None);
        assert_eq!(l.params.as_deref(), Some("EgQIAxgC"));
        assert_eq!(l.sent, ["uploaded this week", "over 20 minutes"]);
        let l = y("is:live res>=4k", Some(("published", true)));
        assert_eq!(l.params.as_deref(), Some("CAISBEABcAE="), "sort by upload date, live (8), 4K (14)");
        let l = y("views>1m !is:short a|b", None);
        assert!(l.params.is_none());
        assert_eq!(l.local, ["views", "a NOT term", "an OR group"]);
        assert_eq!(base64(b"Ma"), "TWE=");
        let l = y("has:captions badge:cc", None);
        assert_eq!(
            l.sent,
            ["subtitles/CC"],
            "only the CC badge is sent; automatic captions are matched locally"
        );
        assert_eq!(l.local, ["captions"]);
    }

    #[test]
    fn a_header_menu_replaces_its_own_terms_only() {
        let f = |n: &str| rows::field(n).unwrap();
        let w = |s: &str, n: &str, t: Option<&str>| with_term(s, f(n), t).unwrap();
        assert_eq!(w("", "views", Some("views>=1k")), "views>=1k");
        assert_eq!(
            w("tokyo  views>5 !live:yes", "views", Some("views>=1k")),
            "tokyo !live:yes views>=1k"
        );
        assert_eq!(w("len>5m and length<20m", "length", Some("length>1h")), "length>1h");
        assert_eq!(w("is:live tokyo", "live", None), "tokyo");
        assert_eq!(w("views>5|likes>5 views<9", "views", None), "views>5|likes>5", "an OR group stays");
        assert_eq!(
            w("a | b \"night walk\" channel:\"x y\"", "channel", Some("!channel=\"z\"")),
            "a | b \"night walk\" !channel=\"z\""
        );
        assert!(with_term("views>", f("views"), None).is_err());
    }

    #[test]
    fn every_header_menu_term_parses_and_is_the_columns_own() {
        for (i, fd) in FIELDS.iter().enumerate() {
            let text = Val::Text("NHK World: 4K | walk".into());
            let list = Val::List(vec!["night walk".into(), "4K".into(), "has \"quotes\"".into()]);
            let v = if fd.kind == Kind::List { list } else { text };
            let p = presets(i, Some(&v));
            assert!(!p.is_empty(), "{} offers nothing", fd.name);
            for (title, term) in &p {
                let f = parse(term).unwrap_or_else(|e| panic!("{}: {title}: {term}: {e}", fd.name));
                assert_eq!(f.fields(), [i], "{term}");
                assert_eq!(with_term(term, i, None).unwrap(), "", "{term} can be taken back");
            }
        }
        let r = Row {
            channel: Some("NHK World: 4K | walk".into()),
            ..Default::default()
        };
        let ch = rows::field("channel").unwrap();
        let p = presets(ch, Some(&r.get(ch, 0)));
        assert_eq!(eval(&p[0].1, &r), Truth::Yes);
        assert_eq!(eval(&p[1].1, &r), Truth::No);
    }

    #[test]
    fn errors_say_where() {
        let e = |s: &str| parse(s).unwrap_err();
        assert_eq!(e("tokyo \"night").position, 6);
        assert!(e("tokyo \"night").message.contains("not closed"));
        assert_eq!(e("views>lots").position, 6);
        assert!(e("views>lots").message.contains("views takes a count"));
        assert_eq!(e("a | | b").position, 4);
        assert_eq!(e("| a").position, 0);
        assert_eq!(e("a |").position, 2);
        assert_eq!(e("!").position, 0);
        assert!(e("nosuch:1").message.contains("unknown field nosuch"));
        assert_eq!(e("x length:").position, 9);
        assert!(e("title>3").message.contains("text"));
        assert!(e("live:maybe").message.contains("yes or no"));
        assert!(e("is:title").message.contains("yes-or-no"));
        assert_eq!(e("views:1m..lots").position, 10);
        // A colon in quotes is text, not a field.
        assert!(parse("\"re:zero\"").is_ok());
    }
}
