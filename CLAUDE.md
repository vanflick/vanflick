# VanFlick: notes for agents working on this repository

A light YouTube player for the desktop (macOS first). This repository is public: nothing personal ever goes in (no home folders, user or computer names, IP addresses, emails, cookies or tokens), in files, commit messages or built artifacts.

## Map

- `brand.toml`: the only place the visible name lives. Identifiers stay neutral (`com.vanjobber.player`, `vanjobber-player`).
- `crates/player`: the app and its command line, one Rust binary. `library.m` is the app's own window (search field, filter bar, results table, what it says), `grid.m` the table control, `tableview.rs` what both read and do, `layout.rs` what is remembered of it (`layout.json` in the data folder): the table has its own lock, the main thread takes only that one, never the controller's (`docs/table.md`). `presenter.m` is AppKit's rest: the app's windows, menu bar and context menu, the `AVSampleBufferDisplayLayer`, and the Core Animation context through which the app's video window shows the player's layer (`docs/playback-options.md`); `place.rs` where that window goes and what is remembered of it (`docs/windows.md`); `engine.rs` the GStreamer pipeline; `extractor.rs` the yt-dlp interface; `ytsearch.rs` search pages from YouTube's search API (`docs/search.md`); `rpc.rs` the control protocol and its schema (the machine-readable SSoT, mirrored in `docs/schema.json`); `app.rs` the GUI host and socket; `mcp.rs` the MCP adapter; `settings.rs` the settings folder; `ytdlp.rs` the app's own copy of yt-dlp and its updates (`docs/yt-dlp.md`); `locate.rs` which yt-dlp and Deno are used. `net.rs` (with `proxy.m`) the proxy every network child gets (`docs/network.md`). `audio.rs` the level and silence check on the audio sink (`docs/sound.md`). `sync.rs` where the sound is against the picture (`docs/sync.md`: a seek must reach both streams, and the picture waits for the output device's delay). `options.rs` the playback options from the menus and `options` (kept in the app's state file, never the settings folder).
- `packages/checks`: the privacy gates (PII screen for files, commit messages and binaries; the default-deny allowlist of committed paths; the brand check).
- `packages/measure`: the memory measurement (`docs/memory.md` has the method and the results), and the test of the results table in the running app (`table-gui.ts`, `table-layout.ts` and `table-lists.ts`: run them after any change to the window; they need a desktop session; `table-shorts.ts` does the same for Shorts, `video-window.ts` for the video's window beside the results). `avsync.ts` measures sound against picture, marker by marker: run it after any change to seeking, restarts, speed, the clocks or the audio sink. `audio-language.ts` tests the sound's languages and the sound sign: run it after any change to the choice of streams, restarts or the video window.

## Rules

- Memory first: judge every change by the app's physical footprint, idle and peak, measured with `packages/measure`. Disk and binary size are secondary.
- Local checks only (no GitHub Actions for tests or lint): `moon run :check` is the full gate; run it before every push and merge. `moon run repo:hooks` once per clone wires the commit and push hooks.
- A new kind of committed file needs a line in `packages/checks/src/tracked.ts` (default deny). Personal settings (`*.local.toml`, `hosts/`) and cookies are refused everywhere.
- The app never touches a yt-dlp the user installed (Homebrew or otherwise); it updates only its own copy in its data folder.
- The control protocol changes in `rpc.rs::schema()` first; regenerate `docs/schema.json` with `cargo run -p player -- schema > docs/schema.json` (a test fails when it is stale).
- AppKit owns the main thread; never call `gst_macos_main`. The extractor runs only to resolve a video, never during playback.
- MIT. No GPL code or GPL GStreamer plugins; GStreamer (LGPL) is linked dynamically, never vendored.
- Start the installed app only through `moon run player:launch` (`scripts/launch-macos.sh`: `env -i HOME USER open -a`, then `ps eww` proves no proxy variable reached it), never a bare `open`: `open` hands your shell's environment, an agent sandbox's dead proxy included, to the app (`docs/network.md`).
- A CLI path never panics on output: `out()` ignores write errors and CLI commands run with SIGPIPE at its default (`| head` ends them quietly); the app and the player keep SIGPIPE ignored.
- Building or running the app on a Mac is one heavy job at a time, in your own terminal, never in a subagent.
