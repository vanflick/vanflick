#!/usr/bin/env bash
# The test fixture: Big Buck Bunny (Blender Foundation, CC BY 3.0, https://peach.blender.org) at 1080p60, from the
# Blender Foundation's own download server, in the three codecs the player tests use. The player's long and sleep tests
# play these local files, so they send no requests to YouTube.
#   scripts/fixtures.sh [<out dir>]     (default: fixtures/, which is not committed)
# The original is H.264 High 1080p60 with MP3 audio: the H.264 file keeps its video as it is, and VP9 (libvpx) and AV1
# (SVT-AV1) are encoded from it; all three get 128 kb/s Opus stereo audio, like YouTube's format 251. Needs ffmpeg with
# libvpx, libsvtav1 and libopus. Blender publishes no checksum for this file, so the archive's SHA-256 is pinned here
# (first download, 2026-12-06) and the archive's own CRCs are tested.
set -euo pipefail
out="${1:-fixtures}"
url=https://download.blender.org/demo/movies/BBB/bbb_sunflower_1080p_60fps_normal.mp4.zip
sha=68c456673409f8df09b80d0afe29ecb38ef110551fa8a93c83e54a96ebdaec78
mkdir -p "$out"
cd "$out"
zip="${url##*/}"
src="${zip%.zip}"
if [ ! -f "$src" ]; then
  [ -f "$zip" ] || curl -fSL --proto =https -o "$zip" "$url"
  echo "$sha  $zip" | shasum -a 256 -c -
  unzip -tq "$zip"
  unzip -oq "$zip" "$src"
fi
opus=(-c:a libopus -b:a 128k -ac 2)
[ -f bbb-1080p60-h264.mp4 ] || ffmpeg -nostdin -v error -y -i "$src" -map 0:v:0 -map 0:a:0 -c:v copy "${opus[@]}" bbb-1080p60-h264.mp4
[ -f bbb-1080p60-vp9.webm ] || ffmpeg -nostdin -v error -y -i "$src" -map 0:v:0 -map 0:a:0 -c:v libvpx-vp9 -b:v 4M -crf 31 \
  -row-mt 1 -tile-columns 2 -deadline good -cpu-used 4 -g 120 "${opus[@]}" bbb-1080p60-vp9.webm
[ -f bbb-1080p60-av1.webm ] || ffmpeg -nostdin -v error -y -i "$src" -map 0:v:0 -map 0:a:0 -c:v libsvtav1 -preset 8 -crf 35 \
  -g 120 -pix_fmt yuv420p "${opus[@]}" bbb-1080p60-av1.webm
shasum -a 256 bbb-1080p60-*
