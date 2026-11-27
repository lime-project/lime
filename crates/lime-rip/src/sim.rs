//! A simulated CD drive for tests and dry runs.
//!
//! Models: read offset, lead-in/lead-out overread capability, an audio cache
//! (optionally ignoring FUA flushes), jitter (non-accurate stream), sectors
//! that read inconsistently (with or without C2 reporting), unreadable sectors,
//! Q sub-channel with pre-gaps / indices / HTOA, bad Q CRCs, MCN, ISRC and
//! CD-Text, and per-read latency so that timing-based cache detection can be
//! exercised.
//!
//! Disc extras for the newer features: pre-emphasis flagged only in the Q
//! sub-channel ([`SimDisc::q_pre_emphasis`]), mode-2/3 Q frames carrying the
//! MCN / ISRCs ([`SimConfig::q_code_frames`]) with READ SUB-CHANNEL
//! optionally unsupported, pre-emphasised audio ([`SimDisc::emphasize_track`]),
//! scratches ([`SimConfig::scratch`]) and a [`DiscChanger`] that serves a
//! queue of discs for batch-mode tests.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::Duration;

use crate::drive::{feature, AudioRead, CdDrive, DriveCapabilities, DriveError, DriveFeatures, DriveInfo, QData, QFrame, ReadSpeed};
use crate::toc::{Toc, BYTES_PER_SAMPLE, BYTES_PER_SECTOR, C2_BYTES_PER_SECTOR, LEAD_IN_FRAMES, SAMPLES_PER_SECTOR};
use crate::util::XorShift;

/// Extra sectors of "true" audio stored before LBA 0 and after the lead-out.
pub const SIM_PAD_SECTORS: i32 = 10;

/// The simulated pressing.
#[derive(Clone, Debug)]
pub struct SimDisc {
    pub toc: Toc,
    /// True audio for LBA `[-SIM_PAD_SECTORS, leadout + SIM_PAD_SECTORS)`.
    pub audio: Vec<u8>,
    /// Pre-gap start (index 00) per track, when the track has one.
    pub pregaps: BTreeMap<u8, i32>,
    /// Additional indices (`>= 2`) per track: (index, lba).
    pub extra_indices: BTreeMap<u8, Vec<(u8, i32)>>,
    pub mcn: Option<String>,
    pub isrc: BTreeMap<u8, String>,
    pub cd_text: Option<Vec<u8>>,
    /// Tracks whose Q sub-channel control nibble has the pre-emphasis bit
    /// set although the TOC entry does not.
    pub q_pre_emphasis: BTreeSet<u8>,
}

impl SimDisc {
    /// Disc whose audio is a deterministic pseudo-random signal (silent in the
    /// pad areas).
    pub fn generated(toc: Toc, seed: u64) -> SimDisc {
        let total = (toc.leadout + 2 * SIM_PAD_SECTORS) as usize * BYTES_PER_SECTOR;
        let mut audio = vec![0u8; total];
        let mut rng = XorShift::new(seed);
        let pad = SIM_PAD_SECTORS as usize * BYTES_PER_SECTOR;
        for chunk in audio[pad..total - pad].chunks_exact_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        SimDisc {
            toc,
            audio,
            pregaps: BTreeMap::new(),
            extra_indices: BTreeMap::new(),
            mcn: None,
            isrc: BTreeMap::new(),
            cd_text: None,
            q_pre_emphasis: BTreeSet::new(),
        }
    }

    /// Run the true audio of `track` through a 50/15 µs pre-emphasis filter
    /// (as a mastering pre-emphasis would) and set the TOC flag, so that
    /// de-emphasis can be checked against the original signal.
    pub fn emphasize_track(mut self, track: u8) -> SimDisc {
        let Some(t) = self.toc.track(track).cloned() else { return self };
        let end = self.toc.track_end(track).unwrap_or(self.toc.leadout);
        let a = (t.start + SIM_PAD_SECTORS) as usize * BYTES_PER_SECTOR;
        let b = (end + SIM_PAD_SECTORS) as usize * BYTES_PER_SECTOR;
        crate::dsp::PreEmphasis::new().process_bytes(&mut self.audio[a..b]);
        if let Some(tt) = self.toc.tracks.iter_mut().find(|x| x.number == track) {
            tt.pre_emphasis = true;
        }
        self
    }

