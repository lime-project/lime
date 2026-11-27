//! High-level ripping API: inspect a disc, produce placeholder metadata,
//! rip selected tracks (or a single image) to files with progress events,
//! write the cue sheet, the sealed rip log and the extra files, and re-rip
//! problem tracks into an existing rip.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cdtext::{self, CdText};
use crate::checksum::{TrackChecksummer, TrackChecksums};
use crate::cue::{self, CueFiles, CueStyle, CueText, CueTrackText, GapHandling};
use crate::drive::{CdDrive, DriveCapabilities, DriveInfo};
use crate::dsp::DeEmphasis;
use crate::encode::{EncoderFactory, TrackEncoder, TrackTags};
use crate::engine::{CancelToken, RangeReport, ReadEvent, ReadMode, ReadOptions, SecureReader, SectorStatus};
use crate::extras::{self, ExtraFiles, ExtraKind, NfoData, NfoTrack};
use crate::gaps::{detect_layout, DiscLayout, GapOptions};
use crate::log::{
    utc_now_string, LogCrcs, LogDiscIds, LogOutput, LogSettings, LogSummary, LogSuspicious, LogTocRow, LogTrack, RerunRecord,
    RipLog,
};
use crate::online::{self, OnlineOptions, OnlineResults};
use crate::progress::{
    geometry, CacheInfo, PlannedJob, ReadStatus, RipPlan, SectorBlock, SpeedTracker, TrackResult, TrackState, TrackVerdict,
};
use crate::quality::{self, QualityScore};
use crate::replaygain::{self, Gain, GainMeter};
use crate::toc::{format_time, Toc, SAMPLES_PER_SECTOR};
use crate::verify::accuraterip::{self, ArDiscId, ArLookup, ArStatus, ArTrackResult, OffsetDetection};
use crate::verify::ctdb::{self, CtdbDiscCrc, CtdbLookup, CtdbStatus, CtdbTrackStatus};
use crate::verify::musicbrainz::CoverArt;
use crate::verify::{freedb_id, musicbrainz, HttpGet};
use crate::{RipError, ENGINE_VERSION};

/// Disc identifiers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscIds {
    pub accuraterip: ArDiscId,
    pub freedb: u32,
    pub musicbrainz: String,
    pub ctdb_tocid: String,
}

impl DiscIds {
    pub fn from_toc(toc: &Toc) -> DiscIds {
        DiscIds {
            accuraterip: ArDiscId::from_toc(toc),
            freedb: freedb_id(toc),
            musicbrainz: musicbrainz::disc_id(toc),
            ctdb_tocid: ctdb::toc_id(toc),
        }
    }
}

/// Everything learned about the disc before ripping.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiscInfo {
    pub drive: DriveInfo,
    pub capabilities: DriveCapabilities,
    pub toc: Toc,
    pub layout: DiscLayout,
    pub cd_text: Option<CdText>,
    pub ids: DiscIds,
}

impl DiscInfo {
    /// Hidden track one audio, if the disc has one (track 1 index 00 at
    /// LBA ≥ 0 with a length > 0).
    pub fn htoa(&self) -> Option<HtoaInfo> {
        let (start, end) = cue::htoa_extent(&self.layout)?;
        (end > start).then_some(HtoaInfo { start, end, sectors: end - start, silent: None })
    }
}

/// Hidden track one audio (the part of track 1's pre-gap on the disc).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtoaInfo {
    pub start: i32,
    pub end: i32,
    pub sectors: i32,
    /// Whether the region is digital silence (`None` = not probed).
    pub silent: Option<bool>,
}

impl HtoaInfo {
    /// Length as `m:ss.ff`.
    pub fn duration(&self) -> String {
        format_time(self.sectors as i64)
    }
}

/// Inspection settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectOptions {
    pub detect_gaps: bool,
    pub gap: GapOptions,
    pub read_cd_text: bool,
}

impl Default for InspectOptions {
    fn default() -> Self {
        InspectOptions { detect_gaps: true, gap: GapOptions::default(), read_cd_text: true }
    }
}

/// Track metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackMetadata {
    pub title: String,
    /// Track artist when it differs from the album artist (compilations,
    /// guest appearances). `None` = album artist.
    pub artist: Option<String>,
    pub composer: Option<String>,
    /// MusicBrainz recording id (written as `MUSICBRAINZ_TRACKID`).
    #[serde(default)]
    pub recording_id: Option<String>,
}

/// Album metadata (placeholder until a metadata provider fills it).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumMetadata {
    pub artist: String,
    pub title: String,
    pub date: Option<String>,
    pub genre: Option<String>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub tracks: BTreeMap<u8, TrackMetadata>,
    /// Compilation ("Various Artists"): written as `COMPILATION=1`.
    #[serde(default)]
    pub compilation: bool,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub catalog_number: Option<String>,
    /// UPC/EAN; falls back to the disc's MCN when tagging.
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub original_date: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_id: Option<String>,
    #[serde(default)]
    pub musicbrainz_release_group_id: Option<String>,
    /// Free text for the `.nfo` "notes" placeholder.
    #[serde(default)]
    pub notes: Option<String>,
}

/// Album artist used for compilations.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

impl AlbumMetadata {
    /// From CD-Text when available, otherwise "Unknown Artist" / "Track NN".
    pub fn placeholder(info: &DiscInfo) -> AlbumMetadata {
        let ct = info.cd_text.as_ref();
        let album = ct.map(|c| &c.album);
        let mut m = AlbumMetadata {
            artist: album.and_then(|a| a.performer.clone()).unwrap_or_else(|| "Unknown Artist".into()),
            title: album.and_then(|a| a.title.clone()).unwrap_or_else(|| "Unknown Album".into()),
            barcode: info.layout.mcn.clone(),
            ..Default::default()
        };
        for t in info.toc.audio_tracks() {
            let f = ct.and_then(|c| c.tracks.get(&t.number));
            m.tracks.insert(
                t.number,
                TrackMetadata {
                    title: f.and_then(|f| f.title.clone()).unwrap_or_else(|| format!("Track {:02}", t.number)),
                    artist: f.and_then(|f| f.performer.clone()).filter(|p| *p != m.artist),
                    composer: f.and_then(|f| f.composer.clone().or_else(|| f.songwriter.clone())),
                    recording_id: None,
                },
            );
        }
        if m.artist.eq_ignore_ascii_case(VARIOUS_ARTISTS) {
            m.compilation = true;
        }
        m
    }

    fn track_title(&self, n: u8) -> String {
        self.tracks.get(&n).map(|t| t.title.clone()).unwrap_or_else(|| format!("Track {n:02}"))
    }

    /// Effective artist of a track (track artist, else album artist).
    pub fn track_artist(&self, n: u8) -> String {
        self.tracks.get(&n).and_then(|t| t.artist.clone()).unwrap_or_else(|| self.artist.clone())
    }

    /// Set (or clear with `None` / an empty string / the album artist) the
    /// artist of one track.
    pub fn set_track_artist(&mut self, n: u8, artist: Option<&str>) {
        let a = artist.map(str::trim).filter(|a| !a.is_empty() && *a != self.artist).map(str::to_string);
        self.tracks.entry(n).or_insert_with(|| TrackMetadata { title: format!("Track {n:02}"), ..Default::default() }).artist = a;
    }

    /// Whether tracks have different artists.
    pub fn has_track_artists(&self) -> bool {
        self.tracks.values().any(|t| t.artist.is_some())
    }

    /// Turn the album into a compilation: every track keeps its effective
    /// artist explicitly and the album artist becomes `album_artist`
    /// (usually [`VARIOUS_ARTISTS`]).
    pub fn make_compilation(&mut self, album_artist: &str) {
        let old = self.artist.clone();
        for t in self.tracks.values_mut() {
            if t.artist.is_none() {
                t.artist = Some(old.clone());
            }
        }
        self.artist = album_artist.to_string();
        for t in self.tracks.values_mut() {
            if t.artist.as_deref() == Some(album_artist) {
                t.artist = None;
            }
        }
        self.compilation = true;
    }

    /// Split "Artist / Title" style titles (common in CD-Text of
    /// compilations) into track artist + title. Returns how many tracks
    /// were changed. `sep` is e.g. `" / "` or `" - "`.
    pub fn split_artist_from_titles(&mut self, sep: &str) -> usize {
        let mut n = 0;
        let album_artist = self.artist.clone();
        for t in self.tracks.values_mut() {
            if let Some((a, title)) = t.title.split_once(sep) {
                let (a, title) = (a.trim(), title.trim());
                if !a.is_empty() && !title.is_empty() {
                    t.artist = (a != album_artist).then(|| a.to_string());
                    t.title = title.to_string();
                    n += 1;
                }
            }
        }
        n
    }
}

/// Pre-fetched verification data (fetch with [`RipSession::lookup_accuraterip`]
/// / [`RipSession::lookup_ctdb`] or leave `None` for "not checked").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub accuraterip: Option<ArLookup>,
    pub ctdb: Option<CtdbLookup>,
}

fn yes() -> bool {
    true
}

/// Rip settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RipOptions {
    pub read: ReadOptions,
    pub cue_style: CueStyle,
    pub test_and_copy: bool,
    /// Only run the test pass (no files).
    pub test_only: bool,
    pub output_dir: PathBuf,
    /// Per-track file name template (without extension). Placeholders:
    /// `%tracknumber%`, `%title%`, `%artist%`, `%album%`, `%albumartist%`,
    /// `%year%`, `%discnumber%`. `/` or `\` create sub-folders.
    pub file_template: String,
    /// Name template for image / cue / log files.
    pub album_template: String,
    pub write_cue: bool,
    pub write_log: bool,
    /// Extract hidden track one audio to its own file (multi-file modes).
    pub rip_htoa: bool,
    pub verification: Verification,
    /// Result of an accurate-stream test, for the log.
    pub accurate_stream: Option<bool>,
    /// Online lookups performed by [`RipSession::rip`] for any
    /// `verification` part still `None` (all off by default = offline).
    pub online: OnlineOptions,
    /// Where the album metadata came from (for the log), e.g.
    /// "MusicBrainz release `<mbid>`" or "CD-Text".
    pub metadata_source: Option<String>,
    /// `.nfo`, `.sfv`, `.md5`, `.sha256`, cover, state file.
    #[serde(default)]
    pub extras: ExtraFiles,
    /// Measure ReplayGain (track + album) while ripping and tag the files.
    #[serde(default = "yes")]
    pub replaygain: bool,
    /// Remove pre-emphasis from flagged tracks when encoding (checksums and
    /// verification always use the disc audio). Off = keep and tag.
    #[serde(default)]
    pub deemphasis: bool,
    /// Probe the HTOA region first and skip it when it is digital silence.
    #[serde(default = "yes")]
    pub skip_silent_htoa: bool,
    /// Explicit per-track file paths (relative to `output_dir`, without
    /// extension; key 0 = HTOA) overriding `file_template` — e.g. names
    /// planned by the library organiser.
    #[serde(default)]
    pub track_paths: BTreeMap<u8, PathBuf>,
    /// Explicit base path for image / cue / log / nfo / sfv (relative to
    /// `output_dir`, without extension) overriding `album_template`.
    #[serde(default)]
    pub album_path: Option<PathBuf>,
    /// Front cover: embedded into FLAC files (`embed_cover`) and written
    /// next to them when `extras.cover` is on.
    #[serde(default)]
    pub cover: Option<CoverArt>,
    #[serde(default = "yes")]
    pub embed_cover: bool,
    /// One-line drive profile for the log (see [`crate::profile`]).
    #[serde(default)]
    pub drive_profile: Option<String>,
    /// Lines about additional copies for the log ("ALAC → …").
    #[serde(default)]
    pub copies_note: Vec<String>,
}

