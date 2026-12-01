#!/bin/sh
# Builds the Windows installer (packaging/windows/ledgerly-<version>.msi) from this checkout,
# on Linux. Needs: rustup with the x86_64-pc-windows-gnu target, mingw-w64-gcc, msitools (wixl).
# On a release tag (v<version>) the MSI version is the Cargo.toml version, e.g. 0.3.0. Between
# releases it is <major>.<minor>.<commit count>, so every local build installs as an upgrade.
#
# Signing (optional): with LEDGERLY_SIGN_CERT and LEDGERLY_SIGN_KEY set to a PEM certificate and
# key, the .exe files and the .msi are signed with osslsigncode; LEDGERLY_SIGN_TIMESTAMP may name
# a timestamp server (e.g. http://timestamp.digicert.com). Without them the build is unsigned.
set -eu
cd "$(dirname "$0")/../.."

sign() {
    [ -n "${LEDGERLY_SIGN_CERT:-}" ] || return 0
    osslsigncode sign -certs "$LEDGERLY_SIGN_CERT" -key "$LEDGERLY_SIGN_KEY" -h sha256 -n Ledgerly         ${LEDGERLY_SIGN_TIMESTAMP:+-ts "$LEDGERLY_SIGN_TIMESTAMP"} -in "$1" -out "$1.signed" > /dev/null
    mv "$1.signed" "$1"
    echo "signed $1"
}

cargo build --release --target x86_64-pc-windows-gnu

out=packaging/windows/build
rm -rf "$out"
mkdir -p "$out"
for exe in ledgerly-app ledgerly; do
    x86_64-w64-mingw32-strip -o "$out/$exe.exe" "target/x86_64-pc-windows-gnu/release/$exe.exe"
    sign "$out/$exe.exe"
done
cp LICENSE "$out/LICENSE.txt"
cp THIRD-PARTY-NOTICES.md "$out/"
cp crates/ledgerly-app/ui/fonts/Inter-OFL.txt "$out/"
cp crates/ledgerly-app/assets/windows/ledgerly.ico "$out/"

full=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"/\1/p' Cargo.toml | head -n 1)
if git describe --exact-match --tags --match "v$full" HEAD > /dev/null 2>&1; then
    version="$full"
else
    version="${full%.*}.$(git rev-list --count HEAD)"
fi
msi="packaging/windows/ledgerly-$version.msi"
wixl --arch x64 -D Version="$version" -D SourceDir="$out" -o "$msi" packaging/windows/ledgerly.wxs
sign "$msi"
echo "$msi"
