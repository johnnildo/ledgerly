#!/bin/sh
# Makes the macOS icon's images (packaging/macos/ledgerly.iconset) from ledgerly.svg. Needs
# rsvg-convert (librsvg). Run it after changing the icon, on any system, and commit the result.
set -eu
cd "$(dirname "$0")/../.."
iconset=packaging/macos/ledgerly.iconset
mkdir -p "$iconset"
for s in 16 32 128 256 512; do
    rsvg-convert -w "$s" -h "$s" crates/ledgerly-app/assets/ledgerly.svg -o "$iconset/icon_${s}x${s}.png"
    rsvg-convert -w "$((s * 2))" -h "$((s * 2))" crates/ledgerly-app/assets/ledgerly.svg -o "$iconset/icon_${s}x${s}@2x.png"
done
