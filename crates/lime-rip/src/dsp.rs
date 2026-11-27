//! Small signal-processing helpers: CD pre-emphasis / de-emphasis.
//!
//! The CD standard's emphasis is a first-order shelf with time constants
//! τ1 = 50 µs and τ2 = 15 µs (+10.5 dB towards high frequencies). Both
//! directions are implemented as the bilinear transform of the analogue
//! prototypes, so [`DeEmphasis`] is the exact inverse of [`PreEmphasis`]
//! (apart from rounding and clipping). The bilinear transform slightly
//! compresses the frequency axis near Nyquist (about 0.2 dB extra cut at 5 kHz, 1 dB at 16 kHz);
//! de-emphasised output is rounded to 16 bit without dither.

const TAU1: f64 = 50e-6;
const TAU2: f64 = 15e-6;
const FS: f64 = 44_100.0;

/// First-order IIR, stereo, operating on interleaved 16-bit PCM.
#[derive(Clone, Debug)]
struct Shelf {
    b0: f64,
    b1: f64,
    a1: f64,
    x1: [f64; 2],
    y1: [f64; 2],
}

impl Shelf {
    /// Bilinear transform of `(1 + s·tz) / (1 + s·tp)`.
    fn new(tz: f64, tp: f64) -> Shelf {
        let k = 2.0 * FS;
        let a0 = 1.0 + tp * k;
        Shelf { b0: (1.0 + tz * k) / a0, b1: (1.0 - tz * k) / a0, a1: (1.0 - tp * k) / a0, x1: [0.0; 2], y1: [0.0; 2] }
    }

    fn reset(&mut self) {
        self.x1 = [0.0; 2];
        self.y1 = [0.0; 2];
    }

    /// Filter interleaved little-endian stereo i16 samples in place.
    fn process_bytes(&mut self, pcm: &mut [u8]) {
        for (i, c) in pcm.chunks_exact_mut(2).enumerate() {
            let ch = i & 1;
            let x = i16::from_le_bytes([c[0], c[1]]) as f64;
            let y = self.b0 * x + self.b1 * self.x1[ch] - self.a1 * self.y1[ch];
            self.x1[ch] = x;
            self.y1[ch] = y;
            let v = y.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            c.copy_from_slice(&v.to_le_bytes());
        }
    }

    /// Gain (linear) at frequency `f` Hz.
    fn gain_at(&self, f: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / FS;
        let (c, s) = (w.cos(), w.sin());
        // H(e^jw) = (b0 + b1 e^-jw) / (1 + a1 e^-jw)
        let num = ((self.b0 + self.b1 * c).powi(2) + (self.b1 * s).powi(2)).sqrt();
        let den = ((1.0 + self.a1 * c).powi(2) + (self.a1 * s).powi(2)).sqrt();
        num / den
    }
}

/// Removes CD pre-emphasis (used on encode when a track is flagged).
#[derive(Clone, Debug)]
pub struct DeEmphasis(Shelf);

impl DeEmphasis {
    pub fn new() -> DeEmphasis {
        DeEmphasis(Shelf::new(TAU2, TAU1))
    }
    /// Filter interleaved 16-bit stereo PCM in place (state carries over
    /// between calls, so a stream can be fed in chunks).
    pub fn process_bytes(&mut self, pcm: &mut [u8]) {
        self.0.process_bytes(pcm)
    }
    pub fn reset(&mut self) {
        self.0.reset()
    }
    /// Magnitude response in dB at `f` Hz.
    pub fn gain_db(&self, f: f64) -> f64 {
        20.0 * self.0.gain_at(f).log10()
    }
}

impl Default for DeEmphasis {
    fn default() -> Self {
        Self::new()
    }
}

/// Applies CD pre-emphasis (the simulator uses it to master test discs).
#[derive(Clone, Debug)]
pub struct PreEmphasis(Shelf);

impl PreEmphasis {
    pub fn new() -> PreEmphasis {
        PreEmphasis(Shelf::new(TAU1, TAU2))
    }
    pub fn process_bytes(&mut self, pcm: &mut [u8]) {
        self.0.process_bytes(pcm)
    }
}

impl Default for PreEmphasis {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_shape() {
        let d = DeEmphasis::new();
        assert!(d.gain_db(20.0).abs() < 0.01);
        // Analogue de-emphasis: about -0.4 dB @1 kHz, -4.6 dB @5 kHz, -9.0 dB @16 kHz.
        assert!((d.gain_db(1000.0) + 0.4).abs() < 0.15, "{}", d.gain_db(1000.0));
        assert!((d.gain_db(5000.0) + 4.6).abs() < 0.4, "{}", d.gain_db(5000.0));
        let g16 = d.gain_db(16000.0);
        assert!((-10.6..=-9.0).contains(&g16), "{g16}");
    }

    #[test]
    fn de_emphasis_inverts_pre_emphasis() {
        let pcm: Vec<u8> = (0..20_000)
            .flat_map(|i| {
                let v = ((i as f64 * 0.37).sin() * 6000.0 + (i as f64 * 1.9).sin() * 2000.0) as i16;
                let mut b = v.to_le_bytes().to_vec();
                b.extend_from_slice(&(v / 2).to_le_bytes());
                b
            })
            .collect();
        let mut x = pcm.clone();
        PreEmphasis::new().process_bytes(&mut x);
        assert_ne!(x, pcm);
        let mut d = DeEmphasis::new();
        for c in x.chunks_mut(4 * 333) {
            d.process_bytes(c);
        }
        let max_err = x
            .chunks_exact(2)
            .zip(pcm.chunks_exact(2))
            .map(|(a, b)| (i16::from_le_bytes([a[0], a[1]]) as i32 - i16::from_le_bytes([b[0], b[1]]) as i32).abs())
            .max()
            .unwrap();
        assert!(max_err <= 2, "round trip error {max_err}");
    }
}
