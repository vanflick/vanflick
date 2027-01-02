//! macOS's own SQLite (`/usr/lib/libsqlite3.dylib`, which AppKit has loaded already), as little of it as the table's cache
//! (cache.rs) and the watched list (watched.rs) need. A connection holds at most 256 KB of pages and is closed when it is
//! dropped.
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};

type Handle = *mut c_void;
type Stmt = *mut c_void;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(filename: *const c_char, db: *mut Handle, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close_v2(db: Handle) -> c_int;
    fn sqlite3_exec(db: Handle, sql: *const c_char, cb: *const c_void, arg: *mut c_void, err: *mut *mut c_char) -> c_int;
    fn sqlite3_prepare_v2(db: Handle, sql: *const c_char, n: c_int, stmt: *mut Stmt, tail: *mut *const c_char) -> c_int;
    fn sqlite3_bind_text(stmt: Stmt, i: c_int, text: *const c_char, n: c_int, destructor: isize) -> c_int;
    fn sqlite3_bind_int64(stmt: Stmt, i: c_int, v: i64) -> c_int;
    fn sqlite3_bind_double(stmt: Stmt, i: c_int, v: f64) -> c_int;
    fn sqlite3_bind_null(stmt: Stmt, i: c_int) -> c_int;
    fn sqlite3_step(stmt: Stmt) -> c_int;
    fn sqlite3_column_text(stmt: Stmt, i: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: Stmt, i: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: Stmt, i: c_int) -> i64;
    fn sqlite3_column_double(stmt: Stmt, i: c_int) -> f64;
    fn sqlite3_column_type(stmt: Stmt, i: c_int) -> c_int;
    fn sqlite3_changes(db: Handle) -> c_int;
    fn sqlite3_finalize(stmt: Stmt) -> c_int;
    fn sqlite3_errmsg(db: Handle) -> *const c_char;
    fn sqlite3_free(p: *mut c_void);
}

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const NULL: c_int = 5;
const OPEN_READWRITE: c_int = 0x2;
const OPEN_CREATE: c_int = 0x4;
const OPEN_NOMUTEX: c_int = 0x8000;
/// SQLITE_TRANSIENT: SQLite copies the bound text.
const TRANSIENT: isize = -1;

/// An open database. Closed when dropped.
pub struct Db(Handle);

// SAFETY: the connection is opened without SQLite's own mutex (NOMUTEX) and is only ever used by one thread at a time:
// a `Db` is not Sync, so threads can only hand it over.
unsafe impl Send for Db {}

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: every statement is finalized before its function returns; the handle is closed once.
        unsafe { sqlite3_close_v2(self.0) };
    }
}

/// A value for a statement's `?1`, `?2`, ...
pub enum Bind<'a> {
    Text(&'a str),
    Int(i64),
    Real(f64),
    Null,
}

impl<'a> Bind<'a> {
    pub fn text(t: Option<&'a str>) -> Bind<'a> {
        t.map_or(Bind::Null, Bind::Text)
    }
    pub fn real(n: Option<f64>) -> Bind<'a> {
        n.map_or(Bind::Null, Bind::Real)
    }
}

/// One prepared statement, finalized when dropped.
struct St(Stmt);
impl Drop for St {
    fn drop(&mut self) {
        // SAFETY: prepared by sqlite3_prepare_v2 and finalized once.
        unsafe { sqlite3_finalize(self.0) };
    }
}

/// A row of an answer.
pub struct Cols<'a>(&'a St);

impl Cols<'_> {
    fn is_null(&self, i: i32) -> bool {
        // SAFETY: a live statement on a row.
        unsafe { sqlite3_column_type(self.0.0, i) == NULL }
    }
    pub fn text(&self, i: i32) -> Option<String> {
        // SAFETY: a live statement on a row; the text is copied before the next step.
        unsafe {
            let p = sqlite3_column_text(self.0.0, i);
            if p.is_null() {
                return None;
            }
            let n = sqlite3_column_bytes(self.0.0, i) as usize;
            Some(String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned())
        }
    }
    /// 0 for a missing one.
    pub fn int(&self, i: i32) -> i64 {
        // SAFETY: as above.
        unsafe { sqlite3_column_int64(self.0.0, i) }
    }
    pub fn real(&self, i: i32) -> Option<f64> {
        // SAFETY: as above.
        (!self.is_null(i)).then(|| unsafe { sqlite3_column_double(self.0.0, i) })
    }
}

