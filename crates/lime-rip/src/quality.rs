//! Rip quality score (0 to 100) with reasons, in the spirit of the log
//! checkers people run over secure-ripping logs.
//!
//! The score has two parts:
//!
//! * Track problems. Every track gets its own score (100 minus its
//!   deductions: suspicious or unreadable positions, test/copy CRC
//!   mismatches, AccurateRip/CTDB mismatches, re-reads, timing problems).
//!   The disc's track part is 75% the length-weighted mean of those scores
//!   plus 25% the worst track, so one bad track out of twelve costs a
//!   bounded amount while a disc with several bad tracks drops far.
//! * Disc deductions for settings that weaken the guarantees (burst mode,
//!   no cache defeat, no offset, C2-only reading, no gap detection, no
//!   test & copy, no database check), capped at [`SETTINGS_CAP`] in total.
//!   Database confirmation of every track halves most of them because it
//!   proves the result independently.
//!
//! The reasons' points always add up to `score - 100`.

use serde::{Deserialize, Serialize};

use crate::log::{LogSuspicious, LogTrack, RipLog};
use crate::verify::accuraterip::ArStatus;
use crate::verify::ctdb::{CtdbStatus, CtdbTrackStatus};

/// How serious a deduction is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    /// Informational (0 points or a bonus note).
    Info,
    /// A setting that weakens the rip's guarantees.
    Setting,
    /// The rip has (possible) errors.
    Problem,
}

/// One line of the score breakdown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QualityReason {
    /// Points deducted (≤ 0); 0 for notes.
    pub points: i32,
    pub severity: Severity,
    pub text: String,
}

/// Score and breakdown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QualityScore {
    /// 0 to 100.
    pub score: u8,
    /// "Excellent" (≥ 95), "Good" (≥ 85), "Fair" (≥ 70), "Poor".
    pub grade: String,
    pub reasons: Vec<QualityReason>,
}

impl QualityScore {
    pub fn grade_for(score: u8) -> &'static str {
        match score {
            95..=100 => "Excellent",
            85..=94 => "Good",
            70..=84 => "Fair",
            _ => "Poor",
        }
    }

    /// `"92/100 (Good)"`.
    pub fn label(&self) -> String {
        format!("{}/100 ({})", self.score, self.grade)
    }
}


/// Most points the settings deductions can take together.
pub const SETTINGS_CAP: i32 = 35;

/// Weight of the length-weighted mean in the track part (the rest is the
/// worst track).
const MEAN_WEIGHT: f64 = 0.75;

// Per-track deduction categories.
const C_SUSP: usize = 0;
const C_CRC: usize = 1;
const C_DB: usize = 2;
const C_REREAD: usize = 3;
const C_TIMING: usize = 4;
const CATS: usize = 5;

/// One track's problems.
struct TrackEval {
    weight: f64,
    /// Deductions by category (before the 100 cap).
    ded: [f64; CATS],
}

impl TrackEval {
    fn deficit(&self) -> f64 {
        self.ded.iter().sum::<f64>().min(100.0)
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Score a rip log (works on loaded logs too).
pub fn score(log: &RipLog) -> QualityScore {
    let s = &log.settings;
    let m = &log.summary;

    if m.cancelled {
        return QualityScore {
            score: 0,
            grade: "Poor".into(),
            reasons: vec![QualityReason { points: -100, severity: Severity::Problem, text: "rip cancelled".into() }],
        };
    }

    let mut r: Vec<QualityReason> = Vec::new();
    if s.test_only {
        r_push(&mut r, 0, Severity::Info, "test only, no files were written".into());
    }

    let tracks: Vec<&LogTrack> = log.tracks.iter().filter(|t| t.track > 0).collect();
    let n = tracks.len();

    // Verification status.
    let ar_ok = |t: &LogTrack| t.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::Accurate);
    let ctdb_ok = |t: &LogTrack| matches!(t.ctdb, Some(CtdbTrackStatus::Accurate { .. }));
    let verified = |t: &LogTrack| ar_ok(t) || ctdb_ok(t);
    let mismatched = |t: &LogTrack| {
        !verified(t)
            && (t.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::NotAccurate)
                || matches!(t.ctdb, Some(CtdbTrackStatus::Differs)))
    };
    let ar_checked = m.ar_accurate + m.ar_not_accurate + m.ar_not_present + m.ar_not_fully_ripped;
    let ctdb_verified = matches!(m.ctdb, Some(CtdbStatus::Verified { .. }));
    let verified_tracks = tracks.iter().filter(|t| verified(t)).count();
    let all_verified = n > 0 && verified_tracks == n;

