#!/bin/sh
# Builds Ledgerly.app and a disk image holding it (packaging/macos/Ledgerly-<version>.dmg), on a
# Mac. The app is universal: it runs on Apple Silicon and on Intel Macs. Needs both Rust targets
# (rustup target add aarch64-apple-darwin x86_64-apple-darwin) and rsvg-convert (brew install
# librsvg) for the icon. The version is the first argument, else the one in Cargo.toml.
#
# Not signed with a Developer ID: macOS blocks the first launch of each download until "Open
# Anyway" is clicked in System Settings > Privacy & Security.
set -eu
cd "$(dirname "$0")/../.."

version=${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
cargo build --release --target aarch64-apple-darwin --target x86_64-apple-darwin

out=packaging/macos/build
app="$out/Ledgerly.app"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for bin in ledgerly-app ledgerly; do
    lipo -create -output "$app/Contents/MacOS/$bin" \
        "target/aarch64-apple-darwin/release/$bin" "target/x86_64-apple-darwin/release/$bin"
done
lipo -info "$app/Contents/MacOS/ledgerly-app"
cp LICENSE THIRD-PARTY-NOTICES.md "$app/Contents/Resources/"

iconset="$out/ledgerly.iconset"
mkdir -p "$iconset"
for s in 16 32 128 256 512; do
    rsvg-convert -w "$s" -h "$s" crates/ledgerly-app/assets/ledgerly.svg -o "$iconset/icon_${s}x${s}.png"
    rsvg-convert -w "$((s * 2))" -h "$((s * 2))" crates/ledgerly-app/assets/ledgerly.svg -o "$iconset/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/ledgerly.icns"

# Info.plist. The document types make the Finder offer Ledgerly for bank files (.ofx, .qfx, .qbo)
# and open them in it on a double-click, as on Linux and Windows; the files then arrive as an
# Apple Event (crates/ledgerly-app/src/macos_open.rs). macOS has no type for these files, so the
# app imports one for each; a finance app that declares its own takes precedence.
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Ledgerly</string>
    <key>CFBundleDisplayName</key><string>Ledgerly</string>
    <key>CFBundleIdentifier</key><string>io.github.johnnildo.ledgerly</string>
    <key>CFBundleExecutable</key><string>ledgerly-app</string>
    <key>CFBundleIconFile</key><string>ledgerly</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.finance</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Bank statement</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Default</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>org.ofx.ofx</string>
                <string>com.intuit.qfx</string>
                <string>com.intuit.qbo</string>
            </array>
        </dict>
    </array>
    <key>UTImportedTypeDeclarations</key>
    <array>
        <dict>
            <key>UTTypeIdentifier</key><string>org.ofx.ofx</string>
            <key>UTTypeDescription</key><string>OFX bank statement</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.text</string></array>
            <key>UTTypeTagSpecification</key>
            <dict>
                <key>public.filename-extension</key><array><string>ofx</string></array>
                <key>public.mime-type</key><array><string>application/x-ofx</string></array>
            </dict>
        </dict>
        <dict>
            <key>UTTypeIdentifier</key><string>com.intuit.qfx</string>
            <key>UTTypeDescription</key><string>Quicken bank statement</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.text</string></array>
            <key>UTTypeTagSpecification</key>
            <dict>
                <key>public.filename-extension</key><array><string>qfx</string></array>
                <key>public.mime-type</key><array><string>application/vnd.intu.qfx</string></array>
            </dict>
        </dict>
        <dict>
            <key>UTTypeIdentifier</key><string>com.intuit.qbo</string>
            <key>UTTypeDescription</key><string>QuickBooks bank statement</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.text</string></array>
            <key>UTTypeTagSpecification</key>
            <dict>
                <key>public.filename-extension</key><array><string>qbo</string></array>
                <key>public.mime-type</key><array><string>application/vnd.intu.qbo</string></array>
            </dict>
        </dict>
    </array>
</dict>
</plist>
EOF

# An ad-hoc signature: Apple Silicon runs nothing unsigned, and the bundle changed after linking.
plutil -lint "$app/Contents/Info.plist"
codesign --force --deep --sign - "$app"

# The disk image holds the app and a shortcut to Applications to drag it onto.
stage="$out/dmg"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
dmg="packaging/macos/Ledgerly-$version.dmg"
rm -f "$dmg"
# hdiutil fails now and then on CI runners ("Resource busy"); a second try usually works.
for try in 1 2 3; do
  hdiutil create -volname Ledgerly -srcfolder "$stage" -ov -format UDZO "$dmg" && break
  [ "$try" = 3 ] && exit 1
  echo "hdiutil failed; trying again" >&2
  sleep 5
done
echo "$dmg"
