//! The table's cache: details fetched for a video stay on this Mac for 30 days (views and likes are fetched again after
//! a day, enrich.rs), so a video seen again costs no request. It lives in the app's data folder (`table-cache.sqlite`),
//! in macOS's own SQLite (`/usr/lib/libsqlite3.dylib`, which AppKit has loaded already). Search words are never stored:
//! only video ids, the fetched fields, and channel ids with their subscribers. Rows of the history and Watch Later are
//! kept the same way, with no mark of the list they came from (`seen` is when an entry was last fetched, for any list).
//!
//! Why SQLite rather than a compact file of our own: measured in docs/memory.md. A lookup reads a few pages from disk;
//! nothing is held in memory but a page cache capped at 256 KB, and the connection is closed when no fetching runs.
use crate::rows::{Details, Social, Streams};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};

/// When this process last dropped old entries.
static LAST_PURGE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// How long fetched details are kept.
pub const KEEP_S: i64 = 30 * 86400;

type Db = *mut c_void;
type Stmt = *mut c_void;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(filename: *const c_char, db: *mut Db, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close_v2(db: Db) -> c_int;
    fn sqlite3_exec(db: Db, sql: *const c_char, cb: *const c_void, arg: *mut c_void, err: *mut *mut c_char) -> c_int;
    fn sqlite3_prepare_v2(db: Db, sql: *const c_char, n: c_int, stmt: *mut Stmt, tail: *mut *const c_char) -> c_int;
    fn sqlite3_bind_text(stmt: Stmt, i: c_int, text: *const c_char, n: c_int, destructor: isize) -> c_int;
    fn sqlite3_bind_int64(stmt: Stmt, i: c_int, v: i64) -> c_int;
    fn sqlite3_step(stmt: Stmt) -> c_int;
    fn sqlite3_column_text(stmt: Stmt, i: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: Stmt, i: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: Stmt, i: c_int) -> i64;
    fn sqlite3_finalize(stmt: Stmt) -> c_int;
    fn sqlite3_errmsg(db: Db) -> *const c_char;
    fn sqlite3_free(p: *mut c_void);
}

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const OPEN_READWRITE: c_int = 0x2;
const OPEN_CREATE: c_int = 0x4;
const OPEN_NOMUTEX: c_int = 0x8000;
/// SQLITE_TRANSIENT: SQLite copies the bound text.
const TRANSIENT: isize = -1;

/// The cache file: `$<PREFIX>_DATA_DIR` or the app's data folder.
pub fn path() -> PathBuf {
    crate::settings::data_dir().join("table-cache.sqlite")
}

/// What the cache holds for one video.
#[derive(Default, Debug, PartialEq)]
pub struct Entry {
    pub details: Option<Details>,
    pub social: Option<Social>,
    pub streams: Option<Streams>,
}

/// An open cache. Closed when dropped.
pub struct Cache {
    db: Db,
}

// SAFETY: the connection is opened without SQLite's own mutex (NOMUTEX) and is only ever used by one thread at a time:
// the app keeps it behind a Mutex.
unsafe impl Send for Cache {}

impl Drop for Cache {
    fn drop(&mut self) {
        // SAFETY: every statement is finalized before its function returns; the handle is closed once.
        unsafe { sqlite3_close_v2(self.db) };
    }
}

