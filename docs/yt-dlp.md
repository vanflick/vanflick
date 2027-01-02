# The app's own copy of yt-dlp

<!-- SSoT-OK: the yt-dlp versions below are a dated measurement record, not a pin. -->

VanFlick keeps its own copy of yt-dlp, the official standalone macOS build from yt-dlp's **nightly** channel, and keeps it up to date by itself. Any yt-dlp you installed yourself (Homebrew, `~/.local/bin`) is left alone: VanFlick never changes it, and uses it only while it has no copy of its own.

## Why

A clicked search result sometimes stayed black: YouTube's servers refused (HTTP 403) a freshly resolved stream address for a while before the first frame. The player now waits, retries and changes streams (docs/watchdog.md, "The server refuses a stream"), but the cause is on yt-dlp's side of a moving target, and yt-dlp's fixes reach its nightly channel days or weeks before a stable release and package managers. In one sample on 2026-12-08, nightly 2026.12.07 played a freshly looked-up video at once where the stable 2026.12.06 (Homebrew) did not. One sample is not a measurement; following nightly is the cheap way to get YouTube fixes first.

## Which yt-dlp is used

1. `extractor.command` as a path (absolute or `~/…`): used as given, always.
2. The own copy, when `extractor.command` is the default (`yt-dlp`), `extractor.update` is not `off`, and a copy is installed.
3. Otherwise the search from before: `PATH`, the usual install folders (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `/opt/local/bin`, `~/.deno/bin`), then the login shell's `PATH`.

On the first start there is no copy yet: the app uses (3) while it downloads one in the background, and switches to the copy as soon as it is installed (the own copy is checked on every lookup; it is one file check). Deno is found as before, by the search in (3).

## Settings

One key in `[extractor]`, following the usual layers (built-in default, `settings.toml`, `settings.d/`, `hosts/<computer>.toml`, `settings.local.toml`):

```toml
[extractor]
# "nightly" (built-in default), "stable", or "off" (use neither the own copy nor its updates).
update = "nightly"
```

Changing the channel installs the other channel's latest build at the next check (within 15 s of the app starting). With `off`, the app goes back to the search in (3) and downloads nothing.

## Where it lives

`yt-dlp/` in the app's data folder, `~/Library/Application Support/<bundle id>/` (`bundle_id` in brand.toml), or in `$<PREFIX>_DATA_DIR` when that is set (the same prefix as `$<PREFIX>_CONFIG_DIR`). The settings folder stays yours; the app never writes to it.

| Path                     | What                                                                            |
| ------------------------ | ------------------------------------------------------------------------------- |
| `versions/<tag>.<time>/` | One unpacked build each: the current one and the one before it                  |
| `current`, `previous`    | Symbolic links into `versions/`, each swapped in one rename                     |
| `state.json`             | The installed builds (channel, tag, version, SHA-256) and the last update check |
| `run.lock`               | Held shared by every extractor run of the own copy; a swap takes it exclusively |
| `update.lock`            | Held by the one update that runs                                                |
| `failure`                | The time of the last failure that looks like a YouTube change                   |

## Updates

- **When:** at most once a day, in the background. Also right after a failure that looks like a YouTube change (the extractor failed, other than a bot check; or the server refused a stream before its first frame), at most once an hour. With no copy yet, at once, and again hourly while downloads fail.
- **What it asks:** one request to GitHub's releases API for the channel's latest release (`yt-dlp/yt-dlp-nightly-builds`, or `yt-dlp/yt-dlp` for stable). Only when its tag differs from the installed one does it download the release's `SHA2-256SUMS` and `yt-dlp_macos.zip`, from that release's own address only.
- **Verification:** the zip's SHA-256 must match its line in `SHA2-256SUMS`, and the digest the releases API reports when it gives one. Then it is unpacked into `versions/` and must answer `--version` there before it is used.
- **Swap:** `current` is replaced in one rename, only while no extractor run holds `run.lock` (a resolve or search in progress delays the swap, up to 10 minutes, then the next check tries again). The build before it stays as `previous`. If the new build does not answer `--version` through `current`, `previous` comes back and that tag is not installed again; a newer one is.
- **Never in the way:** the update runs as a child process (`vanflick yt-dlp update`) at Darwin's background priority (low CPU, disk and network priority), so a search or video is never blocked on it and none of its work stays in the app's memory. The extractor runs the build from its real folder (`versions/…`), so a swap never changes files under a running extractor.

