//! Secure reading engine (spec 01).
//!
//! Three strategies share one code path:
//!
//! * **Burst** — one read per sector; only read failures and slow reads
//!   ("timing problems") are reported.
//! * **Secure** — every sector read twice (cache flushed before the re-read)
//!   and compared, or read once with C2 pointers when `use_c2` is set and the
//!   drive supports them. Mismatching / C2-flagged / failing sectors enter the
//!   error path: batches of 16 single-sector re-reads, accepted when 8 of a
//!   batch are identical, at most 1/3/5 batches (low/medium/high). If no
//!   majority emerges the most frequent candidate is kept and the position is
//!   marked suspicious.
//! * **Paranoid** — like secure without C2, in 2-sector units, always
//!   flushing the cache before any re-read.
//!
//! Read-offset correction: to deliver true samples `[s, e)` the engine reads
//! drive samples `[s + offset, e + offset)` and slices at sample granularity.
//! Sectors before LBA 0 / at or after the audio lead-out are only read when
//! overreading is enabled; otherwise (or when the drive refuses) they are
//! filled with silence or left out according to `fill_missing_with_silence`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::drive::{CdDrive, DriveError, ReadSpeed};
use crate::toc::{BYTES_PER_SAMPLE, BYTES_PER_SECTOR, SAMPLES_PER_SECTOR};
use crate::util::{ceil_div, floor_div};
use crate::RipError;

/// Extraction strategy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadMode {
    Burst,
    Secure,
    Paranoid,
}

/// Error-recovery quality: number of 16-read batches per bad sector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorRecovery {
    Low,
    Medium,
    High,
}

impl ErrorRecovery {
    pub fn batches(self) -> u32 {
        match self {
            ErrorRecovery::Low => 1,
            ErrorRecovery::Medium => 3,
            ErrorRecovery::High => 5,
        }
    }
}

/// Reads per retry batch.
pub const READS_PER_BATCH: u32 = 16;
/// Identical reads (within one batch) needed to accept a sector.
pub const MATCHES_NEEDED: u32 = 8;

/// Engine settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadOptions {
    pub mode: ReadMode,
    /// Secure mode: single read + C2 instead of double read.
    pub use_c2: bool,
    /// Issue a FUA flush before every re-read of an already-read area.
    pub defeat_cache: bool,
    /// Additionally read this many sectors elsewhere before each re-read to
    /// evict the cache (for drives that ignore FUA). 0 = off.
    pub cache_overread_sectors: u32,
    /// Read offset correction in samples (AccurateRip convention).
    pub read_offset: i32,
    pub overread_leadin_leadout: bool,
    pub fill_missing_with_silence: bool,
    pub error_recovery: ErrorRecovery,
    /// Sectors per read command (secure/burst). Paranoid always uses 2.
    pub unit_sectors: u32,
    pub reduce_speed_on_errors: bool,
    pub error_speed: ReadSpeed,
    /// Burst mode: a read slower than this is reported as a timing problem.
    pub timing_threshold: Duration,
    /// Issue 16 dummy reads before extraction to spin the drive up.
    pub spin_up: bool,
    /// Additional 16-read batches on top of [`ErrorRecovery::batches`]
    /// (used by the "re-rip failed tracks" / extra-retries mode).
    #[serde(default)]
    pub extra_retry_batches: u32,
}

impl ReadOptions {
    /// Total retry batches per bad sector.
    pub fn retry_batches(&self) -> u32 {
        self.error_recovery.batches() + self.extra_retry_batches
    }

    /// Settings for re-ripping problem tracks: paranoid reads (cache always
    /// flushed, no C2 shortcut), highest error recovery plus `extra`
    /// batches, speed reduction on errors and a spin-up. Offset and
    /// overread settings are kept.
    pub fn paranoid_retry(&self, extra: u32) -> ReadOptions {
        ReadOptions {
            mode: ReadMode::Paranoid,
            use_c2: false,
            defeat_cache: true,
            error_recovery: ErrorRecovery::High,
            extra_retry_batches: extra,
            reduce_speed_on_errors: true,
            spin_up: true,
            ..self.clone()
        }
    }
}

impl Default for ReadOptions {
    fn default() -> Self {
        ReadOptions {
            mode: ReadMode::Secure,
            use_c2: false,
            defeat_cache: true,
            cache_overread_sectors: 0,
            read_offset: 0,
            overread_leadin_leadout: false,
            fill_missing_with_silence: true,
            error_recovery: ErrorRecovery::High,
            unit_sectors: 25,
            reduce_speed_on_errors: true,
            error_speed: ReadSpeed::times(4),
            timing_threshold: Duration::from_secs(5),
            spin_up: false,
            extra_retry_batches: 0,
        }
    }
}

/// Cooperative cancellation flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst)
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Absolute sample range (positions relative to LBA 0 × 588), half-open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleRange {
    pub start: i64,
    pub end: i64,
}

