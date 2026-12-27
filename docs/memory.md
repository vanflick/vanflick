# Memory

Memory decides every choice in VanFlick: the resident memory of the app while it waits and while it plays, and its peak. Disk and binary size come second. This page says how it is measured and what the latest measurement found.

## Method

`packages/measure` (`bun packages/measure/src/measure.ts --bin target/release/vanflick --url <url> --codec <codec>`):

- **What counts:** the physical footprint (the kernel counter `footprint` and Activity Monitor report) of the app's whole process tree, read once a second. The tree is the app, its descendants (the extractor while it resolves), the processes macOS holds the app responsible for, and the media helpers that appear after the measurement starts and belong to the same responsible process. The last group matters because macOS does the hardware decoding in `VTDecoderXPCService`, a separate system process, which for a command-line app belongs to the terminal that started it rather than to the app. Leaving it out would understate the cost by 100 to 170 MB.
- **Phases:** idle for 60 s after the app starts, before any video (the window is not created yet); startup, sampled every 100 ms from `play` until the first frame is on the layer; a 30 s warm-up; a 300 s window; then `stop` and idle for 60 s again. Each phase reports its median, p95 and maximum. The app's own lifetime peak is read at the end.
- **Conditions:** the app runs on its own socket with an empty settings folder (built-in defaults), muted at the source (the audio pipeline keeps running), with an 862×485-point window on the built-in display. Status, including whether the window is on screen, is read every 10 s. A run whose window was covered at any check is kept, marked `occluded` and repeated once, and it is left out of the medians, because macOS stops drawing covered windows, which lowers their cost. The machine stays awake (`caffeinate`) and runs one measurement at a time.
- **Workload:** Big Buck Bunny 60fps 4K (`aqz-KE-bpKQ`, Blender Foundation, 635 s) at 1080p60 in each codec: VP9 (format 303), H.264 (299) and AV1 (399), each with Opus audio (251).

## Results, 2026-12-06

One Apple M3 Max on macOS 26.7.3, on AC power, with other apps running. Three valid runs per codec, in rotated order. Values are physical footprint in MB, median · p95 over all one-second samples of the phase, pooled across the runs. Per-run numbers are in [memory-2026-12-06.json](memory-2026-12-06.json).

|                                                          | VP9               | H.264             | AV1               |
| -------------------------------------------------------- | ----------------- | ----------------- | ----------------- |
| Idle, app started, no video                              | **15.3** · 15.5   | **15.2** · 15.2   | **15.2** · 15.5   |
| Playing 1080p60, whole tree                              | **146.6** · 151.1 | **162.1** · 169.7 | **214.1** · 218.3 |
| of which the app process                                 | 42.5              | 46.2              | 41.5              |
| of which the decoder service                             | 105.2             | 115.7             | 172.3             |
| Peak while playing (largest sample)                      | 153.0             | 170.7             | 221.1             |
| Idle after `stop`                                        | 43.4 · 45.7       | 48.8 · 50.3       | 44.6 · 46.6       |
| Peak during startup, extractor included (median of runs) | 360.6             | 364.6             | 364.7             |
| App process lifetime peak (largest run)                  | 49.3              | 55.1              | 50.0              |
| Extractor (yt-dlp) peak, its own process                 | 114.2             | 113.6             | 113.4             |
| Extractor time                                           | 2.2 s             | 2.3 s             | 2.3 s             |
| Time to first frame                                      | 2.75 s            | 2.63 s            | 2.92 s            |
| Dropped frames per run (of about 19,800 shown)           | 349, 361, 16      | 8, 6, 3           | 18, 4, 13         |

