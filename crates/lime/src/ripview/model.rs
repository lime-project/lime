//! Adapter layer between the rip back end (`lime_rip` / `lime_ops::rip`) and
//! the CD import view: UI-side types that the painting code reads, filled
//! from whatever the back end reports.
//!
//! * [`Live`] — live rip progress (head LBA, speed, per-track progress,
//!   sector marks) built from [`RipEvent`]s. The richer per-sector-range
//!   event stream the back end is getting plugs in through
//!   [`Live::apply_sectors`] / [`Live::apply_speed`].
//! * [`TrackResult`] / [`Finish`] — per-track verdicts and the finish card,
//!   derived from a [`RipOutcome`] (quality score computed here until the
//!   back end reports its own).
//! * [`RipSettings`] — persisted import settings.
//! * Disc geometry: [`lba_radius`] / [`lba_angle`] map a sector to where it
//!   physically sits on the disc.

use lime_rip::engine::SectorStatus;
use lime_rip::extras::ExtraKind;
use lime_rip::progress::{ReadStatus, RipPlan, TrackState, TrackVerdict};
use lime_rip::quality::{QualityReason, QualityScore, Severity};
use lime_rip::session::{Pass, RipEvent, RipOutcome};
use lime_rip::verify::accuraterip::ArStatus;
use lime_rip::verify::ctdb::CtdbTrackStatus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

// ------------------------------------------------------------- geometry --

/// Radius (mm) where the program area (LBA 0) starts.
pub const R0_MM: f64 = 25.0;
/// Disc radius (mm).
pub const DISC_MM: f64 = 60.0;
/// Track pitch (mm) and scanning velocity (mm/s) of a Red Book CD.
const PITCH_MM: f64 = 1.6e-3;
const VELOCITY_MM_S: f64 = 1300.0;
/// Outermost radius a pressing can use (mm).
const R_MAX_MM: f64 = 58.5;
/// Label (printed art) radius as a fraction of the disc radius: the clamping
/// area, inside the lead-in.
pub const LABEL_R: f32 = 0.41;

/// Radius of `lba` as a fraction of the disc radius. The spiral is read at
/// constant linear velocity, so the area swept grows linearly with time:
/// π(r² − r0²) = pitch · v · t.
pub fn lba_radius(lba: i32) -> f32 {
    let t = lba.max(0) as f64 / 75.0;
    let r = (R0_MM * R0_MM + PITCH_MM * VELOCITY_MM_S * t / std::f64::consts::PI).sqrt();
    (r.min(R_MAX_MM) / DISC_MM) as f32
}

/// Angle (radians, in the disc's own frame) of `lba` along the spiral.
#[cfg(test)]
pub fn lba_angle(lba: i32) -> f32 {
    let r = lba_radius(lba) as f64 * DISC_MM;
    let turns = (r - R0_MM) / PITCH_MM;
    (turns.fract() * std::f64::consts::TAU) as f32
}

// --------------------------------------------------------------- live ---

/// How a stretch of sectors read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sector {
    Clean,
    /// Needed re-reads but was recovered.
    ReRead,
    /// Unrecoverable / suspicious.
    Bad,
}

/// A trouble spot on the disc.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub lba: i32,
    pub kind: Sector,
    pub born: Instant,
}

/// Live state of one track.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackLive {
    /// Drive LBAs read for this track (job extent).
    pub first: i32,
    pub end: i32,
    /// Passes started so far (test, copy) and progress in the current one.
    pub passes_started: u8,
    pub frac: f32,
    pub done: bool,
    pub crc_test: Option<u32>,
    pub crc_copy: Option<u32>,
    /// Re-read events (retry batches) and suspicious positions.
    pub rereads: u32,
    pub suspicious: Vec<i32>,
    /// Trouble spots (LBA, kind).
    pub marks: Vec<(i32, Sector)>,
    /// Back-end lifecycle state and the latest result (CRCs, verdict).
    pub state: Option<TrackState>,
    pub result: Option<lime_rip::progress::TrackResult>,
}

