//! Pre-gap / index / HTOA detection from the Q sub-channel (spec 02 §2).
//!
//! Uses only the "read" family: the Q frame of a sector is obtained together
//! with the sector (READ CD with sub-channel). For each track boundary the Q
//! of the sector just before index 01 tells whether a pre-gap exists; the
//! transition sector is then pinned by bisection. Note: the pre-gap relative
//! time counts down *to index 01*, so by itself it does not reveal where the
//! gap starts — bisection is always needed (the spec's shortcut is not
//! sound, see report). Index ≥ 2 positions are found the same way.

use serde::{Deserialize, Serialize};

use crate::drive::{valid_isrc, valid_mcn, CdDrive, DriveError, QData, QFrame};
use crate::toc::Toc;
use crate::RipError;

/// Index layout of one track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackIndices {
    pub track: u8,
    /// LBA of index 00 when the track has a pre-gap (for track 1: HTOA / the
    /// part of the pre-gap at LBA >= 0).
    pub pregap_start: Option<i32>,
    /// LBA of index 01 (from the TOC).
    pub index1: i32,
    /// Indices >= 2: (index number, LBA).
    pub extra: Vec<(u8, i32)>,
    pub isrc: Option<String>,
    /// Pre-emphasis flag from the TOC control bits or the Q sub-channel
    /// control nibble of the track (either source sets it).
    #[serde(default)]
    pub pre_emphasis: bool,
}

impl TrackIndices {
    /// Pre-gap length in sectors (0 if none).
    pub fn pregap_len(&self) -> i32 {
        self.pregap_start.map(|s| self.index1 - s).unwrap_or(0)
    }
    /// First LBA belonging to this track including its pre-gap.
    pub fn region_start(&self) -> i32 {
        self.pregap_start.unwrap_or(self.index1)
    }
}

/// Complete index layout of the audio tracks of a disc.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscLayout {
    pub tracks: Vec<TrackIndices>,
    pub mcn: Option<String>,
    /// Whether gaps were actually detected (false = TOC only).
    pub gaps_detected: bool,
}

impl DiscLayout {
    /// Layout from the TOC only (no gap detection): every track starts at
    /// index 01 except that track 1 starting after LBA 0 is recorded as HTOA.
    pub fn from_toc(toc: &Toc) -> DiscLayout {
        DiscLayout {
            tracks: toc
                .audio_tracks()
                .map(|t| TrackIndices {
                    track: t.number,
                    pregap_start: (toc.is_first_audio(t.number) && t.start > 0).then_some(0),
                    index1: t.start,
                    extra: Vec::new(),
                    isrc: None,
                    pre_emphasis: t.pre_emphasis,
                })
                .collect(),
            mcn: None,
            gaps_detected: false,
        }
    }

    pub fn track(&self, number: u8) -> Option<&TrackIndices> {
        self.tracks.iter().find(|t| t.track == number)
    }

    /// Hidden-track-one-audio length in sectors (track 1 index 00 at LBA >= 0).
    pub fn htoa_sectors(&self) -> i32 {
        self.tracks.first().map(|t| t.pregap_len()).unwrap_or(0)
    }

    /// Whether any audio track is pre-emphasised.
    pub fn any_pre_emphasis(&self) -> bool {
        self.tracks.iter().any(|t| t.pre_emphasis)
    }

    /// Track numbers flagged with pre-emphasis.
    pub fn pre_emphasis_tracks(&self) -> Vec<u8> {
        self.tracks.iter().filter(|t| t.pre_emphasis).map(|t| t.track).collect()
    }
}

/// Gap detection settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapOptions {
    /// Re-check each transition (accuracy "secure").
    pub verify: bool,
    /// Attempts per Q read before a neighbouring sector is tried.
    pub q_retries: u32,
    pub read_isrc: bool,
    pub read_mcn: bool,
    /// Read the Q control nibble of every track to catch pre-emphasis that
    /// is flagged in the sub-channel but not in the TOC.
    #[serde(default = "yes")]
    pub detect_pre_emphasis: bool,
    /// Scan raw Q frames (mode 2 / mode 3) for the MCN / ISRCs as well, not
    /// only when READ SUB-CHANNEL fails. Costs up to
    /// [`Q_SCAN_SECTORS`] sector reads per track.
    #[serde(default)]
    pub scan_q_for_codes: bool,
}

fn yes() -> bool {
    true
}

/// Sectors scanned per track when looking for mode-2/3 Q frames (the
/// standard requires at least one in every 100 frames).
pub const Q_SCAN_SECTORS: i32 = 200;

impl Default for GapOptions {
    fn default() -> Self {
        GapOptions {
            verify: true,
            q_retries: 4,
            read_isrc: true,
            read_mcn: true,
            detect_pre_emphasis: true,
            scan_q_for_codes: false,
        }
    }
}

