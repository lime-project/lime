//! Pure DSP building blocks: 10-band graphic equalizer, soft limiter, gain
//! ramps and crossfade curves. Everything here works on interleaved `f32`
//! buffers and is independent of the audio device, so it is unit-tested on
//! synthetic signals.

use std::f32::consts::{FRAC_PI_2, PI};

// ------------------------------------------------------------------ EQ ---

/// Centre frequencies of the ten graphic-EQ bands (Hz).
pub const EQ_BANDS: [f32; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
/// Band / pre-amp gain range (dB).
pub const EQ_MAX_DB: f32 = 12.0;

/// User-facing equalizer state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqSettings {
    pub enabled: bool,
    /// Pre-amp, dB (±12).
    pub preamp_db: f32,
    /// Band gains, dB (±12), in [`EQ_BANDS`] order.
    pub gains_db: [f32; 10],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self { enabled: false, preamp_db: 0.0, gains_db: [0.0; 10] }
    }
}

impl EqSettings {
    /// Enabled settings taken from a preset.
    pub fn from_preset(p: &EqPreset) -> Self {
        Self { enabled: true, preamp_db: p.preamp_db, gains_db: p.gains_db }
    }

    /// Values clamped to the legal range (NaN → 0).
    pub fn clamped(&self) -> Self {
        let c = |x: f32| if x.is_finite() { x.clamp(-EQ_MAX_DB, EQ_MAX_DB) } else { 0.0 };
        Self { enabled: self.enabled, preamp_db: c(self.preamp_db), gains_db: self.gains_db.map(c) }
    }

    fn is_flat(&self) -> bool {
        self.preamp_db == 0.0 && self.gains_db.iter().all(|g| *g == 0.0)
    }
}

/// A named EQ preset (Lime's own values).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqPreset {
    pub name: &'static str,
    pub preamp_db: f32,
    pub gains_db: [f32; 10],
}

const fn preset(name: &'static str, preamp_db: f32, gains_db: [f32; 10]) -> EqPreset {
    EqPreset { name, preamp_db, gains_db }
}

