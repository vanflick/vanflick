//! The table behind the app's window: the loaded rows (in YouTube's order, found by video id), the columns shown, the
//! sort and the filter, and the order the window shows them in.
//!
//! Rows never move by themselves. The shown order is worked out when the sort or the filter changes (or on Re-sort)
//! and then held: rows that arrive later go at the end, and details that change a row's place or whether it matches
//! leave it where it is. `stale()` counts the rows that a Re-sort would move, add or take away ("N rows out of order ·
//! Re-sort").
//!
//! The window reads it through tableview.rs (docs/table.md), the control protocol through app.rs. Every change is by
//! video id, never by row number.
use crate::collate::Collator;
use crate::filter::{self, Counts, Filter, Truth};
use crate::rows::{self, FIELDS, Kind, Row, Source, Val};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashMap;

/// At most this many rows in a table.
pub const MAX_ROWS: usize = 500;

/// What the table lists. Every kind is the same table; each keeps a layout (columns, sort, filter) of its own.
#[derive(Clone, Debug, PartialEq)]
pub enum ListKind {
    Search(String),
    Feed,
    History,
    WatchLater,
    /// What was played in this app (watched.rs).
    Watched,
}

impl ListKind {
    pub fn to_json(&self) -> Value {
        match self {
            ListKind::Search(q) => json!({"list": "search", "query": q}),
            ListKind::Feed => json!({"list": "feed"}),
            ListKind::History => json!({"list": "history"}),
            ListKind::WatchLater => json!({"list": "watch_later"}),
            ListKind::Watched => json!({"list": "watched"}),
        }
    }
    /// Its place in `LISTS` and `Table::setups`.
    fn index(&self) -> usize {
        match self {
            ListKind::Search(_) => SEARCH,
            ListKind::Feed => 1,
            ListKind::History => 2,
            ListKind::WatchLater => 3,
            ListKind::Watched => 4,
        }
    }
}

/// What is fixed about a kind of list.
struct List {
    /// Its key in the layout file, and the name the control protocol uses.
    key: &'static str,
    /// What the window calls it.
    title: &'static str,
    /// The columns of a new table; none: the fields marked `shown` in the row schema (a search). Every list's rows get the same details, so any field can be added to any list.
    columns: &'static [&'static str],
}
const SEARCH: usize = 0;
/// The order of the rows without a sort is the list's own: YouTube's order for a search, newest first for new videos,
/// the most recently watched first for the history, the playlist's order for Watch Later,
/// the last watched first for the watched list.
const LISTS: [List; 5] = [
    List {
        key: "search",
        title: "Search results",
        columns: &[],
    },
    // Newest first, so when it was published comes early and a row number says nothing.
    List {
        key: "feed",
        title: "New Videos",
        columns: &["title", "channel", "published", "duration_s", "language", "views", "likes"],
    },
    List {
        key: "history",
        title: "History",
        columns: &["rank", "title", "channel", "duration_s", "language", "published", "views"],
    },
    List {
        key: "watch_later",
        title: "Watch Later",
        columns: &["rank", "title", "channel", "duration_s", "language", "published", "views"],
    },
    List {
        key: "watched",
        title: "Watched",
        columns: &[
            "title",
            "channel",
            "duration_s",
            "stopped_at",
            "percent_watched",
            "last_watched",
            "language",
        ],
    },
];

/// The layout of one kind of list.
struct Setup {
    columns: Vec<Column>,
    sort: Vec<SortKey>,
    filter_text: String,
    filter: Filter,
}

impl Setup {
    fn new(list: usize) -> Setup {
        Setup {
            columns: default_columns(list),
            sort: Vec::new(),
            filter_text: String::new(),
            filter: Filter::default(),
        }
    }

    /// The columns, the sort and the filter as a saved view keeps them.
    fn to_json(&self) -> Value {
        json!({
            "columns": self.columns.iter().map(|c| match c.width {
                Some(w) => json!({"field": FIELDS[c.field].name, "width": w}),
                None => json!({"field": FIELDS[c.field].name}),
            }).collect::<Vec<_>>(),
            "sort": self.sort.iter().map(|k| json!({"field": FIELDS[k.field].name, "descending": k.descending})).collect::<Vec<_>>(),
            "filter": self.filter_text,
        })
    }

