//! What the table's cache costs in memory, two ways (docs/memory.md, "The table's cache"): macOS's own SQLite (what
//! cache.rs uses) against a compact file of our own (one JSON line per video, appended, with an index of offsets held
//! in memory). Run on the same synthetic entries, about 2 KB each, as the details of a real video take:
//!   cargo run --release --example cache_memory -- fill <dir> <videos>
//!   cargo run --release --example cache_memory -- measure sqlite|file <dir> <lookups>
//! `measure` prints the process's physical footprint before opening, after the lookups, and after closing.
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_libversion() -> *const c_char;
    fn sqlite3_open_v2(f: *const c_char, db: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close_v2(db: *mut c_void) -> c_int;
    fn sqlite3_exec(db: *mut c_void, sql: *const c_char, cb: *const c_void, a: *mut c_void, e: *mut *mut c_char) -> c_int;
    fn sqlite3_prepare_v2(db: *mut c_void, sql: *const c_char, n: c_int, st: *mut *mut c_void, t: *mut *const c_char) -> c_int;
    fn sqlite3_bind_text(st: *mut c_void, i: c_int, t: *const c_char, n: c_int, d: isize) -> c_int;
    fn sqlite3_step(st: *mut c_void) -> c_int;
    fn sqlite3_column_bytes(st: *mut c_void, i: c_int) -> c_int;
    fn sqlite3_reset(st: *mut c_void) -> c_int;
    fn sqlite3_finalize(st: *mut c_void) -> c_int;
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}

fn footprint_kb() -> u64 {
    let mut buf = [0u64; 64];
    // SAFETY: rusage_info_v4 fits in 64 words; word 9 is ri_phys_footprint.
    unsafe { proc_pid_rusage(std::process::id() as c_int, 4, buf.as_mut_ptr() as *mut c_void) };
    buf[9] / 1024
}

fn id(n: usize) -> String {
    format!("v{n:010}")
}

fn record(n: usize) -> String {
    let desc: String = (0..1500).map(|i| (b'a' + ((n + i) % 26) as u8) as char).collect();
    format!(
        r#"{{"fetched":2000000000,"title":"Original title {n}","published":[1798000000,-480],"likes":2900,"views":123456,"duration_s":2395,"category":"Travel & Events","tags":"tokyo\nnight\nwalk\nstation\nrain\ncity\nlights\ntrain\nmarket\nriver","description":"{desc}","live_start":null,"live_end":null,"live_now":false,"short":false}}"#
    )
}

fn exec(db: *mut c_void, sql: &str) {
    let s = CString::new(sql).unwrap();
    // SAFETY: valid handle and SQL.
    unsafe { sqlite3_exec(db, s.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut()) };
}

fn open(path: &str) -> *mut c_void {
    let p = CString::new(path).unwrap();
    let mut db = std::ptr::null_mut();
    // SAFETY: valid path; flags READWRITE | CREATE | NOMUTEX.
    unsafe { sqlite3_open_v2(p.as_ptr(), &mut db, 0x2 | 0x4 | 0x8000, std::ptr::null()) };
    exec(
        db,
        "PRAGMA cache_size = -256; PRAGMA temp_store = FILE; PRAGMA mmap_size = 0; PRAGMA synchronous = NORMAL;",
    );
    db
}

fn fill(dir: &str, n: usize) {
    std::fs::create_dir_all(dir).unwrap();
    let db = open(&format!("{dir}/c.sqlite"));
    exec(
        db,
        "CREATE TABLE IF NOT EXISTS video (id TEXT PRIMARY KEY, details TEXT) WITHOUT ROWID; BEGIN;",
    );
    let mut f = std::fs::File::create(format!("{dir}/c.jsonl")).unwrap();
    let sql = CString::new("INSERT OR REPLACE INTO video (id, details) VALUES (?1, ?2)").unwrap();
    let mut st = std::ptr::null_mut();
    // SAFETY: the statement is prepared, reset per row and finalized once.
    unsafe {
        sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut st, std::ptr::null_mut());
        for i in 0..n {
            let (k, v) = (id(i), record(i));
            sqlite3_bind_text(st, 1, k.as_ptr() as *const c_char, k.len() as c_int, -1);
            sqlite3_bind_text(st, 2, v.as_ptr() as *const c_char, v.len() as c_int, -1);
            sqlite3_step(st);
            sqlite3_reset(st);
            writeln!(f, r#"{{"id":"{k}","details":{v}}}"#).unwrap();
        }
        sqlite3_finalize(st);
    }
    exec(db, "COMMIT;");
    // SAFETY: closed once.
    unsafe { sqlite3_close_v2(db) };
}

fn measure(kind: &str, dir: &str, lookups: usize) {
    // SAFETY: a static string; this loads libsqlite3, as AppKit has already done in the app.
    let _ = unsafe { sqlite3_libversion() };
    // Counted line by line, so nothing large is allocated before the first reading.
    let videos = std::fs::File::open(format!("{dir}/c.jsonl"))
        .map(|f| std::io::BufReader::new(f).split(b'\n').count())
        .unwrap_or(0);
    let before = footprint_kb();
    let mut total = 0usize;
    let during;
    match kind {
        "sqlite" => {
            let db = open(&format!("{dir}/c.sqlite"));
            let sql = CString::new("SELECT details FROM video WHERE id = ?1").unwrap();
            let mut st = std::ptr::null_mut();
            // SAFETY: as in fill.
            unsafe {
                sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut st, std::ptr::null_mut());
                for i in 0..lookups {
                    let k = id(i * 7919 % videos.max(1));
                    sqlite3_bind_text(st, 1, k.as_ptr() as *const c_char, k.len() as c_int, -1);
                    if sqlite3_step(st) == 100 {
                        total += sqlite3_column_bytes(st, 0) as usize;
                    }
                    sqlite3_reset(st);
                }
                sqlite3_finalize(st);
                during = footprint_kb();
                sqlite3_close_v2(db);
            }
        }
        _ => {
            // The index: every video's offset and length, built by reading the file once.
            let mut f = std::fs::File::open(format!("{dir}/c.jsonl")).unwrap();
            let mut index: HashMap<Box<str>, (u64, u32)> = HashMap::new();
            let mut at = 0u64;
            for line in std::io::BufReader::new(&f).lines() {
                let line = line.unwrap();
                let k = &line[7..18];
                index.insert(k.into(), (at, line.len() as u32));
                at += line.len() as u64 + 1;
            }
            let mut buf = Vec::new();
            for i in 0..lookups {
                if let Some(&(o, n)) = index.get(id(i * 7919 % videos.max(1)).as_str()) {
                    f.seek(SeekFrom::Start(o)).unwrap();
                    buf.resize(n as usize, 0);
                    f.read_exact(&mut buf).unwrap();
                    total += buf.len();
                }
            }
            during = footprint_kb();
            drop(index);
        }
    }
    let after = footprint_kb();
    println!(
        r#"{{"kind":"{kind}","videos":{videos},"lookups":{lookups},"bytes_read":{total},"before_kb":{before},"during_kb":{during},"after_close_kb":{after},"held_kb":{}}}"#,
        during.saturating_sub(before)
    );
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["fill", dir, n] => fill(dir, n.parse().expect("a number")),
        ["measure", kind, dir, n] => measure(kind, dir, n.parse().expect("a number")),
        _ => eprintln!("cache_memory fill <dir> <videos> | measure sqlite|file <dir> <lookups>"),
    }
}
