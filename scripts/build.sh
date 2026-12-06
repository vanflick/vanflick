#!/usr/bin/env bash
# Release build of the app, with the build machine's paths remapped out of the binary, then the PII screen on it.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$root=."
cargo build --release -p player
bin="target/release/$(awk -F'"' '/^command/ {print $2}' brand.toml)"
bun packages/checks/src/cli.ts pii artifacts "$bin"
echo "built $bin"
