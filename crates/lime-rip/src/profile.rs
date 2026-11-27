//! Drive capability detection and the per-drive-model database.
//!
//! [`probe_drive`] combines what the drive reports (INQUIRY, MODE SENSE
//! page 2Ah, GET CONFIGURATION) with short read tests on the inserted disc
//! (C2 pointers, accurate stream, audio cache and whether FUA defeats it,
//! lead-in / lead-out overread, sustained read speed) and derives a
//! recommended [`ReadOptions`]. Everything is read-only: only READ CD,
//! READ(10)/FUA with transfer length 0 and the reporting commands are used.
//!
//! [`DriveDb`] stores profiles and read-offset evidence per drive model
//! (`VENDOR - PRODUCT`) in a JSON file the host chooses. Offsets are only
//! "confirmed" once [`KEY_DISCS_FOR_CONFIRMATION`] different key discs
//! agree ([`crate::verify::accuraterip::combine_detections`]).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::drive::{CdDrive, DriveCapabilities, DriveError, DriveFeatures, DriveInfo};
use crate::engine::{CancelToken, ReadMode, ReadOptions};
use crate::log::utc_now_string;
use crate::toc::{Toc, BYTES_PER_SECTOR};
use crate::verify::accuraterip::{combine_detections, OffsetDetection};
use crate::RipError;

/// Which tests [`probe_drive`] runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeOptions {
    /// Timing trials for the cache test (0 = skip cache tests).
    pub cache_trials: u32,
    /// Reads of the same area for the accurate-stream test (0 = skip).
    pub accurate_stream_reads: u32,
    /// Try reading one sector before LBA 0 and at the lead-out.
    pub test_overread: bool,
    /// Probe C2 error pointers with a real read.
    pub test_c2: bool,
    /// Sectors read to measure the sustained read speed (0 = skip).
    pub speed_test_sectors: u32,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        ProbeOptions { cache_trials: 4, accurate_stream_reads: 4, test_overread: true, test_c2: true, speed_test_sectors: 750 }
    }
}

impl ProbeOptions {
    /// Reporting commands only (no media reads at all).
    pub fn report_only() -> Self {
        ProbeOptions { cache_trials: 0, accurate_stream_reads: 0, test_overread: false, test_c2: false, speed_test_sectors: 0 }
    }
}

/// Detected drive behaviour plus the recommended settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriveProfile {
    pub drive: DriveInfo,
    /// MODE SENSE page 2Ah.
    pub capabilities: DriveCapabilities,
    /// GET CONFIGURATION (None when the drive rejected it).
    pub features: Option<DriveFeatures>,
    /// A READ CD with C2 error bits returned data.
    pub c2_works: Option<bool>,
    /// Repeated reads of the same area were identical.
    pub accurate_stream: Option<bool>,
    /// Re-reads come from an audio cache.
    pub caches_audio: Option<bool>,
    /// A FUA READ(10) empties that cache.
    pub fua_defeats_cache: Option<bool>,
    pub overread_leadin: Option<bool>,
    pub overread_leadout: Option<bool>,
    /// Reported maximum read speed (×).
    pub max_read_speed_x: Option<f64>,
    /// Measured sustained burst read speed (×).
    pub measured_speed_x: Option<f64>,
    /// Recommended read settings (offset left at 0; see [`DriveDb`]).
    pub recommended: ReadOptions,
    /// Human-readable notes behind the recommendation.
    pub notes: Vec<String>,
    pub probed_utc: String,
}

fn yn(b: Option<bool>) -> &'static str {
    match b {
        Some(true) => "yes",
        Some(false) => "no",
        None => "?",
    }
}