/// Live progress of a rip, shared between the rip thread (writes) and the
/// UI (reads every frame).
#[derive(Clone, Debug)]
pub struct Live {
    pub started: Instant,
    /// Track being read (`None` before the first job / after the last).
    pub track: Option<u8>,
    pub pass: Option<Pass>,
    /// Passes per track (2 with test & copy).
    pub passes: u8,
    /// Read head position (LBA).
    pub lba: i32,
    /// Smoothed read speed (× realtime, already scaled for simulated drives).
    pub speed_x: f32,
    /// Sectors per second actually read (unscaled, for the time estimate).
    rate: f32,
    last: Option<(Instant, u64)>,
    pub done_sectors: u64,
    pub total_sectors: u64,
    pub tracks: BTreeMap<u8, TrackLive>,
    pub marks: Vec<Mark>,
    /// Read ranges [a, b) (merged).
    pub read: Vec<(i32, i32)>,
    pub retries: u32,
    pub c2: u32,
    pub suspicious: u32,
    pub finished: bool,
    /// Multiplier from measured to displayed speed (simulated drive).
    pub speed_scale: f32,
    /// The back end sends the rich stream (Plan / Sectors / Status):
    /// the coarse events are then only used for pass bookkeeping.
    pub rich: bool,
    /// Latest live status (read mode, C2, cache, ETA).
    pub status: Option<ReadStatus>,
    pub quality: Option<QualityScore>,
    pub extras: Vec<(ExtraKind, PathBuf)>,
    pub note: Option<String>,
    pub leadout: i32,
}

impl Live {
    /// `jobs` = (track, first LBA, end LBA) in rip order.
    pub fn new(jobs: &[(u8, i32, i32)], passes: u8, speed_scale: f32) -> Live {
        let passes = passes.max(1);
        let total: u64 = jobs.iter().map(|j| (j.2 - j.1).max(0) as u64).sum::<u64>() * passes as u64;
        Live {
            started: Instant::now(),
            track: None,
            pass: None,
            passes,
            lba: jobs.first().map(|j| j.1).unwrap_or(0),
            speed_x: 0.0,
            rate: 0.0,
            last: None,
            done_sectors: 0,
            total_sectors: total.max(1),
            tracks: jobs
                .iter()
                .map(|&(n, a, b)| {
                    (
                        n,
                        TrackLive {
                            first: a,
                            end: b,
                            passes_started: 0,
                            frac: 0.0,
                            done: false,
                            crc_test: None,
                            crc_copy: None,
                            rereads: 0,
                            suspicious: Vec::new(),
                            marks: Vec::new(),
                            state: None,
                            result: None,
                        },
                    )
                })
                .collect(),
            marks: Vec::new(),
            read: Vec::new(),
            retries: 0,
            c2: 0,
            suspicious: 0,
            finished: false,
            speed_scale,
            rich: false,
            status: None,
            quality: None,
            extras: Vec::new(),
            note: None,
            leadout: jobs.iter().map(|j| j.2).max().unwrap_or(1),
        }
    }

    /// The run plan (rich stream): physical job extents and the total.
    fn apply_plan(&mut self, p: &RipPlan) {
        self.rich = true;
        self.leadout = p.leadout;
        self.total_sectors = p.total_sectors.max(1);
        self.passes = p.jobs.iter().map(|j| j.passes.len()).max().unwrap_or(1).max(1) as u8;
        let old = std::mem::take(&mut self.tracks);
        for j in &p.jobs {
            let mut t = old.get(&j.track).cloned().unwrap_or(TrackLive {
                first: j.first_lba,
                end: j.end_lba,
                passes_started: 0,
                frac: 0.0,
                done: false,
                crc_test: None,
                crc_copy: None,
                rereads: 0,
                suspicious: Vec::new(),
                marks: Vec::new(),
                state: None,
                result: None,
            });
            t.first = j.first_lba;
            t.end = j.end_lba;
            self.tracks.insert(j.track, t);
        }
        if let Some(j) = p.jobs.first() {
            self.lba = j.first_lba;
        }
    }

    fn apply_status(&mut self, st: &ReadStatus) {
        self.lba = st.lba;
        self.track = Some(st.track);
        self.pass = Some(st.pass);
        self.speed_x = (st.speed_x as f32) * self.speed_scale;
        self.done_sectors = st.run_done;
        self.total_sectors = st.run_total.max(1);
        self.c2 = st.c2_errors as u32;
        self.retries = st.rereads as u32;
        self.suspicious = st.suspicious_sectors as u32;
        if let Some(t) = self.tracks.get_mut(&st.track) {
            t.frac = (st.job_done as f32 / st.job_total.max(1) as f32).clamp(0.0, 1.0);
        }
        self.status = Some(st.clone());
    }

    fn sectors_before(&self, track: u8) -> u64 {
        let mut n = 0u64;
        for (k, t) in &self.tracks {
            if *k == track {
                break;
            }
            n += (t.end - t.first).max(0) as u64 * self.passes as u64;
        }
        n
    }

