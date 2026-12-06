#!/usr/bin/env bash
# Release build of the app, with the build machine's paths remapped out of the binary, then the PII screen on it.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$root=."
cargo build --release -p player
bin="target/release/$(awk -F'"' '/^command/ {print $2}' brand.toml)"

# Run with either GStreamer: the official GStreamer.framework (preferred when both are installed, because it carries its
# own GLib) or Homebrew's. The GStreamer and GLib libraries are loaded through @rpath, searched in that order.
# The rewrite works on a copy that replaces the binary in one step, so two builds running at once (moon runs build and
# bundle in parallel) never edit the same file.
framework_lib=/Library/Frameworks/GStreamer.framework/Versions/1.0/lib
out="$bin"
bin="$(mktemp "$out.XXXXXX")"
cp "$out" "$bin"
chmod 755 "$bin"
brew_lib="$(brew --prefix 2>/dev/null || echo /opt/homebrew)/lib"
changes=()
while read -r dep; do
  case "$dep" in
  /opt/*/lib/lib*.dylib | /usr/local/*/lib/lib*.dylib | "$framework_lib"/lib*.dylib)
    name="${dep##*/}"
    case "$name" in libgst* | libglib-* | libgobject-* | libgio-* | libgmodule-* | libintl.*) changes+=(-change "$dep" "@rpath/$name") ;; esac
    ;;
  esac
done < <(otool -L "$bin" | awk 'NR > 1 {print $1}')
if [ "${#changes[@]}" -gt 0 ]; then
  install_name_tool "${changes[@]}" "$bin" 2>/dev/null
fi
for rp in "$framework_lib" "$brew_lib"; do
  otool -l "$bin" | grep -q "path $rp " || install_name_tool -add_rpath "$rp" "$bin" 2>/dev/null
done
codesign --force --sign - "$bin" 2>/dev/null
if otool -L "$bin" | awk 'NR > 1 {print $1}' | grep -v '^@rpath/' | grep -qE '/lib(gst|glib-|gobject-|gio-|gmodule-|intl)'; then
  echo "build: a GStreamer or GLib library is still linked by absolute path" >&2
  rm -f "$bin"
  exit 1
fi
mv -f "$bin" "$out"
bin="$out"
bun packages/checks/src/cli.ts pii artifacts "$bin"
echo "built $bin"
