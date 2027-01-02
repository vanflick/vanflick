# The two windows

VanFlick has a window for the results (the search field and the table, [table.md](table.md)) and one for the video. Playing a video never touches the results: they stay on screen with their scroll position, sort, filter, selection and keyboard focus.

## The video's window

- **Opening:** it opens as soon as a video is asked for, with the row's title and "Loading…", and comes to the front with the keyboard. Playing another video while one plays, from the table, the Dock or the command line, uses the same window at the same place and size, also when it is minimised or in full screen.
- **Place:** the first time, it opens beside the results on the same display (right, left, under or over them, wherever it can be largest), made smaller if need be. Where even a small one does not fit, it goes to the corner where it covers the least of them. After that it opens where you left it, at the size you gave it. When the display it was on is gone, it is placed beside the results again.
- **Shape:** the video's own, so there are no black bars: tall for a Short, and also while you resize it. The next video with the same shape moves nothing. One with another shape takes about the same area at the same top left corner, and the next wide video goes back to the exact place it had.
- **Full screen, zoom and minimise** work as in any Mac window. In full screen, a video of another shape is shown whole; the window takes its shape when you leave full screen.
- **Closing it** (⌘W, its red button, or `vanflick stop`) stops the video and ends the player process. The window is let go too, not hidden, so its memory comes back.
- **Audio only** keeps the window, with "Audio only" in it: it is where the title, the keys, the right-click menu and the way to stop are.
- **A video that cannot be played** says so in this window. The results say only what concerns the results.

Its place is in `video-window.json`, beside the playback options in the app's data folder: the top left corner, the picture's size, and whether you put it there.

### Keep on Top of All Windows

Off by default. "Keep on Top of All Windows" (⌃⌘T) in the Playback menu, in the menu bar and with a right-click on the picture, or `vanflick options --keep-on-top on`, keeps the video's window above every other one: over other apps' windows, over the ones they keep on top themselves, on every desktop (Space), and over another app's full-screen window. It stays there while you use another app, and it does not take the keyboard from that app, also when a next video starts from the command line. The results window stays an ordinary one. In VanFlick's own full screen the window is an ordinary one too, and it is on top again afterwards. The choice is remembered with the other playback options; `window.keep_on_top` in the settings is the default until you choose.

- **Level:** 4, one above `NSFloatingWindowLevel` (3), which apps use for the windows they keep on top. It is the lowest level that is over those. Alerts and permission questions (modal panels, 8), the Dock (20), the menu bar (24), open menus (101) and the lock screen are all above it, so they stay usable.
- **Every desktop and other apps' full screen:** `NSWindowCollectionBehaviorCanJoinAllSpaces` with `CanJoinAllApplications`, on a panel with `NSWindowStyleMaskNonactivatingPanel`. Measured on macOS 26.7: an ordinary window of an ordinary app never comes over another app's full-screen window, whatever its collection behaviour (all combinations of the two above with `FullScreenAuxiliary`, `FullScreenPrimary` and `Stationary`), and neither does a panel that activates its app. So the video's window is a panel, and the style is on only while the option is; off, it behaves as the ordinary window it was (Window menu, Esc, full screen, behind other apps). `FullScreenPrimary` stays, for its own full screen.
- **The keyboard:** a click on the picture gives the video the keyboard (Space, arrows), while the other app stays the active one with its menu bar. A click back in that app returns it.
- **Not possible for an ordinary app:** to be over the lock screen, the login window or a password question of the system. An app that puts its own window at a higher level than 4 (the Dock's 20, a status window's 25) is over the video.

### The bar over the picture

While the pointer moves over the picture, and while the video is paused, a bar at the bottom shows where the video is, with play/pause, the sound and the time; a click or a drag on its line jumps ([player-bar.md](player-bar.md)).

## The results window

Closing it leaves the video playing. ⌘F (with the keyboard in the search field), "Search Results" in the Window menu, and a click on the Dock icon bring it back as it was. When both are closed, the app idles as before.

A click on the Dock icon plays a YouTube link you copied. The link of the video that is already playing does not start it again; that click brings the results back. So does a click with no link copied, and a listed search is then kept: your subscriptions' new videos are listed only when the window is empty or lists them already (⌘N lists them any time).

The row of the video in the video window has a triangle (▶) in its first column, and VoiceOver reads that cell as "playing, …". It is there in every list that has the video, moves with the row when you sort, and goes when the video stops or cannot be played. `vanflick table` gives the video's id as `playing`. It changes only when the video does: nothing in the results is drawn again while a video plays.

## Keys

| In the video's window | |
| --- | --- |
| Space | Play or pause |
| [ ] | Jump back or forward by the chosen step ([jumps.md](jumps.md)) |
| ← → | 10 seconds back or forward |
| M | Mute |
| Q | Quit VanFlick |
| ⌘W | Close the window and stop the video |
| ⌘O | Open in Chrome, also from the results ([open-in-chrome.md](open-in-chrome.md)) |
| ⌃⌘T | Keep on top of all windows, on or off |

In the results the same keys keep their meaning for the table and the search field. The menu bar's Playback menu acts on the video from either window; the right-click Playback menu is on the video only.

## How it is built

Both windows belong to the app process, so the menu bar is VanFlick's whichever is in front ([playback-options.md](playback-options.md) says why). The picture in the video's window is the player process's layer, shown through a `CALayerHost`; there is no third process. `presenter.m` has the window and `place.rs` decides its frame, with the geometry tested on its own.

`packages/measure/src/video-window.ts` tests all of this in the running app, with real clicks and keys, on clips that `scripts/shape-clips.sh` makes. `on-top.ts` tests Keep on Top beside another app with a window of its own on top and in full screen.
