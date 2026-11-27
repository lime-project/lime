//! CD ripping glue over [`lime_rip`]: drive enumeration, a printable disc
//! report (TOC, layout, ids and lookup URLs — no network here), a rip with
//! sensible defaults, a demo disc on the simulated drive, and adding the
//! ripped files to the library.
//!
//! Opt-in online lookups (AccurateRip, CTDB, MusicBrainz, Cover Art Archive,
//! drive offset table) go through [`lookup`], which blocks for seconds —
//! callers run it off the UI thread. The demo disc never touches the
//! network: [`lookup`] answers it from recorded responses
//! ([`demo_http_get`]) so the whole online flow can be exercised offline.

#[path = "rip_pipeline.rs"]
pub mod pipeline;

use crate::Result;
use lime_db::Db;
use lime_rip::checksum::TrackChecksummer;
use lime_rip::cue::{CueStyle, GapHandling};
use lime_rip::encode::{EncoderFactory, FlacFormat, WavFormat};
use lime_rip::session::{AlbumMetadata, DiscInfo, InspectOptions, RipEvent, RipOptions, RipOutcome, RipSession, TrackOutcome, Verification};
use lime_rip::sim::{SimConfig, SimDisc, SimulatedDrive};
use lime_rip::toc::{format_msf, Toc, TocTrack};
use lime_rip::verify::accuraterip::{self, ArChunk, ArLookup, ArStatus, ArTrackEntry, DriveOffsetLookup, OffsetDetection};
use lime_rip::verify::ctdb::{CtdbDiscCrc, CtdbLookup, CtdbStatus, CtdbTrackStatus};
use lime_rip::verify::musicbrainz::{CoverArt, MbLookup, MbRelease};
use lime_rip::verify::{ctdb, musicbrainz, HttpResponse};
pub use lime_rip::online::{OnlineOptions, OnlineResults};
use lime_rip::{CancelToken, CdDrive, DriveCapabilities, DriveInfo, ReadMode};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// One optical drive as seen by [`list_drives`].
#[derive(Debug, Clone)]
pub struct DriveEntry {
    pub path: String,
    pub info: Option<DriveInfo>,
    pub capabilities: Option<DriveCapabilities>,
    /// Why the drive could not be opened / queried.
    pub error: Option<String>,
}

/// Enumerate optical drives and query identity + capabilities (read-only).
#[cfg(windows)]
pub fn list_drives() -> Vec<DriveEntry> {
    lime_rip::win::list_drives()
        .into_iter()
        .map(|path| match lime_rip::win::WinCdDrive::open(&path) {
            Ok(mut d) => {
                let info = d.info();
                let caps = d.capabilities();
                DriveEntry {
                    path,
                    info: Some(info),
                    error: caps.as_ref().err().map(|e| e.to_string()),
                    capabilities: caps.ok(),
                }
            }
            Err(e) => DriveEntry { path, info: None, capabilities: None, error: Some(e.to_string()) },
        })
        .collect()
}

#[cfg(not(windows))]
pub fn list_drives() -> Vec<DriveEntry> {
    Vec::new()
}

/// Open a real drive (`E:`, `E` or `\\.\E:`).
#[cfg(windows)]
pub fn open_drive(path: &str) -> Result<lime_rip::win::WinCdDrive> {
    lime_rip::win::WinCdDrive::open(path).map_err(|e| crate::Error::Other(format!("cannot open drive {path}: {e}")))
}

/// Read offset of the simulated demo drive. Like a real drive it needs
/// correcting: the recorded drive offset table and offset detection both
/// report this value, and rips without it don't match AccurateRip.
pub const DEMO_DRIVE_OFFSET: i32 = 6;

/// A demo disc on the simulated drive: 4 tracks (~36 s), hidden track
/// one audio, a pre-gap, an index 02, ISRC, MCN and CD-Text. The drive has
/// a read offset of [`DEMO_DRIVE_OFFSET`] samples.
pub fn demo_drive() -> SimulatedDrive {
    SimulatedDrive::new(
        demo_disc(),
        SimConfig {
            cache_sectors: 64,
            can_overread_leadin: true,
            can_overread_leadout: true,
            read_offset: DEMO_DRIVE_OFFSET,
            seed: 3,
            ..Default::default()
        },
    )
}

/// The demo disc itself (its true audio feeds the recorded responses).
fn demo_disc() -> SimDisc {
    let toc = Toc::new(
        vec![TocTrack::audio(1, 150), TocTrack::audio(2, 750), TocTrack::audio(3, 1500), TocTrack::audio(4, 2100)],
        2850,
    )
    .expect("valid demo TOC");
    let mut d = SimDisc::generated(toc, 2026).with_noisy_pads(7);
    d.pregaps.insert(3, 1425);
    d.extra_indices.insert(2, vec![(2, 1000)]);
    d.isrc.insert(2, "USAM12600001".into());
    d.mcn = Some("0731452345672".into());
    d.cd_text = Some(lime_rip::cdtext::build(&[
        (0x80, vec!["Simulated Sessions", "Overture", "Steady State", "Interlude", "Finale"]),
        (0x81, vec!["The Lime Ensemble", "The Lime Ensemble", "\t", "\t", "Guest Soloist"]),
    ]));
    d
}

/// Read the disc: TOC, gaps/indices, ISRC/MCN, CD-Text, ids.
pub fn inspect<D: CdDrive>(drive: D) -> Result<RipSession<D>> {
    Ok(RipSession::inspect(drive, &InspectOptions::default())?)
}

