#!/usr/bin/env bash
# Regenerate bindings/c/include/pirateface.h from the Rust source (cbindgen CLI on PATH).
#   scripts/gen-c-header.sh           write the header
#   scripts/gen-c-header.sh --check   fail if the committed header is out of date (CI)
set -euo pipefail
# Check first: on macOS a missing command here can surface as a segfault of the forked child, not as
# "command not found".
if ! command -v cbindgen >/dev/null 2>&1; then
  echo "cbindgen is not on PATH: cargo install --locked cbindgen --version 0.29.4 (the version CI uses)" >&2
  exit 127
fi
cd "$(dirname "$0")/../bindings/c"
out=include/pirateface.h
if [ "${1:-}" = --check ]; then
  tmp=$(mktemp)
  trap 'rm -f "$tmp"' EXIT
  cbindgen --config cbindgen.toml --crate pirateface-c --output "$tmp" --quiet
  diff -u "$out" "$tmp" || { echo "$out is stale: run scripts/gen-c-header.sh" >&2; exit 1; }
else
  cbindgen --config cbindgen.toml --crate pirateface-c --output "$out" --quiet
fi