impl DriveProfile {
    /// One line for logs / status bars.
    pub fn summary_line(&self) -> String {
        let mut s = format!(
            "cache {} (FUA defeat {}), C2 {}, accurate stream {}, overread in/out {}/{}",
            match (self.caches_audio, self.capabilities.buffer_kib) {
                (Some(true), Some(k)) => format!("{k} KiB, caches audio"),
                (Some(true), None) => "caches audio".to_string(),
                (Some(false), Some(k)) => format!("{k} KiB, no audio caching"),
                (Some(false), None) => "no audio caching".to_string(),
                (None, Some(k)) => format!("{k} KiB"),
                (None, None) => "?".to_string(),
            },
            yn(self.fua_defeats_cache),
            yn(self.c2_works.or(Some(self.capabilities.c2_pointers))),
            yn(self.accurate_stream.or(Some(self.capabilities.accurate_stream))),
            yn(self.overread_leadin),
            yn(self.overread_leadout),
        );
        if let Some(x) = self.max_read_speed_x {
            s.push_str(&format!(", max {x:.0}x"));
        }
        if let Some(x) = self.measured_speed_x {
            s.push_str(&format!(", measured {x:.1}x"));
        }
        s
    }

    /// Recommended mode as text ("Secure, cache defeated (FUA)").
    pub fn recommendation_text(&self) -> String {
        let r = &self.recommended;
        let mut s = format!("{:?}", r.mode);
        if r.use_c2 {
            s.push_str(" + C2");
        }
        if r.defeat_cache {
            s.push_str(", defeat cache (FUA)");
        }
        if r.cache_overread_sectors > 0 {
            s.push_str(&format!(", evict cache by reading {} sectors", r.cache_overread_sectors));
        }
        if r.overread_leadin_leadout {
            s.push_str(", overread lead-in/out");
        }
        s
    }
}

fn time_read<D: CdDrive + ?Sized>(drive: &mut D, lba: i32, n: u32) -> Result<Duration, RipError> {
    let t = Instant::now();
    drive.read_audio(lba, n, false)?;
    Ok(t.elapsed())
}

/// Probe the drive (with a disc inserted; `toc` from [`CdDrive::read_toc`]).
pub fn probe_drive<D: CdDrive + ?Sized>(
    drive: &mut D,
    toc: &Toc,
    opts: &ProbeOptions,
    cancel: &CancelToken,
) -> Result<DriveProfile, RipError> {
    let mut p = DriveProfile { drive: drive.info(), probed_utc: utc_now_string(), ..Default::default() };
    p.capabilities = drive.capabilities().unwrap_or_default();
    p.features = drive.features().ok();
    p.max_read_speed_x = p.capabilities.max_read_speed_x();
    let leadout = toc.audio_leadout();
    let first = toc.first_audio().map(|t| t.start).unwrap_or(0);
    let check = || if cancel.is_cancelled() { Err(RipError::Cancelled) } else { Ok(()) };
    let mid = first + (leadout - first) / 3;

    if opts.test_c2 {
        check()?;
        p.c2_works = Some(crate::engine::probe_c2(drive, mid));
    }
    if opts.accurate_stream_reads > 1 && leadout - mid > 20 {
        check()?;
        p.accurate_stream = Some(crate::engine::detect_accurate_stream(drive, mid, opts.accurate_stream_reads)?);
    }
    if opts.cache_trials > 0 {
        check()?;
        let det = crate::engine::detect_cache(drive, leadout, opts.cache_trials)?;
        p.caches_audio = Some(det.caches_audio && det.trials > 0 && det.fast_rereads > 0);
        if p.caches_audio == Some(true) {
            // Does FUA help? cached re-read vs. re-read after a flush.
            let mut helped = 0;
            let span = 25;
            for t in 0..opts.cache_trials as i32 {
                check()?;
                let a = first + ((t + 1) * 1013 * span) % ((leadout - first - span).max(span));
                let b = (a + (leadout - first) / 2).min(leadout - 2);
                drive.read_audio(a, span as u32, false)?;
                match drive.flush_cache(a) {
                    Ok(()) => {}
                    Err(DriveError::Unsupported(_)) => break,
                    Err(e) => return Err(e.into()),
                }
                let after_flush = time_read(drive, a, 1)?;
                let fresh = time_read(drive, b, 1)?;
                if after_flush * 2 >= fresh {
                    helped += 1;
                }
            }
            p.fua_defeats_cache = Some(helped * 2 > opts.cache_trials);
        }
    }
    if opts.test_overread {
        check()?;
        p.overread_leadin = Some(drive.read_audio(-1, 1, false).is_ok());
        p.overread_leadout = Some(drive.read_audio(toc.leadout, 1, false).is_ok());
    }
    if opts.speed_test_sectors > 0 {
        check()?;
        let n = (opts.speed_test_sectors as i32).min(leadout - first - 1).max(0);
        if n > 0 {
            let start = first + (leadout - first - n) / 2;
            let _ = drive.read_audio(start, 1, false); // spin up
            let t = Instant::now();
            let mut l = start;
            while l < start + n {
                let c = 25.min(start + n - l);
                drive.read_audio(l, c as u32, false)?;
                l += c;
            }
            let secs = t.elapsed().as_secs_f64();
            if secs > 0.0 {
                p.measured_speed_x = Some(n as f64 / 75.0 / secs);
            }
        }
    }
    recommend(&mut p);
    Ok(p)
}

