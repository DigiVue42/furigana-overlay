#!/usr/bin/env bash
# Builds "dist/Furigana Overlay.app". Run this on a Mac with Rust installed.
# With UNIVERSAL=1 it runs on both Apple and Intel processors.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
program=target/release/furigana-overlay
if [ "${UNIVERSAL:-}" = 1 ]; then
  targets=(aarch64-apple-darwin x86_64-apple-darwin)
  rustup target add "${targets[@]}"
  cargo build --release --locked --target "${targets[0]}" --target "${targets[1]}"
  mkdir -p target/release
  lipo -create -output "$program" "target/${targets[0]}/release/furigana-overlay" "target/${targets[1]}/release/furigana-overlay"
else
  cargo build --release --locked
fi
app="dist/Furigana Overlay.app/Contents"
mkdir -p "$app/MacOS" "$app/Resources"
cp "$program" "$app/MacOS/"
sips -s format icns assets/icon.png --out "$app/Resources/icon.icns" >/dev/null
cat > "$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Furigana Overlay</string>
  <key>CFBundleIdentifier</key><string>app.furigana-overlay</string>
  <key>CFBundleExecutable</key><string>furigana-overlay</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
# macOS ties the Screen Recording permission to the signature.
codesign --force --sign - "dist/Furigana Overlay.app"
echo "Built dist/Furigana Overlay.app"
