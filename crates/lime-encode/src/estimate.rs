//! Output size prediction for the sync space planner.
//!
//! Constants are calibrated against real library files (see the crate
//! report / `calibrate` example test); they predict the *whole file*
//! (audio + container + tags), excluding cover art unless `art_bytes` is
//! given.

use crate::pcm::target_rate;
use crate::{EncodeOptions, Profile};

/// What the planner knows about a source file (from the library DB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDesc<'a> {
    /// Codec name as stored by lime-tags ("FLAC", "MP3", "AAC/ALAC",
    /// "WAV", "AIFF", "Vorbis", "Opus", ...). Case-insensitive.
    pub codec: &'a str,
    /// Bit depth for lossless sources (`None` for lossy).
    pub bits: Option<u32>,
    pub sample_rate: u32,
    pub channels: u32,
    /// Embedded front-cover size if known (it is copied into the output);
    /// 0 when unknown.
    pub art_bytes: u64,
}

/// Fixed per-file overhead: ftyp + moov headers + tags (without art).
const BASE_OVERHEAD: f64 = 3000.0;
/// Our ALAC payload vs FLAC payload at the same bit depth and rate
/// (measured 0.993 mean over 24 real 16-bit CD rips, σ ≈ 1.5%).
const ALAC_OVER_FLAC: f64 = 0.995;
/// ALAC size as a fraction of 16-bit PCM for decoded lossy audio
/// (measured ~0.70 on modern MP3 masters).
const ALAC_LOSSY_RATIO: f64 = 0.70;
/// ALAC size as a fraction of 16-bit PCM for WAV/AIFF sources whose
/// compressibility is unknown (typical CD material).
const ALAC_PCM_RATIO: f64 = 0.62;
/// Bits per sample saved by requantising 24 → 16 bit at the same rate
/// (measured 7.0–7.9, mean ~7.5, on 5 real 24-bit 44.1/48 kHz files).
const BITS_SAVED_24_TO_16: f64 = 7.5;

/// Predicted output bits/sample for a lossless source of `bps_in`
/// compressed bits per input sample, `bits_in` depth, downconverted by
/// `ratio` (input rate / output rate) to `bits_out`. Fitted on real hi-res
/// FLACs (24/96 and 24/192 → 16/48: ±12 % per file, unbiased).
fn lossless_bps_out(bps_in: f64, bits_in: f64, bits_out: f64, ratio: f64) -> f64 {
    let drop = (bits_in - bits_out).max(0.0) * BITS_SAVED_24_TO_16 / 8.0;
    let v = if ratio < 1.5 {
        bps_in - drop
    } else if ratio < 3.0 {
        // ×2 (88.2/96 kHz): the dropped octave was cheap; what remains
        // carries roughly a third of the excess over the dither floor.
        if bits_in > bits_out { 0.35 * bps_in + 4.0 } else { bps_in * 1.3 }
    } else {
        // ×4 (176.4/192 kHz).
        if bits_in > bits_out { bps_in - 0.45 } else { bps_in * 1.8 }
    };
    v.clamp(bits_out * 0.12, bits_out * 1.01)
}

/// Predicted output size in bytes for `profile` with default options.
pub fn estimate_size(duration_ms: u64, source_size: u64, src: &SourceDesc, profile: Profile) -> u64 {
    estimate_size_with(duration_ms, source_size, src, profile, &EncodeOptions::default())
}

/// [`estimate_size`] with explicit options (bit depth / rate limits).
pub fn estimate_size_with(duration_ms: u64, source_size: u64, src: &SourceDesc, profile: Profile, opts: &EncodeOptions) -> u64 {
    let secs = duration_ms as f64 / 1000.0;
    let ch_out = src.channels.clamp(1, 2) as f64;
    let art = src.art_bytes as f64;
    let codec = src.codec.to_ascii_lowercase();
    match profile {
        Profile::Copy => source_size,
        Profile::Aac { kbps } => {
            let rate = target_rate(src.sample_rate.max(8000), opts.max_rate, true) as f64;
            // CBR (measured within 0.1 %), plus priming/flush packets.
            let packets = (secs * rate + 2112.0 + 1536.0) / 1024.0;
            let audio = packets * kbps as f64 * 1000.0 / 8.0 * 1024.0 / rate;
            let stsz = packets * 4.0;
            (audio + stsz + BASE_OVERHEAD + art).round() as u64
        }
        Profile::Alac => {
            let in_rate = src.sample_rate.max(8000);
            let rate = target_rate(in_rate, opts.max_rate, false) as f64;
            let lossless_bits = src.bits.filter(|_| is_lossless(&codec));
            let out_bits = match lossless_bits {
                Some(b) if b > 16 => b.min(opts.max_bits.clamp(16, 24)),
                _ => 16,
            } as f64;
            let pcm_out = secs * rate * ch_out * out_bits / 8.0;
            let packets = secs * rate / 4096.0;
            let container = packets * 4.0 + BASE_OVERHEAD;
            let audio = match lossless_bits {
                Some(b) if codec.contains("flac") || codec.contains("alac") || codec.contains("wavpack") || codec.contains("ape") => {
                    let in_ch = src.channels.max(1) as f64;
                    let payload = (source_size as f64 - art - BASE_OVERHEAD).max(source_size as f64 * 0.5);
                    // Compressed bits per input sample.
                    let bps_in = payload * 8.0 / (secs * in_rate as f64 * in_ch).max(1.0);
                    let bps_out = lossless_bps_out(bps_in, b as f64, out_bits, in_rate as f64 / rate);
                    bps_out * secs * rate * ch_out / 8.0 * ALAC_OVER_FLAC
                }
                Some(_) => pcm_out * ALAC_PCM_RATIO,
                None => pcm_out * ALAC_LOSSY_RATIO,
            };
            (audio.min(pcm_out * 1.01) + container + art).round() as u64
        }
    }
}

fn is_lossless(codec: &str) -> bool {
    ["flac", "alac", "wav", "aiff", "wavpack", "ape", "pcm"].iter().any(|c| codec.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flac(bits: u32, rate: u32) -> SourceDesc<'static> {
        SourceDesc { codec: "FLAC", bits: Some(bits), sample_rate: rate, channels: 2, art_bytes: 0 }
    }

    #[test]
    fn aac_is_bitrate_times_duration() {
        let s = estimate_size(240_000, 30_000_000, &flac(16, 44100), Profile::Aac { kbps: 256 / 2 });
        let nominal = 128_000 / 8 * 240;
        assert!(s > nominal && s < nominal + nominal / 50, "{s}");
    }

    #[test]
    fn alac_tracks_flac_size() {
        let s = estimate_size(240_000, 25_000_000, &flac(16, 44100), Profile::Alac);
        assert!(s > 24_000_000 && s < 26_000_000, "{s}");
        // Hi-res: much smaller than the source.
        let h = estimate_size(240_000, 120_000_000, &flac(24, 96000), Profile::Alac);
        assert!(h < 60_000_000, "{h}");
        // Never above 16-bit PCM.
        let pcm = 240.0 * 44100.0 * 4.0;
        let x = estimate_size(240_000, 80_000_000, &flac(16, 44100), Profile::Alac);
        assert!((x as f64) < pcm * 1.02);
        assert_eq!(estimate_size(1, 1234, &flac(16, 44100), Profile::Copy), 1234);
    }
}
