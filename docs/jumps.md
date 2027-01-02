# Jumps and what is kept loaded

`]` jumps forward and `[` jumps back in the video's window, by a step you choose: 2, 5, 10, 15, 30 or 60 seconds, or 5 minutes. 10 seconds is the default. The arrow keys go 10 seconds, as before.

- **The step** is in the Playback menu (menu bar, and right-click on the picture) under Jump Step, one for both directions. It is remembered with the other playback options; `player.jump_step_s` in the settings is the default until you choose.
- **Presses add up.** Presses less than a second apart are one jump: three presses of 10 go 30 seconds, and the picture says "+30 s". The first one goes at once, the others with one more seek when the keys rest for 0.2 s. A key that is held counts about six times a second.
- **The start and the end.** A jump stops there ("Start", "End"). At the end the video is over, as when it plays to its end; nothing else starts.
- **Paused stays paused,** and the picture of the new place is shown. (Before, a jump while paused changed the position only.)

```sh
vanflick jump forward            # by the chosen step
vanflick jump back --by 30
vanflick options --jump-step 30
```

The method is `jump` (`direction`, `by_s`) in JSON-RPC and MCP, and the option `jump_step_s`.

## Keyboards

The keys act only while the video's window has the keyboard: in the search field and the filter bar, `[` and `]` are text. Where the brackets are typed with Option (German, French, Spanish and others), typing them that way jumps too. On keyboards that have other letters on the two keys to the right of P, those keys jump as well, whatever is printed on them (ü and + on a German one).

## What is kept loaded

YouTube serves sound and picture from two addresses. GStreamer asked for each once and read it at the pace of playback, 5 seconds ahead, with nothing kept behind. Every seek dropped all of it and sent two new requests. `ring.rs` puts a ring of bytes between the HTTP source and the demuxer for each address, in a temporary file:

- **How much:** three jumps of the chosen step, at least 60 seconds ahead and 30 behind, at most 5 minutes and 2. That is about 54 MB of disk for 1080p at 60 frames a second with the 10 second step, and at most 176 MB for each address.
- **Where:** a file in this user's temporary folder that is given no name, so macOS frees it when the player ends, whatever ends it. With less than 2 GB left on the disk, or with the buffer option "small", there is none and everything is as before.
- **Requests:** to YouTube one for every 10 MB of each address, the next part when the ring has room for it (1080p at 60 frames a second: about every 25 seconds; the sound: every 10 minutes), over the same connection. It loads as fast as the line allows until the ring is full, then at the pace of playback. A jump inside the ring asks for nothing new. One outside asks once for each address and begins a new stretch there. A jump to a place that will be there within a quarter of a second waits for it.
- **A part that does not come** (refused, or the line breaks) is asked for again after 0.5, 1 and 2 seconds, while what is loaded plays. After that it is a refused stream like any other ([watchdog.md](watchdog.md)).
- **A start at a position** loads only 1 MB ahead at the beginning of the video, since the player leaves from there at once.
- `status.loaded` says which part of the video is there (`from_s`, `to_s`) and how large the files are; `status.last_seek` how long the last jump took.

GStreamer's own ring (`queue2`) was tried first. It does not give up what it overwrites in the stretch it is writing ([gstreamer issue 208](https://gitlab.freedesktop.org/gstreamer/gstreamer/-/issues/208)), so a jump back further than the ring is long played garbage or ended the video.

### Why in parts

YouTube sends an address asked for in one piece at twice the pace of playback, and at most 10 MB at a time at the speed of the line. Measured on 2027-01-02 with one address of Big Buck Bunny at 1080p60 (VP9, TV client), one request after the other:

| Asked for | Speed |
| --- | --- |
| all of it, or all from a place on | 0.8 MB/s, 2.0 times playback, from the first second |
| 10 MB from a place on (`Range`) | 34 to 49 MB/s |
| 2 MB from a place on | 19 MB/s |
| the sound, all of it (10 MB) | 53 MB/s |

yt-dlp downloads in parts of 10 MB for this reason and says so in its answer (`http_chunk_size`); the player takes the size from there, so an address without it (a live stream, another site) is asked for in one piece as before. So is every address when there is no ring. GStreamer's HTTP source starts anew for each part (`ask` in `ring.rs`) and keeps the connection.

### Exactly there, or to a keyframe

