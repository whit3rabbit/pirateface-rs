#!/usr/bin/env bash
# Build the Swift package's XCFramework and regenerate its Swift sources.
#
#   scripts/build-xcframework.sh            release, arm64 + x86_64 macOS (universal)
#   PROFILE=debug ARCHS=arm64 scripts/build-xcframework.sh   quick local build
#
# Output: bindings/swift/PiratefaceFFI.xcframework (not committed) and
# bindings/swift/Sources/Pirateface/Pirateface.swift (committed; CI checks it is current).
set -euo pipefail
cd "$(dirname "$0")/.."

profile=${PROFILE:-release}
archs=${ARCHS:-"arm64 x86_64"}
pkg=bindings/swift
work=target/xcframework
rm -rf "$work" "$pkg/PiratefaceFFI.xcframework"
mkdir -p "$work/headers"

# macOS ships bash 3.2, where expanding an empty array under `set -u` is an error.
flag=()
[ "$profile" = release ] && flag=(--release)
libs=()
for a in $archs; do
  case $a in
    arm64) t=aarch64-apple-darwin ;;
    x86_64) t=x86_64-apple-darwin ;;
    *) echo "unknown arch $a" >&2; exit 2 ;;
  esac
  MACOSX_DEPLOYMENT_TARGET=12.0 cargo build -p pirateface-uniffi --lib ${flag[@]+"${flag[@]}"} --target "$t"
  libs+=("target/$t/$profile/libpirateface_ffi.a")
done
lipo -create "${libs[@]}" -output "$work/libpirateface_ffi.a"

# Bindings come from the library's own metadata, so they always match the compiled scaffolding.
first=${libs[0]%.a}.dylib
cargo run -q -p pirateface-uniffi --features bindgen --bin pirateface-uniffi-bindgen -- \
  generate --library "$first" --language swift --out-dir "$work/gen"
cp "$work/gen/Pirateface.swift" "$pkg/Sources/Pirateface/Pirateface.swift"
cp "$work/gen/PiratefaceFFI.h" "$work/headers/"
cp "$work/gen/PiratefaceFFI.modulemap" "$work/headers/module.modulemap"

xcodebuild -create-xcframework \
  -library "$work/libpirateface_ffi.a" -headers "$work/headers" \
  -output "$pkg/PiratefaceFFI.xcframework" >/dev/null
echo "built $pkg/PiratefaceFFI.xcframework ($profile: $archs)"
