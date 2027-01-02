//! What the window's table (grid.m, library.m) reads and does: a small set of C functions over the one `Table`.
//!
//! The window keeps no copy of the rows. It holds the shown order as row indexes (4 bytes each) and asks for a cell's
//! text when it draws that cell, so the table's memory is counted once. These functions run on the main thread and take
//! only the table's lock, which is held for moments; the controller's lock (app.rs) can be held for seconds while a
//! video starts, so the main thread never takes it. Order of locks: the controller's, then the table's.
//!
//! What the window does by itself (typing a filter, a click on a header, moving a column) is applied here at once, and
//! app.rs is told afterwards (`table_changed`), which fetches what is used now. The same changes from the command line
//! go through app.rs and come back as `ffi::library_sync`.
use crate::filter;
use crate::rows::{self, CellState, FIELDS};
use crate::table::{Table, parse_columns, parse_sort};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char, c_int};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};

static TABLE: LazyLock<Mutex<Table>> = LazyLock::new(|| Mutex::new(Table::new()));
static SETTINGS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The window's table. Hold it briefly: the main thread waits for it to draw. Never lock the controller while holding
/// it, and never take it twice in one statement (it is not reentrant).
pub fn table() -> MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The video in the video window, by id: its row is marked, in whichever list has it.
static PLAYING: Mutex<Option<Box<str>>> = Mutex::new(None);

pub fn playing() -> Option<Box<str>> {
    PLAYING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Mark this video's row (None: no row), when that is a change.
pub fn set_playing(id: Option<&str>) {
    let mut p = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    if p.as_deref() != id {
        *p = id.map(Into::into);
        drop(p);
        crate::ffi::library_sync(None);
    }
}

/// A pseudo field for `cell`: the video id.
const ID: c_int = -2;
/// Added to a field: more about its cell (`Row::note`), for the tooltip and VoiceOver.
const NOTE: c_int = 1000;
/// A cell is drawn from at most this many characters (a description has thousands).
const DRAWN: usize = 400;

/// The functions the window calls (`vf_source` in grid.h). A row is named by the list's generation and its index in
/// it; a row of an older list gives nothing.
#[repr(C)]
pub struct Source {
    rows: extern "C" fn(out: *mut u32, cap: c_int, generation: *mut u64) -> c_int,
    cell: extern "C" fn(generation: u64, row: u32, field: c_int, out: *mut c_char, cap: c_int) -> c_int,
    act: extern "C" fn(json: *const c_char) -> *mut c_char,
    visible: extern "C" fn(first: c_int, last: c_int),
    free: extern "C" fn(p: *mut c_char),
}

static SOURCE: Source = Source {
    rows: rows_fn,
    cell: cell_fn,
    act: act_fn,
    visible: visible_fn,
    free: free_fn,
};

/// Connect the window to the table (at start; the window itself is built when it is first shown).
pub fn init(settings_dir: &Path) {
    let _ = SETTINGS_DIR.set(settings_dir.to_path_buf());
    crate::ffi::table_source(&SOURCE);
}

fn give(v: &Value) -> *mut c_char {
    CString::new(v.to_string()).unwrap_or_default().into_raw()
}

extern "C" fn free_fn(p: *mut c_char) {
    if !p.is_null() {
        // SAFETY: made by `give` and freed once.
        drop(unsafe { CString::from_raw(p) });
    }
}

/// The shown order: up to `cap` row indexes; returns how many.
extern "C" fn rows_fn(out: *mut u32, cap: c_int, generation: *mut u64) -> c_int {
    let t = table();
    let n = t.order().len().min(cap.max(0) as usize);
    // SAFETY: `out` has room for `cap` numbers and `generation` for one (grid.m).
    unsafe {
        std::ptr::copy_nonoverlapping(t.order().as_ptr(), out, n);
        *generation = t.generation;
    }
    n as c_int
}

/// The text a cell shows, on one line, into `out` (NUL-terminated, cut at a character). Returns its state (`CellState`),
/// or -1 when the row is of an older list.
extern "C" fn cell_fn(generation: u64, row: u32, field: c_int, out: *mut c_char, cap: c_int) -> c_int {
    let t = table();
    let (text, state) = match t.row_by_index(row).filter(|_| generation == t.generation) {
        None => (String::new(), -1),
        Some(r) => match field {
            ID => (r.id.to_string(), 0),
            f if (NOTE..NOTE + FIELDS.len() as c_int).contains(&f) => (r.note((f - NOTE) as usize).to_string(), 0),
            f if (0..FIELDS.len() as c_int).contains(&f) => {
                let (f, now) = (f as usize, rows::now_unix());
                match r.cell_state(f, now, t.loading()) {
                    CellState::Known => (one_line(&rows::cell_text(&r.get(f, now), FIELDS[f].kind)), 0),
                    // Most videos were never watched here: an empty cell says it.
                    _ if FIELDS[f].source == rows::Source::Watched => (String::new(), 0),
                    s => (String::new(), s as c_int),
                }
            }
            _ => (String::new(), -1),
        },
    };
    drop(t);
    let mut n = text.len().min((cap.max(1) - 1) as usize);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    // SAFETY: `out` has room for `cap` bytes (grid.m), and n < cap.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out as *mut u8, n);
        *out.add(n) = 0;
    }
    state
}