/// Human-readable disc report (no network: URLs only).
pub fn disc_report(info: &DiscInfo) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Drive: {} (rev {}) at {}", info.drive.display_name(), info.drive.revision, info.drive.path);
    let c = &info.capabilities;
    let _ = writeln!(
        s,
        "Capabilities: CD-DA {}  accurate stream {}  C2 {}  ISRC {}  UPC {}  buffer {}",
        yn(c.cdda_supported),
        yn(c.accurate_stream),
        yn(c.c2_pointers),
        yn(c.isrc),
        yn(c.upc),
        c.buffer_kib.map(|k| format!("{k} KiB")).unwrap_or_else(|| "?".into())
    );
    let toc = &info.toc;
    let _ = writeln!(s, "\nTOC ({} tracks, lead-out {}):", toc.tracks.len(), format_msf(toc.leadout as i64));
    let _ = writeln!(s, "  #   start      length     LBA     type");
    for t in &toc.tracks {
        let len = toc.track_length(t.number).unwrap_or(0) as i64;
        let _ = writeln!(
            s,
            "  {:>2}  {}  {}  {:>7}  {}{}",
            t.number,
            format_msf(t.start as i64),
            format_msf(len),
            t.start,
            if t.audio { "audio" } else { "data" },
            if t.pre_emphasis { " (pre-emphasis)" } else { "" }
        );
    }
    let l = &info.layout;
    let _ = writeln!(s, "\nLayout ({}):", if l.gaps_detected { "gaps detected" } else { "TOC only" });
    if l.htoa_sectors() > 0 {
        let _ = writeln!(s, "  hidden track one audio: {}", format_msf(l.htoa_sectors() as i64));
    }
    for t in &l.tracks {
        let mut line = format!("  {:>2}  index01 {}", t.track, format_msf(t.index1 as i64));
        if t.pregap_len() > 0 {
            let _ = write!(line, "  pre-gap {}", format_msf(t.pregap_len() as i64));
        }
        for (i, lba) in &t.extra {
            let _ = write!(line, "  index{i:02} {}", format_msf(*lba as i64));
        }
        if let Some(isrc) = &t.isrc {
            let _ = write!(line, "  ISRC {isrc}");
        }
        let _ = writeln!(s, "{line}");
    }
    if let Some(m) = &l.mcn {
        let _ = writeln!(s, "  MCN {m}");
    }
    let ids = &info.ids;
    let _ = writeln!(s, "\nIds:");
    let _ = writeln!(s, "  MusicBrainz disc id  {}", ids.musicbrainz);
    let _ = writeln!(s, "    lookup  {}", musicbrainz::lookup_url(toc));
    let _ = writeln!(s, "    attach  {}", musicbrainz::submit_url(toc));
    let _ = writeln!(s, "  AccurateRip          {}", ids.accuraterip.display());
    let _ = writeln!(s, "    url     {}", ids.accuraterip.url());
    let _ = writeln!(s, "  CTDB TOC id          {}", ids.ctdb_tocid);
    let _ = writeln!(s, "    url     {}", ctdb::lookup_url(toc, "default", false));
    let _ = writeln!(s, "  freedb               {:08x}", ids.freedb);
    let m = AlbumMetadata::placeholder(info);
    let _ = writeln!(
        s,
        "\nMetadata ({}): {} - {}",
        if info.cd_text.is_some() { "CD-Text" } else { "placeholder" },
        m.artist,
        m.title
    );
    for (n, t) in &m.tracks {
        let _ = writeln!(
            s,
            "  {n:>2}  {}{}",
            t.title,
            t.artist.as_ref().map(|a| format!(" ({a})")).unwrap_or_default()
        );
    }
    s
}