fn c(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

impl Db {
    /// Open (or create) the database at `path` with a small page cache, and run `setup` (its tables).
    pub fn open(path: &Path, setup: &str) -> Result<Db, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let p = c(&path.to_string_lossy());
        let mut h: Handle = std::ptr::null_mut();
        // SAFETY: p is a valid C string; h receives a handle (closed in Drop even when open fails).
        let rc = unsafe { sqlite3_open_v2(p.as_ptr(), &mut h, OPEN_READWRITE | OPEN_CREATE | OPEN_NOMUTEX, std::ptr::null()) };
        let db = Db(h);
        if rc != OK {
            return Err(format!("{} could not be opened: {}", path.display(), db.error()));
        }
        db.exec("PRAGMA busy_timeout = 3000; PRAGMA cache_size = -256; PRAGMA temp_store = FILE; PRAGMA mmap_size = 0;")?;
        db.exec(setup)?;
        Ok(db)
    }

    fn error(&self) -> String {
        // SAFETY: errmsg returns a string owned by SQLite, valid until the next call on this handle.
        unsafe {
            let m = sqlite3_errmsg(self.0);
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
        let rc = unsafe { sqlite3_exec(self.0, s.as_ptr(), std::ptr::null(), std::ptr::null_mut(), &mut err) };
        if rc == OK {
            return Ok(());
        }
        if err.is_null() {
            return Err(self.error());
        }
        // SAFETY: err is a NUL-terminated string from SQLite.
        let m = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
        unsafe { sqlite3_free(err as *mut c_void) };
        Err(m)
    }

    fn prepare(&self, sql: &str, args: &[Bind]) -> Result<St, String> {
        let s = c(sql);
        let mut st: Stmt = std::ptr::null_mut();
        // SAFETY: valid handle and SQL; the statement is finalized by St's Drop.
        let rc = unsafe { sqlite3_prepare_v2(self.0, s.as_ptr(), -1, &mut st, std::ptr::null_mut()) };
        let st = St(st);
        if rc != OK {
            return Err(self.error());
        }
        for (i, a) in args.iter().enumerate() {
            let i = i as c_int + 1;
            // SAFETY: the statement is live; SQLite copies text (TRANSIENT).
            let rc = unsafe {
                match a {
                    Bind::Text(t) => sqlite3_bind_text(st.0, i, t.as_ptr() as *const c_char, t.len() as c_int, TRANSIENT),
                    Bind::Int(n) => sqlite3_bind_int64(st.0, i, *n),
                    Bind::Real(n) => sqlite3_bind_double(st.0, i, *n),
                    Bind::Null => sqlite3_bind_null(st.0, i),
                }
            };
            if rc != OK {
                return Err(self.error());
            }
        }
        Ok(st)
    }

    /// Run a statement without an answer; how many rows it changed.
    pub fn run(&self, sql: &str, args: &[Bind]) -> Result<usize, String> {
        let st = self.prepare(sql, args)?;
        // SAFETY: a live statement.
        match unsafe { sqlite3_step(st.0) } {
            // SAFETY: a live handle.
            DONE | ROW => Ok(unsafe { sqlite3_changes(self.0) } as usize),
            _ => Err(self.error()),
        }
    }

    /// Every row of an answer, through `f`.
    pub fn rows<T>(&self, sql: &str, args: &[Bind], f: impl Fn(&Cols) -> T) -> Result<Vec<T>, String> {
        let st = self.prepare(sql, args)?;
        let mut out = vec![];
        loop {
            // SAFETY: a live statement.
            match unsafe { sqlite3_step(st.0) } {
                ROW => out.push(f(&Cols(&st))),
                DONE => return Ok(out),
                _ => return Err(self.error()),
            }
        }
    }
    /// The first row.
    pub fn row<T>(&self, sql: &str, args: &[Bind], f: impl Fn(&Cols) -> T) -> Result<Option<T>, String> {
        Ok(self.rows(sql, args, f)?.into_iter().next())
    }
}

/// Remove a database, with SQLite's journal beside it, so nothing of it stays on disk.
pub fn remove(path: &Path) -> Result<(), String> {
    let mut journal = path.as_os_str().to_owned();
    journal.push("-journal");
    for p in [path.to_path_buf(), PathBuf::from(journal)] {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Ok(())
}
