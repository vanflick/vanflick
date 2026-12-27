#!/usr/bin/env bash
# The clips for the video window's test (packages/measure/src/video-window.ts), made here, so nothing is downloaded: a
# moving test picture with a quiet tone, wide (1280×720), the same shape at a lower quality (854×480) and tall like a
# Short (608×1080). Needs ffmpeg with libx264.
#   scripts/shape-clips.sh [<out dir>]     (default: fixtures/shapes, which is not committed)
# # PROCESS-STORM-OK: one encoder at a time, four threads.
set -euo pipefail
out="${1:-fixtures/shapes}"
mkdir -p "$out"
cd "$out"
clip() { # <name> <size>
  [ -f "$1.mp4" ] || ffmpeg -nostdin -v error -y -f lavfi -i "testsrc2=s=$2:r=30:d=120" -f lavfi -i "sine=f=440:r=48000:d=120" \
    -pix_fmt yuv420p -c:v libx264 -preset veryfast -g 60 -threads 4 -c:a aac -b:a 64k -ac 2 -movflags +faststart "$1.mp4"
}
clip wide 1280x720
clip low 854x480
clip tall 608x1080
