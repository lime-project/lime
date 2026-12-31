#!/bin/bash
# Package Lime.app into a drag-to-install DMG (macOS).
#
#   scripts/macos/dmg.sh [--release]
#
# Builds + signs Lime.app via bundle.sh, then wraps it in
# target/<profile>/Lime-<version>.dmg with an /Applications shortcut, and
# signs the DMG with the same "Lime" certificate when it is available.
# See "The macOS app" in RELEASING-FROM-MAC.md.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
profile=debug
rel_flag=()
[ "${1:-}" = "--release" ] && { profile=release; rel_flag=(--release); }

"$root/scripts/macos/bundle.sh" "${rel_flag[@]}"

cd "$root"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
app="target/$profile/Lime.app"
dmg="target/$profile/Lime-$version.dmg"
[ -d "$app" ] || { echo "missing $app" >&2; exit 1; }

# Staging dir: the app plus a symlink to /Applications (the usual layout).
stage="$(mktemp -d)"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"

rm -f "$dmg"
hdiutil create -quiet -volname "Lime $version" -srcfolder "$stage" \
  -fs HFS+ -format UDZO -imagekey zlib-level=9 "$dmg"
rm -rf "$stage"

# Sign the DMG so it carries the same identity as the app.
keychain="${LIME_SIGN_KEYCHAIN:-$HOME/Library/Keychains/lime-signing.keychain-db}"
identity="${LIME_SIGN_IDENTITY:-Lime}"
pass="${LIME_SIGN_KEYCHAIN_PASSWORD:-}"
[ -z "$pass" ] && [ -f "$HOME/.lime-signing/macos/keychain-password" ] && pass="$(cat "$HOME/.lime-signing/macos/keychain-password")"
if [ -f "$keychain" ] && security find-certificate -c "$identity" "$keychain" >/dev/null 2>&1; then
  [ -n "$pass" ] && security unlock-keychain -p "$pass" "$keychain"
  codesign --force --keychain "$keychain" -s "$identity" "$dmg"
  echo "Signed $dmg with \"$identity\""
else
  echo "Built $dmg (unsigned: no \"$identity\" certificate)"
fi

echo "DMG: $dmg ($(du -h "$dmg" | cut -f1))"
