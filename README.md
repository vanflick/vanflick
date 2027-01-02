# VanFlick

A light desktop player for YouTube videos, built to use far less memory than a web browser. It lists what you search for in one window and plays the video in another, and you (or an AI agent) control it from the command line.

Early work in progress: macOS on Apple silicon only, built from source, no installer yet.

## Your settings folder

VanFlick works with no settings at all: its defaults are built in, and updating the app never touches your files. When you want to change something, put a small TOML file in your settings folder. The app only reads that folder; it never writes to it.

- **Where it is:** `~/.config/vanjobber-player` (run `vanflick config path`). Move it anywhere with `--config-dir <folder>` or the `VANJOBBER_PLAYER_CONFIG_DIR` environment variable, for example into a cloud drive.
- **What goes in it:** `settings.toml` with only the keys you change (start from [examples/settings/settings.toml](examples/settings/settings.toml)). Long lists get a drop-in folder: every file in `settings.d/` is read in name order, and `bookmarks.d/` holds one bookmark per file.
- **Values for one computer only:** `settings.local.toml`, or `hosts/<computer name>.toml` (the name is in `vanflick config path`). Both are read last.
- **See what is in effect and where each value came from:** `vanflick config show --origin`.
- **Add an entry without editing a file:** `vanflick add bookmark --title "Big Buck Bunny" --url "https://www.youtube.com/watch?v=aqz-KE-bpKQ"` writes one new file in `bookmarks.d/`, and commits it when the folder is a git repository. AI agents should only ever add entries this way ([examples/settings/AGENTS.md](examples/settings/AGENTS.md)).
- **Several computers:** make the folder a private git repository and clone it on each computer (the `.local.toml` files stay on their computer if you list them in that repository's `.gitignore`), or keep the folder in a cloud drive and point `--config-dir` at it. Never keep your settings in a fork of this public repository.
- **Never in the folder:** cookies, passwords or tokens. Sign-in keeps your YouTube cookie in the macOS Keychain.

## Playing a video

```sh
vanflick play https://www.youtube.com/watch?v=aqz-KE-bpKQ
vanflick play ~/Movies/clip.webm   # a local file (an absolute path); a plain https media link works too
vanflick pause
vanflick seek 120        # to 2:00; or seek +10 / seek -10
vanflick jump forward    # or back: by the chosen step, as ] and [
vanflick resume
vanflick status          # JSON: state, position, stream, decoder, frames, memory
vanflick stop            # closes the video's window and gives back all the memory the video used
vanflick quit
```

`play` starts the app when it is not running and waits until the first frame is on screen. The video plays in a window of its own, beside the search results, which stay as they are; another video takes the same window. Move the pointer over the picture for a bar with the position, to jump by a click or a drag, play/pause and the sound ([docs/player-bar.md](docs/player-bar.md)). Space pauses and resumes, `[` and `]` jump back and forward by a step you choose ([docs/jumps.md](docs/jumps.md)), the arrow keys by 10 seconds, M mutes and Q quits. Closing it stops playback, like `stop`, and closing the results leaves the video playing ([docs/windows.md](docs/windows.md)); between videos the app uses about 23 MB (13 MB before the first video and before its window is shown; the difference is what macOS 26 builds for any window, measured in [docs/memory.md](docs/memory.md)).

The menu bar's Playback menu, and the same menu on a right-click or Control-click on the video, set the quality and frame rate, the codec, audio only, mute, volume and speed, the buffer size and hardware decoding, and show Stats. Each change applies to the video that is playing (it restarts at the same position, with no new request to YouTube) and is remembered for the next ones. The command line sets the same options:

```sh
vanflick options --quality 720 --fps 30      # or --codec vp9, --audio-only on, --speed 1.5, --buffer small, --hw-decode off, --keep-on-top on, --jump-step 30
vanflick options --reset                     # back to the settings
```

A video with dubbed sound starts in its original language; Playback > Audio Language (or `vanflick audio-language`) switches this video to another one. A speaker-off sign on the picture shows that the sound is muted, and a click on it turns the sound on.

See [docs/playback-options.md](docs/playback-options.md) for what each option costs. Sound always goes to the system's default output and follows it when it changes ([docs/sound.md](docs/sound.md)).

The app picks the stream codec this Mac decodes in hardware, in the order of the `player.codecs` setting (VP9, then H.264, then AV1 by default, because VP9 and H.264 need less memory; see [docs/memory.md](docs/memory.md)). `vanflick codecs` shows what this Mac supports; `--codec av1` asks for one.

A freeze watchdog watches the picture while a video plays: when no frame reaches the window, or the window shows none, for 3 seconds (`player.stall_after_s`; 0 turns it off) while the video is playing and not paused, buffering or seeking, `status` says `"state": "stalled"` and its `stall` field tells how long, whether sound and the position still advance, and what the player saw when it began. It clears when frames move again, and each stall leaves a line in `player.log` in `~/Library/Logs/<bundle id>/` (the `bundle_id` in `brand.toml`). See [docs/watchdog.md](docs/watchdog.md).

## Searching

```sh
vanflick search big buck bunny            # JSON: one page (about 20 videos) with title, channel, length, views, a watch link, and "next"
vanflick search --cursor '<next>'         # the page after it
vanflick search big buck bunny --show     # also list them in the window; double-click or Return plays one beside it
vanflick search --more                    # the next page of the window's search, added to its list
vanflick search 'https://youtu.be/aqz-KE-bpKQ?t=90' --show   # that one video, which plays from 1:30
```

Paste a video's link or its ID into the search field and that video is listed, selected, so Return plays it, from the link's start time if it has one. With a bare ID the search's results follow under it. Playlist and channel links are not supported, and the window says so.

The window has a search field too (click VanFlick in the Dock with no link copied, or press ⌘F). Scroll near the end of the results and the next page is added under them ("Loading more…"; while the table is sorted or filtered, the Load buttons do it instead), without videos already listed, until YouTube has no more ("End of results") or the list holds 500 videos. Each page is one request to YouTube's own search API, sent with the system's curl; the next page continues the previous one with the token YouTube returns, so no page is fetched twice (yt-dlp is used only when YouTube's answer cannot be read, and then gives one page). Searching works while a video plays too: the pages are small requests, sent one at a time at background priority so they never slow the video. Only yt-dlp waits until no video plays, and the window says so when a search would need it. Over the socket and MCP the method is `search` with one of `query`, `cursor` (an answer's `next`) or `more`, and `limit` (fetch pages until this many videos, up to 100) and `show`. Shorts are results too. [docs/search.md](docs/search.md) compares the ways to page and their cost.

### The results table

The window lists the results as a table. Each row's exact publish date, likes and other details fill in by themselves, the rows on screen first.

- **Sort** by clicking a header; Shift-click adds a second key. Rows never move by themselves: when new values change their place, the window offers "3 rows out of order · Re-sort".
- **Filter** the loaded results by typing one line in the style of Everything, such as `tokyo length>20m published:7days views>1m !is:short`. "Search YouTube with These Limits" sends YouTube the parts it understands and says which stayed on your Mac.
- **Columns:** right-click a header to show, hide or filter by one; drag to move or resize.
- **Copy** selected rows with ⌘C and paste them into Excel or Numbers. Return or a double-click plays a row.
- **Save** the columns, sort and filter as a view with the Views button.

The same from the command line: `vanflick table --sort -views --filter 'length>20m'`, `vanflick rows`, `vanflick copy --all`, `vanflick view save <name>`. [docs/table.md](docs/table.md) has every field, the filter language and what each part of the window does.

## Subscriptions, without an account

```sh
vanflick add channel --url https://www.youtube.com/@BlenderOfficial   # one new file in channels.d/
vanflick list channel
vanflick feed                    # JSON: videos from the last 7 days, newest first (--days, --limit)
vanflick feed --show             # also list them in the window
```

`add channel` takes a channel address, an @handle or a channel id, finds the channel id once, and writes one file per channel in your settings folder (committed when the folder is a git repository, like bookmarks). The feed reads each channel's public feed, the same one feed readers use: no account, no cookie, no extractor, and it may run while a video plays. When YouTube does not answer, the last good list stays, the window says so, and VanFlick asks again later with growing pauses ([docs/feed.md](docs/feed.md)). In the window, ⌘N lists the new videos, and clicking VanFlick in the Dock with no link copied lists them when no search is listed.

## What you watched

VanFlick remembers each YouTube video you play, on this Mac only: ⌘Y lists them with where each stopped, a double-click goes on from there, and a right-click offers "Play from the Beginning" and "Remove from Watched". "Remember Watched Videos" in the app's menu turns it off, "Clear Watched List…" deletes it, and `vanflick watched` does the same from the command line. No account is needed, and nothing is sent anywhere ([docs/watched.md](docs/watched.md)).

## Open in Chrome

⌘O, the button at the right of the bar over the picture, or a right-click on a row opens the video's page in your everyday Google Chrome at the same second, and pauses VanFlick. Put `chrome_profile_email = "name@example.com"` under `[browser]` in your settings to choose the Chrome profile by its account; without it, Chrome uses the last one. It is an ordinary opening of a link: VanFlick never controls Chrome and reads no cookies ([docs/open-in-chrome.md](docs/open-in-chrome.md)).

## Signing in (history and Watch Later)

> **YouTube may restrict or suspend an account used this way.** Signing in hands your account's cookie to yt-dlp, a third-party client that YouTube does not authorise, and yt-dlp warns that accounts used with it can be banned. Use an account you can afford to lose, or do not sign in. Everything else in VanFlick works without an account.

Sign-in is off by default, and while it is off the menus have no Sign In, History or Watch Later. To turn it on:

1. Add `signin.enabled = true` to your settings (`[signin]` then `enabled = true`) and open the app again.
2. Choose **Sign In to YouTube…** in the VanFlick menu. It needs Google Chrome: a separate one opens with an empty profile and a private window, you sign in there, the youtube.com cookies go straight into your macOS login Keychain, and that Chrome and its profile are deleted. Your everyday Chrome is not touched. `vanflick signin browser` does the same.

Then every video you play goes into your YouTube history, and `vanflick history` and `vanflick watch-later` list those videos (also `--show`, the window's menu, and the socket and MCP methods `history` and `watch_later`). The lists run yt-dlp, so they wait until no video plays; asked for during playback, the window says why nothing was loaded.

**Such a sign-in may last only minutes to hours.** Chrome can tie a session to the computer it was made on; then only Chrome can renew it, and that is very likely why YouTube soon signs VanFlick's copy out ([docs/signin.md](docs/signin.md)). The line under the video's title then says so, with a **Sign In…** button; the video plays without your account meanwhile. The same happens when YouTube refuses a video's streams to the account.

The cookie is never written to a file or a log, never printed, and never sent over the socket or MCP. An update passes it from the old build to the new one, so macOS asks for no password. `vanflick signin status` says whether one is stored; `vanflick signin remove` deletes it. Over SSH the login Keychain is locked, so sign in and start the app in your desktop session. To store cookies you exported yourself, use `vanflick signin set`. How it all works, and what it does not protect against: [docs/signin.md](docs/signin.md).

## The Dock app

`moon run player:install` builds `VanFlick.app` (the same binary, in a normal app bundle with an icon), copies it to `~/Applications`, links `vanflick` into `~/.local/bin` so the command line and the app are one program, and adds the app to the end of your Dock once.

- Copy a YouTube link (a video, a youtu.be link, a Short, a live stream, or a video inside a playlist), then click VanFlick in the Dock. It plays that video, replacing what was playing.
- Click it with no YouTube link copied and it brings the results back, also while a video plays; with nothing listed it shows "Copy a YouTube link, then click VanFlick" and waits, using about 26 MB once its window is shown.
- VanFlick reads the clipboard only when you click it. It keeps only the video's ID, rebuilds a plain `youtube.com/watch` link from it, and hands that link to yt-dlp. Nothing else from your clipboard is kept or sent anywhere.
- macOS may ask once whether VanFlick may paste from other apps; allow it so clicks work without asking again.

## For AI agents and scripts

- Every command prints JSON on stdout and exits with 0 (done), 1 (failed; the JSON says why), 2 (usage) or 3 (the app is not running).
- `vanflick schema` prints every command and control method with JSON Schemas for its parameters and result ([docs/schema.json](docs/schema.json)).
- The app listens on a JSON-RPC 2.0 socket that only your user can open (`$TMPDIR/com.vanjobber.player.sock`; newline-delimited). The command line, the window and agents all use it.
- `vanflick mcp` is an MCP server on stdio with one tool per control method. Add it to your agent host's MCP servers; it runs only while an agent is connected.

## How it works

- **Two processes:** the app (the Dock icon, the menu bar, the windows and the control socket, 13 MB before its first window and about 23 to 26 MB after) starts a player process for each video, which owns the engine, and ends it when the video stops or its window closes. Ending the process is the only way to give back all the memory a video used: GStreamer keeps its plugins and caches for the life of a process. The player draws into a Core Animation context that the app's video window shows, so the window and the menus are the app's ([docs/playback-options.md](docs/playback-options.md)).
- **Engine:** GStreamer `playbin3` fetches and decodes with the Mac's hardware decoder (VideoToolbox, `vtdechw`).
- **Picture:** our own presenter puts each decoded frame (an IOSurface-backed buffer straight from the decoder, never copied) on an `AVSampleBufferDisplayLayer` in a plain AppKit window. AppKit owns the main thread.
- **Extractor:** [yt-dlp](https://github.com/yt-dlp/yt-dlp) (with [Deno](https://deno.com) for YouTube's challenges) runs as a separate process once per video to find the stream addresses, never during playback, behind an interface that lets it be replaced. VanFlick keeps its own copy of yt-dlp, the official standalone macOS build from yt-dlp's nightly channel, verified against the release's published checksums and updated by itself at most once a day (`extractor.update` chooses `stable` or turns this `off`; [docs/yt-dlp.md](docs/yt-dlp.md)). A yt-dlp you installed yourself is never changed.
- **Few requests to YouTube:** a YouTube link is resolved once per video; the app keeps the resolved streams until YouTube's addresses expire, so replaying a video does not run the extractor again. The player's own tests play local copies of Big Buck Bunny (`scripts/fixtures.sh` fetches it from the Blender Foundation and makes the VP9, H.264 and AV1 files) and send YouTube nothing.
- **Network:** every connection (search, the extractor and its updates, the streams) follows the Mac's proxy settings, PAC files included, never the proxy variables of the shell that started the app; `network.proxy` chooses `env`, `none` or a fixed proxy instead, and `status.network` shows the route in use ([docs/network.md](docs/network.md)).
- **Memory first:** every choice is judged by the app's resident memory (physical footprint), measured as in [docs/memory.md](docs/memory.md).

## Building from source

Needs macOS 14 or later on Apple silicon, [rustup](https://rustup.rs), [proto](https://moonrepo.dev/proto), GStreamer and Deno; yt-dlp too for the first start (VanFlick then downloads its own copy, see [docs/yt-dlp.md](docs/yt-dlp.md)). With [Homebrew](https://brew.sh):

```sh
brew install gstreamer yt-dlp deno git
proto use                      # bun and moon at the versions in .prototools
bun install
moon run repo:hooks            # this repository's commit and push checks (git 2.54 or later)
moon run player:build          # target/release/vanflick, screened for personal data
moon run :check                # the full local gate: formatting, lint, tests, build, privacy checks
```

GStreamer is linked dynamically from your own installation (LGPL) and is not shipped in this repository. VanFlick does not use GPL GStreamer plugins. The binary runs with either Homebrew's GStreamer or the official runtime package from [gstreamer.freedesktop.org](https://gstreamer.freedesktop.org/download/) (`GStreamer.framework`; the core, system, playback, codecs and network parts are enough), and prefers the official one when both are installed. Without Homebrew, put the standalone [yt-dlp](https://github.com/yt-dlp/yt-dlp/releases) and [Deno](https://github.com/denoland/deno/releases) binaries in `~/.local/bin` or another folder on your shell's `PATH`. An app started from the Dock, Finder or Spotlight gets only the system folders as its `PATH`, so VanFlick looks for both itself: in its `PATH`, then in `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `/opt/local/bin` and `~/.deno/bin`, then in your login shell's `PATH`. It runs yt-dlp with a `PATH` that includes Deno's folder, since yt-dlp finds Deno through `PATH`. Once VanFlick has its own copy of yt-dlp, it uses that one instead of the search. `vanflick status` shows what the running app found (`located`, and `yt_dlp` with the version, channel and last update check); to choose the program yourself, set `extractor.command` to its full path in the settings.

## Using YouTube

VanFlick is an independent project, not made or endorsed by YouTube or Google. Watching through a third-party client is not something YouTube's terms authorise, and **signing in with an account may get that account restricted or suspended** (yt-dlp warns about this too). Sign-in stays off unless you turn it on (see "Signing in" above).

## Licence

[MIT](LICENSE).