    /// Feed one event of the current back end.
    pub fn apply(&mut self, e: &RipEvent, now: Instant) {
        match e {
            RipEvent::JobStarted { track, pass } => {
                self.track = Some(*track);
                self.pass = Some(*pass);
                self.last = None;
                if let Some(t) = self.tracks.get_mut(track) {
                    t.passes_started = t.passes_started.saturating_add(1);
                    t.frac = 0.0;
                    self.lba = t.first;
                }
            }
            RipEvent::Progress { .. } | RipEvent::Retrying { .. } | RipEvent::Suspicious { .. } if self.rich => {}
            RipEvent::Progress { track, sectors_done, sectors_total, .. } => {
                let before = self.sectors_before(*track);
                let Some(t) = self.tracks.get_mut(track) else { return };
                let span = (t.end - t.first).max(1) as u64;
                t.frac = (*sectors_done as f32 / (*sectors_total).max(1) as f32).clamp(0.0, 1.0);
                let lba = t.first + ((t.frac as f64) * span as f64).round() as i32;
                let pass_i = t.passes_started.saturating_sub(1) as u64;
                let first = t.first;
                self.lba = lba;
                let done = before + pass_i * span + (*sectors_done).min(span);
                self.add_read(first, lba);
                self.set_done(done, now);
            }
            RipEvent::Retrying { track, lba, .. } => {
                self.retries += 1;
                self.lba = *lba;
                if let Some(t) = self.tracks.get_mut(track) {
                    t.rereads += 1;
                }
                self.mark(*track, *lba, Sector::ReRead, now);
            }
            RipEvent::Suspicious { track, lba } => {
                self.suspicious += 1;
                if let Some(t) = self.tracks.get_mut(track) {
                    if !t.suspicious.iter().any(|x| (x - lba).abs() < 4) {
                        t.suspicious.push(*lba);
                    }
                }
                self.mark(*track, *lba, Sector::Bad, now);
            }
            RipEvent::JobFinished { track, pass, crc32 } => {
                if let Some(t) = self.tracks.get_mut(track) {
                    t.frac = 1.0;
                    match pass {
                        Pass::Test => t.crc_test = Some(*crc32),
                        _ => {
                            t.crc_copy = Some(*crc32);
                            t.done = true;
                        }
                    }
                    if self.passes == 1 {
                        t.done = true;
                    }
                    if t.done {
                        self.track = None;
                    }
                }
            }
            RipEvent::Finished => {
                self.finished = true;
                self.track = None;
            }
            RipEvent::Plan(p) => self.apply_plan(p),
            RipEvent::Status(st) => self.apply_status(st),
            RipEvent::Sectors(b) => {
                let kind = match b.status {
                    SectorStatus::Clean | SectorStatus::Missing => Sector::Clean,
                    SectorStatus::Recovered { .. } => Sector::ReRead,
                    _ => Sector::Bad,
                };
                if let (SectorStatus::Recovered { rereads } | SectorStatus::Suspicious { rereads }, Some(t)) = (b.status, self.tracks.get_mut(&b.track)) {
                    t.rereads += rereads;
                }
                if kind == Sector::Bad {
                    if let Some(t) = self.tracks.get_mut(&b.track) {
                        if !t.suspicious.iter().any(|x| (x - b.lba).abs() < 4) {
                            t.suspicious.push(b.lba);
                        }
                    }
                }
                self.apply_sectors(b.track, b.lba, b.count, kind, b.c2_errors, now);
            }
            RipEvent::TrackState { track, state } => {
                if let Some(t) = self.tracks.get_mut(track) {
                    if let TrackState::Done(_) = state {
                        t.done = true;
                        t.frac = 1.0;
                    }
                    t.state = Some(state.clone());
                }
            }
            RipEvent::TrackResult(r) => {
                if let Some(t) = self.tracks.get_mut(&r.track) {
                    t.crc_copy = r.copy_crc.or(t.crc_copy);
                    t.crc_test = r.test_crc.or(t.crc_test);
                    t.result = Some(r.clone());
                }
            }
            RipEvent::Quality(q) => self.quality = Some(q.clone()),
            RipEvent::ExtraFile { kind, path } => self.extras.push((*kind, path.clone())),
            RipEvent::Note(n) => self.note = Some(n.clone()),
            // FileWritten and whatever the back end adds later.
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    /// Per-sector-range results (the back end's richer stream): `count`
    /// sectors from `lba` read as `kind`, `c2` of them with C2 errors.
    pub fn apply_sectors(&mut self, track: u8, lba: i32, count: u32, kind: Sector, c2: u32, now: Instant) {
        self.c2 += c2;
        self.add_read(lba, lba + count as i32);
        if kind != Sector::Clean {
            self.mark(track, lba, kind, now);
        }
    }

    fn mark(&mut self, track: u8, lba: i32, kind: Sector, now: Instant) {
        if let Some(t) = self.tracks.get_mut(&track) {
            match t.marks.iter_mut().find(|m| (m.0 - lba).abs() < 4) {
                Some(m) => m.1 = m.1.max(kind),
                None => t.marks.push((lba, kind)),
            }
        }
        match self.marks.iter_mut().find(|m| (m.lba - lba).abs() < 4) {
            Some(m) => {
                if kind > m.kind {
                    m.kind = kind;
                    m.born = now;
                }
            }
            None => self.marks.push(Mark { lba, kind, born: now }),
        }
    }

    fn add_read(&mut self, a: i32, b: i32) {
        if b <= a {
            return;
        }
        self.read.push((a, b));
        self.read.sort_unstable();
        let mut out: Vec<(i32, i32)> = Vec::with_capacity(self.read.len());
        for &(x, y) in &self.read {
            match out.last_mut() {
                Some(l) if x <= l.1 + 1 => l.1 = l.1.max(y),
                _ => out.push((x, y)),
            }
        }
        self.read = out;
    }

    fn set_done(&mut self, done: u64, now: Instant) {
        let done = done.max(self.done_sectors);
        match self.last {
            Some((t, d)) => {
                let dt = (now - t).as_secs_f32();
                if dt >= 0.12 {
                    let inst = (done.saturating_sub(d)) as f32 / dt;
                    let k = 1.0 - (-dt / 1.2).exp();
                    self.rate += (inst - self.rate) * k;
                    self.last = Some((now, done));
                }
            }
            None => self.last = Some((now, done)),
        }
        self.done_sectors = done;
        self.speed_x = self.rate / 75.0 * self.speed_scale;
    }

    /// Overall progress 0..1.
    pub fn progress(&self) -> f32 {
        (self.done_sectors as f32 / self.total_sectors as f32).clamp(0.0, 1.0)
    }

    /// Estimated time left.
    pub fn remaining(&self) -> Option<Duration> {
        if let Some(e) = self.status.as_ref().and_then(|s| s.eta_secs) {
            return Some(Duration::from_secs_f64(e.max(0.0)));
        }
        if self.rate < 1.0 {
            return None;
        }
        let left = self.total_sectors.saturating_sub(self.done_sectors) as f32;
        Some(Duration::from_secs_f32(left / self.rate))
    }

    /// Overall progress of one track across its passes (0..1).
    pub fn track_progress(&self, track: u8) -> Option<f32> {
        let t = self.tracks.get(&track)?;
        if t.done {
            return Some(1.0);
        }
        if t.passes_started == 0 {
            return Some(0.0);
        }
        Some(((t.passes_started - 1) as f32 + t.frac) / self.passes as f32)
    }

    /// The sector strip of a track as `cells` cells: `None` = not read
    /// yet, else the worst result in the cell (current pass coverage).
    pub fn strip(&self, track: u8, cells: usize) -> Vec<Option<Sector>> {
        let mut out = vec![None; cells];
        let Some(t) = self.tracks.get(&track) else { return out };
        let span = (t.end - t.first).max(1) as f32;
        let covered = if t.done || t.passes_started > 1 { 1.0 } else { t.frac };
        let lit = (covered * cells as f32).ceil() as usize;
        for c in out.iter_mut().take(lit.min(cells)) {
            *c = Some(Sector::Clean);
        }
        for &(lba, kind) in &t.marks {
            let i = (((lba - t.first) as f32 / span) * cells as f32).floor().clamp(0.0, cells as f32 - 1.0) as usize;
            out[i] = Some(out[i].map_or(kind, |k| k.max(kind)));
        }
        out
    }

    /// Error meter 0..1 (re-reads and C2, logarithmic).
    pub fn error_level(&self) -> f32 {
        let n = self.retries as f32 + self.c2 as f32 * 0.25 + self.suspicious as f32 * 8.0;
        ((1.0 + n).ln() / (1.0 + 400f32).ln()).clamp(0.0, 1.0)
    }
}

// ------------------------------------------------------------- results --

/// AccurateRip verdict of one track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArState {
    Accurate(u32),
    Mismatch(u32),
    NotInDb,
    Unchecked,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackResult {
    pub ar: ArState,
    pub ctdb: Option<u32>,
    pub crc_copy: Option<u32>,
    pub crc_test: Option<u32>,
    pub rereads: u32,
    /// Suspicious positions as seconds into the track.
    pub suspicious_at: Vec<f32>,
    /// The back end's verdict.
    pub verdict: Option<TrackVerdict>,
}

impl TrackResult {
    pub fn copy_ok(&self) -> bool {
        self.suspicious_at.is_empty() && self.crc_test.is_none_or(|t| Some(t) == self.crc_copy)
    }

    pub fn accurate(&self) -> bool {
        matches!(self.ar, ArState::Accurate(_))
    }

    /// Whether the track should be ripped again.
    pub fn failed(&self) -> bool {
        match self.verdict {
            Some(v) => v.is_problem(),
            None => matches!(self.ar, ArState::Mismatch(_)) || !self.copy_ok(),
        }
    }

    /// Badge text ("Accurate (174)", "Re-read 3×, suspicious at 2:14").
    #[cfg(test)]
    pub fn badge(&self) -> String {
        self.badge_parts().join(", ")
    }

    /// The badge's facts, most important first (the view drops the later
    /// ones when the column is narrow).
    pub fn badge_parts(&self) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        match self.ar {
            ArState::Accurate(c) => parts.push(format!("Accurate ({c})")),
            ArState::Mismatch(_) if self.suspicious_at.is_empty() => parts.push("AccurateRip mismatch".into()),
            ArState::NotInDb if self.copy_ok() => parts.push(if self.crc_test.is_some() { "Copy OK".into() } else { "Ripped".into() }),
            _ => {}
        }
        if self.rereads > 0 && !matches!(self.ar, ArState::Accurate(_)) || (self.rereads > 0 && !self.suspicious_at.is_empty()) {
            parts.push(format!("Re-read {}\u{00d7}", self.rereads));
        }
        if let Some(s) = self.suspicious_at.first() {
            parts.push(format!("suspicious at {}", mmss(*s)));
        } else if self.crc_test.is_some_and(|t| Some(t) != self.crc_copy) {
            parts.push("test \u{2260} copy".into());
        }
        if parts.is_empty() {
            parts.push("Ripped".into());
        }
        parts
    }

    /// Small print under the badge (CRCs).
    pub fn crc_text(&self) -> String {
        match (self.crc_test, self.crc_copy) {
            (Some(t), Some(c)) if t == c => format!("CRC {c:08X} (test = copy)"),
            (Some(t), Some(c)) => format!("test {t:08X} \u{2260} copy {c:08X}"),
            (None, Some(c)) => format!("CRC {c:08X}"),
            _ => String::new(),
        }
    }
}

pub fn mmss(s: f32) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Verdicts of a finished rip per track, from the outcome and the live log.
pub fn track_results(o: &RipOutcome, live: &Live) -> BTreeMap<u8, TrackResult> {
    let mut out = BTreeMap::new();
    for t in &o.tracks {
        let ar = match &t.accuraterip {
            None => ArState::Unchecked,
            Some(r) => match r.status {
                ArStatus::Accurate => ArState::Accurate(r.confidence),
                ArStatus::NotAccurate => ArState::Mismatch(r.best_db_confidence),
                _ => ArState::NotInDb,
            },
        };
        let ctdb = match t.ctdb {
            Some(CtdbTrackStatus::Accurate { confidence }) => Some(confidence),
            _ => None,
        };
        let tl = live.tracks.get(&t.track);
        let f = o.files.iter().find(|f| f.track == t.track);
        let first = tl.map(|x| x.first).unwrap_or(0);
        let mut susp: Vec<f32> = tl.map(|x| x.suspicious.iter().map(|l| (l - first) as f32 / 75.0).collect()).unwrap_or_default();
        if susp.is_empty() {
            if let Some(f) = f {
                for s in &f.report.suspicious {
                    susp.push(((s.range.start - f.report.first_sample).max(0)) as f32 / 44_100.0);
                }
            }
        }
        out.insert(
            t.track,
            TrackResult {
                ar,
                ctdb,
                crc_copy: f.and_then(|f| f.copy.as_ref().map(|c| c.crc32)).or(Some(t.sums.crc32)),
                crc_test: f.and_then(|f| f.test.as_ref().map(|c| c.crc32)),
                rereads: tl.map(|x| x.rereads).unwrap_or(0),
                suspicious_at: susp,
                verdict: Some(t.verdict),
            },
        );
    }
    out
}

/// One row of the finished rip's problem list: a disc-wide note
/// (`track: None`) or a track's problem.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub track: Option<u8>,
    pub what: String,
    /// The rip may have errors (amber); otherwise a weaker setting.
    pub severe: bool,
}

