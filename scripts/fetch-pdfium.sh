#!/usr/bin/env bash
# Downloads the official prebuilt macOS PDFium binary (arm64 or x64) from
# bblanchon/pdfium-binaries into vendor/pdfium/libpdfium.dylib.
#
# Usage:
#   ./scripts/fetch-pdfium.sh [--arch arm64|x64] [--version latest|chromium/XXXX]
#                             [--copy-to-debug] [--copy-to-release] [--force]

set -euo pipefail

VERSION="latest"
ARCH=""
COPY_DEBUG=0
COPY_RELEASE=0
FORCE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch) ARCH="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --copy-to-debug) COPY_DEBUG=1; shift ;;
    --copy-to-release) COPY_RELEASE=1; shift ;;
    --force) FORCE=1; shift ;;
    -h|--help)
      sed -n '2,8p' "$0"
      exit 0
      ;;
    *) echo "Unknown flag: $1" >&2; exit 2 ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DEST_DIR="$REPO_ROOT/vendor/pdfium"
TARGET_LIB="$DEST_DIR/libpdfium.dylib"

if [[ -z "$ARCH" ]]; then
  HOST_ARCH="$(uname -m)"
  case "$HOST_ARCH" in
    arm64|aarch64) ARCH="arm64" ;;
    x86_64) ARCH="x64" ;;
    *) echo "Unsupported macOS architecture: $HOST_ARCH" >&2; exit 1 ;;
  esac
fi

ARCHIVE_NAME="pdfium-mac-${ARCH}.tgz"
if [[ "$VERSION" == "latest" ]]; then
  URL="https://github.com/bblanchon/pdfium-binaries/releases/latest/download/${ARCHIVE_NAME}"
else
  URL="https://github.com/bblanchon/pdfium-binaries/releases/download/${VERSION}/${ARCHIVE_NAME}"
fi

mkdir -p "$DEST_DIR"
if [[ -f "$TARGET_LIB" && "$FORCE" -eq 0 ]]; then
  echo "libpdfium.dylib already exists at '$TARGET_LIB'. Use --force to re-download."
else
  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_DIR"' EXIT
  echo "Downloading macOS ${ARCH} PDFium (${VERSION}) from:"
  echo "  $URL"
  curl -fSL "$URL" -o "$TMP_DIR/$ARCHIVE_NAME"
  tar -xzf "$TMP_DIR/$ARCHIVE_NAME" -C "$TMP_DIR" "lib/libpdfium.dylib"
  cp -f "$TMP_DIR/lib/libpdfium.dylib" "$TARGET_LIB"
  chmod 755 "$TARGET_LIB"
  echo "Installed '$TARGET_LIB'"
fi

if [[ "$COPY_DEBUG" -eq 1 ]]; then
  mkdir -p "$REPO_ROOT/target/debug"
  cp -f "$TARGET_LIB" "$REPO_ROOT/target/debug/libpdfium.dylib"
  echo "Copied libpdfium.dylib to target/debug/"
fi

if [[ "$COPY_RELEASE" -eq 1 ]]; then
  mkdir -p "$REPO_ROOT/target/release"
  cp -f "$TARGET_LIB" "$REPO_ROOT/target/release/libpdfium.dylib"
  echo "Copied libpdfium.dylib to target/release/"
fi