    /// Scale the audio of `track` to a quieter level (factor 0..1), e.g. to
    /// give ReplayGain something to measure.
    pub fn scale_track(mut self, track: u8, factor: f64) -> SimDisc {
        let Some(t) = self.toc.track(track).cloned() else { return self };
        let end = self.toc.track_end(track).unwrap_or(self.toc.leadout);
        let a = (t.start + SIM_PAD_SECTORS) as usize * BYTES_PER_SECTOR;
        let b = (end + SIM_PAD_SECTORS) as usize * BYTES_PER_SECTOR;
        for c in self.audio[a..b].chunks_exact_mut(2) {
            let v = (i16::from_le_bytes([c[0], c[1]]) as f64 * factor).round() as i16;
            c.copy_from_slice(&v.to_le_bytes());
        }
        self
    }

    /// Replace the audio in `[from_lba, to_lba)` with digital silence.
    pub fn silence(mut self, from_lba: i32, to_lba: i32) -> SimDisc {
        let a = (from_lba + SIM_PAD_SECTORS).max(0) as usize * BYTES_PER_SECTOR;
        let b = ((to_lba + SIM_PAD_SECTORS).max(0) as usize * BYTES_PER_SECTOR).min(self.audio.len());
        if a < b {
            self.audio[a..b].fill(0);
        }
        self
    }

    /// Fill the lead-in/lead-out pads with non-silent audio (so overread is
    /// observable).
    pub fn with_noisy_pads(mut self, seed: u64) -> SimDisc {
        let mut rng = XorShift::new(seed);
        let pad = SIM_PAD_SECTORS as usize * BYTES_PER_SECTOR;
        let len = self.audio.len();
        let (head, rest) = self.audio.split_at_mut(pad);
        let tail_start = len - 2 * pad;
        for b in head.iter_mut().chain(rest[tail_start..].iter_mut()) {
            *b = rng.next_u64() as u8;
        }
        self
    }

    /// Byte slice of true audio for absolute sample positions `[a, b)`
    /// (positions relative to LBA 0); zeros outside the stored area.
    pub fn true_samples(&self, a: i64, b: i64) -> Vec<u8> {
        let mut out = vec![0u8; ((b - a).max(0) as usize) * BYTES_PER_SAMPLE];
        let base = -(SIM_PAD_SECTORS as i64) * SAMPLES_PER_SECTOR as i64;
        let stored = (self.audio.len() / BYTES_PER_SAMPLE) as i64;
        let lo = a.max(base);
        let hi = b.min(base + stored);
        if lo < hi {
            let src = ((lo - base) as usize * 4)..((hi - base) as usize * 4);
            let dst = ((lo - a) as usize * 4)..((hi - a) as usize * 4);
            out[dst].copy_from_slice(&self.audio[src]);
        }
        out
    }

    /// (track, index, index-01 LBA, region start) for an LBA.
    fn position(&self, lba: i32) -> (u8, u8, i32) {
        let audio_tracks: Vec<_> = self.toc.tracks.iter().collect();
        let mut current = audio_tracks[0];
        for t in &audio_tracks {
            let region_start = self.pregaps.get(&t.number).copied().unwrap_or(t.start);
            if lba >= region_start {
                current = t;
            }
        }
        let mut index = if lba < current.start { 0 } else { 1 };
        if let Some(extra) = self.extra_indices.get(&current.number) {
            for &(i, l) in extra {
                if lba >= l {
                    index = i;
                }
            }
        }
        (current.number, index, current.start)
    }

    /// Q control nibble of a track (TOC control plus Q-only pre-emphasis).
    pub fn q_control(&self, track: u8) -> u8 {
        self.toc.track(track).map(|t| t.control()).unwrap_or(0) | (self.q_pre_emphasis.contains(&track) as u8)
    }

