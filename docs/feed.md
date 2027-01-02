# New Videos

The videos of the channels you subscribed to in VanFlick, newest first, from each channel's public feed (the one feed readers use). No account, no cookie, no yt-dlp. One file per channel in `channels.d/` of your settings folder; `vanflick add channel` writes them.

It is asked for when you choose New Videos (⌘N), click VanFlick in the Dock with no link copied while it is listed or nothing is, or run `vanflick feed`. Never by a timer, with the one exception below.

## When YouTube does not answer

On 1 January 2027 YouTube answered every one of 62 channels' feeds with error 503. Then:

- **The last good list stays.** What each channel's feed gave when it last loaded is kept in `new-videos.json` in the app's data folder (ids, titles, channel names and dates, about 15 videos per channel), so the list is there after opening the app again too. It is read only when a feed fails.
- **It says so.** "New videos could not be loaded: YouTube answered with error 503. Listed are those from 22:10. Next try at 23:56." When only some channels fail, the others are new, those keep what they had, and the line under the table counts them. `vanflick feed` gives the time as `kept_from`.
- **It does not hammer.** Four channels are asked at a time. When all four fail with no connection, no answer in time, or an error that is YouTube's own (403, 429, 5xx), the rest is not asked.
- **It asks again by itself,** after 5, 15 and 45 minutes, 2 hours and 6 hours, then no more until you choose New Videos. Only the channels that failed are asked, and only while New Videos is listed and the window is open. A channel that is gone (404) is not asked again, unless all failed. A thread sleeps until then; there is none otherwise.
- **Your place stays.** A list with the same videos is left as it is. When there are new ones, what you selected stays selected.

## Tests

`cargo test` has the rules. `bun packages/measure/src/feed-outage.ts --bin target/debug/vanflick` plays the outage in the running app, with 62 made-up channels and pauses of seconds, and counts what is asked. YouTube is never asked.