## Status

`vanflick status` (and the socket's `status`) has `yt_dlp`: the path and how it was found, the version, the channel (when the own copy is in use), the `update` setting, the current and previous builds, the last check (`last_check_unix`, `last_check`, `last_check_reason`) and whether an update runs now. `vanflick yt-dlp status` prints the same from disk without the app; `vanflick yt-dlp update [--force]` checks now. The app logs each check in its `app.log` (`~/Library/Logs/<bundle id>/`).

## Choosing the build, 2026-12-08 (MacBook, Apple silicon)

yt-dlp publishes two standalone macOS builds: `yt-dlp_macos`, one file that unpacks itself into a temporary folder on every run, and `yt-dlp_macos.zip`, the same program as a folder. Measured with `packages/measure/src/run.ts` (wall time and the peak physical footprint of the process tree, sampled every 10 ms; the kernel's lifetime peak per process), nightly 2026.12.07.232651 against Homebrew's stable 2026.12.06:

| Run                                                      | One-file build                                                     | Folder build                                         | Homebrew                        |
| -------------------------------------------------------- | ------------------------------------------------------------------ | ---------------------------------------------------- | ------------------------------- |
| `--version`, wall time (5 runs, first run apart)         | 6.6 to 7.1 s, every run                                            | 7.3 s first run, then 0.21 to 0.25 s                 | 0.20 to 0.34 s                  |
| `--version`, peak footprint                              | 44.7 to 45.4 MB (two processes: 1.2 MB start-up + 43.5 to 44.9 MB) | 44.4 to 44.9 MB                                      | 41.1 to 41.7 MB                 |
| Local file, no network (`--enable-file-urls -J`), 3 runs | 7.1 to 7.4 s, 60.6 to 61.5 MB                                      | 0.49 to 0.52 s, 58.9 to 59.9 MB                      | 0.46 to 0.50 s, 57.1 to 59.3 MB |
| Search, 10 results (1 run)                               | not run                                                            | 1.0 s, 62.9 MB                                       | not run                         |
| Resolve, one video (1 run)                               | not run                                                            | 2.4 s; yt-dlp 118.3 MB, Deno 332.3 MB, tree 427.5 MB | not run                         |

- **Memory is the same** for both builds (within 1 MB), about 3 MB above Homebrew's Python. The one-file build adds a second, small start-up process.
- **Start time decides it:** the one-file build pays about 7 s on every run to unpack 37 MB and have macOS check the new files, which matches the 10 s extractor time recorded with the one-file build on a slower Mac (memory.md). The folder build pays that once, on its first run, which the update itself does (the `--version` check), so no search or video waits for it.
- **Disk:** 124 MB unpacked for the folder build against 37 MB; disk is secondary to memory and start time here.
- YouTube was asked as little as possible: the search and resolve were run only with the chosen build (2 lookups), and the earlier figures for the extractor's own peak during a resolve (113 to 114 MB, memory.md) stand in for Homebrew. Deno's share of a resolve does not depend on which yt-dlp build starts it.

## The app's own memory, 2026-12-08 (MacBook, Apple silicon)

The scheduler is one thread that reads two small files every 15 s; the update itself is a child process. Started under the PATH macOS gives an app, with no window, the same build idled at 13.3 and 13.5 MB with `extractor.update = "off"` (the thread ends at once) and at 13.3 and 13.5 MB with `"nightly"` and the own copy in use (two runs each, 25 s after start). Started the way the Dock starts it, the app downloaded, verified and installed nightly 2026.12.07.232651 in 15 s at background priority, and then played a freshly resolved YouTube video with the own copy at once: the extractor took 2.2 s, the first frames reached the display layer with no refusal and no retry, and 687 frames went to the display layer in the first 11.5 s (the screen was locked, so the window itself was not looked at).
