# Releasing Lime from a Mac (or Linux)

Lime is a Windows program, so the Windows files are built by GitHub Actions
on a Windows runner. That build never sees the update-signing key: the signed
update feed (`alpha.json`) is made afterwards on your own machine with
`lime-pack sign`. This page is the macOS / Linux version of
[RELEASING.md](RELEASING.md); read that first for the background (keys,
feed, checksums).

You need: a checkout of this repository at the release commit, Rust
(`rustup`), Node.js 24 for the website, and optionally the GitHub CLI (`gh`).
Authenticode signing (RELEASING.md step 3) needs Windows and is not covered
here; alpha builds are not code-signed.

## 0. The signing key on the Mac

The release key on the Windows PC is DPAPI-encrypted and only works there.
On the Mac you use the **plaintext** copy (made on Windows with
`lime-pack export-key`, kept in your password manager or offline backup).

* Put it **outside the repository**, readable only by you, for example:

  ```sh
  mkdir -p ~/.lime-signing && chmod 700 ~/.lime-signing
  # paste the key file's contents (all lines) from the password manager:
  pbpaste > ~/.lime-signing/lime_ed25519.key
  chmod 600 ~/.lime-signing/lime_ed25519.key
  ```

  Better still, keep it on an encrypted disk image (Disk Utility, File >
  New Image > Blank Image, encryption AES-256) and mount it only while
  signing, or delete the file when you are done
  (`rm ~/.lime-signing/lime_ed25519.key`; the password manager keeps the
  copy). A file with only the key line also works.
* Never commit it, never put it in a synced folder (iCloud Drive, Dropbox)
  and never paste it into a GitHub secret, issue or chat. `*.key` is in
  `.gitignore`, but do not rely on that.
* Check it is the release key: the key id must be the one in
  `crates/lime-update/keys/release_ed25519.pub`.

  ```sh
  cargo run -p lime-pack -- pubkey --key ~/.lime-signing/lime_ed25519.key
  ```

`lime-pack` on macOS reads plaintext key files only; a DPAPI file (its key
line starts with `dpapi:`) is refused with an explanation.

## 1. Build the Windows files on GitHub

1. Make sure the version in the root `Cargo.toml` (`[workspace.package]
   version`) is the one you are releasing, the release notes file
   `RELEASE_NOTES_<v>.md` is written, and CI on `main` is green.
2. Start the build, either
   * in the browser: Actions > **Release (Windows build)** > Run workflow,
     pick the branch (usually `main`), type the version (e.g.
     `0.1.0-alpha.2`, no `v`), Run; or
   * with the GitHub CLI:

     ```sh
     gh workflow run release-windows.yml -f version=0.1.0-alpha.2
     gh run watch
     ```

   Pushing a tag `v<version>` also starts it.
3. The workflow runs the tests, then `lime-pack build` **without** `--key`,
   and uploads the artifact `Lime-<v>-windows` with `LimeSetup-<v>.exe`,
   `Lime-<v>-portable.zip`, `SHA256SUMS.txt` and `BUILD-INFO.txt` (commit and
   run, for your records). The run's summary page shows the checksums too.

## 2. Download and check the files

Use a folder named exactly after the version (the website import reads the
version from the folder name). `dist/` is in `.gitignore`.

```sh
V=0.1.0-alpha.2
mkdir -p dist/$V
gh run download <run-id> -n Lime-$V-windows -D dist/$V   # or download the zip from the run page and unzip it there
cd dist/$V
shasum -a 256 -c SHA256SUMS.txt
```

Both lines must say `OK`. Also compare them with the checksums on the run's
summary page, and check `BUILD-INFO.txt` names the commit you meant to
release.

## 3. Sign the update feed

From the repository root, at the same commit the workflow built:

```sh
V=0.1.0-alpha.2
cargo run -p lime-pack -- sign \
    --key ~/.lime-signing/lime_ed25519.key \
    --setup dist/$V/LimeSetup-$V.exe \
    --url https://github.com/lime-project/lime/releases/download/v$V/LimeSetup-$V.exe \
    --page-url https://github.com/lime-project/lime/releases/tag/v$V \
    --version $V \
    --min-supported 0.1.0-alpha.1 \
    --notes RELEASE_NOTES_$V.md \
    --out dist/$V/alpha.json

cargo run -p lime-pack -- verify --manifest dist/$V/alpha.json --setup dist/$V/LimeSetup-$V.exe
```

`verify` must print `signature OK` with the release key id and `size and
SHA-256 match`. (`--page-url` and `--min-supported` match what `lime-pack
build --key` would write on Windows; the channel defaults to `alpha`.)

Add the feed to the checksums and recheck:

```sh
cd dist/$V
shasum -a 256 alpha.json >> SHA256SUMS.txt
shasum -a 256 -c SHA256SUMS.txt
```

Now lock away or delete the key file (section 0).

## 4. Create the GitHub release

