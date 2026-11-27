---
title: Syncing an iPod
nav: Sync an iPod
description: Fill an iPod classic or nano with the best of your library (experimental).
order: 5
---

<div class="note warn" role="note"><div><strong>Experimental.</strong> iPod sync works on the
devices we've tested, but it's new. Before every sync, Lime backs up the iPod's database to
<code>%LOCALAPPDATA%\Lime\ipod-backups</code> (the last 10 per iPod) and does not sync if the backup
fails. To go back to an earlier state, use <strong>Restore database</strong> in the Sync dialog
or <strong>File › Restore iPod Database</strong>. Music files are not part of the backup, so keep
your music library backed up as well.</div></div>

## Supported devices

| Works | Doesn't work |
|---|---|
| iPod classic, iPod with video, iPod photo, earlier click-wheel iPods | iPhone, iPod touch |
| iPod nano, 1st to 4th generation | iPod nano 5th and 6th generation (read-only) |
| iPod mini, iPod shuffle | |

The iPod must be in **disk mode**: it shows up as a drive in Explorer. For an iPod classic or a
3rd/4th-generation nano, Lime needs to read the device's ID; if it can't, it writes nothing and
asks you to reconnect.

## How the fit works

Choose **File › Sync iPod…**. Lime looks at the iPod's free space and your library, and plans
what to put on it:

- Songs you rate highly and play often come first; songs you skip come last.
- Each song gets a format: **original** (if the iPod can play it), **Apple Lossless**, or
  **AAC** from 192 down to 96 kbps (the Windows AAC encoder tops out at 192). Lime chooses the best quality that still lets the most music fit.
- Albums that are nearly complete get completed rather than left with a few songs missing.
- Choose a strategy under **Fill with** (*Most music*, *Balanced* or *Best quality for favourites*),
  and the lowest and highest quality you'll accept.

The list on the right shows what will be added, re-encoded or removed. Select a song and the
**Why?** box explains the decision. Use **Always include these playlists** for must-haves, or
**Manually** to sync only those playlists.

Click **Sync**. Converted files are cached in `%LOCALAPPDATA%\Lime\transcode` (up to 20 GB), so
the next sync is quick. Play counts and ratings from the iPod are merged back into your library.

## Other players and folders

**File › Sync to Folder…** works the same way for a USB player, an SD card or any folder. Choose
*Plays FLAC and Ogg too* if your player supports them, and Lime copies those files as they are.
