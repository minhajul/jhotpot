#!/bin/bash
# Builds the app and puts it in dist/Jhotpot.dmg, the file that people download, and in
# dist/Jhotpot.tar.gz for Homebrew, which cannot open disk images while it installs.
set -euo pipefail
cd "$(dirname "$0")"

./build.sh

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
cp -R dist/Jhotpot.app "$folder/"
# To drag the app to.
ln -s /Applications "$folder/Applications"
hdiutil create -quiet -ov -volname Jhotpot -srcfolder "$folder" -format UDZO dist/Jhotpot.dmg
hdiutil verify -quiet dist/Jhotpot.dmg
tar -czf dist/Jhotpot.tar.gz -C dist Jhotpot.app
echo "Built dist/Jhotpot.tar.gz and dist/Jhotpot.dmg ($(stat -f %z dist/Jhotpot.dmg) bytes)"