Tag the commit the workflow built (`BUILD-INFO.txt`) and attach
`LimeSetup-<v>.exe`, `Lime-<v>-portable.zip`, `alpha.json` and
`SHA256SUMS.txt` (not `BUILD-INFO.txt`):

```sh
V=0.1.0-alpha.2
gh release create v$V --target <commit> --prerelease \
    --title "Lime $V" --notes-file RELEASE_NOTES_$V.md \
    dist/$V/LimeSetup-$V.exe dist/$V/Lime-$V-portable.zip dist/$V/alpha.json dist/$V/SHA256SUMS.txt
```

Download URLs must match the `--url` you signed:
`https://github.com/lime-project/lime/releases/download/v<v>/LimeSetup-<v>.exe`.

## 5. Publish on the website

The website hosts the update feed that installed copies of Lime check.

```sh
cd site
npm ci
npm run release:import -- ../dist/0.1.0-alpha.2 --publish
git add src/data/release.json public/updates/alpha.json
git commit -m "Publish Lime 0.1.0-alpha.2 downloads and update feed"
git push
```

The **Website** workflow deploys it. Afterwards check that
`https://lime-project.github.io/lime/updates/alpha.json` serves the new
feed and that the Download page shows the new checksums.

## Refresh the feed without a new release

A signed feed is valid for **30 days** (`expires`). After that, installed
copies of Lime refuse it until a freshly signed one is published, so re-sign
the current release's feed before it expires, even when there is no new
version. Check the date with:

```sh
curl -s https://lime-project.github.io/lime/updates/alpha.json | grep expires   # Unix seconds
```

Re-sign the release that is already published (same setup file, same URLs):

```sh
V=0.1.0-alpha.2      # the version currently on the website
mkdir -p dist/$V
gh release download v$V --repo lime-project/lime -p "LimeSetup-$V.exe" -D dist/$V
cargo run -p lime-pack -- sign \
    --key ~/.lime-signing/lime_ed25519.key \
    --setup dist/$V/LimeSetup-$V.exe \
    --url https://github.com/lime-project/lime/releases/download/v$V/LimeSetup-$V.exe \
    --page-url https://github.com/lime-project/lime/releases/tag/v$V \
    --version $V \
    --min-supported 0.1.0-alpha.1 \
    --notes RELEASE_NOTES_$V.md \
    --out site/public/updates/alpha.json
cargo run -p lime-pack -- verify --manifest site/public/updates/alpha.json --setup dist/$V/LimeSetup-$V.exe
git add site/public/updates/alpha.json
git commit -m "Refresh the alpha update feed"
git push
```

Only the website copy matters to installed copies of Lime; the `alpha.json`
attached to the GitHub release can stay as it is. Lock away or delete the key
file afterwards (section 0).

## The macOS app (Lime.app)

`scripts/macos/bundle.sh` builds `target/<debug|release>/Lime.app` from
`crates/lime-app` (the name, icon and bundle id `io.github.lime-project.lime`
come from the bundle) and signs it. `--release` builds the release profile;
`--run ARGS` starts it from the terminal.

Lime.app is signed with **"Lime"**, a code-signing certificate we made
ourselves (no Apple Developer account, no personal name in it). It doesn't
make Gatekeeper trust the app: people still approve Lime once on first launch
(System Settings > Privacy & Security > Open Anyway). What it does is keep the
app's identity the same from build to build, so macOS treats every update as
the same app (for example, the Keychain doesn't ask again for the saved
Soulseek password).

* The certificate and its key live in their own keychain,
  `~/Library/Keychains/lime-signing.keychain-db`, unlocked with the random
  password in `~/.lime-signing/macos/keychain-password`. The script unlocks it
  by itself.
* `~/.lime-signing/macos/lime-codesign.p12` is the exportable copy (its
  password is in `p12-password` next to it). Back both up with the release
  key. Keep the same certificate for every release; a new one makes macOS see
  a different app.
* Without the certificate the script signs ad hoc, which still runs but changes
  identity with every build.
* CI (later): store the .p12 and its password as secrets, import them into a
  temporary keychain, and set `LIME_SIGN_KEYCHAIN`,
  `LIME_SIGN_KEYCHAIN_PASSWORD` and `LIME_SIGN_IDENTITY` for the script.
* Valid until December 2036. SHA-1 `A4:90:20:C8:BB:AB:C7:B2:14:0F:36:0A:BD:65:2F:16:09:DC:6B:B9`.

## If something goes wrong

* **"asked for X but Cargo.toml ... version is Y"**: the version you typed
  does not match the branch you picked. Bump the version (or pick the right
  branch or tag) and run again.
* **`verify` says the key is not trusted**: you signed with a key that is not
  in `crates/lime-update/keys/release_ed25519.pub`. Do not publish; Lime
  would reject that feed.
* **The feed was published with a mistake**: fix it, sign again (a new
  `alpha.json`), re-import and push. Installed copies only take a feed with
  a valid signature, so publishing a corrected one is safe.
