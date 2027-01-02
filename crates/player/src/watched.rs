//! The watched list ("Watched"): every video played in the app, with where it stopped. It is kept on this Mac only, in
//! `watched.sqlite` in the app's data folder (docs/watched.md): never sent anywhere, and no log names an entry of it.
//!
//! The player says about once a second where the video is (app.rs `read_player_events`). `Tracker` makes of that when
//! there is something to write: once the video counts as watched, then at most every 10 seconds, and at a pause, the end,
//! a stop and quitting. Each write opens the file and closes it again, so nothing of the list stays in memory.
use crate::rows::{LanguageFrom, Row, Watched, now_unix};
use crate::sqlite::{self, Bind, Cols, Db};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A video counts as watched after this much playing, or when it is over.
const COUNTS_AFTER_S: f64 = 10.0;
/// While it plays, its place is written at most this often.
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// A video stopped earlier than this starts at its beginning.
const RESUME_FROM_S: f64 = 10.0;

pub fn path() -> PathBuf {
    crate::settings::data_dir().join("watched.sqlite")
}

/// How much at the end of a video is no longer missed: its last 5 percent, but at least 30 seconds and at most 3
/// minutes. Of one under 2 minutes only the last 5 percent.
fn tail(length_s: f64) -> f64 {
    let five = length_s * 0.05;
    if length_s < 120.0 { five } else { five.clamp(30.0, 180.0) }
}

/// Seen to the end.
pub fn finished(at_s: f64, length_s: f64) -> bool {
    length_s > 0.0 && at_s >= length_s - tail(length_s)
}

// ---- The file

const TABLES: &str = "PRAGMA secure_delete = ON;
    CREATE TABLE IF NOT EXISTS watched (id TEXT PRIMARY KEY, title TEXT NOT NULL, channel TEXT, channel_id TEXT, length_s REAL,
      language TEXT, language_from TEXT, last INTEGER NOT NULL, at_s REAL, times INTEGER NOT NULL) WITHOUT ROWID;";
const COLUMNS: &str = "id, title, channel, channel_id, length_s, language, language_from, last, at_s, times";

fn said(e: String) -> String {
    format!("the watched list: {e}")
}

/// Open the file; readable by this user only.
fn open(path: &Path) -> Result<Db, String> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| said(e.to_string()))?;
    }
    let new = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path);
    drop(new.map_err(|e| said(e.to_string()))?); // SQLite gives its journal the same permissions
    Db::open(path, TABLES).map_err(said)
}

/// The same, when there is a file.
fn open_existing(path: &Path) -> Result<Option<Db>, String> {
    if path.exists() { open(path).map(Some) } else { Ok(None) }
}

fn row_of(r: &Cols) -> Row {
    let boxed = |i: i32| r.text(i).map(Into::into);
    let from = match r.text(6).as_deref() {
        Some("original") => LanguageFrom::Original,
        _ => LanguageFrom::Captions,
    };
    Row {
        id: r.text(0).unwrap_or_default().into(),
        title: r.text(1).unwrap_or_default().into(),
        channel: boxed(2),
        channel_id: boxed(3),
        duration_s: r.real(4).map(|s| s.round() as u32),
        watched: Some(Box::new(Watched {
            last: r.int(7),
            at_s: r.real(8),
            length_s: r.real(4),
            times: r.int(9) as u32,
            language: r.text(5).map(|l| (l.into(), from)),
        })),
        ..Default::default()
    }
}

/// The entries from the `offset`th on, last watched first, and how many there are in all.
pub fn list(path: &Path, limit: usize, offset: usize) -> Result<(Vec<Row>, usize), String> {
    let Some(db) = open_existing(path)? else { return Ok((vec![], 0)) };
    let sql = format!("SELECT {COLUMNS} FROM watched ORDER BY last DESC, id LIMIT ?1 OFFSET ?2");
    let rows = db
        .rows(&sql, &[Bind::Int(limit as i64), Bind::Int(offset as i64)], row_of)
        .map_err(said)?;
    Ok((rows, count(&db)?))
}

