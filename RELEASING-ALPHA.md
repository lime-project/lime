# Releasing a cross-platform Lime alpha (Windows + macOS + Linux)

A runbook for cutting an alpha that ships all three platforms. It wraps the
existing [RELEASING-FROM-MAC.md](RELEASING-FROM-MAC.md) (Windows build, feed
signing, GitHub/website publish — unchanged) and adds the macOS `.dmg` and
Linux AppImage produced by the packaging scripts.

Run everything from a checkout at the release commit on a Mac. You need: Rust
(`rustup`), the ed25519 **feed signing key** (plaintext copy, see
RELEASING-FROM-MAC.md §0), the "Lime" code-signing keychain (set up already,
see RELEASING-FROM-MAC.md → "The macOS app"), Node 24 for the website, and
`gh` (optional). For the Linux AppImage you need either a Linux machine, CI,
or Docker/colima on the Mac.

---

## 1. Bump the version

Edit the workspace version in `Cargo.toml`:

```toml
version = "0.1.0-alpha.3"
```

Then `cargo update -p lime-app` (or `cargo build -p lime-app`) so `Cargo.lock`
picks it up. Commit the bump.

Everything downstream (`.app`/`.dmg` name, AppImage name, feed `version`) is
derived from this string, so this is the only place to change it.

---

## 2. Build the Windows files (GitHub)

Unchanged from before: RELEASING-FROM-MAC.md **§1** (build on the Windows
runner) and **§2** (download + checksum them). The Windows build never sees
the signing key.

---

## 3. Build the macOS app and DMG (local)

```sh
scripts/macos/dmg.sh --release
```

Produces, signed with the "Lime" certificate:

- `target/release/Lime.app`
- `target/release/Lime-<version>.dmg`  ← the release artifact

Sanity check it mounts and the app is signed:

```sh
hdiutil attach -nobrowse /tmp/m target/release/Lime-*.dmg   # or just double-click
codesign -dv target/release/Lime.app      # Identifier=io.github.lime-project.lime
```

Notes: this is **not** Apple-notarized (no developer account), so first launch
needs System Settings → Privacy & Security → "Open Anyway". The "Lime"
certificate only keeps the app's identity stable across updates.

---

## 4. Build the Linux AppImage

On a Linux machine or CI:

```sh
scripts/linux/appimage.sh          # → target/release/Lime-<version>-x86_64.AppImage
```

Or on the Mac via Docker/colima (produces an **arm64** image unless you force
`--platform linux/amd64`):

```sh
colima start --cpu 4 --memory 6
docker run --rm \
  -v "$PWD":/src:ro -v lime-cargo:/usr/local/cargo -v lime-target:/w/target \
  -w /w rust:latest bash -c '
    apt-get update -qq && apt-get install -y -qq --no-install-recommends libasound2-dev pkg-config curl file
    cp -r /src/scripts /src/assets /src/Cargo.toml /src/Cargo.lock /w/; ln -s /src/crates /w/crates; ln -s /src/vendor /w/vendor
    cd /w && cargo fetch --locked && bash scripts/linux/appimage.sh'
# artifact lands in the lime-target volume at target/release/*.AppImage
docker run --rm -v lime-target:/t rust:latest cp /t/release/Lime-*-*.AppImage /t/  # then `docker cp`, or build on real Linux
colima stop
```

The AppImage bundles only the Lime binary. On the user's machine it needs
FUSE (or `./Lime.AppImage --appimage-extract-and-run`) plus the usual desktop
libraries (ALSA, X11/Wayland, libxkbcommon) and a working GPU driver for wgpu.

---

## 5. Test before signing

- **Linux (required — nobody has run the GUI on Linux yet):** launch the
  AppImage on a real Linux desktop; play a song, open Soulseek, check the
  window renders. A container has no display, so this must be real hardware.
- **macOS:** open the DMG, drag to Applications, launch; confirm playback,
  Now Playing (Control Center / media keys) and the menu bar says "Lime".
- **Workspace tests:** `cargo test --workspace` on the Mac. For Linux tests,
  reuse the container from §4 (must `cargo fetch --locked` first, or the
  About→Licenses notices test fails on an uncached crate).

---

## 6. Sign the update feed

Unchanged: RELEASING-FROM-MAC.md **§3** (`lime-pack sign` with your key). Do
this even if nothing else changed — the alpha.2 feed signature expires
28 December (see "Refresh the feed without a new release").

---

## 7. Publish

Unchanged: RELEASING-FROM-MAC.md **§4** (GitHub release) and **§5** (website).
Attach all three artifacts to the GitHub release:

- `Lime-<version>-setup.exe` (or the Windows zip) + its checksum
- `Lime-<version>.dmg`
- `Lime-<version>-x86_64.AppImage`

### Release-notes boilerplate for the new platforms

> **macOS:** unsigned by Apple. On first launch, approve Lime in System
> Settings → Privacy & Security → "Open Anyway".
>
> **Linux (AppImage):** `chmod +x Lime-*.AppImage && ./Lime-*.AppImage`.
> Needs FUSE and a desktop with a GPU driver; if it won't start, try
> `./Lime-*.AppImage --appimage-extract-and-run`.

---

## Not in this alpha (deferred)

In-app auto-update (ships manual-download), arm64 Linux, Apple notarization,
automated CI release jobs. Track these for the next milestone.