/// A run of sectors that could not be confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspiciousRange {
    /// True (offset-corrected) sample positions.
    pub range: SampleRange,
    /// Re-read batches spent on the worst sector of the run.
    pub retry_batches: u32,
    /// At least one sector never returned data at all.
    pub unreadable: bool,
}

/// Outcome of reading one range.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RangeReport {
    pub first_sample: i64,
    pub requested_samples: u64,
    pub delivered_samples: u64,
    pub reads_minimum: u64,
    pub reads_performed: u64,
    pub suspicious: Vec<SuspiciousRange>,
    /// Samples left out (lead-in/out not readable and silence fill off).
    pub missing_samples: u64,
    /// Samples replaced by silence because the lead-in/out was not readable.
    pub silence_filled_samples: u64,
    pub timing_problems: Vec<SampleRange>,
    pub c2_flagged_sectors: u64,
    /// Sectors that needed the error path but were recovered.
    pub corrected_sectors: u64,
    pub elapsed_secs: f64,
    /// Whether C2 was actually used (requested and supported).
    pub used_c2: bool,
}

impl RangeReport {
    /// Range quality: minimum reads needed ÷ reads performed (1.0 = no re-reads).
    pub fn quality(&self) -> f64 {
        if self.reads_performed == 0 {
            1.0
        } else {
            self.reads_minimum as f64 / self.reads_performed as f64
        }
    }
    /// Extraction speed in × realtime.
    pub fn speed(&self) -> f64 {
        if self.elapsed_secs <= 0.0 {
            0.0
        } else {
            self.delivered_samples as f64 / 44_100.0 / self.elapsed_secs
        }
    }
}

/// Read result of one sector, as reported by [`ReadEvent::Sectors`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SectorStatus {
    /// Confirmed on the first attempt (double read matched / no C2 error /
    /// burst read succeeded).
    Clean,
    /// Needed the error path; `rereads` single-sector re-reads until a
    /// majority of identical reads confirmed the data.
    Recovered { rereads: u32 },
    /// No majority after every batch: the most frequent candidate is kept
    /// and the position is logged as suspicious.
    Suspicious { rereads: u32 },
    /// The drive never returned data for this sector (zeros written).
    Unreadable,
    /// Outside the readable area (lead-in/lead-out without overread): filled
    /// with silence or left out.
    Missing,
}

impl SectorStatus {
    /// Whether this sector was fine without re-reads.
    pub fn is_clean(self) -> bool {
        self == SectorStatus::Clean
    }
    /// Whether the data could not be confirmed.
    pub fn is_bad(self) -> bool {
        matches!(self, SectorStatus::Suspicious { .. } | SectorStatus::Unreadable)
    }
}

/// Engine progress notifications.
#[derive(Clone, Debug, PartialEq)]
pub enum ReadEvent {
    Progress { sectors_done: u64, sectors_total: u64 },
    Retrying { lba: i32, batch: u32 },
    Suspicious { lba: i32 },
    TimingProblem { lba: i32 },
    /// A run of `count` physical sectors starting at drive LBA `lba` (the
    /// raw position read, i.e. before offset correction) finished with
    /// `status`; `c2_errors` of them had C2 error bits set on the first
    /// read. Runs are reported in increasing LBA order.
    Sectors { lba: i32, count: u32, status: SectorStatus, c2_errors: u32 },
}

type Sink<'s> = dyn FnMut(i64, &[u8]) -> Result<(), RipError> + 's;

/// Writes the corrected sample window out of a stream of raw sectors.
struct Emitter {
    offset: i64,
    raw_a: i64,
    raw_b: i64,
    fill: bool,
}

impl Emitter {
    fn emit(
        &self,
        lba: i32,
        data: Option<&[u8]>,
        sink: &mut Sink<'_>,
        report: &mut RangeReport,
    ) -> Result<(), RipError> {
        let s0 = lba as i64 * SAMPLES_PER_SECTOR as i64;
        let lo = s0.max(self.raw_a);
        let hi = (s0 + SAMPLES_PER_SECTOR as i64).min(self.raw_b);
        if lo >= hi {
            return Ok(());
        }
        let n = (hi - lo) as u64;
        let true_pos = lo - self.offset;
        match data {
            Some(d) => {
                let a = (lo - s0) as usize * BYTES_PER_SAMPLE;
                let b = (hi - s0) as usize * BYTES_PER_SAMPLE;
                sink(true_pos, &d[a..b])?;
                report.delivered_samples += n;
            }
            None if self.fill => {
                sink(true_pos, &vec![0u8; n as usize * BYTES_PER_SAMPLE])?;
                report.delivered_samples += n;
                report.silence_filled_samples += n;
            }
            None => report.missing_samples += n,
        }
        Ok(())
    }
}