fn count(db: &Db) -> Result<usize, String> {
    let n = db.row("SELECT count(*) FROM watched", &[], |r| r.int(0)).map_err(said)?;
    Ok(n.unwrap_or(0) as usize)
}

fn get(db: &Db, id: &str) -> Result<Option<Box<Watched>>, String> {
    let sql = format!("SELECT {COLUMNS} FROM watched WHERE id = ?1");
    Ok(db.row(&sql, &[Bind::Text(id)], row_of).map_err(said)?.and_then(|r| r.watched))
}

/// What the list knows about these rows goes into them.
pub fn fill(path: &Path, rows: &mut [Row]) -> Result<(), String> {
    let Some(db) = open_existing(path)? else { return Ok(()) };
    for r in rows.iter_mut().filter(|r| r.watched.is_none()) {
        r.watched = get(&db, &r.id)?;
    }
    Ok(())
}

/// The same for the app's own list.
pub fn known(rows: &mut [Row]) -> Result<(), String> {
    let _f = file();
    fill(&path(), rows)
}

/// Take entries out. How many there were.
pub fn remove(path: &Path, ids: &[String]) -> Result<usize, String> {
    let Some(db) = open_existing(path)? else { return Ok(0) };
    let mut n = 0;
    for id in ids {
        n += db.run("DELETE FROM watched WHERE id = ?1", &[Bind::Text(id)]).map_err(said)?;
    }
    Ok(n)
}

/// Forget everything: the file is deleted. How many entries there were.
pub fn clear(path: &Path) -> Result<usize, String> {
    let n = match open_existing(path) {
        Ok(Some(db)) => count(&db).unwrap_or(0),
        _ => 0, // also a file that is no list any more
    };
    sqlite::remove(path).map_err(said)?;
    Ok(n)
}

/// Take out what was last watched more than `days` days ago (0: nothing).
pub fn purge(path: &Path, days: u32, now: i64) -> Result<(), String> {
    if days == 0 {
        return Ok(());
    }
    let Some(db) = open_existing(path)? else { return Ok(()) };
    let old = now - i64::from(days) * 86400;
    db.run("DELETE FROM watched WHERE last < ?1", &[Bind::Int(old)]).map_err(said)?;
    Ok(())
}

// ---- Following the video that plays

/// The video in the player, as far as the list needs it.
#[derive(Clone, Debug, Default)]
struct Video {
    id: String,
    title: String,
    channel: Option<String>,
    channel_id: Option<String>,
    language: Option<(String, LanguageFrom)>,
    length_s: Option<f64>,
    live: bool,
}

/// What to write now.
#[derive(Debug, PartialEq)]
enum Write {
    /// It counts as watched from now on: a new entry, or one more time for an old one.
    First,
    /// Its place. Not when the entry was removed meanwhile.
    Place,
}

/// The video being played, and what of it has been written. It knows no clock and no file, so it can be tested.
#[derive(Debug, Default)]
struct Tracker {
    video: Option<Video>,
    /// The player speaks about this video now, not about the one before.
    here: bool,
    at_s: f64,
    playing: bool,
    over: bool,
    /// How long it has played, and when that was last added up.
    played_s: f64,
    since: Option<Instant>,
    counted: bool,
    /// The place last written, and when.
    saved: Option<(f64, Instant)>,
}

impl Tracker {
    /// A video is about to play. `goes_on`: the same showing of it, in a new player process.
    fn begin(&mut self, video: Video, at_s: f64, goes_on: bool) {
        if goes_on && self.video.as_ref().is_some_and(|v| v.id == video.id) {
            self.here = false;
            self.playing = false;
            self.since = None;
            return;
        }
        *self = Tracker {
            video: Some(video),
            at_s,
            ..Default::default()
        };
    }

    fn add_up(&mut self, now: Instant) {
        if let Some(t) = self.since.take().filter(|_| self.playing) {
            // The player speaks about once a second; a longer silence was no playing.
            self.played_s += (now - t).as_secs_f64().min(3.0);
        }
        self.since = self.playing.then_some(now);
    }