fn yn(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RipFormat {
    Flac,
    Wav,
}

/// User-level rip request.
#[derive(Debug, Clone)]
pub struct RipRequest {
    pub output_dir: PathBuf,
    /// Track numbers (empty = all audio tracks).
    pub tracks: Vec<u8>,
    pub format: RipFormat,
    pub mode: ReadMode,
    /// Read offset correction in samples.
    pub offset: Option<i32>,
    /// One image file + cue instead of per-track files.
    pub image: bool,
    /// Test & copy (two passes, CRC compare).
    pub test_and_copy: bool,
    /// Online lookups the rip may still perform for verification parts not
    /// already in `verification` (all off by default = offline).
    pub online: OnlineOptions,
    /// Pre-fetched AccurateRip / CTDB data ([`OnlineResults::verification`]).
    pub verification: Option<Verification>,
    /// Where the metadata came from, for the log ([`metadata_source`]).
    pub metadata_source: Option<String>,
    /// Front cover embedded into every ripped file (and saved next to them).
    pub cover: Option<CoverArt>,
}

impl RipRequest {
    pub fn new(output_dir: impl Into<PathBuf>) -> Self {
        RipRequest {
            output_dir: output_dir.into(),
            tracks: Vec::new(),
            format: RipFormat::Flac,
            mode: ReadMode::Secure,
            offset: None,
            image: false,
            test_and_copy: true,
            online: OnlineOptions::default(),
            verification: None,
            metadata_source: None,
            cover: None,
        }
    }

    pub fn options(&self) -> RipOptions {
        let mut o = RipOptions { output_dir: self.output_dir.clone(), test_and_copy: self.test_and_copy, ..Default::default() };
        o.read.mode = self.mode;
        if let Some(off) = self.offset {
            o.read.read_offset = off;
        }
        o.cue_style = if self.image { CueStyle::SingleFile } else { CueStyle::MultiFile(GapHandling::AppendedToPrevious) };
        // Per-album sub-folder.
        o.file_template = "%albumartist% - %album%/%tracknumber% - %title%".into();
        o.album_template = "%albumartist% - %album%/%albumartist% - %album%".into();
        o.online = self.online.clone();
        if let Some(v) = &self.verification {
            o.verification = v.clone();
        }
        o.metadata_source = self.metadata_source.clone();
        o
    }
}

/// Rip with the disc's placeholder (CD-Text) metadata, or `meta`.
pub fn rip<D: CdDrive>(
    session: &mut RipSession<D>,
    req: &RipRequest,
    meta: Option<&AlbumMetadata>,
    events: &mut dyn FnMut(RipEvent),
    cancel: &CancelToken,
) -> Result<RipOutcome> {
    let placeholder;
    let meta = match meta {
        Some(m) => m,
        None => {
            placeholder = session.metadata_placeholder();
            &placeholder
        }
    };
    let opts = req.options();
    let flac = FlacFormat::default();
    let wav = WavFormat::default();
    let enc: &dyn EncoderFactory = match req.format {
        RipFormat::Flac => &flac,
        RipFormat::Wav => &wav,
    };
    let mut opts = opts;
    if req.verification.is_none() && (opts.online.use_accuraterip() || opts.online.use_ctdb()) {
        // Fetch here (not inside the engine) so the demo disc is answered
        // from its recorded responses.
        let o = OnlineOptions { musicbrainz: false, cover_art: false, ..opts.online.clone() };
        opts.verification = lookup(session.info(), &o).verification();
    }
    let outcome = session.rip(&req.tracks, meta, &opts, enc, events, cancel)?;
    if let Some(c) = &req.cover {
        embed_cover(&outcome, c);
    }
    Ok(outcome)
}

/// Embed `cover` as the front cover of every ripped audio file and save it
/// as `cover.<ext>` next to them (unless one exists). Returns how many
/// files got the picture; failures are skipped (the rip already succeeded).
pub fn embed_cover(outcome: &RipOutcome, cover: &CoverArt) -> usize {
    let art = lime_tags::Artwork::front_cover(cover.data.clone());
    let mut n = 0;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in outcome.files.iter().filter_map(|f| f.path.as_ref()) {
        if lime_tags::set_front_cover(p, art.clone()).is_ok() {
            n += 1;
        }
        if let Some(d) = p.parent() {
            if !dirs.iter().any(|x| x == d) {
                dirs.push(d.to_path_buf());
            }
        }
    }
    for d in dirs {
        let f = d.join(format!("cover.{}", art.extension()));
        if !f.exists() {
            let _ = std::fs::write(f, &cover.data);
        }
    }
    n
}

// ---------------------------------------------------------------- online --

/// Whether `info` is the simulated demo drive (answered offline).
pub fn is_demo(info: &DiscInfo) -> bool {
    info.drive.path.starts_with("sim:")
}

/// Run every lookup enabled in `opts` (blocking, seconds — never call this
/// on a UI thread). The demo disc is answered from recorded responses.
pub fn lookup(info: &DiscInfo, opts: &OnlineOptions) -> OnlineResults {
    if is_demo(info) {
        let get = demo_http_get(info);
        return lime_rip::online::lookup_all_with(info, opts, &get);
    }
    lime_rip::online::lookup_all(info, opts)
}

/// Front cover of a chosen release (blocking), if cover art is enabled.
pub fn fetch_cover(info: &DiscInfo, release_id: &str, opts: &OnlineOptions) -> Option<CoverArt> {
    if is_demo(info) {
        if !opts.use_cover_art() {
            return None;
        }
        let get = demo_http_get(info);
        return musicbrainz::fetch_front_cover(release_id, &get).ok();
    }
    lime_rip::online::fetch_cover(release_id, opts)
}

/// MusicBrainz candidates (exact disc-id matches first).
pub fn mb_releases(r: &OnlineResults) -> &[MbRelease] {
    match &r.musicbrainz {
        Some(MbLookup::Found(v)) => v,
        _ => &[],
    }
}

/// Log line for metadata taken from a MusicBrainz release.
pub fn metadata_source(rel: &MbRelease) -> String {
    format!("MusicBrainz release {} ({})", rel.id, rel.summary())
}

/// A metadata candidate for the disc.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub release: MbRelease,
    /// "MusicBrainz", or "CTDB" for CTDB's cached metadata (used when
    /// MusicBrainz has nothing or could not be reached).
    pub via: &'static str,
}

impl Candidate {
    /// Picker text.
    pub fn label(&self) -> String {
        let mut s = self.release.summary();
        if self.via != "MusicBrainz" {
            let _ = write!(s, "  (via {})", self.via);
        } else if !self.release.exact_disc_id {
            s.push_str("  (fuzzy match)");
        }
        s
    }

    /// Log line for the metadata source.
    pub fn source(&self) -> String {
        if self.via == "MusicBrainz" {
            metadata_source(&self.release)
        } else {
            format!("{} metadata {} ({})", self.via, self.release.id, self.release.summary())
        }
    }
}