/// The finished rip (summary line, problems, actions).
#[derive(Clone, Debug, PartialEq)]
pub struct Finish {
    pub accurate: usize,
    pub total: usize,
    pub verified: bool,
    pub score: u8,
    /// What went wrong, track problems first (rows of the problem list).
    pub problems: Vec<Problem>,

    pub took: Duration,
    pub folder: Option<PathBuf>,
    pub log: Option<PathBuf>,
    pub nfo: Option<PathBuf>,
    pub failed: Vec<u8>,
    pub added: Option<usize>,
    pub error: Option<String>,
}

impl Finish {
    /// Outcome for the status icon: 0 = all good, 1 = problems (or
    /// stopped), 2 = failed.
    pub fn level(&self) -> u8 {
        match &self.error {
            Some(e) if e.starts_with("Rip failed") => 2,
            Some(_) => 1,
            None if !self.failed.is_empty() || self.problems.iter().any(|p| p.severe) => 1,
            None => 0,
        }
    }

    pub fn headline(&self) -> String {
        if let Some(e) = &self.error {
            return e.clone();
        }
        if self.verified {
            format!("{}/{} accurately ripped", self.accurate, self.total)
        } else if self.failed.is_empty() {
            format!("{} tracks ripped", self.total)
        } else {
            format!("{}/{} ripped cleanly", self.total - self.failed.len(), self.total)
        }
    }
}