    fn write(&mut self, now: Instant, at_once: bool) -> Option<Write> {
        self.video.as_ref()?;
        if !self.counted {
            let length = self.video.as_ref().and_then(|v| v.length_s).unwrap_or(f64::MAX);
            let enough = self.played_s >= COUNTS_AFTER_S || (self.over && self.played_s >= length.min(COUNTS_AFTER_S) / 2.0);
            if !enough {
                return None;
            }
            self.counted = true;
            self.saved = Some((self.at_s, now));
            return Some(Write::First);
        }
        let (at, when) = self.saved?;
        if (self.at_s - at).abs() < 0.5 || !(at_once || now - when >= SAVE_EVERY) {
            return None;
        }
        self.saved = Some((self.at_s, now));
        Some(Write::Place)
    }

    fn at(&mut self, at_s: f64, length_s: f64, now: Instant) -> Option<Write> {
        if !self.here {
            return None;
        }
        if let Some(v) = self.video.as_mut().filter(|v| !v.live && length_s > 0.0) {
            v.length_s = Some(length_s);
        }
        self.add_up(now);
        if self.over && self.playing {
            self.over = false;
            // From the start again is another time; a look back at the end is not.
            if at_s < 0.1 * self.video.as_ref().and_then(|v| v.length_s).unwrap_or(0.0) {
                (self.counted, self.played_s) = (false, 0.0);
            }
        }
        self.at_s = at_s;
        self.write(now, false)
    }

    /// The player's own word for what the video does; "" while the next one is loading, which comes before anything else
    /// about it.
    fn state(&mut self, state: &str, now: Instant) -> Option<Write> {
        if state.is_empty() {
            self.here = true;
            self.playing = false;
            self.since = None;
            return None;
        }
        if !self.here {
            return None;
        }
        self.add_up(now);
        self.playing = state == "playing";
        self.since = self.playing.then_some(now);
        match state {
            "paused" => self.write(now, true),
            "ended" => {
                self.over = true;
                if let Some(l) = self.video.as_ref().and_then(|v| v.length_s) {
                    self.at_s = l;
                }
                self.write(now, true)
            }
            _ => None,
        }
    }

    /// The video is stopped, or another one takes its place.
    fn end(&mut self, now: Instant) -> Option<Write> {
        if !self.here {
            return None;
        }
        self.add_up(now);
        let w = self.write(now, true);
        self.here = false;
        self.playing = false;
        w
    }
}

static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);
/// Held around every use of the file in the app, so a clear never meets a write halfway.
static FILE: Mutex<()> = Mutex::new(());
static REMEMBER: AtomicBool = AtomicBool::new(true);
static KEEP_DAYS: AtomicU32 = AtomicU32::new(0);
static PURGED: AtomicI64 = AtomicI64::new(0);

fn tracker() -> MutexGuard<'static, Option<Tracker>> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}
fn file() -> MutexGuard<'static, ()> {
    FILE.lock().unwrap_or_else(|e| e.into_inner())
}

/// At start, and when the option changes: whether to remember, and for how many days (0: no limit).
pub fn set_up(remember: bool, keep_days: u32) {
    REMEMBER.store(remember, Relaxed);
    KEEP_DAYS.store(keep_days, Relaxed);
}
pub fn remember(on: bool) {
    REMEMBER.store(on, Relaxed);
}
pub fn remembers() -> bool {
    REMEMBER.load(Relaxed)
}

/// Entries that are too old go, at most once an hour.
pub fn purge_old() -> Result<(), String> {
    let now = now_unix();
    if KEEP_DAYS.load(Relaxed) == 0 || now - PURGED.swap(now, Relaxed) < 3600 {
        return Ok(());
    }
    let _f = file();
    purge(&path(), KEEP_DAYS.load(Relaxed), now)
}

