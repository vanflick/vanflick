# The table

The window lists search results, New Videos, Watched and, with sign-in on, History and Watch Later as a table you can sort, filter and copy like a spreadsheet. This page describes the window's table first, then the data behind it: the rows, how their details are fetched, the filter language, sorting, the control protocol, and the interface between the two.

## In the window

- **Columns:** at first those of the kind of list (below). Right-click a header (or use the Table menu) to show any other field, hide one, or go back to the default columns; drag a header to move its column, drag its edge to resize it.
- **Sorting:** click a header. The first click sorts in the column's usual direction (most, newest or longest first; text from A), the second the other way, the third goes back to YouTube's order. Shift or Command and a click adds the column as one more key; small numbers after the titles say which key decides first.
- **Rows never move by themselves.** When details arrive or a page is added, "3 rows out of order · Re-sort" appears under the table; the button (⌘R) puts them in place.
- **Filter bar:** one line (⌥⌘F), applied while you type (see "Filter" below). A mistake is marked where it is, and the last filter that made sense stays. A header's menu writes terms for its column into the bar, in place of that column's earlier ones. Return or ↓ goes on to the rows.
- **Search YouTube with These Limits** (search results only) searches again and sends YouTube what it understands of the filter and the sort. The line under the bar then says what YouTube was asked for and what is applied here only.
- **More results:** in YouTube's order, scrolling to the end loads the next page. While the table is sorted or filtered it does not, and "Load 20 More" and "Load up to 100 More" are there instead (also after a page that failed). A list holds 500 videos, and the window says so when it is full. The other lists have no further pages, so they have no load buttons; when one reached the number it was asked for, the window says "The first 20 are listed".
- **Rows:** click, Shift-click, Command-click and ⌘A select whole rows. ⌘C copies them with a header line, as cells for Excel or Numbers. Return or a double-click plays the row's video in a window of its own; the results stay as they are ([windows.md](windows.md)).
- **Right-click a row** to play it, to play it from the beginning, to open it in Chrome ([open-in-chrome.md](open-in-chrome.md)), to copy it, or to take it out of the watched list.
- **The playing row** has a triangle (▶) in its first column, in whichever list has the video.
- **Views:** the button beside the filter bar (or the Table menu) saves the columns, the sort and the filter under a name, loads one, or deletes one.
- **Cells without a value:** `…` is still loading, `?` is not known (the fetching stopped, this request failed, or the answer does not say it, as with the language), `—` is not available (YouTube gives no such value, such as hidden likes).
- **Under the table:** how many rows match among the loaded results, how many details are still to come, and why the fetching stopped if it did, with a button to start it again.

## The lists

They are one table, with the same sorting, filter bar, header menus, copying, saved views, detail fetching, footer, keyboard and VoiceOver text. What differs:

| List           | "YouTube's order"               | Columns at first                                             |
| -------------- | ------------------------------- | ------------------------------------------------------------ |
| Search results | YouTube's ranking               | #, Title, Channel, Length, Language, Views, Published, Likes |
| New Videos     | newest first, over all channels | Title, Channel, Published, Length, Language, Views, Likes    |
| Watched        | last watched first              | Title, Channel, Length, Stopped at, % Watched, Last watched, Language |
| History        | last watched first              | #, Title, Channel, Length, Language, Published, Views        |
| Watch Later    | the playlist's order            | #, Title, Channel, Length, Language, Published, Views        |

- **Each kind keeps its own columns, sort and filter,** and comes back with them. A saved view can be loaded into any list.
- **What could not be loaded is said.** When some channels fail, the rows of the others are listed and the line under the table says "2 of 5 channels could not be loaded". When all fail, the last good list stays or comes back, and the window says "New videos could not be loaded", why, and when it asks again ([feed.md](feed.md)). "No new videos" means that every channel was read and has none; `feed` gives each channel's own error. History and Watch Later say an expired sign-in the same way: yt-dlp only warns of it and then lists nothing.
- **A video is listed once.** One that the history has twice stands where it was watched last.
- **Only a search is sent to YouTube.** "Search YouTube with These Limits" takes the search's own filter and sort, also from the command line while another list is shown: a filter typed for the history stays on this Mac.
- **Opening a row** plays the video with that row's id, whatever is listed by the time it starts, from where it was stopped the last time ([watched.md](watched.md)).
- **Watched** is VanFlick's own list. Nothing is asked of YouTube for its rows: their details come from the cache only.

