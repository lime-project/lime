<p align="center">
  <img src="assets/brand/readme-hero-1600x700.png" alt="Lime, a music manager for Windows" width="100%">
</p>

# Lime

[![CI](https://github.com/lime-project/lime/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/lime-project/lime/actions/workflows/ci.yml)

Lime is a free music manager for Windows: rip CDs you can trust, keep your library lossless, and
put the best of it on your iPod.

**[Download Lime](https://github.com/lime-project/lime/releases/latest)** ·
**[Website](https://lime-project.github.io/lime/)** ·
[Report a bug](https://github.com/lime-project/lime/issues)

> **Alpha software.** Lime 0.1 is an early alpha with rough edges. Back up your music library
> (and your iPod) before you start, and please report what goes wrong.

## Features

- **Your library, lossless first.** Songs, albums, artists and genres; ratings, play counts,
  smart and manual playlists, tag and artwork editing, fast search, and folder organizing with undo.
  Import ratings, play counts and playlists from a library XML file.
- **Secure CD ripping.** Secure, Paranoid and Burst modes, verified against AccurateRip and the
  CUETools database (CTDB), with cue sheets and rip logs.
- **iPod sync that fits** *(experimental)*. Lime picks what goes on the iPod and in which format
  (original, Apple Lossless or AAC), so the most of your best music fits. Also syncs to folders,
  USB players and SD cards.
- **Album Flow, gatefold, Now Playing and a mini player.** A 3D album flow, an album grid with a
  gatefold view, a Now Playing screen with visualizers, and a compact mini player.
- **Missing tracks and watch folders.** Find the songs your albums are missing (via MusicBrainz),
  and import new music from watched folders automatically.
- **Soulseek integration.** An optional built-in Soulseek client. It stays off until you accept its
  agreement, and sharing is off by default.
- **Volume leveling.** Songs and albums play at a consistent loudness (ReplayGain), measured by
  Lime in the background.
- **Signed updates.** Lime only installs updates signed with the project's key.

<p align="center">
  <img src="assets/brand/readme-features-1600x900.png" alt="Lime features" width="100%">
</p>

## System requirements

- Windows 10 or Windows 11, 64-bit (x64)
- No administrator rights, account or extra runtimes needed
- For ripping: a CD or DVD drive. For iPod sync: an iPod that works in disk mode (iPod classic,
  nano 1st to 4th generation, mini, shuffle and earlier click-wheel models)

**Privacy:** Lime has no telemetry. Online lookups (album info, cover art, rip verification) are
opt-in.

**Mac and Linux:** coming later.

---

## For developers

Lime is a Rust workspace for Windows (MSVC toolchain).

```
cargo build --workspace --release      # target\release\Lime.exe
cargo test --workspace --release
```

The website lives in `site/` (Astro): `npm ci` and `npm run build`. Releases are built with
`lime-pack`; see [RELEASING.md](RELEASING.md).

| Crate | What it does |
|---|---|
| `lime` | The Win32 app (`Lime.exe`) |
| `lime-audio` | Playback: decoding, ReplayGain, resampling, WASAPI output, gapless |
| `lime-db`, `lime-search` | SQLite library with full-text search; forgiving search normalization |
| `lime-tags`, `lime-art` | Tag and artwork reading and writing; album-art lookup and decoding |
| `lime-scan`, `lime-organize` | Library folder scanning and watching; file organization with undo |
| `lime-smart`, `lime-titleformat` | Smart playlists; naming-template language |
| `lime-libxml` | Library XML import and export (playlists, play counts, ratings) |
| `lime-rip` | Secure CD ripping |
| `lime-ipod`, `lime-sync`, `lime-fit`, `lime-encode`, `lime-safefs` | Device sync, fit planning, transcoding, safe file operations on devices |
| `lime-slsk` | Optional Soulseek client |
| `lime-ops` | Library operations used by the app |
| `lime-update`, `lime-setup`, `lime-pack` | Updater, installer, release tool |

**Clean room.** All code in this repository is original. Where Lime needs a format or device
behavior that is not publicly documented (for example the iPod database), the behavior is studied
for interoperability only, described in our own words, and implemented from those notes and public
documentation. No third-party code, decompiled output or resources are copied. DRM is out of scope.

### Contributing and license

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md). Pull requests need a one-time
signature of the [CLA](CLA.md).

Copyright (C) 2026 The Lime project. Licensed under the GNU General Public License v3.0 only
(`GPL-3.0-only`); see [LICENSE](LICENSE). Third-party components keep their own licenses, listed
in `THIRD-PARTY-NOTICES.txt` in every release package.

Lime is an independent project, not affiliated with or endorsed by Apple Inc., Microsoft
Corporation, the Soulseek project, the MetaBrainz Foundation, AccurateRip or CUETools. iPod and
Apple Lossless are trademarks of Apple Inc. Windows is a trademark of the Microsoft group of
companies. Other names are the property of their respective owners and are used only to describe
compatibility.