impl Default for RipOptions {
    fn default() -> Self {
        RipOptions {
            read: ReadOptions::default(),
            cue_style: CueStyle::MultiFile(GapHandling::AppendedToPrevious),
            test_and_copy: true,
            test_only: false,
            output_dir: PathBuf::from("."),
            file_template: "%tracknumber% - %title%".into(),
            album_template: "%albumartist% - %album%".into(),
            write_cue: true,
            write_log: true,
            rip_htoa: true,
            verification: Verification::default(),
            accurate_stream: None,
            online: OnlineOptions::default(),
            metadata_source: None,
            extras: ExtraFiles::default(),
            replaygain: true,
            deemphasis: false,
            skip_silent_htoa: true,
            track_paths: BTreeMap::new(),
            album_path: None,
            cover: None,
            embed_cover: true,
            drive_profile: None,
            copies_note: Vec::new(),
        }
    }
}

/// Which pass is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pass {
    Test,
    Copy,
}

/// Progress notifications. `track` is 0 for the HTOA file / whole image.
///
/// The first seven variants are the original coarse events; the rest form
/// the rich stream for ripper UIs (see the crate docs for the order).
#[derive(Clone, Debug, PartialEq)]
pub enum RipEvent {
    JobStarted { track: u8, pass: Pass },
    Progress { track: u8, pass: Pass, sectors_done: u64, sectors_total: u64 },
    Retrying { track: u8, lba: i32, batch: u32 },
    Suspicious { track: u8, lba: i32 },
    JobFinished { track: u8, pass: Pass, crc32: u32 },
    FileWritten(PathBuf),
    Finished,
    /// First event of a run: the jobs, their physical extents and the total.
    Plan(RipPlan),
    /// Per-track lifecycle (`Queued` → `Reading` → `Verifying` → `Done`).
    TrackState { track: u8, state: TrackState },
    /// Read results for a run of sectors (clean runs are coalesced up to
    /// [`CLEAN_BLOCK_SECTORS`]; anything else is sent as it happens).
    Sectors(SectorBlock),
    /// Live status (LBA, speed, ETA, mode, C2, cache), ~5 per second.
    Status(ReadStatus),
    /// CRCs after the copy pass, then again with AccurateRip / CTDB results.
    TrackResult(TrackResult),
    /// The rip quality score (sent before the log is written).
    Quality(QualityScore),
    /// An extra file (cue, log, nfo, sfv, md5, sha256, cover, state).
    ExtraFile { kind: ExtraKind, path: PathBuf },
    /// Informational message ("HTOA is digital silence — skipped").
    Note(String),
}

/// Upper bound for coalesced clean [`RipEvent::Sectors`] runs (10 s).
pub const CLEAN_BLOCK_SECTORS: u32 = 750;

/// Result for one ripped file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileOutcome {
    /// Track number (0 = HTOA or image).
    pub track: u8,
    pub path: Option<PathBuf>,
    /// Checksums over the file's audio.
    pub copy: Option<TrackChecksums>,
    pub test: Option<TrackChecksums>,
    pub report: RangeReport,
}

/// Result for one track's canonical (TOC) extent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackOutcome {
    pub track: u8,
    pub sums: TrackChecksums,
    pub accuraterip: Option<ArTrackResult>,
    /// CTDB per-track CRC (whole-disc rips only) and verdict.
    pub ctdb_crc: Option<u32>,
    pub ctdb: Option<CtdbTrackStatus>,
    /// Overall verdict (database + read errors).
    #[serde(default = "verdict_ok")]
    pub verdict: TrackVerdict,
}

fn verdict_ok() -> TrackVerdict {
    TrackVerdict::Ok
}

/// Everything produced by [`RipSession::rip`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RipOutcome {
    pub files: Vec<FileOutcome>,
    pub tracks: Vec<TrackOutcome>,
    pub ctdb_crc: Option<u32>,
    pub cue: Option<String>,
    pub cue_path: Option<PathBuf>,
    pub log: RipLog,
    pub log_text: String,
    pub log_path: Option<PathBuf>,
    #[serde(default)]
    pub quality: QualityScore,
    /// ReplayGain per file (key = file label: track number, 0 = HTOA/image).
    #[serde(default)]
    pub track_gains: BTreeMap<u8, Gain>,
    #[serde(default)]
    pub album_gain: Option<Gain>,
    /// Extra files written (cue, log, nfo, sfv, ...).
    #[serde(default)]
    pub extra_files: Vec<(ExtraKind, PathBuf)>,
    /// Folder holding the cue / log / nfo (the album folder).
    #[serde(default)]
    pub album_dir: PathBuf,
    /// The verification data used (so a re-rip can reuse it).
    #[serde(default)]
    pub verification: Verification,
    /// Metadata the files were tagged with.
    #[serde(default)]
    pub meta: Option<AlbumMetadata>,
    /// Options of the rip (cover bytes stripped; the cover file is in
    /// `extra_files`) so [`RipSession::rerip_from_state`] can reproduce paths.
    #[serde(default)]
    pub options: Option<RipOptions>,
}

impl RipOutcome {
    /// Audio files written, in disc order.
    pub fn audio_paths(&self) -> Vec<PathBuf> {
        self.files.iter().filter_map(|f| f.path.clone()).collect()
    }

    /// Tracks a re-rip should cover (see [`rerip_candidates`]).
    pub fn problem_tracks(&self) -> Vec<u8> {
        rerip_candidates(&self.log)
    }

    /// Save as JSON (what [`ExtraFiles::state_json`] writes).
    pub fn save_state(&self, path: &Path) -> Result<(), RipError> {
        let j = serde_json::to_string_pretty(self).map_err(|e| RipError::Other(e.to_string()))?;
        std::fs::write(path, j)?;
        Ok(())
    }

    /// Load a state file written by [`RipOutcome::save_state`].
    pub fn load_state(path: &Path) -> Result<RipOutcome, RipError> {
        let s = std::fs::read_to_string(path)?;
        serde_json::from_str(&s).map_err(|e| RipError::Parse(format!("{}: {e}", path.display())))
    }

    /// Path of the state file inside `album_dir`, if one was written.
    pub fn state_path(&self) -> Option<&Path> {
        self.extra_files.iter().find(|(k, _)| *k == ExtraKind::State).map(|(_, p)| p.as_path())
    }
}

/// Tracks of a log that deserve a re-rip: suspicious positions, test/copy
/// CRC mismatches, or an AccurateRip mismatch that CTDB does not overrule.
/// Single-file rips report the image as track 0 when it has problems.
pub fn rerip_candidates(log: &RipLog) -> Vec<u8> {
    let mut v: Vec<u8> = log
        .tracks
        .iter()
        .filter(|t| {
            let ctdb_ok = matches!(t.ctdb, Some(CtdbTrackStatus::Accurate { .. }));
            !t.suspicious.is_empty()
                || t.crcs.matches() == Some(false)
                || (t.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::NotAccurate) && !ctdb_ok)
        })
        .map(|t| t.track)
        .collect();
    if let Some(img) = &log.image {
        if !img.suspicious.is_empty() || img.crcs.matches() == Some(false) {
            v.push(0);
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// Sample window consumer that tolerates duplicates (overlapping reads) and
/// records gaps (left-out samples).
#[derive(Clone, Debug)]
struct Tap {
    end: i64,
    next: i64,
    gap: bool,
}

impl Tap {
    fn new(start: i64, end: i64) -> Tap {
        Tap { end, next: start, gap: false }
    }
    fn take<'b>(&mut self, pos: i64, bytes: &'b [u8]) -> Option<&'b [u8]> {
        self.take_at(pos, bytes).map(|x| x.1)
    }
    /// Like `take`, also returning the absolute position of the slice.
    fn take_at<'b>(&mut self, pos: i64, bytes: &'b [u8]) -> Option<(i64, &'b [u8])> {
        let n = (bytes.len() / 4) as i64;
        let lo = pos.max(self.next);
        let hi = (pos + n).min(self.end);
        if lo >= hi {
            return None;
        }
        if lo > self.next {
            self.gap = true;
        }
        self.next = hi;
        Some((lo, &bytes[((lo - pos) * 4) as usize..((hi - pos) * 4) as usize]))
    }
}

/// One read job: a sector range, optionally a file, and per-track AR taps.
#[derive(Clone, Debug)]
struct Job {
    label: u8,
    read: (i32, i32),
    file: Option<(i32, i32, PathBuf)>,
    tracks: Vec<(u8, i32, i32)>,
}

impl Job {
    fn is_image(&self) -> bool {
        self.label == 0 && self.tracks.len() > 1
    }
}

struct PassResult {
    file_sums: Option<TrackChecksums>,
    track_sums: Vec<(u8, TrackChecksums)>,
    report: RangeReport,
    path: Option<PathBuf>,
    gain: Option<GainMeter>,
}

/// De-emphasis applied to the sample ranges of flagged tracks.
struct Deemph {
    ranges: Vec<(i64, i64)>,
    filt: DeEmphasis,
}

impl Deemph {
    fn apply<'b>(&mut self, pos: i64, b: &'b [u8]) -> Cow<'b, [u8]> {
        let end = pos + (b.len() / 4) as i64;
        if !self.ranges.iter().any(|&(a, z)| a < end && z > pos) {
            return Cow::Borrowed(b);
        }
        let mut v = b.to_vec();
        for &(a, z) in &self.ranges {
            let (lo, hi) = (a.max(pos), z.min(end));
            if lo < hi {
                self.filt.process_bytes(&mut v[((lo - pos) * 4) as usize..((hi - pos) * 4) as usize]);
            }
        }
        Cow::Owned(v)
    }
}

/// Per-run state shared by the passes (speed/ETA, totals).
struct RunCtx {
    tracker: SpeedTracker,
    cache: CacheInfo,
}

/// Turns engine events into rich [`RipEvent`]s.
struct Pump<'e> {
    events: &'e mut dyn FnMut(RipEvent),
    tracker: &'e mut SpeedTracker,
    cache: CacheInfo,
    label: u8,
    pass: Pass,
    mode: ReadMode,
    c2: bool,
    pending: Option<SectorBlock>,
    lba: i32,
    job_done: u64,
    job_total: u64,
}

impl Pump<'_> {
    fn flush(&mut self) {
        if let Some(b) = self.pending.take() {
            (self.events)(RipEvent::Sectors(b));
        }
    }

    fn status(&mut self, force: bool) {
        if let Some((speed, avg, eta)) = self.tracker.sample(force) {
            let st = ReadStatus {
                track: self.label,
                pass: self.pass,
                lba: self.lba,
                job_done: self.job_done,
                job_total: self.job_total,
                run_done: self.tracker.run_done,
                run_total: self.tracker.run_total,
                speed_x: speed,
                average_speed_x: avg,
                eta_secs: eta,
                read_mode: self.mode,
                c2: self.c2,
                c2_errors: self.tracker.c2_errors,
                rereads: self.tracker.rereads,
                suspicious_sectors: self.tracker.suspicious,
                cache: self.cache,
                radius_mm: geometry::radius_mm(self.lba),
            };
            (self.events)(RipEvent::Status(st));
        }
    }

    fn on_read(&mut self, e: ReadEvent) {
        let (label, pass) = (self.label, self.pass);
        match e {
            ReadEvent::Progress { sectors_done, sectors_total } => {
                let delta = sectors_done.saturating_sub(self.job_done);
                self.tracker.run_done += delta;
                self.job_done = sectors_done;
                self.job_total = sectors_total;
                (self.events)(RipEvent::Progress { track: label, pass, sectors_done, sectors_total });
                self.status(false);
            }
            ReadEvent::Retrying { lba, batch } => {
                self.lba = lba;
                self.flush();
                (self.events)(RipEvent::Retrying { track: label, lba, batch });
                self.status(false);
            }
            ReadEvent::Suspicious { lba } => (self.events)(RipEvent::Suspicious { track: label, lba }),
            ReadEvent::TimingProblem { .. } => {}
            ReadEvent::Sectors { lba, count, status, c2_errors } => {
                self.lba = lba + count as i32;
                self.tracker.c2_errors += c2_errors as u64;
                match status {
                    SectorStatus::Recovered { rereads } => self.tracker.rereads += rereads as u64,
                    SectorStatus::Suspicious { rereads } => {
                        self.tracker.rereads += rereads as u64;
                        self.tracker.suspicious += count as u64;
                    }
                    SectorStatus::Unreadable => self.tracker.suspicious += count as u64,
                    _ => {}
                }
                let mergeable = matches!(status, SectorStatus::Clean | SectorStatus::Missing) && c2_errors == 0;
                if let Some(p) = self.pending.as_mut() {
                    if mergeable && p.status == status && p.lba + p.count as i32 == lba && p.count + count <= CLEAN_BLOCK_SECTORS {
                        p.count += count;
                        return;
                    }
                }
                self.flush();
                let block = SectorBlock { track: label, pass, lba, count, status, c2_errors, radius_mm: geometry::radius_mm(lba) };
                if mergeable {
                    self.pending = Some(block);
                } else {
                    (self.events)(RipEvent::Sectors(block));
                }
            }
        }
    }
}

