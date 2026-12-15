#!/usr/bin/env bash
# Build a .deb of the pf CLI from already-built binaries, with dpkg-deb (no cargo-deb).
#
#   VERSION=0.2.0 ARCH=amd64 BIN_DIR=target/x86_64-unknown-linux-musl/release packaging/deb/build-deb.sh
#
# The binaries are static musl builds, so the package declares no library dependencies.
set -euo pipefail

VERSION=${VERSION:?set VERSION, for example 0.2.0}
ARCH=${ARCH:?set ARCH to a Debian architecture: amd64 or arm64}
BIN_DIR=${BIN_DIR:?set BIN_DIR to the folder holding pf and pirateface}
OUT=${OUT:-dist}
ROOT_DIR=$(cd "$(dirname "$0")/../.." && pwd)

case "$ARCH" in
  amd64 | arm64) ;;
  *) echo "unsupported ARCH: $ARCH (amd64 or arm64)" >&2; exit 1 ;;
esac
for b in pf pirateface; do
  [ -x "$BIN_DIR/$b" ] || { echo "missing binary: $BIN_DIR/$b" >&2; exit 1; }
done
command -v dpkg-deb >/dev/null || { echo "dpkg-deb not found (apt-get install dpkg-dev)" >&2; exit 1; }

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

install -Dm0755 "$BIN_DIR/pf" "$STAGE/usr/bin/pf"
install -Dm0755 "$BIN_DIR/pirateface" "$STAGE/usr/bin/pirateface"
# Debian policy wants the licence under /usr/share/doc/<package>/copyright.
install -Dm0644 "$ROOT_DIR/LICENSE" "$STAGE/usr/share/doc/pirateface/copyright"

SIZE_KB=$(du -sk "$STAGE/usr" | cut -f1)
mkdir -p "$STAGE/DEBIAN"
cat > "$STAGE/DEBIAN/control" <<EOF
Package: pirateface
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Installed-Size: $SIZE_KB
Maintainer: whit3rabbit <whit3rabbit@users.noreply.github.com>
Homepage: https://github.com/whit3rabbit/pirateface-rs
Description: Unofficial Rust port of the Pirate Face CLI
 Downloads Hugging Face models over BitTorrent from Pirate Face seeders,
 checking every file against Hugging Face, with Hugging Face as the fallback.
 Installs pf and pirateface (the same program under two names).
EOF

mkdir -p "$OUT"
DEB="$OUT/pirateface_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$DEB"
echo "wrote $DEB"