/// Line breaks and tabs as spaces, and only the first DRAWN characters.
fn one_line(s: &str) -> String {
    s.chars().take(DRAWN).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// How the table is set up, for the window.
fn state_json(t: &Table) -> Value {
    let (list, title) = t.list_names();
    json!({
        "list": list,
        "list_title": title,
        "filter": t.filter_text(),
        "arranged": t.arranged(),
        "shrunk": t.shrunk,
        "sort": t.sort().iter().map(|k| json!({"f": k.field, "descending": k.descending})).collect::<Vec<_>>(),
        "columns": t.columns().iter().map(|c| json!({
            "f": c.field, "title": FIELDS[c.field].title, "about": FIELDS[c.field].description, "right": rows::right_aligned(c.field), "note": rows::has_note(c.field),
            "width": c.width.unwrap_or_else(|| rows::default_width(c.field)),
        })).collect::<Vec<_>>(),
        "playing": playing().and_then(|id| t.row(&id).map(|r| r.rank)),
        "selected": t.selected().iter().filter_map(|id| t.row(id)).map(|r| r.rank).collect::<Vec<_>>(),
    })
}

extern "C" fn visible_fn(first: c_int, last: c_int) {
    if first >= 0 && last >= first {
        table().set_visible(first as usize, last as usize);
    }
}

extern "C" fn act_fn(json: *const c_char) -> *mut c_char {
    // SAFETY: a NUL-terminated string from grid.m, alive for the call.
    let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let (answer, changed, revision) = {
        let mut t = table();
        let (answer, changed) = act(&mut t, &v);
        (answer, changed, t.revision)
    };
    crate::layout::touch(revision);
    if changed {
        crate::app::table_changed();
    }
    give(&answer)
}

/// The window's columns, `{"field": index, "width"}`, with the fields' names, as the protocol writes them.
fn named(columns: &Value) -> Value {
    let mut v = columns.clone();
    for c in v.as_array_mut().into_iter().flatten() {
        if let Some(f) = c["field"].as_u64().and_then(|f| FIELDS.get(f as usize)) {
            c["field"] = json!(f.name);
        }
    }
    v
}

/// One thing the user did in the window. Returns the answer and whether the table changed (so what is fetched may
/// have to change too).
fn act(t: &mut Table, v: &Value) -> (Value, bool) {
    let field = |k: &str| v[k].as_u64().map(|f| f as usize).filter(|&f| f < FIELDS.len());
    let fail = |e: String| (json!({"message": e}), false);
    // After a sort or a filter the shown order is fresh: nothing is out of order, and the counts can be said at once.
    let arranged = |t: &Table| {
        (
            json!({"state": state_json(t), "status": {"summary": t.counts_text(&t.counts()), "out_of_order": 0,
                "filter_notice": t.filter_notice()}}),
            true,
        )
    };
    let set_filter = |t: &mut Table, text: &str| match t.set_filter(text) {
        Ok(()) => arranged(t),
        Err(e) => {
            // The window counts characters as UTF-16 does.
            let at: usize = text.chars().take(e.position).map(char::len_utf16).sum();
            (json!({"error": {"at": at, "message": e.message}}), false)
        }
    };
    // Done to a list that another kind has replaced a moment ago (the window has not heard yet): not for the new one.
    if v["list"].as_str().is_some_and(|l| l != t.list_names().0) {
        return (json!({}), false);
    }
    match v["do"].as_str().unwrap_or_default() {
        "filter" => set_filter(t, v["text"].as_str().unwrap_or_default()),
        // A header menu's term, written into the filter bar's text (into the applied filter when that does not parse).
        "term" => {
            let Some(f) = field("f") else {
                return fail("no such column".into());
            };
            let term = v["term"].as_str();
            let bar = v["text"].as_str().unwrap_or_default();
            let text = filter::with_term(bar, f, term).or_else(|_| filter::with_term(t.filter_text(), f, term));
            set_filter(t, &text.unwrap_or_default())
        }
        "click" => {
            let Some(f) = field("f") else {
                return fail("no such column".into());
            };
            t.click_sort(f, v["add"].as_bool().unwrap_or(false));
            arranged(t)
        }
        "sort" => match parse_sort(&v["keys"]) {
            Ok(k) => {
                t.set_sort(k);
                arranged(t)
            }
            Err(e) => fail(e),
        },
        "resort" => {
            t.resort();
            arranged(t)
        }
        "reset" => {
            t.reset();
            arranged(t)
        }
        // Columns as the user left them; a width that is the usual one is not kept.
        "columns" => match parse_columns(&named(&v["columns"])) {
            Ok(mut cols) => {
                for c in &mut cols {
                    c.width = c.width.filter(|&w| w != rows::default_width(c.field));
                }
                let before = t.used_fields();
                t.set_columns(cols);
                (json!({"state": state_json(t)}), before != t.used_fields())
            }
            Err(e) => fail(e),
        },
        "select" => {
            let ids: Vec<Box<str>> = v["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| t.row_by_index(i.as_u64()? as u32))
                .map(|r| r.id.clone())
                .collect();
            t.select(&ids.iter().map(|s| &**s).collect::<Vec<_>>());
            (json!({}), false)
        }
        // The menu of the row under the click, which is for the whole selection when the row is in it.
        "row" => {
            let Some(r) = v["row"].as_u64().and_then(|i| t.row_by_index(i as u32)) else {
                return fail("no such row".into());
            };
            let selected = t.selected();
            let ids = if selected.contains(&&*r.id) { selected } else { vec![&*r.id] };
            let watched: Vec<&str> = ids
                .iter()
                .copied()
                .filter(|id| t.row(id).is_some_and(|r| r.watched.is_some()))
                .collect();
            let from = r.watched.as_ref().and_then(|w| w.resume_s()).map(rows::clock_down);
            (json!({"id": r.id, "from": from, "watched": watched}), false)
        }
        "remembers" => (json!({"on": crate::watched::remembers()}), false),
        "copy" => (json!({"text": t.copy(&t.selected())}), false),
        "state" => (json!({"state": state_json(t)}), false),
        // Every field, for the list of columns to show.
        "fields" => {
            let shown = |f: usize| t.columns().iter().any(|c| c.field == f);
            let v: Vec<Value> = FIELDS
                .iter()
                .enumerate()
                .map(|(i, f)| json!({"f": i, "name": f.name, "title": f.title, "shown": shown(i)}))
                .collect();
            (json!({"fields": v}), false)
        }
        // A header's menu: the terms it offers, and whether the filter has terms for the column now.
        "menu" => {
            let Some(f) = field("f") else {
                return fail("no such column".into());
            };
            let now = rows::now_unix();
            let first = t.selected().first().and_then(|id| t.row(id));
            let value = first.map(|r| r.get(f, now));
            let terms: Vec<Value> = filter::presets(f, value.as_ref())
                .into_iter()
                .map(|(title, term)| json!({"title": title, "term": term}))
                .collect();
            let without = |f: usize| filter::with_term(t.filter_text(), f, None).ok();
            let own = without(f) != without(usize::MAX);
            (json!({"terms": terms, "name": filter::term_name(f), "filtered": own}), false)
        }
        "views" => {
            let none = PathBuf::new();
            let list: Vec<Value> = crate::views::list(&crate::views::dir(), SETTINGS_DIR.get().unwrap_or(&none))
                .iter()
                .filter_map(|v| {
                    let own = v["source"].as_str().is_some_and(|s| s.ends_with(".json"));
                    Some(json!({"name": v["name"].as_str()?, "own": own}))
                })
                .collect();
            (json!({"views": list}), false)
        }
        x => fail(format!("unknown action {x}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{Details, Row};
    use crate::table::ListKind;

    fn t() -> Table {
        let mut t = Table::new();
        let row = |id: &str, views: u64| Row {
            id: id.into(),
            title: format!("Title {id}").into(),
            channel: Some("Ch".into()),
            views: Some(views),
            ..Default::default()
        };
        t.replace(ListKind::Search("q".into()), vec![row("a", 5), row("b", 50), row("c", 500)]);
        t
    }
    fn f(n: &str) -> usize {
        rows::field(n).unwrap()
    }

    #[test]
    fn the_filter_bar_and_the_header_menus_share_one_text() {
        let mut t = t();
        let (a, changed) = act(&mut t, &json!({"do": "filter", "text": "views>=50"}));
        assert!(changed);
        assert_eq!(a["status"]["summary"], "2 match among 3 loaded results");
        assert_eq!(a["state"]["arranged"], true);
        // An error names its place in UTF-16 units and changes nothing.
        let (a, changed) = act(&mut t, &json!({"do": "filter", "text": "😀 views>x"}));
        assert_eq!(a["error"]["at"], 9);
        assert!(!changed && t.filter_text() == "views>=50");
        // A menu's term takes the place of the column's own; a bar that does not parse falls back to the filter in use.
        let (a, _) = act(
            &mut t,
            &json!({"do": "term", "f": f("views"), "term": "views>=500", "text": "title views>9"}),
        );
        assert_eq!(a["state"]["filter"], "title views>=500");
        let (a, _) = act(
            &mut t,
            &json!({"do": "term", "f": f("likes"), "term": "likes:unknown", "text": "views>"}),
        );
        assert_eq!(a["state"]["filter"], "title views>=500 likes:unknown");
        let menu = |t: &mut Table, n: &str| act(t, &json!({"do": "menu", "f": f(n)})).0;
        assert_eq!(menu(&mut t, "views")["filtered"], true);
        assert_eq!(menu(&mut t, "channel")["filtered"], false);
        assert!(
            menu(&mut t, "channel")["terms"].as_array().unwrap().is_empty(),
            "no row is selected"
        );
        act(&mut t, &json!({"do": "filter", "text": ""}));
        act(&mut t, &json!({"do": "select", "rows": [1]}));
        assert_eq!(menu(&mut t, "channel")["terms"][0]["term"], "channel=\"Ch\"");
    }

    #[test]
    fn columns_selection_and_copy() {
        let mut t = t();
        let usual = rows::default_width(f("views"));
        let cols = json!([{"field": f("views"), "width": usual}, {"field": f("title"), "width": 123}]);
        let (a, changed) = act(&mut t, &json!({"do": "columns", "columns": cols}));
        assert!(changed, "other fields are used now");
        assert_eq!(a["state"]["columns"][1]["width"], 123);
        assert_eq!(
            t.view_json()["columns"],
            json!([{"field": "views"}, {"field": "title", "width": 123}])
        );
        let (_, changed) = act(
            &mut t,
            &json!({"do": "columns", "columns": [{"field": f("title")}, {"field": f("views")}]}),
        );
        assert!(!changed, "the same fields in another order need no fetching");
        act(&mut t, &json!({"do": "select", "rows": [2, 0, 99]}));
        assert_eq!(t.selected(), ["a", "c"]);
        assert_eq!(
            act(&mut t, &json!({"do": "copy"})).0["text"],
            "Title\tViews\nTitle a\t5\nTitle c\t500\n"
        );
        assert_eq!(state_json(&t)["selected"], json!([0, 2]));
        let (a, changed) = act(&mut t, &json!({"do": "reset"}));
        assert!(changed && a["state"]["columns"].as_array().unwrap().len() == 8);
        let late = json!({"do": "filter", "list": "history", "text": "views>9"});
        assert_eq!(act(&mut t, &late), (json!({}), false));
        assert_eq!(t.filter_text(), "", "meant for another list");
        assert!(act(&mut t, &json!({"do": "nonsense"})).0["message"].is_string());
    }

    #[test]
    fn a_cell_is_one_short_line() {
        assert_eq!(one_line("a\tb\nc"), "a b c");
        assert_eq!(one_line(&"é".repeat(1000)).chars().count(), DRAWN);
        let r = Row {
            details: Some(Box::new(Details {
                description: "x\ny".into(),
                ..Default::default()
            })),
            ..Default::default()
        };
        let d = f("description");
        assert_eq!(one_line(&rows::cell_text(&r.get(d, 0), FIELDS[d].kind)), "x y");
    }
}