fn sanitize_component(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    while out.ends_with('.') || out.ends_with(' ') {
        out.pop();
    }
    let out = out.trim_start().to_string();
    if out.is_empty() {
        "_".into()
    } else {
        out
    }
}

/// Expand a file-name template into a relative path (sanitized per component).
pub fn render_template(template: &str, meta: &AlbumMetadata, track: Option<u8>) -> PathBuf {
    let mut p = PathBuf::new();
    for comp in template.split(['/', '\\']) {
        let mut s = comp.to_string();
        let t = track.unwrap_or(0);
        let tm = meta.tracks.get(&t);
        let reps = [
            ("%tracknumber%", format!("{t:02}")),
            ("%title%", if t == 0 { "Hidden Track".into() } else { meta.track_title(t) }),
            ("%artist%", tm.and_then(|x| x.artist.clone()).unwrap_or_else(|| meta.artist.clone())),
            ("%albumartist%", meta.artist.clone()),
            ("%album%", meta.title.clone()),
            ("%year%", meta.date.clone().unwrap_or_default().chars().take(4).collect()),
            ("%discnumber%", meta.disc_number.map(|d| d.to_string()).unwrap_or_default()),
        ];
        for (k, v) in reps {
            s = s.replace(k, &v);
        }
        p.push(sanitize_component(&s));
    }
    p
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

fn round_to(v: f64, decimals: i32) -> f64 {
    let f = 10f64.powi(decimals);
    (v * f).round() / f
}

/// The high-level session.
pub struct RipSession<D: CdDrive> {
    drive: D,
    info: DiscInfo,
}

impl<D: CdDrive> RipSession<D> {
    /// Read TOC, detect gaps/indices/ISRC/MCN/pre-emphasis, read CD-Text and
    /// compute ids.
    pub fn inspect(mut drive: D, opts: &InspectOptions) -> Result<Self, RipError> {
        let toc = drive.read_toc()?;
        if toc.audio_track_count() == 0 {
            return Err(RipError::InvalidToc("no audio tracks".into()));
        }
        let capabilities = drive.capabilities().unwrap_or_default();
        let layout = if opts.detect_gaps {
            detect_layout(&mut drive, &toc, &opts.gap)?
        } else {
            DiscLayout::from_toc(&toc)
        };
        let cd_text = if opts.read_cd_text {
            drive.read_cd_text().ok().flatten().and_then(|p| cdtext::parse(&p))
        } else {
            None
        };
        let info = DiscInfo { drive: drive.info(), capabilities, ids: DiscIds::from_toc(&toc), toc, layout, cd_text };
        Ok(RipSession { drive, info })
    }

    /// Wrap an already inspected disc (e.g. after [`crate::media::quick_disc`]
    /// plus a full inspection elsewhere).
    pub fn from_parts(drive: D, info: DiscInfo) -> Self {
        RipSession { drive, info }
    }

    pub fn info(&self) -> &DiscInfo {
        &self.info
    }

    pub fn drive_mut(&mut self) -> &mut D {
        &mut self.drive
    }

    pub fn into_drive(self) -> D {
        self.drive
    }

    pub fn metadata_placeholder(&self) -> AlbumMetadata {
        AlbumMetadata::placeholder(&self.info)
    }

    pub fn lookup_accuraterip(&self, get: HttpGet<'_>) -> ArLookup {
        accuraterip::lookup(&self.info.ids.accuraterip, get)
    }

    pub fn lookup_ctdb(&self, get: HttpGet<'_>) -> CtdbLookup {
        ctdb::lookup(&self.info.toc, get)
    }

    /// MusicBrainz release candidates for this disc.
    pub fn lookup_musicbrainz(&self, get: HttpGet<'_>) -> musicbrainz::MbLookup {
        musicbrainz::lookup(&self.info.toc, get)
    }

    /// Every lookup enabled in `opts` with the built-in HTTP client
    /// (AccurateRip + drive offset table, CTDB, MusicBrainz, cover art).
    /// Returns empty results without touching the network when disabled.
    pub fn lookup_online(&self, opts: &OnlineOptions) -> OnlineResults {
        online::lookup_all(&self.info, opts)
    }

    /// [`RipSession::lookup_online`] with an injected HTTP function.
    pub fn lookup_online_with(&self, opts: &OnlineOptions, get: HttpGet<'_>) -> OnlineResults {
        online::lookup_all_with(&self.info, opts, get)
    }

    /// Detect the drive's read offset with this disc as a key disc
    /// (requires an AccurateRip entry with offset-finding CRCs). Reads a
    /// few sectors per track without offset correction; writes nothing.
    pub fn detect_read_offset(
        &mut self,
        chunks: &[accuraterip::ArChunk],
        max_tracks: usize,
        cancel: &CancelToken,
    ) -> Result<OffsetDetection, RipError> {
        accuraterip::detect_read_offset(&mut self.drive, &self.info.toc, chunks, max_tracks, cancel)
    }

    /// Read the hidden-track-one-audio region (burst, a few hundred
    /// sectors at most) and report whether it is digital silence.
    pub fn probe_htoa(&mut self) -> Result<Option<HtoaInfo>, RipError> {
        let Some(mut h) = self.info.htoa() else { return Ok(None) };
        let mut silent = true;
        let mut lba = h.start;
        while lba < h.end && silent {
            let n = 25.min(h.end - lba);
            match self.drive.read_audio(lba, n as u32, false) {
                Ok(r) => silent = r.data.iter().all(|&b| b == 0),
                Err(crate::DriveError::NoDisc) => return Err(crate::DriveError::NoDisc.into()),
                Err(_) => {
                    // Unreadable HTOA: treat as audio so the user sees it.
                    silent = false;
                }
            }
            lba += n;
        }
        h.silent = Some(silent);
        Ok(Some(h))
    }

    fn tags_for(&self, label: u8, is_image: bool, meta: &AlbumMetadata, deemphasized: bool) -> TrackTags {
        let n = label;
        let tm = meta.tracks.get(&n);
        let mut extra = vec![("MUSICBRAINZ_DISCID".to_string(), self.info.ids.musicbrainz.clone())];
        let mut put = |k: &str, v: Option<&String>| {
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                extra.push((k.to_string(), v.clone()));
            }
        };
        put("LABEL", meta.label.as_ref());
        put("CATALOGNUMBER", meta.catalog_number.as_ref());
        put("BARCODE", meta.barcode.as_ref().or(self.info.layout.mcn.as_ref()));
        put("ORIGINALDATE", meta.original_date.as_ref());
        put("MUSICBRAINZ_ALBUMID", meta.musicbrainz_release_id.as_ref());
        put("MUSICBRAINZ_RELEASEGROUPID", meta.musicbrainz_release_group_id.as_ref());
        put("MUSICBRAINZ_TRACKID", tm.and_then(|t| t.recording_id.as_ref()));
        if meta.compilation {
            extra.push(("COMPILATION".into(), "1".into()));
        }
        let emph = if is_image {
            self.info.layout.any_pre_emphasis()
        } else {
            self.info.layout.track(n).is_some_and(|t| t.pre_emphasis)
                || self.info.toc.track(n).is_some_and(|t| t.pre_emphasis)
        };
        if emph {
            if deemphasized {
                extra.push(("DEEMPHASIS".into(), "applied".into()));
            } else {
                extra.push(("PRE_EMPHASIS".into(), "1".into()));
            }
        }
        TrackTags {
            title: Some(if n == 0 {
                if is_image { meta.title.clone() } else { "Hidden Track".into() }
            } else {
                meta.track_title(n)
            }),
            artist: Some(tm.and_then(|t| t.artist.clone()).unwrap_or_else(|| meta.artist.clone())),
            album: Some(meta.title.clone()),
            album_artist: Some(meta.artist.clone()),
            track_number: (n > 0).then_some(n as u32),
            track_total: Some(self.info.toc.audio_track_count() as u32),
            disc_number: meta.disc_number,
            disc_total: meta.disc_total,
            date: meta.date.clone(),
            genre: meta.genre.clone(),
            composer: tm.and_then(|t| t.composer.clone()),
            isrc: self.info.layout.track(n).and_then(|t| t.isrc.clone()),
            comment: None,
            extra,
        }
    }

    /// Paths and jobs for `selected` tracks (plus HTOA when `htoa`).
    fn plan_jobs(
        &self,
        selected: &[u8],
        meta: &AlbumMetadata,
        opts: &RipOptions,
        ext: &str,
        htoa: bool,
    ) -> Result<(Vec<Job>, PathBuf), RipError> {
        let toc = &self.info.toc;
        let layout = &self.info.layout;
        let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
        let out_dir = &opts.output_dir;
        let album_base = opts.album_path.clone().unwrap_or_else(|| render_template(&opts.album_template, meta, None));
        let canonical = |n: u8| -> (i32, i32) {
            (toc.track(n).map(|t| t.start).unwrap_or(0), toc.track_end(n).unwrap_or(toc.leadout))
        };
        let mut jobs: Vec<Job> = Vec::new();
        match opts.cue_style {
            CueStyle::SingleFile => {
                let (a, b) = cue::file_extent(toc, layout, CueStyle::SingleFile, audio[0])
                    .ok_or_else(|| RipError::Other("empty layout".into()))?;
                jobs.push(Job {
                    label: 0,
                    read: (a, b),
                    file: Some((a, b, out_dir.join(with_ext(&album_base, ext)))),
                    tracks: audio.iter().map(|&n| (n, canonical(n).0, canonical(n).1)).collect(),
                });
            }
            CueStyle::MultiFile(gh) => {
                if htoa && gh != GapHandling::AppendedToNext && selected.contains(&audio[0]) {
                    if let Some((a, b)) = cue::htoa_extent(layout) {
                        jobs.push(Job {
                            label: 0,
                            read: (a, b),
                            file: Some((a, b, out_dir.join(self.track_rel(0, meta, opts, ext)))),
                            tracks: vec![],
                        });
                    }
                }
                for &n in selected {
                    let fe = cue::file_extent(toc, layout, opts.cue_style, n)
                        .ok_or_else(|| RipError::Other(format!("track {n} not in layout")))?;
                    let ce = canonical(n);
                    jobs.push(Job {
                        label: n,
                        read: (fe.0.min(ce.0), fe.1.max(ce.1)),
                        file: Some((fe.0, fe.1, out_dir.join(self.track_rel(n, meta, opts, ext)))),
                        tracks: vec![(n, ce.0, ce.1)],
                    });
                }
            }
        }
        Ok((jobs, album_base))
    }

    fn track_rel(&self, n: u8, meta: &AlbumMetadata, opts: &RipOptions, ext: &str) -> PathBuf {
        match opts.track_paths.get(&n) {
            Some(p) => with_ext(p, ext),
            None => with_ext(&render_template(&opts.file_template, meta, Some(n)), ext),
        }
    }

    /// Sample ranges to de-emphasise inside `job`.
    fn deemph_for(&self, job: &Job, opts: &RipOptions) -> Option<Deemph> {
        if !opts.deemphasis {
            return None;
        }
        let spsec = SAMPLES_PER_SECTOR as i64;
        let toc = &self.info.toc;
        let mut ranges = Vec::new();
        for t in &self.info.layout.tracks {
            let flagged = t.pre_emphasis || toc.track(t.track).is_some_and(|x| x.pre_emphasis);
            if !flagged {
                continue;
            }
            let end = self
                .info
                .layout
                .tracks
                .iter()
                .find(|x| x.track > t.track)
                .map(|x| x.region_start())
                .unwrap_or_else(|| toc.audio_leadout());
            ranges.push((t.region_start() as i64 * spsec, end as i64 * spsec));
        }
        // HTOA belongs to track 1.
        let (a, b) = job.file.as_ref().map(|(a, b, _)| (*a as i64 * spsec, *b as i64 * spsec)).unwrap_or((0, 0));
        ranges.retain(|&(x, y)| x < b && y > a);
        (!ranges.is_empty()).then(|| Deemph { ranges, filt: DeEmphasis::new() })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pass(
        &mut self,
        opts: &RipOptions,
        job: &Job,
        pass: Pass,
        meta: &AlbumMetadata,
        encoder: Option<&dyn EncoderFactory>,
        ctdb_tap: &mut Option<(Tap, CtdbDiscCrc)>,
        ctx: &mut RunCtx,
        events: &mut dyn FnMut(RipEvent),
        cancel: &CancelToken,
    ) -> Result<PassResult, RipError> {
        let toc = &self.info.toc;
        let spsec = SAMPLES_PER_SECTOR as i64;
        let mut file_tap = job.file.as_ref().map(|(a, b, _)| {
            (Tap::new(*a as i64 * spsec, *b as i64 * spsec), TrackChecksummer::new(((b - a) as i64 * spsec) as u64, false, false))
        });
        let mut track_taps: Vec<(u8, Tap, TrackChecksummer)> = job
            .tracks
            .iter()
            .map(|&(n, a, b)| {
                (
                    n,
                    Tap::new(a as i64 * spsec, b as i64 * spsec),
                    TrackChecksummer::new(((b - a) as i64 * spsec) as u64, toc.is_first_audio(n), toc.is_last_audio(n)),
                )
            })
            .collect();
        let mut enc: Option<Box<dyn TrackEncoder>> = match (encoder, &job.file) {
            (Some(f), Some((_, _, path))) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                Some(f.create(path)?)
            }
            _ => None,
        };
        let writing = enc.is_some();
        let mut gain = if writing && opts.replaygain { Some(GainMeter::new()?) } else { None };
        let mut deemph = if writing { self.deemph_for(job, opts) } else { None };
        let deemphasized = deemph.is_some();
        let label = job.label;
        events(RipEvent::JobStarted { track: label, pass });
        events(RipEvent::TrackState { track: label, state: TrackState::Reading { pass } });
        let audio_leadout = toc.audio_leadout();
        let read_opts = opts.read.clone();
        let c2 = read_opts.use_c2 && read_opts.mode == ReadMode::Secure && self.info.capabilities.c2_pointers;
        let mut pump = Pump {
            events: &mut *events,
            tracker: &mut ctx.tracker,
            cache: ctx.cache,
            label,
            pass,
            mode: read_opts.mode,
            c2,
            pending: None,
            lba: job.read.0,
            job_done: 0,
            job_total: (job.read.1 - job.read.0).max(0) as u64,
        };
        let mut reader = SecureReader::new(&mut self.drive, read_opts, audio_leadout);
        let res = reader.read_range(
            job.read.0 as i64 * spsec,
            ((job.read.1 - job.read.0) as i64 * spsec) as u64,
            &mut |pos, bytes| {
                if let Some((tap, sums)) = file_tap.as_mut() {
                    if let Some((at, b)) = tap.take_at(pos, bytes) {
                        sums.update(b);
                        let out = match deemph.as_mut() {
                            Some(d) => d.apply(at, b),
                            None => Cow::Borrowed(b),
                        };
                        if let Some(e) = enc.as_mut() {
                            e.write_pcm(&out)?;
                        }
                        if let Some(g) = gain.as_mut() {
                            g.add_bytes(&out);
                        }
                    }
                }
                for (_, tap, sums) in track_taps.iter_mut() {
                    if let Some(b) = tap.take(pos, bytes) {
                        sums.update(b);
                    }
                }
                if pass == Pass::Copy {
                    if let Some((tap, crc)) = ctdb_tap.as_mut() {
                        if let Some(b) = tap.take(pos, bytes) {
                            crc.update(b);
                        }
                    }
                }
                Ok(())
            },
            &mut |e| pump.on_read(e),
            cancel,
        );
        pump.flush();
        pump.status(true);
        drop(pump);
        let report = match res {
            Ok(r) => r,
            Err(e) => {
                if let Some(e) = enc.take() {
                    e.abort();
                }
                return Err(e);
            }
        };
        let file_sums = file_tap.map(|(_, s)| s.finish());
        let mut path = None;
        if let Some(e) = enc.take() {
            let mut tags = self.tags_for(label, job.is_image(), meta, deemphasized);
            if let Some(g) = &gain {
                tags.extra.extend(replaygain::tag_fields(Some(&g.result()), None));
            }
            path = Some(e.finish(&tags)?);
            if let Some(p) = &path {
                events(RipEvent::FileWritten(p.clone()));
            }
        }
        events(RipEvent::JobFinished { track: label, pass, crc32: file_sums.as_ref().map(|s| s.crc32).unwrap_or(0) });
        Ok(PassResult {
            file_sums,
            track_sums: track_taps.into_iter().map(|(n, _, s)| (n, s.finish())).collect(),
            report,
            path,
            gain,
        })
    }
}

