#!/usr/bin/env bash
# The clips for the sound-language test (packages/measure/src/audio-language.ts), made here, so nothing is downloaded:
# a moving test picture as YouTube serves it, apart from the sound (VP9 1080p30 and 720p30), the same sound length in
# three "languages" told apart by their tone (Opus, and the original in AAC too), a single 360p stream with the original
# sound, and the picture alone in one file.
#   scripts/language-clips.sh [<out dir>]     (default: fixtures/language, which is not committed)
# # PROCESS-STORM-OK: two video encoders at a time, three threads each.
set -euo pipefail
out="${1:-fixtures/language}"
mkdir -p "$out"
cd "$out"
len=90
ff() { ffmpeg -nostdin -v error -y "$@"; }
tone() { # <name> <hertz> <codec and its flags...>
  local name="$1" hz="$2"
  shift 2
  [ -f "$name" ] || ff -f lavfi -i "sine=f=$hz:r=48000:d=$len" -ac 2 "$@" -b:a 96k "$name"
}
tone en.webm 440 -c:a libopus
tone en.m4a 440 -c:a aac -movflags +faststart
tone it.webm 660 -c:a libopus
tone ml.webm 880 -c:a libopus
picture() { # <height>
  [ -f "v$1.webm" ] || ff -f lavfi -i "testsrc2=s=$(($1 * 16 / 9))x$1:r=30:d=$len" -pix_fmt yuv420p -c:v libvpx-vp9 -b:v 3M -g 60 \
    -deadline realtime -cpu-used 8 -row-mt 1 -threads 3 "v$1.webm"
}
picture 1080 &
a=$!
picture 720 &
b=$!
wait "$a"
wait "$b"
[ -f single.mp4 ] || ff -f lavfi -i "testsrc2=s=640x360:r=30:d=$len" -i en.m4a -pix_fmt yuv420p -c:v libx264 -preset veryfast -threads 3 \
  -c:a copy -movflags +faststart single.mp4
