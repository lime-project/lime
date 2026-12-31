#!/bin/bash
# Package Lime.app into the designed drag-to-install DMG (macOS).
#
#   scripts/macos/dmg.sh [--release] [--no-build]
#
# Builds + signs Lime.app via bundle.sh (--no-build packages the one already in
# target/<profile>), then makes target/<profile>/Lime-<version>.dmg: branded
# window, Lime and Applications on either side of the arrow, and the engraved
# drive as the disk's icon. The DMG is signed with the same "Lime" certificate
# when it is available. See "The macOS app" in RELEASING-FROM-MAC.md.
#
# Finder arranges the window, so this needs a logged-in desktop, and the
# terminal needs permission to control Finder (macOS asks the first time).
# The artwork and the scripts that draw it are in assets/brand/dmg/.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
profile=debug
rel_flag=()
build=1
while [ $# -gt 0 ]; do
  case "$1" in
    --release) profile=release; rel_flag=(--release) ;;
    --no-build) build=0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

[ "$build" = 1 ] && "$root/scripts/macos/bundle.sh" ${rel_flag[@]+"${rel_flag[@]}"}

cd "$root"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
app="target/$profile/Lime.app"
dmg="target/$profile/Lime-$version.dmg"
art="assets/brand/dmg"
vol="Install Lime"
for f in "$app" "$art/background.tiff" "$art/VolumeIcon.icns"; do
  [ -e "$f" ] || { echo "missing $f" >&2; exit 1; }
done

work="$(mktemp -d)"
mnt=""
detach() {   # never -force: that throws away writes not yet on the image
  local i
  for i in 1 2 3 4 5 6 7 8; do
    hdiutil detach "$1" -quiet 2>/dev/null && return 0
    sleep 2
  done
  echo "could not eject $1; close anything using it and try again" >&2
  return 1
}
cleanup() {
  [ -n "$mnt" ] && [ -d "$mnt" ] && detach "$mnt" || true
  rm -rf "$work"
}
trap cleanup EXIT

# A mounted disk with the same name would make Finder arrange the wrong one.
for v in "/Volumes/$vol"*; do
  if [ -d "$v" ]; then echo "Ejecting $v"; detach "$v"; fi
done

# The icon rides along in .background so the image has room for it; it moves
# to the root below (hdiutil drops a .VolumeIcon.icns staged there).
stage="$work/stage"
mkdir -p "$stage/.background"
ditto "$app" "$stage/Lime.app"
ln -s /Applications "$stage/Applications"
cp "$art/background.tiff" "$art/VolumeIcon.icns" "$stage/.background/"

rw="$work/rw.dmg"
hdiutil create -quiet -volname "$vol" -srcfolder "$stage" -fs HFS+ -format UDRW "$rw"
hdiutil attach "$rw" -nobrowse -noverify -noautoopen >/dev/null 2>&1
mnt="/Volumes/$vol"
[ -d "$mnt/Lime.app" ] || { echo "$mnt did not mount" >&2; exit 1; }

# 1. The window. Positions match the arrow in make-background.py.
osascript <<APPLESCRIPT
tell application "Finder"
  tell disk "$vol"
    open
    set win to container window
    set current view of win to icon view
    set toolbar visible of win to false
    set statusbar visible of win to false
    set the bounds of win to {400, 120, 1060, 520}
    set opts to the icon view options of win
    set arrangement of opts to not arranged
    set icon size of opts to 112
    set text size of opts to 12
    set background picture of opts to file ".background:background.tiff"
    set position of item "Lime.app" of win to {178, 236}
    set position of item "Applications" of win to {481, 236}
    update without registering applications
    delay 1
    close
  end tell
end tell
APPLESCRIPT
for _ in 1 2 3 4 5 6 7 8 9 10; do
  [ -s "$mnt/.DS_Store" ] && break
  sleep 1
done
[ -s "$mnt/.DS_Store" ] || { echo "Finder did not save the window layout" >&2; exit 1; }

# 2. The disk's icon, last, so Finder doesn't disturb it.
mv "$mnt/.background/VolumeIcon.icns" "$mnt/.VolumeIcon.icns"
SetFile -a V "$mnt/.VolumeIcon.icns"
SetFile -a C "$mnt"
chmod 755 "$mnt"
rm -rf "$mnt/.fseventsd"
sync

# 3. Eject cleanly, then compress.
detach "$mnt"
mnt=""
rm -f "$dmg"
hdiutil convert "$rw" -quiet -format UDZO -imagekey zlib-level=9 -o "$dmg"

# Sign the DMG so it carries the same identity as the app.
keychain="${LIME_SIGN_KEYCHAIN:-$HOME/Library/Keychains/lime-signing.keychain-db}"
identity="${LIME_SIGN_IDENTITY:-Lime}"
pass="${LIME_SIGN_KEYCHAIN_PASSWORD:-}"
if [ -z "$pass" ] && [ -f "$HOME/.lime-signing/macos/keychain-password" ]; then
  pass="$(cat "$HOME/.lime-signing/macos/keychain-password")"
fi
if [ -f "$keychain" ] && security find-certificate -c "$identity" "$keychain" >/dev/null 2>&1; then
  [ -n "$pass" ] && security unlock-keychain -p "$pass" "$keychain"
  codesign --force --keychain "$keychain" -s "$identity" "$dmg"
  echo "Signed $dmg with \"$identity\""
else
  echo "Built $dmg (unsigned: no \"$identity\" certificate)"
fi

echo "DMG: $dmg ($(du -h "$dmg" | cut -f1))"
