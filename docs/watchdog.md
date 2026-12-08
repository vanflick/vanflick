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

## Recovery

The first soak (below) found two freezes, both permanent. The player now recovers from both by itself, keeps the watchdog's stall report for anything it does not recover from, and counts what it did: `recoveries` (per video) and `last_recovery` in `status` (CLI, socket and MCP; `docs/schema.json`), and a line in `player.log` for each recovery and for the first frame after it.

- **The display layer stops taking frames** (`crates/player/src/recovery.rs`, unit-tested). While the pull thread waits for the layer, a layer that has refused frames for 0.5 s while its clock is more than 0.25 s past the last frame it was given (so it has nothing left to show) is wedged: the pull thread flushes it (`[renderer flush]`, the frame on screen stays). If it still refuses a second later, the layer is replaced by a new one (its frame counters go on from the old one's), and after that at most once every 10 s. The watchdog also asks for this when it reports a stall while the pull thread waits for the layer, in case the layer's clock stopped too. After a recovery the decoder is behind, so frames more than 0.1 s late are skipped (for at most 3 s) until one is on time. `last_recovery` has `kind` (`layer_flush` or `layer_replace`), `trigger` (`pull_thread` or `watchdog`), the position, the last frame before, the layer's state before (ready, failed, `requires_flush`, its error), `gap_s` (how long the picture stood still: from the last frame before to the first one shown after), how long the first frame took and how many late frames were skipped.
- **The pipeline clock stands still** (`crates/player/src/timing.rs`, unit-tested). Frames are held until their running time is within the lookahead of the pipeline's running time (its clock minus its base time), and the layer's own clock (a `CMTimebase` on the host clock) follows it. The pipeline clock is the audio sink's while there is sound (`GstAudioSinkClock` in the tests), so the picture waits for the sound. The layer's clock is now set from the pipeline clock only when that moves: while it stands still the layer's clock runs on from where it was and frames are timed by it, so they keep coming; a second of that counts as a recovery of `kind` `clock`, with the running time where it stood and the raw clock (name, time, base time). When the pipeline clock moves again the layer follows it, back or forward, so the picture is in step with the sound again (`moved_again_after_s`, and `layer_jump_s`: how long the picture then waits for the sound). A pipeline clock that moves but is still behind its base time (a fresh pipeline, for its latency) makes frames wait as before, since the sound waits too.
- **The pipeline loses its clock.** When the element that provides the clock loses it (an audio sink that reopens its device, for one), GStreamer posts `clock-lost` and the clock stops; the application has to pause and play again so that a new clock and base time are chosen. The player did not, which is the likely cause of the soak's second freeze: right after the restart the running time read exactly 0 for the rest of the video while sound went on, as a stopped audio clock at the base time would give. The bus thread now does it (unless the person paused or the queue is refilling, when the next play does it by itself) and records a recovery of `kind` `clock_lost` with the element that lost the clock. Until the new clock runs, frames are timed by the layer's clock, as above.

### Recovery tests

- `cargo test`: `timing.rs` plays simulated video against simulated clocks: a healthy clock read in 10 ms steps and behind by a start's latency is followed exactly and causes no recovery; a clock that stops right after a restart (the soak's case) released 7 frames in 9 minutes under the old rule and all of them now, and so does one that stops behind its base time; a clock that stops mid-video and runs on from where the layer is causes no jump; one that runs on from where it stopped is followed back, so at the end the picture is where the sound is; a clock that moves but is behind its base time makes frames wait exactly as the old rule did; a new layer while the clock stands still goes on from where frames were timed; a pause stops the layer's clock and starts afresh. `recovery.rs`: a ready layer, or one whose queue is full, is left alone; a layer that refuses frames with an empty queue (the soak's case, at 360.85 s) is flushed 0.5 s later and replaced a second after that; one that works again after a flush starts from scratch; a paused layer is never recovered; the watchdog can ask for a flush.
- `moon run measure:stall` adds four runs to the control and freeze runs: `wedge` (the test-only `<PREFIX>_TEST_WEDGE=15` makes the layer refuse frames from 15 s on, though it shows what it has, until it is flushed: it must be flushed once, the picture stand still under 1.5 s and no stall be reported), `wedge-replace` (`<PREFIX>_TEST_WEDGE=15,replace`, freed only by a new layer: a flush and then a new layer, under 2.5 s, no stall, the frame counters going on), `clock` (`<PREFIX>_TEST_CLOCK_STOP=0.1` makes the pull thread read the pipeline clock as stopped at 0.1 s, the soak's second freeze: frames must keep coming with one recovery of kind `clock` and no stall) and `clock-lost` (`<PREFIX>_TEST_CLOCK_LOST=10` makes the audio sink report the clock lost at 10 s: one recovery of kind `clock_lost`, a new clock selected, no stall). Without the recoveries, the wedge runs would freeze the picture to the end by construction (the layer never takes another frame) and the clock run would stop after the first frames (the unit test above shows the old rule).
  All six runs passed on an M3 Max and on the M1 (as an `Interactive` launchd job). On the M1: the wedge was flushed 0.43 s after the last frame and the picture stood still 0.44 s; the layer freed only by replacement stood still 1.45 s (a flush, then a new layer a second later); the stopped clock and the lost clock (`GstAudioSinkClock`, lost by the macOS audio sink) played on with no stall.

### Cost of the recoveries

No new thread, and nothing allocated while nothing is wrong: per frame the frame clock compares a few integers it already read, and while the pull thread waits for the layer it does a few more comparisons per 5 ms. A recovery writes one record and one log line. Measured on the M1 like the watchdog below (the local VP9 fixture, two runs each of the build before, the merged main, and after, in alternating order; physical footprint in MB, medians of the 1 s samples):

|                              | before (2 runs) | after (2 runs) |
| ---------------------------- | --------------- | -------------- |
| Idle, app started, no video  | 15.3 · 15.3     | 15.3 · 15.2    |
| Playing, whole tree          | 138.1 · 137.8   | 138.3 · 138.4  |
| of which the player process  | 26.4 · 25.9     | 26.5 · 26.8    |
| of which the decoder service | 96.4 · 96.4     | 96.5 · 96.5    |
| Playing, p95 of the tree     | 138.5 · 138.7   | 138.7 · 138.8  |
| Idle after `stop`            | 15.3 · 15.3     | 15.2 · 15.2    |

The difference is within the run-to-run spread (at most 0.6 MB while playing, nothing idle). These runs used the bare binary, which is why idle reads 15 MB here and 11.4 MB in the table below. Frames dropped by the layer in the 211 s runs: 148 and 28 before, 6 and 0 after, of about 12,600 shown.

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

Both are now recovered from (see "Recovery" above); the second soak, below, ran the build with the recoveries.
