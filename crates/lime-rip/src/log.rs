//! Rip log (spec 04): a structured record (JSON via serde) plus our own
//! human-readable text rendering, followed by a SHA-256 checksum of the
//! canonical log body.
//!
//! The checksum is unkeyed: it detects accidental corruption only. Anyone can
//! edit a log and recompute it, so it is NOT a signature and proves nothing
//! about who produced the log (the line says so).

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::quality::QualityScore;
use crate::toc::{format_samples, format_time};
use crate::util::hex;
use crate::verify::accuraterip::{ArStatus, ArTrackResult};
use crate::verify::ctdb::{CtdbStatus, CtdbTrackStatus};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogSettings {
    pub read_mode: String,
    pub use_c2: bool,
    pub accurate_stream: Option<bool>,
    pub defeat_cache: bool,
    pub cache_overread_sectors: u32,
    pub read_command: String,
    pub read_offset: i32,
    pub overread_leadin_leadout: bool,
    pub fill_missing_with_silence: bool,
    pub delete_silent_blocks: bool,
    /// The primary CRC includes null samples (the no-null CRC is always logged too).
    pub null_samples_in_crc: bool,
    pub gap_handling: String,
    pub gap_detection: String,
    pub error_recovery: String,
    pub speed_reduction: bool,
    pub test_and_copy: bool,
    pub test_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogOutput {
    pub format: String,
    pub sample_format: String,
    pub tags: bool,
    pub cue_sheet: Option<String>,
    /// Pre-emphasised tracks were de-emphasised on encode.
    #[serde(default)]
    pub deemphasized: bool,
    /// ReplayGain was measured during the rip and written to the tags.
    #[serde(default)]
    pub replaygain: bool,
    #[serde(default)]
    pub album_gain_db: Option<f64>,
    #[serde(default)]
    pub album_peak: Option<f64>,
    /// Additional copies (e.g. "ALAC copies in …"), filled by the host.
    #[serde(default)]
    pub copies: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogTocRow {
    pub track: u8,
    pub start_sector: i32,
    pub end_sector: i32,
    pub data: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogDiscIds {
    pub accuraterip: String,
    pub freedb: String,
    pub musicbrainz: String,
    pub ctdb_tocid: String,
    pub mcn: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSuspicious {
    /// Samples relative to the start of the file/track.
    pub start: i64,
    pub end: i64,
    pub retry_batches: u32,
    pub unreadable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogCrcs {
    pub test: Option<u32>,
    pub copy: Option<u32>,
    pub test_no_null: Option<u32>,
    pub copy_no_null: Option<u32>,
}

impl LogCrcs {
    pub fn matches(&self) -> Option<bool> {
        Some(self.test? == self.copy?)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogTrack {
    pub track: u8,
    pub file: Option<String>,
    pub pregap_sectors: i32,
    pub index_count: usize,
    pub isrc: Option<String>,
    pub peak_percent: f64,
    pub speed: f64,
    pub quality_percent: f64,
    pub crcs: LogCrcs,
    pub suspicious: Vec<LogSuspicious>,
    pub timing_problems: usize,
    pub missing_samples: u64,
    pub silence_filled_samples: u64,
    pub accuraterip_v1: u32,
    pub accuraterip_v2: u32,
    pub accuraterip_offset_crc: Option<u32>,
    pub accuraterip: Option<ArTrackResult>,
    /// CTDB per-track CRC (whole-disc rips) and verdict.
    #[serde(default)]
    pub ctdb_crc: Option<u32>,
    #[serde(default)]
    pub ctdb: Option<CtdbTrackStatus>,
    pub status: String,
    /// Track is flagged pre-emphasised (TOC or Q sub-channel).
    #[serde(default)]
    pub pre_emphasis: bool,
    #[serde(default)]
    pub replaygain_gain_db: Option<f64>,
    #[serde(default)]
    pub replaygain_peak: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogSummary {
    pub ar_accurate: u32,
    pub ar_not_accurate: u32,
    pub ar_not_present: u32,
    pub ar_not_fully_ripped: u32,
    pub ar_not_checked: u32,
    pub ctdb_disc_crc: Option<u32>,
    pub ctdb: Option<CtdbStatus>,
    /// Disc-level AccurateRip lookup result ("found (2 pressings, …)",
    /// "disc not present in database", "not checked (…)").
    #[serde(default)]
    pub accuraterip_lookup: Option<String>,
    /// CTDB entries for our exact TOC and their summed confidence.
    #[serde(default)]
    pub ctdb_entries: Option<u32>,
    #[serde(default)]
    pub ctdb_total_confidence: Option<u32>,
    #[serde(default)]
    pub ctdb_tracks_accurate: u32,
    #[serde(default)]
    pub ctdb_tracks_differ: u32,
    pub errors: bool,
    pub cancelled: bool,
}

/// Structured rip log.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RipLog {
    pub engine: String,
    pub date_utc: String,
    pub album_artist: String,
    pub album_title: String,
    /// Where the metadata came from (MusicBrainz release, CD-Text, manual).
    #[serde(default)]
    pub metadata_source: Option<String>,
    pub drive: String,
    pub drive_revision: String,
    pub interface: String,
    pub settings: LogSettings,
    pub output: LogOutput,
    pub toc: Vec<LogTocRow>,
    pub ids: LogDiscIds,
    pub tracks: Vec<LogTrack>,
    /// Whole-image record in single-file mode.
    pub image: Option<LogTrack>,
    pub summary: LogSummary,
    /// Quality score (computed from this log, see [`crate::quality`]).
    #[serde(default)]
    pub quality: Option<QualityScore>,
    /// Re-rip runs merged into this log.
    #[serde(default)]
    pub rerips: Vec<RerunRecord>,
    /// Hidden track one audio length (sectors) and whether it was ripped.
    #[serde(default)]
    pub htoa_sectors: i32,
    #[serde(default)]
    pub htoa_ripped: bool,
    /// Drive profile line ("cache 2048 KiB, C2 yes, accurate stream yes").
    #[serde(default)]
    pub drive_profile: Option<String>,
}

/// One "re-rip failed tracks" run merged into a log.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RerunRecord {
    pub date_utc: String,
    pub tracks: Vec<u8>,
    pub read_mode: String,
    pub error_recovery: String,
    /// Tracks whose result changed (new copy CRC).
    pub changed: Vec<u8>,
}

fn yn(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn crc(v: Option<u32>) -> String {
    v.map(|c| format!("{c:08X}")).unwrap_or_else(|| "-".into())
}

impl RipLog {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn from_json(s: &str) -> Result<RipLog, crate::RipError> {
        serde_json::from_str(s).map_err(|e| crate::RipError::Parse(e.to_string()))
    }

    fn render_track(&self, out: &mut String, t: &LogTrack, label: &str) {
        let _ = writeln!(out, "{label}");
        if let Some(f) = &t.file {
            let _ = writeln!(out, "  File                     : {f}");
        }
        if t.pregap_sectors > 0 {
            let _ = writeln!(out, "  Pre-gap                  : {}", format_time(t.pregap_sectors as i64));
        }
        if let Some(i) = &t.isrc {
            let _ = writeln!(out, "  ISRC                     : {i}");
        }
        if t.pre_emphasis {
            let _ = writeln!(
                out,
                "  Pre-emphasis             : yes{}",
                if self.output.deemphasized { " (de-emphasised on encode)" } else { " (flagged in tags)" }
            );
        }
        let _ = writeln!(out, "  Peak level               : {:.1} %", t.peak_percent);
        if let (Some(g), Some(p)) = (t.replaygain_gain_db, t.replaygain_peak) {
            let _ = writeln!(out, "  ReplayGain               : {g:+.2} dB, peak {p:.6}");
        }
        let _ = writeln!(out, "  Extraction speed         : {:.1} x", t.speed);
        let _ = writeln!(out, "  Quality                  : {:.1} %", t.quality_percent);
        if t.crcs.test.is_some() {
            let _ = writeln!(out, "  Test CRC                 : {}", crc(t.crcs.test));
        }
        let _ = writeln!(out, "  Copy CRC                 : {}", crc(t.crcs.copy));
        if t.crcs.test_no_null.is_some() {
            let _ = writeln!(out, "  Test CRC (no null words) : {}", crc(t.crcs.test_no_null));
        }
        let _ = writeln!(out, "  Copy CRC (no null words) : {}", crc(t.crcs.copy_no_null));
        if let Some(m) = t.crcs.matches() {
            let _ = writeln!(out, "  Test/copy CRCs           : {}", if m { "identical" } else { "DIFFERENT" });
        }
        let _ = writeln!(out, "  AccurateRip v1 / v2      : {:08X} / {:08X}", t.accuraterip_v1, t.accuraterip_v2);
        if let Some(o) = t.accuraterip_offset_crc {
            let _ = writeln!(out, "  AccurateRip sector-450   : {o:08X}");
        }
        match &t.accuraterip {
            Some(r) => {
                let line = match r.status {
                    ArStatus::Accurate => {
                        let mut parts = Vec::new();
                        if r.matched_v1 {
                            parts.push(format!("v1 {}", r.v1_confidence));
                        }
                        if r.matched_v2 {
                            parts.push(format!("v2 {}", r.v2_confidence));
                        }
                        let of = if r.total_db_confidence > r.confidence {
                            format!(", {} submissions in total", r.total_db_confidence)
                        } else {
                            String::new()
                        };
                        format!("accurately ripped (confidence {}) [{}]{of}", r.confidence, parts.join(", "))
                    }
                    ArStatus::NotAccurate => format!(
                        "NOT accurately ripped (best DB confidence {}, DB CRC {}, total {} submissions)",
                        r.best_db_confidence,
                        crc(r.best_db_crc),
                        r.total_db_confidence
                    ),
                    ArStatus::NotPresent => "not present in database".into(),
                    ArStatus::NotFullyRipped => "not fully ripped, cannot be verified".into(),
                };
                let _ = writeln!(out, "  AccurateRip              : {line}");
            }
            None => {
                let _ = writeln!(out, "  AccurateRip              : not checked");
            }
        }
        if let Some(c) = t.ctdb_crc {
            let _ = writeln!(out, "  CTDB track CRC           : {c:08X}");
        }
        if let Some(c) = &t.ctdb {
            let line = match c {
                CtdbTrackStatus::Accurate { confidence } => format!("accurate (confidence {confidence})"),
                CtdbTrackStatus::Differs => "DIFFERS from database".into(),
                CtdbTrackStatus::NotPresent => "not present".into(),
            };
            let _ = writeln!(out, "  CTDB                     : {line}");
        }
        for s in &t.suspicious {
            let _ = writeln!(
                out,
                "  Suspicious position      : {} - {}{} ({} re-read batch{})",
                format_samples(s.start),
                format_samples(s.end),
                if s.unreadable { " unreadable" } else { "" },
                s.retry_batches,
                if s.retry_batches == 1 { "" } else { "es" }
            );
        }
        if t.timing_problems > 0 {
            let _ = writeln!(out, "  Timing problems          : {}", t.timing_problems);
        }
        if t.missing_samples > 0 {
            let _ = writeln!(out, "  Missing samples          : {}", t.missing_samples);
        }
        if t.silence_filled_samples > 0 {
            let _ = writeln!(out, "  Silence-filled samples   : {}", t.silence_filled_samples);
        }
        let _ = writeln!(out, "  Status                   : {}", t.status);
        out.push('\n');
    }

    /// Human-readable text view (unsealed).
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        let s = &self.settings;
        let _ = writeln!(o, "Lime rip log, {}", self.engine);
        let _ = writeln!(o, "Date (UTC)                 : {}", self.date_utc);
        let _ = writeln!(o, "Album                      : {} / {}", self.album_artist, self.album_title);
        if let Some(src) = &self.metadata_source {
            let _ = writeln!(o, "Metadata source            : {src}");
        }
        let _ = writeln!(o, "Drive                      : {} (rev {})", self.drive, self.drive_revision);
        let _ = writeln!(o, "Interface                  : {}", self.interface);
        if let Some(p) = &self.drive_profile {
            let _ = writeln!(o, "Drive profile              : {p}");
        }
        o.push('\n');
        let _ = writeln!(o, "Read mode                  : {}", s.read_mode);
        let _ = writeln!(o, "C2 pointers                : {}", yn(s.use_c2));
        let _ = writeln!(
            o,
            "Accurate stream            : {}",
            s.accurate_stream.map(yn).unwrap_or("not tested")
        );
        let _ = writeln!(o, "Defeat audio cache         : {}", yn(s.defeat_cache));
        if s.cache_overread_sectors > 0 {
            let _ = writeln!(o, "Cache eviction overread    : {} sectors", s.cache_overread_sectors);
        }
        let _ = writeln!(o, "Read command               : {}", s.read_command);
        let _ = writeln!(o, "Read offset correction     : {}", s.read_offset);
        let _ = writeln!(o, "Overread lead-in/lead-out  : {}", yn(s.overread_leadin_leadout));
        let _ = writeln!(o, "Fill missing with silence  : {}", yn(s.fill_missing_with_silence));
        let _ = writeln!(o, "Delete silent blocks       : {}", yn(s.delete_silent_blocks));
        let _ = writeln!(o, "Null samples in CRC        : {}", yn(s.null_samples_in_crc));
        let _ = writeln!(o, "Gap handling               : {}", s.gap_handling);
        let _ = writeln!(o, "Gap detection              : {}", s.gap_detection);
        let _ = writeln!(o, "Error recovery             : {}", s.error_recovery);
        let _ = writeln!(o, "Speed reduction on errors  : {}", yn(s.speed_reduction));
        let _ = writeln!(o, "Test & copy                : {}", yn(s.test_and_copy));
        if s.test_only {
            let _ = writeln!(o, "*** TEST ONLY: no files written ***");
        }
        o.push('\n');
        let _ = writeln!(o, "Output format              : {}", self.output.format);
        let _ = writeln!(o, "Sample format              : {}", self.output.sample_format);
        let _ = writeln!(o, "Tags                       : {}", yn(self.output.tags));
        if let Some(c) = &self.output.cue_sheet {
            let _ = writeln!(o, "Cue sheet                  : {c}");
        }
        if self.output.replaygain {
            let album = match (self.output.album_gain_db, self.output.album_peak) {
                (Some(g), Some(p)) => format!(" (album {g:+.2} dB, peak {p:.6})"),
                _ => String::new(),
            };
            let _ = writeln!(o, "ReplayGain                 : track + album, -18 LUFS reference{album}");
        }
        if self.output.deemphasized {
            let _ = writeln!(o, "De-emphasis                : applied to pre-emphasised tracks (checksums are of the disc audio)");
        }
        for c in &self.output.copies {
            let _ = writeln!(o, "Copy                       : {c}");
        }
        o.push('\n');
        let _ = writeln!(o, "TOC");
        let _ = writeln!(o, "  Track |    Start |   Length | Start sector | End sector");
        for r in &self.toc {
            let _ = writeln!(
                o,
                "  {:>5} | {:>8} | {:>8} | {:>12} | {:>10}{}",
                r.track,
                format_time(r.start_sector as i64),
                format_time((r.end_sector - r.start_sector + 1) as i64),
                r.start_sector,
                r.end_sector,
                if r.data { "  (data)" } else { "" }
            );
        }
        o.push('\n');
        let _ = writeln!(o, "AccurateRip disc id        : {}", self.ids.accuraterip);
        let _ = writeln!(o, "freedb disc id             : {}", self.ids.freedb);
        let _ = writeln!(o, "MusicBrainz disc id        : {}", self.ids.musicbrainz);
        let _ = writeln!(o, "CTDB TOC id                : {}", self.ids.ctdb_tocid);
        if let Some(m) = &self.ids.mcn {
            let _ = writeln!(o, "Catalog (MCN)              : {m}");
        }
        if self.htoa_sectors > 0 {
            let _ = writeln!(
                o,
                "Hidden track one audio     : {} ({})",
                format_time(self.htoa_sectors as i64),
                if self.htoa_ripped { "ripped as track 00" } else { "not ripped" }
            );
        }
        o.push('\n');
        if let Some(img) = &self.image {
            self.render_track(&mut o, img, "Image");
        }
        for t in &self.tracks {
            self.render_track(&mut o, t, &format!("Track {:2}", t.track));
        }
        let m = &self.summary;
        let _ = writeln!(o, "AccurateRip summary");
        if let Some(l) = &m.accuraterip_lookup {
            let _ = writeln!(o, "  Database : {l}");
        }
        let _ = writeln!(
            o,
            "  accurate {} / not accurate {} / not present {} / not fully ripped {} / not checked {}",
            m.ar_accurate, m.ar_not_accurate, m.ar_not_present, m.ar_not_fully_ripped, m.ar_not_checked
        );
        let total = m.ar_accurate + m.ar_not_accurate + m.ar_not_present + m.ar_not_fully_ripped + m.ar_not_checked;
        let overall = if total > 0 && m.ar_accurate == total {
            "All tracks accurately ripped"
        } else if m.ar_accurate > 0 {
            "Some tracks could not be verified as accurate"
        } else if m.ar_not_accurate > 0 {
            "No tracks could be verified as accurate (possibly a different pressing)"
        } else if m.ar_not_present > 0 && m.ar_not_checked == 0 {
            "Disc not present in AccurateRip database"
        } else {
            "Not verified"
        };
        let _ = writeln!(o, "  {overall}");
        let _ = writeln!(o, "CTDB");
        let _ = writeln!(o, "  Disc CRC : {}", crc(m.ctdb_disc_crc));
        let ctdb = match &m.ctdb {
            Some(CtdbStatus::Verified { confidence, entries }) => {
                format!("verified (confidence {confidence}, {entries} entr{})", if *entries == 1 { "y" } else { "ies" })
            }
            Some(CtdbStatus::Differs { best_confidence }) => format!("differs (best confidence {best_confidence})"),
            Some(CtdbStatus::NotPresent) => "not present".into(),
            Some(CtdbStatus::NotChecked(why)) => format!("not checked ({why})"),
            None => "not checked".into(),
        };
        let _ = writeln!(o, "  Result   : {ctdb}");
        if let (Some(n), Some(c)) = (m.ctdb_entries, m.ctdb_total_confidence) {
            let _ = writeln!(o, "  Database : {n} entr{} for this TOC, total confidence {c}", if n == 1 { "y" } else { "ies" });
        }
        if m.ctdb_tracks_accurate + m.ctdb_tracks_differ > 0 {
            let _ = writeln!(
                o,
                "  Tracks   : {} accurate / {} differ",
                m.ctdb_tracks_accurate, m.ctdb_tracks_differ
            );
        }
        o.push('\n');
        for rr in &self.rerips {
            let list = |v: &[u8]| v.iter().map(|n| format!("{n:02}")).collect::<Vec<_>>().join(", ");
            let _ = writeln!(
                o,
                "Re-rip {} : tracks {} ({}, {}); changed: {}",
                rr.date_utc,
                list(&rr.tracks),
                rr.read_mode,
                rr.error_recovery,
                if rr.changed.is_empty() { "none".into() } else { list(&rr.changed) }
            );
        }
        if !self.rerips.is_empty() {
            o.push('\n');
        }
        if let Some(q) = &self.quality {
            let _ = writeln!(o, "Rip quality score          : {}", q.label());
            for r in &q.reasons {
                if r.points != 0 {
                    let _ = writeln!(o, "  {:>4}  {}", r.points, r.text);
                } else {
                    let _ = writeln!(o, "        {}", r.text);
                }
            }
            o.push('\n');
        }
        if m.cancelled {
            let _ = writeln!(o, "Rip cancelled");
        } else if m.errors {
            let _ = writeln!(o, "There were errors");
        } else {
            let _ = writeln!(o, "No errors occurred");
        }
        let _ = writeln!(o, "End of log");
        o
    }

    /// Text view with the integrity checksum line appended.
    pub fn render_sealed(&self) -> String {
        seal(&self.render_text())
    }
}

const SEAL_PREFIX: &str = "==== Log checksum (integrity only, not a signature) SHA-256 ";
/// Prefix written by older versions (still verified).
const LEGACY_SEAL_PREFIX: &str = "==== Lime log seal SHA-256 ";
const SEAL_SUFFIX: &str = " ====";

/// Canonical body: LF line endings, trailing whitespace removed per line and
/// at the end.
fn canonical(body: &str) -> String {
    let lines: Vec<&str> = body.lines().map(|l| l.trim_end()).collect();
    lines.join("\n").trim_end().to_string()
}

/// SHA-256 (hex) of the canonical body.
pub fn log_hash(body: &str) -> String {
    hex(&Sha256::digest(canonical(body).as_bytes()))
}

/// Append the checksum line (integrity only, not a signature).
pub fn seal(body: &str) -> String {
    let c = canonical(body);
    format!("{c}\n\n{SEAL_PREFIX}{}{SEAL_SUFFIX}\n", log_hash(&c))
}

/// Check a log's checksum line: `None` if there is none, otherwise whether
/// it matches. An integrity check only: a match does not prove the log is
/// authentic, since anyone can recompute the checksum after editing.
pub fn verify_seal(text: &str) -> Option<bool> {
    let (idx, plen) = [SEAL_PREFIX, LEGACY_SEAL_PREFIX]
        .iter()
        .filter_map(|p| text.rfind(p).map(|i| (i, p.len())))
        .max_by_key(|&(i, _)| i)?;
    let rest = &text[idx + plen..];
    let hash = rest.split(SEAL_SUFFIX).next()?.trim();
    Some(log_hash(&text[..idx]) == hash)
}

/// Current UTC time as `YYYY-MM-DD HH:MM:SS`.
pub fn utc_now_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_unix_utc(secs)
}

/// Format seconds since the Unix epoch (civil-from-days algorithm).
pub fn format_unix_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", sod / 3600, sod / 60 % 60, sod % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_tamper() {
        let log = RipLog { engine: "x".into(), album_title: "A".into(), ..Default::default() };
        let text = log.render_sealed();
        assert_eq!(verify_seal(&text), Some(true));
        assert_eq!(verify_seal(&text.replace("\n", "\r\n")), Some(true), "line endings don't matter");
        let tampered = text.replace("Album", "Albun");
        assert_eq!(verify_seal(&tampered), Some(false));
        assert_eq!(verify_seal("no seal"), None);
    }

    /// Audit F13: the checksum is labelled as integrity-only, never as a
    /// seal/signature; logs written with the old label still verify.
    #[test]
    fn checksum_label_is_not_a_signature_claim() {
        let log = RipLog { engine: "x".into(), ..Default::default() };
        let text = log.render_sealed();
        assert!(text.contains("==== Log checksum (integrity only, not a signature) SHA-256 "));
        assert!(!text.to_lowercase().contains("seal"));
        let legacy = text.replace(SEAL_PREFIX, LEGACY_SEAL_PREFIX);
        assert_eq!(verify_seal(&legacy), Some(true));
        assert_eq!(verify_seal(&legacy.replace("End of log", "End of loq")), Some(false));
    }

    #[test]
    fn json_roundtrip() {
        let mut log = RipLog::default();
        log.tracks.push(LogTrack { track: 1, crcs: LogCrcs { copy: Some(5), ..Default::default() }, ..Default::default() });
        log.summary.ctdb = Some(CtdbStatus::Verified { confidence: 3, entries: 1 });
        let j = log.to_json();
        assert_eq!(RipLog::from_json(&j).unwrap(), log);
    }

    #[test]
    fn unix_time_format() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00");
        assert_eq!(format_unix_utc(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14 22:13:20");
    }
}
