#!/usr/bin/env bash
# Build the static library, compile smoke.c against the committed header, and run it.
set -euo pipefail
cd "$(dirname "$0")/../../.."
cargo build -q -p pirateface-c
out=target/c-smoke
mkdir -p "$out"
libs=(-lpthread -lm)
if [ "$(uname)" = Darwin ]; then
  libs+=(-framework Security -framework SystemConfiguration -framework CoreFoundation)
else
  libs+=(-ldl)
fi
cc -Wall -Wextra -Werror -std=c11 -D_POSIX_C_SOURCE=200809L -I bindings/c/include \
  bindings/c/tests/smoke.c target/debug/libpirateface_c.a "${libs[@]}" -o "$out/smoke"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$out/smoke" "$tmp"