/// Rip quality 0–100 with the problems found (UI estimate until the back
/// end reports a score of its own). Counts the summary line already gives
/// (accuracy, re-reads) are not repeated as problems.
pub fn quality(results: &BTreeMap<u8, TrackResult>, mode: &str, offset_known: bool) -> (u8, Vec<Problem>) {
    let mut score: i32 = 100;
    let mut out: Vec<Problem> = Vec::new();
    let n = results.len().max(1);
    let mism = results.values().filter(|r| matches!(r.ar, ArState::Mismatch(_))).count();
    let unchecked = results.values().filter(|r| matches!(r.ar, ArState::NotInDb | ArState::Unchecked)).count();
    score -= 12 * mism as i32;
    if unchecked == n {
        score -= 15;
    }
    for (t, r) in results {
        let k = r.suspicious_at.len();
        if k > 0 {
            score -= 15 * k as i32;
            out.push(Problem { track: Some(*t), what: format!("{k} suspicious position{}", if k == 1 { "" } else { "s" }), severe: true });
        }
        if r.crc_test.is_some() && r.crc_test != r.crc_copy {
            score -= 20;
            out.push(Problem { track: Some(*t), what: "Test and copy CRCs differ".into(), severe: true });
        }
    }
    let rr: u32 = results.values().map(|r| r.rereads).sum();
    if rr > 0 {
        score -= (rr as i32 / 4).clamp(1, 12);
    }
    if mode == "burst" {
        score -= 10;
        out.push(Problem { track: None, what: "Burst mode (no secure reading)".into(), severe: false });
    }
    if !offset_known {
        score -= 8;
        out.push(Problem { track: None, what: "Drive read offset not set".into(), severe: false });
    }
    (score.clamp(0, 100) as u8, out)
}

