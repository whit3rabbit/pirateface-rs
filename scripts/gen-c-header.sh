#!/usr/bin/env bash
# Regenerate bindings/c/include/pirateface.h from the Rust source (cbindgen CLI on PATH).
#   scripts/gen-c-header.sh           write the header
#   scripts/gen-c-header.sh --check   fail if the committed header is out of date (CI)
set -euo pipefail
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
