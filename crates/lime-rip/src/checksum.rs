//! Streaming checksums computed in the write path (spec 01 §9, spec 03 §2.4).
//!
//! One [`TrackChecksummer`] pass yields: CRC-32 of the PCM, CRC-32 skipping
//! zero 16-bit words ("without null samples"), peak level, AccurateRip v1 and
//! v2 track CRCs (with first/last-track edge exclusion) and the AccurateRip
//! sector-450 offset-finding CRC.

use serde::{Deserialize, Serialize};

use crate::toc::SAMPLES_PER_SECTOR;

const fn make_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = make_crc_table();

/// Streaming reflected CRC-32 (IEEE 802.3, poly 0xEDB88320).
#[derive(Clone, Debug)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Crc32 { state: 0xFFFF_FFFF }
    }
}

impl Crc32 {
    pub fn new() -> Self {
        Self::default()
    }
    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut c = self.state;
        for &b in bytes {
            c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.state = c;
    }
    #[inline]
    fn update_byte(&mut self, b: u8) {
        self.state = CRC_TABLE[((self.state ^ b as u32) & 0xFF) as usize] ^ (self.state >> 8);
    }
    pub fn finish(&self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

/// One-shot CRC-32.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(bytes);
    c.finish()
}

/// Number of samples excluded from AccurateRip at the start of the first track.
pub const AR_SKIP_FIRST: u64 = 5 * SAMPLES_PER_SECTOR as u64 - 1;
/// Number of samples excluded from AccurateRip at the end of the last track.
pub const AR_SKIP_LAST: u64 = 5 * SAMPLES_PER_SECTOR as u64;
/// Sector index (from track start) used for the offset-finding CRC.
pub const AR_OFFSET_SECTOR: u64 = 450;

/// Final checksum values for one track/range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackChecksums {
    /// Samples (stereo frames) actually fed.
    pub samples: u64,
    /// Samples the range should contain.
    pub expected_samples: u64,
    pub crc32: u32,
    pub crc32_no_null: u32,
    /// Max |sample| over all 16-bit values (−32768 counted as 32767).
    pub peak: u16,
    pub accuraterip_v1: u32,
    pub accuraterip_v2: u32,
    /// CRC of sector 450 (v1-style, multiplier restarting at 1) when the track
    /// is long enough (multiplier base confirmed, spec 03 §2.5).
    pub accuraterip_offset_crc: Option<u32>,
}

impl TrackChecksums {
    /// Whether every expected sample was seen (required for AccurateRip).
    pub fn complete(&self) -> bool {
        self.samples == self.expected_samples
    }
    /// Peak as a percentage of full scale.
    pub fn peak_percent(&self) -> f64 {
        self.peak as f64 * 100.0 / 32767.0
    }
}

/// Streaming checksum state for one track or range.
#[derive(Clone, Debug)]
pub struct TrackChecksummer {
    crc: Crc32,
    crc_nn: Crc32,
    peak: u16,
    ar_v1: u32,
    ar_v2: u32,
    ar450: u32,
    /// 1-based position of the next sample.
    pos: u64,
    expected: u64,
    ar_from: u64,
    ar_to: u64,
    pending: [u8; 4],
    pending_len: usize,
}

impl TrackChecksummer {
    /// `expected_samples` is the track length; `first`/`last` select the
    /// AccurateRip edge exclusions (both for a one-track disc).
    pub fn new(expected_samples: u64, first: bool, last: bool) -> Self {
        TrackChecksummer {
            crc: Crc32::new(),
            crc_nn: Crc32::new(),
            peak: 0,
            ar_v1: 0,
            ar_v2: 0,
            ar450: 0,
            pos: 1,
            expected: expected_samples,
            ar_from: if first { AR_SKIP_FIRST + 1 } else { 1 },
            ar_to: if last { expected_samples.saturating_sub(AR_SKIP_LAST) } else { expected_samples },
            pending: [0; 4],
            pending_len: 0,
        }
    }

    /// Feed little-endian interleaved 16-bit stereo PCM (any chunking).
    pub fn update(&mut self, mut bytes: &[u8]) {
        if self.pending_len > 0 {
            while self.pending_len < 4 && !bytes.is_empty() {
                self.pending[self.pending_len] = bytes[0];
                self.pending_len += 1;
                bytes = &bytes[1..];
            }
            if self.pending_len < 4 {
                return;
            }
            let p = self.pending;
            self.sample(&p);
            self.pending_len = 0;
        }
        let whole = bytes.len() / 4 * 4;
        for s in bytes[..whole].chunks_exact(4) {
            self.sample(s);
        }
        for &b in &bytes[whole..] {
            self.pending[self.pending_len] = b;
            self.pending_len += 1;
        }
    }

    #[inline]
    fn sample(&mut self, s: &[u8]) {
        self.crc.update(s);
        let l = i16::from_le_bytes([s[0], s[1]]);
        let r = i16::from_le_bytes([s[2], s[3]]);
        if l != 0 {
            self.crc_nn.update_byte(s[0]);
            self.crc_nn.update_byte(s[1]);
        }
        if r != 0 {
            self.crc_nn.update_byte(s[2]);
            self.crc_nn.update_byte(s[3]);
        }
        let pk = |v: i16| -> u16 { if v == i16::MIN { 32767 } else { v.unsigned_abs() } };
        self.peak = self.peak.max(pk(l)).max(pk(r));

        let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let i = self.pos;
        if i >= self.ar_from && i <= self.ar_to {
            let prod = (i & 0xFFFF_FFFF) * v as u64;
            self.ar_v1 = self.ar_v1.wrapping_add(prod as u32);
            self.ar_v2 = self.ar_v2.wrapping_add(prod as u32).wrapping_add((prod >> 32) as u32);
        }
        let sector_start = AR_OFFSET_SECTOR * SAMPLES_PER_SECTOR as u64;
        if i > sector_start && i <= sector_start + SAMPLES_PER_SECTOR as u64 {
            let k = i - sector_start;
            self.ar450 = self.ar450.wrapping_add((k as u32).wrapping_mul(v));
        }
        self.pos += 1;
    }