**The account and the details.** yt-dlp lists History and Watch Later with the sign-in cookie; the cookie goes nowhere else. Their rows' details are asked for as any other list's: signed out, from the video id alone, within the same budget, stopped by the same refusal. Private videos therefore show "not available". The details are cached for all four lists alike, keyed by video id, because an entry does not say which list it came from: the cache has no column for it, and a video found by a search leaves the same entry. When sign-in is on, what yt-dlp says about a played video goes into its row but not into the cache, since a signed-in answer can describe a private video. The log does not name the video at which fetching stopped.

## The layout is remembered

After quitting and opening the app again, each kind of list has its last columns with their order and widths, its last sort and its last filter. Nothing needs to be saved for that; a saved view is for switching between layouts.

- **A filter from before never hides rows silently.** While a filter that was there before the list (from the last time, or from an earlier search) hides rows of it, a line under the filter bar says "Your earlier filter is still on and hides 14 of 20 loaded results", with a Clear Filter button. Typing another filter ends it.
- **Reset Table Layout** (Table menu, or `vanflick table --reset`) goes back to the default columns and widths, YouTube's order and no filter, for the kind of list that is shown. Saved views stay.
- **Where:** `layout.json` in the app's data folder (`crates/player/src/layout.rs`), not `state.json`, whose writer keeps only the playback options and drops every other key, and never the settings folder. It holds field names, widths, the sort and the filter bar's text. Search words are never written.
- **When:** about a second after a change, once for many changes in a row (dragging a column's edge, typing), and when the app quits. A thread does it and ends; there is no timer, and nothing is written when the layout is the one the file has.
- **A file that cannot be read,** or that another version wrote, is left out: the table starts with the default layout (when only one list's part makes no sense, only that list does), app.log says why, and no error window appears.

## Rows

A row is one video, found by its video id: picking, appending and updating always go by id, never by row number (`crates/player/src/table.rs`). The list keeps YouTube's order (the `rank` field), holds at most 500 videos, and drops a video that is already listed.

`rows::FIELDS` (`crates/player/src/rows.rs`) is the row schema, written once. The JSON of a row, the `rows` and `search` answers in the control protocol and `docs/schema.json`, the filter's field names and units, sorting, cell text and copied text all come from it. `vanflick table` prints every field with its kind and source (`fields`).

A field gets its value from one of these sources:

- **search:** YouTube's search page, known as soon as the row is listed. Besides title, channel, length and views, the page also gives the exact view count (a Short's is rounded, "7.5K"), people watching a live stream, the age text ("3 days ago"), the description snippet, the badges (New, 4K, CC, LIVE), the verified badge, the channel's @handle, chapters, and an upcoming stream's start. Shorts are results too: search no longer asks YouTube for videos only, and a Shorts shelf's Shorts are listed where the shelf stands. A Shorts shelf gives a Short's title, rounded views and age only, never its channel or length. Channels, playlists and "People also watched" shelves are left out.
- **details:** InnerTube `player`, WEB client. Gives the publish date and time to the second, likes, category, live start and end, whether it is a Short, tags, the original title and the full description, and the channel's name, id and @handle for a row whose list did not give them (a Short). A name the list gave stays, since it can name several collaborating channels. Fetched for every loaded row.
- **social:** InnerTube `next`. Gives the comment count and the channel's subscribers, both rounded as YouTube shows them. Fetched only while a column, the filter or the sort uses them. A channel's subscribers are kept per channel, so other videos of that channel need no request for them. The same answer says whether the channel is verified, which is fetched only for rows whose list does not say (Shorts, the feed) and only while the verified field is used.
- **streams:** InnerTube `player`, IOS client, metadata only. Gives the caption languages, the highest resolution, frame rate and the codecs, and the language of the sound with the number of dubs (see "Language" below). Fetched only while used, which the language column, shown at first, is.
- **computed:** views per day and likes per 100 views.
- **watched:** the watched list on this Mac, for every kind of list. A video that was never watched here has empty cells.

The title column shows the original title once the details are fetched, and the title as listed (which YouTube may have translated) until then. The listed title, when it differs, is the optional column `title_search`.

A value that is not known yet is left out of a row's JSON. `rows --cells` gives the cells' texts and, in `states`, why each shows what it shows: known, loading, unknown or unavailable.

## Language

The Language column is the language of the video's original sound. `language` holds a code (`en-US`, `ja`), which JSON gives; a cell, a copy and the sort use its name in the system's language. `language_source` says how it is known, and the cell's tooltip and VoiceOver's help text say it in words:

| `language_source`    | When                                                                                                       | Certainty                                                                                               |
| -------------------- | ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `original track`     | The sound comes in several languages and YouTube marks one as the original (track id `en-US.4`, a dub's is `ja.10`) | Known                                                                                                   |
| `automatic captions` | One sound track, which carries no language, and automatic captions in exactly one language                 | Inferred: they follow what YouTube hears, which can be wrong, above all for music                       |
| (none)               | Anything else: music without captions, only uploaded captions, dubs with no original marked                | Not known (`?`, `language:unknown`). The title, the channel and the country are never used for a guess. |

A dubbed video has automatic captions in the language of every dub, so for those only the mark counts. Uploaded captions are often translations and say nothing. The optional column `dubs` counts the other languages the sound comes in.

**What it costs.** Seen in real answers on 2026-12-27: the WEB `player` answer that every row gets has neither formats nor captions, so the language needs the IOS one, a second small request per row while the column, the filter or the sort uses it. Hide the column to go without. The rows on screen get their details first, then their language, then the other rows the same way. The two added mask fields (`audioTrack.id`, `audioTrack.displayName`) add nothing to the answer of a video with one sound track (about 0.35 KB compressed) and about 0.5 KB to one with 20 dubs (0.45 to 0.95 KB). A language does not change, so it is never refreshed within the cache's 30 days. Streams cached by a version that did not ask for it are fetched once more (`language_asked` in the cached entry), within the same budget, whatever the answer says. A played video's language comes from yt-dlp's answer, at no request. With 500 synthetic rows filled, the app's footprint was 25.6 MB instead of 25.1 MB, and scrolling took 6.5 ms of CPU per frame instead of 6.3 (`table-scroll.ts`, one run each, on an M1 Mac mini with 16 GB).

## Fetching the details

`crates/player/src/enrich.rs` fetches the details through the system's curl, routed like every other network child (docs/network.md), and never through yt-dlp. Each request asks only for the fields it reads (an `X-Goog-FieldMask` header): the `player` answer is about 1.4 KB instead of about 13 KB. The IOS `player` mask asks for no stream address.

- **When:** by itself, as soon as rows are listed: first the rows on screen (the window reports them as it scrolls), then every loaded row. The shown rows come first, in their order, then the filtered-out ones (whose unknown values may decide whether they match). Details first, then what is fetched only while used.
- **How fast:** one request at a time, about 500 an hour for the three requests together. That is a burst of up to 30 (a screenful), then one every 7.2 s, and never two within a second. The lane is shared with search pages.
- **During playback:** it keeps going, at Darwin's background priority (low CPU, disk and network priority). Anything that needs yt-dlp waits until no video plays.
- **Threads:** there is no worker thread at start. One starts when there is something to fetch and ends when nothing is left, so an idle app has none. It has its own stop flag, not the one-slot flag of the extractor's jobs.
- **Refusals:** an HTTP 429 or 403, or a bot check ("confirm you're not a bot", Google's "sorry" page) stops all fetching. The fetcher says why in `enrich`, in the window's footer ("Details stopped: …") and in app.log, and stays stopped until `enrich start` or the window's button. It never retries around a refusal and never switches to another client to get past it. Three failed requests in a row (the network, an unreadable answer) stop it the same way. A video YouTube has nothing for (removed, private, members only, behind an age gate) is skipped for the session; it does not stop the rest.
- **Refresh:** views and likes are fetched again when the details are more than a day old. Details cached by a version that did not keep the channel are fetched once more for a row that has none (`channel_asked` in the cached entry); a video YouTube names no channel for is not asked again.
- **Plays:** the answer yt-dlp already gives for a played video (its JSON) fills that video's details, exact comment and subscriber counts, captions and formats, in its row and in the cache, at no request of its own.

`enrich status` gives the progress: state, the current request, what is still pending per source, what was done this session, requests in the last hour, and seconds until the budget allows the next. The socket has no push, so clients poll it; the window gets each change as it happens and has no timer.

Checked against YouTube on 2026-12-26 with a debug build, 9 requests spaced 4.5 s apart. The three masked requests filled published, likes, comments, subscribers, captions, resolution, frame rate and codecs for the first three results of a search.

## The cache

Details stay on this Mac for 30 days in `table-cache.sqlite` in the app's data folder, so a video seen again costs no request. Rows are filled from it as soon as they are listed. It holds video ids, their fetched fields, and channel ids with their subscribers; search words are never stored. `vanflick cache clear` (or the app menu's Clear Table Cache) removes the file.

It uses macOS's own SQLite (`/usr/lib/libsqlite3.dylib`, which AppKit has loaded already) with a 256 KB page cache, and the connection is closed when no fetching runs. A compact file of our own was measured against it (docs/memory.md): SQLite held about 0.35 MB whatever the cache's size, while an index of offsets grew with it (2.5 MB at 20,000 videos).

## Saved views

A saved view is the columns (with widths), the sort and the filter under a name.

- `vanflick view save <name>` saves the window's into `views/<name>.json` in the app's data folder.
- `view load <name>` applies one. It looks in the data folder first, then the settings folder's `views.d/`.
- `view list` gives both folders' views with their source.
- `view delete <name>` removes one from the data folder.
- `vanflick view export <name>` copies a view into the settings folder as `views.d/<name>.toml`. That file can be committed and shared like bookmarks, and the export is committed when the folder is a git repository.

## YouTube's own filters

The search button beside the filter bar (`search <query> --youtube-filter`) sends YouTube the limits of the search's filter and sort that its own search understands:

- upload date within the last hour, day, week, month or year;
- length under 4 minutes, 4 to 20 minutes, or over 20 minutes;
- live, HD, 4K, and subtitles for `badge:cc` (not for `has:captions`, which also matches automatic captions that YouTube's filter leaves out);
- newest first or most viewed first.

YouTube's groups are coarser, so the local filter still applies to what comes back. The answer's `youtube_filter` gives what was sent, in words, and what is applied here only: plain words, OR groups, NOT terms, views, likes, and any other sort. On 2026-12-26 YouTube took `length>20m published:1year` as "over 20 minutes, uploaded this year", and all 20 results fitted it.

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
| `language:ja`, `language:japanese`          | a code or a name; `en` is every English, `en-us` only that    |
| `likes:unknown`                             | rows whose value is not known yet                             |

A plain word searches the titles (the original and the listed one) and the channel's name. While a Short's channel is not known, a word its titles lack leaves it unknown rather than not a match. A word with a colon that is not a field (`re:zero`) is an error; put it in quotes to search for the text.

**Unknown values.** A row whose value is not known yet is never counted as a match, not even under `!`. Every row is a match, not a match, or unknown, and the summary counts them: "12 match among 160 loaded results · 30 not known yet".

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

While the table is sorted or filtered, scrolling to the end no longer loads the next page: the new rows would land out of order. The window's "Load 20 More" and "Load up to 100 More" buttons send `search` with `more` and `limit` 20 or 100.

## Control protocol and command line

| Method  | Command line                                                                                                           | What it does                                                                                                                                                                        |
| ------- | ---------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `table` | `vanflick table [--sort views,-published] [--filter '…'] [--columns title,views:90,likes] [--resort] [--reset] [--visible 0-24] [--select id,id]` | Sets up the table: the shown columns (with widths; `default` for the usual ones), the sort, the filter and the selected rows. Every value is checked before anything changes. Prints the table's state, its summary, what the window says (`window`) and every field. |
| `rows`  | `vanflick rows [--offset n] [--limit n] [--fields a,b] [--cells]`                                                      | The rows in the shown order, as JSON values or as the text each cell shows.                                                                                                         |
| `copy`  | `vanflick copy --ids a,b \| --selected \| --all`                                                                                     | Rows as tab-separated text with a header line, which Excel and Numbers paste as cells.                                                                                              |
| `enrich` | `vanflick enrich [start\|stop\|status]` | The fetcher's progress; start (also after a refusal), stop. |
| `cache` | `vanflick cache [status\|clear]` | The cache's size; clear it. |
| `watched` | `vanflick watched [--show]`, `watched remove <id>…`, `watched clear` | The watched list ([watched.md](watched.md)). |
| `view` | `vanflick view save\|load\|delete <name>`, `view list`, `view export <name>` | Saved views. |
| `search` | `vanflick search <link or ID>` | Lists that video, on top and selected ([docs/search.md](search.md)). |
| `search` | `vanflick search <query> --youtube-filter` | A search with YouTube's own limits taken from the filter. |

MCP has the same tools, since the MCP adapter generates its tools from the protocol's schema.

The window and these methods work on the same table, so a change from either shows in both: a filter set from the command line appears in the filter bar, and a column dragged in the window is in `vanflick table`.

| In the window                               | From the command line, the socket or MCP                     |
| ------------------------------------------- | ------------------------------------------------------------ |
| A click on a header                         | `table --sort`                                               |
| The filter bar and the headers' terms       | `table --filter`                                             |
| Columns shown, hidden, moved, resized       | `table --columns`                                            |
| Re-sort                                     | `table --resort`                                             |
| Clear Filter                                | `table --filter ''`                                          |
| Reset Table Layout                          | `table --reset`                                              |
| Selected rows, ⌘C                           | `table --select`, `copy --selected`                          |
| Return or a double-click                    | `play` with the row's `url`                                  |
| Search YouTube with These Limits            | `search <query> --youtube-filter --show`                     |
| Load 20 More, Load up to 100 More           | `search --more --limit 20`, `--limit 100`                    |
| Views                                       | `view save`, `load`, `list`, `delete`                        |
| Fetch Details Again                         | `enrich start`                                               |
| Clear Table Cache (the app's menu)          | `cache clear`                                                |

## The view

`crates/player/src/grid.m` is the table control and `library.m` the window's content around it. The control is AppKit's view-based `NSTableView` with no cell views: each `NSTableRowView` draws its row's cells with Core Text. That was the lightest of the designs measured (docs/memory.md), and it keeps AppKit's header, column moves, selection, keyboard and scrolling.

- **It holds no rows.** It keeps the shown order as row indexes (4 bytes each) and asks for a cell's text when it draws that cell (`crates/player/src/tableview.rs`). An index names the same video for as long as the list is the same, so opening, copying and selecting go by video id even when the order changed a moment ago.
- **When a value arrives, only its cell is redrawn** (`Table::update_cells` says which cells look different). A sort or a filter gives the row views on screen their new rows instead of reloading the table.
- **Locks:** the table has a lock of its own, taken after the controller's and held for moments. The main thread takes only that one: the controller's can be held for seconds while a video starts.
- **Accessibility:** AppKit's own rows for such a table have cells without text, so the table gives its own elements, one per row and per cell with no view behind them, made when a client such as VoiceOver asks. A cell's label is its column and its value is its text, or "loading", "not known" or "not available"; the playing row's first cell begins with "playing, ". Pressing a row opens it.
- **Closing the window keeps the table:** releasing it gave nothing back when measured, and building it again cost more.

The control takes its rows, columns and actions through one small set of functions (`vf_source` in `grid.h`).

`packages/measure/src/table-gui.ts` tests all of this in the running app with real clicks and keys on synthetic answers; `table-lists.ts` tests New Videos, History and Watch Later with a made-up account; `table-failures.ts` tests what the window says when they cannot be loaded; `table-layout.ts` quits the app and opens it again to test the remembered layout; `table-links.ts` tests a video's link or ID in the search box; `table-shorts.ts` tests that Shorts get their channel, from their details and from an older cache; `table-scroll.ts` measures scrolling.
