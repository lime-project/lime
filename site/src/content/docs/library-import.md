---
title: Importing a library file
nav: Import a library
description: Bring ratings, play counts and playlists over from another music player's XML library file.
order: 3
---

Many music players can share their library as an XML library file. Lime can read such a file
and bring over what took you years to build up.

## 1. Find the XML file

In your old player, turn on the option that shares or exports its library as XML, then note
where the file is saved (usually in your *Music* folder). Lime reads the `.xml` file only.

## 2. Import

Choose **File › Import Library…** and pick the XML file. Lime imports:

- every track, reading its tags from the file itself and filling blanks from the library file;
- **play counts, skip counts, last played** and **date added**;
- **ratings** (song and album ratings) and the checked/unchecked state;
- **playlists and playlist folders**; smart playlists become Lime smart playlists
  where possible, otherwise a snapshot of their contents.

Songs whose files can't be found are still recorded, as *dead tracks* (see
**Library › Show Dead Tracks**). If your music has moved since, Lime lets you map the old
music folder to its new location.

You can import again later: songs are updated, not duplicated.

## Going back

**File › Export Library…** writes `Lime Library.xml` in the same XML format, so your ratings and
playlists can travel the other way too (smart playlists are exported as their current contents).
