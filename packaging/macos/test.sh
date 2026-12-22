#!/usr/bin/env bash
# Open the disk image the way the app's updater does, copy the app out and start it.
#
#   packaging/macos/test.sh <tma-cloud_X_aarch64.dmg>
set -euo pipefail
dmg="$1"
work="$(mktemp -d)"
mkdir "$work/image"
hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$work/image" "$dmg" >/dev/null
trap 'hdiutil detach -force "$work/image" >/dev/null' EXIT

[ "$(readlink "$work/image/Applications")" = /Applications ]
echo "ok: the image links to Applications"
app="$work/TMA Cloud.app"
ditto "$work/image/TMA Cloud.app" "$app"
codesign --verify --strict --deep "$app"
echo "ok: the copied app's signature holds"
plutil -lint -s "$app/Contents/Info.plist"
version="$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")"
case "$(basename "$dmg")" in
  "tma-cloud_${version}_"*) echo "ok: it is version $version" ;;
  *) echo "FAILED: the app says $version" && exit 1 ;;
esac

"$app/Contents/MacOS/tma-cloud" >"$work/log" 2>&1 &
pid=$!
sleep 10
if ! kill "$pid" 2>/dev/null; then
  echo "FAILED: the app stopped by itself"
  tail -20 "$work/log"
  exit 1
fi
echo "ok: the app runs"
echo "macOS disk image: all passed"
