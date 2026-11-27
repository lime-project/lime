//! Lime secure CD ripping.
//!
//! Clean-room implementation, written from our own (unpublished) behavioural
//! notes and public standards (MMC/SCSI, Red Book, AccurateRip / CTDB /
//! MusicBrainz web services):
//!
//! * [`drive`] - the [`drive::CdDrive`] abstraction, plus [`sim`] (a fully
//!   simulated drive used by the tests) and, on Windows, [`win`] (SCSI
//!   pass-through implementation).
//! * [`engine`] - secure/burst/paranoid reading, cache defeat, C2, offset
//!   correction and suspicious-position tracking (spec 01).
//! * [`checksum`] - CRC-32 (with/without null words), peak, AccurateRip v1/v2.
//! * [`gaps`], [`cue`], [`cdtext`] - index/gap/HTOA/pre-emphasis detection,
//!   ISRC/MCN (READ SUB-CHANNEL with a raw-Q fallback) and cue sheets (spec 02).
//! * [`verify`] - AccurateRip, CTDB, MusicBrainz and freedb ids (spec 03).
//! * [`encode`] - WAV / FLAC output behind an encoder trait; [`dsp`]
//!   de-emphasis; [`replaygain`] measured while ripping.
//! * [`log`] - structured rip log with a text rendering and a SHA-256 integrity checksum (not a signature)
//!   (spec 04); [`quality`] - the 0–100 rip score stored in it.
//! * [`extras`] - `.nfo` (CP437, template), `.sfv` / `.md5` / `.sha256`,
//!   cover file, and [`extras::verify_folder`].
//! * [`online`] - opt-in network access (AccurateRip, CTDB, MusicBrainz,
//!   Cover Art Archive) with a built-in blocking HTTP client, a disk
//!   response cache and explicit MusicBrainz retry.
//! * [`profile`] - drive capability detection and the per-model
//!   [`profile::DriveDb`] (profiles + read-offset confirmation).
//! * [`media`] - `WM_DEVICECHANGE` decoding and quick TOC reads.
//! * [`batch`] - rip → eject → next disc loop with a summary.
//! * [`session`] - the high-level [`session::RipSession`] API.
//! * [`progress`] - the rich progress model (states, sector blocks, disc
//!   geometry, live status).
//!
//! # Using it from a UI
//!
//! ```text
//! drive  = win::WinCdDrive::open("F:")            (or sim::SimulatedDrive)
//! s      = RipSession::inspect(drive, &InspectOptions::default())
//! s.info()                      TOC, layout (gaps, HTOA, ISRC, MCN, pre-emphasis), CD-Text, ids
//! s.probe_htoa()                HTOA length + whether it is digital silence
//! online::lookup_all(..)        AccurateRip / CTDB / MusicBrainz / cover (opt-in, cached)
//! release.to_metadata(&toc)     AlbumMetadata (label, catalog#, barcode, MB ids, per-track artists)
//! s.rip(tracks, &meta, &opts, &FlacFormat::default(), &mut on_event, &cancel) -> RipOutcome
//! s.rerip(&outcome, None, None, &meta, &opts, ..)   or  s.rerip_from_state(&RipOutcome::load_state(p)?, ..)
//! extras::verify_folder(dir, ..)
//! ```
//!
//! Every call blocks; run it on a worker thread and forward the events.
//! [`engine::CancelToken`] cancels cooperatively (partial files are removed).
//!
//! ## Event stream ([`session::RipEvent`])
//!
//! Order for one [`session::RipSession::rip`] call:
//!
//! 1. `Note` (optional, e.g. "HTOA is digital silence — not ripped").
//! 2. `Plan(RipPlan)` — jobs in execution order with their *physical* LBA
//!    extents (offset applied), passes, total sectors, lead-out, read mode
//!    and cache info. Paint the strip / disc from this.
//! 3. `TrackState { Queued }` for every job (track 0 = HTOA or the image).
//! 4. Per job and pass: `JobStarted`, `TrackState { Reading { pass } }`,
//!    then interleaved
//!    * `Sectors(SectorBlock)` — `lba`, `count`, [`engine::SectorStatus`]
//!      (`Clean`, `Recovered { rereads }`, `Suspicious { rereads }`,
//!      `Unreadable`, `Missing`), `c2_errors`, `radius_mm`. Clean/missing
//!      runs are coalesced up to [`session::CLEAN_BLOCK_SECTORS`]; problem
//!      sectors arrive immediately, in LBA order. Use
//!      [`progress::geometry::radius_mm`] / `radius_fraction` / `angle`
//!      for marks on a disc drawing.
//!    * `Retrying { lba, batch }`, `Suspicious { lba }`,
//!    * `Progress` (per read unit) and `Status(ReadStatus)` (≤ 5/s): current
//!      LBA + radius, job and whole-run progress, speed (× realtime, 2 s
//!      window) and average, ETA, read mode, C2 in use, running totals of
//!      C2 errors / re-reads / suspicious sectors, [`progress::CacheInfo`]
//!      (buffer size, FUA / overread defeat).
//!
//!    then `FileWritten` (copy pass), `JobFinished { crc32 }`.
//! 5. After both passes of a job: `TrackState { Verifying }` and
//!    `TrackResult` (test/copy CRC, match, ReplayGain, read verdict).
//! 6. After all jobs: `TrackResult` again with AccurateRip / CTDB results
//!    and `TrackState { Done(TrackVerdict) }` per track.
//! 7. `FileWritten` + `ExtraFile { Cue }`, `Quality(QualityScore)`, then
//!    `ExtraFile` for `Log`, `Cover`, `Nfo`, `Sfv`, `Md5`, `Sha256`,
//!    `State` (each also as `FileWritten`), finally `Finished`.
//!
//! The first seven variants are the original coarse events; old consumers
//! keep working if they ignore the rest.
//!
//! ## Options ([`session::RipOptions`])
//!
//! Besides read settings, cue style, test & copy and templates:
//! `extras` ([`extras::ExtraFiles`]: nfo/sfv/state/cover **on**, md5/sha256
//! off, `nfo_template` with `%placeholders%`), `replaygain` (on: track +
//! album gain measured from the encoded PCM and written as
//! `REPLAYGAIN_*`), `deemphasis` (off: pre-emphasised tracks are tagged
//! `PRE_EMPHASIS=1` and the cue keeps `FLAGS PRE`; on: a 50/15 µs
//! de-emphasis filter is applied on encode, tagged `DEEMPHASIS=applied`),
//! `rip_htoa` + `skip_silent_htoa`, `track_paths` / `album_path` (explicit
//! names, e.g. from lime-organize), `cover` + `embed_cover`,
//! `drive_profile` / `copies_note` (log lines). Tags also carry `LABEL`,
//! `CATALOGNUMBER`, `BARCODE` (release barcode or the disc MCN), `ISRC`,
//! `COMPILATION`, MusicBrainz ids.
//!
//! Additional ALAC/AAC copies, library organisation and database import
//! live in `lime-ops` (`lime_ops::rip::pipeline`), which wraps this API.
//!
//! ## Re-rip
//!
//! [`session::rerip_candidates`] lists tracks with suspicious positions,
//! test/copy mismatches or database mismatches. [`session::RipSession::rerip`]
//! re-reads only those (default [`engine::ReadOptions::paranoid_retry`]
//! with 4 extra batches), replaces the files in place and merges the result:
//! log tracks, summary, a [`log::RerunRecord`], quality score, ReplayGain
//! (album re-measured), `.nfo`, manifests and state file are rewritten.
//!
//! ## Drives
//!
//! [`profile::probe_drive`] → [`profile::DriveProfile`] (MODE SENSE caps,
//! GET CONFIGURATION, C2 / accurate stream / cache / FUA / overread tests,
//! read speed, recommended [`engine::ReadOptions`]). [`profile::DriveDb`]
//! persists profiles and key-disc offset detections per model; an offset
//! is `Confirmed` once [`profile::KEY_DISCS_FOR_CONFIRMATION`] discs agree.
//!
//! ## Disc changes and batches
//!
//! On `WM_DEVICECHANGE` call [`media::parse_device_change`] (unsafe: raw
//! `lParam`), then [`media::quick_disc`] for the letter (TEST UNIT READY +
//! READ TOC only). [`batch::run_batch`] drives rip → eject → wait → lookup
//! → rip with a [`batch::DiscSource`] ([`batch::WinDiscSource`] polls a
//! real drive; [`sim::DiscChanger`] for tests) and a
//! [`batch::BatchHandler`]; it returns a [`batch::BatchSummary`].

pub mod batch;
pub mod cdtext;
pub mod checksum;
pub mod cue;
pub mod drive;
pub mod dsp;
pub mod encode;
pub mod engine;
pub mod extras;
pub mod gaps;
pub mod log;
pub mod media;
pub mod online;
pub mod profile;
pub mod progress;
pub mod quality;
pub mod replaygain;
pub mod session;
pub mod sim;
pub mod toc;
pub mod verify;
#[cfg(windows)]
pub mod win;

mod error;
mod util;

pub use drive::{AudioRead, CdDrive, DriveCapabilities, DriveError, DriveInfo};
pub use engine::{CancelToken, ErrorRecovery, ReadMode, ReadOptions};
pub use error::RipError;
pub use online::{OnlineOptions, OnlineResults};
pub use progress::{ReadStatus, SectorBlock, TrackState, TrackVerdict};
pub use quality::QualityScore;
pub use session::{RipEvent, RipOptions, RipOutcome, RipSession};
pub use toc::{Toc, TocTrack};

/// Version string written into rip logs.
pub const ENGINE_VERSION: &str = concat!("lime-rip ", env!("CARGO_PKG_VERSION"));