/// Fill `recommended` and `notes` from the detected behaviour.
pub fn recommend(p: &mut DriveProfile) {
    let mut r = ReadOptions::default();
    let mut notes = Vec::new();
    r.mode = ReadMode::Secure;
    r.use_c2 = false;
    let c2 = p.c2_works.unwrap_or(p.capabilities.c2_pointers);
    if c2 {
        notes.push("C2 pointers work; double reads are still recommended (C2 can miss errors), enable C2 only for speed".into());
    } else {
        notes.push("no usable C2 pointers: secure mode compares two reads".into());
    }
    match (p.caches_audio, p.fua_defeats_cache) {
        (Some(false), _) => {
            r.defeat_cache = true;
            notes.push("no audio cache detected; FUA flushes kept as a precaution".into());
        }
        (Some(true), Some(false)) | (Some(true), None) => {
            r.defeat_cache = true;
            let kib = p.capabilities.buffer_kib.unwrap_or(2048).max(512);
            r.cache_overread_sectors = (kib as usize * 1024 / BYTES_PER_SECTOR) as u32 + 100;
            notes.push(format!(
                "drive caches audio and FUA does not reliably flush it: evicting by reading {} sectors elsewhere",
                r.cache_overread_sectors
            ));
        }
        (Some(true), Some(true)) => {
            r.defeat_cache = true;
            notes.push("drive caches audio; FUA flushes defeat the cache".into());
        }
        (None, _) => {
            r.defeat_cache = true;
            notes.push("cache behaviour not tested: defeating the cache".into());
        }
    }
    if p.accurate_stream == Some(false) {
        r.mode = ReadMode::Paranoid;
        notes.push("repeated reads differed (no accurate stream or a bad area): paranoid mode recommended".into());
    }
    r.overread_leadin_leadout = p.overread_leadin == Some(true) && p.overread_leadout == Some(true);
    if r.overread_leadin_leadout {
        notes.push("drive reads into lead-in and lead-out: overread enabled".into());
    } else if p.overread_leadin.is_some() {
        notes.push("drive cannot overread lead-in/lead-out: missing samples are filled with silence".into());
    }
    p.recommended = r;
    p.notes = notes;
}

// ------------------------------------------------------------- offsets ---

/// Key discs that must agree before an offset counts as confirmed.
pub const KEY_DISCS_FOR_CONFIRMATION: usize = 2;
/// Key discs for "strong" confidence.
pub const KEY_DISCS_STRONG: usize = 3;

/// One key-disc detection.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyDiscResult {
    /// AccurateRip disc id of the key disc.
    pub disc_id: String,
    pub detection: OffsetDetection,
    pub date_utc: String,
}

/// Confidence in a drive's read offset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffsetConfidence {
    Unknown,
    /// Only the AccurateRip drive table knows this model.
    DatabaseOnly,
    /// Set by the user.
    Manual,
    /// One key disc so far.
    Tentative,
    /// `discs` key discs agree (≥ [`KEY_DISCS_FOR_CONFIRMATION`]).
    Confirmed { discs: usize },
    /// Key discs disagree.
    Conflicting,
}