fn read_mode_label(o: &ReadOptions) -> String {
    let base = match o.mode {
        ReadMode::Burst => "Burst".into(),
        ReadMode::Paranoid => "Paranoid".into(),
        ReadMode::Secure if o.use_c2 => "Secure (single read + C2)".into(),
        ReadMode::Secure => "Secure (double read + compare)".into(),
    };
    if o.extra_retry_batches > 0 {
        format!("{base}, +{} retry batches", o.extra_retry_batches)
    } else {
        base
    }
}

fn style_label(s: CueStyle) -> String {
    match s {
        CueStyle::SingleFile => "single image file (gaps in image)".into(),
        CueStyle::MultiFile(GapHandling::AppendedToPrevious) => "appended to previous track".into(),
        CueStyle::MultiFile(GapHandling::AppendedToNext) => "appended to next track".into(),
        CueStyle::MultiFile(GapHandling::LeftOut) => "left out".into(),
    }
}

fn suspicious_rel(report: &RangeReport, base: i64, end: i64) -> Vec<LogSuspicious> {
    report
        .suspicious
        .iter()
        .filter(|s| s.range.end > base && s.range.start < end)
        .map(|s| LogSuspicious {
            start: s.range.start.max(base) - base,
            end: s.range.end.min(end) - base,
            retry_batches: s.retry_batches,
            unreadable: s.unreadable,
        })
        .collect()
}

fn status_text(test_only: bool, susp: bool, missing: bool, crcs: &LogCrcs) -> String {
    if susp {
        "finished with errors (suspicious positions)".into()
    } else if crcs.matches() == Some(false) {
        "finished, but test and copy CRCs differ".into()
    } else if missing {
        "finished (samples missing at disc edge)".into()
    } else if test_only {
        "test OK".into()
    } else {
        "copy OK".into()
    }
}

/// Verdict for a log entry.
fn verdict_of(t: &LogTrack) -> TrackVerdict {
    if t.suspicious.iter().any(|s| s.unreadable) {
        TrackVerdict::Unreadable
    } else if !t.suspicious.is_empty() || t.crcs.matches() == Some(false) {
        TrackVerdict::Suspicious
    } else if t.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::Accurate)
        || matches!(t.ctdb, Some(CtdbTrackStatus::Accurate { .. }))
    {
        TrackVerdict::Accurate
    } else if t.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::NotAccurate)
        || matches!(t.ctdb, Some(CtdbTrackStatus::Differs))
    {
        TrackVerdict::NotAccurate
    } else {
        TrackVerdict::Ok
    }
}

/// Recompute the summary counters of a log from its tracks (keeps the
/// disc-level database fields).
fn resummarize(log: &mut RipLog) {
    let m = &mut log.summary;
    m.ar_accurate = 0;
    m.ar_not_accurate = 0;
    m.ar_not_present = 0;
    m.ar_not_fully_ripped = 0;
    m.ar_not_checked = 0;
    m.ctdb_tracks_accurate = 0;
    m.ctdb_tracks_differ = 0;
    for t in log.tracks.iter().filter(|t| t.track > 0) {
        match t.accuraterip.as_ref().map(|r| r.status) {
            Some(ArStatus::Accurate) => m.ar_accurate += 1,
            Some(ArStatus::NotAccurate) => m.ar_not_accurate += 1,
            Some(ArStatus::NotPresent) => m.ar_not_present += 1,
            Some(ArStatus::NotFullyRipped) => m.ar_not_fully_ripped += 1,
            None => m.ar_not_checked += 1,
        }
        match t.ctdb {
            Some(CtdbTrackStatus::Accurate { .. }) => m.ctdb_tracks_accurate += 1,
            Some(CtdbTrackStatus::Differs) => m.ctdb_tracks_differ += 1,
            _ => {}
        }
    }
    m.errors = log.tracks.iter().chain(log.image.iter()).any(|t| !t.suspicious.is_empty() || t.crcs.matches() == Some(false));
}

/// Read-only inputs to the log builder.
struct LogInputs<'a> {
    meta: &'a AlbumMetadata,
    opts: &'a RipOptions,
    verification: &'a Verification,
    encoder_desc: String,
    jobs: &'a [Job],
    files: &'a [FileOutcome],
    tracks: &'a [TrackOutcome],
    ctdb_crc: Option<u32>,
    ctdb_status: Option<CtdbStatus>,
    cue_path: Option<&'a Path>,
    gains: &'a BTreeMap<u8, Gain>,
    album_gain: Option<Gain>,
    deemphasized: bool,
    htoa_ripped: bool,
}

impl<D: CdDrive> RipSession<D> {
    /// Rip `tracks` (all audio tracks when empty; the single-file style always
    /// covers the whole disc) into `opts.output_dir`.
    ///
    /// Emits the coarse events and the rich stream (see the crate docs),
    /// writes the audio files, the cue sheet, the sealed log and the
    /// enabled extra files, and returns everything in [`RipOutcome`].
    pub fn rip(
        &mut self,
        tracks: &[u8],
        meta: &AlbumMetadata,
        opts: &RipOptions,
        encoder: &dyn EncoderFactory,
        events: &mut dyn FnMut(RipEvent),
        cancel: &CancelToken,
    ) -> Result<RipOutcome, RipError> {
        let toc = self.info.toc.clone();
        let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
        let selected: Vec<u8> = if tracks.is_empty() || opts.cue_style == CueStyle::SingleFile {
            audio.clone()
        } else {
            audio.iter().filter(|n| tracks.contains(n)).copied().collect()
        };
        if selected.is_empty() {
            return Err(RipError::Other("no audio tracks selected".into()));
        }
        // Opt-in online verification data (fetched before reading so a slow
        // network never interleaves with the drive).
        let mut verification = opts.verification.clone();
        if opts.online.use_accuraterip() && verification.accuraterip.is_none() {
            let o = OnlineOptions { ctdb: false, musicbrainz: false, cover_art: false, ..opts.online.clone() };
            verification.accuraterip = self.lookup_online(&o).accuraterip;
        }
        if opts.online.use_ctdb() && verification.ctdb.is_none() {
            let o = OnlineOptions { accuraterip: false, musicbrainz: false, cover_art: false, ..opts.online.clone() };
            verification.ctdb = self.lookup_online(&o).ctdb;
        }
        // HTOA: skip when it is digital silence.
        let mut rip_htoa = opts.rip_htoa;
        if rip_htoa && opts.skip_silent_htoa && matches!(opts.cue_style, CueStyle::MultiFile(_)) && selected.contains(&audio[0]) {
            if let Some(h) = self.probe_htoa()? {
                if h.silent == Some(true) {
                    rip_htoa = false;
                    events(RipEvent::Note(format!("hidden track one audio ({}) is digital silence, not ripped", h.duration())));
                }
            }
        }
        let ext = encoder.extension();
        let (jobs, album_base) = self.plan_jobs(&selected, meta, opts, ext, rip_htoa)?;
        let ripped = self.run_jobs(&jobs, &selected, meta, opts, encoder, &verification, events, cancel)?;
        let htoa_ripped = jobs.iter().any(|j| j.label == 0 && !j.is_image());
        let mut outcome = self.assemble(ripped, &jobs, &album_base, meta, opts, encoder, verification, htoa_ripped, events)?;
        self.write_cue(&mut outcome, &album_base, meta, opts, ext, events)?;
        self.finalize(&mut outcome, &jobs, meta, opts, encoder, events)?;
        events(RipEvent::Finished);
        Ok(outcome)
    }

