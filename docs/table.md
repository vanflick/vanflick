# The search results table: data side

The window's list of videos is becoming a table you can sort, filter and copy like a spreadsheet. This page describes the data behind it: the rows, the filter language, sorting, and the interface the table view uses. The view itself comes later.

## Rows

A row is one video, found by its video id: picking, appending and updating always go by id, never by row number (`crates/player/src/table.rs`). The list keeps YouTube's order (the `rank` field), holds at most 500 videos, and drops a video that is already listed.

`rows::FIELDS` (`crates/player/src/rows.rs`) is the row schema, written once. The JSON of a row, the `rows` and `search` answers in the control protocol and `docs/schema.json`, the filter's field names and units, sorting, cell text and copied text all come from it. `vanflick table` prints every field with its kind and source (`fields`).

A field gets its value from one of these sources:

- **search:** YouTube's search page, known as soon as the row is listed. Besides title, channel, length and views, the page also gives the exact view count (a Short's is rounded, "7.5K"), people watching a live stream, the age text ("3 days ago"), the description snippet, the badges (New, 4K, CC, LIVE), the verified badge, the channel's @handle, chapters, and an upcoming stream's start. Shorts are results too: search no longer asks YouTube for videos only, and a Shorts shelf's Shorts are listed where the shelf stands. Channels, playlists and "People also watched" shelves are left out.
- **details:** InnerTube `player`, WEB client. Gives the publish date and time to the second, likes, category, live start and end, whether it is a Short, tags, the original title and the full description. Fetched for every loaded row.
- **social:** InnerTube `next`. Gives the comment count and the channel's subscribers, both rounded as YouTube shows them. Fetched only while a column, the filter or the sort uses them. A channel's subscribers are kept per channel, so other videos of that channel need no request for them.
- **streams:** InnerTube `player`, IOS client, metadata only. Gives the caption languages and the highest resolution, frame rate and the codecs. Fetched only while used.
- **computed:** views per day and likes per 100 views.

The title column shows the original title once the details are fetched, and the title as listed (which YouTube may have translated) until then. The listed title, when it differs, is the optional column `title_search`.

A value that is not known yet is left out of a row's JSON and shows as an empty cell.

## Fetching the details

`crates/player/src/enrich.rs` fetches the details through the system's curl, routed like every other network child (docs/network.md), and never through yt-dlp. Each request asks only for the fields it reads (an `X-Goog-FieldMask` header): the `player` answer is about 1.4 KB instead of about 13 KB. The IOS `player` mask asks for no stream address.

- **When:** by itself, as soon as rows are listed: first the rows on screen (the view reports them with `set_visible`, or `table --visible`), then every loaded row. The shown rows come first, in their order, then the filtered-out ones (whose unknown values may decide whether they match). Details first, then what is fetched only while used.
- **How fast:** one request at a time, about 500 an hour for the three requests together. That is a burst of up to 30 (a screenful), then one every 7.2 s, and never two within a second. The lane is shared with search pages.
- **During playback:** it keeps going, at Darwin's background priority (low CPU, disk and network priority). Anything that needs yt-dlp waits until no video plays.
- **Threads:** there is no worker thread at start. One starts when there is something to fetch and ends when nothing is left, so an idle app has none. It has its own stop flag, not the one-slot flag of the extractor's jobs.
- **Refusals:** an HTTP 429 or 403, or a bot check ("confirm you're not a bot", Google's "sorry" page) stops all fetching. The fetcher says why in `enrich`, in the window's footer ("Details stopped: …") and in app.log, and stays stopped until `enrich start`. It never retries around a refusal and never switches to another client to get past it. Three failed requests in a row (the network, an unreadable answer) stop it the same way. A video YouTube has nothing for (removed, private, members only, behind an age gate) is skipped for the session; it does not stop the rest.
- **Refresh:** views and likes are fetched again when the details are more than a day old.
- **Plays:** the answer yt-dlp already gives for a played video (its JSON) fills that video's details, exact comment and subscriber counts, captions and formats, in its row and in the cache, at no request of its own.

`enrich status` gives the progress: state, the current request, what is still pending per source, what was done this session, requests in the last hour, and seconds until the budget allows the next. The socket has no push, so clients poll it.

Checked against YouTube on 2026-12-26 with a debug build, 9 requests spaced 4.5 s apart. The three masked requests filled published, likes, comments, subscribers, captions, resolution, frame rate and codecs for the first three results of a search.

## The cache

Details stay on this Mac for 30 days in `table-cache.sqlite` in the app's data folder, so a video seen again costs no request. Rows are filled from it as soon as they are listed. It holds video ids, their fetched fields, and channel ids with their subscribers; search words are never stored. `vanflick cache clear` (or the app menu's Clear Table Cache) removes the file.

It uses macOS's own SQLite (`/usr/lib/libsqlite3.dylib`, which AppKit has loaded already) with a 256 KB page cache, and the connection is closed when no fetching runs. A compact file of our own was measured against it (docs/memory.md): SQLite held about 0.35 MB whatever the cache's size, while an index of offsets grew with it (2.5 MB at 20,000 videos).

The table's state stays out of `state.json`: `Prefs::save` writes only the playback options and drops every other key.

## Saved views

A saved view is the columns (with widths), the sort and the filter under a name.

- `vanflick view save <name>` saves the window's into `views/<name>.json` in the app's data folder.
- `view load <name>` applies one. It looks in the data folder first, then the settings folder's `views.d/`.
- `view list` gives both folders' views with their source.
- `view delete <name>` removes one from the data folder.
- `vanflick view export <name>` copies a view into the settings folder as `views.d/<name>.toml`. That file can be committed and shared like bookmarks, and the export is committed when the folder is a git repository.

## YouTube's own filters

The search button beside the filter bar (`search <query> --youtube-filter`) sends YouTube the limits of the table's filter and sort that its own search understands:

- upload date within the last hour, day, week, month or year;
- length under 4 minutes, 4 to 20 minutes, or over 20 minutes;
- live, HD, 4K, and subtitles for `badge:cc` (not for `has:captions`, which also matches automatic captions that YouTube's filter leaves out);
- newest first or most viewed first.

YouTube's groups are coarser, so the local filter still applies to what comes back. The answer's `youtube_filter` gives what was sent, in words, and the terms only the local filter can apply: OR groups, NOT terms, views, likes. On 2026-12-26 YouTube took `length>20m published:1year` as "over 20 minutes, uploaded this year", and all 20 results fitted it.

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
| `enrich` | `vanflick enrich [start\|stop\|status]` | The fetcher's progress; start (also after a refusal), stop. |
| `cache` | `vanflick cache [status\|clear]` | The cache's size; clear it. |
| `view` | `vanflick view save\|load\|delete <name>`, `view list`, `view export <name>` | Saved views. |
| `search` | `vanflick search <query> --youtube-filter` | A search with YouTube's own limits taken from the filter. |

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

A saved view is `view_json()` and `apply_view(v)`: the columns, the sort and the filter. The fetcher's state for a progress line is `enrich status`. The view should poll it about once a second while it is running, and show `stopped.reason` when the fetcher stops.
