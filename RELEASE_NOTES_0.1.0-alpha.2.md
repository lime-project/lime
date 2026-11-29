# Lime 0.1.0-alpha.2

A bugfix update to the first public alpha of Lime, a free music manager for Windows 10 and 11 (64-bit). Back up your music library before you start.

## Fixed

- After a CD rip, View Log, View .nfo and Show Folder now open the log, the .nfo file and the album folder. Before, they opened the iPod Sync dialog.
- iPod sync now offers AAC from 96 to 192 kbps only, the range the Windows AAC encoder supports. AAC 256 and AAC 320 are no longer shown in the plan or in the quality limits. A limit saved at 256 or 320 now means AAC 192.
- In the Sync dialog and other dialogs, the selected item in a list stays readable when the dialog isn't the active window.
- The message shown when a sync finishes now belongs to the Sync dialog, so closing it no longer unlocks the main window while the Sync dialog is still open.
- Lime no longer starts the graphics device while it is closing, which could crash Lime on exit.

## Known issues

- The known issues listed for 0.1.0-alpha.1 still apply: https://github.com/lime-project/lime/releases/tag/v0.1.0-alpha.1

## Reporting bugs

Please open an issue at https://github.com/lime-project/lime/issues with your Lime version (Help, About Lime), your Windows version, and what you did and what happened. Attach the crash report if there is one, and for ripping problems the rip's .log file. Don't attach your library database to a public issue.

Thank you for testing Lime!
