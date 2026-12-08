# The freeze watchdog

In a dropped-frames study on 2026-12-07, one run streaming Big Buck Bunny from YouTube froze its picture at 169 s: no frame reached the display layer for the rest of the run, the position kept advancing on the audio clock, buffering stayed off, nothing was logged, and the status still said `playing`. The repeat did not freeze. The player counted dropped frames but not frames shown over time, so it could not see a frozen picture. The watchdog is that missing check.

## What it watches

The engine's bus thread reads a few counters every half second (`crates/player/src/engine.rs`, `WatchCtx::tick`) and feeds them to a small state machine with no clock of its own (`crates/player/src/watchdog.rs`, unit-tested):

- **Frames handed to the layer** (`frames.enqueued`), counted by the pull thread when `AVSampleBufferDisplayLayer` accepts a frame. Exact and immediate.
- **Frames the layer reports as shown**: `AVVideoPerformanceMetrics` total minus dropped, read on the main thread every 2 s, as before. The layer reports them a second or two late, and only while the window is on screen (macOS does not draw a covered window), so this count is used only when the window was on screen at the last read and the counters are less than 5 s old.
- **Whether time moves elsewhere**: the pipeline position, buffers reaching the audio sink (a pad probe on the audio sink, one atomic add per buffer), and the layer's clock.

Playback is expected to move when the state is playing, the person has not paused, the network queue is not refilling (buffering), no seek is waiting for its first frame, the video track has not ended (it can end before the audio), and the first frame has been shown. When it is, and either frame count stays flat for `player.stall_after_s` seconds (3 by default, set in any settings layer; 0 turns the watchdog off), the video is stalled:

- `status` reports `"state": "stalled"` (the CLI, the JSON-RPC socket and the MCP `status` tool all show the same object; `docs/schema.json` describes it), with a `stall` object: `for_s`, the position when it stopped, whether the position, audio, frames handed to the layer and the layer's clock still advance, and `signal`, the count that stopped: `enqueued` (no frame reached the layer, as in the study) or `shown` (the layer was given frames and showed none).
- The player writes one line to `player.log` in `~/Library/Logs/<bundle id>/` (the `bundle_id` in `brand.toml`), with the facts below.
- The stall ends when every count that stopped has moved again, or when playback is no longer expected to move (pause, seek, buffering, the end). Then `stalls` (per video) goes up by one, `last_stall` keeps the final record with `resumed` true or false, and a second log line is written.

Facts read once, when a stall begins (`stall.diagnostics`), to find its cause: what the pull thread is waiting for (a frame from the decoder, a frame's time to come, or the layer to take more), the running time and the raw pipeline clock (its name, time and the pipeline's base time; running time stops at 0 when the clock is behind), the layer's clock, the running time of the last frame taken from the decoder and of the last one handed to the layer, whether the layer is ready, failed (with its error) or waits for a flush to decode again, the age of its counters, whether the window is on screen, the last buffering percentage, the last QoS message (element, jitter, proportion, processed and dropped), and the fill level (buffers, bytes, time) of every queue and multiqueue pad in the pipeline.

## Cost

Per frame: three atomic stores in the pull thread. Per audio buffer: one atomic add. Every half second, in the bus thread that was already waking every 100 ms: one position query and a few atomic loads. The diagnostics walk the pipeline only when a stall begins. No new thread and no allocation while nothing is wrong.

Measured on an Apple M1 Mac mini with `packages/measure` on the local VP9 fixture (1080p60), the app started as an `Interactive` launchd job in the desktop session, two runs each of the build before and after the watchdog in alternating order (60 s idle, 30 s warm-up, 180 s window, 60 s idle after stop). Physical footprint in MB, medians of the 1 s samples:

|                              | before (2 runs) | after (2 runs) |
| ---------------------------- | --------------- | -------------- |
| Idle, app started, no video  | 11.5 · 11.5     | 11.4 · 11.4    |
| Playing, whole tree          | 130.6 · 130.1   | 130.3 · 130.3  |
| of which the player process  | 22.9 · 22.1     | 22.3 · 22.6    |
| of which the decoder service | 96.5 · 96.6     | 96.7 · 96.4    |
| Playing, p95 of the tree     | 131.1 · 130.5   | 132.9 · 133.2  |
| Idle after `stop`            | 11.5 · 11.5     | 11.3 · 11.3    |

The watchdog's cost is below what this method can resolve: the run-to-run spread is larger than any difference. The tree's p95 was about 2 MB higher in both runs after (its median was not). Frames dropped by the layer in the 211 s runs: 0 and 80 before, 164 and 160 after, of about 12,650 shown (at most 1.3 %). The build measured read the layer's metrics every second; the merged build keeps the earlier 2 s, so the main thread does no more work than before, and the soak's fixture control below is the longer reading of drops with it.

## Tests

