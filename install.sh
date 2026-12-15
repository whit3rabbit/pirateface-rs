#!/bin/sh
# Install pf (and its other name, pirateface) from a GitHub release, on Linux or macOS.
#
#   curl -fsSL https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.sh | sh
#
# Settings (environment):
#   PF_INSTALL_VERSION  release to install, such as 0.2.0 (default: the latest release)
#   PF_INSTALL_DIR      where to put the binaries (default: ~/.local/bin)
#
# The archive is checked against the release's SHA256SUMS before anything is installed.
set -eu

REPO="whit3rabbit/pirateface-rs"
INSTALL_DIR="${PF_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*" >&2; }
die() { say "error: $*"; exit 1; }

# Wrapped in main so a download cut off halfway through `curl | sh` runs nothing.
main() {
  need uname
  need tar
  need mktemp

  target=$(detect_target)
  version=${PF_INSTALL_VERSION:-}
  version=${version#v}
  if [ -z "$version" ]; then
    version=$(latest_version) || die "could not find the latest release. Set PF_INSTALL_VERSION and try again."
  fi
  case "$version" in
    *[!0-9A-Za-z.+-]*) die "not a version: $version" ;;
  esac

  asset="pirateface-${version}-${target}.tar.gz"
  base="https://github.com/${REPO}/releases/download/v${version}"

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  say "Downloading pf ${version} for ${target}..."
  fetch "${base}/${asset}" "${tmp}/${asset}" || die "could not download ${base}/${asset}"
  fetch "${base}/SHA256SUMS" "${tmp}/SHA256SUMS" || die "could not download ${base}/SHA256SUMS"

  expected=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1; exit }' "${tmp}/SHA256SUMS")
  [ -n "$expected" ] || die "SHA256SUMS has no entry for ${asset}"
  actual=$(sha256 "${tmp}/${asset}")
  [ "$expected" = "$actual" ] || die "checksum mismatch for ${asset}: expected ${expected}, got ${actual}. Nothing was installed."

  mkdir -p "${tmp}/x"
  tar -xzf "${tmp}/${asset}" -C "${tmp}/x"
  for b in pf pirateface; do
    [ -f "${tmp}/x/${b}" ] || die "the archive has no ${b} binary"
  done

  mkdir -p "$INSTALL_DIR" || die "could not create ${INSTALL_DIR}. Set PF_INSTALL_DIR to a folder you can write."
  for b in pf pirateface; do
    # Copy then rename, so a running pf is never left half-written.
    cp "${tmp}/x/${b}" "${INSTALL_DIR}/.${b}.new"
    chmod 0755 "${INSTALL_DIR}/.${b}.new"
    mv -f "${INSTALL_DIR}/.${b}.new" "${INSTALL_DIR}/${b}"
  done

  say "Installed pf and pirateface ${version} to ${INSTALL_DIR}"
  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *) say "Add ${INSTALL_DIR} to your PATH, for example: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
  esac
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "$1 is required"
}

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Linux) os_part="unknown-linux-musl" ;;
    Darwin)
      os_part="apple-darwin"
      # A shell running under Rosetta reports x86_64 on Apple silicon; install the native build.
      if [ "$arch" = "x86_64" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
        arch=arm64
      fi
      ;;
    *) die "unsupported OS: ${os}. On Windows use install.ps1; elsewhere run: cargo install pirateface-rs" ;;
  esac
  case "$arch" in
    x86_64 | amd64) arch_part="x86_64" ;;
    aarch64 | arm64) arch_part="aarch64" ;;
    *) die "unsupported CPU: ${arch}. Build from source instead: cargo install pirateface-rs" ;;
  esac
  printf '%s-%s\n' "$arch_part" "$os_part"
}

# The latest release's tag, from the redirect GitHub sends for /releases/latest (no API rate limit).
latest_version() {
  url="https://github.com/${REPO}/releases/latest"
  if command -v curl >/dev/null 2>&1; then
    final=$(curl -fsSLI --proto '=https' --tlsv1.2 -o /dev/null -w '%{url_effective}' "$url") || return 1
  elif command -v wget >/dev/null 2>&1; then
    final=$(wget -q --max-redirect=5 -S --spider "$url" 2>&1 | awk '/^ *[Ll]ocation: /{l=$2} END{print l}') || return 1
  else
    die "curl or wget is required"
  fi
  tag=${final##*/tag/}
  tag=$(printf '%s' "$tag" | tr -d '\r')
  [ -n "$tag" ] && [ "$tag" != "$final" ] || return 1
  printf '%s\n' "${tag#v}"
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q --https-only -O "$2" "$1"
  else
    die "curl or wget is required"
  fi
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 -r "$1" | awk '{print $1}'
  else
    die "no SHA-256 tool found (sha256sum, shasum or openssl)"
  fi
}

main "$@"