    // ---------------------------------------------------------- tracks --

    // Track lengths from the TOC (equal weights when it is missing).
    let len_of = |no: u8| {
        log.toc
            .iter()
            .find(|row| row.track == no && !row.data)
            .map(|row| f64::from((row.end_sector - row.start_sector + 1).max(1)))
            .unwrap_or(1.0)
    };
    let total_len: f64 = tracks.iter().map(|t| len_of(t.track)).sum::<f64>().max(1.0);

    // Single-file rips record suspicious positions on the image; map them
    // to tracks through the TOC.
    let image_start = log.toc.iter().filter(|row| !row.data).map(|row| row.start_sector).min();
    let track_at = |sample: i64| -> Option<u8> {
        let sector = i64::from(image_start?) + sample.max(0) / 588;
        log.toc
            .iter()
            .find(|row| !row.data && sector >= i64::from(row.start_sector) && sector <= i64::from(row.end_sector))
            .map(|row| row.track)
            .filter(|no| tracks.iter().any(|t| t.track == *no))
    };
    let mut image_susp: Vec<(u8, &LogSuspicious)> = Vec::new();
    let mut image_unmapped: Vec<&LogSuspicious> = Vec::new();
    if let Some(img) = &log.image {
        for x in &img.suspicious {
            match track_at(x.start) {
                Some(no) => image_susp.push((no, x)),
                None => image_unmapped.push(x),
            }
        }
    }

    let mut evals: Vec<TrackEval> = Vec::new();
    let mut counts = [0usize; CATS];
    for t in &tracks {
        let mut e = TrackEval { weight: len_of(t.track) / total_len, ded: [0.0; CATS] };
        let susp: Vec<&LogSuspicious> =
            t.suspicious.iter().chain(image_susp.iter().filter(|(no, _)| *no == t.track).map(|(_, x)| *x)).collect();
        let ok = verified(t);
        // A database match proves the audio, so read problems count half.
        let proven = if ok { 0.5 } else { 1.0 };
        let unreadable = susp.iter().filter(|x| x.unreadable).count();
        let suspicious = susp.len() - unreadable;
        if !susp.is_empty() {
            let d = if unreadable > 0 {
                70.0 + 10.0 * (unreadable - 1) as f64 + 5.0 * suspicious as f64
            } else {
                (35.0 + 10.0 * (suspicious - 1) as f64).min(60.0)
            };
            e.ded[C_SUSP] = d.min(100.0) * proven;
            counts[C_SUSP] += 1;
            r_push(
                &mut r,
                0,
                Severity::Problem,
                format!(
                    "track {:02}: {} suspicious position{}{}{}",
                    t.track,
                    susp.len(),
                    plural(susp.len()),
                    if unreadable > 0 { format!(" ({unreadable} unreadable)") } else { String::new() },
                    if ok { ", but the track matches AccurateRip/CTDB" } else { "" }
                ),
            );
        }
        if t.crcs.matches() == Some(false) {
            e.ded[C_CRC] = 40.0 * proven;
            counts[C_CRC] += 1;
            r_push(&mut r, 0, Severity::Problem, format!("track {:02}: test and copy CRCs differ", t.track));
        }
        if mismatched(t) {
            e.ded[C_DB] = 50.0;
            counts[C_DB] += 1;
            r_push(&mut r, 0, Severity::Problem, format!("track {:02}: not matching AccurateRip/CTDB", t.track));
        }
        if t.quality_percent > 0.0 && t.quality_percent < 99.95 && susp.is_empty() {
            e.ded[C_REREAD] = 5.0;
            counts[C_REREAD] += 1;
        }
        if t.timing_problems > 0 {
            e.ded[C_TIMING] = 10.0;
            counts[C_TIMING] += t.timing_problems;
        }
        evals.push(e);
    }

