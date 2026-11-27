---
title: Installing Lime
nav: Install
description: Download, check and install Lime, or use the portable version.
order: 1
---

Lime runs on **Windows 10 and Windows 11 (64-bit)**. It doesn't need administrator rights,
an account or any extra runtimes.

## Installer

1. Get `LimeSetup-<version>.exe` from the [download page](../../download/).
2. Optionally [check its SHA-256 checksum](../../download/#verify).
3. Run it. Because alpha builds aren't code-signed yet, Windows SmartScreen may say
   *“Windows protected your PC”*: click **More info**, then **Run anyway**.
4. Choose your options and click **Install**:
   - **Add Lime to the Start Menu** (on by default)
   - **Put a shortcut on the desktop**
   - **Open audio files with Lime** (adds Lime to *Open with*; it doesn't take over your file types)

Lime is installed for your Windows account only, in `%LOCALAPPDATA%\Programs\Lime`.
Installing for all users isn't available in the alpha.

### Silent install

For scripted installs: `LimeSetup-<version>.exe /S [/D=C:\path] [/desktop] [/nostartmenu] [/assoc]`.

## Portable zip

Unzip `Lime-<version>-portable.zip` anywhere and run `Lime.exe`. Nothing is installed and
nothing is written to the registry, but your library and settings are still stored in your
user profile (see [where Lime keeps its data](../data-locations/)). Portable copies tell you
when an update is available and open the download page; they don't update themselves.

## Updates

Installed copies check for a new alpha build at most once a day and ask before installing.
Updates are signed: Lime refuses any update that isn't signed with the project's key, or whose
download doesn't match the signed checksum. Before each upgrade the installer backs up your
library database to `%APPDATA%\Lime\backups` (the newest three are kept).

Turn automatic checks on or off under **Help › Automatically Check for Updates**, or check
right away with **Help › Check for Updates…**. An update check sends nothing but your Lime version.

## Uninstall

**Settings › Apps › Installed apps › Lime › Uninstall.** Your library, playlists and settings
are kept unless you tick *“Also remove my Lime library, settings and caches”*. Your music
files are never touched.