/// Metadata candidates: the MusicBrainz releases, or else CTDB's cached
/// metadata records whose track count matches the disc.
pub fn release_candidates(info: &DiscInfo, r: &OnlineResults) -> Vec<Candidate> {
    let mb = mb_releases(r);
    if !mb.is_empty() {
        return mb.iter().map(|rel| Candidate { release: rel.clone(), via: "MusicBrainz" }).collect();
    }
    let Some(CtdbLookup::Found(resp)) = &r.ctdb else { return Vec::new() };
    let n = info.toc.audio_track_count();
    let mut out: Vec<Candidate> = Vec::new();
    for m in resp.metadata.iter().filter(|m| m.tracks.len() == n && !m.album.is_empty()) {
        let is_mb = m.source.eq_ignore_ascii_case("musicbrainz");
        let rel = MbRelease {
            id: m.id.clone(),
            title: m.album.clone(),
            artist: m.artist.clone(),
            date: m.year.clone(),
            year: m.year.as_deref().and_then(|y| y.get(..4)).and_then(|y| y.parse().ok()),
            barcode: m.barcode.clone(),
            label: m.label.clone(),
            catalog_number: m.catalog_number.clone(),
            disambiguation: Some(m.source.clone()).filter(|s| !s.is_empty() && !is_mb),
            disc_number: m.disc_number.unwrap_or(1),
            disc_total: m.disc_count.unwrap_or(1),
            tracks: m
                .tracks
                .iter()
                .enumerate()
                .map(|(i, t)| musicbrainz::MbTrack {
                    position: i as u32 + 1,
                    title: t.name.clone(),
                    artist: t.artist.clone().unwrap_or_else(|| m.artist.clone()),
                    ..Default::default()
                })
                .collect(),
            // Cover Art Archive needs a MusicBrainz release id.
            has_front_cover: is_mb && m.cover_uri.is_some(),
            ..Default::default()
        };
        if !out.iter().any(|c| c.release.summary() == rel.summary() && c.release.tracks == rel.tracks) {
            out.push(Candidate { release: rel, via: "CTDB" });
        }
    }
    out
}

/// AccurateRip entries, when the disc is in the database.
pub fn ar_chunks(r: &OnlineResults) -> Option<&[ArChunk]> {
    match &r.accuraterip {
        Some(ArLookup::Found(c)) => Some(c),
        _ => None,
    }
}

/// One line about the AccurateRip lookup.
pub fn ar_status_text(r: &OnlineResults) -> String {
    match &r.accuraterip {
        None => "AccurateRip: not checked".into(),
        Some(ArLookup::Found(c)) => {
            let s = accuraterip::disc_summary(c);
            format!(
                "AccurateRip: in database ({} pressing{}, max confidence {})",
                s.pressings,
                if s.pressings == 1 { "" } else { "s" },
                s.max_confidence
            )
        }
        Some(ArLookup::NotInDatabase) => "AccurateRip: disc not in database".into(),
        Some(ArLookup::Failed(e)) => format!("AccurateRip: lookup failed ({e})"),
    }
}

/// Per-track AccurateRip database status before ripping (`index` is the
/// 0-based audio track index): summed confidence of all pressings.
pub fn ar_track_text(r: &OnlineResults, index: usize) -> String {
    match &r.accuraterip {
        None => String::new(),
        Some(ArLookup::Found(c)) => {
            let conf: u32 = c.iter().filter_map(|ch| ch.tracks.get(index)).filter(|e| e.crc != 0).map(|e| e.confidence as u32).sum();
            if conf > 0 {
                format!("in DB (confidence {conf})")
            } else {
                "not in DB".into()
            }
        }
        Some(ArLookup::NotInDatabase) => "not in DB".into(),
        Some(ArLookup::Failed(_)) => "not checked".into(),
    }
}

/// One line about the CTDB lookup (entries for our exact TOC).
pub fn ctdb_status_text(info: &DiscInfo, r: &OnlineResults) -> String {
    match &r.ctdb {
        None => "CTDB: not checked".into(),
        Some(CtdbLookup::Found(resp)) => {
            let toc = ctdb::toc_string(&info.toc);
            let es: Vec<_> = resp.entries.iter().filter(|e| e.toc.as_deref().is_none_or(|t| t == toc)).collect();
            if es.is_empty() {
                "CTDB: no entries for this TOC".into()
            } else {
                format!(
                    "CTDB: {} entr{} (total confidence {})",
                    es.len(),
                    if es.len() == 1 { "y" } else { "ies" },
                    es.iter().map(|e| e.confidence).sum::<u32>()
                )
            }
        }
        Some(CtdbLookup::NotInDatabase) => "CTDB: disc not in database".into(),
        Some(CtdbLookup::Failed(e)) => format!("CTDB: lookup failed ({e})"),
    }
}

/// One line about the MusicBrainz lookup.
pub fn mb_status_text(r: &OnlineResults) -> String {
    match &r.musicbrainz {
        None => "MusicBrainz: not checked".into(),
        Some(MbLookup::Found(v)) => format!("MusicBrainz: {} release{}", v.len(), if v.len() == 1 { "" } else { "s" }),
        Some(MbLookup::NotFound) => "MusicBrainz: disc not found".into(),
        Some(MbLookup::Failed(e)) => format!("MusicBrainz: lookup failed ({e})"),
    }
}

/// The drive's offset from the AccurateRip drive table, with a description.
pub fn offset_suggestion(r: &OnlineResults) -> Option<(i32, String)> {
    match &r.drive_offset {
        Some(DriveOffsetLookup::Found(e)) => Some((
            e.offset as i32,
            format!("AccurateRip drive database: {:+} for {} ({} submissions)", e.offset, e.name, e.submissions),
        )),
        _ => None,
    }
}

/// Description of the drive offset lookup when no offset was found.
pub fn offset_lookup_text(r: &OnlineResults) -> Option<String> {
    match &r.drive_offset {
        None => None,
        Some(DriveOffsetLookup::Found(_)) => offset_suggestion(r).map(|x| x.1),
        Some(DriveOffsetLookup::NotInTable) => Some("Drive not in the AccurateRip drive database".into()),
        Some(DriveOffsetLookup::Failed(e)) => Some(format!("Drive offset lookup failed ({e})")),
    }
}

