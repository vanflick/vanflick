#!/usr/bin/env bash
# Build the macOS app bundle around the release binary (the same binary the command line uses; nothing else runs):
#   target/release/<Display Name>.app/Contents/{Info.plist,MacOS/<command>,Resources/AppIcon.icns}
# Signs it with $CODESIGN_IDENTITY when set (a certificate in your keychain), otherwise ad hoc. Then screens the bundle
# for personal data. Usage: scripts/bundle.sh
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
field() { awk -F'"' -v k="$1" '$0 ~ "^"k" *=" {print $2}' brand.toml; }
name="$(field display_name)"
command="$(field command)"
bundle_id="$(field bundle_id)"
version="$(awk -F'"' '/^version *=/ {print $2; exit}' crates/player/Cargo.toml)"

scripts/build.sh

app="target/release/$name.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
sed -e "s/@DISPLAY_NAME@/$name/g" -e "s/@COMMAND@/$command/g" -e "s/@BUNDLE_ID@/$bundle_id/g" -e "s/@VERSION@/$version/g" \
  crates/player/macos/Info.plist.in >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" >/dev/null
cp "target/release/$command" "$app/Contents/MacOS/$command"
cp crates/player/macos/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"

identity="${CODESIGN_IDENTITY:--}"
codesign --force --sign "$identity" --identifier "$bundle_id" --timestamp=none "$app"
codesign --verify --strict "$app"

bun packages/checks/src/cli.ts pii artifacts "$app/Contents/Info.plist" "$app/Contents/MacOS/$command"
echo "bundled $app (signed: $([ "$identity" = - ] && echo ad hoc || echo "$identity"))"