- `cargo test` (in `moon run :check`): the state machine against simulated playback: smooth playback never stalls; frames that stop reaching the layer at 169 s are reported 3 s later with the position and audio still advancing, and cleared when they resume; a layer that stops showing the frames it is given is reported with `signal: shown`; a 2.5 s gap is not a stall; pause, seek and buffering never count and end a stall; a covered window is not a freeze; `stall_after_s = 0` turns it off.
- `moon run measure:stall` (needs the local fixture from `scripts/fixtures.sh` and a desktop session): plays the VP9 fixture twice, muted. The control run must report no stall. The second run sets the test-only `<PREFIX>_TEST_FREEZE=15,8` (the prefix is derived from `config_dir` in `brand.toml`), which makes the pull thread discard frames whose running time falls between 15 and 23 s after their time has come, while audio and the position go on. The status must say `stalled` with `signal: enqueued`, the position and audio advancing and no frame reaching the layer, detected between 18 and 19 s of running time, and be back to `playing` after the freeze with `stalls` 1 and `last_stall.resumed` true. It passed on two Apple silicon Macs (an M3 Max and an M1).

## Soak, 2026-12-07 (M1)

The merged build on an Apple M1 Mac mini, started as an `Interactive` launchd job in the desktop session (a job without it is throttled and drops frames), signed out, muted at the source, the window on screen at every status read. `packages/measure/src/soak.ts`: the whole tree's footprint and CPU every second, status every 2 s, the video looped from the start when it ended (each loop starts a fresh pipeline from the streams already resolved). Three 40-minute runs of Big Buck Bunny's YouTube stream (VP9 1080p60, format 303, with Opus 251; three extractor lookups in all, no bot check), then a 40-minute control on the local VP9 fixture. Per-run numbers and every stall's facts: [watchdog-soak-2026-12-07.json](watchdog-soak-2026-12-07.json).

| run | loops completed | stalls | dropped frames | tree CPU % median | tree footprint MB median · p95 · max | footprint slope MB/h |
| --- | --- | --- | --- | --- | --- | --- |
| YouTube 1 | 2 | 1, from minute 27 to the end | 38 of 97,700 (0.04 %) | 16.0 | 154.6 · 157.9 · 159.3 | −9.6 ± 0.2 |
| YouTube 2 | 3 | 0 | 737 of 143,300 (0.51 %) | 17.0 | 159.8 · 162.4 · 164.2 | −0.3 ± 0.2 |
| YouTube 3 | 2 | 1, from minute 21 to the end | 487 of 76,100 (0.64 %) | 10.4 | 158.7 · 164.9 · 166.1 | −69.5 ± 0.8 |
| local fixture | 3 | 0 | 7,989 of 143,600 (5.6 %) | 16.5 | 138.4 · 139.4 · 142.6 | −0.6 ± 0.1 |

The negative slopes of runs 1 and 3 come from the stalls: a frozen video stops decoding, so the decoder service shrinks. Footprint does not grow in any run.

**Two freezes, both in the YouTube runs, both permanent, both of a kind the old status could not show.** Each time the watchdog said `stalled` 3.6 s after the last frame (the first status read after it fired), `signal: enqueued`, with the position and audio still advancing. Neither ended by itself: the picture stayed frozen with the sound going on until the video's end, and then the pipeline never reached its end either, because it waits for the video track. In both, upstream was healthy: buffering at 100 %, the network multiqueues full (5 s), no QoS message, no layer failure.

1. **YouTube 1, third loop, at 361.2 s: the display layer stopped taking frames.** The pull thread was waiting for the layer to take more frames (`readyForMoreMediaData` false), but the layer had shown every frame it had been given (21,650 shown and 2 dropped, of 21,652) and its clock was 3.3 s past the last one, so its queue was empty. It did not report a failure. This matches the first freeze in the drops study (frames stopped entering the presenter while the position advanced). Most likely cause: `AVSampleBufferDisplayLayer`'s renderer wedged in a not-ready state without failing. Whether it was waiting for a flush (`requiresFlushToResumeDecoding`) was not recorded; the diagnostics now record it and the renderer's error.
2. **YouTube 3, right after the restart at the start of the third loop, at 0.2 s: the clock the frames are timed by stood still.** Seven frames were shown, then the pull thread held the next one "until its time" while the running time read exactly 0 and the layer's clock stayed at 0.016 s, though audio played and the position advanced to the end. The running time is the pipeline clock minus its base time, clamped at 0, so the pipeline clock was behind the base time: most likely the audio clock of the fresh pipeline started behind the base time it had been given (the audio sink copes with that itself; our presenter's timing reads the raw clock). The diagnostics now record the raw clock time and base time to confirm it.

The local fixture also restarts at every loop and did not freeze in 40 minutes, and neither freeze happened in the first loop of a run. The fixture's dropped frames came in one stretch: 0.6 % in loops 1, 2 and 4, about 40 % for 8 minutes of loop 3, with frames still flowing (no stall), on a machine that also runs other services.

What would fix them (not part of this change): when the layer is not ready while its clock is past the last frame it was given, flush the renderer and go on; and time frames by the running time that the sinks use (or re-sync when the clock is behind the base time) instead of the raw clock.
