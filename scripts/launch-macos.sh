#!/usr/bin/env bash
# Start the installed app with a clean environment, and prove it reached the app clean.
#
# `open` hands the caller's environment to the app. Started from an agent's or a terminal's shell, the app inherited
# that shell's proxy variables (HTTPS_PROXY pointing at a local proxy that was gone a minute later) and every search
# failed. The app now ignores them unless network.proxy = "env" (docs/network.md), but tests and installs must still
# start it the way the Dock does: `env -i HOME USER open -a`. After the launch the app's own environment (ps eww) must
# hold no proxy variable; otherwise the app is quit again and this fails.
#
# A copy that already runs is checked the same way: kept when clean, quit and started again when not.
# Usage: scripts/launch-macos.sh [<path to the .app>]   (default: ~/Applications/<Display Name>.app)
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
field() { awk -F'"' -v k="$1" '$0 ~ "^"k" *=" {print $2}' brand.toml; }
name="$(field display_name)"
command="$(field command)"
app="${1:-$HOME/Applications/$name.app}"
exe="$app/Contents/MacOS/$command"
[ -x "$exe" ] || { echo "launch: no app at $app (moon run player:install)" >&2; exit 1; }

# The app's process id from its own status, or nothing when it does not answer.
app_pid() {
  local out
  out="$("$exe" status 2>/dev/null)" || return 0
  printf '%s\n' "$out" | sed -n 's/^  "pid": \([0-9][0-9]*\).*/\1/p'
}

# The proxy variables in a process's environment, one name per line (none: empty). Any case, and the app's own private
# copy (<PREFIX>_INHERITED_PROXY) too.
proxy_vars() {
  ps eww -o command= -p "$1" | tr ' ' '\n' | grep -Eio '^[A-Za-z_]*_proxy=' | sed 's/=$//' || true
}

pid="$(app_pid)"
if [ -n "$pid" ]; then
  found="$(proxy_vars "$pid")"
  if [ -z "$found" ]; then
    echo "launch: $name already runs (pid $pid) with no proxy variable in its environment"
    exit 0
  fi
  echo "launch: $name runs (pid $pid) with $(echo "$found" | paste -sd, -) in its environment; starting it again clean"
  "$exe" quit >/dev/null 2>&1 || true
  for _ in $(seq 1 50); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
fi

env -i HOME="$HOME" USER="$USER" /usr/bin/open -a "$app"

pid=""
for _ in $(seq 1 100); do
  pid="$(app_pid)"
  [ -n "$pid" ] && break
  sleep 0.2
done
[ -n "$pid" ] || { echo "launch: $name did not answer on its socket within 20 s" >&2; exit 1; }

found="$(proxy_vars "$pid")"
if [ -n "$found" ]; then
  echo "launch: $name (pid $pid) still has $(echo "$found" | paste -sd, -) in its environment; quitting it" >&2
  "$exe" quit >/dev/null 2>&1 || true
  exit 1
fi
echo "launch: $name runs (pid $pid); its environment has no proxy variable (ps eww)"
