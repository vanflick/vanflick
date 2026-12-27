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

/// What the table lists. Search first; the others use the same rows.
#[derive(Clone, Debug, PartialEq)]
pub enum ListKind {
    Search(String),
    Feed,
    History,
    WatchLater,
}

impl ListKind {
    pub fn to_json(&self) -> Value {
        match self {
            ListKind::Search(q) => json!({"list": "search", "query": q}),
            ListKind::Feed => json!({"list": "feed"}),
            ListKind::History => json!({"list": "history"}),
            ListKind::WatchLater => json!({"list": "watch_later"}),
        }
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
    sort: Vec<SortKey>,
    filter_text: String,
    filter: Filter,
    columns: Vec<Column>,
    /// The positions the window shows now (first, last), for fetching their details first.
    visible: Option<(usize, usize)>,
    /// Counts the lists put in the table, so work for an older list is dropped.
    pub generation: u64,
    /// The rows selected in the window, by video id.
    selected: Vec<Box<str>>,
    /// Missing details are on their way (the fetcher was not stopped): empty cells say "loading" rather than "unknown".
    pub fetching: bool,
    /// The search's sort and filter while another list (the feed, history, Watch Later) is shown: those start in their
    /// own order, unfiltered, and the next search gets its own back.
    search_setup: Option<(Vec<SortKey>, String, Filter)>,
    /// Counts changes of the columns, the sort and the filter, so layout.rs knows when there is something to write.
    pub revision: u64,
    /// The filter was set before this list was: from the last time the app ran, or for an earlier list. The window then
    /// says that it hides rows (`filter_notice`).
    filter_kept: bool,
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
            sort: Vec::new(),
            filter_text: String::new(),
            filter: Filter::default(),
            columns: default_columns(),
            visible: None,
            generation: 0,
            selected: Vec::new(),
            fetching: true,
            search_setup: None,
            revision: 0,
            filter_kept: false,
        }
    }

    /// A new list: these rows (in YouTube's order, duplicates dropped, at most MAX_ROWS), shown with the current
    /// columns; a search also with the current sort and filter, any other list in its own order.
    pub fn replace(&mut self, kind: ListKind, rows: Vec<Row>) {
        if matches!(kind, ListKind::Search(_)) {
            if let Some((s, t, f)) = self.search_setup.take() {
                (self.sort, self.filter_text, self.filter) = (s, t, f);
            }
        } else {
            let own = (
                std::mem::take(&mut self.sort),
                std::mem::take(&mut self.filter_text),
                std::mem::take(&mut self.filter),
            );
            self.search_setup.get_or_insert(own);
        }
        self.filter_kept = !self.filter.is_empty();
        self.kind = Some(kind);
        self.selected.clear();
        self.rows.clear();
        self.by_id.clear();
        self.visible = None;
        self.generation += 1;
        self.add(rows);
        self.rows.shrink_to_fit();
        self.resort();
    }

    /// Rows that continue the list (the next page): those not listed yet, at the end of the shown order when they match
    /// the filter. Returns how many were added.
    pub fn append(&mut self, rows: Vec<Row>) -> usize {
        let from = self.rows.len();
        self.add(rows);
        let now = rows::now_unix();
        for i in from..self.rows.len() {
            if self.filter.eval(&self.rows[i], now) == Truth::Yes {
                self.order.push(i as u32);
            }
        }
        self.rows.len() - from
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
        let fetching = self.fetching;
        let look = |r: &Row, f: usize| (rows::cell_text(&r.get(f, now), FIELDS[f].kind), r.cell_state(f, now, fetching));
        let before: Vec<_> = self.columns.iter().map(|c| look(&self.rows[i as usize], c.field)).collect();
        f(&mut self.rows[i as usize]);
        let mut mask = 0;
        for (c, b) in self.columns.iter().zip(before) {
            if look(&self.rows[i as usize], c.field) != b {
                mask |= 1u64 << c.field;
            }
        }
        if !self.is_search() {
            mask |= 1 << 63; // shown as one line per row (grid.m), which this may have changed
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
        &self.columns
    }
    pub fn sort(&self) -> &[SortKey] {
        &self.sort
    }
    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }

    pub fn is_search(&self) -> bool {
        self.kind.is_none() || matches!(self.kind, Some(ListKind::Search(_)))
    }
    /// Shown in another order than YouTube's, or not all of it: scrolling to the end loads no more by itself.
    pub fn arranged(&self) -> bool {
        !self.sort.is_empty() || !self.filter.is_empty()
    }

    /// A click on a column's header. Alone, the column becomes the only key: first in its usual direction (largest or
    /// newest first for counts and dates, A to Z for text), then the other way, then back to YouTube's order. With a
    /// modifier (`add`) it does the same as one more key after the others.
    pub fn click_sort(&mut self, field: usize, add: bool) {
        let first = matches!(
            FIELDS[field].kind,
            Kind::Count | Kind::Number | Kind::Date | Kind::Seconds | Kind::Bool
        ) && FIELDS[field].name != "rank";
        let at = self.sort.iter().position(|k| k.field == field);
        let mut keys = if add { self.sort.clone() } else { vec![] };
        // A plain click on one of several keys starts over with that column alone.
        let now = at.filter(|_| add || self.sort.len() == 1).map(|i| self.sort[i].descending);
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
        self.sort = keys;
        self.revision += 1;
        self.resort();
    }

    /// Filter with this text (filter.rs) and show the result now. On a parse error nothing changes.
    pub fn set_filter(&mut self, text: &str) -> Result<(), filter::ParseError> {
        self.filter = filter::parse(text)?;
        self.filter_text = text.trim().to_string();
        self.filter_kept = false;
        self.revision += 1;
        self.resort();
        Ok(())
    }

    /// The shown columns, in order.
    pub fn set_columns(&mut self, cols: Vec<Column>) {
        self.columns = cols;
        self.revision += 1;
    }

    /// The columns, the sort and the filter of a new table.
    pub fn reset(&mut self) {
        self.columns = default_columns();
        self.sort.clear();
        self.filter_text.clear();
        self.filter = Filter::default();
        self.filter_kept = false;
        if let Some(search) = &mut self.search_setup {
            *search = Default::default();
        }
        self.revision += 1;
        self.resort();
    }

    /// Work the shown order out again from the filter and the sort (the Re-sort button).
    pub fn resort(&mut self) {
        self.order = self.fresh_order();
    }

    /// The order a Re-sort would give.
    fn fresh_order(&self) -> Vec<u32> {
        let now = rows::now_unix();
        let mut v: Vec<u32> = (0..self.rows.len() as u32)
            .filter(|&i| self.filter.eval(&self.rows[i as usize], now) == Truth::Yes)
            .collect();
        if self.sort.is_empty() {
            return v; // YouTube's order
        }
        let coll = Collator::new();
        // Text keys are made once per sort, not once per comparison.
        let keys: Vec<Vec<Option<crate::collate::Key>>> = self
            .sort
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
            for (n, k) in self.sort.iter().enumerate() {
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
        self.filter.counts(self.rows.iter(), rows::now_unix())
    }

    /// Every field in use: the shown columns, the filter's and the sort's.
    pub fn used_fields(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .columns
            .iter()
            .map(|c| c.field)
            .chain(self.filter.fields())
            .chain(self.sort.iter().map(|k| k.field))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The fields fetched only while used (a shown column, the filter or the sort) that are in use now.
    pub fn on_demand_sources(&self) -> Vec<Source> {
        let mut v: Vec<Source> = self
            .columns
            .iter()
            .map(|c| c.field)
            .chain(self.filter.fields())
            .chain(self.sort.iter().map(|k| k.field))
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
        let mut out = self.columns.iter().map(|c| FIELDS[c.field].title).collect::<Vec<_>>().join("\t");
        out.push('\n');
        for r in self.shown().filter(|r| ids.contains(&&*r.id)) {
            let line: Vec<String> = self
                .columns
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
        json!({
            "columns": self.columns.iter().map(|c| match c.width {
                Some(w) => json!({"field": FIELDS[c.field].name, "width": w}),
                None => json!({"field": FIELDS[c.field].name}),
            }).collect::<Vec<_>>(),
            "sort": sort_json(&self.sort),
            "filter": self.filter_text,
        })
    }

    /// Apply a saved view's columns, sort and filter (all of it or nothing).
    pub fn apply_view(&mut self, v: &Value) -> Result<(), String> {
        let columns = match v.get("columns") {
            Some(c) => Some(parse_columns(c)?),
            None => None,
        };
        let sort = match v.get("sort") {
            Some(s) => Some(parse_sort(s)?),
            None => None,
        };
        let filter_text = v
            .get("filter")
            .map(|f| f.as_str().ok_or("filter must be text").map(str::to_string))
            .transpose()?;
        let filter = match &filter_text {
            Some(t) => Some(filter::parse(t).map_err(|e| format!("filter: {e}"))?),
            None => None,
        };
        if let Some(c) = columns {
            self.columns = c;
        }
        if let Some(s) = sort {
            self.sort = s;
        }
        if let (Some(t), Some(f)) = (filter_text, filter) {
            self.filter_text = t;
            self.filter = f;
            self.filter_kept = false;
        }
        self.revision += 1;
        self.resort();
        Ok(())
    }

    /// What layout.rs keeps: each kind of list's columns, sort and filter, without what is as in a new table (so a later
    /// version's default columns arrive). Only a search has a layout; the other lists are plain.
    pub fn layout_json(&self) -> Value {
        let mut v = self.view_json();
        if let Some((sort, filter, _)) = &self.search_setup {
            v["sort"] = sort_json(sort);
            v["filter"] = json!(filter);
        }
        let o = v.as_object_mut().expect("an object");
        if self.columns == default_columns() {
            o.remove("columns");
        }
        o.retain(|_, x| *x != json!([]) && *x != json!(""));
        if o.is_empty() { json!({}) } else { json!({"search": v}) }
    }

    /// Take the layout back (all of it or nothing), before the first list.
    pub fn restore_layout(&mut self, lists: &Value) -> Result<(), String> {
        let lists = lists.as_object().ok_or("no lists")?;
        match lists.get("search") {
            Some(v) if v.is_object() => self.apply_view(v),
            Some(_) => Err("the search's layout is not an object".into()),
            None => Ok(()),
        }
    }

    /// Said in the window while a filter that was there before this list hides rows of it, so they never look missing;
    /// empty otherwise. A filter typed for the list says it by itself.
    pub fn filter_notice(&self) -> String {
        let (all, hidden) = (self.rows.len(), self.rows.len() - self.order.len());
        if !self.filter_kept || hidden == 0 {
            return String::new();
        }
        let what = match (hidden == all, hidden) {
            (true, 1) => "the only loaded result".to_string(),
            (true, n) => format!("all {n} loaded results"),
            (false, n) => format!("{n} of {all} loaded results"),
        };
        format!("Your earlier filter is still on and hides {what}")
    }

    /// How much of the loaded rows is shown: "12 match among 160 loaded results · 30 not known yet".
    pub fn counts_text(&self, c: &Counts) -> String {
        let loaded = self.rows.len();
        if self.filter.is_empty() {
            return format!("{} shown among {loaded} loaded results", self.order.len());
        }
        let mut t = format!("{} match among {loaded} loaded results", c.matching);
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

fn sort_json(keys: &[SortKey]) -> Value {
    json!(
        keys.iter()
            .map(|k| json!({"field": FIELDS[k.field].name, "descending": k.descending}))
            .collect::<Vec<_>>()
    )
}

/// "3 rows out of order".
pub fn out_of_order(n: usize) -> String {
    format!("{n} {} out of order", if n == 1 { "row" } else { "rows" })
}

/// The columns of a new table.
pub fn default_columns() -> Vec<Column> {
    FIELDS
        .iter()
        .enumerate()
        .filter(|(_, f)| f.shown)
        .map(|(i, _)| Column { field: i, width: None })
        .collect()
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

/// `[{"field": "views", "width": 80}, "title", ...]`; an empty list is the default columns.
pub fn parse_columns(v: &Value) -> Result<Vec<Column>, String> {
    let a = v.as_array().ok_or("columns must be a list")?;
    if a.is_empty() {
        return Ok(default_columns());
    }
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
    fn a_search_gets_its_sort_and_filter_back_after_another_list() {
        let mut t = table();
        t.set_filter("views>=5").unwrap();
        t.set_sort(parse_sort(&json!(["-views"])).unwrap());
        t.replace(ListKind::Feed, vec![row("x", "x", None), row("y", "y", Some(9))]);
        assert_eq!(ids(&t), ["x", "y"], "the feed is shown whole, in its own order");
        t.replace(ListKind::History, vec![row("h", "h", None)]);
        t.replace(
            ListKind::Search("r".into()),
            vec![row("a", "a", Some(6)), row("b", "b", Some(7)), row("c", "c", Some(1))],
        );
        assert_eq!(ids(&t), ["b", "a"]);
        assert_eq!(t.filter_text(), "views>=5");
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
        // While another list is shown, the search's sort and filter that wait are reset too.
        t.set_filter("views>=5").unwrap();
        t.replace(ListKind::Feed, vec![]);
        t.reset();
        assert_eq!(t.layout_json(), json!({}));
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
        assert_eq!(parse_columns(&json!([])).unwrap(), default_columns());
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
