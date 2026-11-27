//! ReplayGain 2.0 measured while ripping (EBU R128 via `ebur128`, reference
//! −18 LUFS, the same convention as `lime-audio`'s loudness analysis).
//!
//! One [`GainMeter`] per output file is fed the PCM that goes to the
//! encoder; [`album_gain`] combines the meters with proper gating over the
//! whole album. Values are written as the usual Vorbis-comment fields
//! (`REPLAYGAIN_TRACK_GAIN` = "-6.52 dB", `REPLAYGAIN_TRACK_PEAK` =
//! "0.988525", album equivalents, `REPLAYGAIN_REFERENCE_LOUDNESS`).

use std::path::Path;

use ebur128::{EbuR128, Mode};
use serde::{Deserialize, Serialize};

use crate::toc::SAMPLE_RATE;
use crate::RipError;

/// ReplayGain 2.0 reference loudness (LUFS).
pub const REFERENCE_LUFS: f64 = -18.0;

/// Gain and peak of a track or album.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gain {
    /// Integrated loudness (LUFS); `-inf` is stored as -70 for silence.
    pub loudness_lufs: f64,
    /// Gain to reach −18 LUFS (dB); 0 for digital silence.
    pub gain_db: f64,
    /// Sample peak (linear, 1.0 = full scale).
    pub peak: f64,
}

impl Gain {
    pub fn gain_text(&self) -> String {
        format!("{:+.2} dB", self.gain_db)
    }
    pub fn peak_text(&self) -> String {
        format!("{:.6}", self.peak)
    }
}

/// Incremental meter for 44.1 kHz stereo 16-bit PCM.
pub struct GainMeter {
    st: EbuR128,
    peak: i32,
    carry: Option<u8>,
    frames: u64,
}

impl GainMeter {
    pub fn new() -> Result<GainMeter, RipError> {
        let st = EbuR128::new(2, SAMPLE_RATE, Mode::I).map_err(|e| RipError::Other(format!("ebur128: {e}")))?;
        Ok(GainMeter { st, peak: 0, carry: None, frames: 0 })
    }

    /// Feed little-endian interleaved PCM (any chunking).
    pub fn add_bytes(&mut self, pcm: &[u8]) {
        let mut buf: Vec<i16> = Vec::with_capacity(pcm.len() / 2 + 1);
        let mut rest = pcm;
        if let Some(lo) = self.carry.take() {
            if let Some((&hi, r)) = rest.split_first() {
                buf.push(i16::from_le_bytes([lo, hi]));
                rest = r;
            } else {
                self.carry = Some(lo);
                return;
            }
        }
        let mut it = rest.chunks_exact(2);
        for c in &mut it {
            buf.push(i16::from_le_bytes([c[0], c[1]]));
        }
        if let [b] = it.remainder() {
            self.carry = Some(*b);
        }
        self.add_samples(&buf);
    }

