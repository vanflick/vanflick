# Sound and picture in step

On 2026-12-27 a video was seen "out of sync" while playing: 4K VP9 with Opus, at speed 1.25, on Bluetooth headphones, after restarts and seeks. Nothing was dropped or late, and the position advanced at the right speed. Measured marker by marker (below), two separate faults were found, and both are fixed.

## What was wrong

**1. A seek reached only the picture.** YouTube serves sound and picture from two addresses. GStreamer's `playbin3` plays them as `uri` and `suburi`, but its `playsink` sends a seek to the video sink only, and from there it reaches the picture's source alone; the sound goes on where it was. This is GStreamer's [issue 2459](https://gitlab.freedesktop.org/gstreamer/gstreamer/-/work_items/2459), open since 2023 ("the video seeks to the proper position but the audio becomes completely out of sync"). In this app a seek is not only the arrow keys: a start position, a speed other than 1, and every restart for a new option (quality, codec, buffer) are applied with one. So:

- after a seek or a restart the sound was off by the whole distance (a restart at 8.4 s: the sound began again at 0, 8,400 ms late);
- at a speed other than 1 the sound played at speed 1 against a faster picture, so it fell further behind all the time (at 1.25, 400 ms with every 1.6 s).

A single file with both streams was not affected, which is why the tests on local files never showed it. `seek_at` in `engine.rs` now sends the seek to the sound's own stream too, through its sink. Jumps send both to the same place, which needs an accurate seek: it decodes everything from the keyframe on. At 4K that took 0.6 s (median) and up to 1.3 s until the first frame, so above 1080p a longer jump sends the picture to the keyframe before the place asked for, and the sound is then sent to where the picture landed (the segment that reaches the presenter says so). [jumps.md](jumps.md) has the rule and the times. Restarts and start positions do use one, as before, so that they go on where they were. A start position waits (up to 5 s) until the sound's stream has reached its sink, since before that there is nowhere to send it. A sound that takes longer, or a jump made before it came, used to leave the sound at the beginning of the video until the next jump (`content_ms` 5118000 on a start at 5118 s, 2027-01-02); now both are sent to the picture's place as soon as the sound is there (`catch_up`).

**2. The output device's own delay was left out.** Frames are timed by the audio sink's clock, and `osxaudiosink` counts a sample as played at the time stamp of Core Audio's render callback, which is when the data "will be passed to the hardware" (`AudioHardware.h`). It asks for the audio unit's latency and then does not use it (`gst_core_audio_get_samples_and_latency`, 1.28.10). What the device adds after that, 160 ms on the headphones in the report, made the sound late by just that much. The display layer's clock is now held behind the pipeline's by the device's delay: the device's latency plus its stream's, as `AudioHardwareBase.h` defines the total. The safety offset is not added: it lies before the time stamp. The delay is read when the output is chosen and again when Core Audio says it changed (property listeners, no timer), and follows the sound to another output.

Not at fault, each measured on its own: scaletempo's delay (it takes it off its time stamps), pausing, the move to another output as such, the clock (`GstAudioSinkClock` in every phase), and the files' own start times.

## Seeing it

`status.sync`, while sound and picture play:

| Field | What |
| --- | --- |
| `sound_late_ms` | How much later the sound is heard than its picture is shown (negative: earlier): `content_ms` + `output_delay_ms` - `picture_delay_ms` |
| `content_ms` | The part that comes from playing different parts of the video, from the segments that reached the two sinks |
| `output_delay_ms` | The output device's delay as Core Audio reports it |
| `picture_delay_ms` | How far the display layer's clock is behind the pipeline's |
| `sound_rate`, `picture_rate` | The speeds the two are played at |
| `clock` | The pipeline's clock; another one than the audio sink's own lets the sound wander up to 20 ms |

`player.log` gets one line when this settles after a start and one when it changes (`sync: the sound is +0 ms from the picture; {...}`), at most every 10 s. On the old code it would have said `+8400 ms`.

## The measurement

`moon run measure:avsync` (needs `scripts/sync-clips.sh` once, a minute, and a desktop session). The clips have a white flash and a tone that start together every two seconds, and each says which marker it is (the flash in seven blocks, the tone by its pitch): without that, a sound that is two seconds off looks in step. A small library loaded into the player (`packages/measure/src/avsync.m`; nothing of it is in the app) notes