/// Follow a step of the video: write what there is to write, and give the row's new values.
fn step(f: impl FnOnce(&mut Tracker, Instant) -> Option<Write>) -> Result<Option<(String, Watched)>, String> {
    let (video, at_s, what) = {
        let mut t = tracker();
        let Some(t) = t.as_mut() else { return Ok(None) };
        let before = (t.counted, t.saved);
        let Some(w) = f(t, Instant::now()) else { return Ok(None) };
        if !REMEMBER.load(Relaxed) {
            (t.counted, t.saved) = before; // as if nothing had been due, so it is written once remembering is on again
            return Ok(None);
        }
        (t.video.clone().unwrap_or_default(), t.at_s, w)
    };
    let _f = file();
    // A place never makes a new file: the list may have been cleared while the video plays.
    let db = match what {
        Write::First => Some(open(&path())?),
        Write::Place => open_existing(&path())?,
    };
    let Some(db) = db else { return Ok(None) };
    store(&db, &video, at_s, &what, now_unix())?;
    Ok(get(&db, &video.id)?.map(|w| (video.id, *w)))
}

fn store(db: &Db, v: &Video, at_s: f64, what: &Write, now: i64) -> Result<(), String> {
    let at = Bind::real((!v.live).then_some(at_s));
    let length = Bind::real(v.length_s.filter(|_| !v.live));
    let done = match what {
        Write::First => db.run(
            "INSERT INTO watched (id, title, channel, channel_id, length_s, language, language_from, last, at_s, times)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, channel = coalesce(excluded.channel, channel),
               channel_id = coalesce(excluded.channel_id, channel_id), length_s = excluded.length_s,
               language_from = CASE WHEN excluded.language IS NULL THEN language_from ELSE excluded.language_from END,
               language = coalesce(excluded.language, language), last = excluded.last, at_s = excluded.at_s, times = times + 1",
            &[
                Bind::Text(&v.id),
                Bind::Text(&v.title),
                Bind::text(v.channel.as_deref()),
                Bind::text(v.channel_id.as_deref()),
                length,
                Bind::text(v.language.as_ref().map(|l| l.0.as_str())),
                Bind::text(v.language.as_ref().map(|l| match l.1 {
                    LanguageFrom::Original => "original",
                    LanguageFrom::Captions => "captions",
                })),
                Bind::Int(now),
                at,
            ],
        ),
        Write::Place => db.run(
            "UPDATE watched SET at_s = ?2, length_s = ?3, last = ?4 WHERE id = ?1",
            &[Bind::Text(&v.id), at, length, Bind::Int(now)],
        ),
    };
    done.map(|_| ()).map_err(said)
}

/// What came of a step, for app.rs: the row to change.
pub type Stepped = Result<Option<(String, Watched)>, String>;

/// A video is about to play (`id`: None for one that is no YouTube video, which is not remembered).
pub fn begin(id: Option<&str>, title: &str, at_s: f64, goes_on: bool) -> Stepped {
    let ended = end();
    let mut t = tracker();
    match id {
        Some(id) => {
            let video = Video {
                id: id.into(),
                title: title.into(),
                ..Default::default()
            };
            t.get_or_insert_default().begin(video, at_s, goes_on);
        }
        None => *t = None,
    }
    ended
}

/// The player's answer about the video (player.rs `say_about`).
pub fn about(v: &Value) {
    let mut t = tracker();
    let Some(w) = t.as_mut().filter(|t| t.here).and_then(|t| t.video.as_mut()) else {
        return;
    };
    if v["id"].as_str().is_some_and(|id| id != w.id) {
        return;
    }
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    w.live = v["live"] == true;
    w.length_s = v["length_s"].as_f64().filter(|l| *l > 0.0 && !w.live);
    w.title = text("title").unwrap_or(std::mem::take(&mut w.title));
    w.channel = text("channel");
    w.channel_id = text("channel_id");
    w.language = serde_json::from_value(v["language"].clone()).unwrap_or(None);
}

pub fn at(at_s: f64, length_s: f64) -> Stepped {
    step(|t, now| t.at(at_s, length_s, now))
}
pub fn state(s: &str) -> Stepped {
    step(|t, now| t.state(s, now))
}
pub fn end() -> Stepped {
    step(|t, now| t.end(now))
}
/// Write the place now, when it has changed.
pub fn flush() -> Stepped {
    step(|t, now| t.here.then(|| t.write(now, true)).flatten())
}