    fn add_samples(&mut self, s: &[i16]) {
        // Keep stereo alignment: an odd sample count can only happen at the
        // very end of a malformed stream; ebur128 needs whole frames.
        let whole = s.len() / 2 * 2;
        for &v in &s[..whole] {
            self.peak = self.peak.max((v as i32).abs());
        }
        if whole > 0 {
            let _ = self.st.add_frames_i16(&s[..whole]);
            self.frames += whole as u64 / 2;
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn result(&self) -> Gain {
        let lufs = self.st.loudness_global().unwrap_or(f64::NEG_INFINITY);
        gain_of(lufs, self.peak)
    }
}

fn gain_of(lufs: f64, peak: i32) -> Gain {
    let finite = lufs.is_finite();
    Gain {
        loudness_lufs: if finite { lufs } else { -70.0 },
        gain_db: if finite { REFERENCE_LUFS - lufs } else { 0.0 },
        peak: peak as f64 / 32768.0,
    }
}

/// Album gain over several meters (gating over all of them together).
pub fn album_gain<'a>(meters: impl IntoIterator<Item = &'a GainMeter>) -> Option<Gain> {
    let ms: Vec<&GainMeter> = meters.into_iter().collect();
    if ms.is_empty() {
        return None;
    }
    let lufs = EbuR128::loudness_global_multiple(ms.iter().map(|m| &m.st)).unwrap_or(f64::NEG_INFINITY);
    let peak = ms.iter().map(|m| m.peak).max().unwrap_or(0);
    Some(gain_of(lufs, peak))
}

/// Vorbis-comment fields for a track (and optionally the album).
pub fn tag_fields(track: Option<&Gain>, album: Option<&Gain>) -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Some(t) = track {
        v.push(("REPLAYGAIN_TRACK_GAIN".into(), t.gain_text()));
        v.push(("REPLAYGAIN_TRACK_PEAK".into(), t.peak_text()));
    }
    if let Some(a) = album {
        v.push(("REPLAYGAIN_ALBUM_GAIN".into(), a.gain_text()));
        v.push(("REPLAYGAIN_ALBUM_PEAK".into(), a.peak_text()));
    }
    if !v.is_empty() {
        v.push(("REPLAYGAIN_REFERENCE_LOUDNESS".into(), format!("{REFERENCE_LUFS:.1} LUFS")));
    }
    v
}

/// Measure a FLAC or WAV file written by the ripper (used when album gain
/// has to be recomputed after re-ripping some tracks).
pub fn measure_file(path: &Path) -> Result<GainMeter, RipError> {
    let mut m = GainMeter::new()?;
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("flac") => {
            let mut r = claxon::FlacReader::open(path).map_err(|e| RipError::Parse(format!("FLAC: {e}")))?;
            let mut buf = Vec::with_capacity(8192);
            for s in r.samples() {
                buf.push(s.map_err(|e| RipError::Parse(format!("FLAC: {e}")))? as i16);
                if buf.len() >= 8192 {
                    m.add_samples(&buf);
                    buf.clear();
                }
            }
            m.add_samples(&buf);
        }
        Some("wav") => {
            let bytes = std::fs::read(path)?;
            let data = crate::extras::wav_data(&bytes).ok_or_else(|| RipError::Parse("WAV without data chunk".into()))?;
            m.add_bytes(data);
        }
        _ => return Err(RipError::Other(format!("cannot measure {}", path.display()))),
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amp: f64, secs: f64) -> Vec<u8> {
        let n = (secs * 44_100.0) as usize;
        (0..n)
            .flat_map(|i| {
                let v = ((i as f64 * 2.0 * std::f64::consts::PI * 997.0 / 44_100.0).sin() * amp * 32767.0) as i16;
                let b = v.to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            })
            .collect()
    }

    #[test]
    fn gains_track_and_album() {
        let mut loud = GainMeter::new().unwrap();
        // Odd chunking must not matter.
        for c in tone(0.5, 3.0).chunks(1001) {
            loud.add_bytes(c);
        }
        let mut quiet = GainMeter::new().unwrap();
        quiet.add_bytes(&tone(0.05, 3.0));
        let (l, q) = (loud.result(), quiet.result());
        assert!((q.gain_db - l.gain_db - 20.0).abs() < 0.1, "{l:?} {q:?}");
        assert!((l.peak - 0.5).abs() < 0.01);
        let a = album_gain([&loud, &quiet]).unwrap();
        assert!(a.gain_db < q.gain_db && a.gain_db > l.gain_db - 0.5, "{a:?}");
        assert_eq!(a.peak, l.peak);
        let silent = GainMeter::new().unwrap();
        assert_eq!(silent.result().gain_db, 0.0);
        let f = tag_fields(Some(&l), Some(&a));
        assert_eq!(f[0].0, "REPLAYGAIN_TRACK_GAIN");
        assert!(f[0].1.ends_with(" dB"));
        assert_eq!(f.len(), 5);
    }
}