static PRESETS: [EqPreset; 18] = [
    //                                     32    64   125   250   500    1k    2k    4k    8k   16k
    preset("Flat", 0.0, [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    preset("Acoustic", -1.0, [3.5, 3.5, 2.5, 0.5, 1.0, 1.0, 2.5, 3.0, 2.5, 1.5]),
    preset("Bass Booster", -3.0, [6.0, 5.0, 4.0, 2.5, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    preset("Bass Reducer", 0.0, [-6.0, -5.0, -4.0, -2.5, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    preset("Classical", -1.0, [3.0, 2.5, 2.0, 1.0, -0.5, -0.5, 0.0, 1.5, 2.5, 3.0]),
    preset("Dance", -2.0, [4.0, 5.5, 3.5, 0.0, 0.5, 2.0, 3.5, 3.5, 2.5, 0.0]),
    preset("Electronic", -2.5, [4.5, 4.0, 1.5, 0.0, -1.5, 1.5, 0.5, 1.5, 4.0, 4.5]),
    preset("Hip-Hop", -2.5, [5.0, 4.5, 1.5, 2.5, -1.0, -1.0, 1.5, -0.5, 2.0, 3.0]),
    preset("Jazz", -1.0, [3.0, 2.0, 1.0, 2.0, -1.5, -1.5, 0.0, 1.5, 2.5, 3.0]),
    preset("Loudness", -3.5, [6.0, 4.0, 0.0, 0.0, -2.0, 0.0, -1.0, -4.5, 4.5, 1.0]),
    preset("Piano", -0.5, [2.0, 1.5, 0.0, 2.0, 2.5, 1.5, 3.0, 3.5, 2.5, 3.0]),
    preset("Pop", -1.0, [-1.5, -1.0, 0.0, 1.5, 3.5, 3.5, 1.5, 0.0, -1.0, -1.5]),
    preset("R&B", -2.0, [2.5, 6.5, 5.5, 1.5, -2.0, -1.5, 2.0, 2.5, 3.0, 3.5]),
    preset("Rock", -2.0, [4.5, 3.5, 3.0, 1.5, -0.5, -1.0, 0.5, 2.5, 3.5, 4.0]),
    preset("Small Speakers", -3.0, [5.5, 4.5, 3.5, 2.5, 1.0, 0.0, -1.0, -2.0, -2.5, -3.0]),
    preset("Spoken Word", -1.0, [-3.5, -1.5, 0.0, 0.5, 3.0, 4.0, 4.0, 3.0, 1.5, 0.0]),
    preset("Treble Booster", -3.0, [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.5, 4.0, 5.0, 6.0]),
    preset("Vocal", -1.5, [-2.0, -2.5, -2.5, 1.0, 3.5, 3.5, 3.0, 1.5, 0.5, -1.0]),
];

/// Built-in presets, alphabetical except "Flat" first.
pub fn eq_presets() -> &'static [EqPreset] {
    &PRESETS
}

/// Find a preset by (case-insensitive) name.
pub fn eq_preset(name: &str) -> Option<&'static EqPreset> {
    PRESETS.iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BandKind {
    LowShelf,
    Peaking,
    HighShelf,
}

/// Normalised biquad coefficients (a0 = 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Coeffs {
    pub const IDENTITY: Coeffs = Coeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// RBJ-cookbook design (computed in f64 for stability at low frequencies).
    fn design(kind: BandKind, freq: f32, q: f32, gain_db: f32, rate: u32) -> Coeffs {
        if gain_db == 0.0 {
            return Self::IDENTITY;
        }
        let fs = rate as f64;
        let f = (freq as f64).min(fs * 0.45);
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * f / fs;
        let (sn, cs) = w0.sin_cos();
        let alpha = sn / (2.0 * q as f64);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            BandKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cs,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cs,
                1.0 - alpha / a,
            ),
            BandKind::LowShelf => {
                let k = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cs + k),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
                    a * ((a + 1.0) - (a - 1.0) * cs - k),
                    (a + 1.0) + (a - 1.0) * cs + k,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cs),
                    (a + 1.0) + (a - 1.0) * cs - k,
                )
            }
            BandKind::HighShelf => {
                let k = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cs + k),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
                    a * ((a + 1.0) + (a - 1.0) * cs - k),
                    (a + 1.0) - (a - 1.0) * cs + k,
                    2.0 * ((a - 1.0) - (a + 1.0) * cs),
                    (a + 1.0) - (a - 1.0) * cs - k,
                )
            }
        };
        Coeffs {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
        }
    }

    /// Magnitude response (dB) at `freq` — used by tests and UI curves.
    pub fn magnitude_db(&self, freq: f32, rate: u32) -> f32 {
        let w = 2.0 * std::f64::consts::PI * freq as f64 / rate as f64;
        let (c1, s1) = (w.cos(), -w.sin());
        let (c2, s2) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let (b0, b1, b2) = (self.b0 as f64, self.b1 as f64, self.b2 as f64);
        let (a1, a2) = (self.a1 as f64, self.a2 as f64);
        let nr = b0 + b1 * c1 + b2 * c2;
        let ni = b1 * s1 + b2 * s2;
        let dr = 1.0 + a1 * c1 + a2 * c2;
        let di = a1 * s1 + a2 * s2;
        (10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()) as f32
    }
}

/// Q of one band (≈ one-octave bandwidth).
const BAND_Q: f32 = 1.41;
/// Shelves use a gentler slope.
const SHELF_Q: f32 = 0.71;
/// Parameter smoothing granularity (frames) and time constant.
const SMOOTH_BLOCK: usize = 32;
const SMOOTH_MS: f32 = 30.0;

fn band_kind(i: usize) -> BandKind {
    match i {
        0 => BandKind::LowShelf,
        9 => BandKind::HighShelf,
        _ => BandKind::Peaking,
    }
}