/// The back end's score breakdown as problem rows (informational lines
/// such as edge samples or pre-emphasis stay in the log). Aggregates the
/// summary line counts itself (suspicious positions,
/// re-reads, database matches) are dropped; "track NN: ..." lines become
/// track rows.
pub fn problems_from(reasons: &[QualityReason]) -> Vec<Problem> {
    let mut tracks: Vec<Problem> = Vec::new();
    let mut disc: Vec<Problem> = Vec::new();
    for q in reasons {
        let t = q.text.trim();
        let l = t.to_ascii_lowercase();
        let track = l.strip_prefix("track ").and_then(|r| r.split_once(": ")).and_then(|(n, _)| n.trim().parse::<u8>().ok());
        if let Some(n) = track {
            let rest = t.split_once(": ").map_or(t, |x| x.1);
            tracks.push(Problem { track: Some(n), what: capital(rest), severe: true });
            continue;
        }
        let aggregate = l == "suspicious positions"
            || l == "test/copy crc mismatches"
            || l == "rip cancelled"
            || l.ends_with("needed re-reads (recovered)")
            || l.contains("not matching accuraterip")
            || l.contains("tracks verified")
            || l.starts_with("not verified against");
        if aggregate {
            continue;
        }
        // Informational lines (edge samples, pre-emphasis, recovered
        // re-reads) stay in the log.
        if q.severity != Severity::Info {
            disc.push(Problem { track: None, what: capital(t), severe: q.severity == Severity::Problem });
        }
    }
    tracks.sort_by_key(|p| p.track);
    tracks.extend(disc);
    tracks
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ------------------------------------------------------------ settings --

/// What happens when a disc is inserted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InsertAction {
    Nothing,
    #[default]
    Show,
    Rip,
}