    /// Re-rip only the problem tracks of `previous` (or the given `tracks`)
    /// with stronger settings and merge the result into the existing rip:
    /// files are replaced in place, the log gains a "Re-rip" record and its
    /// summary, quality score, ReplayGain, `.nfo`, manifests and state file
    /// are rewritten. The cue sheet is kept (paths do not change).
    ///
    /// `opts` must be the options of the original rip (same paths); `read`
    /// overrides the read settings (default: [`ReadOptions::paranoid_retry`]
    /// of the original with 4 extra batches). Single-file rips re-read the
    /// whole image.
    #[allow(clippy::too_many_arguments)]
    pub fn rerip(
        &mut self,
        previous: &RipOutcome,
        tracks: Option<&[u8]>,
        read: Option<ReadOptions>,
        meta: &AlbumMetadata,
        opts: &RipOptions,
        encoder: &dyn EncoderFactory,
        events: &mut dyn FnMut(RipEvent),
        cancel: &CancelToken,
    ) -> Result<RipOutcome, RipError> {
        let audio: Vec<u8> = self.info.toc.audio_tracks().map(|t| t.number).collect();
        let mut targets: Vec<u8> = match tracks {
            Some(t) => t.to_vec(),
            None => rerip_candidates(&previous.log),
        };
        if opts.cue_style == CueStyle::SingleFile && !targets.is_empty() {
            targets = audio.clone();
        }
        targets.retain(|n| *n == 0 || audio.contains(n));
        if targets.is_empty() {
            events(RipEvent::Note("nothing to re-rip: no problem tracks".into()));
            events(RipEvent::Finished);
            return Ok(previous.clone());
        }
        let mut fopts = opts.clone();
        if fopts.cover.is_none() {
            // Keep the embedded cover: reuse the cover file of the first rip.
            if let Some((_, p)) = previous.extra_files.iter().find(|(k, _)| *k == ExtraKind::Cover) {
                if let Ok(data) = std::fs::read(p) {
                    let mime = musicbrainz::sniff_image_mime(&data).unwrap_or("image/jpeg").to_string();
                    fopts.cover = Some(CoverArt { release_id: String::new(), mime, data });
                }
            }
        }
        let opts = &fopts;
        let mut ropts = opts.clone();
        ropts.read = read.unwrap_or_else(|| opts.read.paranoid_retry(4));
        ropts.test_and_copy = true;
        ropts.test_only = false;
        let verification = if previous.verification != Verification::default() {
            previous.verification.clone()
        } else {
            opts.verification.clone()
        };
        let ext = encoder.extension();
        // Track 0 (HTOA) is re-ripped with track 1's job set.
        let want_htoa = targets.contains(&0) && opts.cue_style != CueStyle::SingleFile;
        let mut sel: Vec<u8> = targets.iter().copied().filter(|n| *n > 0).collect();
        if want_htoa && !sel.contains(&audio[0]) {
            sel.insert(0, audio[0]);
        }
        let (mut jobs, album_base) = self.plan_jobs(&sel, meta, &ropts, ext, want_htoa)?;
        if want_htoa && !targets.contains(&audio[0]) {
            jobs.retain(|j| j.label != audio[0]);
        }
        events(RipEvent::Note(format!(
            "re-ripping track{} {} ({})",
            if targets.len() == 1 { "" } else { "s" },
            targets.iter().map(|n| format!("{n:02}")).collect::<Vec<_>>().join(", "),
            read_mode_label(&ropts.read)
        )));
        let ripped = self.run_jobs(&jobs, &sel, meta, &ropts, encoder, &verification, events, cancel)?;
        let htoa_ripped = previous.log.htoa_ripped;
        let fresh = self.assemble(ripped, &jobs, &album_base, meta, &ropts, encoder, verification, htoa_ripped, events)?;

        // Merge into the previous outcome.
        let mut out = previous.clone();
        let mut changed = Vec::new();
        for f in &fresh.files {
            let old_crc = out.files.iter().find(|o| o.track == f.track).and_then(|o| o.copy.as_ref().map(|c| c.crc32));
            if old_crc != f.copy.as_ref().map(|c| c.crc32) {
                changed.push(f.track);
            }
            match out.files.iter_mut().find(|o| o.track == f.track) {
                Some(o) => *o = f.clone(),
                None => out.files.push(f.clone()),
            }
        }
        out.files.sort_by_key(|f| f.track);
        for t in &fresh.tracks {
            let mut t = t.clone();
            if let Some(old) = out.tracks.iter().find(|o| o.track == t.track) {
                if old.sums.crc32 == t.sums.crc32 && t.ctdb.is_none() {
                    // Same audio as before: the whole-disc CTDB result still holds.
                    t.ctdb = old.ctdb;
                    t.ctdb_crc = old.ctdb_crc;
                }
            }
            match out.tracks.iter_mut().find(|o| o.track == t.track) {
                Some(o) => *o = t,
                None => out.tracks.push(t),
            }
        }
        out.tracks.sort_by_key(|t| t.track);
        let fresh_log = &fresh.log;
        for nt in fresh_log.tracks.iter().chain(fresh_log.image.iter()) {
            let mut nt = nt.clone();
            let slot = if opts.cue_style == CueStyle::SingleFile && fresh_log.image.as_ref() == Some(&nt) {
                out.log.image.as_mut()
            } else {
                out.log.tracks.iter_mut().find(|o| o.track == nt.track)
            };
            if let Some(o) = slot {
                if o.crcs.copy == nt.crcs.copy && nt.ctdb.is_none() {
                    nt.ctdb = o.ctdb;
                    nt.ctdb_crc = o.ctdb_crc;
                }
                *o = nt;
            }
        }
        let disc_changed = changed.iter().any(|n| *n > 0);
        if disc_changed && fresh.ctdb_crc.is_none() {
            out.ctdb_crc = None;
            out.log.summary.ctdb_disc_crc = None;
            if matches!(out.log.summary.ctdb, Some(CtdbStatus::Verified { .. }) | Some(CtdbStatus::Differs { .. })) {
                out.log.summary.ctdb = Some(CtdbStatus::NotChecked("tracks changed by a re-rip; rip the whole disc to re-check".into()));
            }
            for t in out.log.tracks.iter_mut().filter(|t| changed.contains(&t.track)) {
                t.ctdb = None;
                t.ctdb_crc = None;
            }
            for t in out.tracks.iter_mut().filter(|t| changed.contains(&t.track)) {
                t.ctdb = None;
                t.ctdb_crc = None;
            }
        } else if fresh.ctdb_crc.is_some() {
            out.ctdb_crc = fresh.ctdb_crc;
            out.log.summary.ctdb = fresh.log.summary.ctdb.clone();
            out.log.summary.ctdb_disc_crc = fresh.ctdb_crc;
        }
        for t in out.tracks.iter_mut() {
            if let Some(lt) = out.log.tracks.iter().find(|l| l.track == t.track) {
                t.verdict = verdict_of(lt);
            }
        }
        resummarize(&mut out.log);
        out.log.rerips.push(RerunRecord {
            date_utc: utc_now_string(),
            tracks: targets.clone(),
            read_mode: read_mode_label(&ropts.read),
            error_recovery: format!("{:?} + {} batches ({} x 16 reads)", ropts.read.error_recovery, ropts.read.extra_retry_batches, ropts.read.retry_batches()),
            changed: changed.clone(),
        });
        out.log.date_utc = utc_now_string();
        // ReplayGain: track gains of the re-ripped files are fresh; the album
        // gain is re-measured from all files.
        for (k, g) in &fresh.track_gains {
            out.track_gains.insert(*k, *g);
        }
        if opts.replaygain && !opts.test_only {
            let meters: Vec<GainMeter> = out.audio_paths().iter().filter_map(|p| replaygain::measure_file(p).ok()).collect();
            if meters.len() == out.audio_paths().len() {
                out.album_gain = replaygain::album_gain(meters.iter());
            }
        }
        let (all_jobs, _) = self.plan_jobs(
            &audio.iter().copied().filter(|n| out.files.iter().any(|f| f.track == *n) || opts.cue_style == CueStyle::SingleFile).collect::<Vec<_>>(),
            meta,
            opts,
            ext,
            htoa_ripped,
        )?;
        out.extra_files.retain(|(k, _)| *k == ExtraKind::Cue || *k == ExtraKind::Cover);
        out.meta = Some(meta.clone());
        out.options = Some(RipOptions { cover: None, ..opts.clone() });
        for t in &fresh.tracks {
            events(RipEvent::TrackResult(self.track_result(&out, t.track)));
        }
        self.finalize(&mut out, &all_jobs, meta, opts, encoder, events)?;
        events(RipEvent::Finished);
        Ok(out)
    }

    /// [`RipSession::rerip`] with the metadata and options stored in the
    /// state file of the first rip ([`RipOutcome::load_state`]).
    pub fn rerip_from_state(
        &mut self,
        previous: &RipOutcome,
        tracks: Option<&[u8]>,
        read: Option<ReadOptions>,
        encoder: &dyn EncoderFactory,
        events: &mut dyn FnMut(RipEvent),
        cancel: &CancelToken,
    ) -> Result<RipOutcome, RipError> {
        let meta = previous.meta.clone().ok_or_else(|| RipError::Other("state has no metadata".into()))?;
        let opts = previous.options.clone().ok_or_else(|| RipError::Other("state has no rip options".into()))?;
        if self.info.ids.musicbrainz != previous.log.ids.musicbrainz {
            return Err(RipError::Other("a different disc is in the drive".into()));
        }
        self.rerip(previous, tracks, read, &meta, &opts, encoder, events, cancel)
    }

