# Lime 0.1.0-alpha.1

The first public alpha of Lime, a free music manager for Windows 10 and 11 (64-bit). This is an early build with rough edges: back up your music library before you start.

## What's in this alpha

- Music library: songs, albums, artists and genres, ratings, play counts, smart and manual playlists, tag and artwork editing, search, and folder organizing with undo.
- Library import from a library XML file (ratings, play counts and playlists).
- Secure CD ripping (Secure, Paranoid and Burst modes) with AccurateRip and CUETools database (CTDB) verification, cue sheets and rip logs.
- iPod sync that fits (experimental): Lime chooses what goes on the iPod and in which format, original, Apple Lossless or AAC. Sync to folders, USB players and SD cards too.
- Album Flow, an album grid with a gatefold view, Now Playing with visualizers, and a mini player.
- Missing tracks finder (via MusicBrainz) and watch folders that import new music automatically.
- Optional Soulseek client, off until you accept its agreement; sharing is off by default.
- Volume leveling (ReplayGain), measured in the background.
- Signed updates: Lime checks for a new alpha once a day (you can turn this off) and only installs updates signed with the project's key.
- No telemetry. Online lookups are off until you turn them on.

## Known issues

- iPod sync and CD ripping are new and haven't been tested on many devices and drives yet.
- Database signing for the iPod classic hasn't been tested on real hardware yet.
- An iPod database backup is taken automatically before every sync. You can restore it from the Sync dialog or File > Restore iPod Database.
- iPhone and iPod touch aren't supported. The iPod nano 5th and 6th generation are read-only.
- The Soulseek client is new. Transfers aren't remembered across restarts yet.
- The read offset of a CD drive can't be entered by hand yet; it is set up through AccurateRip.
- High-DPI layouts haven't been tested.
- Alpha builds aren't code-signed, so Windows SmartScreen may warn about the installer (More info, then Run anyway). Check the SHA-256 checksum first.
- Lime installs for the current Windows user only.
- Output is through the Windows audio mixer (shared mode); exclusive mode isn't available yet.
- Some formats Lime lists in the library (for example Opus, WavPack and Monkey's Audio) may not play yet.
- The portable version stores its data in your user profile and doesn't install updates itself.
- Portable copies show "Unknown app" in the Windows media controls.
- macOS and Linux versions aren't available yet.
- If Lime crashes, a crash report is saved on your PC under %LOCALAPPDATA%\Lime\crashes. Nothing is sent automatically.

## Reporting bugs

Please open an issue at https://github.com/lime-project/lime/issues with your Lime version (Help, About Lime), your Windows version, and what you did and what happened. Attach the crash report if there is one, and for ripping problems the rip's .log file. Don't attach your library database to a public issue.

Back up your library before trying new features. Thank you for testing Lime!