/// Theoretical response (dB) of the EQ for `s` at `freq` (pre-amp included).
pub fn eq_response_db(s: &EqSettings, freq: f32, rate: u32) -> f32 {
    let s = s.clamped();
    if !s.enabled {
        return 0.0;
    }
    let mut db = s.preamp_db;
    for (i, g) in s.gains_db.iter().enumerate() {
        let q = if band_kind(i) == BandKind::Peaking { BAND_Q } else { SHELF_Q };
        db += Coeffs::design(band_kind(i), EQ_BANDS[i], q, *g, rate).magnitude_db(freq, rate);
    }
    db
}

/// Ten cascaded biquads + pre-amp with click-free parameter smoothing.
///
/// Gains move toward their targets with a ~30 ms time constant and the
/// coefficients are recomputed every 32 frames, so live slider moves and
/// enable/disable do not click. When disabled and fully settled the filter is
/// bypassed (zero cost).
pub struct Equalizer {
    rate: u32,
    channels: usize,
    target: EqSettings,
    /// Current (smoothed) gains: [preamp, band0..band9].
    cur: [f32; 11],
    coeffs: [Coeffs; 10],
    /// Per band, per channel: transposed direct form II state (s1, s2).
    state: Vec<[f32; 2]>,
    bypass: bool,
    alpha: f32,
}

impl Equalizer {
    pub fn new(rate: u32, channels: usize) -> Self {
        let mut e = Self {
            rate: rate.max(1),
            channels: channels.max(1),
            target: EqSettings::default(),
            cur: [0.0; 11],
            coeffs: [Coeffs::IDENTITY; 10],
            state: vec![[0.0; 2]; 10 * channels.max(1)],
            bypass: true,
            alpha: 0.0,
        };
        let blocks_per_tc = (SMOOTH_MS / 1000.0) * e.rate as f32 / SMOOTH_BLOCK as f32;
        e.alpha = 1.0 - (-1.0 / blocks_per_tc.max(1.0)).exp();
        e
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// New target settings (applied smoothly).
    pub fn set(&mut self, s: &EqSettings) {
        self.target = s.clamped();
    }

    /// Jump straight to the target (no smoothing) — e.g. before playback starts.
    pub fn snap(&mut self) {
        self.cur = self.target_gains();
        self.update_coeffs();
        self.bypass = !self.target.enabled || self.target.is_flat();
    }

    pub fn settings(&self) -> EqSettings {
        self.target
    }

    fn target_gains(&self) -> [f32; 11] {
        let mut t = [0.0; 11];
        if self.target.enabled {
            t[0] = self.target.preamp_db;
            t[1..].copy_from_slice(&self.target.gains_db);
        }
        t
    }

    fn update_coeffs(&mut self) {
        for i in 0..10 {
            let q = if band_kind(i) == BandKind::Peaking { BAND_Q } else { SHELF_Q };
            self.coeffs[i] = Coeffs::design(band_kind(i), EQ_BANDS[i], q, self.cur[i + 1], self.rate);
        }
    }

    /// Step the smoothed gains one block; returns whether anything changed.
    fn smooth_step(&mut self) -> bool {
        let t = self.target_gains();
        let mut changed = false;
        for (c, t) in self.cur.iter_mut().zip(t) {
            if *c != t {
                let d = t - *c;
                *c = if d.abs() < 0.01 { t } else { *c + d * self.alpha };
                changed = true;
            }
        }
        changed
    }

    /// Process interleaved samples in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.channels;
        let settled = self.cur == self.target_gains();
        if self.bypass {
            if settled {
                return;
            }
            self.bypass = false;
            self.state.fill([0.0; 2]);
        }
        for block in buf.chunks_mut(SMOOTH_BLOCK * ch) {
            if self.smooth_step() {
                self.update_coeffs();
            }
            let pre = 10f32.powf(self.cur[0] / 20.0);
            for frame in block.chunks_exact_mut(ch) {
                for (c, x) in frame.iter_mut().enumerate() {
                    let mut v = *x * pre;
                    for (b, k) in self.coeffs.iter().enumerate() {
                        let st = &mut self.state[b * ch + c];
                        let y = k.b0 * v + st[0];
                        st[0] = k.b1 * v - k.a1 * y + st[1];
                        st[1] = k.b2 * v - k.a2 * y;
                        v = y;
                    }
                    *x = v;
                }
            }
        }
        // Flush denormals and enter bypass once disabled/flat and settled.
        for s in &mut self.state {
            for v in s.iter_mut() {
                if v.abs() < 1e-20 {
                    *v = 0.0;
                }
            }
        }
        if self.cur == self.target_gains() && (!self.target.enabled || self.target.is_flat()) {
            self.bypass = true;
        }
    }
}