    /// Run the read jobs (test and/or copy passes) with the rich events.
    #[allow(clippy::too_many_arguments)]
    fn run_jobs(
        &mut self,
        jobs: &[Job],
        selected: &[u8],
        meta: &AlbumMetadata,
        opts: &RipOptions,
        encoder: &dyn EncoderFactory,
        verification: &Verification,
        events: &mut dyn FnMut(RipEvent),
        cancel: &CancelToken,
    ) -> Result<Ripped, RipError> {
        let toc = self.info.toc.clone();
        let spsec = SAMPLES_PER_SECTOR as i64;
        let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
        let canonical = |n: u8| -> (i32, i32) {
            (toc.track(n).map(|t| t.start).unwrap_or(0), toc.track_end(n).unwrap_or(toc.leadout))
        };
        let passes: Vec<Pass> = match (opts.test_only, opts.test_and_copy) {
            (true, _) => vec![Pass::Test],
            (false, true) => vec![Pass::Test, Pass::Copy],
            (false, false) => vec![Pass::Copy],
        };
        let cache = CacheInfo::from_options(&opts.read, self.info.capabilities.buffer_kib);
        // Physical extents: the engine reads offset-shifted sectors.
        let off = opts.read.read_offset as i64;
        let raw = |a: i32, b: i32| -> (i32, i32) {
            (
                crate::util::floor_div(a as i64 * spsec + off, spsec) as i32,
                crate::util::ceil_div(b as i64 * spsec + off, spsec) as i32,
            )
        };
        let planned: Vec<PlannedJob> = jobs
            .iter()
            .map(|j| {
                let (a, b) = raw(j.read.0, j.read.1);
                PlannedJob { track: j.label, first_lba: a, end_lba: b, passes: passes.clone() }
            })
            .collect();
        let plan = RipPlan {
            total_sectors: planned.iter().map(|j| (j.end_lba - j.first_lba).max(0) as u64 * passes.len() as u64).sum(),
            jobs: planned,
            leadout: toc.audio_leadout(),
            read_mode: opts.read.mode,
            cache,
        };
        let total = plan.total_sectors;
        events(RipEvent::Plan(plan));
        for j in jobs {
            events(RipEvent::TrackState { track: j.label, state: TrackState::Queued });
        }
        let mut ctx = RunCtx { tracker: SpeedTracker::new(total), cache };

        let first_start = canonical(audio[0]).0 as i64;
        let audio_leadout = toc.audio_leadout() as i64;
        let all_tracks = selected.len() == audio.len();
        let ctdb_track_starts: Vec<u64> =
            audio.iter().map(|&n| ((canonical(n).0 as i64 - first_start) * spsec) as u64).collect();
        let mut ctdb_tap = (all_tracks && !opts.test_only).then(|| {
            (
                Tap::new(first_start * spsec, audio_leadout * spsec),
                CtdbDiscCrc::with_tracks(((audio_leadout - first_start) * spsec) as u64, &ctdb_track_starts),
            )
        });
        let _ = verification;

        let mut files: Vec<FileOutcome> = Vec::new();
        let mut track_sums: BTreeMap<u8, TrackChecksums> = BTreeMap::new();
        let mut gains: BTreeMap<u8, GainMeter> = BTreeMap::new();
        for job in jobs {
            let test = if opts.test_and_copy || opts.test_only {
                Some(self.run_pass(opts, job, Pass::Test, meta, None, &mut None, &mut ctx, events, cancel)?)
            } else {
                None
            };
            let mut copy = if opts.test_only {
                None
            } else {
                Some(self.run_pass(opts, job, Pass::Copy, meta, Some(encoder), &mut ctdb_tap, &mut ctx, events, cancel)?)
            };
            events(RipEvent::TrackState { track: job.label, state: TrackState::Verifying });
            let src = copy.as_ref().or(test.as_ref()).expect("at least one pass runs");
            for (n, s) in &src.track_sums {
                track_sums.insert(*n, s.clone());
            }
            let mut report = src.report.clone();
            if let (Some(t), Some(_)) = (&test, &copy) {
                for s in &t.report.suspicious {
                    if !report.suspicious.contains(s) {
                        report.suspicious.push(s.clone());
                    }
                }
            }
            let copy_crc = copy.as_ref().and_then(|c| c.file_sums.as_ref().map(|s| s.crc32));
            let test_crc = test.as_ref().and_then(|c| c.file_sums.as_ref().map(|s| s.crc32));
            let gain = copy.as_ref().and_then(|c| c.gain.as_ref().map(|g| g.result()));
            let unreadable = report.suspicious.iter().any(|s| s.unreadable);
            let crc_match = test_crc.zip(copy_crc).map(|(a, b)| a == b);
            let verdict = if unreadable {
                TrackVerdict::Unreadable
            } else if !report.suspicious.is_empty() || crc_match == Some(false) {
                TrackVerdict::Suspicious
            } else {
                TrackVerdict::Ok
            };
            events(RipEvent::TrackResult(TrackResult {
                track: job.label,
                copy_crc,
                test_crc,
                crc_match,
                accuraterip: None,
                ctdb: None,
                verdict,
                gain_db: gain.map(|g| g.gain_db),
                peak: gain.map(|g| g.peak),
                suspicious_ranges: report.suspicious.len(),
            }));
            let path = copy.as_ref().and_then(|c| c.path.clone());
            let copy_sums = copy.as_ref().and_then(|c| c.file_sums.clone());
            if let Some(g) = copy.as_mut().and_then(|c| c.gain.take()) {
                gains.insert(job.label, g);
            }
            files.push(FileOutcome {
                track: job.label,
                path,
                copy: copy_sums,
                test: test.as_ref().and_then(|t| t.file_sums.clone()),
                report,
            });
        }
        Ok(Ripped { files, track_sums, gains, ctdb_tap })
    }
}

/// Raw results of [`RipSession::run_jobs`].
struct Ripped {
    files: Vec<FileOutcome>,
    track_sums: BTreeMap<u8, TrackChecksums>,
    gains: BTreeMap<u8, GainMeter>,
    ctdb_tap: Option<(Tap, CtdbDiscCrc)>,
}

