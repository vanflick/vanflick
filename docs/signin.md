# Signing in

**Off by default, and best left off:** a sign-in copied from Chrome has lasted minutes to hours (measured below). While it is off, nothing in the app speaks of it: Sign In, History and Watch Later are not in the menus, and the two lists are no MCP tools.

With `signin.enabled = true`, VanFlick uses your YouTube account for everything: each video is asked for with the account's cookie and goes into your YouTube history, and History and Watch Later can be listed. The risk to the account is in the README.

## Where the cookie is, and who may read it

The cookie is one entry in the macOS login Keychain. It is never in a file, a program's arguments, its environment, a log, the control socket or MCP. It moves only through pipes and sockets between two processes: into yt-dlp (`--cookies /dev/fd/3`) and, at installation, into the new build.

macOS ties an entry to the one build that stored it. For a program without an Apple developer certificate the entry holds the hash of that build, so every update is a stranger to it and macOS asks for the login password; a self-signed certificate does not change that ([`clientid.cpp`](https://github.com/apple-oss-distributions/Security/blob/main/securityd/src/clientid.cpp): "cannot positively classify this code, but it's signed"). Nor may another build replace the entry, and it can delete it only sometimes. So each build has an entry of its own, named after its hash, and never needs to touch another build's.

## Updates: the old build hands the sign-in over

`scripts/install-macos.sh` runs `vanflick signin hand-over <new app>` with the installed build, before it is replaced:

1. The old build reads its entry, which needs no question, starts the new build as `signin set`, and asks macOS whether that process runs the unchanged program at that path and is signed with VanFlick's identifier (and the same team, when the old build has one).
2. It writes the cookie into the new build's standard input. The new build stores it as its own and reads it back.
3. The new app is copied next to the old one and checked. Then the old build deletes its own entry and the new app takes its place. It does that before it moves: in tests macOS refused the deletion to the same build in another folder.

| When                                                                 | What happens                                                                                                                                                                          |
| -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The new build cannot store the cookie, or is not an unchanged build  | Nothing is installed, and the old build still has the sign-in. `--without-signin` installs anyway, without passing it on.                                                               |
| The new app cannot be put in place at the end                        | The old app comes back and the new build hands the sign-in back to it.                                                                                                                 |
| The installed build has no `hand-over` command (before January 2027) | The app is installed; the old entry stays. Sign in again in the app, which asks nothing. Otherwise macOS asks for your password once, at the next play; then the entry is the new build's own. |
| The installed build may not read the entry (an earlier build's)      | The same.                                                                                                                                                                             |
| The same build is installed again                                    | Nothing needs passing on.                                                                                                                                                             |

**The limit of that check.** Without an Apple certificate, anyone can sign a program with VanFlick's identifier. The check keeps the cookie from a wrong, damaged or swapped file, not from a program made to take it. Such a program would already have to run as you, and then it can also name itself as the extractor in a settings folder and be given the cookie. Only an Apple developer certificate, with further work on how the app is signed, would close that.

## Why a sign-in expires

YouTube renews some of a session's cookies as it is used. Three things end a stored one:

- **The renewed cookies were thrown away.** yt-dlp keeps the cookies YouTube sends it and writes them back when it ends. VanFlick read them and dropped them, so every play sent the cookies of the first day. Since January 2027 they replace the stored ones (`keep` in `signin.rs`). When two runs overlap, the first to end wins; when YouTube has signed the session out, the stored cookie stays as it was.
- **An open browser renews the session.** YouTube "rotates account cookies frequently on open YouTube browser tabs" ([yt-dlp](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies)), after which an exported copy is out of date. So the cookie has to come from a private window that is closed afterwards and was last on `youtube.com/robots.txt`. Sign In does that.
- **Google ties it to the browser.** Chrome can tie a session to the computer it was made on ([Device Bound Session Credentials](https://developer.chrome.com/docs/web-platform/device-bound-session-credentials)): "Sessions use short-lived cookies. When one of these cookies expires, Chrome proves possession of the private key before refreshing them." A copy has no such key, so it cannot be renewed. VanFlick does nothing against that. `signin browser` lists such sites under `tied_to_this_chrome`.

**Measured in January 2027, with Chrome on a Mac.** Chrome listed google.com and youtube.com as tied. Two of the cookies, `__Secure-1PSIDRTS` and `__Secure-3PSIDRTS`, were valid for 10 minutes; the other sign-in cookies for about a year. The account worked in the first minutes and was signed out when it was next used, within hours; at what moment in between it ended is not known. YouTube did that itself: to one plain request it answered 200, `LOGGED_IN: false`, no bot check, and deleted `LOGIN_INFO`, `SID`, `SAPISID` and the rest. VanFlick had kept the cookies renewed by the last signed-in run, also through an update. yt-dlp says "no longer valid" only when the sign-in cookies are gone after an answer, not when a 10-minute cookie has run out.

The tie is very likely the reason, but that is not proven: it was one measurement, and YouTube does not say why it ends a session. Others describe the same two cookies and the same end ([Brave](https://github.com/brave/brave-browser/issues/61847), [Tarn](https://github.com/rexsystems/tarn/pull/44)).

When a sign-in has expired, the line under the video's title says so and offers **Sign In…**.

## Sign In

The button under the title and **Sign In to YouTube…** in the app's menu start `vanflick signin browser`, a process of its own that ends with the sign-in, so the app keeps no memory for it (`browser.rs`).

1. It starts your installed Google Chrome a second time, with an empty profile in a folder only you can open, and one private window on Google's sign-in page. Your everyday Chrome and its profiles are not touched. Without Chrome it says so.
2. You sign in. VanFlick reads nothing on the page and fills in nothing but the address, when `signin.account` in your settings (or `--account`) has it.
3. When YouTube's signed-in page is there, the tab goes to `youtube.com/robots.txt`, the youtube.com cookies go into the Keychain, and the private window, that Chrome and its folder are gone. The next video plays with the account, without a restart.

It ends without changing anything when the window is closed, after 10 minutes (`--minutes`), and when Google refuses or asks whether this is a robot. While it is open, that Chrome takes commands on a port of this Mac only, as any Chrome started for debugging does; another program running on this Mac at that moment could use it.

`vanflick signin set` stores a cookie you export yourself. `status` and `remove` say and delete what is stored. None of these commands makes macOS ask anything.

## Playing with the account

yt-dlp asks YouTube as other clients when signed in, which offer fewer streams; it leaves out those that need a proof-of-origin token, and VanFlick makes none. So:

- **No stream that plays here:** the video is asked for once more without the account.
- **YouTube refuses the account's streams,** at the start or later (`docs/watchdog.md`): another stream of the same answer first, then a new answer without the account, at the same place.
- **A bot check** ends the play. Nothing is asked again.

The line under the title says what that means for your history. yt-dlp reports the view to YouTube while it asks for the streams, before the first of them is fetched, so a video whose streams are refused afterwards is in the history already, and the line says that. A replay within a few hours uses the addresses of the first play and is not reported again.

## Tests

`cargo test` has the rules. `moon run measure:signin` plays made-up videos in the running app, with a made-up account, Google and YouTube. The hand-over was tested on 2027-01-01 with dummy values in a throwaway keychain and macOS's questions switched off: three builds in a row, the same build twice, one that fails to store, one with another identifier, one changed after signing, a failure at the last step, and the build before this one.
