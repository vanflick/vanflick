# Open in Chrome

Opens the video's YouTube page in your everyday Google Chrome, at the second where the video is, and pauses VanFlick first, so two sounds never play together. Useful for what needs your account: the history, a like, a comment.

- **Where:** the button at the right end of the bar over the picture, a right-click on the picture or on a row of the table, "Open in Chrome" in the Playback menu (⌘O), and `vanflick open-in-browser [<link or id>]` (the socket and MCP: `open_in_browser`).
- **The place:** the video in the video window opens where it is. A row of the table opens where the watched list says that it was stopped ([watched.md](watched.md)). A video that is over, and a live stream, open without a place.
- **A video that is still loading** cannot be paused yet, so it is stopped and its window closes.
- **Files and plain media links** have no page; then there is no button, and the menu item is grey.

## The right profile

A YouTube history belongs to an account, and each Chrome profile has its own. Name yours by the address of its account:

```toml
[browser]
chrome_profile_email = "name@example.com"
```

VanFlick reads Chrome's own list of profiles (the file `Local State` in Chrome's data folder; it never writes to it), finds the profile signed in with that address, and opens the page there. When several have it, the one used last counts.

- **No profile has the address,** or the list cannot be read: nothing is opened, the video plays on, and the window says why. It never opens in a wrong profile.
- **Without the setting** Chrome opens the page in the profile you used last.

## Another browser

`browser.app` takes `"chrome"` (the default), `"default"` for the system's default browser, or another browser's name or path, such as `"Firefox"`. The menus then say "Open in Firefox". When Chrome is not installed, the default browser is used and the window says so. `chrome_profile_email` is for Chrome only.

## How it is opened

With macOS's own `open`, as any link: no browser is controlled, no extension is used and no cookie is read. `elsewhere.rs` has it.

- Without a profile: `open -a "Google Chrome" <page>`.
- With one: `open -n -a "Google Chrome" --args --profile-directory=<folder> <page>`. That starts Chrome a second time, which hands the page to the running Chrome and ends. Without `-n`, a running Chrome gets only the link and not the profile. Others found the same ([WhichProfile](https://github.com/arverma/WhichProfile), [chowser](https://github.com/bsreeram08/chowser/pull/55), which tested it on macOS 26.5 with three profiles).
- A second later VanFlick lets Chrome come to the front, unless you have gone to another app.

## Tests

`cargo test` has the choice of browser and profile. `bun packages/measure/src/open-in-chrome.ts --bin target/debug/vanflick --clips fixtures/shapes` tests the rest in the running app with a stand-in for Chrome and a made-up list of profiles. It was not tested with a real Chrome: whether the page comes as a tab or in a new window is Chrome's own choice.
