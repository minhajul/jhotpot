#!/bin/bash
# Builds the app and puts it in dist/Jhotpot.dmg, the file that people download.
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
echo "Built dist/Jhotpot.dmg ($(stat -f %z dist/Jhotpot.dmg) bytes)"