/// Scan raw Q frames in `[from, to)` for mode-2 (MCN) / mode-3 (ISRC)
/// data; returns the first valid code of each kind.
pub fn scan_q_codes<D: CdDrive + ?Sized>(drive: &mut D, from: i32, to: i32) -> Result<(Option<String>, Option<String>), RipError> {
    let (mut mcn, mut isrc) = (None, None);
    for lba in from.max(0)..to {
        match drive.read_q(lba) {
            Ok(raw) => match QData::decode(&raw) {
                Some(QData::Mcn { mcn: m, .. }) if mcn.is_none() && valid_mcn(&m) => mcn = Some(m),
                Some(QData::Isrc { isrc: i, .. }) if isrc.is_none() && valid_isrc(&i) => isrc = Some(i),
                _ => {}
            },
            Err(DriveError::NoDisc) => return Err(DriveError::NoDisc.into()),
            Err(_) => {}
        }
        if mcn.is_some() && isrc.is_some() {
            break;
        }
    }
    Ok((mcn, isrc))
}

/// Q-channel control nibble of a track (first decodable frame of the first
/// few sectors after index 01, any Q mode).
fn track_control<D: CdDrive + ?Sized>(drive: &mut D, start: i32, end: i32) -> Option<u8> {
    for lba in start..(start + 8).min(end) {
        for _ in 0..2 {
            match drive.read_q(lba) {
                Ok(raw) => {
                    if let Some(q) = QData::decode(&raw) {
                        return Some(q.control());
                    }
                }
                Err(DriveError::NoDisc) => return None,
                Err(_) => {}
            }
        }
    }
    None
}

struct QReader<'a, D: CdDrive + ?Sized> {
    drive: &'a mut D,
    retries: u32,
}

impl<D: CdDrive + ?Sized> QReader<'_, D> {
    /// Valid Q at `lba`, retrying; `None` if never decodable.
    fn q(&mut self, lba: i32) -> Result<Option<QFrame>, RipError> {
        for _ in 0..self.retries.max(1) {
            match self.drive.read_q(lba) {
                Ok(raw) => {
                    if let Some(q) = QFrame::decode(&raw) {
                        // Some drives report Q of a neighbouring frame; trust only
                        // frames whose absolute time matches.
                        if q.lba() == lba {
                            return Ok(Some(q));
                        }
                    }
                }
                Err(DriveError::NoDisc) => return Err(DriveError::NoDisc.into()),
                Err(_) => {}
            }
        }
        Ok(None)
    }

    /// Q at `lba`, or at the nearest decodable neighbour within `[lo, hi]`.
    fn q_near(&mut self, lba: i32, lo: i32, hi: i32) -> Result<Option<QFrame>, RipError> {
        for d in 0..8 {
            for cand in [lba + d, lba - d] {
                if cand >= lo && cand <= hi {
                    if let Some(q) = self.q(cand)? {
                        return Ok(Some(q));
                    }
                }
            }
        }
        Ok(None)
    }

    /// First LBA in `(lo, hi]` where `pred` holds, given `!pred(lo)` and
    /// `pred(hi)` (bisection).
    fn bisect(&mut self, mut lo: i32, mut hi: i32, pred: &dyn Fn(&QFrame) -> bool) -> Result<i32, RipError> {
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            match self.q_near(mid, lo + 1, hi - 1)? {
                Some(q) => {
                    let at = q.lba();
                    if pred(&q) {
                        hi = at;
                    } else {
                        lo = at;
                    }
                }
                None => return Ok(hi), // cannot refine further
            }
        }
        Ok(hi)
    }
}