/// Reads ranges from a drive according to [`ReadOptions`].
pub struct SecureReader<'a, D: CdDrive + ?Sized> {
    drive: &'a mut D,
    opts: ReadOptions,
    readable_end: i32,
    high_water: i64,
    c2_available: bool,
    speed_reduced: bool,
}

/// Per-sector result of a multi-sector read.
struct SectorRead {
    data: Option<Vec<u8>>,
    c2_flagged: bool,
}

impl<'a, D: CdDrive + ?Sized> SecureReader<'a, D> {
    /// `audio_leadout` bounds the area treated as readable without overread.
    pub fn new(drive: &'a mut D, opts: ReadOptions, audio_leadout: i32) -> Self {
        SecureReader {
            drive,
            opts,
            readable_end: audio_leadout,
            high_water: -10_000,
            c2_available: true,
            speed_reduced: false,
        }
    }

    pub fn options(&self) -> &ReadOptions {
        &self.opts
    }

    fn paranoid(&self) -> bool {
        self.opts.mode == ReadMode::Paranoid
    }

    fn c2_path(&self) -> bool {
        self.opts.mode == ReadMode::Secure && self.opts.use_c2 && self.c2_available
    }

    /// Evict the drive cache by reading elsewhere (mechanism 2).
    fn overread_elsewhere(&mut self, lba: i32) {
        let n = self.opts.cache_overread_sectors as i32;
        if n == 0 {
            return;
        }
        let far = if lba > self.readable_end / 2 { 0 } else { (self.readable_end - n).max(0) };
        let mut l = far;
        while l < far + n && l < self.readable_end {
            let c = 25.min(far + n - l).min(self.readable_end - l);
            let _ = self.drive.read_audio(l, c as u32, false);
            l += c;
        }
    }