/// Detect the read offset with this disc as a key disc (reads a few
/// sectors per track, writes nothing). Needs the disc in AccurateRip.
pub fn detect_offset<D: CdDrive>(session: &mut RipSession<D>, r: &OnlineResults, cancel: &CancelToken) -> Result<OffsetDetection> {
    let chunks = ar_chunks(r).ok_or_else(|| crate::Error::Other("the disc is not in the AccurateRip database".into()))?;
    Ok(session.detect_read_offset(chunks, 8, cancel)?)
}

/// Human-readable result of [`detect_offset`].
pub fn detection_text(d: &OffsetDetection) -> String {
    match (d.best(), d.candidates.first()) {
        (Some(o), Some(c)) => format!(
            "Read offset {o:+} (matched {} of {} tracks, confidence {})",
            c.tracks_matched, d.tracks_checked, c.confidence
        ),
        (None, Some(c)) => format!(
            "No conclusive offset (best {:+} matched {} of {} tracks)",
            c.offset, c.tracks_matched, d.tracks_checked
        ),
        _ => format!("No offset matched ({} tracks checked)", d.tracks_checked),
    }
}

/// Per-track verification result after a rip: (AccurateRip, CTDB).
pub fn track_result_text(t: &TrackOutcome) -> (String, String) {
    let ar = match &t.accuraterip {
        None => "not checked".to_string(),
        Some(r) => match r.status {
            ArStatus::Accurate => format!("accurate (confidence {})", r.confidence),
            ArStatus::NotAccurate => format!("MISMATCH (DB confidence {})", r.best_db_confidence),
            ArStatus::NotPresent => "not in DB".into(),
            ArStatus::NotFullyRipped => "not fully ripped".into(),
        },
    };
    let ct = match t.ctdb {
        None => String::new(),
        Some(CtdbTrackStatus::Accurate { confidence }) => format!("CTDB accurate ({confidence})"),
        Some(CtdbTrackStatus::Differs) => "CTDB differs".into(),
        Some(CtdbTrackStatus::NotPresent) => "not in CTDB".into(),
    };
    (ar, ct)
}

/// One-paragraph verification summary of a rip.
pub fn verification_summary(o: &RipOutcome) -> String {
    let s = &o.log.summary;
    let checked = s.ar_accurate + s.ar_not_accurate + s.ar_not_present + s.ar_not_fully_ripped;
    let mut out = if checked == 0 {
        "AccurateRip: not checked".to_string()
    } else if s.ar_accurate == checked {
        let min = o.tracks.iter().filter_map(|t| t.accuraterip.as_ref()).map(|r| r.confidence).min().unwrap_or(0);
        format!("AccurateRip: all {checked} tracks accurately ripped (min confidence {min})")
    } else {
        let mut parts = vec![format!("{} accurate", s.ar_accurate)];
        if s.ar_not_accurate > 0 {
            parts.push(format!("{} MISMATCH", s.ar_not_accurate));
        }
        if s.ar_not_present > 0 {
            parts.push(format!("{} not in DB", s.ar_not_present));
        }
        if s.ar_not_fully_ripped > 0 {
            parts.push(format!("{} not fully ripped", s.ar_not_fully_ripped));
        }
        format!("AccurateRip: {}", parts.join(", "))
    };
    match &s.ctdb {
        Some(CtdbStatus::Verified { confidence, .. }) => {
            let _ = write!(out, "; CTDB: verified (confidence {confidence})");
        }
        Some(CtdbStatus::Differs { best_confidence }) => {
            let _ = write!(out, "; CTDB: differs (best entry confidence {best_confidence})");
        }
        Some(CtdbStatus::NotPresent) => out.push_str("; CTDB: not in database"),
        Some(CtdbStatus::NotChecked(_)) | None => {}
    }
    out
}

/// Printable lookup report (diagnostics).
pub fn lookup_report(info: &DiscInfo, r: &OnlineResults, configured_offset: Option<i32>) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{}", mb_status_text(r));
    let cands = release_candidates(info, r);
    for (i, c) in cands.iter().enumerate() {
        let _ = writeln!(s, "  [{}] {}", i + 1, c.label());
        let _ = writeln!(s, "      {} {}{}", if c.via == "MusicBrainz" { "release" } else { "id" }, c.release.id, if c.release.has_front_cover { "  (front cover)" } else { "" });
    }
    if let Some(rel) = cands.first().map(|c| &c.release) {
        let m = rel.to_metadata(&info.toc);
        for (n, t) in &m.tracks {
            let _ = writeln!(s, "      {n:>2}  {}{}", t.title, t.artist.as_ref().map(|a| format!(" ({a})")).unwrap_or_default());
        }
    }
    if let Some(c) = &r.cover_art {
        let _ = writeln!(s, "Cover art: {} ({} bytes) from release {}", c.mime, c.data.len(), c.release_id);
    }
    let _ = writeln!(s, "{}", ar_status_text(r));
    if ar_chunks(r).is_some() {
        for (i, t) in info.toc.audio_tracks().enumerate() {
            let _ = writeln!(s, "  track {:>2}  {}", t.number, ar_track_text(r, i));
        }
    }
    let _ = writeln!(s, "{}", ctdb_status_text(info, r));
    if let Some(t) = offset_lookup_text(r) {
        let _ = writeln!(s, "{t}");
    }
    match (configured_offset, offset_suggestion(r)) {
        (None, Some((o, _))) => {
            let _ = writeln!(s, "Suggested read offset: {o:+} (none configured)");
        }
        (Some(c), Some((o, _))) if c != o => {
            let _ = writeln!(s, "Configured read offset {c:+} differs from the database value {o:+}");
        }
        _ => {}
    }
    s
}