// ------------------------------------------------------------- limiter ---

/// Peak limiter: instant attack, smooth release, never lets |x| exceed the
/// threshold. Transparent for signals below the threshold.
pub struct SoftLimiter {
    threshold: f32,
    gain: f32,
    release: f32,
}

impl SoftLimiter {
    /// `threshold` linear (e.g. 0.98), release time in ms.
    pub fn new(rate: u32, threshold: f32, release_ms: f32) -> Self {
        let n = release_ms / 1000.0 * rate.max(1) as f32;
        Self { threshold, gain: 1.0, release: 1.0 - (-1.0 / n.max(1.0)).exp() }
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// Returns the lowest gain applied in this block.
    pub fn process(&mut self, buf: &mut [f32], channels: usize) -> f32 {
        let mut min = self.gain;
        for frame in buf.chunks_exact_mut(channels.max(1)) {
            let peak = frame.iter().fold(0f32, |m, x| m.max(x.abs()));
            let need = if peak > self.threshold { self.threshold / peak } else { 1.0 };
            if need < self.gain {
                self.gain = need;
            } else {
                self.gain += (need - self.gain) * self.release;
            }
            min = min.min(self.gain);
            for x in frame {
                *x *= self.gain;
            }
        }
        min
    }
}

// --------------------------------------------------------------- ramps ---

/// Linear gain ramp (anti-click fades, pause/resume).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ramp {
    pub cur: f32,
    pub target: f32,
    /// Per-frame increment magnitude.
    pub step: f32,
}

impl Ramp {
    pub fn new(value: f32) -> Self {
        Self { cur: value, target: value, step: 1.0 }
    }

    /// Move to `target` over `frames` frames (from the full 0..1 range).
    pub fn set_target(&mut self, target: f32, frames: usize) {
        self.target = target;
        self.step = 1.0 / frames.max(1) as f32;
    }

    pub fn is_settled(&self) -> bool {
        self.cur == self.target
    }

    /// Advance one frame, returning the gain for that frame.
    #[inline]
    pub fn tick(&mut self) -> f32 {
        let g = self.cur;
        if self.cur < self.target {
            self.cur = (self.cur + self.step).min(self.target);
        } else if self.cur > self.target {
            self.cur = (self.cur - self.step).max(self.target);
        }
        // Absorb float drift so the ramp ends exactly on its target.
        if (self.target - self.cur).abs() < self.step * 0.5 {
            self.cur = self.target;
        }
        g
    }

    /// Apply to interleaved samples.
    pub fn apply(&mut self, buf: &mut [f32], channels: usize) {
        if self.is_settled() && self.cur == 1.0 {
            return;
        }
        for frame in buf.chunks_exact_mut(channels.max(1)) {
            let g = self.tick();
            for x in frame {
                *x *= g;
            }
        }
    }
}

/// Equal-power crossfade gains at `t` ∈ [0, 1]: (outgoing, incoming).
pub fn equal_power(t: f32) -> (f32, f32) {
    let a = t.clamp(0.0, 1.0) * FRAC_PI_2;
    (a.cos(), a.sin())
}