- for each tone, the host time at which Core Audio passes its first sample to the hardware, from the render callback's time stamp, plus the device's delay;
- for each flash, the host time at which the display layer's clock reaches its frame.

The library clears the sound after reading it, so nothing is heard. It can also give Core Audio's answers itself: a delay, a change of it, or a second output that is really the first. The 160 and 250 ms below are such injected values, not a real Bluetooth device.

What it cannot see: the time from the layer's clock to light (the next display refresh, up to 17 ms at 60 Hz, and the panel), whether a device's reported delay is true, and what Bluetooth does after that.

## Results, 2026-12-27

An M1 Mac mini (macOS 26.7.2, GStreamer 1.28.8, its built-in output). How late the sound was, in ms, the median of 3 to 12 markers per cell. Sound and picture from two addresses over local HTTP, except where it says file. "Lost": no marker was seen and heard within the phase, the two were in different parts of the clip.

Before:

| Clip, speed, device delay | start | seek | new quality |
| --- | --- | --- | --- |
| VP9 30 fps, 1, 0 | 0 | | 8,400 |
| VP9 30 fps, 1, 160 | 160 | lost | lost |
| VP9 30 fps, 1.25, 160 | 560, then 400 more with every marker | lost | lost |
| H.264 60 fps, 1, 0 | 0 | lost | lost |

After:

| Clip, speed, device delay | start | seek | 5 quick seeks | pause | seek while paused | new quality | new output | new delay (250) or speed (1.5) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| VP9 30 fps, 1, 160 | 0 | 1 | 1 | 1 | 1 | 1 | 1 | 1 |
| VP9 60 fps, 1, 0 | 0 | 1 | 1 | 1 | 1 | 1 | 1 | |
| H.264 60 fps, 1, 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | -2 |
| H.264 30 fps, file, 1, the device's own | 0 | 0 | 0 | 0 | 0 | | | 9 |
| VP9 30 fps, 1.25, 160 | 3 | 20 | 25 | 0 | 22 | 5 | 3 | 3 |
| H.264 60 fps, 1.25, 0 | -6 | 8 | 11 | -3 | 5 | -5 | -2 | |
| VP9 30 fps, 2, 0 | 10 | 7 | 12 | 4 | 12 | 11 | 3 | 7 |
| H.264 60 fps, 2, 160 | 2 | 6 | 4 | -18 | 5 | 4 | 2 | |
| VP9 60 fps, file, 2, 160 | 7 | 23 | 12 | 4 | 4 | | see below | 8 |

