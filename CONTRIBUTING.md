# Contributing to Lime

Thanks for helping. Bug reports, fixes, features, docs and translations are
all welcome. For anything bigger than a small fix, please open an issue first
so we can agree on the approach.

## Build and test

Lime is a Rust workspace for Windows 10/11 (64-bit) with the MSVC toolchain.

```
cargo build --workspace --release
cargo test --workspace --release
```

* The app is `target\release\Lime.exe`.
* Builds must have **zero warnings**, and all tests must pass.
* Add or update tests for the behaviour you change.
* The website lives in `site/` (Astro): `npm ci`, `npm run build` and
  `npx astro check` must be clean.

## Code style

* Follow the style of the surrounding code: small functions, doc comments on
  public items, no new dependencies without a good reason. Every dependency
  must have a GPL-3.0 compatible licence (a test in
  `crates/lime-update/src/notices.rs` checks this).
* No per-file licence headers; the repository's `LICENSE` covers everything.

## Text in the app and on the website

Lime is for everyday users, so keep text plain:

* Messages are factual: say what happened and what the user can do. No
  blame, no jokes, no exclamation marks.
* No em dashes in UI text. Use a full stop, comma, colon or brackets instead.
* Keep jargon behind "Advanced".
* Don't name other products for comparison; describe compatibility only
  where needed (for example "syncs to iPod").

## Clean-room rule

Lime's code must be original. Never copy code, resources or bulk strings from
other projects, from sources whose licence is not GPL-3.0 compatible, or from
decompiled or disassembled binaries. Studying how another program behaves
(for example Nicotine+ for the Soulseek protocol) is fine for
interoperability, but write the code yourself from your own notes and public
documentation, and credit public specs where you use them. See "Clean-room
process" in [README.md](README.md).

If you include third-party code that you are allowed to use (under a
compatible licence), say so in the pull request: what it is, where it comes
from and its licence.

## Licence and CLA

Lime is licensed under the GNU General Public License v3.0 only
(`GPL-3.0-only`, see [LICENSE](LICENSE)).

By opening a pull request you'll be asked to sign the
[Contributor License Agreement](CLA.md) once via a bot comment. You keep the
copyright in your work; the CLA gives the project a licence to use it, which
lets the project, for example, publish Lime in app stores or offer it under
additional licences. The project promises that Lime will always stay
available as free software under the GNU GPL.

To sign, reply on the pull request with exactly:

```
I have read the CLA Document and I hereby sign the CLA
```
