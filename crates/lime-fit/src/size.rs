//! Size estimation of each tier (pluggable).

use crate::{Codec, DeviceProfile, Tier, TrackInput};

/// Estimated size of a track encoded at a tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeEstimate {
    pub bytes: u64,
    /// True when the size is known exactly (a plain copy). Inexact
    /// estimates get [`crate::FitConfig::estimate_margin`] added.
    pub exact: bool,
}

impl SizeEstimate {
    pub const fn exact(bytes: u64) -> Self {
        Self { bytes, exact: true }
    }
    pub const fn approx(bytes: u64) -> Self {
        Self {
            bytes,
            exact: false,
        }
    }
}

/// Predicts output file sizes. Return `None` when the track cannot be
/// produced at that tier (the planner then never picks it).
///
/// Implemented for closures `Fn(&TrackInput, Tier, &DeviceProfile) ->
/// Option<SizeEstimate>`, so the integrator can wrap the encoder crate's
/// estimator in one line. `Tier::Original` and `Tier::Excluded` are also
/// asked; delegating those to [`DefaultSizeModel`] is fine.
pub trait SizeModel {
    fn estimate(
        &self,
        track: &TrackInput,
        tier: Tier,
        device: &DeviceProfile,
    ) -> Option<SizeEstimate>;
}

impl<F> SizeModel for F
where
    F: Fn(&TrackInput, Tier, &DeviceProfile) -> Option<SizeEstimate>,
{
    fn estimate(&self, t: &TrackInput, tier: Tier, d: &DeviceProfile) -> Option<SizeEstimate> {
        self(t, tier, d)
    }
}

/// Bitrate-based estimator.
///
/// * AAC: `kbps · duration · container_overhead + header_bytes` (CBR-ish
///   Media Foundation AAC).
/// * ALAC: derived from the source's compressed bits per sample, minus the
///   incompressible low bits dropped when reducing to the device's bit
///   depth, adjusted for resampling, times `alac_vs_flac`. PCM sources
///   assume `pcm_compression`.
/// * Original: the exact source size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DefaultSizeModel {
    pub aac_container_overhead: f64,
    pub header_bytes: u64,
    pub alac_vs_flac: f64,
    pub pcm_compression: f64,
}

impl Default for DefaultSizeModel {
    fn default() -> Self {
        Self {
            aac_container_overhead: 1.015,
            header_bytes: 48 * 1024,
            alac_vs_flac: 1.04,
            pcm_compression: 0.6,
        }
    }
}

/// Output sample rate of the ALAC tier for a source rate.
pub(crate) fn alac_out_rate(sr: u32, d: &DeviceProfile) -> u32 {
    if sr == 0 {
        44_100
    } else if sr <= d.max_sample_rate {
        sr
    } else if sr.is_multiple_of(48_000) && d.max_sample_rate >= 48_000 {
        48_000
    } else {
        44_100
    }
}

impl SizeModel for DefaultSizeModel {
    fn estimate(&self, t: &TrackInput, tier: Tier, d: &DeviceProfile) -> Option<SizeEstimate> {
        let secs = t.duration_ms as f64 / 1000.0;
        match tier {
            Tier::Excluded => Some(SizeEstimate::exact(0)),
            Tier::Original => (t.source_bytes > 0).then_some(SizeEstimate::exact(t.source_bytes)),
            Tier::Alac => {
                let f = &t.format;
                if !f.codec.is_lossless() || secs <= 0.0 {
                    return None;
                }
                let sr = if f.sample_rate == 0 {
                    44_100
                } else {
                    f.sample_rate
                };
                let ch = if f.channels == 0 { 2 } else { f.channels } as f64;
                let in_depth = if f.bit_depth == 0 { 16 } else { f.bit_depth } as f64;
                let out_depth = in_depth.min(d.max_lossless_bit_depth.max(8) as f64);
                let out_sr = alac_out_rate(sr, d) as f64;
                let src_bits = match f.codec {
                    Codec::Flac | Codec::Alac if t.source_bytes > 0 => {
                        let b = t.source_bytes as f64 * 8.0 / (secs * sr as f64 * ch);
                        // Sanity: compressed audio is between 15 % and 105 % of PCM.
                        b.clamp(in_depth * 0.15, in_depth * 1.05)
                    }
                    _ => in_depth * self.pcm_compression,
                };
                let factor = if f.codec == Codec::Flac {
                    self.alac_vs_flac
                } else {
                    1.0
                };
                let mut bits = (src_bits - (in_depth - out_depth) * 0.95).max(out_depth * 0.2);
                if out_sr < sr as f64 {
                    // Fewer, denser samples after downsampling.
                    bits *= (sr as f64 / out_sr).powf(0.35);
                }
                let bits = bits.min(out_depth * 1.02) * factor;
                let bytes = bits * out_sr * ch * secs / 8.0 + self.header_bytes as f64;
                Some(SizeEstimate::approx(bytes.ceil() as u64))
            }
            _ => {
                let kbps = tier.aac_kbps()? as f64;
                if secs <= 0.0 {
                    return None;
                }
                let bytes =
                    kbps * 125.0 * secs * self.aac_container_overhead + self.header_bytes as f64;
                Some(SizeEstimate::approx(bytes.ceil() as u64))
            }
        }
    }
}
