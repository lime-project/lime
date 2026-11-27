---
title: Ripping a CD
nav: Rip a CD
description: Set up your drive once, then rip CDs securely with AccurateRip verification.
order: 4
---

Insert a CD and select its drive under **Devices** in the sidebar (or use **File › Rip CD…**).
Lime reads the table of contents and shows the tracks.

## Online lookups (optional)

Out of the box Lime doesn't connect to anything. Without lookups, names come from CD-Text when
the disc has it, and you can click any name to edit it. To get album names and covers, and to
verify rips, turn on **Look discs up online** in Preferences (or click the
*Turn on online lookups* badge in the rip view). Only disc IDs and the table of contents
are sent; see [Privacy](../../privacy/).

| Service | Used for |
|---|---|
| MusicBrainz | Album, artist and track names |
| Cover Art Archive | Front cover |
| AccurateRip | Verifying your rip; suggesting your drive's read offset |
| CUETools DB (CTDB) | A second, independent verification |

## Set up your drive (once)

Every CD drive reads audio a few samples early or late: its **read offset**. For bit-exact,
verifiable rips Lime needs to know it. The first time you use a drive, Lime shows a
**Set up** card with two ways to set it:

- **Use +N (AccurateRip)**: apply the offset AccurateRip lists for your drive model;
- **Detect from this disc**: if the disc is in the AccurateRip database, Lime works the offset
  out from it. The offset counts as confirmed once two different discs agree.

The card also lists what the drive can do (accurate stream, C2 error pointers, cache size,
CD-Text/ISRC).

## Rip

Choose the tracks (all are ticked to start with) and click **Rip**. The defaults are a good choice:

- **Secure** mode: every sector is read twice and compared, and mismatches are re-read.
  **Paranoid** is slower and stricter; **Burst** is fast but only reports errors.
- **Test & copy**: each track is read twice and the checksums compared.
- Output is **FLAC** with ReplayGain tags. Optionally add an **ALAC** and/or **AAC** copy;
  they go into `ALAC\` and `AAC\` folders under your music folder.
- Files are named `Album Artist\Album\01 - Title.flac`. You can change the naming template in the rip settings.
- Next to the files Lime writes a `.cue` sheet, a `.log`, an `.nfo`, an `.sfv` checksum file and
  `cover.jpg` (each can be turned off).

When a track is done you see whether AccurateRip and CTDB agree with it. The log ends with a
summary and a quality score. Ripped albums are added to your library automatically.

### Batch ripping

In the rip settings, set **When a disc is inserted** to **Show, rip & eject**: insert a disc, Lime rips
it and ejects it, insert the next one.

## Tips

- A scratched disc can take a long time in Secure mode: Lime keeps re-reading until it gets
  consistent data. If a track still can't be read reliably, the log says exactly where.
- Hidden audio before track 1 ("HTOA") is detected and can be ripped as track 0.
- Discs with pre-emphasis are flagged.