/// Persisted CD import settings (`settings.json` › `rip`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RipSettings {
    pub insert: InsertAction,
    /// Eject when an automatic rip is done (batch ripping).
    pub eject_when_done: bool,
    /// Extra lossy / Apple copies next to the FLAC files.
    pub alac: bool,
    pub aac: bool,
    /// "secure" | "burst" | "paranoid"
    pub mode: String,
    pub test_and_copy: bool,
    /// Output root (empty = the first library folder).
    pub folder: String,
    /// File naming template (relative to the output root).
    pub template: String,
    pub cue: bool,
    pub log: bool,
    pub nfo: bool,
    pub sfv: bool,
    pub md5: bool,
    pub sha256: bool,
    pub cover_jpg: bool,
    pub replaygain: bool,
    pub into_library: bool,
    /// Drive setup card dismissed, per drive model.
    pub setup_done: Vec<String>,
}

impl Default for RipSettings {
    fn default() -> Self {
        RipSettings {
            insert: InsertAction::Show,
            eject_when_done: true,
            alac: false,
            aac: false,
            mode: "secure".into(),
            test_and_copy: true,
            folder: String::new(),
            template: DEFAULT_TEMPLATE.into(),
            cue: true,
            log: true,
            nfo: true,
            sfv: true,
            md5: false,
            sha256: false,
            cover_jpg: true,
            replaygain: true,
            into_library: true,
            setup_done: Vec::new(),
        }
    }
}

pub const DEFAULT_TEMPLATE: &str = "%albumartist%/%album%/%tracknumber% - %title%";

impl RipSettings {
    pub fn read_mode(&self) -> lime_rip::ReadMode {
        match self.mode.as_str() {
            "burst" => lime_rip::ReadMode::Burst,
            "paranoid" => lime_rip::ReadMode::Paranoid,
            _ => lime_rip::ReadMode::Secure,
        }
    }

    /// The file and album templates for the back end: the folder part of
    /// the naming template is the album folder.
    pub fn templates(&self) -> (String, String) {
        let t = if self.template.trim().is_empty() { DEFAULT_TEMPLATE } else { self.template.trim() };
        let t = t.replace('\\', "/");
        let dir = t.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
        let album = if dir.is_empty() { "%albumartist% - %album%".to_string() } else { format!("{dir}/%albumartist% - %album%") };
        (t, album)
    }

}