/// Detect pre-gaps, HTOA, indices, ISRCs and the MCN.
pub fn detect_layout<D: CdDrive + ?Sized>(drive: &mut D, toc: &Toc, opts: &GapOptions) -> Result<DiscLayout, RipError> {
    let mut layout = DiscLayout::from_toc(toc);
    layout.gaps_detected = true;
    let audio: Vec<_> = toc.audio_tracks().cloned().collect();
    {
        let mut qr = QReader { drive: &mut *drive, retries: opts.q_retries };
        for (k, t) in audio.iter().enumerate() {
            let n = t.number;
            let s = t.start;
            // Pre-gap detection.
            let pregap = if k == 0 {
                if s > 0 {
                    match qr.q(0)? {
                        Some(q) if q.track == n && q.index == 0 => Some(0),
                        Some(_) => {
                            // Index 00 starts later than LBA 0 (unusual); bisect.
                            match qr.q_near(s - 1, 0, s - 1)? {
                                Some(q) if q.track == n && q.index == 0 => {
                                    Some(qr.bisect(0, q.lba(), &|q| q.track == n && q.index == 0)?)
                                }
                                _ => None,
                            }
                        }
                        None => Some(0),
                    }
                } else {
                    None
                }
            } else {
                let prev_start = audio[k - 1].start;
                match qr.q_near(s - 1, prev_start + 1, s - 1)? {
                    Some(q) if q.track == n && q.index == 0 => {
                        let is_gap = |q: &QFrame| q.track == n && q.index == 0;
                        let mut g = qr.bisect(prev_start, q.lba(), &is_gap)?;
                        if opts.verify {
                            // Confirm the transition on both sides; redo once if not.
                            let ok_after = qr.q(g)?.map(|q| is_gap(&q)).unwrap_or(true);
                            let ok_before = qr.q(g - 1)?.map(|q| !is_gap(&q)).unwrap_or(true);
                            if !(ok_after && ok_before) {
                                g = qr.bisect(prev_start, s - 1, &is_gap)?;
                            }
                        }
                        Some(g)
                    }
                    _ => None,
                }
            };
            layout.tracks[k].pregap_start = pregap;
        }

        // Index >= 2 detection: look at the last sector of each track proper.
        for k in 0..audio.len() {
            let n = audio[k].number;
            let s = audio[k].start;
            let end = match layout.tracks.get(k + 1) {
                Some(next) => next.region_start(),
                None => toc.track_end(n).unwrap_or(toc.leadout),
            };
            if end - s < 2 {
                continue;
            }
            let Some(last) = qr.q_near(end - 1, s, end - 1)? else { continue };
            if last.track != n || last.index < 2 {
                continue;
            }
            let mut extra = Vec::new();
            let mut lo = s;
            for idx in 2..=last.index {
                let pos = qr.bisect(lo, last.lba(), &|q| q.track == n && q.index >= idx)?;
                extra.push((idx, pos));
                lo = pos;
            }
            layout.tracks[k].extra = extra;
        }
    }

    if opts.detect_pre_emphasis {
        for t in layout.tracks.iter_mut() {
            let end = toc.track_end(t.track).unwrap_or(toc.leadout);
            if let Some(c) = track_control(drive, t.index1, end) {
                t.pre_emphasis |= c & 0x01 != 0;
            }
        }
    }
    if opts.read_isrc {
        for t in layout.tracks.iter_mut() {
            let r = drive.read_isrc(t.track);
            let cmd_failed = r.is_err();
            t.isrc = r.ok().flatten().filter(|s| valid_isrc(s));
            if t.isrc.is_none() && (cmd_failed || opts.scan_q_for_codes) {
                let end = toc.track_end(t.track).unwrap_or(toc.leadout);
                t.isrc = scan_q_codes(drive, t.index1, (t.index1 + Q_SCAN_SECTORS).min(end))?.1;
            }
        }
    }
    if opts.read_mcn {
        let r = drive.read_mcn();
        let cmd_failed = r.is_err();
        layout.mcn = r.ok().flatten().filter(|s| valid_mcn(s));
        if layout.mcn.is_none() && (cmd_failed || opts.scan_q_for_codes) {
            if let Some(first) = layout.tracks.first().map(|t| t.index1) {
                layout.mcn = scan_q_codes(drive, first, (first + Q_SCAN_SECTORS).min(toc.audio_leadout()))?.0;
            }
        }
    }
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
    use crate::toc::TocTrack;

    pub(crate) fn gap_disc() -> SimDisc {
        let toc = Toc::new(
            vec![TocTrack::audio(1, 33), TocTrack::audio(2, 300), TocTrack::audio(3, 520), TocTrack::audio(4, 700)],
            1000,
        )
        .unwrap();
        let mut d = SimDisc::generated(toc, 77);
        d.pregaps.insert(2, 150); // 150-sector gap
        d.pregaps.insert(4, 699); // 1-sector gap
        d.extra_indices.insert(3, vec![(2, 600), (3, 650)]);
        d.isrc.insert(2, "USRC17607839".into());
        d.isrc.insert(3, "000000000000".into());
        d.mcn = Some("0724384260927".into());
        d
    }

    #[test]
    fn detects_gaps_indices_htoa() {
        let mut cfg = SimConfig::default();
        cfg.bad_q.extend([225, 150, 149, 610]);
        let mut drive = SimulatedDrive::new(gap_disc(), cfg);
        let toc = drive.read_toc().unwrap();
        let layout = detect_layout(&mut drive, &toc, &GapOptions::default()).unwrap();
        let t: Vec<_> = layout.tracks.iter().map(|t| (t.track, t.pregap_start, t.extra.clone())).collect();
        assert_eq!(
            t,
            vec![
                (1, Some(0), vec![]),
                (2, Some(150), vec![]),
                (3, None, vec![(2, 600), (3, 650)]),
                (4, Some(699), vec![]),
            ]
        );
        assert_eq!(layout.htoa_sectors(), 33);
        assert_eq!(layout.tracks[1].isrc.as_deref(), Some("USRC17607839"));
        assert_eq!(layout.tracks[2].isrc, None, "all-zero ISRC is absent");
        assert_eq!(layout.mcn.as_deref(), Some("0724384260927"));
        assert!(drive.stats.q_reads < 200, "bisection is cheap: {}", drive.stats.q_reads);
    }
}