/// Recorded online responses for the demo disc (see [`demo_drive`]): an
/// AccurateRip entry (two pressings) with the disc's real checksums, a
/// CTDB entry, two MusicBrainz releases with a generated front cover, and
/// a drive offset table listing the simulated drive at
/// [`DEMO_DRIVE_OFFSET`]. Any other URL fails like an unreachable host.
pub fn demo_http_get(info: &DiscInfo) -> impl Fn(&str) -> std::result::Result<HttpResponse, String> {
    let d = demo_disc();
    let toc = d.toc.clone();
    let spsec = 588i64;
    let audio: Vec<_> = toc.audio_tracks().cloned().collect();
    let sums: Vec<_> = audio
        .iter()
        .map(|t| {
            let (a, b) = (t.start as i64 * spsec, toc.track_end(t.number).unwrap_or(toc.leadout) as i64 * spsec);
            let mut c = TrackChecksummer::new((b - a) as u64, toc.is_first_audio(t.number), toc.is_last_audio(t.number));
            c.update(&d.true_samples(a, b));
            c.finish()
        })
        .collect();
    let ids = &info.ids.accuraterip;
    let chunk = |conf: &[u8], salt: u32| ArChunk {
        id1: ids.id1,
        id2: ids.id2,
        id3: ids.id3,
        tracks: sums
            .iter()
            .zip(conf)
            .map(|(s, &c)| ArTrackEntry {
                confidence: c,
                crc: s.accuraterip_v1 ^ salt,
                offset_crc: s.accuraterip_offset_crc.unwrap_or(0) ^ salt,
            })
            .collect(),
    };
    let ar_body = accuraterip::encode_response(&[chunk(&[57, 55, 54, 52], 0), chunk(&[3, 3, 2, 2], 0x5a5a_0001)]);
    // CTDB: whole-disc CRC over all audio (first audio track to lead-out).
    let first = audio.first().map(|t| t.start as i64).unwrap_or(0) * spsec;
    let pcm = d.true_samples(first, toc.leadout as i64 * spsec);
    let starts: Vec<u64> = audio.iter().map(|t| (t.start as i64 * spsec - first) as u64).collect();
    let mut c = CtdbDiscCrc::with_tracks((pcm.len() / 4) as u64, &starts);
    c.update(&pcm);
    let tcrcs: Vec<String> = c.track_crcs().iter().map(|x| format!("{x:08x}")).collect();
    let toc_s = ctdb::toc_string(&toc);
    let ctdb_xml = format!(
        r#"<ctdb xmlns="http://db.cuetools.net/ns/mmd-1.0#"><entry confidence="31" crc32="{:08x}" id="7001" npar="8" stride="5880" toc="{toc_s}" trackcrcs="{}" /><entry confidence="2" crc32="0badf00d" id="7002" npar="8" stride="5880" toc="{toc_s}" trackcrcs="1 2 3 4" /><metadata source="musicbrainz" id="0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de01" artist="The Lime Ensemble" album="Simulated Sessions" year="2026"><track name="Overture" /><track name="Steady State" /><track name="Interlude" /><track name="Finale" artist="Guest Soloist" /><label name="Lime Records" catno="AMU-001" /><coverart uri="http://coverartarchive.org/release/0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de01/front" primary="1" /></metadata></ctdb>"#,
        c.finish(),
        tcrcs.join(" "),
    );
    let mb_json = format!(
        r#"{{"releases":[
        {{"id":"0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de01","title":"Simulated Sessions","date":"2026-03-14","country":"XE","status":"Official",
          "barcode":"0731452345672","artist-credit":[{{"name":"The Lime Ensemble","joinphrase":""}}],
          "label-info":[{{"catalog-number":"AMU-001","label":{{"name":"Lime Records"}}}}],
          "release-group":{{"id":"0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de10","first-release-date":"2026-03-14"}},
          "cover-art-archive":{{"front":true}},
          "media":[{{"position":1,"format":"CD","track-count":4,"discs":[{{"id":"{id}"}}],"tracks":[
            {{"position":1,"title":"Overture","length":11000}},{{"position":2,"title":"Steady State","length":10000}},
            {{"position":3,"title":"Interlude","length":8000}},
            {{"position":4,"title":"Finale","length":10000,"artist-credit":[{{"name":"Guest Soloist","joinphrase":""}}]}}]}}]}},
        {{"id":"0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de02","title":"Simulated Sessions","date":"2027","country":"GB","status":"Official",
          "disambiguation":"deluxe edition","artist-credit":[{{"name":"The Lime Ensemble","joinphrase":""}}],
          "label-info":[{{"catalog-number":"DEMO 2","label":{{"name":"Demo Label"}}}}],
          "cover-art-archive":{{"front":true}},
          "media":[{{"position":1,"format":"CD","track-count":4,"discs":[{{"id":"{id}"}}],"tracks":[
            {{"position":1,"title":"Overture (Remastered)"}},{{"position":2,"title":"Steady State (Remastered)"}},
            {{"position":3,"title":"Interlude (Remastered)"}},{{"position":4,"title":"Finale (Remastered)"}}]}},
            {{"position":2,"format":"CD","track-count":3,"tracks":[{{"position":1,"title":"Live I"}},{{"position":2,"title":"Live II"}},{{"position":3,"title":"Live III"}}]}}]}}
        ]}}"#,
        id = info.ids.musicbrainz
    );
    let offsets = {
        let mut b = Vec::new();
        for (name, off, subs) in
            [("HL-DT-ST - BD-RE  BP60NB10", 6i16, 255u32), (info.drive.display_name().as_str(), DEMO_DRIVE_OFFSET as i16, 42)]
        {
            b.extend_from_slice(&off.to_le_bytes());
            let mut n = [0u8; 33];
            for (i, c) in name.bytes().take(32).enumerate() {
                n[i] = c;
            }
            b.extend_from_slice(&n);
            b.extend_from_slice(&subs.to_le_bytes());
            b.extend_from_slice(&[0u8; 30]);
        }
        b
    };
    let urls = (
        info.ids.accuraterip.url(),
        ctdb::lookup_url(&info.toc, "default", false),
        musicbrainz::lookup_url(&info.toc),
    );
    move |u: &str| {
        let ok = |b: Vec<u8>| Ok(HttpResponse { status: 200, body: b });
        if u == urls.0 {
            ok(ar_body.clone())
        } else if u == urls.1 {
            ok(ctdb_xml.clone().into_bytes())
        } else if u == urls.2 {
            ok(mb_json.clone().into_bytes())
        } else if u == accuraterip::AR_DRIVE_OFFSETS_URL {
            ok(offsets.clone())
        } else if let Some(rest) = u.strip_prefix("https://coverartarchive.org/release/0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de0") {
            ok(demo_cover(rest.starts_with('2')))
        } else {
            Err(format!("offline demo: no recorded response for {u}"))
        }
    }
}

