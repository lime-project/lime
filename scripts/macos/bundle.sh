#!/bin/bash
# Build Lime.app (macOS) from crates/lime-app and sign it.
#
#   scripts/macos/bundle.sh [--release] [--run [ARGS...]]
#
# Output: target/<debug|release>/Lime.app. --run starts it from the
# terminal (log output stays here) with ARGS.
#
# Signing: with the "Lime" certificate when it is available (a self-made
# code-signing certificate, no Apple account; see "The macOS app" in
# RELEASING-FROM-MAC.md), else ad hoc. A stable certificate keeps the app's identity the same from
# build to build, so the Keychain doesn't ask again after every update.
#   LIME_SIGN_KEYCHAIN  keychain holding the identity
#                       (default ~/Library/Keychains/lime-signing.keychain-db)
#   LIME_SIGN_KEYCHAIN_PASSWORD  its password (default: read from
#                       ~/.lime-signing/macos/keychain-password)
#   LIME_SIGN_IDENTITY  identity name or SHA-1 (default "Lime")
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
profile=debug
cargo_flags=()
run=0
run_args=()
while [ $# -gt 0 ]; do
  case "$1" in
    --release) profile=release; cargo_flags+=(--release) ;;
    --run) run=1; shift; run_args=("$@"); break ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

cd "$root"
cargo build -p lime-app ${cargo_flags[@]+"${cargo_flags[@]}"}

bundle_id="io.github.lime-project.lime"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
# CFBundleShortVersionString takes numbers only ("0.1.0-alpha.2" -> "0.1.0").
short="${version%%-*}"

app="target/$profile/Lime.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "target/$profile/lime-app" "$app/Contents/MacOS/Lime"

# The icon, from the 1024 px brand image (cached between builds).
icns="target/Lime.icns"
src="assets/brand/lime-icon-1024.png"
if [ ! -f "$icns" ] || [ "$src" -nt "$icns" ]; then
  set_dir="$(mktemp -d)/Lime.iconset"
  mkdir -p "$set_dir"
  for s in 16 32 128 256 512; do
    sips -z $s $s "$src" --out "$set_dir/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$src" --out "$set_dir/icon_${s}x${s}@2x.png" >/dev/null
  done
  iconutil -c icns "$set_dir" -o "$icns"
fi
cp "$icns" "$app/Contents/Resources/Lime.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Lime</string>
  <key>CFBundleDisplayName</key><string>Lime</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>Lime</string>
  <key>CFBundleIconFile</key><string>Lime</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$short</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSHumanReadableCopyright</key><string>Lime is free software under the GNU GPL 3.0.</string>
</dict>
</plist>
PLIST

keychain="${LIME_SIGN_KEYCHAIN:-$HOME/Library/Keychains/lime-signing.keychain-db}"
identity="${LIME_SIGN_IDENTITY:-Lime}"
pass="${LIME_SIGN_KEYCHAIN_PASSWORD:-}"
if [ -z "$pass" ] && [ -f "$HOME/.lime-signing/macos/keychain-password" ]; then
  pass="$(cat "$HOME/.lime-signing/macos/keychain-password")"
fi
if [ -f "$keychain" ] && security find-certificate -c "$identity" "$keychain" >/dev/null 2>&1; then
  [ -n "$pass" ] && security unlock-keychain -p "$pass" "$keychain"
  codesign --force --keychain "$keychain" -s "$identity" --identifier "$bundle_id" "$app"
  echo "Signed $app with \"$identity\""
else
  codesign --force -s - --identifier "$bundle_id" "$app"
  echo "Signed $app ad hoc (no \"$identity\" certificate found)"
fi

if [ "$run" = 1 ]; then
  exec "$app/Contents/MacOS/Lime" ${run_args[@]+"${run_args[@]}"}
fi
