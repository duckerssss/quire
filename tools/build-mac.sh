#!/bin/sh
# Build Quire.app (binary: quire) for macOS and zip it. Run on a Mac with Rust (rustup) and the Xcode
# command line tools installed.
#
#   tools/build-mac.sh            # Intel + Apple Silicon + universal zips
#   tools/build-mac.sh intel      # Intel only
#   tools/build-mac.sh arm        # Apple Silicon only
#
# Output: dist/quire-macos-{intel,arm,universal}.zip
# The app is not signed with a Developer ID: first launch needs right-click > Open
# (or: xattr -dr com.apple.quarantine Quire.app).
set -eu
cd "$(dirname "$0")/.."

which="${1:-all}"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DIST=dist
mkdir -p "$DIST"

# macOS 12+: chained fixups (smaller binary, faster load).
export MACOSX_DEPLOYMENT_TARGET=12.0

build() { # target
    rustup target add "$1" >/dev/null 2>&1 || true
    cargo build --release --target "$1"
}

bundle() { # name binary
    app="$DIST/$1/Quire.app"
    rm -rf "$DIST/$1"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$2" "$app/Contents/MacOS/quire"
    # Drop debug symbols (they name the build machine's paths); smaller too.
    strip -S -x "$app/Contents/MacOS/quire"
    # Icons are compiled into the binary; ship their licence with it.
    cp assets/LICENSE-icons LICENSE "$app/Contents/Resources/"
    cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Quire</string>
  <key>CFBundleDisplayName</key><string>Quire</string>
  <key>CFBundleIdentifier</key><string>dev.quire.app</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleExecutable</key><string>quire</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Markdown</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array><string>net.daringfireball.markdown</string><string>public.plain-text</string></array>
      <key>CFBundleTypeExtensions</key>
      <array><string>md</string><string>markdown</string><string>txt</string></array>
    </dict>
  </array>
</dict>
</plist>
EOF
    # Ad-hoc signature: required on Apple Silicon, harmless on Intel.
    codesign --force --deep -s - "$app" >/dev/null 2>&1 || true
    (cd "$DIST/$1" && rm -f "../quire-macos-$1.zip" && ditto -c -k --keepParent Quire.app "../quire-macos-$1.zip")
    echo "built $DIST/quire-macos-$1.zip"
}

I=${CARGO_TARGET_DIR:-target}/x86_64-apple-darwin/release/quire
A=${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release/quire
case "$which" in
    intel) build x86_64-apple-darwin; bundle intel "$I" ;;
    arm) build aarch64-apple-darwin; bundle arm "$A" ;;
    all)
        build x86_64-apple-darwin
        build aarch64-apple-darwin
        bundle intel "$I"
        bundle arm "$A"
        lipo -create -output "$DIST/quire-universal" "$I" "$A"
        bundle universal "$DIST/quire-universal"
        rm -f "$DIST/quire-universal"
        ;;
    *) echo "usage: $0 [all|intel|arm]" >&2; exit 2 ;;
esac
