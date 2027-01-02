#!/usr/bin/env bash
# Install the app built by scripts/bundle.sh for the current user:
#   1. have the installed build pass the YouTube sign-in to the new one (docs/signin.md), so macOS asks for no password:
#      when the new build cannot store it, nothing is installed (--without-signin installs anyway, without passing it),
#   2. copy it to ~/Applications (replacing an older copy; quits a running one first),
#   3. link the command into ~/.local/bin, so the command line and the app are the same binary,
#   4. add it to the Dock once, at the end, keeping every existing Dock item and its order (--no-dock skips this),
#   5. start it again when a copy was running (or with --launch), always with a clean environment (launch-macos.sh).
# Usage: scripts/install-macos.sh [--no-dock] [--launch] [--without-signin]
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
field() { awk -F'"' -v k="$1" '$0 ~ "^"k" *=" {print $2}' brand.toml; }
name="$(field display_name)"
command="$(field command)"
bundle_id="$(field bundle_id)"
src="target/release/$name.app"
dest_dir="$HOME/Applications"
dest="$dest_dir/$name.app"
bin_dir="$HOME/.local/bin"
add_dock=1
launch=0
signin=1
for a in "$@"; do
  case "$a" in
    --no-dock) add_dock=0 ;;
    --launch) launch=1 ;;
    --without-signin) signin=0 ;;
    *) echo "install: unknown option $a" >&2; exit 2 ;;
  esac
done

[ -d "$src" ] || { echo "install: build the app first: scripts/bundle.sh" >&2; exit 1; }

# A running copy holds the old binary; ask it to quit through its own socket.
was_running=0
if [ -x "$dest/Contents/MacOS/$command" ]; then
  if "$dest/Contents/MacOS/$command" quit >/dev/null 2>&1; then
    launch=1
    was_running=1
  fi
  sleep 1
fi
mkdir -p "$dest_dir" "$bin_dir"

# The sign-in. macOS gives the stored cookie only to the build that stored it, so that build starts the new one and
# writes the cookie into its standard input; it never passes through this script. The old build keeps its own entry until
# the new app is ready to take its place.
handed=0
if [ "$signin" = 1 ] && [ -x "$dest/Contents/MacOS/$command" ]; then
  rc=0
  said="$("$dest/Contents/MacOS/$command" signin hand-over "$root/$src" 2>/dev/null)" || rc=$?
  why="$(printf '%s\n' "$said" | sed -n 's/^  "why": "\(.*\)",*$/\1/p; s/^  "error": "\(.*\)",*$/\1/p' | head -1)"
  case "$rc" in
    0)
      if [[ "$said" == *'"handed_over": true'* ]]; then
        handed=1
        echo "the new build has the YouTube sign-in"
      else
        echo "sign-in not passed on: $why"
      fi
      ;;
    2) echo "sign-in not passed on: the installed build is too old for it; if you were signed in, sign in again in the app" ;;
    *)
      echo "install: nothing was installed, because the sign-in could not be passed on: $why" >&2
      echo "install: the installed app still has it. To install anyway: scripts/install-macos.sh --without-signin" >&2
      [ "$was_running" = 0 ] || scripts/launch-macos.sh "$dest" >&2
      exit 1
      ;;
  esac
fi

# The new app is complete and checked before the old one goes, and the old one comes back, with its sign-in, if the last
# step fails. The old build deletes its entry before it moves: macOS refused it that from another folder (docs/signin.md).
staged="$dest_dir/.$name.new.app"
aside="$dest_dir/.$name.old.app"
rm -rf "$staged" "$aside"
ditto "$src" "$staged"
codesign --verify --strict "$staged"
if [ "$handed" = 1 ] && [[ "$("$staged/Contents/MacOS/$command" signin status 2>/dev/null)" == *'"stored": true'* ]]; then
  "$dest/Contents/MacOS/$command" signin remove --own >/dev/null 2>&1 || echo "note: the old build's own copy of the sign-in stays in the Keychain"
fi
if [ -d "$dest" ]; then mv "$dest" "$aside"; fi
if ! mv "$staged" "$dest"; then
  if [ -d "$aside" ]; then
    mv "$aside" "$dest"
    [ "$handed" = 0 ] || "$root/$src/Contents/MacOS/$command" signin hand-over "$dest" >/dev/null || echo "install: sign in again in the app" >&2
  fi
  echo "install: could not put the new app in place; the old one is back" >&2
  exit 1
fi
rm -rf "$aside"
ln -sfn "$dest/Contents/MacOS/$command" "$bin_dir/$command"
echo "installed $dest"
echo "linked $bin_dir/$command -> $dest/Contents/MacOS/$command"
case ":$PATH:" in *":$bin_dir:"*) ;; *) echo "note: $bin_dir is not on PATH" ;; esac

if [ "$add_dock" = 1 ]; then
  dock_apps="$(defaults read com.apple.dock persistent-apps 2>/dev/null || true)"
  if [[ "$dock_apps" == *"\"bundle-identifier\" = \"$bundle_id\""* ]]; then
    echo "already in the Dock"
  else
    url="file://$(python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1]))' "$dest")/"
    defaults write com.apple.dock persistent-apps -array-add \
      "<dict><key>tile-data</key><dict><key>file-data</key><dict><key>_CFURLString</key><string>$url</string><key>_CFURLStringType</key><integer>15</integer></dict><key>bundle-identifier</key><string>$bundle_id</string></dict><key>tile-type</key><string>file-tile</string></dict>"
    killall Dock
    echo "added to the end of the Dock"
  fi
fi

if [ "$launch" = 1 ]; then
  scripts/launch-macos.sh "$dest"
fi