/// Key discs needed before an offset counts as confirmed (back end).
pub const CONFIRM_DISCS: usize = lime_rip::profile::KEY_DISCS_FOR_CONFIRMATION;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radius_is_physical() {
        assert!((lba_radius(0) - (25.0 / 60.0) as f32).abs() < 1e-4);
        // 74 minutes reach (almost) the edge, 20 minutes about 38 mm.
        let r74 = lba_radius(74 * 60 * 75) * 60.0;
        assert!((57.0..=58.6).contains(&r74), "{r74}");
        let r20 = lba_radius(20 * 60 * 75) * 60.0;
        assert!((36.5..=39.0).contains(&r20), "{r20}");
        // Monotonic, sub-linear.
        assert!(lba_radius(1000) < lba_radius(2000));
        let a = lba_angle(1234);
        assert!((0.0..std::f32::consts::TAU).contains(&a));
    }

    #[test]
    fn live_tracks_events() {
        let t0 = Instant::now();
        let mut l = Live::new(&[(1, 0, 1000), (2, 1000, 3000)], 2, 1.0);
        l.apply(&RipEvent::JobStarted { track: 1, pass: Pass::Test }, t0);
        l.apply(&RipEvent::Progress { track: 1, pass: Pass::Test, sectors_done: 500, sectors_total: 1000 }, t0);
        assert_eq!(l.lba, 500);
        assert_eq!(l.track_progress(1), Some(0.25));
        l.apply(&RipEvent::Retrying { track: 1, lba: 600, batch: 1 }, t0);
        l.apply(&RipEvent::Retrying { track: 1, lba: 601, batch: 2 }, t0);
        l.apply(&RipEvent::Suspicious { track: 1, lba: 601 }, t0);
        assert_eq!(l.marks.len(), 1, "nearby marks merge");
        assert_eq!(l.marks[0].kind, Sector::Bad);
        l.apply(&RipEvent::JobFinished { track: 1, pass: Pass::Test, crc32: 7 }, t0);
        l.apply(&RipEvent::JobStarted { track: 1, pass: Pass::Copy }, t0);
        l.apply(&RipEvent::JobFinished { track: 1, pass: Pass::Copy, crc32: 7 }, t0);
        assert_eq!(l.track_progress(1), Some(1.0));
        let s = l.strip(1, 10);
        assert_eq!(s[6], Some(Sector::Bad));
        assert_eq!(s[0], Some(Sector::Clean));
        assert_eq!(l.strip(2, 4), vec![None; 4]);
        assert_eq!(l.read, vec![(0, 500)]);
        l.apply(&RipEvent::Finished, t0);
        assert!(l.finished);
    }

    #[test]
    fn badges_and_quality() {
        let ok = TrackResult { ar: ArState::Accurate(174), ctdb: Some(31), crc_copy: Some(1), crc_test: Some(1), rereads: 0, suspicious_at: vec![], verdict: None };
        assert_eq!(ok.badge(), "Accurate (174)");
        let bad = TrackResult { ar: ArState::Mismatch(40), ctdb: None, crc_copy: Some(1), crc_test: Some(2), rereads: 3, suspicious_at: vec![134.0], verdict: None };
        assert_eq!(bad.badge(), "Re-read 3\u{00d7}, suspicious at 2:14");
        assert!(bad.failed() && !ok.failed());
        let mut m = BTreeMap::new();
        m.insert(1, ok.clone());
        let (s, why) = quality(&m, "secure", true);
        assert_eq!(s, 100, "{why:?}");
        assert!(why.is_empty());
        m.insert(2, bad);
        let (s2, why) = quality(&m, "secure", true);
        assert!(s2 < 70, "{s2}");
        assert_eq!(why[0], Problem { track: Some(2), what: "1 suspicious position".into(), severe: true });
    }

    #[test]
    fn problem_rows_from_the_score() {
        use lime_rip::quality::{QualityReason, Severity};
        let q = |points: i32, severity: Severity, text: &str| QualityReason { points, severity, text: text.into() };
        let rows = problems_from(&[
            q(-5, Severity::Setting, "read offset 0 and not confirmed by a database"),
            q(0, Severity::Problem, "track 09: 2 suspicious positions (2 unreadable)"),
            q(-50, Severity::Problem, "suspicious positions"),
            q(-6, Severity::Info, "3 tracks needed re-reads (recovered)"),
            q(-1, Severity::Info, "samples at the disc edge replaced by silence (no overread)"),
            q(0, Severity::Info, "all 9 tracks verified (AccurateRip + CTDB)"),
            q(-5, Severity::Problem, "CTDB: disc differs from the database"),
        ]);
        let got: Vec<(Option<u8>, &str)> = rows.iter().map(|p| (p.track, p.what.as_str())).collect();
        assert_eq!(got, vec![(Some(9), "2 suspicious positions (2 unreadable)"), (None, "Read offset 0 and not confirmed by a database"), (None, "CTDB: disc differs from the database")]);
        assert!(!rows[1].severe && rows[2].severe);
    }

    #[test]
    fn settings_templates_and_confirmations() {
        let mut s = RipSettings::default();
        assert_eq!(s.templates().1, "%albumartist%/%album%/%albumartist% - %album%");
        s.template = "%album%\\%tracknumber%".into();
        assert_eq!(s.templates(), ("%album%/%tracknumber%".into(), "%album%/%albumartist% - %album%".into()));
        let j = serde_json::to_string(&s).unwrap();
        let back: RipSettings = serde_json::from_str(&j).unwrap();
        assert_eq!(back, s);
        let d: RipSettings = serde_json::from_str(r#"{"insert":"rip"}"#).unwrap();
        assert_eq!(d.insert, InsertAction::Rip);
        assert!(d.cue && d.sfv && !d.md5);
    }
}