In the one cell marked "see below" the player stopped or crashed; that is fixed since, see [Moving to another output](#moving-to-another-output).

At a speed other than 1 a single marker moves by some 10 ms: scaletempo joins pieces of 30 ms. The first frame after a seek is shown at once and then stands for the device's delay, until its sound is heard.

From a seek to the first new frame, eight places in a real video, keyframes 5.3 s apart at 2160p30 and 2 s at 1080p60: 29 ms before and 37 ms after at 2160p, 13 and 19 ms at 1080p (medians).

Memory (MB, physical footprint of the whole tree, medians, two runs each, the build before and after in alternating order, the 1080p60 VP9 fixture): idle 16.8 · 12.0 before, 11.9 · 12.0 after; playing 129.6 · 129.4 before, 129.6 · 129.1 after; after `stop` 16.2 · 16.1 before, 16.1 · 15.9 after. No timer was added: the delay comes from property listeners, and the reading is taken in the watchdog's tick, which only runs while a video is loaded.

## Moving to another output

Until 2026-12-27 a change of the output device could crash the player process on overwritten memory, or leave the picture standing with no sound. It was found at speed 2 and is not tied to a speed: the speed only changes who is waiting for what at that moment. The cause was the way this app moved the sound to a new sink (`Session::reroute_audio`), against two properties of GStreamer's clocks. The device, real or made up, has no part in it.

**1. The old sink was closed while its clock was still in use.** The pipeline's clock is the audio sink's own. After the swap it stays the old sink's for some 20 ms: the new sink waits on it before its first sample, and the thread that hands frames to the layer reads it for every frame. Reading it goes into the sink's ring buffer with no lock and no reference (`gst_audio_base_sink_get_time`, 1.28.8), and closing a sink frees that ring buffer. The app closed the old sink at once, on another thread. Who was reading then used freed memory: locking and unlocking a mutex in memory that by then belonged to something else is what overwrote it. That is why the earlier crash reports named so many places (freeing caps in audioconvert, in the audio sink and in playsink, and once an Objective-C method cache on the main thread): they are where the damage was found, not where it was done. AddressSanitizer, loaded into the player, stopped it at the place itself, in the eighth move:

```
pthread_mutex_unlock                    (the mutex pointer is freed memory)
gst_audio_ring_buffer_is_acquired
gst_audio_ring_buffer_delay
gst_audio_base_sink_get_time            the old sink's clock
gst_clock_get_time
gst_system_clock_id_wait_jitter
gst_base_sink_wait_clock
gst_audio_base_sink_sync_latency        the new sink, before its first sample
gst_audio_base_sink_render
```

A third form of it, seen once and sampled while it lasted: the same call waited for good on that freed mutex, and the player answered nothing any more.

Now the old sink stays open, playing silence, until nothing holds its clock any more (`retire` in `engine.rs`: the clock's reference count is down to the sink's own and the one doing the counting), and is closed then. The same could happen, less often, wherever a pipeline is closed while the picture's thread still reads its clock: on a restart for a new option or speed, and on the retry of a refused start. Readings and closing now exclude each other (`CLOCK` in `engine.rs`).

**2. The pipeline took the new clock with an old time.** With the first fault gone the picture still stood still, or sound and picture parted, in 6 of 16 moves. A sink that joins a playing pipeline starts asynchronously: the pipeline goes to PAUSED and back to PLAYING by itself, and that way does not note how far it had come, which it does only on a real pause. It then set the new clock to the running time of the last real pause: 3.2 s when the last frame shown was at 5.9 s. Sound and picture waited until that time had passed again. The new sink now joins without a preroll (`async` off until it has joined), so the pipeline stays in PLAYING and the pause and play that follow the lost clock note the time.

**Before and after**, on the same machine (`moon run measure:moves`: 72 moves, 6 each playing and paused in every cell, one player per cell; the second output is made up, the first under another name):

| Speed, clip, device delay | failed before | failed after | sound late after, ms |
| --- | --- | --- | --- |
| 1, VP9 30 fps, 160 | 2 of 12 | 0 of 12 | 1 |
| 1, H.264 60 fps, 0 | 0 of 12 | 0 of 12 | -11 to 0 |
| 1.25, VP9 60 fps, 160 | 6 of 12 | 0 of 12 | -12 to 7 |
| 1.25, H.264 30 fps, 160 | 1 of 12 | 0 of 12 | -16 to 6 |
| 2, VP9 60 fps in one file, 160 | 0 of 12 | 0 of 12 | 3 to 14 |
| 2, H.264 60 fps, 0 | 0 of 12 | 0 of 12 | -4 to 14 |
| all | 9 of 72 | 0 of 72 | |

"Before" is the build of pull request 35. A failure there also starts a new player, and one that hung (ended by hand after 9 minutes) counts for several moves, so its rate is rough; the earlier runs on the fifth cell alone failed 3 of 30. Another 72 moves of the new build under AddressSanitizer: no failure and no report. With an output that goes silent at the moment of the move, as headphones that are switched off (`AVSYNC_GONE=1`), 12 of 12 worked; the old sink then does not let go, and the stream restarts at its position instead (`how: restarted`), as it does while paused.

Not covered: two real devices, and Bluetooth, whose devices can take seconds to come and go. The stand-in runs the same code in the app and in GStreamer, and both causes were found there, not in a device.

Memory (MB, physical footprint of the whole tree, medians, two runs each in alternating order, the 1080p60 VP9 fixture, the build before and after): idle 11.9 before, 12.1 after; playing 130.3 · 130.1 before, 130.6 · 130.3 after; after `stop` 17.5 · 17.0 before, 17.4 · 17.1 after.

## When the player process dies all the same

The player tells the app its position about once a second. If its process ends unexpectedly, the video's window says "The player stopped unexpectedly at 1:23. Press Space to go on from there."; Space, Play/Pause in the menu, `resume` and `toggle` play the video again from that place, with the same codec, sound language and mute. `status` has the place in `resume_s`. Before, it said to play the video again and the place was lost. The last cell of `measure:moves` kills a player and goes on; so does `video-window.ts`.
