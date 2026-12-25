#!/bin/bash
# Builds dist/Jhotpot.app. Signs it with the certificate named in SIGN_IDENTITY, or else with one
# called "Jhotpot Dev" if there is one, or else ad hoc.
set -euo pipefail
cd "$(dirname "$0")"

export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --release --locked

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
target_dir=${CARGO_TARGET_DIR:-target}
app=dist/Jhotpot.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp assets/Jhotpot.icns "$app/Contents/Resources/"
cp "$target_dir/release/jhotpot" "$app/Contents/MacOS/Jhotpot"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>com.jhotpot.app</string>
    <key>CFBundleName</key><string>Jhotpot</string>
    <key>CFBundleExecutable</key><string>Jhotpot</string>
    <key>CFBundleIconFile</key><string>Jhotpot</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
plutil -lint -s "$app/Contents/Info.plist"

identity=${SIGN_IDENTITY:-}
if [ -z "$identity" ] && security find-identity -p codesigning | grep -q '"Jhotpot Dev"'; then
    identity="Jhotpot Dev"
fi
codesign --force --options runtime --sign "${identity:--}" "$app"
codesign --verify --strict "$app"
echo "Built $app, signed ${identity:-ad hoc} ($(stat -f %z "$app/Contents/MacOS/Jhotpot") bytes)"
