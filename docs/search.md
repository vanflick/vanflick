# Search pages

A YouTube search gives about 20 videos per page. Scrolling near the end of the window's list loads the next page and adds it under the others; the command line and the control socket page with a cursor. This page says how a page is fetched, why, and what it costs.

## How a page is fetched

`crates/player/src/ytsearch.rs` sends one request per page to YouTube's own search API (`youtubei/v1/search`, the one its web page uses), with the system's curl as a short-lived process. The first page is asked for with the query alone; every later page with the continuation token the page before it returned, so no page is fetched twice. Until 2026-12-26 the first page also carried the "videos only" filter (the one yt-dlp's `ytsearch` sends), which leaves out Shorts; now Shorts are results too, listed where YouTube's Shorts shelf stands, and channels, playlists and "People also watched" shelves are skipped. The answer, about 400 KB of JSON, is read as it arrives into the fields a row uses (docs/table.md: id, title, channel, @handle, verified, length, exact views or people watching, age, snippet, badges, chapters, an upcoming start, the next token); the rest is skipped while parsing and never held.

Nothing routes around a refusal: when YouTube answers with an HTTP error (a rate limit or a bot check), the search fails with that error and is not retried or sent through yt-dlp instead. yt-dlp's own search is used only when the answer arrives but is not a search page (YouTube changed its format), and then gives one page without paging.

In the window, while the results are in YouTube's order (docs/table.md), a page is asked for when the user scrolls to within five rows of the end, and once, without scrolling, only when the window already shows the whole list. A page that adds no new video (YouTube repeating itself) ends the paging, so the app never keeps asking.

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