    // Track part: 75% length-weighted mean, 25% worst track. Each track's
    // share is split over its categories in proportion.
    let worst = evals
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.deficit().total_cmp(&b.1.deficit()).then(b.0.cmp(&a.0)))
        .map(|(i, _)| i);
    let mut cat_pts = [0.0f64; CATS];
    for (i, e) in evals.iter().enumerate() {
        let d = e.deficit();
        let raw: f64 = e.ded.iter().sum();
        if d <= 0.0 || raw <= 0.0 {
            continue;
        }
        let share = MEAN_WEIGHT * e.weight * d + if Some(i) == worst { (1.0 - MEAN_WEIGHT) * d } else { 0.0 };
        for (p, k) in cat_pts.iter_mut().zip(e.ded) {
            *p += share * k / raw;
        }
    }
    // Round so the category points add up to the rounded total.
    let target = cat_pts.iter().sum::<f64>().round() as i32;
    let mut rounded: [i32; CATS] = cat_pts.map(|p| p.round() as i32);
    let diff = target - rounded.iter().sum::<i32>();
    if diff != 0 {
        let k = (0..CATS).max_by(|a, b| cat_pts[*a].total_cmp(&cat_pts[*b])).unwrap_or(0);
        rounded[k] += diff;
    }
    if counts[C_SUSP] > 0 {
        r_push(&mut r, -rounded[C_SUSP], Severity::Problem, "suspicious positions".into());
    }
    if counts[C_CRC] > 0 {
        r_push(&mut r, -rounded[C_CRC], Severity::Problem, "test/copy CRC mismatches".into());
    }
    if counts[C_DB] > 0 {
        let k = counts[C_DB];
        r_push(&mut r, -rounded[C_DB], Severity::Problem, format!("{k} track{} not matching AccurateRip/CTDB", plural(k)));
    }
    if counts[C_REREAD] > 0 {
        let k = counts[C_REREAD];
        r_push(&mut r, -rounded[C_REREAD], Severity::Info, format!("{k} track{} needed re-reads (recovered)", plural(k)));
    }
    if counts[C_TIMING] > 0 {
        let k = counts[C_TIMING];
        r_push(&mut r, -rounded[C_TIMING], Severity::Problem, format!("{k} timing problem{} in burst mode", plural(k)));
    }

    // ------------------------------------------------------------ disc --

    // Image-wide problems that cannot be placed on a track.
    if let Some(img) = &log.image {
        if !image_unmapped.is_empty() {
            let k = image_unmapped.len();
            let unreadable = image_unmapped.iter().filter(|x| x.unreadable).count();
            r_push(
                &mut r,
                -((10 * unreadable + 5 * (k - unreadable)).min(30) as i32),
                Severity::Problem,
                format!(
                    "image: {k} suspicious position{}{}",
                    plural(k),
                    if unreadable > 0 { format!(" ({unreadable} unreadable)") } else { String::new() }
                ),
            );
        }
        if img.crcs.matches() == Some(false) {
            r_push(&mut r, if all_verified { -5 } else { -15 }, Severity::Problem, "image: test and copy CRCs differ".into());
        }
    }
    if matches!(m.ctdb, Some(CtdbStatus::Differs { .. })) && !all_verified && counts[C_DB] == 0 {
        r_push(&mut r, -5, Severity::Problem, "CTDB: disc differs from the database".into());
    }

    // Settings, capped at SETTINGS_CAP together.
    let soften = |p: i32| if all_verified { (p + 1) / 2 } else { p };
    let mut budget = SETTINGS_CAP;
    let mut setting = |r: &mut Vec<QualityReason>, p: i32, severity: Severity, text: String| {
        let p = p.min(budget);
        budget -= p;
        r_push(r, -p, severity, text);
    };
    let mode = s.read_mode.to_ascii_lowercase();
    if mode.starts_with("burst") {
        setting(&mut r, soften(25), Severity::Setting, "burst mode (no secure reading)".into());
    } else {
        if !s.defeat_cache {
            setting(&mut r, soften(10), Severity::Setting, "audio cache not defeated".into());
        }
        if s.use_c2 {
            setting(&mut r, soften(5), Severity::Setting, "C2 pointers used instead of double reads".into());
        }
    }
    if !s.test_and_copy && !s.test_only && !all_verified {
        setting(&mut r, 5, Severity::Setting, "no test & copy (and not every track verified by a database)".into());
    }
    if s.read_offset == 0 && verified_tracks == 0 {
        setting(&mut r, 5, Severity::Setting, "read offset 0 and not confirmed by a database".into());
    }
    if s.gap_detection.starts_with("none") {
        setting(&mut r, soften(4), Severity::Setting, "gaps not detected".into());
    }
    if !s.overread_leadin_leadout && tracks.iter().any(|t| t.missing_samples > 0 || t.silence_filled_samples > 0) {
        setting(&mut r, 1, Severity::Info, "samples at the disc edge replaced by silence (no overread)".into());
    }

    // Databases.
    if all_verified {
        let names = match (m.ar_accurate > 0, ctdb_verified || m.ctdb_tracks_accurate > 0) {
            (true, true) => "AccurateRip + CTDB",
            (true, false) => "AccurateRip",
            (false, true) => "CTDB",
            (false, false) => "",
        };
        r_push(&mut r, 0, Severity::Info, format!("all {n} tracks verified ({names})"));
    } else if ar_checked == 0 && !ctdb_verified && m.ctdb_tracks_accurate == 0 {
        setting(&mut r, 8, Severity::Setting, "not verified against AccurateRip or CTDB".into());
    } else if verified_tracks < n && counts[C_DB] == 0 {
        setting(&mut r, 3, Severity::Info, format!("{verified_tracks} of {n} tracks verified (others not in the databases)"));
    }
    if tracks.iter().any(|t| t.pre_emphasis) {
        r_push(
            &mut r,
            0,
            Severity::Info,
            if log.output.deemphasized { "pre-emphasis removed on encode" } else { "pre-emphasised tracks (flagged in tags)" }.into(),
        );
    }

    let total: i32 = r.iter().map(|x| x.points).sum();
    let score = (100 + total).clamp(0, 100) as u8;
    QualityScore { score, grade: QualityScore::grade_for(score).into(), reasons: r }
}