/// Where a video that is played again goes on: where it stopped, unless it was seen to the end or hardly begun.
pub fn resume_at(id: &str) -> Result<Option<f64>, String> {
    let _f = file();
    let Some(db) = open_existing(&path())? else { return Ok(None) };
    Ok(get(&db, id)?.and_then(|w| w.resume_s()))
}

impl Watched {
    /// Where playing goes on; None: at the beginning.
    pub fn resume_s(&self) -> Option<f64> {
        self.at_s.filter(|&at| at >= RESUME_FROM_S && !self.finished())
    }
    pub fn finished(&self) -> bool {
        self.at_s.zip(self.length_s).is_some_and(|(at, l)| finished(at, l))
    }
    /// How much of it was seen, 0 to 100; 100 when it was seen to the end. None for a live stream.
    pub fn percent(&self) -> Option<u32> {
        let (at, l) = self.at_s.zip(self.length_s).filter(|(_, l)| *l > 0.0)?;
        Some(if self.finished() {
            100
        } else {
            (at / l * 100.0).clamp(0.0, 99.0) as u32
        })
    }
}

// ---- The `watched` method

/// The fields of an entry in the method's answer.
const ANSWER: [&str; 13] = [
    "id",
    "url",
    "title",
    "channel",
    "channel_id",
    "duration_s",
    "language",
    "language_source",
    "last_watched",
    "stopped_at",
    "percent_watched",
    "finished",
    "times_watched",
];

pub fn answer_fields() -> Vec<usize> {
    ANSWER.iter().filter_map(|n| crate::rows::field(n)).collect()
}

fn answer(rows: &[Row]) -> Value {
    let fields = answer_fields();
    let now = now_unix();
    json!(rows.iter().map(|r| r.to_json(Some(&fields), now)).collect::<Vec<_>>())
}

