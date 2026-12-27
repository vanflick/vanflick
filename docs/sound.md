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

### Choosing another language

**Playback > Audio Language** (the menu bar and the right-click menu) lists the languages the video's sound comes in, named in the system's language, the original first: "English (United States) (original)", "Italian (dubbed)". The playing one is ticked. A video with one language has no such item. The same from the command line, JSON-RPC and MCP:

```sh
vanflick audio-language            # status, with stream.audio_tracks
vanflick audio-language it         # a language as listed there
vanflick audio-language original
```

A choice switches at the current position, from the streams the extractor already listed, so YouTube is not asked again; speed, volume, mute, quality and pause stay. It holds for this video: other qualities, seeks, audio only, a restart (after an error, for a new output device, after the end, in a new player process) keep it. It is never saved, and the next video starts in its original language, as does the same video when it is played anew. A language that does not come at the chosen quality is refused, and nothing changes.

YouTube does not always mark an original. Then no track is called original or dubbed.

### What the window says

A line under the video window's title, never over the picture, with a button that opens the languages. `status.stream.notice` has the same words. It is there when:

- the original comes only in a single stream with a lower resolution than the dubs could have ("The original sound, English, comes only with a 360p picture. Dubbed languages play at up to 1080p."): the original plays, and choosing a dub brings the higher resolution;
- a dub plays although nobody chose it, because the original does not come at this quality or frame rate;
- the sound comes in several languages, none marked as the original or as YouTube's default.

## The sign for no sound

A muted video once looked like a broken one (above). While the sound is muted or the volume is 0, a small speaker-off sign stays in the lower left corner of the picture. One click turns the sound on: it unmutes and brings a volume of 0 back to the last volume above it. A video with no sound track says "No sound track" there instead, muted or not; that is known at once for YouTube's streams, and for a file when it starts to play. Until then nothing is shown. `status.sound` has the same: `on`, `off`, `no_track` or null.

The player tells the app when the state changes, so there is no timer, and the sign is still pixels on a layer of its own that are drawn when it appears. When the player has to use a window of its own (`docs/playback-options.md`), there is no sign and no line, as there are no menus.

What it costs, measured on 2026-12-27 on an M1 Mac mini (16 GB, macOS 26.7.2) against the version before: VP9 1080p30 with separate Opus sound, two runs of 25 s each, with the sound on and muted. No frame was dropped or copied in any run (`zero_copy: true`).

|                          | Before, sound on | Now, sound on | Before, muted | Now, muted (sign shown) |
| ------------------------ | ---------------- | ------------- | ------------- | ----------------------- |
| Player, CPU              | 8.6, 9.0 %       | 8.7, 8.8 %    | 9.4, 9.1 %    | 9.4, 9.2 %              |
| App, CPU                 | 0.02 %           | 0.02 %        | 0.02 %        | 0.02 %                  |
| Window server, CPU       | 29.7, 29.1 %     | 27.2, 26.8 %  | 30.8, 29.7 %  | 28.3, 29.5 %            |
| App, footprint           | 14.8, 14.7 MB    | 14.8, 15.2 MB | 15.3, 15.3 MB | 16.0, 16.2 MB           |
| All processes, footprint | 134, 132 MB      | 131, 128 MB   | 131, 131 MB   | 131, 132 MB             |

The sign costs about 1 MB in the app while it is shown, and no measurable processor time. That Mac does not use Apple's direct compositing for the window with either version (`frames.optimized` is 0), so whether the sign keeps a video off that path elsewhere is not measured.

## Following the system's default output

VanFlick plays on the output macOS has selected (Sound settings, or the menu bar's sound menu), never on a device of its own choosing, and follows it when it changes: headphones plugged in or out, AirPods connecting, a USB device. Before 2026-12-08 the audio sink kept the device it opened at the start of a video, so a change during playback left the sound on the old device.

The player listens for Core Audio's default-output change (`kAudioHardwarePropertyDefaultOutputDevice`). When it changes, a new `osxaudiosink` opens the new device while the old one still plays; then, between two buffers, the new sink takes the old one's place inside the audio bin, and the pipeline picks the new sink's clock (the clock-lost path the player already had). The old sink stays open, playing silence, until nothing times itself by its clock any more, some 20 ms later; closing it at once is what crashed or stopped the player until 2026-12-27 (`docs/sync.md`). The position keeps going and the picture does not restart. When the sink cannot be swapped (paused, or the old device does not let go within a second), the stream restarts at its position on the new device instead.

`status.audio` counts the changes in `output_changes` and describes the last one in `last_output_change`: `from`, `to`, `name`, `how` (`moved` or `restarted`), `open_ms` (opening the new device while the old one still played) and `gap_ms` (from the swap until the new device took its first buffer). Each change is also a line in `player.log`. The Playback menu shows the device as "Output: System default (name)", and Stats names it.

`moon run measure:output` tests it on the local fixture: it switches the system's default output with Core Audio's own API (to a silent virtual device such as BlackHole when there is one) and back, and selects the original device again at the end, also on failure. On 2026-12-08 (MacBook Pro, Apple M3 Max, macOS 26.7.3), from Bluetooth headphones to BlackHole and back, both moves were `moved` with the position still advancing: the new device took its first buffer 191 ms and 49 ms after the swap (opening it took place before, while the old one played).

## Test

`moon run measure:language` (needs `scripts/language-clips.sh` and a desktop session) tests the languages, the line under the title and the sign in the running app, on clips made for it and a made-up extractor answer; it reads what plays from status and from the files the app fetched.

`moon run measure:sound` (needs `scripts/fixtures.sh` and a desktop session) plays Big Buck Bunny from the local fixture twice in one app: first with `--mute` (buffers flow, `muted`, `silent: "muted"`), then with no flag at volume 0.05 (not muted, buffers flow, level above -60 dBFS, `silent: null`). On the fixed build, 2026-12-08 (MacBook, Apple silicon): the muted run took 298 buffers with `silent: "muted"`; the next play was not muted, took 728 buffers at -39 dBFS (S16LE into `osxaudiosink`) with `silent: null`.

Live, the same day: the installed build, started the way the Dock starts it, searched once and played a fresh result at the app's volume 0.1 with no mute flag. The own nightly yt-dlp chose VP9 format 248 (1080p) with Opus audio 251-12; the start was refused three times and retried (start.rs), then played. After 9 s, `audio` read 464 buffers into `osxaudiosink`, S16LE, level -28.2 dBFS, not muted, `silent: null`, and `player.log` said `sound: …` at -29.9 dBFS. The app's volume was set back to 1 afterwards.
