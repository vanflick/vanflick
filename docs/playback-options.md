# Playback options and the menus

VanFlick has a menu bar of its own (the app menu with About and Quit, Edit, Playback and Window) whenever one of its windows is in front, and the same Playback menu opens on the video with a right-click or a Control-click. Every item is also a control method (`options`, plus `toggle` and `seek`), so the command line and agents set the same things.

## Why the menu bar used to say Finder

Until 2026-12-08 the video window belonged to the player process, which the app starts for each video so that everything the video used goes back to the system when it stops ([memory.md](memory.md)). The player has to be an accessory process: a regular one would put a second VanFlick icon in the Dock. macOS gives the menu bar only to the active regular app, so while the video window was in front, the menu bar kept the menus of the app that was active before (Finder, in the report). `lsappinfo` showed it: the window's process was `type="UIElement"`, while the app that owns the bundle was `type="Foreground"`.

Now the player draws the video into a Core Animation context of its own, and the app shows that context in its own window through a `CALayerHost`. The window, its clicks and keys, the menu bar and the context menu all belong to the app, and clicking the video makes VanFlick the active app. The decoder and the frames stay in the player, so stopping a video still gives all its memory back. `CAContext` and `CALayerHost` are not public API (Chrome and WebKit show video from another process the same way). When the system does not offer them, the player falls back to a window of its own, as before. [windows.md](windows.md) describes the window and its place beside the results.

## The options

| Option            | Values                                               | Applied                                   | What it costs                                                                                                       |
| ----------------- | ---------------------------------------------------- | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Quality           | auto (`player.max_height`, 1080), 2160 to 360        | live: the stream restarts at its position | Higher resolutions take more decoder memory and network                                                             |
| Frame rate        | auto, up to 30 fps                                   | live                                      | 30 fps halves the frames decoded and shown                                                                          |
| Codec             | auto, AV1, VP9, H.264                                | live                                      | See below; VP9 is the lightest where it is decoded in hardware                                                      |
| Audio only        | on, off                                              | live                                      | The lightest mode: no video is decoded, and none is downloaded when YouTube serves the sound apart (it always does) |
| Mute, volume      | on/off, 0 to 1                                       | at once                                   | None                                                                                                                |
| Audio language    | the languages of this video's sound                  | live, for this video only                 | None; it is not remembered ([sound.md](sound.md))                                                                   |
| Speed             | 0.5× to 2× in the menu, 0.25 to 4 by command         | live                                      | The pitch is kept (`scaletempo`); above 1× more frames are dropped                                                  |
| Buffer            | small (1 s or 1 MiB), normal, large (20 s or 32 MiB) | live                                      | playbin3's network buffer; small uses the least memory, large rides out a slow network                              |
| Hardware decoding | on, off                                              | live; back on starts a new player process | Off decodes on the CPU: about 190 MB more in the player at 1080p60, and it stays until the process ends             |
| Keep on top       | on, off                                              | at once                                   | None ([windows.md](windows.md)); the app's window only, the stream goes on                                          |
| Jump step         | 2, 5, 10, 15, 30, 60 s, 5 min                        | at once                                   | None; from the next start of a stream on, a longer one keeps more loaded on disk ([jumps.md](jumps.md))             |

"Live" means the change applies to the video that is playing: the player picks the streams again from the list the extractor returned for that video (no new request to YouTube) and restarts the pipeline at the current position, paused if it was paused. With no video loaded, a change applies to the next one. Turning hardware decoding back on starts a fresh player process at the same position, because the memory the software decoder used stays in the old process until it exits.

The options are remembered in the app's own state file, `state.json` in its data folder (`~/Library/Application Support/<bundle id>/`), never in the settings folder, which the app only reads. An option the state file does not have comes from the settings (`player.volume`, `player.mute`, `window.keep_on_top`, `player.jump_step_s`; auto quality is `player.max_height`). `options --reset` goes back to them.

### Which codec

`vanflick codecs` says which codecs this Mac decodes in hardware, and the Codec menu says it next to each one. With hardware decoding, VP9 takes the least memory, then H.264, and AV1 about 70 MB more, all of it in Apple's decoder service (measured on an M3 Max, [memory.md](memory.md)). A codec this Mac has no hardware decoder for is decoded on the CPU, which costs CPU time and memory in the player. Auto takes the first codec in `player.codecs` that this Mac decodes in hardware, which is VP9 by default.

### Stats

The Stats submenu shows what `status` already knows, in words: position, resolution, frame rate and codec, the decoder and whether it is hardware, frames shown and dropped, the memory of the app and the player, the sound level and the output device, the speed and the buffer. It refreshes once a second while a menu is open, and nothing runs while the menus are closed.

### Output

"Output: System default (name)" names the device the sound goes to. VanFlick always plays on the system's default output and follows it when it changes: see [sound.md](sound.md).

## Command line and JSON-RPC

```sh
vanflick options                        # the current options (status, with status.options)
vanflick options --quality 720 --fps 30
vanflick options --codec vp9 --audio-only on
vanflick options --speed 1.5 --volume 0.5 --mute
vanflick options --buffer small --hw-decode off
vanflick options --keep-on-top on       # the video window above all others
vanflick options --jump-step 30         # seconds of one jump with [ and ]
vanflick options --reset                # back to the settings' defaults
```

The method is `options` with any of `quality` ("auto" or a height), `fps` ("auto" or 30), `codec`, `audio_only`, `buffer`, `hw_decode`, `speed`, `volume`, `mute`, `keep_on_top`, `jump_step_s` and `reset`. It returns `status` with `changed` (the options that changed), `applied` (each one: `now` or `next video`) and `saved`. The JSON Schema is in [schema.json](schema.json).
