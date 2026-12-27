# The search results table: data side

The window's list of videos is becoming a table you can sort, filter and copy like a spreadsheet. This page describes the data behind it: the rows, the filter language, sorting, and the interface the table view uses. The view itself comes later.

## Rows

A row is one video, found by its video id: picking, appending and updating always go by id, never by row number (`crates/player/src/table.rs`). The list keeps YouTube's order (the `rank` field), holds at most 500 videos, and drops a video that is already listed.

`rows::FIELDS` (`crates/player/src/rows.rs`) is the row schema, written once. The JSON of a row, the `rows` and `search` answers in the control protocol and `docs/schema.json`, the filter's field names and units, sorting, cell text and copied text all come from it. `vanflick table` prints every field with its kind and source (`fields`).

A field gets its value from one of these sources:

- **search:** YouTube's search page, known as soon as the row is listed. Besides title, channel, length and views, the page also gives the exact view count (a Short's is rounded, "7.5K"), people watching a live stream, the age text ("3 days ago"), the description snippet, the badges (New, 4K, CC, LIVE), the verified badge, the channel's @handle, chapters, and an upcoming stream's start. Shorts are results too: search no longer asks YouTube for videos only, and a Shorts shelf's Shorts are listed where the shelf stands. Channels, playlists and "People also watched" shelves are left out.
- **details, social, streams:** fetched after the row is listed (the next change).
- **computed:** views per day and likes per 100 views.

A value that is not known yet is left out of a row's JSON and shows as an empty cell.

## Filter

One line, in the style of the Everything search tool, applied to the loaded rows locally and at once (`crates/player/src/filter.rs`):

| Write                                       | Means                                                         |
| ------------------------------------------- | ------------------------------------------------------------- |
| `tokyo walk`                                | both words (space is AND); a lone `and` is ignored            |
| `osaka\|tokyo walk`                         | (osaka OR tokyo) AND walk: `\|` binds before AND              |
| `!live`                                     | NOT                                                           |
| `"night walk"`                              | the phrase                                                    |
| `channel:nhk`, `tags:train`                 | the field contains it (a list field: one of its entries)      |
| `views>1m`, `views:>1m`, `likes>=500`       | compare; units follow the field: `1m` is a million for counts |
| `length>20m`, `length:10m..30m`             | lengths take h, m and s, or 1:30:00; a bare number is minutes |
| `published:7days`, `published<2weeks`       | the last seven days; older than two weeks                     |
| `published:2026-12`, `published>2026-12-08` | that month; after that day (days in this Mac's time zone)     |
| `resolution>=4k`, `chapters:>5`             | heights take 1080p and 4k; a number compares a list's count   |
| `is:short`, `live:no`, `has:captions`       | yes-or-no fields; a known, non-empty field                    |
| `likes:unknown`                             | rows whose value is not known yet                             |

A plain word searches the titles (the original and the listed one) and the channel's name. A word with a colon that is not a field (`re:zero`) is an error; put it in quotes to search for the text.

**Unknown values.** A row whose value is not known yet is never counted as a match, not even under `!`. Every row is a match, not a match, or unknown, and the summary gives all three counts: "12 match among 160 loaded results · 30 not known yet".

**Errors.** A filter that does not parse is refused with what is wrong and where, and nothing changes: `filter: views takes a count like 500, 10k or 1.5m, not lots (at character 7)`.

## Sorting

- Sort keys come as a list, the first one decides: `views,-published`, where a leading `-` sorts descending.
- A sort is stable: ties keep YouTube's order.
- Unknown values go last in both directions.
- Text sorts the way this Mac's language and region settings do (Core Foundation's localized comparison): case is ignored, and numbers in text compare as numbers, so "Part 2" comes before "Part 10".

**Rows never move by themselves.** The shown order is worked out when the sort or the filter changes, or on Re-sort, and is then held:

- Rows from a later page go at the end.
- Details that change a row's place, or whether it matches, leave the row where it is.

The summary's `out_of_order` counts what a Re-sort would change: the rows it would move (counted as the fewest rows to pick up and put back), plus those it would add or take away. The window shows it as "3 rows out of order · Re-sort".

While the table is sorted or filtered, scrolling to the end no longer loads the next page: the new rows would land out of order. The view's "Load 20 more" and "Load up to 100 more" buttons send `search` with `more` and `limit` 20 or 100.

## Control protocol and command line

| Method  | Command line                                                                                                           | What it does                                                                                                                                                                        |
| ------- | ---------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `table` | `vanflick table [--sort views,-published] [--filter '…'] [--columns title,views:90,likes] [--resort] [--visible 0-24]` | Sets up the table: the shown columns (with widths), the sort and the filter. Every value is checked before anything changes. Prints the table's state, its summary and every field. |
| `rows`  | `vanflick rows [--offset n] [--limit n] [--fields a,b] [--cells]`                                                      | The rows in the shown order, as JSON values or as the text each cell shows.                                                                                                         |
| `copy`  | `vanflick copy --ids a,b \| --all`                                                                                     | Rows as tab-separated text with a header line, which Excel and Numbers paste as cells.                                                                                              |

MCP has the same tools, since the MCP adapter generates its tools from the protocol's schema.

## The interface for the table view

The view, whichever macOS control it uses, needs these from `Table` (`crates/player/src/table.rs`). All of them run in the app process, on any thread, under the controller's lock.

| Need                                    | Call                                                                                                                       |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Columns: field, title, kind, width      | `columns()`, and `rows::FIELDS[field]` for the title, kind and description                                                 |
| Number of shown rows                    | `len()`                                                                                                                    |
| What a row is                           | `id_at(pos)` gives the video id, `row_at(pos)` the typed row                                                               |
| A cell's text                           | `cell(pos, field, now)`: dates as 2026-12-08 14:13 in this Mac's time zone, lengths as 1:02:03, numbers without separators |
| A click on a header                     | `set_sort(keys)`; a header menu writes `field:…` terms into the filter bar and calls `set_filter(text)`                    |
| The filter bar                          | `set_filter(text)` returns the parse error with its position                                                               |
| Columns resized, moved, shown or hidden | `set_columns(columns)`                                                                                                     |
| The Re-sort button                      | `resort()`                                                                                                                 |
| The line under the table                | `summary()` (counts, `out_of_order`, text)                                                                                 |
| Scrolling                               | `set_visible(first, last)`, so the details of the rows on screen are fetched first                                         |
| Copy                                    | `copy(ids)` with the selected rows' ids                                                                                    |
| Double-click or Return                  | the app's command handler gets `pick:<video id>`, as the current list sends it                                             |

A saved view is `view_json()` and `apply_view(v)`: the columns, the sort and the filter.