fn c(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// One prepared statement, finalized when dropped.
struct St(Stmt);
impl Drop for St {
    fn drop(&mut self) {
        // SAFETY: prepared by sqlite3_prepare_v2 and finalized once.
        unsafe { sqlite3_finalize(self.0) };
    }
}

impl Cache {
    /// Open (or create) the cache at `path`, with a small page cache, and drop entries older than 30 days.
    pub fn open(path: &Path) -> Result<Cache, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let p = c(&path.to_string_lossy());
        let mut db: Db = std::ptr::null_mut();
        // SAFETY: p is a valid C string; db receives a handle (closed in Drop even when open fails).
        let rc = unsafe { sqlite3_open_v2(p.as_ptr(), &mut db, OPEN_READWRITE | OPEN_CREATE | OPEN_NOMUTEX, std::ptr::null()) };
        let cache = Cache { db };
        if rc != OK {
            return Err(format!("the cache {} could not be opened: {}", path.display(), cache.error()));
        }
        cache.exec(
            "PRAGMA busy_timeout = 3000; PRAGMA cache_size = -256; PRAGMA temp_store = FILE; PRAGMA mmap_size = 0; PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS video (id TEXT PRIMARY KEY, details TEXT, details_at INTEGER, social TEXT, social_at INTEGER,
               streams TEXT, streams_at INTEGER, seen INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS channel (id TEXT PRIMARY KEY, subscribers INTEGER, at INTEGER NOT NULL) WITHOUT ROWID;",
        )?;
        // Old entries go at most once a day (an open is cheap; a DELETE on every open is not).
        let now = crate::rows::now_unix();
        if now - LAST_PURGE.load(std::sync::atomic::Ordering::Relaxed) > 86400 {
            cache.purge(now)?;
            LAST_PURGE.store(now, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(cache)
    }

    fn error(&self) -> String {
        // SAFETY: errmsg returns a string owned by SQLite, valid until the next call on this handle.
        unsafe {
            let m = sqlite3_errmsg(self.db);
            if m.is_null() {
                "unknown error".into()
            } else {
                CStr::from_ptr(m).to_string_lossy().into_owned()
            }
        }
    }

    fn exec(&self, sql: &str) -> Result<(), String> {
        let s = c(sql);
        let mut err: *mut c_char = std::ptr::null_mut();
        // SAFETY: valid handle and SQL; the error text is freed with sqlite3_free.
        let rc = unsafe { sqlite3_exec(self.db, s.as_ptr(), std::ptr::null(), std::ptr::null_mut(), &mut err) };
        if rc != OK {
            let m = if err.is_null() {
                self.error()
            } else {
                // SAFETY: err is a NUL-terminated string from SQLite.
                let m = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
                unsafe { sqlite3_free(err as *mut c_void) };
                m
            };
            return Err(format!("cache: {m}"));
        }
        Ok(())
    }

    fn prepare(&self, sql: &str) -> Result<St, String> {
        let s = c(sql);
        let mut st: Stmt = std::ptr::null_mut();
        // SAFETY: valid handle and SQL; the statement is finalized by St's Drop.
        let rc = unsafe { sqlite3_prepare_v2(self.db, s.as_ptr(), -1, &mut st, std::ptr::null_mut()) };
        let st = St(st);
        if rc != OK {
            return Err(format!("cache: {}", self.error()));
        }
        Ok(st)
    }

    fn bind(&self, st: &St, i: c_int, v: &Bind) -> Result<(), String> {
        // SAFETY: the statement is live; SQLite copies text (TRANSIENT).
        let rc = unsafe {
            match v {
                Bind::Text(t) => sqlite3_bind_text(st.0, i, t.as_ptr() as *const c_char, t.len() as c_int, TRANSIENT),
                Bind::Int(n) => sqlite3_bind_int64(st.0, i, *n),
            }
        };
        if rc != OK {
            Err(format!("cache: {}", self.error()))
        } else {
            Ok(())
        }
    }

    fn run(&self, sql: &str, args: &[Bind]) -> Result<(), String> {
        let st = self.prepare(sql)?;
        for (i, a) in args.iter().enumerate() {
            self.bind(&st, i as c_int + 1, a)?;
        }
        // SAFETY: a live statement.
        match unsafe { sqlite3_step(st.0) } {
            DONE | ROW => Ok(()),
            _ => Err(format!("cache: {}", self.error())),
        }
    }

    /// What is cached for a video, without entries older than 30 days.
    pub fn get(&self, id: &str, now: i64) -> Result<Entry, String> {
        let st = self.prepare("SELECT details, details_at, social, social_at, streams, streams_at FROM video WHERE id = ?1")?;
        self.bind(&st, 1, &Bind::Text(id))?;
        let mut e = Entry::default();
        // SAFETY: a live statement; column text is copied before the next step.
        unsafe {
            if sqlite3_step(st.0) != ROW {
                return Ok(e);
            }
            let text = |i: c_int| -> Option<String> {
                let p = sqlite3_column_text(st.0, i);
                if p.is_null() {
                    return None;
                }
                let n = sqlite3_column_bytes(st.0, i) as usize;
                Some(String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned())
            };
            let fresh = |i: c_int| now - sqlite3_column_int64(st.0, i) <= KEEP_S;
            if fresh(1) {
                e.details = text(0).and_then(|t| serde_json::from_str(&t).ok());
            }
            if fresh(3) {
                e.social = text(2).and_then(|t| serde_json::from_str(&t).ok());
            }
            if fresh(5) {
                e.streams = text(4).and_then(|t| serde_json::from_str(&t).ok());
            }
        }
        Ok(e)
    }

    fn put(&self, id: &str, column: &str, json: &str, at: i64) -> Result<(), String> {
        let sql = format!(
            "INSERT INTO video (id, {column}, {column}_at, seen) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET {column} = excluded.{column}, {column}_at = excluded.{column}_at, seen = excluded.seen"
        );
        self.run(&sql, &[Bind::Text(id), Bind::Text(json), Bind::Int(at)])
    }

    pub fn put_details(&self, id: &str, d: &Details) -> Result<(), String> {
        self.put(id, "details", &serde_json::to_string(d).unwrap_or_default(), d.fetched)
    }
    pub fn put_social(&self, id: &str, s: &Social) -> Result<(), String> {
        self.put(id, "social", &serde_json::to_string(s).unwrap_or_default(), s.fetched)
    }
    pub fn put_streams(&self, id: &str, s: &Streams) -> Result<(), String> {
        self.put(id, "streams", &serde_json::to_string(s).unwrap_or_default(), s.fetched)
    }

    /// A channel's subscribers (YouTube's rounded count), kept per channel so other videos need no request for them.
    pub fn put_channel(&self, channel_id: &str, subscribers: u64, at: i64) -> Result<(), String> {
        self.run(
            "INSERT INTO channel (id, subscribers, at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET subscribers = excluded.subscribers, at = excluded.at",
            &[Bind::Text(channel_id), Bind::Int(subscribers as i64), Bind::Int(at)],
        )
    }
    pub fn channel(&self, channel_id: &str, now: i64) -> Result<Option<u64>, String> {
        let st = self.prepare("SELECT subscribers, at FROM channel WHERE id = ?1")?;
        self.bind(&st, 1, &Bind::Text(channel_id))?;
        // SAFETY: a live statement.
        unsafe {
            if sqlite3_step(st.0) != ROW || now - sqlite3_column_int64(st.0, 1) > KEEP_S {
                return Ok(None);
            }
            Ok(Some(sqlite3_column_int64(st.0, 0) as u64))
        }
    }

    /// Drop what is older than 30 days.
    pub fn purge(&self, now: i64) -> Result<(), String> {
        let old = now - KEEP_S;
        self.run("DELETE FROM video WHERE seen < ?1", &[Bind::Int(old)])?;
        self.run("DELETE FROM channel WHERE at < ?1", &[Bind::Int(old)])
    }

    /// How many videos and channels are cached.
    pub fn counts(&self) -> Result<(i64, i64), String> {
        let one = |sql: &str| -> Result<i64, String> {
            let st = self.prepare(sql)?;
            // SAFETY: a live statement.
            unsafe {
                Ok(if sqlite3_step(st.0) == ROW {
                    sqlite3_column_int64(st.0, 0)
                } else {
                    0
                })
            }
        };
        Ok((one("SELECT count(*) FROM video")?, one("SELECT count(*) FROM channel")?))
    }
}

enum Bind<'a> {
    Text(&'a str),
    Int(i64),
}

/// Empty the cache: the file is removed (with SQLite's journal beside it), so nothing of it stays on disk.
pub fn clear(path: &Path) -> Result<(), String> {
    for p in [path.to_path_buf(), path.with_extension("sqlite-journal")] {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("vf-cache-test-{}-{}", std::process::id(), crate::rows::now_unix()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("c.sqlite")
    }

    /// The history's and Watch Later's rows are cached as any other list's: by video id, and nothing in the file says
    /// which list a video was in or that it was watched.
    #[test]
    fn the_file_does_not_say_where_a_video_was_listed() {
        let p = tmp().with_file_name("origin.sqlite");
        {
            let c = Cache::open(&p).unwrap();
            c.put_details("aaaaaaaaaaa", &Details::default()).unwrap();
            c.put_social("aaaaaaaaaaa", &Social::default()).unwrap();
            c.put_streams("aaaaaaaaaaa", &Streams::default()).unwrap();
        }
        let file = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).to_lowercase();
        assert!(file.contains("aaaaaaaaaaa"));
        for word in ["watch", "history", "later", "feed", "search", "origin", "list"] {
            assert!(!file.contains(word), "{word}");
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn keeps_details_for_thirty_days_and_clears() {
        let p = tmp();
        let now = 2_000_000_000;
        {
            let c = Cache::open(&p).unwrap();
            assert_eq!(c.get("aaaaaaaaaaa", now).unwrap(), Entry::default());
            let d = Details {
                fetched: now,
                title: "Original".into(),
                likes: Some(5),
                tags: "a\nb".into(),
                ..Default::default()
            };
            c.put_details("aaaaaaaaaaa", &d).unwrap();
            c.put_social(
                "aaaaaaaaaaa",
                &Social {
                    fetched: now,
                    comments: Some(3),
                    subscribers: Some(9),
                    ..Default::default()
                },
            )
            .unwrap();
            c.put_channel("UCaaaaaaaaaaaaaaaaaaaaaa", 1_660_000, now).unwrap();
            let e = c.get("aaaaaaaaaaa", now + 10).unwrap();
            assert_eq!(e.details, Some(d));
            assert_eq!(e.social.unwrap().comments, Some(3));
            assert!(e.streams.is_none());
            assert_eq!(c.channel("UCaaaaaaaaaaaaaaaaaaaaaa", now).unwrap(), Some(1_660_000));
            assert!(
                c.get("aaaaaaaaaaa", now + KEEP_S + 1).unwrap().details.is_none(),
                "older than 30 days is not used"
            );
            assert_eq!(c.counts().unwrap(), (1, 1));
            c.purge(now + KEEP_S + 1).unwrap();
            assert_eq!(c.counts().unwrap(), (0, 0));
        }
        clear(&p).unwrap();
        assert!(!p.exists());
        clear(&p).unwrap();
    }
}