    /// Raw Q as recorded, including mode-2 (MCN, at `lba % 100 == 37`) and
    /// mode-3 (ISRC, at `lba % 100 == 71`) frames when `code_frames` is set.
    pub fn raw_q(&self, lba: i32, code_frames: bool) -> [u8; 12] {
        let pos = self.q_frame(lba);
        let aframe = ((lba + LEAD_IN_FRAMES) % 75) as u8;
        if code_frames && pos.index > 0 {
            if lba.rem_euclid(100) == 37 {
                if let Some(m) = &self.mcn {
                    return QData::encode_mcn(pos.control, m, aframe);
                }
            }
            if lba.rem_euclid(100) == 71 {
                if let Some(i) = self.isrc.get(&pos.track) {
                    return QData::encode_isrc(pos.control, i, aframe);
                }
            }
        }
        pos.encode()
    }

    /// Q frame as recorded for `lba`.
    pub fn q_frame(&self, lba: i32) -> QFrame {
        let (track, index, start) = self.position(lba);
        let control = self.q_control(track);
        QFrame {
            control,
            track,
            index,
            relative: if index == 0 { start - lba } else { lba - start },
            absolute: lba + LEAD_IN_FRAMES,
        }
    }
}

/// Behaviour of a defective sector.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SectorFault {
    /// The drive returns a read error every time.
    Unreadable,
    /// Each read returns corrupted data with the given probability; when
    /// `c2` is true the drive flags the corrupted bytes via C2.
    Flaky { error_probability: f64, c2: bool },
    /// Always returns the same wrong data (undetectable), never flagged.
    Consistent,
}

/// Simulated drive behaviour.
#[derive(Clone, Debug)]
pub struct SimConfig {
    pub info: DriveInfo,
    /// The drive's read offset correction in samples: a read of LBA `L`
    /// returns true samples starting at `L × 588 − read_offset`.
    pub read_offset: i32,
    pub can_overread_leadin: bool,
    pub can_overread_leadout: bool,
    /// Cache size in sectors (0 = no audio cache).
    pub cache_sectors: usize,
    /// Whether a FUA flush empties the cache.
    pub honours_fua: bool,
    /// Probability that an (uncached) read call is shifted by jitter.
    pub jitter_probability: f64,
    pub jitter_max_samples: i32,
    pub c2_supported: bool,
    pub faults: BTreeMap<i32, SectorFault>,
    /// LBAs whose Q sub-channel has a broken CRC on every other read.
    pub bad_q: BTreeSet<i32>,
    /// Delay for each read call that touches uncached sectors.
    pub uncached_read_delay: Duration,
    pub seed: u64,
    /// READ SUB-CHANNEL (MCN / ISRC) is implemented; when false those
    /// commands fail and the codes must be found in raw Q frames.
    pub subchannel_commands: bool,
    /// Raw Q includes mode-2 / mode-3 frames (see [`SimDisc::raw_q`]).
    pub q_code_frames: bool,
    /// Reported maximum read speed (kB/s).
    pub max_read_kbs: u16,
}

impl SimConfig {
    /// Add a scratch centred on `center` spanning `len` sectors: the inner
    /// third is unreadable when `severe`, otherwise very flaky; the rest
    /// reads wrong with decreasing probability towards the edges (C2 flags
    /// reported as the drive would).
    pub fn scratch(mut self, center: i32, len: i32, severe: bool) -> SimConfig {
        let half = (len / 2).max(1);
        for d in -half..=half {
            let lba = center + d;
            let dist = d.unsigned_abs() as f64 / half as f64;
            let fault = if severe && dist < 1.0 / 3.0 {
                SectorFault::Unreadable
            } else if dist < 1.0 / 3.0 {
                SectorFault::Flaky { error_probability: 0.95, c2: true }
            } else {
                SectorFault::Flaky { error_probability: 0.6 * (1.0 - dist) + 0.05, c2: true }
            };
            self.faults.insert(lba, fault);
        }
        self
    }
}