impl<D: CdDrive> RipSession<D> {
    /// Verification, per-track outcomes and the (unsealed) log.
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        &self,
        ripped: Ripped,
        jobs: &[Job],
        album_base: &Path,
        meta: &AlbumMetadata,
        opts: &RipOptions,
        encoder: &dyn EncoderFactory,
        verification: Verification,
        htoa_ripped: bool,
        events: &mut dyn FnMut(RipEvent),
    ) -> Result<RipOutcome, RipError> {
        let toc = &self.info.toc;
        let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
        let Ripped { files, track_sums, gains, ctdb_tap } = ripped;
        let selected: Vec<u8> = audio.iter().copied().filter(|n| track_sums.contains_key(n)).collect();

        // AccurateRip.
        let ar_chunks: Option<&[accuraterip::ArChunk]> = match &verification.accuraterip {
            Some(ArLookup::Found(c)) => Some(c),
            Some(ArLookup::NotInDatabase) => Some(&[]),
            _ => None,
        };
        // CTDB.
        let ctdb_ok = ctdb_tap.as_ref().filter(|(t, c)| c.complete() && !t.gap).map(|(_, c)| c);
        let ctdb_crc = ctdb_ok.map(|c| c.finish());
        let ctdb_track_crcs = ctdb_ok.map(|c| c.track_crcs()).unwrap_or_default();
        let toc_str = ctdb::toc_string(toc);
        let ctdb_tracks: Vec<CtdbTrackStatus> = match &verification.ctdb {
            Some(CtdbLookup::Found(r)) => ctdb::verify_tracks(r, &ctdb_track_crcs, Some(&toc_str)),
            _ => Vec::new(),
        };
        let mut track_outcomes: Vec<TrackOutcome> = selected
            .iter()
            .filter_map(|&n| {
                let sums = track_sums.get(&n)?.clone();
                let idx = audio.iter().position(|&a| a == n)?;
                let ar = ar_chunks.map(|c| accuraterip::verify_track(c, idx, &sums));
                Some(TrackOutcome {
                    track: n,
                    sums,
                    accuraterip: ar,
                    ctdb_crc: ctdb_track_crcs.get(idx).copied(),
                    ctdb: ctdb_tracks.get(idx).copied(),
                    verdict: TrackVerdict::Ok,
                })
            })
            .collect();
        let ctdb_status = match (&verification.ctdb, ctdb_crc) {
            (Some(CtdbLookup::Found(r)), Some(c)) => Some(ctdb::verify_disc(r, c, Some(&toc_str))),
            (Some(CtdbLookup::Found(_)), None) => Some(CtdbStatus::NotChecked("disc not fully ripped".into())),
            (Some(CtdbLookup::NotInDatabase), _) => Some(CtdbStatus::NotPresent),
            (Some(CtdbLookup::Failed(e)), _) => Some(CtdbStatus::NotChecked(e.clone())),
            (None, _) => None,
        };

        let out_dir = &opts.output_dir;
        let album_path_base = out_dir.join(album_base);
        let cue_dir = album_path_base.parent().map(Path::to_path_buf).unwrap_or_else(|| out_dir.clone());
        let cue_path = (opts.write_cue && !opts.test_only).then(|| with_ext(&album_path_base, "cue"));
        let track_gains: BTreeMap<u8, Gain> = gains
            .iter()
            .map(|(k, g)| {
                let r = g.result();
                (*k, Gain { loudness_lufs: round_to(r.loudness_lufs, 2), gain_db: round_to(r.gain_db, 2), peak: round_to(r.peak, 6) })
            })
            .collect();
        let album_gain = replaygain::album_gain(gains.values())
            .map(|r| Gain { loudness_lufs: round_to(r.loudness_lufs, 2), gain_db: round_to(r.gain_db, 2), peak: round_to(r.peak, 6) });
        let deemphasized = jobs.iter().any(|j| self.deemph_for(j, opts).is_some()) && !opts.test_only;
        let log = self.build_log(&LogInputs {
            meta,
            opts,
            verification: &verification,
            encoder_desc: encoder.description(),
            jobs,
            files: &files,
            tracks: &track_outcomes,
            ctdb_crc,
            ctdb_status,
            cue_path: cue_path.as_deref(),
            gains: &track_gains,
            album_gain,
            deemphasized,
            htoa_ripped,
        });
        for t in track_outcomes.iter_mut() {
            if let Some(lt) = log.tracks.iter().find(|l| l.track == t.track) {
                t.verdict = verdict_of(lt);
            }
        }
        let outcome = RipOutcome {
            files,
            tracks: track_outcomes,
            ctdb_crc,
            cue: None,
            cue_path: None,
            log,
            log_text: String::new(),
            log_path: None,
            quality: QualityScore::default(),
            track_gains,
            album_gain,
            extra_files: Vec::new(),
            album_dir: cue_dir,
            verification,
            meta: Some(meta.clone()),
            options: Some(RipOptions { cover: None, ..opts.clone() }),
        };
        // Per-track results with the database verdicts.
        let labels: Vec<u8> = outcome.files.iter().map(|f| f.track).filter(|&l| l == 0).chain(outcome.tracks.iter().map(|t| t.track)).collect();
        for l in labels {
            if l == 0 && outcome.log.image.is_some() {
                continue;
            }
            let r = self.track_result(&outcome, l);
            events(RipEvent::TrackResult(r.clone()));
            events(RipEvent::TrackState { track: l, state: TrackState::Done(r.verdict) });
        }
        if let Some(img) = &outcome.log.image {
            events(RipEvent::TrackState { track: 0, state: TrackState::Done(verdict_of(img)) });
        }
        Ok(outcome)
    }

    fn track_result(&self, o: &RipOutcome, label: u8) -> TrackResult {
        let lt = o.log.tracks.iter().find(|t| t.track == label);
        let to = o.tracks.iter().find(|t| t.track == label);
        let g = o.track_gains.get(&label);
        TrackResult {
            track: label,
            copy_crc: lt.and_then(|t| t.crcs.copy),
            test_crc: lt.and_then(|t| t.crcs.test),
            crc_match: lt.and_then(|t| t.crcs.matches()),
            accuraterip: to.and_then(|t| t.accuraterip.clone()),
            ctdb: to.and_then(|t| t.ctdb),
            verdict: lt.map(verdict_of).unwrap_or(TrackVerdict::Ok),
            gain_db: g.map(|g| g.gain_db),
            peak: g.map(|g| g.peak),
            suspicious_ranges: lt.map(|t| t.suspicious.len()).unwrap_or(0),
        }
    }

    fn write_cue(
        &self,
        outcome: &mut RipOutcome,
        album_base: &Path,
        meta: &AlbumMetadata,
        opts: &RipOptions,
        ext: &str,
        events: &mut dyn FnMut(RipEvent),
    ) -> Result<(), RipError> {
        if !opts.write_cue || opts.test_only {
            return Ok(());
        }
        let toc = &self.info.toc;
        let audio: Vec<u8> = toc.audio_tracks().map(|t| t.number).collect();
        let out_dir = &opts.output_dir;
        let cue_dir = outcome.album_dir.clone();
        let album_path_base = out_dir.join(album_base);
        let rel = |p: &Path| -> String { p.strip_prefix(&cue_dir).unwrap_or(p).to_string_lossy().replace('/', "\\") };
        let mut text = CueText {
            title: Some(meta.title.clone()),
            performer: Some(meta.artist.clone()),
            genre: meta.genre.clone(),
            date: meta.date.clone(),
            disc_id: Some(format!("{:08X}", self.info.ids.freedb)),
            comment: Some(ENGINE_VERSION.to_string()),
            tracks: BTreeMap::new(),
        };
        for &n in &audio {
            let tm = meta.tracks.get(&n);
            text.tracks.insert(
                n,
                CueTrackText {
                    title: Some(meta.track_title(n)),
                    performer: Some(tm.and_then(|t| t.artist.clone()).unwrap_or_else(|| meta.artist.clone())),
                    songwriter: tm.and_then(|t| t.composer.clone()),
                },
            );
        }
        let spec = match opts.cue_style {
            CueStyle::SingleFile => CueFiles::Single(rel(&out_dir.join(with_ext(album_base, ext)))),
            CueStyle::MultiFile(_) => CueFiles::PerTrack {
                names: audio.iter().map(|&n| (n, rel(&out_dir.join(self.track_rel(n, meta, opts, ext))))).collect(),
                htoa: outcome.files.iter().find(|f| f.track == 0).and_then(|f| f.path.as_deref()).map(rel),
            },
        };
        // De-emphasised files no longer carry pre-emphasis: drop FLAGS PRE.
        let (mut toc2, mut layout2) = (toc.clone(), self.info.layout.clone());
        if outcome.log.output.deemphasized {
            for t in toc2.tracks.iter_mut() {
                t.pre_emphasis = false;
            }
            for t in layout2.tracks.iter_mut() {
                t.pre_emphasis = false;
            }
        }
        let s = cue::render(&toc2, &layout2, &text, opts.cue_style, &spec);
        let p = with_ext(&album_path_base, "cue");
        std::fs::create_dir_all(&cue_dir)?;
        std::fs::write(&p, s.as_bytes())?;
        events(RipEvent::FileWritten(p.clone()));
        events(RipEvent::ExtraFile { kind: ExtraKind::Cue, path: p.clone() });
        outcome.extra_files.push((ExtraKind::Cue, p.clone()));
        outcome.cue = Some(s);
        outcome.cue_path = Some(p);
        Ok(())
    }

    /// Album ReplayGain tags, quality score, log, `.nfo`, manifests, cover
    /// and state file.
    fn finalize(
        &self,
        outcome: &mut RipOutcome,
        jobs: &[Job],
        meta: &AlbumMetadata,
        opts: &RipOptions,
        encoder: &dyn EncoderFactory,
        events: &mut dyn FnMut(RipEvent),
    ) -> Result<(), RipError> {
        let ext = encoder.extension();
        // Album gain needs every file: rewrite the FLAC tags once it is known.
        if opts.replaygain && !opts.test_only {
            outcome.log.output.replaygain = !outcome.track_gains.is_empty();
            outcome.log.output.album_gain_db = outcome.album_gain.map(|g| g.gain_db);
            outcome.log.output.album_peak = outcome.album_gain.map(|g| g.peak);
        }
        // Final FLAC tags: album ReplayGain and the embedded front cover
        // (before the manifests are hashed).
        let cover = opts.cover.as_ref().filter(|_| opts.embed_cover);
        let album = outcome.album_gain.filter(|_| opts.replaygain);
        if ext == "flac" && !opts.test_only && (album.is_some() || cover.is_some()) {
            let mut not_embedded = 0;
            for f in &outcome.files {
                let (Some(path), Some(job)) = (&f.path, jobs.iter().find(|j| j.label == f.track)) else { continue };
                let mut tags = self.tags_for(f.track, job.is_image(), meta, self.deemph_for(job, opts).is_some());
                if opts.replaygain {
                    tags.extra.extend(replaygain::tag_fields(outcome.track_gains.get(&f.track), album.as_ref()));
                }
                let embedded =
                    crate::encode::rewrite_flac_tags_with_cover(path, &tags, cover.map(|c| (c.data.as_slice(), c.mime.as_str())))?;
                if cover.is_some() && !embedded {
                    not_embedded += 1;
                }
            }
            if not_embedded > 0 {
                events(RipEvent::Note(format!("cover image could not be embedded in {not_embedded} file(s) (unreadable image)")));
            }
        }
        outcome.log.output.copies = opts.copies_note.clone();
        let q = quality::score(&outcome.log);
        outcome.log.quality = Some(q.clone());
        outcome.quality = q.clone();
        events(RipEvent::Quality(q));
        outcome.log_text = outcome.log.render_sealed();

        let out_dir = &opts.output_dir;
        let album_base = opts.album_path.clone().unwrap_or_else(|| render_template(&opts.album_template, meta, None));
        let base = out_dir.join(&album_base);
        let cue_dir = outcome.album_dir.clone();
        let emit = |outcome: &mut RipOutcome, kind: ExtraKind, p: PathBuf, events: &mut dyn FnMut(RipEvent)| {
            events(RipEvent::FileWritten(p.clone()));
            events(RipEvent::ExtraFile { kind, path: p.clone() });
            outcome.extra_files.retain(|(k, x)| !(*k == kind && *x == p));
            outcome.extra_files.push((kind, p));
        };
        if opts.write_log {
            let p = with_ext(&base, "log");
            std::fs::create_dir_all(&cue_dir)?;
            std::fs::write(&p, outcome.log_text.as_bytes())?;
            outcome.log_path = Some(p.clone());
            emit(outcome, ExtraKind::Log, p, events);
        }
        if opts.test_only {
            return Ok(());
        }
        let x = &opts.extras;
        if x.cover {
            if let Some(c) = &opts.cover {
                let p = cue_dir.join(format!("{}.{}", x.cover_name, extras::image_extension(&c.mime)));
                if !p.exists() {
                    std::fs::create_dir_all(&cue_dir)?;
                    std::fs::write(&p, &c.data)?;
                }
                emit(outcome, ExtraKind::Cover, p, events);
            }
        }
        let audio_files: Vec<PathBuf> = outcome.audio_paths();
        let mut hashes = Vec::new();
        if x.sfv || x.md5 || x.sha256 || x.nfo {
            for p in &audio_files {
                hashes.push((p.clone(), extras::hash_file(p)?));
            }
        }
        if x.nfo {
            let data = self.nfo_data(outcome, meta, encoder, hashes.iter().map(|h| h.1.size).sum());
            let template = x.nfo_template.as_deref().unwrap_or(extras::DEFAULT_NFO_TEMPLATE);
            let text = extras::render_nfo(template, &data);
            let p = with_ext(&base, "nfo");
            std::fs::write(&p, extras::to_cp437(&text))?;
            emit(outcome, ExtraKind::Nfo, p, events);
        }
        if x.sfv {
            let p = with_ext(&base, "sfv");
            std::fs::write(&p, extras::render_sfv(&cue_dir, &hashes))?;
            emit(outcome, ExtraKind::Sfv, p, events);
        }
        if x.md5 {
            let p = with_ext(&base, "md5");
            std::fs::write(&p, extras::render_manifest(&cue_dir, &hashes, false))?;
            emit(outcome, ExtraKind::Md5, p, events);
        }
        if x.sha256 {
            let p = with_ext(&base, "sha256");
            std::fs::write(&p, extras::render_manifest(&cue_dir, &hashes, true))?;
            emit(outcome, ExtraKind::Sha256, p, events);
        }
        if x.state_json {
            let p = with_ext(&base, "lime-rip.json");
            outcome.extra_files.retain(|(k, _)| *k != ExtraKind::State);
            outcome.extra_files.push((ExtraKind::State, p.clone()));
            outcome.save_state(&p)?;
            events(RipEvent::FileWritten(p.clone()));
            events(RipEvent::ExtraFile { kind: ExtraKind::State, path: p });
        }
        Ok(())
    }

    /// Placeholder values for the `.nfo`.
    fn nfo_data(&self, o: &RipOutcome, meta: &AlbumMetadata, encoder: &dyn EncoderFactory, total_bytes: u64) -> NfoData {
        let log = &o.log;
        let toc = &self.info.toc;
        let mut d = NfoData::default();
        d.set("artist", meta.artist.clone());
        d.set("album", meta.title.clone());
        d.set("date", meta.date.clone().unwrap_or_default());
        d.set("year", meta.date.as_deref().map(|x| x.chars().take(4).collect::<String>()).unwrap_or_default());
        d.set("genre", meta.genre.clone().unwrap_or_default());
        d.set("label", meta.label.clone().unwrap_or_default());
        d.set("catalog", meta.catalog_number.clone().unwrap_or_default());
        d.set("barcode", meta.barcode.clone().or_else(|| self.info.layout.mcn.clone()).unwrap_or_default());
        d.set(
            "disc",
            match (meta.disc_number, meta.disc_total) {
                (Some(n), Some(t)) => format!("{n} of {t}"),
                (Some(n), None) => n.to_string(),
                _ => String::new(),
            },
        );
        d.set("musicbrainz", meta.musicbrainz_release_id.clone().unwrap_or_default());
        d.set("source", log.metadata_source.clone().unwrap_or_default());
        d.set("engine", ENGINE_VERSION);
        d.set("drive", format!("{} (rev {})", log.drive, log.drive_revision));
        d.set("offset", format!("{:+} samples{}", log.settings.read_offset, if log.settings.overread_leadin_leadout { ", overread lead-in/out" } else { "" }));
        d.set(
            "readmode",
            format!(
                "{}{}{}",
                log.settings.read_mode,
                if log.settings.defeat_cache { ", cache defeated" } else { "" },
                if log.settings.test_and_copy { ", test & copy" } else { "" }
            ),
        );
        let m = &log.summary;
        let ar_total = m.ar_accurate + m.ar_not_accurate + m.ar_not_present + m.ar_not_fully_ripped;
        let min_conf = o.tracks.iter().filter_map(|t| t.accuraterip.as_ref()).filter(|a| a.status == ArStatus::Accurate).map(|a| a.confidence).min();
        d.set(
            "accuraterip",
            if ar_total == 0 {
                "not checked".to_string()
            } else if m.ar_accurate == ar_total {
                format!("all {ar_total} tracks accurate (min confidence {})", min_conf.unwrap_or(0))
            } else if m.ar_not_present == ar_total {
                "disc not in database".to_string()
            } else {
                format!("{} of {ar_total} tracks accurate", m.ar_accurate)
            },
        );
        d.set(
            "ctdb",
            match &m.ctdb {
                Some(CtdbStatus::Verified { confidence, .. }) => format!("verified (confidence {confidence})"),
                Some(CtdbStatus::Differs { best_confidence }) => format!("differs (best confidence {best_confidence})"),
                Some(CtdbStatus::NotPresent) => "not in database".into(),
                Some(CtdbStatus::NotChecked(_)) | None => "not checked".into(),
            },
        );
        d.set("quality", o.quality.label());
        let reasons: Vec<String> =
            o.quality.reasons.iter().filter(|r| r.points != 0).map(|r| format!("                       {:>4}  {}", r.points, r.text)).collect();
        d.set("qualityreasons", reasons.join("\n"));
        let ext = encoder.extension().to_ascii_uppercase();
        d.set("format", format!("{ext}, 44.1 kHz / 16 bit / stereo{}", if log.image.is_some() { ", single image + cue" } else { "" }));
        d.set("encoder", encoder.description());
        d.set(
            "replaygain",
            match o.album_gain {
                Some(a) if log.output.replaygain => format!("album {:+.2} dB, peak {:.6}", a.gain_db, a.peak),
                _ => String::new(),
            },
        );
        let pe: Vec<String> = log.tracks.iter().filter(|t| t.pre_emphasis && t.track > 0).map(|t| format!("{:02}", t.track)).collect();
        d.set(
            "preemphasis",
            if pe.is_empty() {
                String::new()
            } else {
                format!("track{} {} ({})", if pe.len() == 1 { "" } else { "s" }, pe.join(", "), if log.output.deemphasized { "de-emphasised" } else { "kept, flagged" })
            },
        );
        d.set(
            "htoa",
            if log.htoa_sectors > 0 {
                format!("{} ({})", format_time(log.htoa_sectors as i64), if log.htoa_ripped { "ripped as track 00" } else { "not ripped" })
            } else {
                String::new()
            },
        );
        d.set("size", if total_bytes > 0 { format!("{} ({} files)", extras::human_size(total_bytes), o.files.iter().filter(|f| f.path.is_some()).count()) } else { String::new() });
        d.set("ripdate", format!("{} UTC", log.date_utc));
        d.set("discid", format!("MusicBrainz {} / AccurateRip {}", log.ids.musicbrainz, log.ids.accuraterip));
        d.set("notes", meta.notes.clone().map(|n| n.lines().map(|l| format!("   {l}")).collect::<Vec<_>>().join("\n")).unwrap_or_default());
        if log.htoa_ripped {
            if let Some(h) = self.info.htoa() {
                d.tracks.push(NfoTrack { number: 0, artist: None, title: "Hidden Track".into(), frames: h.sectors as i64, status: None });
            }
        }
        for t in toc.audio_tracks() {
            let n = t.number;
            let Some(lt) = log.tracks.iter().find(|x| x.track == n) else { continue };
            let artist = meta.tracks.get(&n).and_then(|x| x.artist.clone());
            let status = match verdict_of(lt) {
                TrackVerdict::Accurate => {
                    let ar = lt.accuraterip.as_ref().filter(|a| a.status == ArStatus::Accurate).map(|a| format!("AR {}", a.confidence));
                    let ct = match lt.ctdb {
                        Some(CtdbTrackStatus::Accurate { confidence }) => Some(format!("CTDB {confidence}")),
                        _ => None,
                    };
                    Some([ar, ct].into_iter().flatten().collect::<Vec<_>>().join(" + "))
                }
                TrackVerdict::Ok => None,
                TrackVerdict::NotAccurate => Some("not in AR/CTDB".into()),
                TrackVerdict::Suspicious => Some("SUSPICIOUS".into()),
                TrackVerdict::Unreadable => Some("UNREADABLE".into()),
            };
            d.tracks.push(NfoTrack {
                number: n,
                artist,
                title: meta.track_title(n),
                frames: toc.track_length(n).unwrap_or(0) as i64,
                status,
            });
        }
        d
    }

    fn build_log(&self, i: &LogInputs<'_>) -> RipLog {
        let info = &self.info;
        let toc = &info.toc;
        let spsec = SAMPLES_PER_SECTOR as i64;
        let opts = i.opts;
        let r = &opts.read;
        let settings = LogSettings {
            read_mode: read_mode_label(r),
            use_c2: r.use_c2 && r.mode == ReadMode::Secure,
            accurate_stream: opts.accurate_stream,
            defeat_cache: r.defeat_cache || r.mode == ReadMode::Paranoid,
            cache_overread_sectors: r.cache_overread_sectors,
            read_command: format!(
                "READ CD (BEh), CD-DA, user data{}",
                if r.use_c2 { " + C2 error pointers" } else { "" }
            ),
            read_offset: r.read_offset,
            overread_leadin_leadout: r.overread_leadin_leadout,
            fill_missing_with_silence: r.fill_missing_with_silence,
            delete_silent_blocks: false,
            null_samples_in_crc: true,
            gap_handling: if info.layout.gaps_detected {
                style_label(opts.cue_style)
            } else {
                format!("not detected, {}", style_label(opts.cue_style))
            },
            gap_detection: if info.layout.gaps_detected {
                "Q sub-channel via READ CD, bisection".into()
            } else {
                "none (TOC only)".into()
            },
            error_recovery: format!("{:?} ({} x 16 reads, 8 must match)", r.error_recovery, r.retry_batches()),
            speed_reduction: r.reduce_speed_on_errors,
            test_and_copy: opts.test_and_copy,
            test_only: opts.test_only,
        };
        let interface = if info.drive.path.starts_with("sim") {
            "simulated drive".to_string()
        } else {
            "Win32 SCSI pass-through (direct)".to_string()
        };
        let toc_rows = toc
            .tracks
            .iter()
            .map(|t| LogTocRow {
                track: t.number,
                start_sector: t.start,
                end_sector: toc.track_end(t.number).unwrap_or(toc.leadout) - 1,
                data: !t.audio,
            })
            .collect();
        let emph = |n: u8| {
            info.layout.track(n).is_some_and(|t| t.pre_emphasis) || toc.track(n).is_some_and(|t| t.pre_emphasis)
        };

        let ar_of = |n: u8| i.tracks.iter().find(|t| t.track == n);
        let file_entry = |f: &FileOutcome, job: &Job| -> LogTrack {
            let (a, b) = job.file.as_ref().map(|(a, b, _)| (*a, *b)).unwrap_or(job.read);
            let sums = f.copy.as_ref().or(f.test.as_ref());
            let crcs = LogCrcs {
                test: f.test.as_ref().map(|s| s.crc32),
                copy: f.copy.as_ref().map(|s| s.crc32),
                test_no_null: f.test.as_ref().map(|s| s.crc32_no_null),
                copy_no_null: f.copy.as_ref().map(|s| s.crc32_no_null),
            };
            let susp = suspicious_rel(&f.report, a as i64 * spsec, b as i64 * spsec);
            let t = ar_of(f.track);
            let g = i.gains.get(&f.track);
            LogTrack {
                track: f.track,
                file: f.path.as_ref().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                pregap_sectors: info.layout.track(f.track).map(|t| t.pregap_len()).unwrap_or(0),
                index_count: info.layout.track(f.track).map(|t| 1 + t.extra.len()).unwrap_or(1),
                isrc: info.layout.track(f.track).and_then(|t| t.isrc.clone()),
                peak_percent: sums.map(|s| s.peak_percent()).unwrap_or(0.0),
                speed: f.report.speed(),
                quality_percent: f.report.quality() * 100.0,
                status: status_text(opts.test_only, !susp.is_empty(), f.report.missing_samples > 0, &crcs),
                crcs,
                suspicious: susp,
                timing_problems: f.report.timing_problems.len(),
                missing_samples: f.report.missing_samples,
                silence_filled_samples: f.report.silence_filled_samples,
                accuraterip_v1: t.map(|t| t.sums.accuraterip_v1).unwrap_or(0),
                accuraterip_v2: t.map(|t| t.sums.accuraterip_v2).unwrap_or(0),
                accuraterip_offset_crc: t.and_then(|t| t.sums.accuraterip_offset_crc),
                accuraterip: t.and_then(|t| t.accuraterip.clone()),
                ctdb_crc: t.and_then(|t| t.ctdb_crc),
                ctdb: t.and_then(|t| t.ctdb),
                pre_emphasis: if f.track == 0 { info.layout.tracks.first().is_some_and(|t| emph(t.track)) && !job.is_image() } else { emph(f.track) },
                replaygain_gain_db: g.map(|g| g.gain_db),
                replaygain_peak: g.map(|g| g.peak),
            }
        };

        let mut log_tracks = Vec::new();
        let mut image = None;
        match opts.cue_style {
            CueStyle::SingleFile => {
                if let (Some(f), Some(job)) = (i.files.first(), i.jobs.first()) {
                    let mut img = file_entry(f, job);
                    img.accuraterip = None;
                    img.pre_emphasis = info.layout.any_pre_emphasis();
                    image = Some(img);
                    for t in i.tracks {
                        let (a, b) = (toc.track(t.track).map(|x| x.start).unwrap_or(0), toc.track_end(t.track).unwrap_or(0));
                        let susp = suspicious_rel(&f.report, a as i64 * spsec, b as i64 * spsec);
                        let crcs = LogCrcs { copy: Some(t.sums.crc32), copy_no_null: Some(t.sums.crc32_no_null), ..Default::default() };
                        log_tracks.push(LogTrack {
                            track: t.track,
                            pregap_sectors: info.layout.track(t.track).map(|x| x.pregap_len()).unwrap_or(0),
                            index_count: info.layout.track(t.track).map(|x| 1 + x.extra.len()).unwrap_or(1),
                            isrc: info.layout.track(t.track).and_then(|x| x.isrc.clone()),
                            peak_percent: t.sums.peak_percent(),
                            speed: f.report.speed(),
                            quality_percent: f.report.quality() * 100.0,
                            status: status_text(opts.test_only, !susp.is_empty(), !t.sums.complete(), &crcs),
                            crcs,
                            suspicious: susp,
                            accuraterip_v1: t.sums.accuraterip_v1,
                            accuraterip_v2: t.sums.accuraterip_v2,
                            accuraterip_offset_crc: t.sums.accuraterip_offset_crc,
                            accuraterip: t.accuraterip.clone(),
                            ctdb_crc: t.ctdb_crc,
                            ctdb: t.ctdb,
                            pre_emphasis: emph(t.track),
                            ..Default::default()
                        });
                    }
                }
            }
            CueStyle::MultiFile(_) => {
                for (f, job) in i.files.iter().zip(i.jobs) {
                    log_tracks.push(file_entry(f, job));
                }
            }
        }

        let mut summary = LogSummary { ctdb_disc_crc: i.ctdb_crc, ctdb: i.ctdb_status.clone(), ..Default::default() };
        summary.accuraterip_lookup = Some(match &i.verification.accuraterip {
            Some(ArLookup::Found(c)) => {
                let d = accuraterip::disc_summary(c);
                format!(
                    "found ({} pressing{}, max confidence {})",
                    d.pressings,
                    if d.pressings == 1 { "" } else { "s" },
                    d.max_confidence
                )
            }
            Some(ArLookup::NotInDatabase) => "disc not present in database".into(),
            Some(ArLookup::Failed(e)) => format!("not checked ({e})"),
            None => "not checked (offline)".into(),
        });
        if let Some(CtdbLookup::Found(r)) = &i.verification.ctdb {
            let toc_str = ctdb::toc_string(toc);
            let mine: Vec<_> = r.entries.iter().filter(|e| e.toc.as_deref().is_none_or(|t| t == toc_str)).collect();
            summary.ctdb_entries = Some(mine.len() as u32);
            summary.ctdb_total_confidence = Some(mine.iter().map(|e| e.confidence).sum());
        }
        for t in i.tracks {
            match t.ctdb {
                Some(CtdbTrackStatus::Accurate { .. }) => summary.ctdb_tracks_accurate += 1,
                Some(CtdbTrackStatus::Differs) => summary.ctdb_tracks_differ += 1,
                _ => {}
            }
        }
        for t in i.tracks {
            match t.accuraterip.as_ref().map(|r| r.status) {
                Some(ArStatus::Accurate) => summary.ar_accurate += 1,
                Some(ArStatus::NotAccurate) => summary.ar_not_accurate += 1,
                Some(ArStatus::NotPresent) => summary.ar_not_present += 1,
                Some(ArStatus::NotFullyRipped) => summary.ar_not_fully_ripped += 1,
                None => summary.ar_not_checked += 1,
            }
        }
        summary.errors = log_tracks.iter().chain(image.iter()).any(|t| {
            !t.suspicious.is_empty() || t.crcs.matches() == Some(false)
        });

        RipLog {
            engine: ENGINE_VERSION.to_string(),
            date_utc: utc_now_string(),
            album_artist: i.meta.artist.clone(),
            album_title: i.meta.title.clone(),
            metadata_source: opts.metadata_source.clone(),
            drive: info.drive.display_name(),
            drive_revision: info.drive.revision.trim().to_string(),
            interface,
            settings,
            output: LogOutput {
                format: i.encoder_desc.clone(),
                sample_format: "44.1 kHz, 16 bit, stereo".into(),
                tags: true,
                cue_sheet: i.cue_path.map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                deemphasized: i.deemphasized,
                replaygain: opts.replaygain && !i.gains.is_empty(),
                album_gain_db: i.album_gain.map(|g| g.gain_db),
                album_peak: i.album_gain.map(|g| g.peak),
                copies: opts.copies_note.clone(),
            },
            toc: toc_rows,
            ids: LogDiscIds {
                accuraterip: info.ids.accuraterip.display(),
                freedb: format!("{:08x}", info.ids.freedb),
                musicbrainz: info.ids.musicbrainz.clone(),
                ctdb_tocid: info.ids.ctdb_tocid.clone(),
                mcn: info.layout.mcn.clone(),
            },
            tracks: log_tracks,
            image,
            summary,
            quality: None,
            rerips: Vec::new(),
            htoa_sectors: info.layout.htoa_sectors(),
            htoa_ripped: i.htoa_ripped,
            drive_profile: opts.drive_profile.clone(),
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