Up to 1080p a jump goes exactly to its place. That decodes everything from the keyframe before, up to 5 seconds of video. Above 1080p this takes too long, so a jump of 6 seconds or more goes to the keyframe before, and only shorter ones are exact: from a keyframe they could end where they began.

For MP4 streams (H.264, AV1) `mp4index.rs` makes the seek index that GStreamer's demuxer reads from the one YouTube puts at the front of the file. Without it, that demuxer refused every seek in the test's MP4 clip.

## Measured, 2027-01-02

This first part was measured with one request for each address and a server without YouTube's pace.

An M1 Mac mini (macOS 26.7.2, GStreamer 1.28.8), Big Buck Bunny at 1080p60 (`scripts/jump-clips.sh`), from a server on the same Mac that sends each address at 24 Mbit/s with 80 ms before the first byte (`jumps.ts --times`). Time from the jump to pictures from the new place, in ms, while playing. After 22 seconds of playback, so all of these places are inside the ring or at its edge.

| Jump | VP9 before | VP9 after | H.264 before | H.264 after |
| --- | --- | --- | --- | --- |
| +5 s | 859 | 115 | refused | 259 |
| +10 s | 823 | 166 | refused | 205 |
| +30 s | 655 | 49 | refused | 57 |
| +60 s | 740 | 24 | refused | 188 |
| -5 s | 481 | 135 | refused | 110 |
| -10 s | 863 | 161 | refused | 225 |
| -30 s | 813 | 113 | refused | 312 |
| -60 s | 476 | 106 | refused | 217 |
| to 400 s, not loaded | 1086 | 330 | refused | 606 |
| Requests for a jump inside the ring | 2 | 0 | | 0 |

At 4K (H.264 at 60 frames a second, a keyframe every 5 s, 72 Mbit/s): 74 ms for +10 s, 720 ms for the exact +5 s, about 0.8 to 1.2 s outside the ring.

| | Before | After |
| --- | --- | --- |
| Player while playing, physical footprint, VP9 | 25.3 to 27.2 MB | 23.0 to 23.5 MB |
| The same after ten jumps | 30 to 35 MB | 22 to 28 MB |
| Player while playing, H.264 | 30.5 MB | 26.7 MB |
| Processor, player, share of one core, VP9 | 14.7 to 15.7 % | 14.4 to 15.0 % |
| The same, H.264 | 15.6 % | 18.4 % |

**Memory or a file:** the same amount kept in memory (GStreamer's ring of 64 MB, in a small program without a window) took the process from 61 MB after 10 seconds to 99 MB, against 22 to 25 MB with the file.

### With YouTube's pace

The same clip from a server that paces like YouTube, on a line of 240 Mbit/s (`jumps.ts --times --line 3e7`), before and after asking in parts:

| | VP9 before | VP9 after | H.264 before | H.264 after |
| --- | --- | --- | --- | --- |
| Loaded ahead 2 s after the start | 6.7 s | 77 s | 6.5 s | 75 s |
| Loaded ahead 8 s after the start | 9.8 s | 77 s | 6.7 s | 82 s |
| +10 s, 8 s after the start | 2428 ms | 31 to 63 ms | 3405 ms | 191 ms |
| +30 s after that | 2065 ms | 80 to 87 ms | 1423 ms | 112 ms |
| To 400 s, not loaded | 1101 ms | 129 to 136 ms | 1732 ms | 196 ms |
| Requests in the first 14 s and two jumps | 4 | 7 | 4 | 8 |
| Requests in the whole run of 12 jumps | 18 | 22 to 24 | 18 | 20 |
| Connections for these | 18 | 9 to 11 | 18 | 7 |
| Player memory while playing | 22.4 MB | 23.4 MB | 28.7 MB | 29.7 MB |
| Processor, player, share of one core | 16.5 % | 14.9 to 15.3 % | 16.7 % | 15.9 % |

With YouTube itself (one play of the same video from 5:00, without an account, after): 79 seconds loaded ahead 1 second after the start, +10 s in 516 ms and +30 s in 496 ms, to 500 s in 155 ms, no refusal. Before, another video had 0.1 to 3 seconds loaded 8 seconds after the start, and such jumps took 550 to 1750 ms.

Not measured: a real line that is slower than the video.

`packages/measure/src/jumps.ts` tests all of this in the running app, on WebM and on MP4, with a server that paces like YouTube, counts the requests, slows down and refuses.
