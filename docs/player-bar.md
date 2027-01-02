# The bar over the picture

At the bottom of the picture, in the style of YouTube on the web: a line from side to side with the played part red, the loaded part light grey and the rest translucent, and under it play/pause, the sound and the time ("1:05 / 10:34"), with Open in Chrome at the right end.

- **When it shows:** while the pointer moves over the picture, while it rests on the bar, and while the video is paused or over. Not while a video is still loading. 3 seconds after the last movement it fades, together with the pointer. It lies over the picture, which keeps its size and place, also in full screen, where it goes from side to side of the screen when the video has black bars. It looks the same in light and dark mode.
- **The line:** under the pointer it grows, a red dot shows the position, and a label says the time there. A click jumps; dragging moves the dot and the time, and the video jumps once, when you let go. The video stays paused if it was. The keys ([windows.md](windows.md)) work as before.
- **Chapters:** when yt-dlp's answer for the video has them, the line has a gap between two chapters and the label has the chapter's name. No request is made for them.
- **The sound:** the button mutes and unmutes. Under the pointer a slider for the volume opens beside it.
- **Open in Chrome** opens the page on YouTube at this place and pauses the video ([open-in-chrome.md](open-in-chrome.md)). Under the pointer a label says so. Not for files and plain links, which have no page, and not in windows under 200 points.
- **The grey part** is what a jump needs no request for ([jumps.md](jumps.md)); for a file on this Mac, all of it.
- **Live streams** say "Live" instead of a time, the line is full, and a click on it does nothing.
- **Small windows** show the position without the length, or only the play button, when there is no room.
- **VoiceOver** has a slider "Position" ("1 minute, 5 seconds of 10 minutes, 34 seconds, Opening"; a step is 5 seconds), play/pause, the sound button, a volume slider and Open in Chrome, also while the bar is hidden.
- A right-click on it opens the Playback menu, as on the picture. A click or double-click on it is never one on the picture, and it does not take the keyboard.

## How it is built

`bar.m`: one view over the picture in the app's window, with Core Animation layers in it, all drawn in code. No picture, no web view, no further process. The player tells the app on its standard output where the video is and what is loaded about once a second, which it did before for the position alone, and the state when it changes. Shown while the video plays, the bar draws itself four times a second. Hidden, its layers are out of the window, there is no timer, and what the player says is only noted.

The look follows YouTube's own style sheet for its player as it was on 2027-01-02: margins of 12 points, a red of `#ff0033` that turns pink at the end, the loaded part white at 40 % and the rest at 20 %, and a dot of 12 points that grows under the pointer. The shapes of the buttons are our own. YouTube's present player has no dark gradient, but a round grey ground behind each button; the gradient was asked for here.

## What it costs

Measured on an M1 Mac mini (macOS 26.7.2) while a 1080p60 VP9 file plays, with `packages/measure/src/player-bar.ts --cost <file>`, two runs each; the processor is in percent of one core. WindowServer, the part of macOS that puts all windows on the screen, varies by about 4 points between runs by itself.

| | App memory | Player memory | App processor | Player processor | WindowServer |
| --- | --- | --- | --- | --- | --- |
| Before the bar was built | 17.3 to 17.8 MB | 17.6 to 17.8 MB | 0.1 % | 13.9 to 14.2 % | 26.4 to 27.7 % |
| Hidden | 17.0 to 17.4 MB | 17.2 to 17.8 MB | 0.1 % | 13.7 to 14.0 % | 25.7 to 27.4 % |
| Shown, the pointer still | 17.3 to 17.7 MB | 17.2 to 17.3 MB | 0.7 % | 13.8 to 14.0 % | 29.6 to 32.6 % |
| Shown, the pointer moving | 17.8 to 18.2 MB | 17.2 to 17.3 MB | 1.2 to 1.3 % | 13.5 to 13.8 % | 30.7 % |
| Hidden again | 17.9 to 18.3 MB | 17.3 to 17.4 MB | 0.1 % | 13.6 to 13.9 % | 26.5 to 28.5 % |

So a hidden bar costs nothing that can be measured. Shown, it costs about half a percent of a core in the app and about 3 points in WindowServer, and after the first showing the app keeps about 1 MB.

## No preview pictures

YouTube shows a small picture over the pointer. Not built, since it costs network and memory. The pictures come as sheets ("storyboards") that yt-dlp lists in the answer the player asks for anyway. An estimate for a 10-minute video with a picture every 5 seconds, from sheets of those two sizes made from Big Buck Bunny (YouTube's own files were not fetched):

| | Requests | Download, if the pointer goes over the whole line | Memory for one sheet on show |
| --- | --- | --- | --- |
| 320 x 180 pictures, 9 on a sheet | up to 14 | about 1 MB (75 KB each) | 2 MB |
| 160 x 90 pictures, 25 on a sheet | up to 6 | about 0.3 MB (56 KB each) | 1.4 MB |

Fetched only when the pointer rests on the line and with one sheet kept, that is 1.4 to 2 MB more in the app while the bar is in use, nothing while it is not, and one more kind of request to YouTube. A longer video has more sheets, not larger ones.
