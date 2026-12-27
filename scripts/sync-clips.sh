#!/usr/bin/env bash
# The clips for the sound-and-picture test (packages/measure/src/avsync.ts): 200 s of black with a white flash (0.1 s)
# and a tone (0.1 s) that start together every two seconds, from 0. Each marker says which one it is, so a sound that
# plays another part of the clip is not taken for one in step: marker k's tone is 400 + 40k Hz, and the lower half of its
# flash has seven blocks, one per bit of k (white: 1). Sound and picture apart (as YouTube serves
# them) and together, VP9 with Opus and H.264 with AAC, at 30 and 60 fps. Made here, so nothing is downloaded.
#   scripts/sync-clips.sh [<out dir>]     (default: fixtures/sync, which is not committed). About a minute.
# # PROCESS-STORM-OK: two encoders at a time, three threads each.
set -euo pipefail
out="${1:-fixtures/sync}"
mkdir -p "$out"
cd "$out"
len=200
ff() { ffmpeg -nostdin -v error -y "$@"; }
tone="if(lt(mod(t,2),0.1),0.6*cos(2*PI*(400+40*floor(t/2))*mod(t,2)),0)"
tone_src=(-f lavfi -i "aevalsrc='$tone|$tone':s=48000:d=$len")
[ -f a.webm ] || ff "${tone_src[@]}" -c:a libopus -b:a 128k a.webm
[ -f a.m4a ] || ff "${tone_src[@]}" -c:a aac -b:a 128k a.m4a
video() { # <fps> <height>
  local v="color=c=black:s=$(($2 * 16 / 9))x$2:r=$1:d=$len"
  v+=",drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='lt(mod(t+0.001,2),0.1)'"
  local bit
  for bit in 0 1 2 3 4 5 6; do
    v+=",drawbox=x=iw*$bit/7:y=ih/2:w=iw/7:h=ih/2:color=black:t=fill"
    v+=":enable='eq(mod(floor((t+0.001)/2/pow(2,$bit)),2),0)'"
  done
  [ -f "v$1-$2.webm" ] || ff -f lavfi -i "$v" -pix_fmt yuv420p -c:v libvpx-vp9 -b:v 0 -crf 40 -g $(($1 * 2)) \
    -deadline realtime -cpu-used 8 -threads 3 "v$1-$2.webm"
  [ -f "v$1-$2.mp4" ] || ff -f lavfi -i "$v" -pix_fmt yuv420p -c:v libx264 -preset veryfast -g $(($1 * 2)) -threads 3 "v$1-$2.mp4"
}
for h in 720 360; do
  video 30 "$h" &
  a=$!
  video 60 "$h" &
  b=$!
  wait "$a"
  wait "$b"
done
for f in 30 60; do
  ff -i "v$f-720.webm" -i a.webm -c copy "vp9-$f.webm"
  ff -i "v$f-720.mp4" -i a.m4a -c copy "h264-$f.mp4"
done