/// A generated 300×300 PNG "cover" for the demo releases.
fn demo_cover(alt: bool) -> Vec<u8> {
    let img = image::RgbImage::from_fn(300, 300, |x, y| {
        let (fx, fy) = (x as f32 / 300.0, y as f32 / 300.0);
        let ring = (((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() * 18.0).sin() > 0.6;
        let base = if alt { [190.0, 60.0 + 120.0 * fy, 40.0] } else { [30.0 + 60.0 * fx, 80.0 + 100.0 * fy, 170.0] };
        let k = if ring { 1.35 } else { 1.0 };
        image::Rgb([(base[0] * k).min(255.0) as u8, (base[1] * k).min(255.0) as u8, (base[2] * k).min(255.0) as u8])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    let _ = image::DynamicImage::ImageRgb8(img).write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

/// Add the ripped audio files to the library (tags + artwork read like a scan).
pub fn add_to_library(db: &mut Db, outcome: &RipOutcome) -> Result<usize> {
    let paths: Vec<PathBuf> = outcome.files.iter().filter_map(|f| f.path.clone()).collect();
    let p = lime_scan::refresh_files(db, &paths, &lime_scan::ScanOptions::default())?;
    Ok(p.added_or_updated)
}

/// Parse a track list like `1,2,5-7`.
pub fn parse_tracks(s: &str) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once('-') {
            let (a, b): (u8, u8) = (a.trim().parse().map_err(|_| format!("bad track {a:?}"))?, b.trim().parse().map_err(|_| format!("bad track {b:?}"))?);
            out.extend(a.min(b)..=a.max(b));
        } else {
            out.push(part.parse().map_err(|_| format!("bad track {part:?}"))?);
        }
    }
    Ok(out)
}

/// One-line description of a rip event (`None` for high-frequency
/// progress events: `Progress`, `Sectors` runs that are clean, `Status`).
pub fn describe_event(e: &RipEvent) -> Option<String> {
    use lime_rip::engine::SectorStatus;
    use lime_rip::progress::TrackState;
    Some(match e {
        RipEvent::JobStarted { track, pass } => format!("track {track:02}: {pass:?} pass started"),
        RipEvent::Progress { .. } | RipEvent::Status(_) | RipEvent::Plan(_) => return None,
        RipEvent::Retrying { track, lba, batch } => format!("track {track:02}: re-reading LBA {lba} (batch {batch})"),
        RipEvent::Suspicious { track, lba } => format!("track {track:02}: SUSPICIOUS position at LBA {lba}"),
        RipEvent::JobFinished { track, pass, crc32 } => format!("track {track:02}: {pass:?} CRC {crc32:08X}"),
        RipEvent::FileWritten(p) => format!("wrote {}", p.display()),
        RipEvent::Finished => "finished".into(),
        RipEvent::TrackState { track, state: TrackState::Done(v) } => format!("track {track:02}: {v:?}"),
        RipEvent::TrackState { .. } => return None,
        RipEvent::Sectors(b) => match b.status {
            SectorStatus::Clean | SectorStatus::Recovered { .. } | SectorStatus::Missing => return None,
            s => format!("track {:02}: LBA {}..{} {:?}", b.track, b.lba, b.lba + b.count as i32, s),
        },
        RipEvent::TrackResult(_) => return None,
        RipEvent::Quality(q) => format!("rip quality {}", q.label()),
        RipEvent::ExtraFile { .. } => return None,
        RipEvent::Note(n) => n.clone(),
    })
}

/// Where the log ended up, for messages.
pub fn outcome_summary(o: &RipOutcome, root: &Path) -> String {
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
    let mut s = format!("{} file(s)", o.files.len());
    if let Some(c) = &o.cue_path {
        let _ = write!(s, ", cue {}", rel(c));
    }
    if let Some(l) = &o.log_path {
        let _ = write!(s, ", log {}", rel(l));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-ops-rip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn offline_by_default() {
        let s = inspect(demo_drive()).unwrap();
        assert_eq!(lookup(s.info(), &OnlineOptions::default()), OnlineResults::default());
        assert!(!RipRequest::new(".").options().online.any());
    }

    #[test]
    fn demo_lookup_and_offset_detection() {
        let mut s = inspect(demo_drive()).unwrap();
        let info = s.info().clone();
        let r = lookup(&info, &OnlineOptions::all());
        let rels = mb_releases(&r);
        assert_eq!(rels.len(), 2);
        assert_eq!(rels[0].summary(), "The Lime Ensemble - Simulated Sessions (2026) · XE, Lime Records");
        assert!(rels[1].summary().contains("[disc 1/2]"), "{}", rels[1].summary());
        let m = rels[0].to_metadata(&info.toc);
        assert_eq!(m.tracks[&4].artist.as_deref(), Some("Guest Soloist"));
        // Opaque PNG from the demo service, re-encoded as JPEG (N-10).
        assert_eq!(r.cover_art.as_ref().unwrap().mime, "image/jpeg");
        assert_eq!(fetch_cover(&info, &rels[1].id, &OnlineOptions::all()).unwrap().release_id, rels[1].id);
        assert_eq!(offset_suggestion(&r).map(|x| x.0), Some(DEMO_DRIVE_OFFSET));
        assert!(ar_status_text(&r).starts_with("AccurateRip: in database (2 pressings, max confidence 57)"), "{}", ar_status_text(&r));
        assert_eq!(ar_track_text(&r, 0), "in DB (confidence 60)");
        assert_eq!(ctdb_status_text(&info, &r), "CTDB: 2 entries (total confidence 33)");
        let rep = lookup_report(&info, &r, None);
        assert!(rep.contains("Suggested read offset: +6"), "{rep}");
        let det = detect_offset(&mut s, &r, &CancelToken::new()).unwrap();
        assert_eq!(det.best(), Some(DEMO_DRIVE_OFFSET), "{det:?}");
        assert!(detection_text(&det).starts_with("Read offset +6"));
        // Only enabled services are used.
        let mb_only = OnlineOptions { enabled: true, musicbrainz: true, ..Default::default() };
        let r2 = lookup(&info, &mb_only);
        assert!(r2.accuraterip.is_none() && r2.ctdb.is_none() && r2.cover_art.is_none() && r2.drive_offset.is_none());
        assert_eq!(mb_releases(&r2).len(), 2);
        let none = OnlineResults::default();
        assert!(detect_offset(&mut s, &none, &CancelToken::new()).is_err());
        // MusicBrainz off: CTDB metadata stands in.
        let ctdb_only = OnlineOptions { enabled: true, ctdb: true, ..Default::default() };
        let r3 = lookup(&info, &ctdb_only);
        let c = release_candidates(&info, &r3);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].label(), "The Lime Ensemble - Simulated Sessions (2026) · Lime Records  (via CTDB)");
        assert!(c[0].source().starts_with("CTDB metadata 0a7e5d1c"));
        assert!(c[0].release.has_front_cover);
        assert_eq!(c[0].release.to_metadata(&info.toc).tracks[&4].artist.as_deref(), Some("Guest Soloist"));
        assert_eq!(release_candidates(&info, &r).len(), 2, "MusicBrainz wins when it answers");
    }

    #[test]
    fn demo_rip_with_online_results() {
        let mut s = inspect(demo_drive()).unwrap();
        let info = s.info().clone();
        let r = lookup(&info, &OnlineOptions::all());
        let rel = mb_releases(&r)[0].clone();
        let meta = rel.to_metadata(&info.toc);
        let out = tmp("online");
        let mut req = RipRequest::new(&out);
        req.mode = ReadMode::Burst;
        req.test_and_copy = false;
        req.offset = Some(DEMO_DRIVE_OFFSET);
        req.verification = Some(r.verification());
        req.metadata_source = Some(metadata_source(&rel));
        req.cover = r.cover_art.clone();
        let o = rip(&mut s, &req, Some(&meta), &mut |_| {}, &CancelToken::new()).unwrap();
        for t in &o.tracks {
            let (ar, ct) = track_result_text(t);
            assert!(ar.starts_with("accurate (confidence"), "track {}: {ar}", t.track);
            assert!(ct.starts_with("CTDB accurate (31)"), "track {}: {ct}", t.track);
        }
        let sum = verification_summary(&o);
        assert!(sum.starts_with("AccurateRip: all 4 tracks accurately ripped (min confidence 52)"), "{sum}");
        assert!(sum.contains("CTDB: verified (confidence 31)"), "{sum}");
        assert!(o.log_text.contains("MusicBrainz release 0a7e5d1c-6a55-4e2b-9b8e-d3e0a0c0de01"), "{}", o.log_text);
        let f = o.files.iter().find(|f| f.track == 2).and_then(|f| f.path.clone()).unwrap();
        let art = lime_tags::read_front_cover(&f).unwrap().expect("cover embedded");
        assert_eq!(art.mime, "image/jpeg");
        assert!(f.parent().unwrap().join("cover.jpg").is_file());
        assert!(f.to_string_lossy().contains("Steady State"));
        let _ = std::fs::remove_dir_all(&out);

        // Without the offset the same rip does not match AccurateRip.
        let mut s = inspect(demo_drive()).unwrap();
        let out = tmp("nooffset");
        let mut req = RipRequest::new(&out);
        req.mode = ReadMode::Burst;
        req.test_and_copy = false;
        req.tracks = vec![2];
        req.online = OnlineOptions::all(); // fetched by rip() from the recorded responses
        let o = rip(&mut s, &req, None, &mut |_| {}, &CancelToken::new()).unwrap();
        let t = o.tracks.iter().find(|t| t.track == 2).unwrap();
        assert!(track_result_text(t).0.starts_with("MISMATCH"), "{:?}", track_result_text(t));
        assert!(verification_summary(&o).contains("1 MISMATCH"), "{}", verification_summary(&o));
        let _ = std::fs::remove_dir_all(&out);
    }
}
