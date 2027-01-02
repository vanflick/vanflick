# Search pages

A YouTube search gives about 20 videos per page. Scrolling near the end of the window's list loads the next page and adds it under the others; the command line and the control socket page with a cursor. This page says how a page is fetched, why, and what it costs.

## How a page is fetched

`crates/player/src/ytsearch.rs` sends one request per page to YouTube's own search API (`youtubei/v1/search`, the one its web page uses), with the system's curl as a short-lived process. The first page is asked for with the query alone; every later page with the continuation token the page before it returned, so no page is fetched twice. Until 2026-12-26 the first page also carried the "videos only" filter (the one yt-dlp's `ytsearch` sends), which leaves out Shorts; now Shorts are results too, listed where YouTube's Shorts shelf stands, and channels, playlists and "People also watched" shelves are skipped. The answer, about 400 KB of JSON, is read as it arrives into the fields a row uses (docs/table.md: id, title, channel, @handle, verified, length, exact views or people watching, age, snippet, badges, chapters, an upcoming start, the next token); the rest is skipped while parsing and never held.

Nothing routes around a refusal: when YouTube answers with an HTTP error (a rate limit or a bot check), the search fails with that error and is not retried or sent through yt-dlp instead. yt-dlp's own search is used only when the answer arrives but is not a search page (YouTube changed its format), and then gives one page without paging.

In the window, while the results are in YouTube's order (docs/table.md), a page is asked for when the user scrolls to within five rows of the end, and once, without scrolling, only when the window already shows the whole list. A page that adds no new video (YouTube repeating itself) ends the paging, so the app never keeps asking.

## A video's link or ID

A video's link in the search box lists that video instead of searching for the text. `crates/player/src/link.rs` is the one parser for links: the search (`typed`), `play` and the link copied before a click in the Dock (`canonical`) all use it.

| In the box, or `search <query>`                                                                                                          | What happens                                                                                                                                                          | Requests               |
| ---------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- |
| A video's link: `watch` (parameters in any order), `youtu.be`, `shorts`, `live`, `embed`, on `www.`, `m.` or `music.`, with or without `https://` | That video as the only row, selected, with its details. Return or a double-click plays it, from the link's start time (`t=1500`, `t=1500s`, `t=25m`, `t=1h2m3s`, `start=`). | 1                      |
| A bare ID (11 characters)                                                                                                                | The video with that ID first and selected, the search's results under it. When no video has the ID, the results alone.                                                 | 2                      |
| A plain word of 11 letters (`programming`)                                                                                               | A search, as for any words.                                                                                                                                           | 1                      |
| A link to a playlist, a channel or another page, or with a cut-off ID                                                                    | The window says what is not supported; the list stays.                                                                                                                | 0                      |
| The link of a private or removed video                                                                                                   | The window says so in YouTube's words; the list stays.                                                                                                                | 1                      |

- **The request is not an extra one.** It is the details request every listed row gets (docs/table.md), made before the row is listed, so the row needs none of its own. It is asked signed out: a private video of your own counts as private.
- **Plain words are not looked up.** Letters in one case, or with a capital first, hyphens allowed: about one ID in 4,600 looks like that, and its link still works. Anything else with 11 of an ID's characters (`windows2000`, `GoodMorning`) costs the one small request.
- **On top, whatever the sort and the filter.** The video asked for stays the first row, also where an earlier filter would hide it, until the sort or the filter is changed for this list.
- **A video YouTube objects to** (not in this country, an age check) is listed, and the line under the table gives YouTube's reason. That reason is read from the answer to the signed-out request and can be missing; then it shows when the video is played.
- **A bot check or rate limit** ends it: the search is not sent instead.

## Why a title may not find its video

YouTube shows some videos with a translated title. Checked signed out on 2027-01-01 with one such video: neither several words of the translated title nor all of it, nor most of the original title, brought it up on the pages looked at. YouTube's own results page for the same words left it out as well, and none of the results this app leaves out (playlists, channels) was a video. A phrase in quotation marks, from either title, did bring it up, listed under its original title. So it is YouTube's choice of results, not a lost row: put a phrase of the title in quotation marks, or paste the link.

## The candidates, measured

One search for `mahler` on 2026-12-08, an Apple M3 Max on macOS 26, with the app's own copy of yt-dlp (the nightly build of 7 December 2026). Footprint is the peak physical footprint of the process that fetches (`/usr/bin/time -l`).

| Way to get page n                                       | Requests for page n | Requests for pages 1 to 3 | Time                                                           | Peak footprint |
| ------------------------------------------------------- | ------------------- | ------------------------- | -------------------------------------------------------------- | -------------- |
| Run yt-dlp again with a larger `ytsearch` (20 n)        | n + 1               | 9                         | 1.60 s for page 1, 2.43 s for `ytsearch60`; about 6 s for 1–3  | 72–73 MB       |
| yt-dlp with `--playlist-items` for the page only        | n + 1               | 9                         | as above: it still fetches every page before the one asked for | 72 MB          |
| **YouTube's search API with the continuation (chosen)** | **1**               | **3**                     | **0.31–0.52 s per page**                                       | **4.4 MB**     |

yt-dlp first downloads YouTube's home page for its client config (0.33 s), then one API page per 20 videos (0.49–0.61 s each), after about 0.6 s of starting Python, and it cannot continue a search it ran before: page n costs a new process and every page up to n again. The continuation keeps page n at one request of 40–70 KB (compressed) however deep the list is; the first 3 pages held 60 different videos.

## Memory

The list is capped at 500 videos (25 pages). Paging stops there with a note under the list ("a narrower search finds others"); a new search starts again at one page. Only the rows on screen have views (docs/table.md, "The view"); a page adds its rows' fields, a few KB.

The installed app (release build), searched from its window and scrolled, app process footprint from `status`:

| Moment                     | Footprint | Peak so far |
| -------------------------- | --------- | ----------- |
| Idle, window open, no list | 25.3 MB   | 25.8 MB     |
| Page 1 (20 videos)         | 28.9 MB   | 28.9 MB     |
| 5 pages (100 videos)       | 30.0 MB   | 37.5 MB     |
| 8 pages (160 videos)       | 31.6 MB   | 37.5 MB     |
| Idle again, 160 listed     | 29.2 MB   | 37.5 MB     |

A debug build, fed saved answers instead of YouTube, paged to the cap: 29.3 MB with 40 videos, 34.1 MB with 500, and then refused to load more.
