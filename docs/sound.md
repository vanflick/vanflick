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
| `sink`, `device`    | The audio sink element (`osxaudiosink`) and the Core Audio device it opened (the system's default output)                                                             |
| `device_name`       | That device's name, as Sound settings shows it                                                                                                                        |
| `format`, `buffers` | The sample format it receives and the buffers it has taken                                                                                                            |
| `level_db`          | Peak level of the last full second, dBFS, measured on the sink's input, after the volume and mute (null: digital silence, which is what muted gives)                  |
| `volume`, `muted`   | The pipeline's volume and mute                                                                                                                                        |
| `silent`            | After 5 s of playback: `muted`, `volume is 0`, `no audio stream`, `no audio buffers reach the sink` or `no signal in the audio` (no second above -60 dBFS), else null |

A refused or missing audio stream shows as `no audio stream` or `no audio buffers reach the sink`; a stream of zeros as `no signal in the audio`.

## Which sound track

A video can come with dubs in many languages beside its original sound, and each is a separate audio stream. Until 2026-12-27 the player took the Opus stream with the highest bit rate and did not look at the language, so a dub that happened to be a few kbit/s larger than the original was played.

One rule (`pick` in `extractor.rs`) now chooses the sound at the first start and at every later choice (quality, codec, frame rate, audio only, a replay). A restart after an error, a new output device or a seek after the end uses the streams already chosen, so it cannot change the track. In order:

1. **The original track**, by yt-dlp's `language_preference` (10 the original, 5 the video's default, -1 any other, -10 a described track). The original in AAC goes before a dub in Opus.
2. **Opus**, then other codecs.
3. **The normal track** before its volume-compressed copy (DRC, `251-drc`).
4. **The highest bit rate.**

On a video that marks no track, the first step changes nothing. A single stream with picture and sound together (format 18) can be a dub as well: among those the original goes first too, and one with the original sound is taken when the separate streams hold only dubs, even at a lower resolution.

The format selector given to yt-dlp only makes it accept the video; the same rule then decides from the full list. `status.stream` says what plays: `audio_language` (`en-US`) and `audio_original` (true, false for a dub, null when the video marks no original).

## Following the system's default output

VanFlick plays on the output macOS has selected (Sound settings, or the menu bar's sound menu), never on a device of its own choosing, and follows it when it changes: headphones plugged in or out, AirPods connecting, a USB device. Before 2026-12-08 the audio sink kept the device it opened at the start of a video, so a change during playback left the sound on the old device.

The player listens for Core Audio's default-output change (`kAudioHardwarePropertyDefaultOutputDevice`). When it changes, a new `osxaudiosink` opens the new device while the old one still plays; then, between two buffers, the new sink takes the old one's place inside the audio bin, and the pipeline picks the new sink's clock (the clock-lost path the player already had). The position keeps going and the picture does not restart. When the sink cannot be swapped (paused, or the old device does not let go within a second), the stream restarts at its position on the new device instead.

`status.audio` counts the changes in `output_changes` and describes the last one in `last_output_change`: `from`, `to`, `name`, `how` (`moved` or `restarted`), `open_ms` (opening the new device while the old one still played) and `gap_ms` (from the swap until the new device took its first buffer). Each change is also a line in `player.log`. The Playback menu shows the device as "Output: System default (name)", and Stats names it.

`moon run measure:output` tests it on the local fixture: it switches the system's default output with Core Audio's own API (to a silent virtual device such as BlackHole when there is one) and back, and selects the original device again at the end, also on failure. On 2026-12-08 (MacBook Pro, Apple M3 Max, macOS 26.7.3), from Bluetooth headphones to BlackHole and back, both moves were `moved` with the position still advancing: the new device took its first buffer 191 ms and 49 ms after the swap (opening it took place before, while the old one played).

## Test

`moon run measure:sound` (needs `scripts/fixtures.sh` and a desktop session) plays Big Buck Bunny from the local fixture twice in one app: first with `--mute` (buffers flow, `muted`, `silent: "muted"`), then with no flag at volume 0.05 (not muted, buffers flow, level above -60 dBFS, `silent: null`). On the fixed build, 2026-12-08 (MacBook, Apple silicon): the muted run took 298 buffers with `silent: "muted"`; the next play was not muted, took 728 buffers at -39 dBFS (S16LE into `osxaudiosink`) with `silent: null`.

Live, the same day: the installed build, started the way the Dock starts it, searched once and played a fresh result at the app's volume 0.1 with no mute flag. The own nightly yt-dlp chose VP9 format 248 (1080p) with Opus audio 251-12; the start was refused three times and retried (start.rs), then played. After 9 s, `audio` read 464 buffers into `osxaudiosink`, S16LE, level -28.2 dBFS, not muted, `silent: null`, and `player.log` said `sound: …` at -29.9 dBFS. The app's volume was set back to 1 afterwards.
