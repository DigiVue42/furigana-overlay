#!/usr/bin/env bash
# Packs the built program for sharing: scripts/package.sh <windows|linux|macos>
# Reads FURIGANA_BUILD, which must be the same as when the program was built.
set -euo pipefail
cd "$(dirname "$0")/.."
system="$1"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name="furigana-overlay-$version-build${FURIGANA_BUILD:?}-$system"
work="dist/package-$system"
rm -rf "$work"

case "$system" in
  windows) folder="Furigana Overlay" program=target/release/furigana-overlay.exe ;;
  linux) folder="furigana-overlay" program=target/release/furigana-overlay ;;
  macos) folder="Furigana Overlay" program="dist/Furigana Overlay.app" ;;
  *) echo "Unknown system: $system" >&2; exit 1 ;;
esac
mkdir -p "$work/$folder"
cp -R "$program" README.md assets/CREDITS.txt assets/licenses "$work/$folder/"
if [ -f LICENSE ]; then cp LICENSE "$work/$folder/"; fi
if [ "$system" = linux ]; then cp assets/icon.png "$work/$folder/"; fi

cd "$work"
case "$system" in
  windows) 7z a -bso0 "../$name.zip" "$folder" ;;
  linux) tar czf "../$name.tar.gz" "$folder" ;;
  macos) ditto -c -k --keepParent "$folder" "../$name.zip" ;;
esac
echo "Packed dist/$name"
