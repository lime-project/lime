---
title: Where Lime keeps its data
nav: Data locations
description: The folders Lime uses, what's in them, and what's safe to delete.
order: 7
---

Lime leaves your music where it is. Its own data lives in two folders in your user profile
(type the path into Explorer's address bar to open one). Installed and portable copies use the
same folders.

## `%APPDATA%\Lime`: your library and settings

Back this folder up. It's small, and it holds everything you've built up in Lime.

| File or folder | Contents |
|---|---|
| `library.db` | The library: songs, ratings, play counts, playlists |
| `settings.json` | Preferences, window layout, drive read offsets |
| `miniplayer.json` | Mini player position and style |
| `drives.json` | CD drive profiles |
| `soulseek.json` | Soulseek settings, only if you enabled it (the password is encrypted for your Windows account) |
| `backups\` | Copies of `library.db` made before each upgrade (the newest three) |
| `organize-journals\` | Undo information for Organize and imports |
| `sync-records\` | What Lime has put on each iPod or sync folder |

## `%LOCALAPPDATA%\Lime`: caches (safe to delete)

| Folder | Contents |
|---|---|
| `art\` | Artwork thumbnails |
| `transcode\` | Files converted for iPod sync (up to 20 GB) |
| `cache\online\` | MusicBrainz and Cover Art Archive answers (kept 30 days) |
| `updates\` | Downloaded updates |
| `logs\update.log` | Update log |

Quit Lime before deleting anything. Caches are rebuilt as needed.

The installed program itself lives in `%LOCALAPPDATA%\Programs\Lime`.

## Moving to a new PC

Install Lime on the new PC, quit it, and copy `%APPDATA%\Lime` over. If your music is in a
different place on the new PC, add the new folder with **File › Add Folder to Library…**.