impl Default for SimConfig {
    fn default() -> Self {
        SimConfig {
            info: DriveInfo {
                vendor: "LIMESIM".into(),
                product: "Virtual CD".into(),
                revision: "1.0".into(),
                path: "sim:0".into(),
            },
            read_offset: 0,
            can_overread_leadin: false,
            can_overread_leadout: false,
            cache_sectors: 0,
            honours_fua: true,
            jitter_probability: 0.0,
            jitter_max_samples: 0,
            c2_supported: true,
            faults: BTreeMap::new(),
            bad_q: BTreeSet::new(),
            uncached_read_delay: Duration::ZERO,
            seed: 1,
            subchannel_commands: true,
            q_code_frames: false,
            max_read_kbs: 7056,
        }
    }
}

/// Counters for assertions in tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimStats {
    pub read_calls: u64,
    pub sectors_read: u64,
    pub cache_hits: u64,
    pub flushes: u64,
    pub q_reads: u64,
    pub speed_changes: u64,
    pub ejected: bool,
}

/// The simulated drive.
pub struct SimulatedDrive {
    pub disc: Option<SimDisc>,
    pub config: SimConfig,
    pub stats: SimStats,
    rng: XorShift,
    cache: HashMap<i32, (Vec<u8>, Vec<u8>)>,
    cache_order: VecDeque<i32>,
    q_toggle: HashMap<i32, bool>,
}

impl SimulatedDrive {
    pub fn new(disc: SimDisc, config: SimConfig) -> Self {
        let rng = XorShift::new(config.seed);
        SimulatedDrive {
            disc: Some(disc),
            config,
            stats: SimStats::default(),
            rng,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            q_toggle: HashMap::new(),
        }
    }

    fn disc(&self) -> Result<&SimDisc, DriveError> {
        self.disc.as_ref().ok_or(DriveError::NoDisc)
    }

    /// Fresh (uncached) read of one sector with a jitter shift applied.
    fn fresh_sector(&mut self, lba: i32, shift: i32) -> Result<(Vec<u8>, Vec<u8>), DriveError> {
        let disc = self.disc()?;
        let start = lba as i64 * SAMPLES_PER_SECTOR as i64 - self.config.read_offset as i64 + shift as i64;
        let mut data = disc.true_samples(start, start + SAMPLES_PER_SECTOR as i64);
        let mut c2 = vec![0u8; C2_BYTES_PER_SECTOR];
        match self.config.faults.get(&lba).copied() {
            Some(SectorFault::Unreadable) => return Err(DriveError::Unreadable { lba }),
            Some(SectorFault::Flaky { error_probability, c2: report }) => {
                if self.rng.next_f64() < error_probability {
                    // Corrupt a handful of bytes.
                    for _ in 0..8 {
                        let pos = self.rng.below(BYTES_PER_SECTOR as u64) as usize;
                        data[pos] ^= (self.rng.below(255) + 1) as u8;
                        if report {
                            c2[pos / 8] |= 0x80 >> (pos % 8);
                        }
                    }
                }
            }
            Some(SectorFault::Consistent) => {
                for b in data.iter_mut().step_by(97) {
                    *b ^= 0x5A;
                }
            }
            None => {}
        }
        Ok((data, c2))
    }
}

impl CdDrive for SimulatedDrive {
    fn info(&self) -> DriveInfo {
        self.config.info.clone()
    }

    fn capabilities(&mut self) -> Result<DriveCapabilities, DriveError> {
        Ok(DriveCapabilities {
            cdda_supported: true,
            accurate_stream: self.config.jitter_probability == 0.0,
            c2_pointers: self.config.c2_supported,
            isrc: true,
            upc: true,
            buffer_kib: Some((self.config.cache_sectors * BYTES_PER_SECTOR / 1024) as u32),
            max_read_kbs: Some(self.config.max_read_kbs),
            current_read_kbs: Some(self.config.max_read_kbs),
        })
    }

    fn features(&mut self) -> Result<DriveFeatures, DriveError> {
        let mut codes = vec![feature::REMOVABLE_MEDIUM, feature::MULTI_READ, feature::CD_READ, feature::POWER_MANAGEMENT];
        codes.push(feature::REAL_TIME_STREAMING);
        Ok(DriveFeatures { current_profile: 0x0008, codes, cd_read_c2: self.config.c2_supported, cd_read_cd_text: true })
    }

