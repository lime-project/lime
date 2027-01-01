# Lime 0.1.0-alpha.3

Lime now runs on **macOS and Linux**, alongside Windows. This is the first
cross-platform alpha of Lime, a free music manager. It is early software:
back up your music library before you start.

## New: macOS and Linux

The same Lime — library, playback, search, the Midnight look, Album Flow, the
album grid, the mini player, Settings, Get Info, smart playlists and iPod
sync — now has native macOS and Linux builds.

- **macOS** (`Lime-0.1.0-alpha.3.dmg`): drag Lime to Applications. Lime is not
  notarized by Apple yet, so on first launch approve it in **System Settings
  > Privacy & Security > Open Anyway**.
- **Linux** (`Lime-0.1.0-alpha.3-x86_64.AppImage`): `chmod +x` and run it. It
  needs FUSE and a desktop with a working GPU driver; if it will not start,
  try `./Lime-0.1.0-alpha.3-x86_64.AppImage --appimage-extract-and-run`.
- **Windows** (`LimeSetup-0.1.0-alpha.3.exe` / portable zip): as before.

## New: Soulseek

Find and download music on the Soulseek network from inside Lime (sidebar >
NETWORK > Soulseek), with results grouped into album folders, download
checks, album-cover fetching and automatic import. Sharing is off unless you
turn it on. A **Missing Tracks** view (sidebar > LIBRARY > Missing) compares
your albums against MusicBrainz and can look for the gaps on Soulseek.

## Also in this release

- macOS media controls: Lime appears in Control Center / Now Playing and
  responds to the keyboard media keys. The same works through MPRIS on Linux.
- Watch folders: new music dropped into a folder you choose is imported
  automatically (Settings > Import).
- Security: fixed crashes that a deliberately malformed audio file could
  trigger.

## Experimental / known limits

- The macOS and Linux builds are new; please report anything broken.
- iPod sync on macOS and Linux is experimental.
- CD ripping stays Windows-only; it is not in the macOS and Linux builds yet.
- The in-app updater runs on Windows only; on macOS and Linux, download new
  versions from the releases page.
- Earlier known issues still apply:
  https://github.com/lime-project/lime/releases/tag/v0.1.0-alpha.1

## Reporting bugs

Please open an issue at https://github.com/lime-project/lime/issues with your
Lime version (Help > About Lime), your operating system, and what you did and
what happened. Don't attach your library database to a public issue.

Thank you for testing Lime!
