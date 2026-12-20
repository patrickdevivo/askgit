#!/bin/sh
# Install a prebuilt askgit binary from GitHub Releases.
# Usage: curl -fsSL https://raw.githubusercontent.com/patrickdevivo/askgit/main/install.sh | sh
# Optional env:
#   ASKGIT_VERSION=v1.0.0        (default: latest release)
#   ASKGIT_INSTALL_DIR=/path/bin (default: ~/.local/bin)
set -eu

REPO="patrickdevivo/askgit"
INSTALL_DIR="${ASKGIT_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${ASKGIT_VERSION:-latest}"

download() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    echo "askgit: need curl or wget to download release" >&2
    exit 1
  fi
}

os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
  Darwin) os_part="apple-darwin" ;;
  Linux)  os_part="unknown-linux-gnu" ;;
  *)
    echo "askgit: unsupported OS: $os" >&2
    exit 1
    ;;
esac

case "$arch" in
  arm64|aarch64) arch_part="aarch64" ;;
  x86_64|amd64)  arch_part="x86_64" ;;
  *)
    echo "askgit: unsupported architecture: $arch" >&2
    exit 1
    ;;
esac

target="${arch_part}-${os_part}"
archive="askgit-${target}.tar.gz"

if [ -n "${ASKGIT_BASE_URL:-}" ]; then
  base_url="${ASKGIT_BASE_URL%/}"
elif [ "$VERSION" = "latest" ]; then
  base_url="https://github.com/${REPO}/releases/latest/download"
else
  base_url="https://github.com/${REPO}/releases/download/${VERSION}"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading ${archive} (${VERSION})..." >&2
download "${base_url}/${archive}" "${tmp}/${archive}"
download "${base_url}/${archive}.sha256" "${tmp}/${archive}.sha256"

expected="$(awk '{print $1}' "${tmp}/${archive}.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${tmp}/${archive}" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "${tmp}/${archive}" | awk '{print $1}')"
else
  echo "askgit: need sha256sum or shasum to verify download" >&2
  exit 1
fi

if [ "$expected" != "$actual" ]; then
  echo "askgit: checksum mismatch for ${archive}" >&2
  exit 1
fi

tar -xzf "${tmp}/${archive}" -C "$tmp"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${tmp}/askgit" "${INSTALL_DIR}/askgit"

echo "Installed askgit to ${INSTALL_DIR}/askgit" >&2
case ":${PATH:-}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo "Add ${INSTALL_DIR} to your PATH, e.g.:" >&2
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\"" >&2
    ;;
esac
