# Lime website

The public website for Lime: a static [Astro](https://astro.build) site with
zero client-side JavaScript apart from a few lines that add keyboard support
to the screenshot lightbox. The design is a deliberate early-2000s software
product site: fixed-width centred page, green banner with tab navigation, a boxed
table of contents on docs pages. All artwork is original. No cookies, analytics or
third-party requests.

```
site/
  astro.config.ts          site + base path (from src/config.ts / env)
  src/config.ts            REPO_URL, SITE_URL, BASE_PATH placeholders; every link derives from here
  src/data/release.json    current version, file names, sizes, SHA-256 (updated at release)
  src/content/news/*.md    News (release posts)
  src/content/docs/*.md    Docs (ordered by `order`; `nav` is the short label in the docs column)
  src/pages/               Home, Features, Screenshots, Download, Docs, FAQ, News, Privacy, Legal, 404
  src/layouts/Base.astro   banner, tab bar, optional docs column (left) or `slot="right"` column
                           (home: at a glance, screenshot thumbnails, help links), footer
  src/components/          Box (titled box), Icon (original SVG icons for the home feature list
                           and notes), Shot (screenshot + CSS lightbox), Note,
                           Badge88 (the footer's original 88x31 "Made with Rust" button)
  src/styles/global.css    all styling (one file)
  src/assets/screenshots/  app screenshots (PNG; converted to AVIF/WebP at build time)
  src/assets/brand/        Lime icon renders (from the app's own icon code)
  public/updates/alpha.json  the app's signed update feed (placeholder until release)
  scripts/                 icons, OG image, release import, screenshot helpers
  tools/icon-export/       tiny Rust program that renders crates/lime/src/icon.rs to PNG/ICO
```

## Develop

Requires Node 22.12+ (CI uses Node 24).

```powershell
cd site
npm install
npm run dev          # http://localhost:4321/REPO/  (base path from src/config.ts)
npm run build        # type-check (astro check) + build into dist/
npm run preview      # serve dist/ locally
```

## Placeholders to fill in

All in `src/config.ts`:

| Constant | Example |
|---|---|
| `REPO_URL` | `https://github.com/someone/lime` |
| `SITE_URL_DEFAULT` | `https://someone.github.io` (or your custom domain) |
| `BASE_PATH_DEFAULT` | `/lime/` for a project page, `/` for a custom domain |
| `SITE.license` / `SITE.licenseName` | SPDX id and display name of Lime's license (`GPL-3.0-only`, `GNU GPL v3`; keep in sync with `Cargo.toml`) |

`RELEASES_URL`, the issue link, release-asset links (`…/releases/download/v<version>/<file>`),
the license and third-party-notices links and `UPDATE_FEED_URL` are derived from these.
Check that `THIRD-PARTY-NOTICES.txt` and `LICENSE` exist at the repository root (or adjust the two
URLs in `src/config.ts`).

When building in GitHub Actions, `SITE_URL` and `BASE_PATH` are taken from the Pages settings
automatically (environment variables override `src/config.ts`).

## Deploy (GitHub Pages)

`.github/workflows/site.yml` (at the repository root) builds `site/` and deploys it on every push
to `main` that touches `site/`, or manually via *Run workflow*.

1. Repository **Settings › Pages › Build and deployment › Source: GitHub Actions**.
2. Push. The site appears at `https://<user>.github.io/<repo>/`.
3. Custom domain: set it under Settings › Pages; the workflow picks up the new origin and `/`
   base path on the next run.

## Releasing a new version

After `lime-pack` has produced `dist\<version>\` with the **release** key (not the DEV key):

```powershell
cd site
npm run release:import -- ..\dist\0.1.0-alpha.1 --date 2026-11-27 --publish
```

This
* reads `SHA256SUMS.txt` and the file sizes into `src/data/release.json`
  (the Download page shows the checksums only when `"published": true`, so leave out
  `--publish` for dry runs), and
* copies the signed feed `alpha.json` to `public/updates/alpha.json`.

Then add a post in `src/content/news/` (copy the frontmatter of an existing one), upload
`LimeSetup-<v>.exe`, `Lime-<v>-portable.zip` and `SHA256SUMS.txt` to a GitHub release tagged
`v<version>`, and push. The asset file names must match `release.json`.

**Do not publish** the `dist\0.1.0-alpha.1` currently on the development machine: it was signed
with the DEV key. Its checksums are intentionally not in `release.json`.

### The update feed

The site serves the updater feed at `SITE_URL + BASE_PATH + updates/alpha.json`
(`UPDATE_FEED_URL` in `src/config.ts`). The app's compile-time feed URL
(`UPDATE_FEED_URL` in `crates/lime-update/src/lib.rs`, derived as `<homepage>/updates/<channel>.json` from `homepage` in the root `Cargo.toml` `[workspace.package]`; set that to `SITE_URL + BASE_PATH`, no trailing slash)
must be set to that address before building the release. The placeholder file in
`public/updates/` is rejected by Lime (it has no valid signature), so publishing the site before
the release is harmless.

## Icons and social image

```powershell
npm run icons   # needs Rust: renders the app icon via tools/icon-export -> public/favicon.ico, public/icons/*, src/assets/brand/*
npm run og      # rebuilds public/og.png (1200x630): green banner + the icon
```

## Screenshots

The app screenshots contain **no personal data**: they were taken from a freshly built Lime run
against a scratch profile with an invented library.

```powershell
# 1. fictional library: silent FLAC files + original procedural covers (needs ffmpeg + metaflac)
node scripts/demo-library.mjs C:\tmp\limeshot\Music
# 2. build Lime, start it once with a scratch profile and pick C:\tmp\limeshot\Music as the music folder
$env:CARGO_TARGET_DIR = 'D:\Dev\rustbar\target-site'; cargo build --release -p lime
$env:APPDATA='C:\tmp\limeshot\home\AppData\Roaming'; $env:LOCALAPPDATA='C:\tmp\limeshot\home\AppData\Local'
..\target-site\release\Lime.exe   # let the first scan finish, then close Lime
# 3. capture (starts Lime with the scratch profile, captures only its window, closes it)
.\scripts\shot.ps1 -Exe ..\target-site\release\Lime.exe -Root C:\tmp\limeshot\home -Out np.png `
   -LimeArgs '--open-dialog','albumflow' -Env @{ LIME_NP_DEMO='12'; LIME_VIS_SYNTH='1'; LIME_RIP_SIM_ONLY='1' } -Wait 9
```

Recipes used: `--open-dialog browser,demo` (songs),
`grid,grid-open:2` (gatefold), `albumflow` + `-Keys 'LimeAlbumFlow|39|11'` (3D flow),
`ripview-rip` + `LIME_RIP_SIM=1` (ripping), `LIME_MINI=1 LIME_VIS_SYNTH=1` + `-TitleLike Lime`
(mini player). Every image in `src/assets/screenshots/` appears on the Screenshots page.
`LIME_RIP_SIM_ONLY=1` hides the PC's real drives. Check every image before committing it.

To review the built site: `npm run preview`, then
`node scripts/shots.mjs <out-dir> [base-url]` (uses playwright-core with an installed Chromium/Edge; set
`CHROME_PATH` if needed).
