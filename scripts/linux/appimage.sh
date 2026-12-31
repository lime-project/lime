#!/bin/bash
# Build a Lime AppImage (run on Linux, or in a Linux container / CI).
#
#   scripts/linux/appimage.sh
#
# Produces target/release/Lime-<version>-<arch>.AppImage. Needs a release
# build of lime-app and, at runtime on the user's machine, the usual desktop
# libraries (ALSA, X11/Wayland, libxkbcommon) plus a GPU driver for wgpu;
# those are not bundled in this minimal alpha image. appimagetool is fetched
# on first run and cached in target/.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

case "$(uname -m)" in
  x86_64)  arch=x86_64 ;;
  aarch64|arm64) arch=aarch64 ;;
  *) echo "unsupported arch $(uname -m)" >&2; exit 1 ;;
esac
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"

echo "== building lime-app (release, $arch) =="
cargo build -p lime-app --release --locked
bin="$(cargo metadata --format-version 1 --no-deps 2>/dev/null | grep -o '"target_directory":"[^"]*"' | head -1 | cut -d'"' -f4)/release/lime-app"
[ -x "$bin" ] || bin="target/release/lime-app"
[ -x "$bin" ] || { echo "missing release binary" >&2; exit 1; }

app="target/Lime.AppDir"
rm -rf "$app"; mkdir -p "$app/usr/bin"
cp "$bin" "$app/usr/bin/lime"

# Icon (256px) + .desktop. The icon basename, the desktop Icon= key and the
# top-level .png must all match ("lime").
cp assets/brand/lime-256.png "$app/lime.png"
cp assets/brand/lime-256.png "$app/.DirIcon"
cat > "$app/lime.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Lime
Comment=Music player and library manager
Exec=lime
Icon=lime
Categories=AudioVideo;Audio;Player;
Terminal=false
DESKTOP

cat > "$app/AppRun" <<'APPRUN'
#!/bin/bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/lime" "$@"
APPRUN
chmod +x "$app/AppRun"

# appimagetool (cached). Run extracted so no FUSE is needed to BUILD.
tool="target/appimagetool-$arch.AppImage"
if [ ! -x "$tool" ]; then
  echo "== fetching appimagetool =="
  url="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$arch.AppImage"
  curl -fL --retry 5 --retry-delay 3 --retry-all-errors -o "$tool" "$url"
  [ -s "$tool" ] || { echo "appimagetool download failed" >&2; rm -f "$tool"; exit 1; }
  chmod +x "$tool"
fi

out="target/release/Lime-$version-$arch.AppImage"
mkdir -p target/release
echo "== packaging $out =="
ARCH="$arch" "$tool" --appimage-extract-and-run "$app" "$out" 2>/dev/null \
  || ARCH="$arch" "$tool" "$app" "$out"
chmod +x "$out"
echo "AppImage: $out ($(du -h "$out" | cut -f1))"