/// Mix `incoming` into `outgoing` (both interleaved, equal frame counts)
/// with an equal-power curve. `pos` is the fade position (frames already
/// faded) and `total` the fade length; returns the new position.
pub fn crossfade_mix(outgoing: &[f32], incoming: &[f32], channels: usize, pos: u64, total: u64, out: &mut Vec<f32>) -> u64 {
    let ch = channels.max(1);
    let total = total.max(1);
    let mut p = pos;
    for (a, b) in outgoing.chunks_exact(ch).zip(incoming.chunks_exact(ch)) {
        let (ga, gb) = equal_power(p as f32 / total as f32);
        out.extend(a.iter().zip(b).map(|(x, y)| x * ga + y * gb));
        p += 1;
    }
    p
}

/// Hann-free sine test-signal helper (also used by the loudness tests).
pub fn sine(freq: f32, amp: f32, rate: u32, channels: usize, frames: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let s = amp * (2.0 * PI * freq * i as f32 / rate as f32).sin();
        v.extend(std::iter::repeat_n(s, channels));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Steady-state gain (dB) of `eq` for a sine at `f`.
    fn measured_gain(eq: &mut Equalizer, f: f32) -> f32 {
        let rate = eq.rate();
        let n = rate as usize; // 1 s
        let mut x = sine(f, 0.1, rate, 1, n);
        let r0 = rms(&x[n / 2..]);
        eq.process(&mut x);
        20.0 * (rms(&x[n / 2..]) / r0).log10()
    }

    #[test]
    fn presets_are_sane() {
        assert!(eq_presets().len() >= 12);
        assert_eq!(eq_presets()[0].name, "Flat");
        for p in eq_presets() {
            assert!(p.gains_db.iter().all(|g| g.abs() <= EQ_MAX_DB), "{}", p.name);
            assert!(p.preamp_db.abs() <= EQ_MAX_DB);
        }
        for n in ["Bass Booster", "Treble Booster", "Vocal", "Rock", "Pop", "Jazz", "Classical", "Electronic", "Loudness", "Small Speakers", "Spoken Word"] {
            assert!(eq_preset(n).is_some(), "{n}");
        }
        assert!(eq_preset("rock").is_some());
    }

    #[test]
    fn band_gain_matches_target() {
        let rate = 44100;
        for band in 1..9 {
            let mut s = EqSettings { enabled: true, ..Default::default() };
            s.gains_db[band] = 12.0;
            let mut eq = Equalizer::new(rate, 1);
            eq.set(&s);
            eq.snap();
            let g = measured_gain(&mut eq, EQ_BANDS[band]);
            assert!((g - 12.0).abs() < 0.5, "band {band}: {g}");
            // An octave and a half away the boost is mostly gone.
            let mut eq = Equalizer::new(rate, 1);
            eq.set(&s);
            eq.snap();
            let far = measured_gain(&mut eq, EQ_BANDS[band] * 3.0);
            assert!(far < 6.0, "band {band} leak {far}");
        }
        // Shelves: −12 dB well below 32 Hz / above 16 kHz-ish.
        let mut s = EqSettings { enabled: true, ..Default::default() };
        s.gains_db[0] = -12.0;
        let r = eq_response_db(&s, 10.0, rate);
        assert!((r + 12.0).abs() < 1.5, "low shelf {r}");
        assert!(eq_response_db(&s, 1000.0, rate).abs() < 0.2);
    }

    #[test]
    fn preamp_and_flat_are_transparent() {
        let rate = 48000;
        let mut eq = Equalizer::new(rate, 2);
        eq.set(&EqSettings { enabled: true, preamp_db: -6.0, gains_db: [0.0; 10] });
        eq.snap();
        let x = sine(440.0, 0.5, rate, 2, 4800);
        let mut y = x.clone();
        eq.process(&mut y);
        let k = 10f32.powf(-6.0 / 20.0);
        for (a, b) in x.iter().zip(&y) {
            assert!((a * k - b).abs() < 1e-5);
        }
        // Disabled → bit-exact bypass.
        let mut eq = Equalizer::new(rate, 2);
        let mut y = x.clone();
        eq.process(&mut y);
        assert_eq!(x, y);
    }

    #[test]
    fn live_changes_are_smooth() {
        // Toggle a big boost mid-stream: the per-sample difference of the
        // output must stay close to that of the input (no step/click).
        let rate = 44100;
        let mut eq = Equalizer::new(rate, 1);
        let mut x = sine(1000.0, 0.3, rate, 1, rate as usize);
        let max_in_step = x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        let (a, b) = x.split_at_mut(rate as usize / 2);
        eq.process(a);
        let mut s = EqSettings::from_preset(eq_preset("Vocal").unwrap());
        s.gains_db[5] = 12.0;
        eq.set(&s);
        eq.process(b);
        let max_out_step = x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        // 12 dB = ×4 steady state; a click would show as a much larger jump.
        assert!(max_out_step < max_in_step * 4.5, "{max_out_step} vs {max_in_step}");
        // Disable again: settles to bypass.
        eq.set(&EqSettings { enabled: false, ..s });
        let mut y = sine(1000.0, 0.3, rate, 1, rate as usize);
        eq.process(&mut y);
        let z = sine(1000.0, 0.3, rate, 1, 64);
        let mut w = z.clone();
        eq.process(&mut w);
        assert_eq!(z, w, "bypassed after disable");
    }

    #[test]
    fn limiter_caps_peaks_and_is_transparent_below() {
        let rate = 44100;
        let mut l = SoftLimiter::new(rate, 0.98, 100.0);
        let mut quiet = sine(440.0, 0.5, rate, 2, 4410);
        let orig = quiet.clone();
        l.process(&mut quiet, 2);
        assert_eq!(quiet, orig);
        let mut loud = sine(440.0, 1.8, rate, 2, 44100);
        l.process(&mut loud, 2);
        assert!(loud.iter().all(|x| x.abs() <= 0.98 + 1e-6));
        assert!(l.gain() < 0.6);
    }

    #[test]
    fn limiter_at_full_scale_is_transparent() {
        // Regression: with a 0.98 threshold every full-scale peak of a loud
        // master (and every track brought to peak 1.0 by ReplayGain clipping
        // prevention) was pulled down. The playback ceiling is 1.0 now.
        let rate = 44100;
        let mut l = SoftLimiter::new(rate, crate::output::LIMITER_CEILING, 120.0);
        let mut x = sine(441.0, 1.0, rate, 2, rate as usize);
        let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.999 && peak <= 1.0);
        let orig = x.clone();
        assert_eq!(l.process(&mut x, 2), 1.0);
        assert_eq!(x, orig);
        // Real overs are still caught.
        let mut over = sine(441.0, 1.5, rate, 2, rate as usize);
        assert!(l.process(&mut over, 2) < 0.7);
        assert!(over.iter().all(|v| v.abs() <= 1.0 + 1e-6));
    }

    #[test]
    fn ramp_and_equal_power() {
        let mut r = Ramp::new(1.0);
        r.set_target(0.0, 100);
        let mut buf = vec![1.0f32; 202];
        r.apply(&mut buf, 2);
        assert_eq!(buf[0], 1.0);
        assert!(buf.windows(2).all(|w| w[1] <= w[0]));
        assert_eq!(*buf.last().unwrap(), 0.0);
        for i in 0..=10 {
            let (a, b) = equal_power(i as f32 / 10.0);
            assert!((a * a + b * b - 1.0).abs() < 1e-6);
        }
        // Crossfading two uncorrelated-power-equal constants keeps power.
        let a = vec![0.5f32; 20];
        let b = vec![-0.5f32; 20];
        let mut out = Vec::new();
        let p = crossfade_mix(&a, &b, 2, 0, 10, &mut out);
        assert_eq!(p, 10);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert_eq!(out.len(), 20);
    }
}
