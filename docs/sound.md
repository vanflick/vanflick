# Sound: what reaches the speaker, and why not

## The silent videos of 2026-12-08

After the app got its own copy of yt-dlp, a clicked search result played with a picture and no sound. Traced from source to speaker:

- **The logs** of that play showed the stream refused once before the first frame and then playing (start.rs), and no error after it: nothing pointed at the audio stream.
- **The app** that played it had been started for a check of the change, and that check ran `vanflick play <link> --mute`. `play`'s `mute` was stored as the app's own mute, and every later play that sends no `mute` (a click on a result, a Dock click, `play` without `--mute`) used it. Reproduced on the local fixture with the build of that day: `play --mute`, then `play` with no flag, gave `muted: true` on the second video. Nothing on screen says a video is muted.
- **Root cause:** a muted play muted every later video, with no sign of it. What followed from it: a silent video that looked like a sound failure. The new yt-dlp build and the refused start had nothing to do with it.

The fix: `mute` in a play request mutes that video only. The app's own mute changes only through the `volume` method (or `player.mute` in the settings at start).

## Seeing silence

Status has `audio` while a video is loaded, and the player writes one line to `player.log` 5 s into each video (`sound: …` or `no sound: <why>; …`):

| Field               | What                                                                                                                                                                  |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sink`, `device`    | The audio sink element (`osxaudiosink`) and the Core Audio device it opened (the system's default output unless set)                                                  |
| `format`, `buffers` | The sample format it receives and the buffers it has taken                                                                                                            |
| `level_db`          | Peak level of the last full second, dBFS, measured on the sink's input, after the volume and mute (null: digital silence, which is what muted gives)                  |
| `volume`, `muted`   | The pipeline's volume and mute                                                                                                                                        |
| `silent`            | After 5 s of playback: `muted`, `volume is 0`, `no audio stream`, `no audio buffers reach the sink` or `no signal in the audio` (no second above -60 dBFS), else null |

A refused or missing audio stream shows as `no audio stream` or `no audio buffers reach the sink`; a stream of zeros as `no signal in the audio`.

## Test

`moon run measure:sound` (needs `scripts/fixtures.sh` and a desktop session) plays Big Buck Bunny from the local fixture twice in one app: first with `--mute` (buffers flow, `muted`, `silent: "muted"`), then with no flag at volume 0.05 (not muted, buffers flow, level above -60 dBFS, `silent: null`). On the fixed build, 2026-12-08 (MacBook, Apple silicon): the muted run took 298 buffers with `silent: "muted"`; the next play was not muted, took 728 buffers at -39 dBFS (S16LE into `osxaudiosink`) with `silent: null`.

Live, the same day: the installed build, started the way the Dock starts it, searched once and played a fresh result at the app's volume 0.1 with no mute flag. The own nightly yt-dlp chose VP9 format 248 (1080p) with Opus audio 251-12; the start was refused three times and retried (start.rs), then played. After 9 s, `audio` read 464 buffers into `osxaudiosink`, S16LE, level -28.2 dBFS, not muted, `silent: null`, and `player.log` said `sound: …` at -29.9 dBFS. The app's volume was set back to 1 afterwards.
