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

|                                        | VP9 before | VP9 after | H.264 before | H.264 after |
| -------------------------------------- | ---------- | --------- | ------------ | ----------- |
| Idle, app started, no video            | 13.3       | **11.5**  | 13.4         | **11.5**    |
| Idle after `stop`                      | 33.4       | **11.5**  | 39.2         | **11.4**    |
| Playing 1080p60, whole tree            | 134.1      | 144.9     | 152.8        | 165.0       |
| of which the app process               | 31.6       | 11.5      | 36.9         | 11.4        |
| of which the player process            | —          | 31.1      | —            | 37.7        |
| of which the decoder service           | 102.5      | 102.3     | 115.7        | 115.7       |
| App process lifetime peak              | 34.9       | 11.6      | 40.2         | 11.9        |

- **After stop the app is back at its idle footprint**, 11.5 MB, below the 13.3 MB it used to start at (it no longer initialises GStreamer), and the decoder service exits with the player.
- **The cost:** about 11 MB more while a video plays, because the player is a second process with its own AppKit. Between videos and before the first one, the app saves 20 to 28 MB.
- Every run decoded in hardware (`vtdechw0`) with no copied frames and the window on screen at every check.

## Limits of this measurement

- One machine, one video, one window size. Other apps were running (the window was covered during one H.264 run, which was repeated). Re-measure on another chip before generalising.
- The window phase runs 300 s; long sessions (an hour or more) are not measured yet.
- Frames on Apple's direct compositing path varied between runs (all or none of them) with no difference in memory; it seems to depend on whether the window is in front, and it is not investigated yet.
