# The watched list

Every YouTube video played in VanFlick, last watched first: title, channel, length, the language of its sound, where it stopped, how much of it was seen, when, and how often. It is VanFlick's own list. It has nothing to do with the YouTube account or its history, and needs neither.

**It stays on this Mac.** Nothing of it is sent anywhere, and no log names a video of it. Showing the list asks YouTube nothing either: the details of its rows (views, likes) come only from the table's cache, so a cell that is not in it shows `?`.

## In the window

- **Watched** (⌘Y) in the app's menu lists it in the results table, with the same sorting, filter, columns, copying and views ([table.md](table.md)). The last 500 are listed; `vanflick watched --offset` gives older ones.
- **A double-click or Return goes on where the video stopped,** in this list and in every other one, and so does a copied link with no start time of its own when you click VanFlick in the Dock. A finished video, and one stopped in its first 10 seconds, starts at the beginning.
- **A right-click on a row** has "Play from 12:34", "Play from the Beginning", "Open in Chrome" and "Remove from Watched" (of all selected rows, when the row is one of them).
- **Search results and New Videos know it too:** switch on the column "% Watched", "Stopped at", "Last watched", "Watched", "Finished" or "Times", or filter with `is:watched`, `!is:watched` or `percent>50`.
- **Remember Watched Videos** in the app's menu switches it off and on. While it is off nothing new is written and the list stays as it is.
- **Clear Watched List…** asks, then deletes the file.

## What counts

- **Watched:** 10 seconds of playing, added up. Paused time and jumps do not count. A video shorter than that counts at its end.
- **Finished:** stopped within the last 5 percent, but at least the last 30 seconds and at most the last 3 minutes. Of a video under 2 minutes only the last 5 percent, or half of a one-minute video would be "the end".
- **Times:** playing it again counts once more, and so does starting over after the end. Going on after a pause, a change of quality or a player that stopped does not.
- **Live streams** are listed without a place. Files on this Mac and plain media links are not listed.

## Settings and command line

```toml
[watched]
remember = true   # until you switch it in the menu
keep_days = 0     # remove entries last watched more than this many days ago; 0: no limit
```

| Command | |
| --- | --- |
| `vanflick watched [--limit n] [--offset n]` | The list as JSON, also when the app does not run |
| `vanflick watched --show` | In the window |
| `vanflick watched remove <id or link>...` | Takes entries out |
| `vanflick watched clear` | Deletes the list, without a question |
| `vanflick play <link> --resume` | Goes on where it stopped; without `--resume` a command starts at the beginning |
| `vanflick options --remember-watched on\|off` | The switch |

The socket and MCP have the same as `watched` (`action`: `list`, `remove`, `clear`), `play` with `resume`, and `options`.

## How it is kept

`watched.sqlite` in the app's data folder, in macOS's own SQLite like the table's cache beside it, but a file of its own: clearing the cache leaves it alone, and only your user can read it. An entry is written when the video counts as watched, then at most every 10 seconds while it plays, and at a pause, the end, a stop and quitting. So a crash loses at most about 10 seconds. Each write opens the file and closes it again. Removed entries are overwritten in the file, not only marked as free.

`resume_s` in `status` is something else: the place from which a video goes on whose player process died. That continues the same showing and does not count again.

## What it costs

M1 Mac mini, macOS 26.7.2, a 720p H.264 file, `watched.ts --cost`, two runs each; the processor in percent of one core, of the app alone.

| | App memory | Processor |
| --- | --- | --- |
| Playing, before this list existed | 17.3 to 18.3 MB | 0.13 to 0.14 % |
| Playing, remembering off | 17.4 to 17.5 MB | 0.13 to 0.14 % |
| Playing, remembering on | 18.2 MB | 0.18 % |
| 20 search results, the list empty | 24.1 to 24.2 MB | |
| 20 search results, 20,000 entries on disk | 24.3 to 24.4 MB | |
| The list in the window, 500 rows | 27.3 MB | 0.08 to 0.09 % |

The lower numbers of the first row are the first video after the start and the higher ones the second, which is how "off" and "on" were measured, so the list itself adds about 0.05 percent of a core and at most 0.3 MB. 20,000 entries are 2.6 MB on disk, and the last 500 of them are in the window after 0.1 s. How far a video was watched is a number, not a red line in the row: a line would have to be drawn again with every row.

## Tests

`cargo test` has the rules. `bun packages/measure/src/watched.ts --bin target/debug/vanflick --clips fixtures/shapes` plays local clips in the running app.
