#!/usr/bin/env bash
# An extractor for long tests that asks YouTube exactly once: the first call runs yt-dlp and keeps its answer, and every
# later call returns that answer without asking again, for as long as the stream addresses in it stay valid. When they
# are about to expire it fails instead of asking again, and when YouTube asks to confirm that this is not a bot it
# leaves a BOTCHECK file and fails (the test driver stops; nothing routes around the check). A failed first lookup is not
# retried either. Point a settings folder at it for the test:
#   [extractor]
#   command = "<repo>/scripts/extractor-once.sh"
# EXTRACTOR_ONCE_DIR: where the answer and the lookup log are kept (default: $TMPDIR/extractor-once; delete it after the
# test, since the answer holds stream addresses). EXTRACTOR_ONCE_REAL: the real extractor (default: yt-dlp on PATH).
# The earlier soak's cache read the expiry with `grep | head -1` under pipefail: head closed the pipe, grep failed, the
# expiry read as 0 and every run asked YouTube again (three lookups instead of one). The expiry is now read once, from
# the JSON, when the answer is stored.
set -euo pipefail
dir="${EXTRACTOR_ONCE_DIR:-${TMPDIR:-/tmp}/extractor-once}"
real="${EXTRACTOR_ONCE_REAL:-yt-dlp}"
mkdir -p "$dir"
chmod 700 "$dir"

if [ -s "$dir/answer.json" ]; then
  expires=$(cat "$dir/expires")
  if [ "$expires" -ne 0 ] && [ "$expires" -le "$(($(date +%s) + 300))" ]; then
    echo "extractor-once: the stored answer expires within 5 minutes; not asking again" >&2
    exit 3
  fi
  printf '%s reused\n' "$(date -u +%FT%TZ)" >>"$dir/lookups.log"
  cat "$dir/answer.json"
  exit 0
fi
if [ -e "$dir/asked" ]; then
  echo "extractor-once: the one lookup was made and failed; not asking again" >&2
  exit 4
fi
: >"$dir/asked"
printf '%s lookup\n' "$(date -u +%FT%TZ)" >>"$dir/lookups.log"

rc=0
"$real" "$@" >"$dir/answer.tmp" 2>"$dir/stderr.txt" || rc=$?
cat "$dir/stderr.txt" >&2
if grep -qiE "not a bot|confirm you|sign in to confirm" "$dir/stderr.txt"; then
  : >"$dir/BOTCHECK"
fi
if [ "$rc" -ne 0 ]; then
  rm -f "$dir/answer.tmp"
  exit "$rc"
fi

# The earliest expire= of the chosen streams' addresses (seconds since 1970); 0 when there is none (no expiry).
expires=0
expires=$(/usr/bin/python3 -I -c '
import json, sys, urllib.parse
d = json.load(open(sys.argv[1]))
fmts = d.get("requested_formats") or [d]
exp = [int(v[0]) for f in fmts for k, v in urllib.parse.parse_qs(urllib.parse.urlsplit(f.get("url") or "").query).items() if k == "expire"]
print(min(exp) if exp else 0)
' "$dir/answer.tmp")
printf '%s\n' "$expires" >"$dir/expires"
mv "$dir/answer.tmp" "$dir/answer.json"
cat "$dir/answer.json"