fn r_push(r: &mut Vec<QualityReason>, points: i32, severity: Severity, text: String) {
    r.push(QualityReason { points: points.min(0), severity, text });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{LogCrcs, LogSettings, LogTocRow};
    use crate::verify::accuraterip::ArTrackResult;

    fn ar(status: ArStatus) -> ArTrackResult {
        ArTrackResult {
            status,
            confidence: 5,
            matched_v1: true,
            matched_v2: false,
            v1_confidence: 5,
            v2_confidence: 0,
            total_db_confidence: 5,
            best_db_confidence: 5,
            best_db_crc: None,
            own_v1: 0,
            own_v2: 0,
        }
    }

    /// Clean secure rip of `n` tracks of roughly 4 minutes (lengths vary),
    /// every track matching AccurateRip.
    fn disc(n: u8) -> RipLog {
        let mut l = RipLog {
            settings: LogSettings {
                read_mode: "Secure (double read + compare)".into(),
                defeat_cache: true,
                read_offset: 6,
                test_and_copy: true,
                gap_detection: "Q sub-channel".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut start = 0;
        for no in 1..=n {
            let len = 15_000 + 1_500 * i32::from(no % 5);
            l.toc.push(LogTocRow { track: no, start_sector: start, end_sector: start + len - 1, data: false });
            start += len;
            l.tracks.push(LogTrack {
                track: no,
                quality_percent: 100.0,
                crcs: LogCrcs { test: Some(1), copy: Some(1), ..Default::default() },
                accuraterip: Some(ar(ArStatus::Accurate)),
                ..Default::default()
            });
        }
        l.summary.ar_accurate = u32::from(n);
        l
    }

    fn no_db(l: &mut RipLog) {
        for t in &mut l.tracks {
            t.accuraterip = None;
        }
        l.summary.ar_accurate = 0;
    }

    fn mismatch(l: &mut RipLog, i: usize) {
        l.tracks[i].accuraterip.as_mut().unwrap().status = ArStatus::NotAccurate;
        l.summary.ar_accurate -= 1;
        l.summary.ar_not_accurate += 1;
    }

    fn unreadable(l: &mut RipLog, i: usize) {
        l.tracks[i].suspicious.push(LogSuspicious { start: 1000, end: 1588, retry_batches: 5, unreadable: true });
        l.tracks[i].quality_percent = 97.0;
    }

    fn scenarios() -> Vec<(&'static str, RipLog, u8, u8)> {
        let mut v = Vec::new();

        v.push(("clean, AccurateRip match", disc(12), 100, 100));

        let mut l = disc(12);
        no_db(&mut l);
        v.push(("clean, no database data", l, 88, 94));

        let mut l = disc(12);
        mismatch(&mut l, 4);
        v.push(("1 of 12 not matching", l, 80, 90));

        let mut l = disc(12);
        mismatch(&mut l, 4);
        unreadable(&mut l, 4);
        v.push(("1 of 12 unreadable and not matching", l, 60, 75));

        let mut l = disc(12);
        no_db(&mut l);
        unreadable(&mut l, 4);
        v.push(("1 of 12 unreadable, no database data", l, 65, 80));

        let mut l = disc(12);
        for i in [1, 3, 5, 7] {
            mismatch(&mut l, i);
            unreadable(&mut l, i);
        }
        v.push(("4 of 12 unreadable", l, 30, 60));

        let mut l = disc(12);
        for i in 0..12 {
            mismatch(&mut l, i);
            unreadable(&mut l, i);
        }
        v.push(("every track unreadable", l, 0, 10));

        let mut l = disc(12);
        l.tracks[2].suspicious.push(LogSuspicious { start: 0, end: 588, retry_batches: 3, unreadable: false });
        l.tracks[2].quality_percent = 99.0;
        v.push(("suspicious but AccurateRip match", l, 90, 99));

        let mut l = disc(12);
        l.tracks[6].crcs.copy = Some(2);
        mismatch(&mut l, 6);
        v.push(("1 of 12 CRC mismatch and not matching", l, 70, 85));

        let mut l = disc(12);
        l.tracks[3].quality_percent = 99.5;
        v.push(("1 recovered re-read", l, 97, 100));

        let mut l = disc(12);
        l.settings.read_mode = "Burst".into();
        v.push(("burst, all tracks match", l, 85, 90));

        let mut l = disc(12);
        no_db(&mut l);
        l.settings.read_mode = "Burst".into();
        l.settings.test_and_copy = false;
        v.push(("burst, no test & copy, no database", l, 60, 70));

        let mut l = disc(12);
        no_db(&mut l);
        l.settings.read_mode = "Burst".into();
        l.settings.test_and_copy = false;
        l.settings.read_offset = 0;
        l.settings.gap_detection = "none".into();
        v.push(("every weak setting (capped)", l, 65, 65));

        let mut l = disc(12);
        no_db(&mut l);
        l.settings.defeat_cache = false;
        v.push(("secure, cache not defeated, no database", l, 80, 84));

        let mut l = disc(1);
        mismatch(&mut l, 0);
        unreadable(&mut l, 0);
        v.push(("single track unreadable", l, 0, 10));

        v
    }

    #[test]
    fn score_ranges() {
        let mut failed = Vec::new();
        for (name, log, lo, hi) in scenarios() {
            let q = score(&log);
            let sum: i32 = q.reasons.iter().map(|r| r.points).sum();
            assert_eq!(i32::from(q.score), (100 + sum).max(0), "{name}: reasons do not add up: {q:#?}");
            assert_eq!(q.grade, QualityScore::grade_for(q.score), "{name}");
            if q.score < lo || q.score > hi {
                failed.push(format!("{name}: {} not in {lo}..={hi}\n{:#?}", q.score, q.reasons));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    }

    #[test]
    fn longer_tracks_weigh_more() {
        let mut short = disc(12);
        let mut long = disc(12);
        // Track 5 (index 4) is the shortest, track 4 (index 3) the longest.
        mismatch(&mut short, 4);
        mismatch(&mut long, 3);
        assert!(score(&long).score < score(&short).score);
    }

    #[test]
    fn reasons_name_the_track() {
        let mut l = disc(12);
        mismatch(&mut l, 1);
        unreadable(&mut l, 1);
        let q = score(&l);
        assert!(q.reasons.iter().any(|r| r.text == "track 02: 1 suspicious position (1 unreadable)"), "{q:#?}");
        assert!(q.reasons.iter().any(|r| r.text == "track 02: not matching AccurateRip/CTDB"), "{q:#?}");
        assert!(q.reasons.iter().any(|r| r.text == "1 track not matching AccurateRip/CTDB" && r.points < 0));
    }

    #[test]
    fn image_positions_map_to_tracks() {
        let mut l = disc(12);
        mismatch(&mut l, 2);
        // Sample offset inside track 3.
        let s3 = i64::from(l.toc[2].start_sector) * 588 + 10_000;
        l.image = Some(LogTrack {
            suspicious: vec![LogSuspicious { start: s3, end: s3 + 588, retry_batches: 5, unreadable: true }],
            ..Default::default()
        });
        let q = score(&l);
        assert!(q.reasons.iter().any(|r| r.text.starts_with("track 03: 1 suspicious position")), "{q:#?}");
    }

    #[test]
    fn cancelled_scores_zero() {
        let mut l = disc(3);
        l.summary.cancelled = true;
        assert_eq!(score(&l).score, 0);
    }
}
