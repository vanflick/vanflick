#!/usr/bin/env bash
# The clips for the jump test (packages/measure/src/jumps.ts), from Big Buck Bunny (scripts/fixtures.sh): sound and
# picture in files of their own with the index in front, as YouTube serves them: WebM (VP9, Opus) and fragmented MP4
# (H.264, AAC). Needs ffmpeg.
#   scripts/jump-clips.sh [<fixtures dir>] [<out dir>]     (default: fixtures, fixtures/jumps; not committed)
# # PROCESS-STORM-OK: one encoder at a time.
set -euo pipefail
in="$(cd "${1:-fixtures}" && pwd)"
out="${2:-fixtures/jumps}"
mkdir -p "$out"
cd "$out"
ff() { ffmpeg -nostdin -v error -y "$@"; }
dash=(-movflags "+dash+frag_keyframe+empty_moov+default_base_moof+global_sidx" -f mp4)
# Sound in fragments of 10 s.
sound=(-c:a aac -b:a 128k -movflags "+dash+empty_moov+default_base_moof+global_sidx" -frag_duration 10000000 -f mp4)
[ -f v.webm ] || ff -i "$in/bbb-1080p60-vp9.webm" -map 0:v -c copy -cues_to_front 1 v.webm
[ -f a.webm ] || ff -i "$in/bbb-1080p60-vp9.webm" -map 0:a -c copy -cues_to_front 1 a.webm
[ -f v.mp4 ] || ff -i "$in/bbb-1080p60-h264.mp4" -map 0:v -c copy "${dash[@]}" v.mp4
[ -f a.m4a ] || ff -i "$in/bbb-1080p60-h264.mp4" -map 0:a "${sound[@]}" a.m4a
# 4K with a keyframe every 5 s, as YouTube's: a part of it, scaled up.
part=(-ss 60 -t 200 -i "$in/bbb-1080p60-vp9.webm")
[ -f v4k.mp4 ] || ff "${part[@]}" -vf scale=3840:2160 -an -c:v h264_videotoolbox -b:v 15M -g 300 "${dash[@]}" v4k.mp4
[ -f a4k.m4a ] || ff "${part[@]}" -vn "${sound[@]}" a4k.m4a
