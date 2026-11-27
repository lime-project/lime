---
title: Reporting bugs
nav: Report a bug
description: How to report a problem so it can be fixed quickly.
order: 8
---

This is an alpha, so bug reports help a lot.

1. Check the known issues in the [latest release notes](../../news/).
2. Open a new issue on GitHub (the **Report a bug** link at the bottom of every page).
3. Tell us:
   - your Lime version (**Help › About Lime**) and your Windows version;
   - what you did, what you expected, and what happened instead;
   - for ripping problems: the drive model and the rip's `.log` file;
   - for update problems: `%LOCALAPPDATA%\Lime\logs\update.log`;
   - if Lime closed unexpectedly: the crash report from `%LOCALAPPDATA%\Lime\crashes` (Lime offers to copy it the next time it starts; it leaves out user names and personal paths);
   - a screenshot, if something looks wrong.

Please don't attach your `library.db` or other personal files to a public issue. If something
private is needed to reproduce a problem, we'll ask for a private way to share it.

## Security problems

Please don't report security problems in a public issue. Use the *Report a vulnerability*
button on the repository's **Security** tab instead.
