//! Rich progress model for ripper UIs: per-track state, per-sector-range
//! read results with their physical position on the disc, live read status
//! (LBA, speed, ETA, mode, C2, cache) and verification results.
//!
//! [`crate::session::RipSession::rip`] emits these through
//! [`crate::session::RipEvent`] next to the older coarse events; see the
//! crate docs for the event order.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::{ReadMode, ReadOptions, SectorStatus};
use crate::session::Pass;
use crate::toc::LEAD_IN_FRAMES;
use crate::verify::accuraterip::ArTrackResult;
use crate::verify::ctdb::CtdbTrackStatus;

/// Programme-area geometry of a CD (Red Book nominal values).
pub mod geometry {
    use super::LEAD_IN_FRAMES;

    /// Radius where the programme area starts (mm).
    pub const PROGRAM_START_MM: f64 = 25.0;
    /// Outer radius of the programme area of a full 80-minute disc (mm).
    pub const PROGRAM_END_MM: f64 = 58.5;
    /// Track pitch (mm): 1.6 µm nominal, 1.5 µm on 80-minute discs.
    pub const TRACK_PITCH_MM: f64 = 1.55e-3;
    /// Scanning velocity (mm/s): 1.2 to 1.4 m/s, long discs at the low end.
    pub const VELOCITY_MM_S: f64 = 1200.0;

    /// Approximate physical radius (mm) of the sector at `lba`.
    ///
    /// Constant linear velocity spirals out from 25 mm: the area swept up to
    /// time `t` equals `t·v·p`, so `r = sqrt(r0² + v·p·t/π)`. Real discs vary
    /// with the actual velocity/pitch (±5%), which is fine for painting.
    pub fn radius_mm(lba: i32) -> f64 {
        let t = (lba.max(-LEAD_IN_FRAMES) + LEAD_IN_FRAMES) as f64 / 75.0;
        (PROGRAM_START_MM * PROGRAM_START_MM + VELOCITY_MM_S * TRACK_PITCH_MM * t / std::f64::consts::PI).sqrt()
    }

    /// Radius normalised to 0.0 (programme start, 25 mm) ..= 1.0 (58 mm).
    pub fn radius_fraction(lba: i32) -> f64 {
        ((radius_mm(lba) - PROGRAM_START_MM) / (PROGRAM_END_MM - PROGRAM_START_MM)).clamp(0.0, 1.0)
    }

    /// Angle (radians, 0..2π) of the sector on its revolution. Good enough to
    /// scatter marks on a disc drawing; not the real angular position.
    pub fn angle(lba: i32) -> f64 {
        let r = radius_mm(lba);
        let circumference = 2.0 * std::f64::consts::PI * r;
        let along = (lba + LEAD_IN_FRAMES) as f64 / 75.0 * VELOCITY_MM_S;
        (along / circumference).fract() * 2.0 * std::f64::consts::PI
    }
}

/// Lifecycle of one track (0 = HTOA / whole image) during a rip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TrackState {
    Queued,
    Reading { pass: Pass },
    /// Read finished; computing checksums / comparing with the databases.
    Verifying,
    Done(TrackVerdict),
    /// Not part of this run (e.g. re-rip of other tracks).
    Skipped,
    Failed(String),
}

/// Final per-track verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackVerdict {
    /// AccurateRip and/or CTDB confirm the data.
    Accurate,
    /// No errors and test/copy CRCs match, but no database confirmation.
    Ok,
    /// Read without errors but the databases have a different checksum
    /// (other pressing or wrong offset).
    NotAccurate,
    /// Suspicious positions or test/copy mismatch.
    Suspicious,
    /// Sectors could not be read at all.
    Unreadable,
}

impl TrackVerdict {
    pub fn is_problem(self) -> bool {
        matches!(self, TrackVerdict::NotAccurate | TrackVerdict::Suspicious | TrackVerdict::Unreadable)
    }
}

/// A run of sectors with the same read result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectorBlock {
    /// Job label (track number, 0 = HTOA / image).
    pub track: u8,
    pub pass: Pass,
    /// First physical LBA read (drive position, before offset correction).
    pub lba: i32,
    pub count: u32,
    pub status: SectorStatus,
    /// Sectors of the run with C2 errors on their first read.
    pub c2_errors: u32,
    /// Physical radius (mm) of the first sector, see [`geometry`].
    pub radius_mm: f64,
}

/// How the drive cache is being defeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheDefeat {
    /// No cache defeat (burst mode or disabled).
    Off,
    /// FUA flush before every re-read.
    Fua,
    /// Reading `sectors` elsewhere before each re-read.
    Overread { sectors: u32 },
    FuaAndOverread { sectors: u32 },
}

/// Cache information shown next to the read status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheInfo {
    /// Drive buffer size (KiB), if reported / detected.
    pub size_kib: Option<u32>,
    pub defeat: CacheDefeat,
}

impl CacheInfo {
    pub fn from_options(o: &ReadOptions, size_kib: Option<u32>) -> CacheInfo {
        let fua = o.defeat_cache || o.mode == ReadMode::Paranoid;
        let defeat = match (o.mode, fua, o.cache_overread_sectors) {
            (ReadMode::Burst, _, _) => CacheDefeat::Off,
            (_, true, 0) => CacheDefeat::Fua,
            (_, true, n) => CacheDefeat::FuaAndOverread { sectors: n },
            (_, false, 0) => CacheDefeat::Off,
            (_, false, n) => CacheDefeat::Overread { sectors: n },
        };
        CacheInfo { size_kib, defeat }
    }
}

