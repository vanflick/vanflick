#!/usr/bin/env bash
# Wire this repo's hooks (scripts/hooks/*) into git as config-based hooks (git 2.54+), which run beside any hooks
# you already have instead of replacing them. Run once per clone: `moon run repo:hooks`.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ver="$(git --version | awk '{print $3}')"
major="${ver%%.*}"; rest="${ver#*.}"; minor="${rest%%.*}"
if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -lt 54 ]; }; then
  echo "install-hooks: git $ver is older than 2.54, which ignores config-based hooks. Install a newer git (for example from Homebrew) and run this again." >&2
  exit 1
fi
for event in pre-commit commit-msg pre-push; do
  name="repo-gate-$event"
  git config --local "hook.$name.event" "$event"
  git config --local "hook.$name.command" "scripts/hooks/$event"
done
echo "install-hooks: repo hooks wired for pre-commit, commit-msg and pre-push (git config --local --get-regexp '^hook\\.')"