/// The ids in the request's `ids`, given as ids or as links.
pub fn ids_of(params: &Value) -> Result<Vec<String>, String> {
    let ids = params["ids"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("watched remove needs ids")?;
    ids.iter()
        .map(|v| {
            let t = v.as_str().unwrap_or_default().trim();
            let url = crate::link::canonical(t).or_else(|| crate::link::canonical(&format!("https://www.youtube.com/watch?v={t}")));
            let id = url.as_deref().and_then(crate::link::video_id);
            id.map(str::to_string).ok_or_else(|| format!("not a video's id or link: {t}"))
        })
        .collect()
}

/// The method itself, on the file: the app does the rest (the window), and the command line uses it when no app runs.
pub fn method(params: &Value) -> Result<(Value, Vec<Row>), String> {
    let path = path();
    let n = |k: &str, d: u64| params[k].as_u64().unwrap_or(d) as usize;
    let _f = file();
    let mut rows = vec![];
    let mut v = match params["action"].as_str().unwrap_or("list") {
        "list" => {
            let (found, total) = list(&path, n("limit", 100).clamp(1, crate::table::MAX_ROWS), n("offset", 0))?;
            rows = found;
            json!({"videos": answer(&rows), "total": total})
        }
        "remove" => json!({"removed": remove(&path, &ids_of(params)?)?}),
        "clear" => json!({"removed": clear(&path)?}),
        x => return Err(format!("watched takes list, remove or clear, not {x}")),
    };
    v["remembers"] = json!(REMEMBER.load(Relaxed));
    v["keep_days"] = match KEEP_DAYS.load(Relaxed) {
        0 => Value::Null,
        d => json!(d),
    };
    Ok((v, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "aaaaaaaaaaa";

    fn video(length_s: f64) -> Video {
        Video {
            id: ID.into(),
            title: "T".into(),
            length_s: Some(length_s),
            ..Default::default()
        }
    }

    /// Play from `from` for `secs` seconds, a word a second; what was to be written, with the second.
    fn play(t: &mut Tracker, now: &mut Instant, from: f64, secs: u32, length: f64) -> Vec<(u32, Write)> {
        let mut out = vec![];
        for s in 1..=secs {
            *now += Duration::from_secs(1);
            if let Some(w) = t.at(from + f64::from(s), length, *now) {
                out.push((s, w));
            }
        }
        out
    }

    fn started(length: f64, at: f64) -> (Tracker, Instant) {
        let (mut t, now) = (Tracker::default(), Instant::now());
        t.begin(video(length), at, false);
        assert_eq!(t.at(500.0, 600.0, now), None, "still about the video before");
        t.state("", now);
        t.state("playing", now);
        (t, now)
    }

    #[test]
    fn counts_after_ten_seconds_then_writes_every_ten() {
        let (mut t, mut now) = started(600.0, 0.0);
        assert_eq!(
            play(&mut t, &mut now, 0.0, 45, 600.0),
            [(10, Write::First), (20, Write::Place), (30, Write::Place), (40, Write::Place)]
        );
        assert_eq!(t.state("paused", now), Some(Write::Place), "a pause is written at once");
        assert_eq!(t.state("paused", now), None, "and once");
        now += Duration::from_secs(60);
        assert_eq!(t.end(now), None, "nothing new");
        assert_eq!(t.at(99.0, 600.0, now), None, "over");
    }

    #[test]
    fn a_short_look_does_not_count_and_paused_time_neither() {
        let (mut t, mut now) = started(600.0, 0.0);
        assert!(play(&mut t, &mut now, 0.0, 8, 600.0).is_empty());
        t.state("paused", now);
        now += Duration::from_secs(300);
        assert_eq!(t.at(8.0, 600.0, now), None);
        assert_eq!(t.end(now), None);
        // A jump is no playing either.
        let (mut t, mut now) = started(600.0, 0.0);
        now += Duration::from_secs(1);
        assert_eq!(t.at(400.0, 600.0, now), None);
    }

    #[test]
    fn a_video_shorter_than_that_counts_at_its_end() {
        let (mut t, mut now) = started(6.0, 0.0);
        assert!(play(&mut t, &mut now, 0.0, 5, 6.0).is_empty());
        assert_eq!(t.state("ended", now), Some(Write::First));
        assert_eq!(t.at_s, 6.0);
    }

    #[test]
    fn from_the_start_again_is_another_time() {
        let (mut t, mut now) = started(60.0, 0.0);
        play(&mut t, &mut now, 0.0, 59, 60.0);
        assert_eq!(t.state("ended", now), Some(Write::Place));
        t.state("playing", now);
        assert_eq!(play(&mut t, &mut now, 0.0, 12, 60.0), [(11, Write::First)]);
        // A look back at the end is the same time.
        play(&mut t, &mut now, 12.0, 47, 60.0);
        t.state("ended", now);
        t.state("playing", now);
        assert!(play(&mut t, &mut now, 40.0, 15, 60.0).iter().all(|w| w.1 == Write::Place));
    }

    #[test]
    fn a_new_player_process_goes_on_with_the_same_time() {
        let (mut t, mut now) = started(600.0, 0.0);
        play(&mut t, &mut now, 0.0, 12, 600.0);
        t.end(now);
        t.begin(video(600.0), 12.0, true);
        t.state("", now);
        t.state("playing", now);
        assert_eq!(play(&mut t, &mut now, 12.0, 12, 600.0), [(10, Write::Place)]);
        t.end(now);
        t.begin(video(600.0), 0.0, false);
        t.state("", now);
        t.state("playing", now);
        assert_eq!(play(&mut t, &mut now, 0.0, 12, 600.0), [(10, Write::First)], "played again by hand");
    }

    #[test]
    fn where_a_video_is_finished_and_goes_on() {
        // (length, the first second that is the end)
        for (length, from) in [
            (40.0, 38.0),
            (119.0, 113.05),
            (120.0, 90.0),
            (600.0, 570.0),
            (1800.0, 1710.0),
            (7200.0, 7020.0),
        ] {
            assert!(finished(from, length) && !finished(from - 0.5, length), "{length}");
        }
        assert!(!finished(5.0, 0.0), "a length that is not known");
        let w = |at: f64, length: Option<f64>| Watched {
            at_s: Some(at),
            length_s: length,
            ..Default::default()
        };
        assert_eq!(w(300.0, Some(600.0)).resume_s(), Some(300.0));
        assert_eq!(w(9.0, Some(600.0)).resume_s(), None, "hardly begun");
        assert_eq!(w(580.0, Some(600.0)).resume_s(), None, "seen to the end");
        assert_eq!(w(50.0, None).resume_s(), Some(50.0));
        assert_eq!(w(299.9, Some(600.0)).percent(), Some(49));
        assert_eq!(w(580.0, Some(600.0)).percent(), Some(100));
        assert_eq!(
            (Watched::default().percent(), Watched::default().resume_s()),
            (None, None),
            "a live stream"
        );
    }

    #[test]
    fn the_file_keeps_lists_removes_and_forgets() {
        let dir = std::env::temp_dir().join(format!("vf-watched-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("watched.sqlite");
        assert_eq!(list(&p, 10, 0).unwrap(), (vec![], 0));
        assert!(!p.exists(), "reading makes no file");
        {
            let db = open(&p).unwrap();
            let mut v = video(600.0);
            v.channel = Some("Ch".into());
            v.language = Some(("ja".into(), LanguageFrom::Original));
            store(&db, &v, 10.0, &Write::First, 100).unwrap();
            store(&db, &v, 70.5, &Write::Place, 160).unwrap();
            // Another time, without what was known before.
            store(&db, &video(600.0), 12.0, &Write::First, 300).unwrap();
            for (id, last) in [("bbbbbbbbbbb", 200), ("ccccccccccc", 400)] {
                let v = Video {
                    id: id.into(),
                    live: last == 400,
                    ..video(50.0)
                };
                store(&db, &v, 20.0, &Write::First, last).unwrap();
            }
        }
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let (rows, n) = list(&p, 2, 0).unwrap();
        assert_eq!((rows.iter().map(|r| &*r.id).collect::<Vec<_>>(), n), (vec!["ccccccccccc", ID], 3));
        let w = rows[1].watched.as_ref().unwrap();
        assert_eq!((w.times, w.last, w.at_s), (2, 300, Some(12.0)));
        assert_eq!(
            (rows[1].channel.as_deref(), rows[1].language()),
            (Some("Ch"), Some(("ja", LanguageFrom::Original)))
        );
        assert_eq!(rows[0].watched.as_ref().unwrap().at_s, None, "a live stream has no place");
        assert_eq!(list(&p, 2, 2).unwrap().0[0].id.as_ref(), "bbbbbbbbbbb");
        let mut found = [
            Row {
                id: ID.into(),
                ..Default::default()
            },
            Row::default(),
        ];
        fill(&p, &mut found).unwrap();
        assert!(found[0].watched.is_some() && found[1].watched.is_none());
        // An entry that was removed does not come back with the next place.
        assert_eq!(remove(&p, &[ID.into(), "zzzzzzzzzzz".into()]).unwrap(), 1);
        store(&open(&p).unwrap(), &video(600.0), 80.0, &Write::Place, 500).unwrap();
        assert_eq!(list(&p, 10, 0).unwrap().1, 2);
        let bytes = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
        assert!(!bytes.contains(ID), "nor is it left in the file");
        purge(&p, 0, 400 + 86400 * 900).unwrap();
        assert_eq!(list(&p, 10, 0).unwrap().1, 2, "no limit unless one is set");
        purge(&p, 1, 300 + 86400).unwrap();
        assert_eq!(list(&p, 10, 0).unwrap().0[0].id.as_ref(), "ccccccccccc");
        assert_eq!(clear(&p).unwrap(), 1);
        assert!(!p.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn entries_are_named_by_id_or_link() {
        let of = |v: Value| ids_of(&json!({ "ids": v }));
        assert_eq!(of(json!([ID, "https://youtu.be/bbbbbbbbbbb?t=5"])).unwrap(), [ID, "bbbbbbbbbbb"]);
        assert!(of(json!(["nonsense"])).is_err() && of(json!([])).is_err());
    }
}
