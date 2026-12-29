#!/usr/bin/env bash
# Builds RE PDF.app (with embedded libpdfium.dylib, repdf-cli, Info.plist, and .icns)
# and packages a drag-to-Applications macOS .dmg installer.
#
# Run on macOS after:
#   ./scripts/fetch-pdfium.sh --arch arm64|x64 --copy-to-release
#   cargo build --release --workspace --target <rust-target>

set -euo pipefail

VERSION="${1:-1.0.0}"
ARCH="${2:-$(uname -m)}"
case "$ARCH" in
  arm64|aarch64) ARCH_LABEL="arm64"; RUST_TARGET="aarch64-apple-darwin" ;;
  x86_64|x64) ARCH_LABEL="x64"; RUST_TARGET="x86_64-apple-darwin" ;;
  *) echo "Unsupported arch: $ARCH" >&2; exit 2 ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$REPO_ROOT/target/installer"
APP_DIR="$DIST_DIR/RE PDF.app"
RELEASE_DIR="$REPO_ROOT/target/${RUST_TARGET}/release"
if [[ ! -f "$RELEASE_DIR/re-pdf" ]]; then
  RELEASE_DIR="$REPO_ROOT/target/release"
fi

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Frameworks" "$APP_DIR/Contents/Resources"

cp -f "$RELEASE_DIR/re-pdf" "$APP_DIR/Contents/MacOS/re-pdf"
cp -f "$RELEASE_DIR/repdf-cli" "$APP_DIR/Contents/MacOS/repdf-cli"
cp -f "$REPO_ROOT/vendor/pdfium/libpdfium.dylib" "$APP_DIR/Contents/Frameworks/libpdfium.dylib"
chmod +x "$APP_DIR/Contents/MacOS/re-pdf" "$APP_DIR/Contents/MacOS/repdf-cli" "$APP_DIR/Contents/Frameworks/libpdfium.dylib"

# Convert assets/logo-256.png to a native macOS .icns bundle icon using sips + iconutil.
ICONSET_DIR="$(mktemp -d)/re-pdf.iconset"
mkdir -p "$ICONSET_DIR"
SRC_ICON="$REPO_ROOT/assets/logo-256.png"
for size in 16 32 64 128 256; do
  sips -z "$size" "$size" "$SRC_ICON" --out "$ICONSET_DIR/icon_${size}x${size}.png" >/dev/null
done
cp -f "$ICONSET_DIR/icon_32x32.png" "$ICONSET_DIR/icon_16x16@2x.png"
cp -f "$ICONSET_DIR/icon_64x64.png" "$ICONSET_DIR/icon_32x32@2x.png"
cp -f "$ICONSET_DIR/icon_256x256.png" "$ICONSET_DIR/icon_128x128@2x.png"
iconutil -c icns "$ICONSET_DIR" -o "$APP_DIR/Contents/Resources/re-pdf.icns"
rm -rf "$(dirname "$ICONSET_DIR")"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>RE PDF</string>
  <key>CFBundleDisplayName</key><string>RE PDF</string>
  <key>CFBundleIdentifier</key><string>io.github.maxdack258.re-pdf</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>re-pdf</string>
  <key>CFBundleIconFile</key><string>re-pdf</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>PDF Document</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>com.adobe.pdf</string></array>
    </dict>
  </array>
</dict>
</plist>
EOF

# Ad-hoc code-sign so Apple Silicon Gatekeeper allows local launches.
codesign --force --deep --sign - "$APP_DIR"

DMG_STAGE="$(mktemp -d)"
cp -R "$APP_DIR" "$DMG_STAGE/RE PDF.app"
ln -s /Applications "$DMG_STAGE/Applications"
OUT_DMG="$DIST_DIR/RE-PDF-${VERSION}-macos-${ARCH_LABEL}.dmg"
rm -f "$OUT_DMG"
hdiutil create -volname "RE PDF" -srcfolder "$DMG_STAGE" -ov -format UDZO "$OUT_DMG"
rm -rf "$DMG_STAGE"

echo "Built macOS bundle & installer: $OUT_DMG"