    /// Take a saved view's columns, sort and filter (all of it or nothing). No columns are `list`'s usual ones.
    fn apply(&mut self, v: &Value, list: usize) -> Result<(), String> {
        let columns = v.get("columns").map(parse_columns).transpose()?;
        let sort = v.get("sort").map(parse_sort).transpose()?;
        let filter = match v.get("filter") {
            Some(f) => {
                let t = f.as_str().ok_or("filter must be text")?;
                Some((t.to_string(), filter::parse(t).map_err(|e| format!("filter: {e}"))?))
            }
            None => None,
        };
        if let Some(c) = columns {
            self.columns = if c.is_empty() { default_columns(list) } else { c };
        }
        if let Some(s) = sort {
            self.sort = s;
        }
        if let Some((t, f)) = filter {
            (self.filter_text, self.filter) = (t, f);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SortKey {
    pub field: usize,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Column {
    pub field: usize,
    /// Width in points, when the view or a saved view set one.
    pub width: Option<u32>,
}

pub struct Table {
    pub kind: Option<ListKind>,
    rows: Vec<Row>,
    by_id: HashMap<Box<str>, u32>,
    /// The rows shown, as indexes into `rows`, in the held order.
    order: Vec<u32>,
    /// Each kind of list's columns, sort and filter, by `ListKind::index`: every list comes back as it was left.
    setups: [Setup; 5],
    /// The positions the window shows now (first, last), for fetching their details first.
    visible: Option<(usize, usize)>,
    /// Counts the lists put in the table, so work for an older list is dropped.
    pub generation: u64,
    /// The rows selected in the window, by video id.
    selected: Vec<Box<str>>,
    /// The fetcher of the details was not stopped (`loading`).
    pub fetching: bool,
    /// The list is the one from before, less the rows taken out of it: the window keeps its place.
    pub shrunk: bool,
    /// Counts changes of the columns, the sort and the filter, so layout.rs knows when there is something to write.
    pub revision: u64,
    /// The filter was set before this list was: from the last time the app ran, or for an earlier list. The window then
    /// says that it hides rows (`filter_notice`).
    filter_kept: bool,
    /// The list's first row is the video asked for by its link or id: shown on top and never filtered away, until the
    /// sort or the filter is changed for this list.
    pinned: bool,
}

impl Default for Table {
    fn default() -> Table {
        Table::new()
    }
}

impl Table {
    pub fn new() -> Table {
        Table {
            kind: None,
            rows: Vec::new(),
            by_id: HashMap::new(),
            order: Vec::new(),
            setups: std::array::from_fn(Setup::new),
            visible: None,
            generation: 0,
            selected: Vec::new(),
            fetching: true,
            shrunk: false,
            revision: 0,
            filter_kept: false,
            pinned: false,
        }
    }

    /// The listed kind (a search before the first list).
    fn list(&self) -> usize {
        self.kind.as_ref().map_or(SEARCH, ListKind::index)
    }
    fn setup(&self) -> &Setup {
        &self.setups[self.list()]
    }
    fn setup_mut(&mut self) -> &mut Setup {
        let i = self.list();
        &mut self.setups[i]
    }

    /// A new list: these rows (in the list's own order, duplicates dropped, at most MAX_ROWS), shown with the columns,
    /// the sort and the filter this kind of list was left with.
    pub fn replace(&mut self, kind: ListKind, rows: Vec<Row>) {
        self.kind = Some(kind);
        self.shrunk = false;
        self.pinned = false;
        self.filter_kept = !self.setup().filter.is_empty();
        self.selected.clear();
        self.rows.clear();
        self.by_id.clear();
        self.visible = None;
        self.generation += 1;
        self.add(rows);
        self.rows.shrink_to_fit();
        self.resort();
    }

    /// Keep the list's first row on top, whatever the sort and the filter it came into, and select it.
    pub fn pin_first(&mut self) {
        self.pinned = true;
        self.resort();
        self.selected = self.rows.first().map(|r| r.id.clone()).into_iter().collect();
    }

    /// Whether the first row is kept on top (`pin_first`).
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Rows that continue the list (the next page): those not listed yet, at the end of the shown order when they match
    /// the filter. Returns how many were added.
    pub fn append(&mut self, rows: Vec<Row>) -> usize {
        let from = self.rows.len();
        self.add(rows);
        let now = rows::now_unix();
        for i in from..self.rows.len() {
            if self.setup().filter.eval(&self.rows[i], now) == Truth::Yes {
                self.order.push(i as u32);
            }
        }
        self.rows.len() - from
    }

    /// Take these rows out. The others keep their order, their place and the selection.
    pub fn remove(&mut self, ids: &[String]) {
        let gone = |id: &str| ids.iter().any(|x| x == id);
        let order: Vec<Box<str>> = self.shown().map(|r| r.id.clone()).filter(|id| !gone(id)).collect();
        self.rows.retain(|r| !gone(&r.id));
        self.by_id.clear();
        for (i, r) in self.rows.iter_mut().enumerate() {
            r.rank = i as u32;
            self.by_id.insert(r.id.clone(), r.rank);
        }
        self.order = order.iter().filter_map(|id| self.by_id.get(id).copied()).collect();
        self.selected.retain(|id| !gone(id));
        self.generation += 1;
        self.shrunk = true;
    }

    /// Whether the listed rows' details may be asked for. Never the watched list's: which videos those are stays here.
    pub fn fetches(&self) -> bool {
        self.kind != Some(ListKind::Watched)
    }
    /// Missing details are on their way: empty cells say "loading" rather than "unknown".
    pub fn loading(&self) -> bool {
        self.fetching && self.fetches()
    }

    fn add(&mut self, rows: Vec<Row>) {
        for mut r in rows {
            if self.rows.len() >= MAX_ROWS {
                break;
            }
            if self.by_id.contains_key(&r.id) {
                continue;
            }
            r.rank = self.rows.len() as u32;
            self.by_id.insert(r.id.clone(), r.rank);
            self.rows.push(r);
        }
    }

    pub fn loaded(&self) -> usize {
        self.rows.len()
    }
    pub fn is_full(&self) -> bool {
        self.rows.len() >= MAX_ROWS
    }
    pub fn contains(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn row(&self, id: &str) -> Option<&Row> {
        self.by_id.get(id).map(|&i| &self.rows[i as usize])
    }
    /// Change one row, found by its id. False when the table does not hold it (the list changed).
    #[cfg(test)]
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut Row)) -> bool {
        match self.by_id.get(id) {
            Some(&i) => {
                f(&mut self.rows[i as usize]);
                true
            }
            None => false,
        }
    }
    /// Change one row, found by its id, and say what that changed in the window (None when the table does not hold it): the row's index (stable within a generation) and one bit per shown
    /// column whose cell now looks different.
    pub fn update_cells(&mut self, id: &str, f: impl FnOnce(&mut Row)) -> Option<(u32, u64)> {
        let i = *self.by_id.get(id)?;
        let now = rows::now_unix();
        let fetching = self.loading();
        let look = |r: &Row, f: usize| (rows::cell_text(&r.get(f, now), FIELDS[f].kind), r.cell_state(f, now, fetching));
        let before: Vec<_> = self.setup().columns.iter().map(|c| look(&self.rows[i as usize], c.field)).collect();
        f(&mut self.rows[i as usize]);
        let mut mask = 0;
        for (c, b) in self.setup().columns.iter().zip(before) {
            if look(&self.rows[i as usize], c.field) != b {
                mask |= 1u64 << c.field;
            }
        }
        Some((i, mask))
    }
    /// Forget which requests failed (they are asked again).
    pub fn clear_tried(&mut self) {
        for r in &mut self.rows {
            r.failed = 0;
            r.unavailable = 0;
        }
    }
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().map(|r| &*r.id)
    }

    // ---- What the view shows

    /// Rows shown.
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn id_at(&self, pos: usize) -> Option<&str> {
        self.order.get(pos).map(|&i| &*self.rows[i as usize].id)
    }
    pub fn row_at(&self, pos: usize) -> Option<&Row> {
        self.order.get(pos).map(|&i| &self.rows[i as usize])
    }
    pub fn position(&self, id: &str) -> Option<usize> {
        let i = *self.by_id.get(id)?;
        self.order.iter().position(|&x| x == i)
    }
    /// The shown rows as indexes into the loaded ones: what the window keeps of the table. An index names the same video
    /// for as long as the generation is the same.
    pub fn order(&self) -> &[u32] {
        &self.order
    }
    pub fn row_by_index(&self, i: u32) -> Option<&Row> {
        self.rows.get(i as usize)
    }
    /// The selected rows' ids, in the shown order.
    pub fn selected(&self) -> Vec<&str> {
        self.shown()
            .map(|r| &*r.id)
            .filter(|id| self.selected.iter().any(|s| **s == **id))
            .collect()
    }
    /// Select these rows (ids the table does not show are left out).
    pub fn select(&mut self, ids: &[&str]) {
        self.selected = ids.iter().filter(|id| self.position(id).is_some()).map(|&id| id.into()).collect();
    }
    pub fn shown(&self) -> impl Iterator<Item = &Row> {
        self.order.iter().map(|&i| &self.rows[i as usize])
    }
    pub fn columns(&self) -> &[Column] {
        &self.setup().columns
    }
    pub fn sort(&self) -> &[SortKey] {
        &self.setup().sort
    }
    pub fn filter_text(&self) -> &str {
        &self.setup().filter_text
    }

    pub fn is_search(&self) -> bool {
        self.kind.is_none() || matches!(self.kind, Some(ListKind::Search(_)))
    }
    /// The search's filter and sort, whatever is listed: the only ones YouTube may be sent.
    pub fn search_limits(&self) -> (&Filter, &[SortKey]) {
        (&self.setups[SEARCH].filter, &self.setups[SEARCH].sort)
    }
    /// The listed kind's key ("history") and what the window calls it ("History").
    pub fn list_names(&self) -> (&'static str, &'static str) {
        let l = &LISTS[self.list()];
        (l.key, l.title)
    }
    /// Shown in another order than YouTube's, or not all of it: scrolling to the end loads no more by itself.
    pub fn arranged(&self) -> bool {
        !self.sort().is_empty() || !self.setup().filter.is_empty()
    }

    /// A click on a column's header. Alone, the column becomes the only key: first in its usual direction (largest or
    /// newest first for counts and dates, A to Z for text), then the other way, then back to YouTube's order. With a
    /// modifier (`add`) it does the same as one more key after the others.
    pub fn click_sort(&mut self, field: usize, add: bool) {
        let first = matches!(
            FIELDS[field].kind,
            Kind::Count | Kind::Number | Kind::Date | Kind::Seconds | Kind::Bool
        ) && FIELDS[field].name != "rank";
        let at = self.sort().iter().position(|k| k.field == field);
        let mut keys = if add { self.sort().to_vec() } else { vec![] };
        // A plain click on one of several keys starts over with that column alone.
        let now = at.filter(|_| add || self.sort().len() == 1).map(|i| self.sort()[i].descending);
        let next = match now {
            None => Some(first),
            Some(d) if d == first => Some(!first),
            Some(_) => None,
        };
        match (next, keys.iter().position(|k| k.field == field)) {
            (Some(descending), Some(i)) => keys[i].descending = descending,
            (Some(descending), None) => keys.push(SortKey { field, descending }),
            (None, Some(i)) => {
                keys.remove(i);
            }
            (None, None) => {}
        }
        self.set_sort(keys);
    }

    /// Sort by these keys (the first decides, the next break its ties, YouTube's order breaks the rest) and show the
    /// new order now. An empty list is YouTube's order.
    pub fn set_sort(&mut self, keys: Vec<SortKey>) {
        self.setup_mut().sort = keys;
        self.pinned = false;
        self.revision += 1;
        self.resort();
    }

    /// Filter with this text (filter.rs) and show the result now. On a parse error nothing changes.
    pub fn set_filter(&mut self, text: &str) -> Result<(), filter::ParseError> {
        let filter = filter::parse(text)?;
        let s = self.setup_mut();
        (s.filter_text, s.filter) = (text.trim().to_string(), filter);
        self.filter_kept = false;
        self.pinned = false;
        self.revision += 1;
        self.resort();
        Ok(())
    }

    /// The shown columns, in order; none are the list's usual ones.
    pub fn set_columns(&mut self, cols: Vec<Column>) {
        let list = self.list();
        self.setup_mut().columns = if cols.is_empty() { default_columns(list) } else { cols };
        self.revision += 1;
    }

    /// The listed kind's columns, sort and filter as in a new table. The other lists keep theirs.
    pub fn reset(&mut self) {
        let list = self.list();
        self.setups[list] = Setup::new(list);
        self.filter_kept = false;
        self.pinned = false;
        self.revision += 1;
        self.resort();
    }

    /// Work the shown order out again from the filter and the sort (the Re-sort button).
    pub fn resort(&mut self) {
        self.order = self.fresh_order();
    }

    /// The order a Re-sort would give.
    fn fresh_order(&self) -> Vec<u32> {
        let mut v = self.sorted_matches();
        if self.pinned && !self.rows.is_empty() {
            v.retain(|&i| i != 0);
            v.insert(0, 0);
        }
        v
    }

    /// The rows that match the filter, in the sort's order.
    fn sorted_matches(&self) -> Vec<u32> {
        let now = rows::now_unix();
        let mut v: Vec<u32> = (0..self.rows.len() as u32)
            .filter(|&i| self.setup().filter.eval(&self.rows[i as usize], now) == Truth::Yes)
            .collect();
        if self.sort().is_empty() {
            return v; // YouTube's order
        }
        let coll = Collator::new();
        // Text keys are made once per sort, not once per comparison.
        let keys: Vec<Vec<Option<crate::collate::Key>>> = self
            .sort()
            .iter()
            .map(|k| {
                if matches!(FIELDS[k.field].kind, Kind::Text | Kind::List | Kind::Language) {
                    // By what the cell shows: a language's name, not its code.
                    self.rows
                        .iter()
                        .map(|r| match r.get(k.field, now) {
                            Val::Unknown => None,
                            v => Some(coll.key(&rows::cell_text(&v, FIELDS[k.field].kind))),
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            })
            .collect();
        v.sort_by(|&a, &b| {
            let (ra, rb) = (&self.rows[a as usize], &self.rows[b as usize]);
            for (n, k) in self.sort().iter().enumerate() {
                let (va, vb) = (ra.get(k.field, now), rb.get(k.field, now));
                // Unknown values go last, whichever the direction.
                let o = match (&va, &vb) {
                    (Val::Unknown, Val::Unknown) => Ordering::Equal,
                    (Val::Unknown, _) => return Ordering::Greater,
                    (_, Val::Unknown) => return Ordering::Less,
                    _ => {
                        let o = compare(&va, &vb, keys[n].get(a as usize), keys[n].get(b as usize), &coll);
                        if k.descending { o.reverse() } else { o }
                    }
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            a.cmp(&b) // YouTube's order
        });
        v
    }

    /// How many shown rows a Re-sort would move, plus the rows it would add or take away (their details changed whether
    /// they match). Moving is counted as the fewest rows to pick up and put back elsewhere.
    pub fn stale(&self) -> usize {
        if !self.arranged() && self.order.len() == self.rows.len() {
            return 0; // YouTube's order, which nothing changes
        }
        let fresh = self.fresh_order();
        let mut place = vec![u32::MAX; self.rows.len()];
        for (p, &i) in fresh.iter().enumerate() {
            place[i as usize] = p as u32;
        }
        let kept: Vec<u32> = self.order.iter().map(|&i| place[i as usize]).filter(|&p| p != u32::MAX).collect();
        let removed = self.order.len() - kept.len();
        let added = fresh.len() - kept.len();
        removed + added + (kept.len() - longest_increasing(&kept))
    }

    /// Filter counts over every loaded row.
    pub fn counts(&self) -> Counts {
        self.setup().filter.counts(self.rows.iter(), rows::now_unix())
    }

    /// Every field in use: the shown columns, the filter's and the sort's.
    pub fn used_fields(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .columns()
            .iter()
            .map(|c| c.field)
            .chain(self.setup().filter.fields())
            .chain(self.sort().iter().map(|k| k.field))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The fields fetched only while used (a shown column, the filter or the sort) that are in use now.
    pub fn on_demand_sources(&self) -> Vec<Source> {
        let mut v: Vec<Source> = self
            .columns()
            .iter()
            .map(|c| c.field)
            .chain(self.setup().filter.fields())
            .chain(self.sort().iter().map(|k| k.field))
            .map(|f| FIELDS[f].source)
            .filter(|s| s.on_demand())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn set_visible(&mut self, first: usize, last: usize) {
        self.visible = Some((first.min(last), first.max(last)));
    }
    /// The ids shown at the visible positions (the window's whole first screen when the view has not said).
    pub fn visible_ids(&self) -> Vec<&str> {
        let (a, z) = self.visible.unwrap_or((0, 24));
        (a..=z.min(self.order.len().saturating_sub(1)))
            .filter_map(|p| self.id_at(p))
            .collect()
    }

    /// The rows with these ids (in the shown order), as tab-separated text with a header line, for a spreadsheet:
    /// the shown columns, cells as the table shows them, tabs and line breaks in a cell turned into spaces.
    pub fn copy(&self, ids: &[&str]) -> String {
        let now = rows::now_unix();
        let clean = |s: String| s.replace(['\t', '\n', '\r'], " ");
        let mut out = self.columns().iter().map(|c| FIELDS[c.field].title).collect::<Vec<_>>().join("\t");
        out.push('\n');
        for r in self.shown().filter(|r| ids.contains(&&*r.id)) {
            let line: Vec<String> = self
                .columns()
                .iter()
                .map(|c| clean(rows::cell_text(&r.get(c.field, now), FIELDS[c.field].kind)))
                .collect();
            out.push_str(&line.join("\t"));
            out.push('\n');
        }
        out
    }

    /// The state a saved view keeps: columns, sort and filter.
    pub fn view_json(&self) -> Value {
        self.setup().to_json()
    }

    /// Apply a saved view's columns, sort and filter to the listed kind (all of it or nothing).
    pub fn apply_view(&mut self, v: &Value) -> Result<(), String> {
        let list = self.list();
        self.setup_mut().apply(v, list)?;
        if v.get("filter").is_some() {
            self.filter_kept = false;
        }
        self.pinned = false;
        self.revision += 1;
        self.resort();
        Ok(())
    }

    /// What layout.rs keeps: each kind of list's columns, sort and filter, without what is as in a new table (so a later
    /// version's default columns arrive).
    pub fn layout_json(&self) -> Value {
        let mut out = json!({});
        for (i, (l, s)) in LISTS.iter().zip(&self.setups).enumerate() {
            let mut v = s.to_json();
            let o = v.as_object_mut().expect("an object");
            if s.columns == default_columns(i) {
                o.remove("columns");
            }
            o.retain(|_, x| *x != json!([]) && *x != json!(""));
            if !o.is_empty() {
                out[l.key] = v;
            }
        }
        out
    }

    /// Take the layouts back, before the first list. A list whose layout makes no sense keeps the default one; Err says
    /// which and why.
    pub fn restore_layout(&mut self, lists: &Value) -> Result<(), String> {
        let lists = lists.as_object().ok_or("no lists")?;
        let mut wrong = vec![];
        for (i, l) in LISTS.iter().enumerate() {
            match lists.get(l.key) {
                Some(v) if v.is_object() => {
                    if let Err(e) = self.setups[i].apply(v, i) {
                        wrong.push(format!("{}: {e}", l.key));
                    }
                }
                Some(_) => wrong.push(format!("{}: not an object", l.key)),
                None => {}
            }
        }
        if wrong.is_empty() { Ok(()) } else { Err(wrong.join("; ")) }
    }

    /// "20 loaded results", or videos in a list that is no search.
    fn loaded_text(&self, n: usize) -> String {
        let one = if self.is_search() { "result" } else { "video" };
        format!("{n} loaded {one}{}", if n == 1 { "" } else { "s" })
    }

    /// Said in the window while a filter that was there before this list hides rows of it, so they never look missing;
    /// empty otherwise. A filter typed for the list says it by itself.
    pub fn filter_notice(&self) -> String {
        let (all, hidden) = (self.rows.len(), self.rows.len() - self.order.len());
        if !self.filter_kept || hidden == 0 {
            return String::new();
        }
        let what = if all == 1 {
            self.loaded_text(1).replacen('1', "the only", 1)
        } else if hidden == all {
            format!("all {}", self.loaded_text(all))
        } else {
            format!("{hidden} of {}", self.loaded_text(all))
        };
        format!("Your earlier filter is still on and hides {what}")
    }

    /// How much of the loaded rows is shown: "12 match among 160 loaded results · 30 not known yet". A list that is no
    /// search is named first.
    pub fn counts_text(&self, c: &Counts) -> String {
        let loaded = self.loaded_text(self.rows.len());
        let list = if self.is_search() {
            String::new()
        } else {
            format!("{} · ", self.list_names().1)
        };
        if self.setup().filter.is_empty() {
            return format!("{list}{} shown among {loaded}", self.order.len());
        }
        let mut t = format!("{list}{} match among {loaded}", c.matching);
        if c.unknown > 0 {
            t.push_str(&format!(" · {} not known yet", c.unknown));
        }
        t
    }

    /// What the window says under the table: the counts, and "3 rows out of order · Re-sort".
    pub fn summary(&self) -> Value {
        let c = self.counts();
        let stale = self.stale();
        let loaded = self.rows.len();
        let mut text = self.counts_text(&c);
        if stale > 0 {
            text.push_str(&format!(" · {} · Re-sort", out_of_order(stale)));
        }
        json!({
            "loaded": loaded,
            "shown": self.order.len(),
            "matching": c.matching,
            "not_matching": c.not_matching,
            "unknown": c.unknown,
            "out_of_order": stale,
            "full": self.is_full(),
            "text": text,
        })
    }
}

/// "3 rows out of order".
pub fn out_of_order(n: usize) -> String {
    format!("{n} {} out of order", if n == 1 { "row" } else { "rows" })
}

/// The columns of a new table of this kind (`ListKind::index`).
fn default_columns(list: usize) -> Vec<Column> {
    let own = LISTS[list].columns;
    let fields: Vec<usize> = if own.is_empty() {
        (0..FIELDS.len()).filter(|&f| FIELDS[f].shown).collect()
    } else {
        own.iter().filter_map(|n| rows::field(n)).collect()
    };
    fields.into_iter().map(|field| Column { field, width: None }).collect()
}

/// Two known values of the same field.
fn compare(
    a: &Val,
    b: &Val,
    ka: Option<&Option<crate::collate::Key>>,
    kb: Option<&Option<crate::collate::Key>>,
    coll: &Collator,
) -> Ordering {
    match (a, b) {
        (Val::Num(x), Val::Num(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Val::Date(x, _), Val::Date(y, _)) => x.cmp(y),
        (Val::Bool(x), Val::Bool(y)) => x.cmp(y),
        _ => match (ka, kb) {
            (Some(Some(x)), Some(Some(y))) => coll.cmp(x, y),
            _ => Ordering::Equal,
        },
    }
}

/// Length of the longest strictly increasing run (not necessarily adjacent), in n log n.
fn longest_increasing(v: &[u32]) -> usize {
    let mut tails: Vec<u32> = Vec::new();
    for &x in v {
        match tails.binary_search(&x) {
            Ok(_) => {}
            Err(i) if i == tails.len() => tails.push(x),
            Err(i) => tails[i] = x,
        }
    }
    tails.len()
}

/// `[{"field": "views", "width": 80}, "title", ...]`; an empty list stands for the list's default columns.
pub fn parse_columns(v: &Value) -> Result<Vec<Column>, String> {
    let a = v.as_array().ok_or("columns must be a list")?;
    let mut out = Vec::new();
    for c in a {
        let (name, width) = match c {
            Value::String(s) => (s.as_str(), None),
            Value::Object(o) => (
                o.get("field").and_then(Value::as_str).ok_or("each column needs a field")?,
                o.get("width").and_then(Value::as_u64).map(|w| w.clamp(20, 2000) as u32),
            ),
            _ => return Err("each column is a field name or {field, width}".into()),
        };
        let field = rows::field(name).ok_or_else(|| format!("unknown field {name}"))?;
        if out.iter().any(|c: &Column| c.field == field) {
            return Err(format!("{name} is listed twice"));
        }
        out.push(Column { field, width });
    }
    Ok(out)
}

/// `[{"field": "views", "descending": true}, "title", "-published"]` (a leading - is descending).
pub fn parse_sort(v: &Value) -> Result<Vec<SortKey>, String> {
    let a = v.as_array().ok_or("sort must be a list")?;
    let mut out = Vec::new();
    for k in a {
        let (name, descending) = match k {
            Value::String(s) => match s.strip_prefix('-') {
                Some(n) => (n, true),
                None => (s.strip_prefix('+').unwrap_or(s), false),
            },
            Value::Object(o) => (
                o.get("field").and_then(Value::as_str).ok_or("each sort key needs a field")?,
                o.get("descending").and_then(Value::as_bool).unwrap_or(false),
            ),
            _ => return Err("each sort key is a field name or {field, descending}".into()),
        };
        let field = rows::field(name).ok_or_else(|| format!("unknown field {name}"))?;
        out.push(SortKey { field, descending });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::Details;

    fn row(id: &str, title: &str, views: Option<u64>) -> Row {
        Row {
            id: id.into(),
            title: title.into(),
            views,
            ..Default::default()
        }
    }
    fn ids(t: &Table) -> Vec<&str> {
        (0..t.len()).filter_map(|p| t.id_at(p)).collect()
    }
    fn table() -> Table {
        let mut t = Table::new();
        t.replace(
            ListKind::Search("q".into()),
            vec![
                row("a", "Part 10", Some(5)),
                row("b", "part 2", None),
                row("c", "Apple", Some(50)),
                row("d", "zed", Some(5)),
                row("a", "dup", None),
            ],
        );
        t
    }

    #[test]
    fn ids_are_unique_and_rank_is_youtubes_order() {
        let t = table();
        assert_eq!(t.loaded(), 4);
        assert_eq!(ids(&t), ["a", "b", "c", "d"]);
        assert_eq!(t.row("c").unwrap().rank, 2);
    }

    #[test]
    fn sort_is_stable_with_unknown_last_both_ways() {
        let mut t = table();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        assert_eq!(ids(&t), ["c", "a", "d", "b"], "ties keep YouTube's order, unknown last");
        t.set_sort(parse_sort(&json!(["views"])).unwrap());
        assert_eq!(ids(&t), ["a", "d", "c", "b"], "unknown last ascending too");
        t.set_sort(parse_sort(&json!([{"field": "title"}])).unwrap());
        assert_eq!(ids(&t), ["c", "b", "a", "d"], "locale order: case ignored, numbers as numbers");
        t.set_sort(parse_sort(&json!(["views", "-title"])).unwrap());
        assert_eq!(ids(&t), ["d", "a", "c", "b"], "the second key breaks ties");
    }

    #[test]
    fn languages_sort_and_copy_by_name() {
        let mut t = table();
        // By name: Chinese, German, Spanish (in English); by code it would be de, es, zh.
        for (id, l) in [("a", "es"), ("b", "zh"), ("c", "de")] {
            t.update(id, |r| {
                r.streams = Some(Box::new(crate::rows::Streams {
                    language: Some((l.into(), crate::rows::LanguageFrom::Original)),
                    ..Default::default()
                }))
            });
        }
        t.set_sort(parse_sort(&json!(["language"])).unwrap());
        let coll = Collator::new();
        let mut want = ["a", "b", "c"].map(|id| (crate::lang::name(t.row(id).unwrap().language().unwrap().0), id));
        want.sort_by(|x, y| coll.cmp_str(x.0, y.0));
        assert_eq!(ids(&t), [want[0].1, want[1].1, want[2].1, "d"], "the unknown one last");
        t.set_columns(parse_columns(&json!(["title", "language"])).unwrap());
        assert_eq!(t.copy(&["c"]), format!("Title\tLanguage\nApple\t{}\n", crate::lang::name("de")));
    }

    #[test]
    fn the_video_asked_for_stays_on_top() {
        let mut t = table();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        t.set_filter("views>=50").unwrap();
        let rows = || vec![row("x", "Asked for", Some(7)), row("a", "A", Some(60)), row("b", "B", Some(70))];
        t.replace(ListKind::Search("q".into()), rows());
        assert_eq!(ids(&t), ["b", "a"]);
        t.pin_first();
        assert_eq!(
            ids(&t),
            ["x", "b", "a"],
            "on top, though the filter and the sort of before say otherwise"
        );
        assert_eq!((t.selected(), t.stale()), (vec!["x"], 0));
        t.append(vec![row("c", "C", Some(80))]);
        t.resort();
        assert_eq!(ids(&t), ["x", "c", "b", "a"]);
        t.set_filter("views>=70").unwrap();
        assert_eq!(ids(&t), ["c", "b"], "a filter typed for this list counts for every row");
        t.pin_first();
        t.set_sort(parse_sort(&json!(["views"])).unwrap());
        assert_eq!(ids(&t), ["b", "c"], "and so does a sort");
        t.pin_first();
        t.replace(ListKind::Search("r".into()), rows());
        assert_eq!(ids(&t), ["b"], "the next list has no such row");
    }

    #[test]
    fn rows_never_move_by_themselves() {
        let mut t = table();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        assert_eq!(t.stale(), 0);
        // b gets the most views: it stays last until a re-sort.
        assert!(t.update("b", |r| r.views = Some(1000)));
        assert_eq!(ids(&t), ["c", "a", "d", "b"]);
        assert_eq!(t.stale(), 1);
        assert!(t.summary()["text"].as_str().unwrap().contains("1 row out of order · Re-sort"));
        // A new page goes at the end, out of order.
        assert_eq!(t.append(vec![row("e", "e", Some(2000)), row("c", "again", None)]), 1);
        assert_eq!(ids(&t), ["c", "a", "d", "b", "e"]);
        assert_eq!(t.stale(), 2);
        t.resort();
        assert_eq!(ids(&t), ["e", "b", "c", "a", "d"]);
        assert_eq!(t.stale(), 0);
        assert!(!t.update("zz", |_| {}), "a row not in the table is not changed");
    }

    #[test]
    fn filter_counts_and_held_membership() {
        let mut t = table();
        t.set_filter("views>=5").unwrap();
        assert_eq!(ids(&t), ["a", "c", "d"]);
        let s = t.summary();
        assert_eq!(
            (s["matching"].as_u64(), s["unknown"].as_u64(), s["not_matching"].as_u64()),
            (Some(3), Some(1), Some(0))
        );
        assert!(
            s["text"]
                .as_str()
                .unwrap()
                .starts_with("3 match among 4 loaded results · 1 not known yet")
        );
        t.update("b", |r| r.views = Some(9));
        assert_eq!(ids(&t), ["a", "c", "d"], "b now matches but is not added until a re-sort");
        assert_eq!(t.stale(), 1);
        assert!(t.set_filter("views>").is_err());
        assert_eq!(t.filter_text(), "views>=5", "a bad filter changes nothing");
    }

    #[test]
    fn header_clicks_cycle_and_a_modifier_adds_keys() {
        let mut t = table();
        let (views, title) = (rows::field("views").unwrap(), rows::field("title").unwrap());
        let keys = |t: &Table| t.sort().iter().map(|k| (FIELDS[k.field].name, k.descending)).collect::<Vec<_>>();
        t.click_sort(views, false);
        assert_eq!(keys(&t), [("views", true)], "most viewed first");
        t.click_sort(views, false);
        assert_eq!(keys(&t), [("views", false)]);
        t.click_sort(views, false);
        assert!(keys(&t).is_empty(), "back to YouTube's order");
        t.click_sort(views, false);
        t.click_sort(title, true);
        assert_eq!(keys(&t), [("views", true), ("title", false)]);
        t.click_sort(views, true);
        assert_eq!(keys(&t), [("views", false), ("title", false)], "a key keeps its place");
        t.click_sort(views, true);
        assert_eq!(keys(&t), [("title", false)]);
        t.click_sort(views, true);
        t.click_sort(title, false);
        assert_eq!(keys(&t), [("title", false)], "a plain click starts over");
    }

    #[test]
    fn every_kind_of_list_keeps_its_own_layout() {
        let mut t = table();
        t.set_filter("views>=5").unwrap();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        let names = |t: &Table| t.columns().iter().map(|c| FIELDS[c.field].name).collect::<Vec<_>>();
        let search = names(&t);
        t.replace(ListKind::Feed, vec![row("x", "x", Some(1)), row("y", "y", Some(9))]);
        assert_eq!(ids(&t), ["x", "y"], "a list starts whole, in its own order");
        assert_eq!(
            names(&t),
            ["title", "channel", "published", "duration_s", "language", "views", "likes"]
        );
        assert_eq!(
            (t.search_limits().0.is_empty(), t.search_limits().1.len()),
            (false, 1),
            "only a search's"
        );
        t.click_sort(rows::field("views").unwrap(), false);
        t.set_columns(parse_columns(&json!(["views", {"field": "title", "width": 99}])).unwrap());
        assert_eq!(ids(&t), ["y", "x"]);
        t.replace(
            ListKind::History,
            vec![row("h", "h", None), row("i", "i", None), row("h", "h", None)],
        );
        assert_eq!(
            ids(&t),
            ["h", "i"],
            "a video watched twice is listed once, where it was watched last"
        );
        assert_eq!(
            names(&t),
            ["rank", "title", "channel", "duration_s", "language", "published", "views"]
        );
        t.set_filter("title:i").unwrap();
        t.replace(ListKind::WatchLater, vec![row("w", "w", None)]);
        assert_eq!((ids(&t), t.filter_text()), (vec!["w"], ""));
        t.replace(
            ListKind::Search("r".into()),
            vec![row("a", "a", Some(6)), row("b", "b", Some(7)), row("c", "c", Some(1))],
        );
        assert_eq!((ids(&t), t.filter_text(), names(&t)), (vec!["b", "a"], "views>=5", search));
        // The layouts of all of them survive a restart.
        let mut u = Table::new();
        u.restore_layout(&t.layout_json()).unwrap();
        assert_eq!(u.layout_json(), t.layout_json());
        u.replace(ListKind::Feed, vec![row("x", "x", Some(1)), row("y", "y", Some(9))]);
        assert_eq!(
            (ids(&u), names(&u), u.columns()[1].width),
            (vec!["y", "x"], vec!["views", "title"], Some(99))
        );
        u.replace(ListKind::History, vec![row("h", "h", None)]);
        assert_eq!(u.filter_notice(), "Your earlier filter is still on and hides the only loaded video");
        assert_eq!(u.summary()["text"], "History · 0 match among 1 loaded video");
        // One bad layout does not take the others with it.
        let mut v = t.layout_json();
        v["feed"]["columns"] = json!(["gone"]);
        let mut w = Table::new();
        assert_eq!(w.restore_layout(&v).unwrap_err(), "feed: unknown field gone");
        assert_eq!(w.filter_text(), "views>=5");
        assert_eq!(w.layout_json().get("feed"), None);
    }

    #[test]
    fn rows_are_taken_out_in_place() {
        let mut t = table();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        t.select(&["a", "d"]);
        let g = t.generation;
        t.remove(&["a".into(), "zz".into()]);
        assert_eq!((ids(&t), t.selected(), t.loaded()), (vec!["c", "d", "b"], vec!["d"], 3));
        assert!(t.generation > g && t.shrunk, "indexes mean other rows now");
        assert_eq!((t.row("d").unwrap().rank, t.stale()), (2, 0));
        t.replace(ListKind::Watched, vec![]);
        assert!(!t.shrunk && !t.loading(), "nothing is asked for the watched list");
    }

    #[test]
    fn a_filter_from_before_says_that_it_hides_rows() {
        let mut t = Table::new();
        t.restore_layout(&json!({"search": {"filter": "views>=5"}})).unwrap();
        assert_eq!(t.filter_notice(), "", "nothing is listed yet");
        let rows = || vec![row("a", "a", Some(5)), row("b", "b", Some(1)), row("c", "c", None)];
        t.replace(ListKind::Search("q".into()), rows());
        assert_eq!(t.filter_notice(), "Your earlier filter is still on and hides 2 of 3 loaded results");
        t.set_sort(parse_sort(&json!(["title"])).unwrap());
        assert!(!t.filter_notice().is_empty(), "a sort does not make the filter new");
        t.set_filter("views>=5").unwrap();
        assert_eq!(t.filter_notice(), "", "typed for this list");
        t.replace(ListKind::Search("r".into()), vec![row("b", "b", Some(1)), row("d", "d", None)]);
        assert!(t.filter_notice().ends_with("hides all 2 loaded results"));
        t.set_filter("").unwrap();
        assert_eq!((t.filter_notice().as_str(), t.len()), ("", 2));
        t.replace(ListKind::Search("s".into()), rows());
        assert_eq!(t.filter_notice(), "", "no filter, nothing to say");
    }

    #[test]
    fn a_reset_is_a_new_table_with_the_same_rows() {
        let mut t = table();
        t.set_filter("views>=5").unwrap();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        t.set_columns(parse_columns(&json!([{"field": "title", "width": 90}])).unwrap());
        let before = t.revision;
        t.reset();
        assert!(t.revision > before);
        assert_eq!(t.view_json(), Table::new().view_json());
        assert_eq!(t.layout_json(), json!({}), "nothing to keep");
        assert_eq!(ids(&t), ["a", "b", "c", "d"]);
        // Only the listed kind is reset, to its own columns.
        t.set_filter("views>=5").unwrap();
        t.replace(ListKind::Feed, vec![]);
        t.set_columns(parse_columns(&json!(["title"])).unwrap());
        t.reset();
        assert_eq!(t.layout_json(), json!({"search": {"filter": "views>=5"}}));
        assert_eq!(t.columns(), default_columns(1));
    }

    #[test]
    fn an_update_names_the_cells_that_changed() {
        let mut t = table();
        t.set_columns(parse_columns(&json!(["title", "views", "likes"])).unwrap());
        let bit = |n: &str| 1u64 << rows::field(n).unwrap();
        let (i, mask) = t
            .update_cells("c", |r| {
                r.details = Some(Box::new(Details {
                    title: "Apple".into(),
                    likes: Some(3),
                    ..Default::default()
                }))
            })
            .unwrap();
        assert_eq!((i, mask), (2, bit("likes")), "same title and views: only the likes cell");
        let (_, mask) = t.update_cells("a", |r| r.unavailable = Source::Details.bit()).unwrap();
        assert_eq!(mask, bit("likes"), "loading turned into not available");
        assert!(t.update_cells("zz", |_| {}).is_none());
        t.select(&["d", "zz", "a"]);
        assert_eq!(t.selected(), ["a", "d"], "in the shown order");
        t.set_columns(parse_columns(&json!([])).unwrap());
        assert_eq!(t.columns(), default_columns(SEARCH));
    }

    #[test]
    fn a_shorts_channel_sorts_filters_and_copies() {
        let mut t = Table::new();
        let listed = |id: &str, ch: &str| Row {
            channel: Some(ch.into()),
            ..row(id, "T", None)
        };
        t.replace(
            ListKind::Search("q".into()),
            vec![row("s", "Short", None), listed("a", "Alpha"), listed("z", "Zeta")],
        );
        t.set_columns(parse_columns(&json!(["title", "channel"])).unwrap());
        let (_, mask) = t
            .update_cells("s", |r| {
                r.details = Some(Box::new(Details {
                    title: "Short".into(),
                    channel: Some("Middle".into()),
                    channel_asked: true,
                    ..Default::default()
                }))
            })
            .unwrap();
        assert_eq!(mask, 1u64 << rows::field("channel").unwrap(), "its cell is drawn again");
        t.set_sort(parse_sort(&json!(["channel"])).unwrap());
        assert_eq!(ids(&t), ["a", "s", "z"]);
        t.set_filter("channel:middle").unwrap();
        assert_eq!(ids(&t), ["s"]);
        assert_eq!(t.copy(&["s"]), "Title\tChannel\nShort\tMiddle\n");
    }

    #[test]
    fn copy_is_tab_separated_with_a_header() {
        let mut t = table();
        t.set_columns(parse_columns(&json!(["title", {"field": "views", "width": 90}, "likes"])).unwrap());
        t.update("c", |r| {
            r.details = Some(Box::new(Details {
                title: "Apple\tpie".into(),
                likes: Some(3),
                ..Default::default()
            }))
        });
        assert_eq!(t.copy(&["c", "a"]), "Title\tViews\tLikes\nPart 10\t5\t\nApple pie\t50\t3\n");
        let v = t.view_json();
        assert_eq!(v["columns"][1], json!({"field": "views", "width": 90}));
        let mut u = Table::new();
        u.apply_view(&v).unwrap();
        assert_eq!(u.view_json(), v);
        assert!(u.apply_view(&json!({"sort": ["nosuch"]})).is_err());
    }

    #[test]
    fn on_demand_fields_follow_columns_filter_and_sort() {
        let mut t = table();
        assert_eq!(t.on_demand_sources(), [Source::Streams], "the language, shown at first");
        t.set_columns(parse_columns(&json!(["title", "views"])).unwrap());
        assert!(t.on_demand_sources().is_empty());
        t.set_filter("subs>1m").unwrap();
        assert_eq!(t.on_demand_sources(), [Source::Social]);
        t.set_sort(parse_sort(&json!(["-resolution"])).unwrap());
        assert_eq!(t.on_demand_sources(), [Source::Social, Source::Streams]);
    }

    #[test]
    fn longest_run() {
        assert_eq!(longest_increasing(&[0, 1, 2, 3]), 4);
        assert_eq!(longest_increasing(&[3, 0, 1, 2]), 3);
        assert_eq!(longest_increasing(&[]), 0);
    }
}
