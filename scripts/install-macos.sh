#!/usr/bin/env bash
# Install the app built by scripts/bundle.sh for the current user:
#   1. copy it to ~/Applications (replacing an older copy; quits a running one first),
#   2. link the command into ~/.local/bin, so the command line and the app are the same binary,
#   3. add it to the Dock once, at the end, keeping every existing Dock item and its order (--no-dock skips this),
#   4. start it again when a copy was running (or with --launch), always with a clean environment (launch-macos.sh).
# Usage: scripts/install-macos.sh [--no-dock] [--launch]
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
for a in "$@"; do
  case "$a" in
    --no-dock) add_dock=0 ;;
    --launch) launch=1 ;;
    *) echo "install: unknown option $a" >&2; exit 2 ;;
  esac
done

[ -d "$src" ] || { echo "install: build the app first: scripts/bundle.sh" >&2; exit 1; }

# A running copy holds the old binary; ask it to quit through its own socket.
if [ -x "$dest/Contents/MacOS/$command" ]; then
  if "$dest/Contents/MacOS/$command" quit >/dev/null 2>&1; then
    launch=1
  fi
  sleep 1
fi
mkdir -p "$dest_dir" "$bin_dir"
rm -rf "$dest"
ditto "$src" "$dest"
codesign --verify --strict "$dest"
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