/// Evaluated offset state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetStatus {
    /// Offset to use (None = unknown).
    pub offset: Option<i32>,
    pub confidence: OffsetConfidence,
    /// Key discs agreeing / disagreeing with `offset`.
    pub agreeing: usize,
    pub disagreeing: usize,
    /// 0–100 for UI meters.
    pub percent: u8,
    pub text: String,
}

impl OffsetStatus {
    pub fn is_confirmed(&self) -> bool {
        matches!(self.confidence, OffsetConfidence::Confirmed { .. } | OffsetConfidence::Manual)
    }
}

/// Offset evidence for one drive model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OffsetRecord {
    pub key_discs: Vec<KeyDiscResult>,
    /// AccurateRip drive-table value, if looked up.
    pub database_offset: Option<i32>,
    /// User override (wins over everything).
    pub manual: Option<i32>,
}

impl OffsetRecord {
    /// Add (or replace — key discs must be different discs) a detection.
    pub fn record(&mut self, disc_id: &str, det: &OffsetDetection) -> OffsetStatus {
        self.key_discs.retain(|k| k.disc_id != disc_id);
        self.key_discs.push(KeyDiscResult { disc_id: disc_id.to_string(), detection: det.clone(), date_utc: utc_now_string() });
        self.status()
    }

    pub fn status(&self) -> OffsetStatus {
        if let Some(m) = self.manual {
            return OffsetStatus {
                offset: Some(m),
                confidence: OffsetConfidence::Manual,
                agreeing: 0,
                disagreeing: 0,
                percent: 100,
                text: format!("{m:+} (set manually)"),
            };
        }
        let dets: Vec<OffsetDetection> = self.key_discs.iter().map(|k| k.detection.clone()).collect();
        let conclusive: Vec<i32> = dets.iter().filter_map(|d| d.best()).collect();
        let Some((off, n)) = combine_detections(&dets) else {
            // A value that only came from the network (AccurateRip's drive
            // table) is a suggestion: it is shown, never applied, until the
            // user accepts it (which stores it as `manual` / in settings) or
            // a key disc confirms it.
            return match self.database_offset {
                Some(o) => OffsetStatus {
                    offset: None,
                    confidence: OffsetConfidence::DatabaseOnly,
                    agreeing: 0,
                    disagreeing: 0,
                    percent: 50,
                    text: format!("{o:+} suggested by the AccurateRip drive table (network; not applied until you accept it or a key disc confirms it)"),
                },
                None => OffsetStatus {
                    offset: None,
                    confidence: OffsetConfidence::Unknown,
                    agreeing: 0,
                    disagreeing: 0,
                    percent: 0,
                    text: "unknown (detect it with a disc that is in AccurateRip)".into(),
                },
            };
        };
        let disagree = conclusive.iter().filter(|&&o| o != off).count();
        let db_agrees = self.database_offset == Some(off);
        let db_note = match self.database_offset {
            Some(o) if o == off => ", matches the AccurateRip drive table",
            Some(_) => ", DIFFERS from the AccurateRip drive table",
            None => "",
        };
        let (confidence, percent) = if disagree >= n {
            (OffsetConfidence::Conflicting, 20)
        } else if n >= KEY_DISCS_FOR_CONFIRMATION {
            let base: i32 = if n >= KEY_DISCS_STRONG { 99 } else { 90 };
            (OffsetConfidence::Confirmed { discs: n }, (base - 15 * disagree as i32).clamp(30, 99) as u8)
        } else {
            (OffsetConfidence::Tentative, if db_agrees { 75 } else { 60 })
        };
        let text = match &confidence {
            OffsetConfidence::Conflicting => format!("conflicting key discs ({n} say {off:+}, {disagree} disagree)"),
            OffsetConfidence::Confirmed { discs } => format!("{off:+} confirmed by {discs} key discs{db_note}"),
            _ => format!(
                "{off:+} from 1 key disc{db_note}; confirm with {} more",
                KEY_DISCS_FOR_CONFIRMATION - n
            ),
        };
        OffsetStatus {
            offset: (confidence != OffsetConfidence::Conflicting).then_some(off),
            confidence,
            agreeing: n,
            disagreeing: disagree,
            percent,
            text,
        }
    }
}

