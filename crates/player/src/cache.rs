//! The table's cache: details fetched for a video stay on this Mac for 30 days (views and likes are fetched again after
//! a day, enrich.rs), so a video seen again costs no request. It lives in the app's data folder (`table-cache.sqlite`),
//! in macOS's own SQLite (`/usr/lib/libsqlite3.dylib`, which AppKit has loaded already). Search words are never stored:
//! only video ids, the fetched fields, and channel ids with their subscribers. Rows of the history and Watch Later are
//! kept the same way, with no mark of the list they came from (`seen` is when an entry was last fetched, for any list).
//!
//! Why SQLite rather than a compact file of our own: measured in docs/memory.md. A lookup reads a few pages from disk;
//! nothing is held in memory but a page cache capped at 256 KB, and the connection is closed when no fetching runs.
use crate::rows::{Details, Social, Streams};
use crate::sqlite::{Bind, Db};
use std::path::{Path, PathBuf};

/// When this process last dropped old entries.
static LAST_PURGE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// How long fetched details are kept.
pub const KEEP_S: i64 = 30 * 86400;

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

const TABLES: &str = "PRAGMA synchronous = NORMAL;
    CREATE TABLE IF NOT EXISTS video (id TEXT PRIMARY KEY, details TEXT, details_at INTEGER, social TEXT, social_at INTEGER,
      streams TEXT, streams_at INTEGER, seen INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS channel (id TEXT PRIMARY KEY, subscribers INTEGER, at INTEGER NOT NULL) WITHOUT ROWID;";

fn said(e: String) -> String {
    format!("cache: {e}")
}

impl Cache {
    /// Open (or create) the cache at `path`, and drop entries older than 30 days.
    pub fn open(path: &Path) -> Result<Cache, String> {
        let cache = Cache {
            db: Db::open(path, TABLES).map_err(said)?,
        };
        // Old entries go at most once a day (an open is cheap; a DELETE on every open is not).
        let now = crate::rows::now_unix();
        if now - LAST_PURGE.load(std::sync::atomic::Ordering::Relaxed) > 86400 {
            cache.purge(now)?;
            LAST_PURGE.store(now, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(cache)
    }

    fn run(&self, sql: &str, args: &[Bind]) -> Result<(), String> {
        self.db.run(sql, args).map(|_| ()).map_err(said)
    }

    /// What is cached for a video, without entries older than 30 days.
    pub fn get(&self, id: &str, now: i64) -> Result<Entry, String> {
        let sql = "SELECT details, details_at, social, social_at, streams, streams_at FROM video WHERE id = ?1";
        let found = self.db.row(sql, &[Bind::Text(id)], |r| {
            let text = |i: i32| (now - r.int(i + 1) <= KEEP_S).then(|| r.text(i)).flatten();
            Entry {
                details: text(0).and_then(|t| serde_json::from_str(&t).ok()),
                social: text(2).and_then(|t| serde_json::from_str(&t).ok()),
                streams: text(4).and_then(|t| serde_json::from_str(&t).ok()),
            }
        });
        Ok(found.map_err(said)?.unwrap_or_default())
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
        let sql = "SELECT subscribers, at FROM channel WHERE id = ?1";
        let found = self.db.row(sql, &[Bind::Text(channel_id)], |r| (r.int(0) as u64, r.int(1)));
        Ok(found.map_err(said)?.filter(|(_, at)| now - at <= KEEP_S).map(|(n, _)| n))
    }

    /// Drop what is older than 30 days.
    pub fn purge(&self, now: i64) -> Result<(), String> {
        let old = now - KEEP_S;
        self.run("DELETE FROM video WHERE seen < ?1", &[Bind::Int(old)])?;
        self.run("DELETE FROM channel WHERE at < ?1", &[Bind::Int(old)])
    }

    /// How many videos and channels are cached.
    pub fn counts(&self) -> Result<(i64, i64), String> {
        let one = |sql: &str| Ok::<i64, String>(self.db.row(sql, &[], |r| r.int(0)).map_err(said)?.unwrap_or(0));
        Ok((one("SELECT count(*) FROM video")?, one("SELECT count(*) FROM channel")?))
    }
}

/// Empty the cache: the file is removed, so nothing of it stays on disk.
pub fn clear(path: &Path) -> Result<(), String> {
    crate::sqlite::remove(path)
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
