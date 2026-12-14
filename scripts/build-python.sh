#!/usr/bin/env bash
# Build the Python package with maturin, using this repo's pinned uniffi-bindgen (maturin looks for
# one on PATH; a different UniFFI version would generate code that fails its load-time checksum).
#
#   scripts/build-python.sh develop      install into the active virtualenv
#   scripts/build-python.sh build        wheel into target/wheels
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q -p pirateface-uniffi --features bindgen --bin pirateface-uniffi-bindgen
shim=target/bindgen-shim
mkdir -p "$shim"
ln -sf "$PWD/target/debug/pirateface-uniffi-bindgen" "$shim/uniffi-bindgen"
cd bindings/python
PATH="$PWD/../../$shim:$PATH" maturin "${1:-develop}" "${@:2}"