/// Live read status (throttled to a few updates per second).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadStatus {
    pub track: u8,
    pub pass: Pass,
    /// Physical LBA the drive is reading.
    pub lba: i32,
    /// Progress of the current job (sectors).
    pub job_done: u64,
    pub job_total: u64,
    /// Progress over every job and pass of the run (sectors).
    pub run_done: u64,
    pub run_total: u64,
    /// Current read speed (× realtime, ~2 s window) and the average.
    pub speed_x: f64,
    pub average_speed_x: f64,
    /// Estimated remaining time for the whole run (seconds).
    pub eta_secs: Option<f64>,
    pub read_mode: ReadMode,
    /// C2 pointers in use.
    pub c2: bool,
    /// Totals so far (whole run).
    pub c2_errors: u64,
    pub rereads: u64,
    pub suspicious_sectors: u64,
    pub cache: CacheInfo,
    /// Physical radius (mm) of `lba`.
    pub radius_mm: f64,
}

/// Verification result of one track, sent right after its copy pass (CRC)
/// and again once AccurateRip/CTDB have been compared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackResult {
    pub track: u8,
    pub copy_crc: Option<u32>,
    pub test_crc: Option<u32>,
    /// Test and copy CRCs identical (`None` without a test pass).
    pub crc_match: Option<bool>,
    pub accuraterip: Option<ArTrackResult>,
    pub ctdb: Option<CtdbTrackStatus>,
    pub verdict: TrackVerdict,
    /// ReplayGain of the file (dB / linear peak), when measured.
    pub gain_db: Option<f64>,
    pub peak: Option<f64>,
    pub suspicious_ranges: usize,
}

/// One planned read job (in execution order).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannedJob {
    /// Track number (0 = HTOA / whole image).
    pub track: u8,
    /// Physical sector range `[first_lba, end_lba)` that will be read.
    pub first_lba: i32,
    pub end_lba: i32,
    /// Passes that will run (test and/or copy).
    pub passes: Vec<Pass>,
}

/// The run plan, sent first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RipPlan {
    pub jobs: Vec<PlannedJob>,
    /// Sectors that will be read over all jobs and passes.
    pub total_sectors: u64,
    /// Audio lead-out LBA (for scaling a strip / disc drawing).
    pub leadout: i32,
    pub read_mode: ReadMode,
    pub cache: CacheInfo,
}

/// Internal: tracks throughput and builds [`ReadStatus`] snapshots.
pub(crate) struct SpeedTracker {
    started: Instant,
    window: VecDeque<(Instant, u64)>,
    last_emit: Option<Instant>,
    pub(crate) run_done: u64,
    pub(crate) run_total: u64,
    pub(crate) c2_errors: u64,
    pub(crate) rereads: u64,
    pub(crate) suspicious: u64,
    min_interval: Duration,
}

impl SpeedTracker {
    pub(crate) fn new(run_total: u64) -> SpeedTracker {
        SpeedTracker {
            started: Instant::now(),
            window: VecDeque::new(),
            last_emit: None,
            run_done: 0,
            run_total,
            c2_errors: 0,
            rereads: 0,
            suspicious: 0,
            min_interval: Duration::from_millis(200),
        }
    }

    /// Record progress; returns `(speed_x, average_x, eta)` when a status
    /// update is due (or `force`).
    pub(crate) fn sample(&mut self, force: bool) -> Option<(f64, f64, Option<f64>)> {
        let now = Instant::now();
        self.window.push_back((now, self.run_done));
        while self.window.len() > 2 && now.duration_since(self.window[0].0) > Duration::from_secs(2) {
            self.window.pop_front();
        }
        if !force && self.last_emit.is_some_and(|t| now.duration_since(t) < self.min_interval) {
            return None;
        }
        self.last_emit = Some(now);
        let (t0, d0) = self.window[0];
        let dt = now.duration_since(t0).as_secs_f64();
        let speed = if dt > 0.0 { (self.run_done - d0) as f64 / 75.0 / dt } else { 0.0 };
        let total_dt = now.duration_since(self.started).as_secs_f64();
        let avg = if total_dt > 0.0 { self.run_done as f64 / 75.0 / total_dt } else { 0.0 };
        let remaining = self.run_total.saturating_sub(self.run_done) as f64 / 75.0;
        let eta = (avg > 0.0).then(|| remaining / avg);
        Some((speed, avg, eta))
    }
}

#[cfg(test)]
mod tests {
    use super::geometry::*;

    #[test]
    fn radius_model() {
        assert!((radius_mm(-150) - 25.0).abs() < 1e-9);
        // A 74-minute disc ends near 57.5 mm, an 80-minute one near 58.6 mm.
        let r74 = radius_mm(74 * 60 * 75);
        assert!((56.0..59.0).contains(&r74), "{r74}");
        assert!(radius_fraction(0) < 0.01);
        assert!(radius_fraction(80 * 60 * 75) > 0.95);
        let a = angle(1000);
        assert!((0.0..std::f64::consts::TAU).contains(&a));
    }
}
