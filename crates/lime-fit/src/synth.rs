//! Synthetic libraries for tests and benchmarks (not part of the stable API).

use crate::{Codec, SourceFormat, TrackInput};

/// Small deterministic PRNG (xorshift64*).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, 1).
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next_u64() % (hi - lo).max(1)
    }
}

/// A realistic-ish library of about `n` tracks in albums of 6–16 tracks.
pub fn library(n: usize, seed: u64, now: i64) -> Vec<TrackInput> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(n);
    let mut album = 0u64;
    while out.len() < n {
        album += 1;
        let len = rng.range(6, 17) as usize;
        let like = rng.f64(); // latent album liking
        let p = rng.f64();
        let (codec, kbps, sr, depth) = if p < 0.50 {
            (Codec::Flac, 700 + rng.range(0, 400) as u32, 44_100, 16)
        } else if p < 0.58 {
            (Codec::Flac, 2_200 + rng.range(0, 900) as u32, 96_000, 24)
        } else if p < 0.73 {
            (Codec::Mp3, 320, 44_100, 0)
        } else if p < 0.80 {
            (Codec::Mp3, 192, 44_100, 0)
        } else if p < 0.90 {
            (Codec::Aac, 256, 44_100, 0)
        } else if p < 0.93 {
            (Codec::Opus, 128, 48_000, 0)
        } else if p < 0.96 {
            (Codec::Alac, 850 + rng.range(0, 250) as u32, 44_100, 16)
        } else {
            (Codec::Wav, 1411, 44_100, 16)
        };
        let added = now - rng.range(0, 10 * 365) as i64 * 86_400;
        let recent_album = rng.f64() < 0.03;
        let added = if recent_album {
            now - rng.range(0, 30) as i64 * 86_400
        } else {
            added
        };
        for _ in 0..len {
            if out.len() >= n {
                break;
            }
            let dur = 120_000 + rng.range(0, 300_000);
            let bytes = kbps as u64 * 125 * dur / 1000 + 20_000;
            let tl = (like * 0.7 + rng.f64() * 0.3).clamp(0.0, 1.0);
            let rating = if rng.f64() < 0.6 {
                0
            } else {
                (((tl * 5.0).ceil().clamp(1.0, 5.0)) * 20.0) as u8
            };
            let plays = if recent_album {
                0
            } else {
                ((tl * tl * 60.0) * rng.f64()) as u32
            };
            let skips = (rng.f64() * (1.0 - tl) * 6.0) as u32;
            let last_played = (plays > 0).then(|| now - rng.range(0, 3 * 365) as i64 * 86_400);
            out.push(TrackInput {
                id: out.len() as i64 + 1,
                duration_ms: dur,
                source_bytes: bytes,
                format: SourceFormat {
                    codec,
                    bitrate_kbps: kbps,
                    sample_rate: sr,
                    bit_depth: depth,
                    channels: 2,
                },
                rating,
                play_count: plays,
                skip_count: skips,
                last_played,
                date_added: added,
                album_key: Some(album),
                on_device: None,
                constraints: Default::default(),
            });
        }
    }
    out
}
