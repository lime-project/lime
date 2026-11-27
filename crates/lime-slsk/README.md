# lime-slsk

Lime's native Soulseek client. It does not depend on the UI: a `Client` handle
runs its own threads and reports everything as `Event`s that the UI polls. It
uses no third-party Soulseek client or daemon.

## Sources

We wrote this code ourselves from publicly documented, community
reverse-engineered descriptions of the protocol:

- *Soulseek Protocol Documentation*, published by the Nicotine+ project
  (`doc/SLSKPROTOCOL.md` in the nicotine-plus repository). We used it only as
  a description of the message formats, codes, connection flows,
  distributed-network behaviour, transfer rejection reasons and login version
  guidance.
- Search behaviour (query clean-up, exclusions, checking results against the
  query, one answer per user, result cap, wishlist timing, closing
  connections that only delivered results) is modelled after observing
  Nicotine+'s search; see [SEARCH.md](SEARCH.md). We studied how it behaves
  and wrote our own implementation. No Nicotine+ (GPL) code, comments or
  tables were copied or translated.
- UPnP Forum specifications: UPnP Device Architecture 1.0 (SSDP), and
  InternetGatewayDevice:1 / WANIPConnection:1 (`AddPortMapping`,
  `DeletePortMapping`, `GetExternalIPAddress`).
- The FLAC format specification (STREAMINFO layout), used to read share
  attributes.

## Dependencies

All dependencies use permissive licences: `flate2` (MIT/Apache-2.0, zlib),
`md-5` (MIT/Apache-2.0, login hash) and `thiserror`. The runtime uses std
threads and blocking sockets, not an async runtime.

## Login version

The client sends major version `177` and minor version `19533`
(`LIME_MINOR_VERSION`; 0x4C4D, "LM" in ASCII). Both are configurable
(`ClientConfig::client_version` / `client_minor_version`). The protocol
documentation reserves the major versions of existing clients (157, 160,
169, 170, 175, 176) and says experimental clients may use 177 with a minor
version of their own; 19533 is Lime's. Announce it (for example to the
maintainers of the protocol documentation) when Lime is published, so other
clients do not pick the same value.

## Downloads and per-user queue limits

Like other well-behaved clients, the downloader keeps its own queue for each
remote user and only requests a few files from that user at once (by default
3 files or 100 MB, whichever comes first; `ClientConfig::user_window_files` /
`user_window_bytes`). When a file finishes, the next one is requested. A
"Too many files" or "Too many megabytes" answer is not an error: the window
for that user shrinks for the session, the file goes back to our queue as
`DownloadState::QueueLimited`, and it is requested again when earlier files
finish. Files fail only after `queue_limit_timeout` (1 hour) without any
progress from that user.

## Live probe

You need a real Soulseek account. Credentials come only from environment
variables. They are never accepted as arguments, written to disk or printed,
and `Password`'s `Debug` output is masked.

```powershell
$env:LIME_SLSK_USER = "your_name"
$env:LIME_SLSK_PASS = "your_password"
$env:CARGO_TARGET_DIR = "target-slsk"   # any scratch target folder
# search only:
cargo run -p lime-slsk --release --example slsk_probe -- "artist album" --wait 20 --lossless
# search, then download the best-ranked folder (or --pick N):
cargo run -p lime-slsk --release --example slsk_probe -- "artist album" --download D:\tmp\slsk --pick 0
Remove-Item Env:LIME_SLSK_PASS
```

Options: `--server host:port` (default `server.slsknet.org:2242`),
`--port 2234` (listen port), `--upnp` (try UPnP port mapping), `--top N`,
`--timeout S`. The probe never shares anything.