    pub fn finish(&self) -> TrackChecksums {
        let samples = self.pos - 1;
        TrackChecksums {
            samples,
            expected_samples: self.expected,
            crc32: self.crc.finish(),
            crc32_no_null: self.crc_nn.finish(),
            peak: self.peak,
            accuraterip_v1: self.ar_v1,
            accuraterip_v2: self.ar_v2,
            accuraterip_offset_crc: (samples >= (AR_OFFSET_SECTOR + 1) * SAMPLES_PER_SECTOR as u64)
                .then_some(self.ar450),
        }
    }
}

/// AccurateRip offset-finding CRC of one sector's worth of samples (v1 style,
/// multiplier 1..=588). Assumption flagged `[V]` in spec 03 §2.5.
pub fn accuraterip_sector_crc(sector: &[u8]) -> u32 {
    sector
        .chunks_exact(4)
        .enumerate()
        .fold(0u32, |acc, (k, s)| {
            let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            acc.wrapping_add((k as u32 + 1).wrapping_mul(v))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[(i16, i16)]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|(l, r)| l.to_le_bytes().into_iter().chain(r.to_le_bytes()))
            .collect()
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn null_words_skipped_per_channel() {
        let a = pcm(&[(0, 5), (7, 0), (0, 0)]);
        let mut c = TrackChecksummer::new(3, false, false);
        c.update(&a);
        let r = c.finish();
        // Only the non-zero words 5 and 7 are fed.
        let mut want = Vec::new();
        want.extend_from_slice(&5i16.to_le_bytes());
        want.extend_from_slice(&7i16.to_le_bytes());
        assert_eq!(r.crc32_no_null, crc32(&want));
        assert_eq!(r.crc32, crc32(&a));
        // Leading/trailing silence doesn't change the no-null CRC.
        let b = pcm(&[(0, 0), (0, 5), (7, 0)]);
        let mut c2 = TrackChecksummer::new(3, false, false);
        c2.update(&b);
        assert_eq!(c2.finish().crc32_no_null, r.crc32_no_null);
    }

    #[test]
    fn peak_counts_min_as_max() {
        let mut c = TrackChecksummer::new(2, false, false);
        c.update(&pcm(&[(i16::MIN, 3), (100, -200)]));
        assert_eq!(c.finish().peak, 32767);
    }

    #[test]
    fn chunking_independent() {
        let data: Vec<u8> = (0..4000u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut a = TrackChecksummer::new(1000, true, true);
        a.update(&data);
        let mut b = TrackChecksummer::new(1000, true, true);
        for ch in data.chunks(7) {
            b.update(ch);
        }
        assert_eq!(a.finish(), b.finish());
    }

    /// Hand-derived from spec 03 §2.4: values chosen so the sum can be
    /// computed directly.
    #[test]
    fn accuraterip_formula() {
        let n = 10_000u64;
        // Every sample = 0x00010002 (L=2, R=1).
        let s = 0x0001_0002u32;
        let bytes: Vec<u8> = (0..n).flat_map(|_| s.to_le_bytes()).collect();

        // Middle track: all positions 1..=n.
        let mut c = TrackChecksummer::new(n, false, false);
        c.update(&bytes);
        let r = c.finish();
        let sum_i: u64 = n * (n + 1) / 2;
        assert_eq!(r.accuraterip_v1, (sum_i * s as u64) as u32);

        // First+last track: positions 2940..=n-2940.
        let mut c = TrackChecksummer::new(n, true, true);
        c.update(&bytes);
        let r = c.finish();
        let (lo, hi) = (2940u64, n - 2940);
        let mut v1 = 0u32;
        let mut v2 = 0u32;
        for i in lo..=hi {
            let p = i * s as u64;
            v1 = v1.wrapping_add(p as u32);
            v2 = v2.wrapping_add(p as u32).wrapping_add((p >> 32) as u32);
        }
        assert_eq!(r.accuraterip_v1, v1);
        assert_eq!(r.accuraterip_v2, v2);
    }

    #[test]
    fn accuraterip_v2_uses_high_word() {
        // Large sample value so that i*s overflows 32 bits.
        let s = 0xFFFF_FFFFu32;
        let bytes: Vec<u8> = (0..3).flat_map(|_| s.to_le_bytes()).collect();
        let mut c = TrackChecksummer::new(3, false, false);
        c.update(&bytes);
        let r = c.finish();
        let mut v1 = 0u32;
        let mut v2 = 0u32;
        for i in 1..=3u64 {
            let p = i * s as u64;
            v1 = v1.wrapping_add(p as u32);
            v2 = v2.wrapping_add(p as u32).wrapping_add((p >> 32) as u32);
        }
        assert_eq!((r.accuraterip_v1, r.accuraterip_v2), (v1, v2));
        assert_ne!(v1, v2);
    }

    #[test]
    fn offset_crc_matches_sector_helper() {
        let n = 460 * 588;
        let bytes: Vec<u8> = (0..n * 4).map(|i| (i % 251) as u8).collect();
        let mut c = TrackChecksummer::new(n as u64, false, false);
        c.update(&bytes);
        let sector = &bytes[450 * 2352..451 * 2352];
        assert_eq!(c.finish().accuraterip_offset_crc, Some(accuraterip_sector_crc(sector)));
    }
}