    fn media_ready(&mut self) -> Result<bool, DriveError> {
        Ok(self.disc.is_some())
    }

    fn read_toc(&mut self) -> Result<Toc, DriveError> {
        Ok(self.disc()?.toc.clone())
    }

    fn read_audio(&mut self, lba: i32, count: u32, with_c2: bool) -> Result<AudioRead, DriveError> {
        let leadout = self.disc()?.toc.leadout;
        if with_c2 && !self.config.c2_supported {
            return Err(DriveError::Unsupported("C2 error pointers"));
        }
        let end = lba + count as i32;
        if (lba < 0 && !self.config.can_overread_leadin) || lba < -SIM_PAD_SECTORS {
            return Err(DriveError::OutOfRange(lba));
        }
        if (end > leadout && !self.config.can_overread_leadout) || end > leadout + SIM_PAD_SECTORS {
            return Err(DriveError::OutOfRange(end - 1));
        }
        self.stats.read_calls += 1;
        self.stats.sectors_read += count as u64;

        let shift = if self.config.jitter_probability > 0.0 && self.rng.next_f64() < self.config.jitter_probability {
            let m = self.config.jitter_max_samples.max(1) as u64;
            let mag = self.rng.below(m) as i32 + 1;
            if self.rng.below(2) == 0 { mag } else { -mag }
        } else {
            0
        };

        let mut data = Vec::with_capacity(count as usize * BYTES_PER_SECTOR);
        let mut c2 = Vec::with_capacity(count as usize * C2_BYTES_PER_SECTOR);
        let mut touched_media = false;
        for l in lba..end {
            let entry = if let Some(hit) = self.cache.get(&l) {
                self.stats.cache_hits += 1;
                hit.clone()
            } else {
                touched_media = true;
                let fresh = self.fresh_sector(l, shift)?;
                if self.config.cache_sectors > 0 {
                    self.cache.insert(l, fresh.clone());
                    self.cache_order.push_back(l);
                    while self.cache_order.len() > self.config.cache_sectors {
                        if let Some(old) = self.cache_order.pop_front() {
                            self.cache.remove(&old);
                        }
                    }
                }
                fresh
            };
            data.extend_from_slice(&entry.0);
            c2.extend_from_slice(&entry.1);
        }
        if touched_media && !self.config.uncached_read_delay.is_zero() {
            std::thread::sleep(self.config.uncached_read_delay);
        }
        Ok(AudioRead { data, c2: with_c2.then_some(c2) })
    }

    fn read_q(&mut self, lba: i32) -> Result<[u8; 12], DriveError> {
        self.stats.q_reads += 1;
        let disc = self.disc()?;
        if lba < 0 || lba >= disc.toc.leadout {
            return Err(DriveError::OutOfRange(lba));
        }
        let mut raw = disc.raw_q(lba, self.config.q_code_frames);
        if self.config.bad_q.contains(&lba) {
            let t = self.q_toggle.entry(lba).or_insert(false);
            *t = !*t;
            if *t {
                raw[10] ^= 0xFF;
            }
        }
        Ok(raw)
    }

    fn read_mcn(&mut self) -> Result<Option<String>, DriveError> {
        if !self.config.subchannel_commands {
            return Err(DriveError::Unsupported("READ SUB-CHANNEL"));
        }
        Ok(self.disc()?.mcn.clone())
    }

    fn read_isrc(&mut self, track: u8) -> Result<Option<String>, DriveError> {
        if !self.config.subchannel_commands {
            return Err(DriveError::Unsupported("READ SUB-CHANNEL"));
        }
        Ok(self.disc()?.isrc.get(&track).cloned())
    }

    fn read_cd_text(&mut self) -> Result<Option<Vec<u8>>, DriveError> {
        Ok(self.disc()?.cd_text.clone())
    }

    fn flush_cache(&mut self, _lba: i32) -> Result<(), DriveError> {
        self.stats.flushes += 1;
        if self.config.honours_fua {
            self.cache.clear();
            self.cache_order.clear();
        }
        Ok(())
    }