    /// Read `n` sectors, falling back to single-sector reads on failure.
    /// A FUA flush precedes any read that starts below the high-water mark
    /// (i.e. a re-read) when cache defeat is on (mechanism 1).
    fn read_multi(&mut self, lba: i32, n: u32, c2: bool) -> Result<Vec<SectorRead>, RipError> {
        if (self.opts.defeat_cache || self.paranoid()) && (lba as i64) < self.high_water {
            match self.drive.flush_cache(lba) {
                Ok(()) | Err(DriveError::Unsupported(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.high_water = self.high_water.max(lba as i64 + n as i64);
        match self.drive.read_audio(lba, n, c2) {
            Ok(r) => Ok((0..n as usize)
                .map(|i| SectorRead { data: Some(r.sector(i).to_vec()), c2_flagged: r.sector_c2_flagged(i) })
                .collect()),
            Err(DriveError::Unsupported(what)) if c2 => Err(DriveError::Unsupported(what).into()),
            Err(DriveError::NoDisc) => Err(DriveError::NoDisc.into()),
            Err(_) if n > 1 => {
                let mut out = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let l = lba + i as i32;
                    match self.drive.read_audio(l, 1, c2) {
                        Ok(r) => {
                            let c2_flagged = r.sector_c2_flagged(0);
                            out.push(SectorRead { data: Some(r.data), c2_flagged })
                        }
                        Err(DriveError::NoDisc) => return Err(DriveError::NoDisc.into()),
                        Err(_) => out.push(SectorRead { data: None, c2_flagged: false }),
                    }
                }
                Ok(out)
            }
            Err(_) => Ok(vec![SectorRead { data: None, c2_flagged: false }]),
        }
    }

    /// Re-read one sector in batches of 16 until 8 identical reads occur.
    fn error_path(
        &mut self,
        lba: i32,
        initial: Vec<Vec<u8>>,
        report: &mut RangeReport,
        events: &mut dyn FnMut(ReadEvent),
        cancel: &CancelToken,
    ) -> Result<(Vec<u8>, bool, u32, bool, u32), RipError> {
        if self.opts.reduce_speed_on_errors && !self.speed_reduced {
            let _ = self.drive.set_read_speed(self.opts.error_speed);
            self.speed_reduced = true;
        }
        let mut global: Vec<(Vec<u8>, u32)> = Vec::new();
        let tally = |t: &mut Vec<(Vec<u8>, u32)>, d: &[u8]| -> u32 {
            if let Some(e) = t.iter_mut().find(|(v, _)| v == d) {
                e.1 += 1;
                e.1
            } else {
                t.push((d.to_vec(), 1));
                1
            }
        };
        for d in &initial {
            tally(&mut global, d);
        }
        let use_c2 = self.c2_path();
        let batches = self.opts.retry_batches();
        let mut ever_read = !initial.is_empty();
        let mut rereads = 0u32;
        for batch in 0..batches {
            events(ReadEvent::Retrying { lba, batch: batch + 1 });
            let mut local: Vec<(Vec<u8>, u32)> = Vec::new();
            for _ in 0..READS_PER_BATCH {
                if cancel.is_cancelled() {
                    return Err(RipError::Cancelled);
                }
                self.overread_elsewhere(lba);
                // Force the flush: this is always a re-read.
                self.high_water = self.high_water.max(lba as i64 + 1);
                let r = self.read_multi(lba, 1, use_c2)?;
                report.reads_performed += 1;
                rereads += 1;
                if let Some(d) = &r[0].data {
                    ever_read = true;
                    tally(&mut global, d);
                    if tally(&mut local, d) >= MATCHES_NEEDED {
                        return Ok((d.clone(), true, batch + 1, false, rereads));
                    }
                }
            }
        }
        let best = global.into_iter().max_by_key(|(_, c)| *c).map(|(d, _)| d);
        Ok((best.unwrap_or_else(|| vec![0u8; BYTES_PER_SECTOR]), false, batches, !ever_read, rereads))
    }

    /// Read `sample_count` offset-corrected samples starting at absolute
    /// sample `first_sample` (= LBA × 588). `sink` receives
    /// `(absolute sample position, bytes)` in increasing order; samples that
    /// are left out (no overread, no silence fill) are skipped.
    pub fn read_range(
        &mut self,
        first_sample: i64,
        sample_count: u64,
        sink: &mut Sink<'_>,
        events: &mut dyn FnMut(ReadEvent),
        cancel: &CancelToken,
    ) -> Result<RangeReport, RipError> {
        let started = Instant::now();
        let offset = self.opts.read_offset as i64;
        let raw_a = first_sample + offset;
        let raw_b = raw_a + sample_count as i64;
        let spsec = SAMPLES_PER_SECTOR as i64;
        let first_lba = floor_div(raw_a, spsec) as i32;
        let end_lba = ceil_div(raw_b, spsec) as i32;
        let emitter = Emitter { offset, raw_a, raw_b, fill: self.opts.fill_missing_with_silence };
        let mut report = RangeReport {
            first_sample,
            requested_samples: sample_count,
            used_c2: self.c2_path(),
            ..Default::default()
        };
        let total = (end_lba - first_lba).max(0) as u64;
        let mut bad: Vec<(i32, u32, bool)> = Vec::new();

        if self.opts.spin_up {
            let at = first_lba.clamp(0, (self.readable_end - 1).max(0));
            for _ in 0..16 {
                let _ = self.drive.read_audio(at, 1, false);
            }
        }

        let unit = if self.paranoid() { 2 } else { self.opts.unit_sectors.max(1) as i32 };
        let mut lba = first_lba;
        while lba < end_lba {
            if cancel.is_cancelled() {
                self.restore_speed();
                return Err(RipError::Cancelled);
            }
            // Out-of-bounds sectors (lead-in / lead-out).
            if lba < 0 || lba >= self.readable_end {
                let data = if self.opts.overread_leadin_leadout {
                    match self.drive.read_audio(lba, 1, false) {
                        Ok(r) => Some(r.data),
                        Err(DriveError::NoDisc) => return Err(DriveError::NoDisc.into()),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                let status = if data.is_some() { SectorStatus::Clean } else { SectorStatus::Missing };
                emitter.emit(lba, data.as_deref(), sink, &mut report)?;
                events(ReadEvent::Sectors { lba, count: 1, status, c2_errors: 0 });
                lba += 1;
                events(ReadEvent::Progress { sectors_done: (lba - first_lba) as u64, sectors_total: total });
                continue;
            }
            let n = unit.min(end_lba - lba).min(self.readable_end - lba) as u32;
            let sectors = self.read_unit(lba, n, &mut report, &mut bad, events, cancel)?;
            for (i, d) in sectors.iter().enumerate() {
                emitter.emit(lba + i as i32, Some(d), sink, &mut report)?;
            }
            lba += n as i32;
            events(ReadEvent::Progress { sectors_done: (lba - first_lba) as u64, sectors_total: total });
        }
        self.restore_speed();

        // Merge adjacent bad sectors into suspicious ranges (true coordinates).
        bad.sort_by_key(|b| b.0);
        let mut i = 0;
        while i < bad.len() {
            let mut j = i;
            while j + 1 < bad.len() && bad[j + 1].0 == bad[j].0 + 1 {
                j += 1;
            }
            let start = (bad[i].0 as i64 * spsec).max(raw_a) - offset;
            let end = ((bad[j].0 as i64 + 1) * spsec).min(raw_b) - offset;
            report.suspicious.push(SuspiciousRange {
                range: SampleRange { start, end },
                retry_batches: bad[i..=j].iter().map(|b| b.1).max().unwrap_or(0),
                unreadable: bad[i..=j].iter().any(|b| b.2),
            });
            i = j + 1;
        }
        report.elapsed_secs = started.elapsed().as_secs_f64();
        Ok(report)
    }

    fn restore_speed(&mut self) {
        if self.speed_reduced {
            let _ = self.drive.set_read_speed(ReadSpeed::Max);
            self.speed_reduced = false;
        }
    }

    fn read_unit(
        &mut self,
        lba: i32,
        n: u32,
        report: &mut RangeReport,
        bad: &mut Vec<(i32, u32, bool)>,
        events: &mut dyn FnMut(ReadEvent),
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<u8>>, RipError> {
        let mut out: Vec<Vec<u8>> = Vec::with_capacity(n as usize);
        let mut status = vec![SectorStatus::Clean; n as usize];
        let mut c2_marks = vec![false; n as usize];
        // Sectors needing the error path: (index, initial candidates).
        let mut retry: Vec<(usize, Vec<Vec<u8>>)> = Vec::new();

        match self.opts.mode {
            ReadMode::Burst => {
                let t0 = Instant::now();
                let r = self.read_multi(lba, n, false)?;
                if t0.elapsed() > self.opts.timing_threshold {
                    events(ReadEvent::TimingProblem { lba });
                    let s = lba as i64 * SAMPLES_PER_SECTOR as i64 - self.opts.read_offset as i64;
                    report.timing_problems.push(SampleRange { start: s, end: s + (n as i64) * 588 });
                }
                report.reads_minimum += n as u64;
                report.reads_performed += n as u64;
                for (i, s) in r.into_iter().enumerate() {
                    match s.data {
                        Some(d) => out.push(d),
                        None => {
                            events(ReadEvent::Suspicious { lba: lba + i as i32 });
                            bad.push((lba + i as i32, 0, true));
                            status[i] = SectorStatus::Unreadable;
                            out.push(vec![0u8; BYTES_PER_SECTOR]);
                        }
                    }
                }
                emit_runs(lba, &status, &c2_marks, events);
                return Ok(out);
            }
            ReadMode::Secure if self.c2_path() => match self.read_multi(lba, n, true) {
                Ok(r) => {
                    report.reads_minimum += n as u64;
                    report.reads_performed += n as u64;
                    for (i, s) in r.into_iter().enumerate() {
                        match s.data {
                            Some(d) if !s.c2_flagged => out.push(d),
                            other => {
                                if s.c2_flagged {
                                    report.c2_flagged_sectors += 1;
                                    c2_marks[i] = true;
                                }
                                retry.push((i, other.data_vec()));
                                out.push(Vec::new());
                            }
                        }
                    }
                }
                Err(RipError::Drive(DriveError::Unsupported(_))) => {
                    self.c2_available = false;
                    report.used_c2 = false;
                    return self.read_unit(lba, n, report, bad, events, cancel);
                }
                Err(e) => return Err(e),
            },
            ReadMode::Secure | ReadMode::Paranoid => {
                let r1 = self.read_multi(lba, n, false)?;
                self.overread_elsewhere(lba);
                let r2 = self.read_multi(lba, n, false)?;
                report.reads_minimum += 2 * n as u64;
                report.reads_performed += 2 * n as u64;
                for (i, (a, b)) in r1.into_iter().zip(r2).enumerate() {
                    match (a.data, b.data) {
                        (Some(x), Some(y)) if x == y => out.push(x),
                        (x, y) => {
                            retry.push((i, x.into_iter().chain(y).collect()));
                            out.push(Vec::new());
                        }
                    }
                }
            }
        }

        for (i, initial) in retry {
            let l = lba + i as i32;
            let (data, ok, batches, unreadable, rereads) = self.error_path(l, initial, report, events, cancel)?;
            if ok {
                report.corrected_sectors += 1;
                status[i] = SectorStatus::Recovered { rereads };
            } else {
                events(ReadEvent::Suspicious { lba: l });
                bad.push((l, batches, unreadable));
                status[i] = if unreadable { SectorStatus::Unreadable } else { SectorStatus::Suspicious { rereads } };
            }
            out[i] = data;
        }
        emit_runs(lba, &status, &c2_marks, events);
        Ok(out)
    }
}

/// Report per-sector results as runs of equal status.
fn emit_runs(lba: i32, status: &[SectorStatus], c2: &[bool], events: &mut dyn FnMut(ReadEvent)) {
    let mut i = 0;
    while i < status.len() {
        let mut j = i + 1;
        while j < status.len() && status[j] == status[i] {
            j += 1;
        }
        events(ReadEvent::Sectors {
            lba: lba + i as i32,
            count: (j - i) as u32,
            status: status[i],
            c2_errors: c2[i..j].iter().filter(|&&b| b).count() as u32,
        });
        i = j;
    }
}

trait DataVec {
    fn data_vec(self) -> Vec<Vec<u8>>;
}
impl DataVec for Option<Vec<u8>> {
    fn data_vec(self) -> Vec<Vec<u8>> {
        self.into_iter().collect()
    }
}

/// Result of [`detect_cache`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheDetection {
    pub caches_audio: bool,
    pub trials: u32,
    pub fast_rereads: u32,
}

/// Timing-based audio-cache detection: read a block, then compare the time
/// of re-reading its first sector with a fresh read elsewhere. Re-reads that
/// are consistently much faster indicate caching. Inconsistent results are
/// treated as "caches" (spec 01 §5).
pub fn detect_cache<D: CdDrive + ?Sized>(drive: &mut D, audio_leadout: i32, trials: u32) -> Result<CacheDetection, RipError> {
    let span = 25;
    let mut fast = 0;
    let usable = audio_leadout - span;
    if usable <= 2 * span {
        return Ok(CacheDetection { caches_audio: true, trials: 0, fast_rereads: 0 });
    }
    for t in 0..trials as i32 {
        let a = (t * 997 * span) % (usable / 2);
        let b = usable / 2 + (t * 991 * span) % (usable / 2);
        drive.read_audio(a, span as u32, false)?;
        let t0 = Instant::now();
        drive.read_audio(a, 1, false)?;
        let reread = t0.elapsed();
        let t1 = Instant::now();
        drive.read_audio(b, 1, false)?;
        let fresh = t1.elapsed();
        if reread * 4 < fresh {
            fast += 1;
        }
    }
    let caches = fast > 0;
    Ok(CacheDetection { caches_audio: caches, trials, fast_rereads: fast })
}

/// Accurate-stream test: read the same area several times; any difference
/// means the drive does not deliver an accurate stream (or the area is bad).
pub fn detect_accurate_stream<D: CdDrive + ?Sized>(drive: &mut D, lba: i32, reads: u32) -> Result<bool, RipError> {
    let first = drive.read_audio(lba, 10, false)?;
    for _ in 1..reads {
        let _ = drive.flush_cache(lba);
        if drive.read_audio(lba, 10, false)?.data != first.data {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the drive returns C2 error pointers at all.
pub fn probe_c2<D: CdDrive + ?Sized>(drive: &mut D, lba: i32) -> bool {
    matches!(drive.read_audio(lba, 1, true), Ok(r) if r.c2.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SectorFault, SimConfig, SimDisc, SimulatedDrive};
    use crate::toc::{Toc, TocTrack};
    use std::collections::BTreeMap;

    fn disc() -> SimDisc {
        SimDisc::generated(
            Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 120), TocTrack::audio(3, 260)], 400).unwrap(),
            42,
        )
    }

    fn read_all(drive: &mut SimulatedDrive, opts: ReadOptions, a: i64, n: u64) -> (Vec<u8>, RangeReport) {
        let leadout = drive.disc.as_ref().unwrap().toc.audio_leadout();
        let mut r = SecureReader::new(drive, opts, leadout);
        let mut out = Vec::new();
        let mut next = a;
        let rep = r
            .read_range(
                a,
                n,
                &mut |pos, b| {
                    assert!(pos >= next);
                    next = pos + (b.len() / 4) as i64;
                    out.extend_from_slice(b);
                    Ok(())
                },
                &mut |_| {},
                &CancelToken::new(),
            )
            .unwrap();
        (out, rep)
    }

    #[test]
    fn offset_correction_is_bit_exact() {
        for offset in [0, 6, 667, -1164, 48, -30] {
            let d = disc();
            let want = d.true_samples(100 * 588 + 17, 200 * 588 + 3);
            let mut drive = SimulatedDrive::new(d, SimConfig { read_offset: offset, ..Default::default() });
            let opts = ReadOptions { read_offset: offset, ..Default::default() };
            let (got, rep) = read_all(&mut drive, opts, 100 * 588 + 17, 100 * 588 - 14);
            assert_eq!(got, want, "offset {offset}");
            assert!(rep.suspicious.is_empty());
            assert_eq!(rep.quality(), 1.0);
        }
    }

    #[test]
    fn leadin_leadout_fill_and_overread() {
        let d = disc().with_noisy_pads(5);
        let total = 400 * 588u64;
        // Positive offset: reading the end needs lead-out samples.
        let mut drive = SimulatedDrive::new(d.clone(), SimConfig { read_offset: 700, ..Default::default() });
        let (got, rep) = read_all(&mut drive, ReadOptions { read_offset: 700, ..Default::default() }, 0, total);
        assert_eq!(got.len(), total as usize * 4);
        assert_eq!(rep.silence_filled_samples, 700);
        assert!(got[got.len() - 2800..].iter().all(|&b| b == 0));
        assert_eq!(&got[..got.len() - 2800], &d.true_samples(0, total as i64 - 700)[..]);

        // Overread capable drive returns the true lead-out data.
        let mut drive = SimulatedDrive::new(
            d.clone(),
            SimConfig { read_offset: 700, can_overread_leadout: true, ..Default::default() },
        );
        let opts = ReadOptions { read_offset: 700, overread_leadin_leadout: true, ..Default::default() };
        let (got, rep) = read_all(&mut drive, opts, 0, total);
        assert_eq!(rep.silence_filled_samples, 0);
        assert_eq!(got, d.true_samples(0, total as i64));

        // No fill: samples are left out.
        let mut drive = SimulatedDrive::new(d.clone(), SimConfig { read_offset: -300, ..Default::default() });
        let opts = ReadOptions { read_offset: -300, fill_missing_with_silence: false, ..Default::default() };
        let (got, rep) = read_all(&mut drive, opts, 0, total);
        assert_eq!(rep.missing_samples, 300);
        assert_eq!(got, d.true_samples(300, total as i64));
    }

    #[test]
    fn secure_detects_and_recovers_flaky_sectors() {
        let d = disc();
        let want = d.true_samples(0, 400 * 588);
        let mut faults = BTreeMap::new();
        faults.insert(50, SectorFault::Flaky { error_probability: 0.3, c2: false });
        faults.insert(51, SectorFault::Flaky { error_probability: 0.3, c2: false });
        let mut drive = SimulatedDrive::new(d, SimConfig { faults, cache_sectors: 100, seed: 7, ..Default::default() });
        let (got, rep) = read_all(&mut drive, ReadOptions::default(), 0, 400 * 588);
        assert_eq!(got, want);
        assert!(rep.suspicious.is_empty());
        assert!(rep.quality() < 1.0);
        assert!(drive.stats.flushes > 0);
    }

    #[test]
    fn burst_misses_errors_secure_reports_suspicious() {
        let d = disc();
        let mut faults = BTreeMap::new();
        faults.insert(70, SectorFault::Flaky { error_probability: 1.0, c2: true });
        let cfg = SimConfig { faults, ..Default::default() };
        let mut drive = SimulatedDrive::new(d.clone(), cfg.clone());
        let (got, rep) = read_all(&mut drive, ReadOptions { mode: ReadMode::Burst, ..Default::default() }, 0, 400 * 588);
        assert_ne!(got, d.true_samples(0, 400 * 588));
        assert!(rep.suspicious.is_empty());

        let mut drive = SimulatedDrive::new(d, cfg);
        let opts = ReadOptions { error_recovery: ErrorRecovery::Low, ..Default::default() };
        let (_, rep) = read_all(&mut drive, opts, 0, 400 * 588);
        assert_eq!(rep.suspicious.len(), 1);
        assert_eq!(rep.suspicious[0].range, SampleRange { start: 70 * 588, end: 71 * 588 });
        assert_eq!(rep.suspicious[0].retry_batches, 1);
        // 2 initial reads/sector + one batch of 16.
        assert_eq!(rep.reads_performed, 2 * 400 + 16);
    }

    #[test]
    fn cache_without_defeat_hides_errors() {
        let d = disc();
        let mut faults = BTreeMap::new();
        faults.insert(30, SectorFault::Flaky { error_probability: 1.0, c2: false });
        let cfg = SimConfig { faults, cache_sectors: 1000, honours_fua: true, ..Default::default() };
        // Defeat off: second read comes from cache, error unnoticed.
        let mut drive = SimulatedDrive::new(d.clone(), cfg.clone());
        let (_, rep) = read_all(&mut drive, ReadOptions { defeat_cache: false, ..Default::default() }, 0, 400 * 588);
        assert!(rep.suspicious.is_empty());
        // Defeat on: detected.
        let mut drive = SimulatedDrive::new(d.clone(), cfg);
        let opts = ReadOptions { error_recovery: ErrorRecovery::Low, ..Default::default() };
        let (_, rep) = read_all(&mut drive, opts, 0, 400 * 588);
        assert_eq!(rep.suspicious.len(), 1);
        // FUA ignored, but eviction by overreading works.
        let cfg = SimConfig {
            faults: [(30, SectorFault::Flaky { error_probability: 1.0, c2: false })].into(),
            cache_sectors: 40,
            honours_fua: false,
            ..Default::default()
        };
        let mut drive = SimulatedDrive::new(d, cfg);
        let opts = ReadOptions { error_recovery: ErrorRecovery::Low, cache_overread_sectors: 50, ..Default::default() };
        let (_, rep) = read_all(&mut drive, opts, 0, 400 * 588);
        assert_eq!(rep.suspicious.len(), 1);
    }

    #[test]
    fn c2_mode_single_read_and_reread_flagged() {
        let d = disc();
        let want = d.true_samples(0, 400 * 588);
        let mut faults = BTreeMap::new();
        faults.insert(10, SectorFault::Flaky { error_probability: 0.25, c2: true });
        let mut drive = SimulatedDrive::new(d, SimConfig { faults, seed: 3, ..Default::default() });
        let opts = ReadOptions { use_c2: true, ..Default::default() };
        let (got, rep) = read_all(&mut drive, opts, 0, 400 * 588);
        assert_eq!(got, want);
        assert!(rep.used_c2);
        assert!(rep.suspicious.is_empty());
        assert!(rep.reads_performed < 2 * 400, "single pass + few retries");
    }

    #[test]
    fn c2_unsupported_falls_back() {
        let d = disc();
        let mut drive = SimulatedDrive::new(d.clone(), SimConfig { c2_supported: false, ..Default::default() });
        let (got, rep) = read_all(&mut drive, ReadOptions { use_c2: true, ..Default::default() }, 0, 400 * 588);
        assert_eq!(got, d.true_samples(0, 400 * 588));
        assert!(!rep.used_c2);
        assert_eq!(rep.reads_performed, 800);
    }

    #[test]
    fn unreadable_sector_is_suspicious_and_zeroed() {
        let d = disc();
        let mut faults = BTreeMap::new();
        faults.insert(200, SectorFault::Unreadable);
        faults.insert(201, SectorFault::Unreadable);
        let mut drive = SimulatedDrive::new(d, SimConfig { faults, ..Default::default() });
        let opts = ReadOptions { error_recovery: ErrorRecovery::Low, ..Default::default() };
        let (got, rep) = read_all(&mut drive, opts, 0, 400 * 588);
        assert_eq!(rep.suspicious.len(), 1, "adjacent sectors merged");
        assert!(rep.suspicious[0].unreadable);
        assert!(got[200 * 2352..202 * 2352].iter().all(|&b| b == 0));
        assert!(drive.stats.speed_changes >= 2, "speed reduced and restored");
    }

    #[test]
    fn jitter_detected_in_secure_mode() {
        let d = disc();
        let want = d.true_samples(0, 400 * 588);
        let cfg = SimConfig { jitter_probability: 0.1, jitter_max_samples: 3, seed: 11, ..Default::default() };
        let mut drive = SimulatedDrive::new(d.clone(), cfg.clone());
        let (got, _) = read_all(&mut drive, ReadOptions::default(), 0, 400 * 588);
        assert_eq!(got, want);
        let mut drive = SimulatedDrive::new(d, cfg);
        let (got, _) = read_all(&mut drive, ReadOptions { mode: ReadMode::Burst, ..Default::default() }, 0, 400 * 588);
        assert_ne!(got, want);
    }

    #[test]
    fn paranoid_mode_works() {
        let d = disc();
        let want = d.true_samples(588 * 5, 588 * 50);
        let mut drive = SimulatedDrive::new(d, SimConfig { read_offset: 12, cache_sectors: 10, ..Default::default() });
        let opts = ReadOptions { mode: ReadMode::Paranoid, read_offset: 12, defeat_cache: false, ..Default::default() };
        let (got, rep) = read_all(&mut drive, opts, 588 * 5, 588 * 45);
        assert_eq!(got, want);
        assert!(drive.stats.flushes > 0, "paranoid always flushes");
        assert_eq!(rep.quality(), 1.0);
    }

    #[test]
    fn cancel_stops() {
        let mut drive = SimulatedDrive::new(disc(), SimConfig::default());
        let tok = CancelToken::new();
        let mut r = SecureReader::new(&mut drive, ReadOptions::default(), 400);
        let t2 = tok.clone();
        let res = r.read_range(
            0,
            400 * 588,
            &mut |_, _| Ok(()),
            &mut |e| {
                if let ReadEvent::Progress { sectors_done, .. } = e {
                    if sectors_done >= 50 {
                        t2.cancel();
                    }
                }
            },
            &tok,
        );
        assert!(matches!(res, Err(RipError::Cancelled)));
    }

    #[test]
    fn detection_helpers() {
        let cfg = SimConfig {
            cache_sectors: 200,
            uncached_read_delay: Duration::from_millis(4),
            honours_fua: true,
            ..Default::default()
        };
        let mut drive = SimulatedDrive::new(disc(), cfg);
        assert!(detect_cache(&mut drive, 400, 3).unwrap().caches_audio);
        let mut drive = SimulatedDrive::new(
            disc(),
            SimConfig { uncached_read_delay: Duration::from_millis(2), ..Default::default() },
        );
        assert!(!detect_cache(&mut drive, 400, 3).unwrap().caches_audio);

        let mut drive = SimulatedDrive::new(disc(), SimConfig::default());
        assert!(detect_accurate_stream(&mut drive, 10, 5).unwrap());
        assert!(probe_c2(&mut drive, 10));
        let mut drive = SimulatedDrive::new(
            disc(),
            SimConfig { jitter_probability: 1.0, jitter_max_samples: 2, c2_supported: false, ..Default::default() },
        );
        assert!(!detect_accurate_stream(&mut drive, 10, 5).unwrap());
        assert!(!probe_c2(&mut drive, 10));
    }
}
