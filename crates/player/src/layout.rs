//! The table's layout, kept across restarts: the columns with their order and widths, the sort and the filter, in
//! `layout.json` in the app's data folder, one layout for each kind of list (search, new videos, watched, history, Watch Later). It is not in `state.json`, whose writer (options.rs) keeps only the playback
//! options and drops every other key, and never in the settings folder. Search words are never written: the file holds
//! what the filter bar says, nothing of the search field and nothing of the listed videos.
//!
//! A change is written about a second after it (dragging a column's edge or typing a filter is many changes, one write)
//! by a thread that exists only for that, and at once when the app quits. Nothing is written when the layout is the one
//! the file already has. A file that cannot be read, or that another version wrote, is left out: the table starts as a
//! new one, app.log says why, and the next change replaces the file.
use crate::table::Table;
use crate::tableview::table;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Changes when a file written by an older version would be read wrongly.
const VERSION: u64 = 1;
/// How long a change waits for others before it is written.
const SETTLE: Duration = Duration::from_secs(1);
/// A layout is under 3 KB; anything much larger is not one.
const MAX_BYTES: u64 = 64 * 1024;

/// The table's `revision` that the file has.
static SAVED: AtomicU64 = AtomicU64::new(0);
/// A write is on its way.
static WAITING: AtomicBool = AtomicBool::new(false);
/// What the file holds, as this module writes it (None: no file, or one that was left out). Held while writing.
static WRITTEN: Mutex<Option<String>> = Mutex::new(None);

pub fn path() -> PathBuf {
    crate::settings::data_dir().join("layout.json")
}

fn text(t: &Table) -> String {
    let v = json!({"version": VERSION, "lists": t.layout_json()});
    serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
}

/// The file's layouts; Ok(None) when there is no file.
fn read(path: &Path) -> Result<Option<Value>, String> {
    let bad = |e: String| format!("{}: {e}", path.display());
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(bad(e.to_string())),
        Ok(m) if !m.is_file() || m.len() > MAX_BYTES => return Err(bad("not a layout file".into())),
        Ok(_) => {}
    }
    let s = std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?;
    let v: Value = serde_json::from_str(&s).map_err(|e| bad(e.to_string()))?;
    if v["version"].as_u64() != Some(VERSION) {
        return Err(bad(format!("version {} is not {VERSION}", v["version"])));
    }
    Ok(Some(v["lists"].clone()))
}

/// Give the table the layout the file has. Err says why the file, or a part of it, was left out.
fn load(path: &Path, t: &mut Table) -> Result<(), String> {
    match read(path)? {
        Some(v) => t.restore_layout(&v).map_err(|e| format!("{}: {e}", path.display())),
        None => Ok(()),
    }
}

/// Write the file in one step (a temporary file renamed over it).
fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn log(line: &str) {
    crate::settings::log_line("app.log", "app", line);
}

/// At start, before the window: the layout of the last time.
pub fn start() {
    let mut t = table();
    let loaded = load(&path(), &mut t);
    SAVED.store(t.revision, Relaxed);
    let now = text(&t);
    drop(t);
    match loaded {
        Ok(()) => *WRITTEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(now),
        Err(e) => log(&format!("the table's layout was not restored ({e})")),
    }
}

/// After anything that may have changed the layout, with the table's `revision`: write it soon, once.
pub fn touch(revision: u64) {
    if revision == SAVED.load(Relaxed) || WAITING.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(SETTLE);
        WAITING.store(false, Relaxed); // before the table is read: a later change starts another write
        flush();
    });
}

/// Write the layout now when it is not the one the file has (also when the app quits). Never call it with the table held.
pub fn flush() {
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let (revision, now) = {
        let t = table();
        if t.revision == SAVED.load(Relaxed) {
            return;
        }
        (t.revision, text(&t))
    };
    if written.as_deref() != Some(now.as_str()) {
        if let Err(e) = write(&path(), &now) {
            log(&format!("could not save the table's layout: {e}")); // tried again at the next change, or on quitting
            return;
        }
        *written = Some(now);
    }
    SAVED.store(revision, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{ListKind, parse_columns, parse_sort};

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vf-layout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("layout.json")
    }

    #[test]
    fn the_layout_comes_back_and_search_words_are_never_written() {
        let p = scratch("round");
        let mut t = Table::new();
        t.replace(ListKind::Search("secret words".into()), vec![]);
        t.set_columns(parse_columns(&json!(["views", {"field": "title", "width": 333}, "comments"])).unwrap());
        t.set_sort(parse_sort(&json!(["-views", "title"])).unwrap());
        t.set_filter("length>20m !live").unwrap();
        write(&p, &text(&t)).unwrap();
        assert!(!std::fs::read_to_string(&p).unwrap().contains("secret"));
        let mut u = Table::new();
        load(&p, &mut u).unwrap();
        assert_eq!(u.view_json(), t.view_json());
        assert_eq!(text(&u), text(&t));
        // Another list on screen when the app quits: the search's own layout is what stays.
        t.replace(ListKind::Feed, vec![]);
        assert_eq!(text(&u), text(&t));
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_file_that_makes_no_sense_gives_the_default_layout() {
        let p = scratch("bad");
        let mut t = Table::new();
        load(&p, &mut t).expect("no file is no error");
        let sort = |s: &str| format!(r#"{{"version": 1, "lists": {{"search": {{"sort": [{{"field": "{s}"}}], "filter": "views>5"}}}}}}"#);
        let bad = [
            String::new(),
            "{".into(),
            "[1]".into(),
            sort("views").replace("1,", "2,"),
            sort("a_field_of_another_version"),
            sort("views").replace("views>5", "views>lots"),
            r#"{"version": 1, "lists": {"search": {"columns": 7}}}"#.into(),
            r#"{"version": 1, "lists": 3}"#.into(),
            "x".repeat(MAX_BYTES as usize + 1),
        ];
        for b in bad {
            write(&p, &b).unwrap();
            assert!(load(&p, &mut t).is_err(), "{}", &b[..b.len().min(90)]);
            assert_eq!(t.view_json(), Table::new().view_json());
        }
        write(&p, &sort("views")).unwrap();
        load(&p, &mut t).unwrap();
        assert_eq!(
            (t.filter_text(), t.sort().len(), t.columns()),
            ("views>5", 1, Table::new().columns())
        );
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