    fn set_read_speed(&mut self, _speed: ReadSpeed) -> Result<(), DriveError> {
        self.stats.speed_changes += 1;
        Ok(())
    }

    fn eject(&mut self) -> Result<(), DriveError> {
        self.stats.ejected = true;
        Ok(())
    }
}

/// A simulated disc changer for batch tests: [`DiscChanger::next_disc`]
/// loads the next queued disc into a fresh [`SimulatedDrive`] (same
/// config), `None` when the queue is empty.
pub struct DiscChanger {
    pub config: SimConfig,
    pub queue: VecDeque<SimDisc>,
    /// Discs handed out so far.
    pub loaded: usize,
    /// Number of ejects seen (via [`DiscChanger::eject`]).
    pub ejects: usize,
}

impl DiscChanger {
    pub fn new(config: SimConfig, discs: impl IntoIterator<Item = SimDisc>) -> DiscChanger {
        DiscChanger { config, queue: discs.into_iter().collect(), loaded: 0, ejects: 0 }
    }

    pub fn next_disc(&mut self) -> Option<SimulatedDrive> {
        let d = self.queue.pop_front()?;
        self.loaded += 1;
        let mut cfg = self.config.clone();
        cfg.seed = cfg.seed.wrapping_add(self.loaded as u64);
        Some(SimulatedDrive::new(d, cfg))
    }

    pub fn eject(&mut self, mut drive: SimulatedDrive) {
        let _ = drive.eject();
        drive.disc = None;
        self.ejects += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toc::TocTrack;

    fn disc() -> SimDisc {
        SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 50)], 100).unwrap(), 9)
    }

    #[test]
    fn offset_shifts_data() {
        let d = disc();
        let expected = d.true_samples(10 * 588 - 30, 11 * 588 - 30);
        let mut drive = SimulatedDrive::new(d, SimConfig { read_offset: 30, ..Default::default() });
        let r = drive.read_audio(10, 1, false).unwrap();
        assert_eq!(r.data, expected);
    }

    #[test]
    fn cache_returns_stale_until_flushed() {
        let mut faults = BTreeMap::new();
        faults.insert(5, SectorFault::Flaky { error_probability: 1.0, c2: false });
        let mut drive = SimulatedDrive::new(
            disc(),
            SimConfig { cache_sectors: 64, faults, ..Default::default() },
        );
        let a = drive.read_audio(5, 1, false).unwrap();
        let b = drive.read_audio(5, 1, false).unwrap();
        assert_eq!(a, b, "cached re-read hides the fault");
        drive.flush_cache(5).unwrap();
        let c = drive.read_audio(5, 1, false).unwrap();
        assert_ne!(a, c);
    }

    #[test]
    fn q_code_frames_and_scratch() {
        let mut d = disc();
        d.mcn = Some("0724384260927".into());
        d.isrc.insert(2, "USRC17607839".into());
        d.q_pre_emphasis.insert(2);
        let cfg = SimConfig { q_code_frames: true, subchannel_commands: false, ..Default::default() }.scratch(30, 9, true);
        let mut drive = SimulatedDrive::new(d, cfg);
        assert!(drive.read_mcn().is_err());
        assert_eq!(QData::decode(&drive.read_q(37).unwrap()), Some(QData::Mcn { control: 0, mcn: "0724384260927".into() }));
        assert_eq!(QData::decode(&drive.read_q(71).unwrap()), Some(QData::Isrc { control: 1, isrc: "USRC17607839".into() }));
        assert_eq!(drive.config.faults.get(&30), Some(&SectorFault::Unreadable));
        assert!(drive.read_audio(30, 1, false).is_err());
        assert_eq!(drive.config.faults.len(), 9);
    }

    #[test]
    fn leadout_overread_flag() {
        let mut drive = SimulatedDrive::new(disc(), SimConfig::default());
        assert!(drive.read_audio(99, 2, false).is_err());
        drive.config.can_overread_leadout = true;
        assert!(drive.read_audio(99, 2, false).is_ok());
    }
}