/// Everything stored per drive model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriveRecord {
    pub vendor: String,
    pub product: String,
    /// Firmware revision of the last probe.
    pub revision: String,
    pub profile: Option<DriveProfile>,
    pub offset: OffsetRecord,
    pub updated_utc: String,
}

/// Per-model database (JSON file).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriveDb {
    pub drives: BTreeMap<String, DriveRecord>,
}

impl DriveDb {
    /// Model key: `VENDOR - PRODUCT` (AccurateRip naming).
    pub fn key(info: &DriveInfo) -> String {
        info.display_name()
    }

    /// Load (a missing file gives an empty database).
    pub fn load(path: &Path) -> Result<DriveDb, RipError> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| RipError::Parse(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DriveDb::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Save atomically (temp file + rename).
    pub fn save(&self, path: &Path) -> Result<(), RipError> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(|e| RipError::Other(e.to_string()))?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn get(&self, info: &DriveInfo) -> Option<&DriveRecord> {
        self.drives.get(&Self::key(info))
    }

    pub fn entry(&mut self, info: &DriveInfo) -> &mut DriveRecord {
        let r = self.drives.entry(Self::key(info)).or_insert_with(|| DriveRecord {
            vendor: info.vendor.trim().to_string(),
            product: info.product.trim().to_string(),
            ..Default::default()
        });
        r.revision = info.revision.trim().to_string();
        r.updated_utc = utc_now_string();
        r
    }

    pub fn set_profile(&mut self, profile: DriveProfile) {
        let info = profile.drive.clone();
        self.entry(&info).profile = Some(profile);
    }

    /// Record a key-disc offset detection; returns the new status.
    pub fn record_offset(&mut self, info: &DriveInfo, disc_id: &str, det: &OffsetDetection) -> OffsetStatus {
        self.entry(info).offset.record(disc_id, det)
    }

    pub fn offset_status(&self, info: &DriveInfo) -> OffsetStatus {
        self.get(info).map(|r| r.offset.status()).unwrap_or_else(|| OffsetRecord::default().status())
    }

    /// Recommended read options for this drive: the stored profile's
    /// recommendation (or the defaults) with the best known offset.
    pub fn read_options(&self, info: &DriveInfo) -> ReadOptions {
        let mut r = self.get(info).and_then(|d| d.profile.as_ref()).map(|p| p.recommended.clone()).unwrap_or_default();
        if let Some(o) = self.offset_status(info).offset {
            r.read_offset = o;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
    use crate::toc::TocTrack;
    use crate::verify::accuraterip::OffsetCandidate;

    fn disc() -> SimDisc {
        SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 2000)], 4000).unwrap(), 5)
    }

    #[test]
    fn probe_detects_cache_fua_overread_and_recommends() {
        let cfg = SimConfig {
            cache_sectors: 300,
            honours_fua: false,
            uncached_read_delay: Duration::from_millis(3),
            can_overread_leadin: true,
            can_overread_leadout: true,
            ..Default::default()
        };
        let mut d = SimulatedDrive::new(disc(), cfg);
        let toc = d.read_toc().unwrap();
        let p = probe_drive(&mut d, &toc, &ProbeOptions { speed_test_sectors: 100, ..Default::default() }, &CancelToken::new()).unwrap();
        assert_eq!(p.c2_works, Some(true));
        assert_eq!(p.accurate_stream, Some(true));
        assert_eq!(p.caches_audio, Some(true));
        assert_eq!(p.fua_defeats_cache, Some(false));
        assert_eq!(p.overread_leadin, Some(true));
        assert!(p.recommended.overread_leadin_leadout);
        assert!(p.recommended.cache_overread_sectors > 300);
        assert!(p.features.as_ref().unwrap().cd_read_c2);
        assert!((p.max_read_speed_x.unwrap() - 40.0).abs() < 0.1);
        assert!(p.measured_speed_x.unwrap() > 0.0);
        assert!(p.summary_line().contains("FUA defeat no"), "{}", p.summary_line());

        let cfg = SimConfig { jitter_probability: 1.0, jitter_max_samples: 2, c2_supported: false, ..Default::default() };
        let mut d = SimulatedDrive::new(disc(), cfg);
        let p = probe_drive(&mut d, &toc, &ProbeOptions { cache_trials: 0, speed_test_sectors: 0, ..Default::default() }, &CancelToken::new())
            .unwrap();
        assert_eq!(p.c2_works, Some(false));
        assert_eq!(p.accurate_stream, Some(false));
        assert_eq!(p.recommended.mode, ReadMode::Paranoid);
        assert!(!p.recommended.overread_leadin_leadout);
        let mut d = SimulatedDrive::new(disc(), SimConfig::default());
        let p = probe_drive(&mut d, &toc, &ProbeOptions::report_only(), &CancelToken::new()).unwrap();
        assert_eq!(d.stats.read_calls, 0, "report-only reads no media");
        assert_eq!(p.caches_audio, None);
    }

    fn det(offset: i32, tracks: u32) -> OffsetDetection {
        OffsetDetection {
            tracks_checked: tracks,
            candidates: vec![OffsetCandidate { offset, tracks_matched: tracks, confidence: 40 }],
        }
    }

    #[test]
    fn offset_confirmation_needs_two_key_discs() {
        let info = DriveInfo { vendor: "HL-DT-ST".into(), product: "BD-RE BP60NB10".into(), revision: "1.00".into(), path: "x".into() };
        let mut db = DriveDb::default();
        assert_eq!(db.offset_status(&info).confidence, OffsetConfidence::Unknown);
        db.entry(&info).offset.database_offset = Some(6);
        assert_eq!(db.offset_status(&info).confidence, OffsetConfidence::DatabaseOnly);
        // Finding N-8: a network-only offset is never applied by itself.
        assert_eq!(db.offset_status(&info).offset, None);
        assert_eq!(db.read_options(&info).read_offset, 0);
        let s = db.record_offset(&info, "disc-a", &det(6, 4));
        assert_eq!(s.confidence, OffsetConfidence::Tentative);
        assert_eq!(s.percent, 75);
        // Same disc again does not count twice.
        let s = db.record_offset(&info, "disc-a", &det(6, 4));
        assert_eq!(s.confidence, OffsetConfidence::Tentative);
        let s = db.record_offset(&info, "disc-b", &det(6, 3));
        assert_eq!(s.confidence, OffsetConfidence::Confirmed { discs: 2 });
        assert!(s.is_confirmed() && s.percent == 90 && s.text.contains("matches the AccurateRip"), "{s:?}");
        let s = db.record_offset(&info, "disc-c", &det(6, 5));
        assert_eq!(s.percent, 99);
        assert_eq!(db.read_options(&info).read_offset, 6);
        // A conflicting disc lowers confidence; inconclusive ones are ignored.
        let s = db.record_offset(&info, "disc-d", &det(-12, 2));
        assert_eq!(s.confidence, OffsetConfidence::Confirmed { discs: 3 });
        assert_eq!(s.disagreeing, 1);
        let s = db.record_offset(&info, "disc-e", &OffsetDetection { tracks_checked: 3, candidates: vec![] });
        assert_eq!(s.agreeing, 3);
        // Persisted.
        let path = std::env::temp_dir().join(format!("lime-drivedb-{}.json", std::process::id()));
        db.save(&path).unwrap();
        assert_eq!(DriveDb::load(&path).unwrap(), db);
        let _ = std::fs::remove_file(&path);
        assert_eq!(DriveDb::load(&path).unwrap(), DriveDb::default());

        let mut r = OffsetRecord::default();
        r.record("a", &det(6, 3));
        let s = r.record("b", &det(30, 3));
        assert_eq!(s.confidence, OffsetConfidence::Conflicting);
        r.manual = Some(6);
        assert!(r.status().is_confirmed());
    }
}