Every run decoded with `vtdechw0` (VideoToolbox, hardware) and copied no frame (`copied 0`: the decoder's own IOSurface buffers went to the display layer).

## What this shows

- **VP9 needs the least memory, then H.264; AV1 costs about 70 MB more**, all of it in the decoder service. That is why the default codec order is VP9, H.264, AV1 (`player.codecs`), even on Macs that decode AV1 in hardware.
- **The app itself stays near 45 MB while playing.** The rest is Apple's decoder service, which any player using the hardware decoder pays.
- **Idle is 15 MB** before the first video. After `stop` the app kept about 30 MB more than at start (GStreamer's loaded plugins and the window); since the player process (above) it returns to its idle footprint.
- **The startup peak is the extractor.** For about 2 s, yt-dlp and the Deno runtime it starts for YouTube's challenges add about 220 to 270 MB on top of the app, before the stream starts. They exit before playback, so they never overlap the playing peak. Resolving the next video while one plays would stack them on top of it; the app never does that today.

## Giving memory back after stop, 2026-12-06 (M1)

Until now a stopped video left the app at 43 to 49 MB (above): GStreamer keeps the plugins it loaded, their types and caches for the life of a process, and the memory a video leaves behind is too fragmented for malloc to return. Releasing the pipeline, the decoder and the layer in place was tried first and measured on the M1 below: 33.1 MB after stop before, 32.3 MB after, with 23 MB of small-allocation pages holding 9 MB of live data. So playback now runs in a player process (the same binary) that the app starts for a video and that exits when the video stops or its window closes. The app never loads GStreamer.

Measured on a Mac mini with an Apple M1 and 16 GB on macOS 26.7.2, with the official GStreamer.framework 1.28.8 and the standalone yt-dlp (its single-file build unpacks itself on every run, which is why the extractor takes about 10 s there). Same method as above, one run per codec and build; the M1 has no AV1 decoder, so AV1 was not measured. Per-run numbers are in [memory-2026-12-06-m1-stop.json](memory-2026-12-06-m1-stop.json).

|                              | VP9 before | VP9 after | H.264 before | H.264 after |
| ---------------------------- | ---------- | --------- | ------------ | ----------- |
| Idle, app started, no video  | 13.3       | **11.5**  | 13.4         | **11.5**    |
| Idle after `stop`            | 33.4       | **11.5**  | 39.2         | **11.4**    |
| Playing 1080p60, whole tree  | 134.1      | 144.9     | 152.8        | 165.0       |
| of which the app process     | 31.6       | 11.5      | 36.9         | 11.4        |
| of which the player process  | —          | 31.1      | —            | 37.7        |
| of which the decoder service | 102.5      | 102.3     | 115.7        | 115.7       |
| App process lifetime peak    | 34.9       | 11.6      | 40.2         | 11.9        |

- **After stop the app is back at its idle footprint**, 11.5 MB, below the 13.3 MB it used to start at (it no longer initialises GStreamer), and the decoder service exits with the player.
- **The cost:** about 11 MB more while a video plays, because the player is a second process with its own AppKit. Between videos and before the first one, the app saves 20 to 28 MB.
- Every run decoded in hardware (`vtdechw0`) with no copied frames and the window on screen at every check.

## Long playback and display sleep, 2026-12-06 (M1)

`packages/measure/src/soak.ts` plays one muted video for an hour, looping it when it ends, samples the footprint of the app, the player and the decoder service every second, and fits a least-squares line to each after a 5-minute warm-up: steady growth (a leak) shows as a positive slope larger than its noise. With `--sleep-at` it puts the display to sleep (`pmset displaysleepnow`, an action that changes no setting), wakes it 5 minutes later (`caffeinate -u`), and checks that playback goes on. Both play a local copy of Big Buck Bunny made by `scripts/fixtures.sh`, so they send YouTube nothing.

On the M1 Mac mini (VP9 1080p60 file, 60 minutes, 5 loops, 3,246 samples after the warm-up):

| Process         | First 10 min | Last 10 min | Slope (MB/hour) |
| --------------- | ------------ | ----------- | --------------- |
| Whole tree      | 131.0        | 129.7       | −1.83 ± 0.06    |
| App             | 11.4         | 11.4        | −0.04           |
| Player          | 22.8         | 22.0        | −0.92 ± 0.02    |
| Decoder service | 96.8         | 96.3        | −0.87 ± 0.05    |

- **No growth:** every slope is slightly negative, so nothing accumulates over an hour of playback. The app was back at 11.4 MB after stop.
- **Found and fixed by this test:** resuming after the end left the position stuck at the end (a flushing seek does not restart a pipeline that reached the end of its streams). Resume, toggle and seek after the end now start a fresh pipeline from the streams already resolved; with that, the hour played five loops with no stall, the window on screen at all 360 checks, the hardware decoder throughout and no copied frames.
- The player uses less here (22 MB) than with YouTube (31 MB, above) because a local file needs no network or TLS code.

Display sleep (VP9 file, 20 minutes; the display slept from minute 5 to minute 10):

| Whole tree, MB | Before sleep | Display asleep | After waking |
| -------------- | ------------ | -------------- | ------------ |
| Median         | 133.9        | 134.4          | 130.0        |
| Largest sample | 134.9        | 135.3          | 134.3        |

- **Playback goes on while the display sleeps** (all 30 checks played, the position advanced from 301 s to 591 s); the display layer drops the frames nobody can see, and memory does not move.
- **After waking, the window was on screen again 4.1 s later** and at all 59 later checks. The first run of this test found that it was not: macOS reactivated the app that was active before the sleep, and the player (an accessory process, so it has no Dock icon) stayed behind its window, playing unseen. The player now notices the display coming back on and brings its window back to the front; a player run as a regular app had come back by itself.
- **The screen lock was not tested.** The test machine's screen lock is off and its settings were not changed, so the display slept without locking (`locked` false before, during and after). System sleep is prevented on that machine on purpose and was not tested either.

## Search, 2026-12-07 (M1)

Search runs yt-dlp once per query as its own process, only while no video plays. On the M1 Mac mini a 10-result search took 1.4 s, and yt-dlp's own peak was 68 MB (63 to 68 MB over three searches). The app's footprint rose from 11.5 MB to 18.1 MB once its window showed the search field and results, and it stays there while the app runs (AppKit keeps the window's views). Searching during playback was refused then; searching while paused worked. (Search has used YouTube's search API through curl since 2026-12-08, not yt-dlp, and runs during playback since 2026-12-26: docs/search.md.)

## Subscriptions, 2026-12-07 (M1)

The feed reads each subscribed channel's public feed with the system's curl (four at a time), with no extractor and no account, so it may run during playback. On the M1 Mac mini, two channels gave 9 videos from the last 14 days, from the command line with no app running, from the socket during playback, and from MCP. The app's footprint with the list shown was 17.9 MB, the same as with search results (the window's views), and 11.3 MB before the window was shown.

## Freeze recoveries, 2026-12-07 (M1)

The recoveries from a stalled picture (a wedged display layer flushed or replaced, frames timed by the layer's clock while the pipeline clock stands still, a new clock after a lost one) cost nothing measurable: playing 138.1 and 137.8 MB before, 138.3 and 138.4 MB after; idle 15.3 MB both. Table and method in [watchdog.md](watchdog.md), "Cost of the recoveries".

## Finding the extractor at start-up, 2026-12-08 (MacBook, Apple silicon)

The app finds yt-dlp and Deno once at start-up (locate.rs), on the socket thread before it takes its first request. Started under the PATH macOS gives an app (`/usr/bin:/bin:/usr/sbin:/sbin`) with no window, two runs each: the build before this change idled at 12.7 to 12.9 MB, a first version that looked them up on a thread of its own at 13.4 MB (+0.7 MB, kept after the thread ended), and the shipped version at 12.6 MB. The lookup itself is a few file checks; the login shell starts only when neither PATH nor the usual install folders have a program.

## Limits of this measurement

- One machine, one video, one window size. Other apps were running (the window was covered during one H.264 run, which was repeated). Re-measure on another chip before generalising.
- Frames on Apple's direct compositing path varied between runs (all or none of them) with no difference in memory; it seems to depend on whether the window is in front, and it is not investigated yet.

## The menu bar, the hosted video window and the playback options, 2026-12-08

The video window moved from the player process to the app (docs/playback-options.md), so the app now pays for a window while a video plays. Measured with `measure.ts` on the local H.264 1080p60 fixture (Big Buck Bunny, `scripts/fixtures.sh`), one MacBook Pro with an Apple M3 Max on macOS 26.7.3, other apps running; 20 to 30 s idle, 15 s warm-up, 60 s window, one run each. Values are physical footprint in MB, medians of the one-second samples.

|                                     | Before (main) | After  | Audio only | Hardware decoding off | Buffer small |
| ----------------------------------- | ------------- | ------ | ---------- | --------------------- | ------------ |
| Idle, app started, no video         | 12.8          | 13.1   | 14.0       | 13.9                  | 13.8         |
| Playing, whole tree                 | 167.3         | 171.8  | **48.4**   | 253.7                 | 170.4        |
| of which the app process            | 12.9          | 23.7   | 23.6       | 22.8                  | 22.0         |
| of which the player process         | 32.8          | 26.0   | 24.7       | **230.8**             | 25.9         |
| of which the decoder service        | 121.8         | 122.2  | none       | none                  | 122.2        |
| Idle after `stop`                   | 13.0          | 22.7   | 23.9       | 23.8                  | 25.1         |
| Dropped frames (of about 4,540)     | 9             | 11     | (no video) | 21                    | 7            |

- **The menu bar costs about 10 MB in the app once a video has played.** macOS 26 builds the same machinery for any window (title bar, layout, its drawing): showing the search window alone takes the app from 14 to 26 MB. The player saves 7 MB (it no longer builds a window), so the whole tree grows by 4.5 MB while playing. After `stop` the app stays near 23 MB instead of 13, mostly freed memory malloc keeps (60 % of the default zone is free space in partly used pages); the window and its title bar cost the same in any app that shows one.
- **Idle before the first video is unchanged** (13 MB): the menus are built at start, but nothing else runs until a menu opens or a video plays. Closed menus cost nothing.
- **Audio only is the lightest mode:** 48 MB for the whole tree instead of 172, because no video is decoded and Apple's decoder service does not run.
- **Software decoding costs 82 MB more for the tree** (231 MB in the player instead of the decoder service's 122), and it stays in the player until it exits, which is why turning hardware decoding back on starts a new player process.
- **The buffer setting does not change a local file** (no network buffer); it bounds playbin3's network queue for streams.

## The table's cache: SQLite or a file of our own, 2026-12-26 (MacBook, Apple silicon)

The table keeps fetched details for 30 days (docs/table.md). Two ways to keep them were measured with `crates/player/examples/cache_memory.rs`, on synthetic entries of about 2 KB each (the size of a real video's details), 500 lookups per run, two runs each. The MacBook Pro was an Apple M3 Max on macOS 27.3.1. The figure is the process's physical footprint during the lookups, minus before; libsqlite3 was loaded first in both, as AppKit has loaded it in the app.

| Videos in the cache | macOS's SQLite (256 KB page cache) | One JSON line per video, with an index of offsets in memory |
| ------------------- | ---------------------------------- | ----------------------------------------------------------- |
| 500                 | 0.34–0.36 MB                       | 0.20–0.22 MB                                                |
| 5,000               | 0.33–0.36 MB                       | 0.75–0.77 MB                                                |
| 20,000              | 0.33–0.34 MB                       | 2.33–2.58 MB                                                |

- **SQLite's cost stays flat** (its pages stay on disk; only the capped page cache and a statement are in memory), while an index grows with every video the cache holds. Thirty days of browsing reach thousands of videos, so the cache uses SQLite (`crates/player/src/cache.rs`).
- **Its code costs nothing extra.** `/usr/lib/libsqlite3.dylib` is in the shared cache and already mapped into the app by AppKit (`vmmap`), so only its heap counts.
- Neither gives the memory back to macOS when closed: malloc keeps the freed pages for the process's next allocations. The connection is opened when rows are listed or details are fetched and closed when the fetching ends.

## The search results table, 2026-12-26 (M1)

The table's rows, their fetched details and the fetcher (docs/table.md), measured with `packages/measure/src/table.ts` on an M1 Mac mini (16 GB, macOS 26.7.2). The builds were debug builds answering from synthetic replay files (`table-fixtures.ts`: a description of about 1.5 KB, 15 tags, 21 formats and 2 caption tracks per video), so nothing went to YouTube. "Before" is main from before the table (70e765b); "after" is main with it (3925875). In the after build, each row count was measured once every row had its details, comments, subscribers, captions and formats (the columns shown asked for all three requests). Values are the app process's physical footprint in MB, medians of 10 one-second samples. Raw numbers: [memory-2026-12-26-table.json](memory-2026-12-26-table.json).

|                                                    | Before (rows as text) | After (typed rows, filled) |
| -------------------------------------------------- | --------------------- | -------------------------- |
| Idle, no window                                    | 12.1                  | 11.8                       |
| 20 rows                                            | 19.1                  | 19.2                       |
| 160 rows                                           | 19.5                  | 19.7                       |
| 500 rows (before: 488, it drops Shorts)            | 19.5                  | 20.9                       |
| Playing the local fixture while 500 rows are fetched: app | 19.7 (search refused) | 22.3                |
| the same: player process                           | 22.1                  | 23.0                       |

- **500 fully filled rows cost 1.4 MB more** than 488 rows of text, and 20 rows cost nothing measurable: the window's views dominate (12 to 19 MB when it opens). Details are kept in boxed groups that cost nothing until filled.
- **No thread at idle:** the fetcher's thread ran only while there was work (8 threads at start, 9 while fetching, 6 once idle in a local run).
- **During playback** the before build refused the search, so its app held no new list. The after build listed 500 new rows and fetched their details while the video played (at background priority), at 2.6 MB more for the app. The player process was within 1 MB.
- The cache (SQLite) adds about 0.35 MB once opened, measured above.

## The table view, 2026-12-27 (M1)

The window's list became a table with columns, a header, a filter bar and buttons (docs/table.md). Six designs were measured first, as small prototypes on the same M1 Mac mini, 5 runs each. What the table alone added to an empty window, with 500 rows of 20 columns in a 1000×640 window at 1×:

| Design                                                               | Memory added | CPU per scrolled frame | CPU per sort |
| -------------------------------------------------------------------- | ------------ | ---------------------- | ------------ |
| One text field per cell (the usual view-based table)                 | 15.1 MB      | 8.3 ms                 | 138 ms       |
| Cell-based table                                                     | 13.1 MB      | 7.6 ms                 | 34 ms        |
| Everything drawn in one view of our own, the window's size           | 10.5 MB      | 7.4 ms                 | 24 ms        |
| The same in a view of the content's size                             | 10.3 MB      | 7.7 ms                 | 25 ms        |
| **View-based table without cell views, rows draw their cells (chosen)** | **5.4 MB**   | **5.7 ms**             | 35 ms        |

(The sixth was the empty window, the control.) Releasing the table when the window closes gave nothing back (37.6 MB released, 38.0 MB kept, measured on the first design) and made reopening cost 2.5 times the CPU, so the app keeps it.

The app itself, before (main at 3925875, one line of text per row) and after, on the M1 Mac mini with `packages/measure/src/table.ts` as in the section above, with every row's details filled and 12 columns shown. Optimised builds with debug assertions, answering from synthetic files. Physical footprint of the app process in MB:

|                                                            | Before | After |
| ---------------------------------------------------------- | ------ | ----- |
| Idle, no window                                            | 12.0   | 11.9  |
| 20 rows                                                    | 19.3   | 23.0  |
| 160 rows                                                   | 19.8   | 23.6  |
| 500 rows                                                   | 20.6   | 24.6  |
| Playing the local fixture while 500 rows are fetched: app  | 22.0   | 25.6  |
| the same: player process                                   | 22.8   | 23.5  |
| Largest while the rows were listed and filled              | 21.2   | 27.5  |

Scrolling 500 filled rows with the default columns, 40 points per display refresh, in a 1000×640 window at 60 Hz (`table-scroll.ts`, 3 runs of 10 s, median):

|                                           | Before | After |
| ----------------------------------------- | ------ | ----- |
| CPU per frame                             | 5.0 ms | 6.5 ms |
| Refreshes missed, of 601 in each run      | 0      | 0     |
| Idle CPU, window open, everything fetched | 0.02 % | 0.02 % |
| Threads, idle                             | 7      | 7     |

- **The table costs about 4 MB, nearly all of it fixed:** 20 rows cost as much more as 500 do. Taking parts away one at a time (20 rows) put 1.6 MB on the buttons, 1.5 MB on drawing the cells (the row views' surfaces and the Chinese and Japanese fonts), 0.4 MB on the header and 0.2 MB on the filter field. Buttons that are rarely needed are made when they first are, which saved 0.3 MB.
- **On a 2× display it costs about 8 MB more.** The installed release build on a MacBook Pro (Apple M3 Max, macOS 27.3), one window of 862×485 points with 20 search results listed, ten of them with details: 29.1 MB on a 1× screen, 36.7 MB after the same window moved to the built-in 2× display. Core Animation's share went from 2.5 to 8.6 MB: the surfaces of the rows on screen have four times the pixels, so this grows with the window and not with the number of results. One reading each, on another Mac and a newer macOS than the table above, so compare the two readings with each other only.
- **Rows are not held twice:** the view keeps 4 bytes per row and reads each cell's text when it draws it.
- **Nothing runs while nothing changes:** no timer and no thread were added.
- "Missed" counts display-link callbacks that came late in the app. Frames the window server dropped later are not visible to an app.
- Raw numbers: [memory-2026-12-27-table-view.json](memory-2026-12-27-table-view.json).

## The remembered layout, 2026-12-27 (M1)

Before (main at c4659d8) and after, on the M1 Mac mini with `packages/measure/src/table.ts` as in the section above, one run each. App process, MB:

|                                               | Before | After |
| --------------------------------------------- | ------ | ----- |
| Idle, no window                               | 12.0   | 12.0  |
| 20 rows                                       | 23.2   | 23.3  |
| 160 rows                                      | 23.6   | 23.9  |
| 500 rows                                      | 24.7   | 25.0  |
| Playing while 500 rows are fetched            | 25.9   | 26.2  |
| Largest while the rows were listed and filled | 27.6   | 27.8  |

The app keeps the text it last wrote (under 3 KB). A write is a thread that lives for about a second after a change; nothing runs otherwise. An earlier run of the same build, stopped because another test was running beside it, read 14.2 MB idle, so take differences of a few tenths as equal. Raw numbers: [memory-2026-12-27-layout.json](memory-2026-12-27-layout.json).

## The video in its own window, 2026-12-27 (M1)

The results used to be hidden while a video played; now both windows are on screen (docs/windows.md). Measured with `packages/measure/src/window-memory.ts` on the M1 Mac mini (16 GB, macOS 26.7.2, a 1× display): synthetic search answers with the default columns, then the local VP9 1080p60 fixture. Optimised builds with debug assertions, 4 runs before (main at 03e9fd1) and 2 after. Physical footprint in MB, medians of the runs' medians:

| | Before | After |
| --- | --- | --- |
| Idle, no window (app) | 12.1 | 12.0 |
| 20 results (app) | 22.8 | 22.8 |
| 500 results (app) | 24.2 | 24.1 |
| Playing the first video: app | 25.1, results hidden | 24.9, results on screen |
| Playing: player process | 17.1 | 17.2 |
| Playing: decoder service | 95.6 | 95.5 |
| After its stop (app) | 25.2, results hidden | 25.0, results on screen |
| After a second video and stop (app) | 25.2 | 25.5 |

- **The second window on screen costs nothing measurable**, and neither does keeping the results visible: they are drawn once and not again while the video plays (`video-window.ts` counts the draws: none in 3 s). The app used 0.02 % of a CPU core while playing, before and after.
- **The video's window is let go when it closes**, not hidden. What stays in the app after the first video (about 1 MB) is AppKit's and malloc's, as before.
- **Frames:** in 12 plays of 12 s, builds alternating, 34 of 4,269 frames were dropped before and 18 of 4,271 after; none was late or copied (`zero_copy`). One of the 4 rounds in the memory runs after the change dropped 371 of 1,220 frames. It did not happen again in those plays, and no cause was found; runs before this change have had such bursts too (349 and 361 frames in the first table of this page).
- **Found by this measurement:** a first version cost 1.9 MB more with only the results open. Its content view did not take the keyboard, so AppKit gave it to the search field, which then made a text editor. The view takes it again, as before.
- Raw numbers: [memory-2026-12-27-windows.json](memory-2026-12-27-windows.json).

## New Videos, History and Watch Later as tables, 2026-12-27 (M1)

Those lists were one line of text per video; now they are the table a search has. Before (main at c4659d8) and after, on the M1 Mac mini with `packages/measure/src/table.ts` (`--list feed` for New Videos, with the columns each build shows at first), one run each. App process, MB:

|                                    | Search before | Search after | New Videos before | New Videos after |
| ---------------------------------- | ------------- | ------------ | ----------------- | ---------------- |
| Idle, no window                    | 12.0          | 12.0         | 12.0              | 12.0             |
| 20 rows                            | 23.2          | 23.2         | 22.5              | 22.5             |
| 160 rows                           | 23.6          | 23.7         | 22.5              | 22.4             |
| 500 rows                           | 24.7          | 24.8         | 23.9              | 24.0             |
| Playing while 500 rows are fetched | 25.9          | 25.4         |                   |                  |
| Largest                            | 27.6          | 27.6         | 24.3              | 24.6             |

No difference beyond the few tenths two runs differ by: the control, the filter bar and the rows' details were there already, and a layout for each kind of list is under 3 KB. History and Watch Later hold at most 50 rows of the same kind and were not measured apart. No timer and no thread were added. The video's own window and the Language column came to main after these runs and are in none of the columns. New Videos measured once more with both, and Language among its columns (a second small answer per row): 12.1 MB idle, 22.7, 23.2 and 24.3 MB with 20, 160 and 500 rows, 24.9 MB at most. Raw numbers: [memory-2026-12-27-lists.json](memory-2026-12-27-lists.json).
