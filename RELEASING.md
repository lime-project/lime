# Releasing Lime

Everything goes through `lime-pack` (crates/lime-pack). Output lands in
`dist\<version>\`. Without a Windows PC, see
[RELEASING-FROM-MAC.md](RELEASING-FROM-MAC.md): GitHub Actions builds the
files and you sign the feed locally.

## 0. One-time: project addresses and license

* **Project URL / contact.** Set `repository` and `homepage` under
  `[workspace.package]` in the root `Cargo.toml` (they hold the `OWNER/REPO`
  placeholders until then) and the same values in `site/src/config.ts`
  (`REPO_URL`, `SITE_URL_DEFAULT`, `BASE_PATH_DEFAULT`). That one setting
  drives:
  * the User-Agent of online lookups, `Lime/<version> ( <homepage> )`.
    MusicBrainz requires a meaningful User-Agent with a way to contact the
    application's maintainers; the page must say how to reach you (e.g. the
    repository's issue tracker);
  * the update feed, `<homepage>/updates/<channel>.json`;
  * the default download / release-page links in the signed feed
    (`<repository>/releases/download/v<version>/…`, `…/releases/tag/v<version>`);
  * the About box links (`crates/lime-update/src/links.rs`).

  `lime-pack build` refuses to package while the placeholders are there
  (`--allow-dev-key` lets local test builds through).
* **License.** The repository ships `LICENSE` (the unmodified GNU GPL v3
  text), matching `license = "GPL-3.0-only"` in `Cargo.toml` and the
  website's `SITE.license`. `lime-pack` writes `LICENSE.txt` (a short
  "Lime is free software" header with the source URL and the trademark
  notice, then the GPL text) and `THIRD-PARTY-NOTICES.txt` (every dependency's license and
  notice files, from `cargo metadata`; needs the crates downloaded, i.e.
  run a normal build first) into the installer and the portable zip.
* **Soulseek.** Lime logs in as an experimental client (major 177) with its
  own minor version 19533 (`lime_slsk::LIME_MINOR_VERSION`); announce it
  when publishing (see `crates/lime-slsk/README.md`).

## 1. One-time: the update-signing key

Lime only installs updates whose feed is signed with a key embedded in
`crates/lime-update/keys/release_ed25519.pub`. Until that file holds a
release key it holds the **DEV key**, and `lime-pack build` refuses to
package (`--allow-dev-key` is for local test builds only).

```powershell
cargo run -p lime-pack -- keygen --install-pub            # default: %USERPROFILE%\.lime-signing\lime_ed25519.key
cargo run -p lime-pack -- export-key --key $HOME\.lime-signing\lime_ed25519.key --out E:\lime-key-backup.key
```

* The key file is created new, with an owner-only ACL, and is
  DPAPI-encrypted for your Windows account (it only works for you, on this
  PC). `export-key` writes a plaintext copy for an **offline** backup (USB
  stick in a drawer); without a backup, a lost key means no more updates.
* `keygen` refuses any path inside the source tree (junctions and `..`
  resolved). Never commit `*.key` files.

## 2. Build and package

```powershell
cargo run -p lime-pack --release -- build --key $HOME\.lime-signing\lime_ed25519.key
```

`--base-url` (where the setup will be downloaded from) and `--page-url` (the
release notes page) default to the GitHub release of this version under
`repository`; pass them to publish somewhere else.

This compiles Lime.exe and the setup stub (static CRT,
delay-loaded non-system DLLs, `--remap-path-prefix` for the cargo home and
the workspace, so no build-machine paths end up in the binaries), then writes
`LimeSetup-<v>.exe`, `Lime-<v>-portable.zip`, `alpha.json` (signed feed) and
`SHA256SUMS.txt`.

## 3. Authenticode (when a code-signing certificate is available)

Sign the binaries first, then the setup, **then** produce the feed (the feed
records the SHA-256 of the final, signed setup):

```powershell
$st = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe"
$ts = "http://timestamp.digicert.com"      # your CA's RFC 3161 timestamp server
$bin = "target-pack\release"

# a) build once without --key, then sign the program files in place
cargo run -p lime-pack --release -- build
& $st sign /fd SHA256 /tr $ts /td SHA256 /a "$bin\Lime.exe"

# b) repackage around the signed binaries (do NOT sign lime-setup.exe, the stub:
#    data is appended to it; the finished setup is signed in c)
cargo run -p lime-pack --release -- build --skip-build

# c) sign the setup; LimeSetup finds its payload behind the signature
& $st sign /fd SHA256 /tr $ts /td SHA256 /a "dist\<v>\LimeSetup-<v>.exe"
& $st verify /pa /v "dist\<v>\LimeSetup-<v>.exe"

# d) the signed feed for the signed setup, and fresh checksums
cargo run -p lime-pack -- sign --key $HOME\.lime-signing\lime_ed25519.key `
    --setup "dist\<v>\LimeSetup-<v>.exe" --url <repository>/releases/download/v<v>/LimeSetup-<v>.exe `
    --out "dist\<v>\alpha.json"
Get-FileHash dist\<v>\* -Algorithm SHA256       # update SHA256SUMS.txt
cargo run -p lime-pack -- verify --manifest "dist\<v>\alpha.json" --setup "dist\<v>\LimeSetup-<v>.exe"
```

`/a` picks the best certificate from your store; use `/f cert.pfx /p ...`,
`/n "Subject"` or your signing service's tooling instead as appropriate.
The installed `uninstall.exe` is the setup stub and stays unsigned.

## 4. Before publishing

* `cargo test --workspace --release` passes.
* `cargo run -p lime-pack --release -- e2e --key ...` (update end to end, in
  a scratch folder and a test registry key; it drives the installed
  Lime.exe's `--update-apply` switch, which exists only in the e2e's
  dev-feed builds).
* Publish only what `.gitignore` lets through: private reference material
  and notes (`docs/`, `orig/` and the other folders in `.gitignore`) never
  leave this machine, and nothing public links to them.
* Online lookups only read from MusicBrainz, the Cover Art Archive,
  AccurateRip and the CUETools database; Lime never submits to them. Cover
  images are fetched by each user's own copy of Lime and stored only on
  that PC; the project does not host or redistribute them.
