//! Audio analysis shared by the visualizers (mini player, Album Flow "Now
//! Playing"): a hand-written radix-2 FFT, log-spaced bands with LCD-style
//! attack/decay and falling peak caps, a synthetic test signal, and a
//! smoothed level / onset ("beat") follower.
//!
//! Input comes from the playback engine's lock-free [`SampleTap`] (post-EQ,
//! pre-volume mono), copied out on the UI thread once per frame.

use lime_audio::SampleTap;

/// FFT size (samples).
pub const FFT_N: usize = 2048;

pub struct Fft {
    n: usize,
    rev: Vec<usize>,
    tw: Vec<(f32, f32)>,
    win: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        let bits = n.trailing_zeros();
        let rev = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        let tw = (0..n / 2).map(|i| {
            let a = -2.0 * std::f32::consts::PI * i as f32 / n as f32;
            (a.cos(), a.sin())
        });
        let win = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        Fft { n, rev, tw: tw.collect(), win, re: vec![0.0; n], im: vec![0.0; n] }
    }

    /// Windowed magnitude spectrum of `x` (n samples) into `out` (n/2),
    /// normalised so a full-scale sine peaks near 1.0.
    pub fn magnitudes(&mut self, x: &[f32], out: &mut [f32]) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i];
            self.re[j] = x[i] * self.win[i];
            self.im[j] = 0.0;
        }
        let mut len = 2;
        while len <= n {
            let half = len / 2;
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = self.tw[k * step];
                    let (a, b) = (start + k, start + k + half);
                    let (xr, xi) = (self.re[b] * wr - self.im[b] * wi, self.re[b] * wi + self.im[b] * wr);
                    self.re[b] = self.re[a] - xr;
                    self.im[b] = self.im[a] - xi;
                    self.re[a] += xr;
                    self.im[a] += xi;
                }
            }
            len *= 2;
        }
        let norm = 4.0 / n as f32;
        for (i, o) in out.iter_mut().enumerate().take(n / 2) {
            *o = (self.re[i] * self.re[i] + self.im[i] * self.im[i]).sqrt() * norm;
        }
    }
}

/// Synthetic test signal: kick, sweep, chord with tremolo, hats, noise.
pub fn synth_signal(t0: f64, rate: f64, out: &mut [f32]) {
    let mut seed = (t0 * 1000.0) as u32 | 1;
    for (i, o) in out.iter_mut().enumerate() {
        let t = t0 + i as f64 / rate;
        let beat = t % 0.5;
        let kick = (-beat * 14.0).exp() * (2.0 * std::f64::consts::PI * (48.0 + 90.0 * (-beat * 30.0).exp()) * beat).sin();
        let sw = 180.0 * (2f64).powf((t % 5.0) * 1.15);
        let sweep = 0.25 * (2.0 * std::f64::consts::PI * sw * t).sin();
        let trem = 0.55 + 0.45 * (t * 2.0 * std::f64::consts::PI * 0.7).sin();
        let chord = [220.0, 277.18, 329.63, 440.0]
            .iter()
            .map(|f| (2.0 * std::f64::consts::PI * f * t).sin())
            .sum::<f64>()
            * 0.09
            * trem;
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let noise = (seed as f64 / u32::MAX as f64 - 0.5) * 2.0;
        let hb = (t + 0.25) % 0.5;
        let hat = noise * (-hb * 40.0).exp() * 0.35;
        *o = (kick * 0.7 + sweep + chord + hat + noise * 0.015) as f32;
    }
}

/// Spectrum analyser state: the newest [`FFT_N`] samples, their magnitude
/// spectrum, `nbars` log-spaced band levels (0..1, LCD attack/decay) with
/// peak caps, plus a slow loudness follower and an onset pulse.
pub struct Analyzer {
    fft: Fft,
    pub samples: Vec<f32>,
    pub mags: Vec<f32>,
    pub bars: Vec<f32>,
    /// (level, hold time left, fall velocity) per band.
    pub peaks: Vec<(f32, f32, f32)>,
    /// (rate, bars) the band table was built for, and the band table.
    bands_for: (u32, usize),
    bands: Vec<(f32, f32)>,
    last_head: u64,
    stale: f32,
    synth_t: f64,
    /// Fresh samples are coming in (playing, not stale).
    pub live: bool,
    /// Smoothed overall level 0..1 (slow; "how loud is the passage").
    pub level: f32,
    /// Smoothed low-end level 0..1.
    pub bass: f32,
    /// Onset pulse: jumps to ~1 on a kick / transient, decays in ~0.25 s.
    pub beat: f32,
    flux_avg: f32,
    prev_low: f32,
    refractory: f32,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Analyzer {
        Analyzer {
            fft: Fft::new(FFT_N),
            samples: vec![0.0; FFT_N],
            mags: vec![0.0; FFT_N / 2],
            bars: Vec::new(),
            peaks: Vec::new(),
            bands_for: (0, 0),
            bands: Vec::new(),
            last_head: 0,
            stale: 1.0,
            synth_t: 0.0,
            live: false,
            level: 0.0,
            bass: 0.0,
            beat: 0.0,
            flux_avg: 0.0,
            prev_low: 0.0,
            refractory: 0.0,
        }
    }

    /// Pull the newest samples (or the synthetic signal) and update the
    /// `nbars` bands for a frame `dt` seconds after the previous one.
    pub fn update(&mut self, tap: Option<&SampleTap>, synth: bool, dt: f32, nbars: usize, playing: bool) {
        let rate;
        let mut live = false;
        if synth {
            self.synth_t += dt as f64;
            rate = 44_100;
            synth_signal(self.synth_t, rate as f64, &mut self.samples);
            live = true;
        } else if let Some(tap) = tap {
            rate = tap.rate();
            let head = tap.read_latest(&mut self.samples);
            if head != self.last_head {
                self.last_head = head;
                self.stale = 0.0;
            } else {
                self.stale += dt;
            }
            live = playing && self.stale < 0.12;
        } else {
            rate = 44_100;
        }
        self.live = live;
        if !live {
            self.samples.iter_mut().for_each(|x| *x = 0.0);
        }
        if self.bands_for != (rate, nbars) {
            self.bands_for = (rate, nbars);
            let (lo, hi) = (45.0f32, (rate as f32 / 2.0 * 0.92).min(17_000.0));
            self.bands = (0..nbars)
                .map(|i| {
                    let a = lo * (hi / lo).powf(i as f32 / nbars as f32);
                    let b = lo * (hi / lo).powf((i + 1) as f32 / nbars as f32);
                    (a, b)
                })
                .collect();
            self.bars = vec![0.0; nbars];
            self.peaks = vec![(0.0, 0.0, 0.0); nbars];
        }
        if live {
            self.fft.magnitudes(&self.samples, &mut self.mags);
        } else {
            self.mags.iter_mut().for_each(|x| *x = 0.0);
        }
        let bin_hz = rate as f32 / FFT_N as f32;
        for i in 0..nbars {
            let (a, b) = self.bands[i];
            let (ba, bb) = (a / bin_hz, b / bin_hz);
            let mag = if bb - ba < 1.0 {
                // Narrow low band: interpolate at its centre.
                let c = ((ba + bb) / 2.0).max(0.0);
                let j = (c.floor() as usize).min(self.mags.len() - 2);
                let f = c - j as f32;
                self.mags[j] * (1.0 - f) + self.mags[j + 1] * f
            } else {
                // RMS over the band (a max over many bins would inflate the
                // wide high bands).
                let (j0, j1) = (ba.round() as usize, (bb.round() as usize).min(self.mags.len()));
                let bins = &self.mags[j0.min(j1.saturating_sub(1))..j1];
                (bins.iter().map(|x| x * x).sum::<f32>() / bins.len().max(1) as f32).sqrt() * 1.4
            };
            // Tilt +3 dB/octave around 1 kHz so highs register like the ear hears them.
            let fc = (a * b).sqrt();
            let db = 20.0 * (mag + 1e-9).log10() + 3.0 * (fc / 1000.0).log2();
            let level = ((db + 58.0) / 54.0).clamp(0.0, 1.0);
            let bar = &mut self.bars[i];
            if level > *bar {
                *bar += (level - *bar) * (1.0 - (-dt / 0.025).exp());
            } else {
                *bar = (*bar - dt * 1.9).max(level);
            }
            let (pk, hold, vel) = &mut self.peaks[i];
            if *bar >= *pk {
                *pk = *bar;
                *hold = 0.45;
                *vel = 0.0;
            } else if *hold > 0.0 {
                *hold -= dt;
            } else {
                *vel += dt * 2.6;
                *pk = (*pk - *vel * dt).max(*bar).max(0.0);
            }
        }
        self.follow(dt, bin_hz);
    }

    /// Loudness follower and onset detector (low-band energy rising well
    /// above its running average).
    fn follow(&mut self, dt: f32, bin_hz: f32) {
        let n = self.bars.len().max(1);
        let mean = self.bars.iter().sum::<f32>() / n as f32;
        let k = |tau: f32| 1.0 - (-dt / tau).exp();
        let up = mean > self.level;
        self.level += (mean - self.level) * k(if up { 0.12 } else { 0.6 });
        // Low end: 40..160 Hz energy straight from the spectrum.
        let (j0, j1) = ((40.0 / bin_hz) as usize, ((160.0 / bin_hz) as usize).max(1));
        let j1 = j1.min(self.mags.len());
        let low = if j0 < j1 { self.mags[j0..j1].iter().map(|x| x * x).sum::<f32>().sqrt() } else { 0.0 };
        let low_db = ((20.0 * (low + 1e-9).log10() + 50.0) / 46.0).clamp(0.0, 1.0);
        let up = low_db > self.bass;
        self.bass += (low_db - self.bass) * k(if up { 0.03 } else { 0.25 });
        let flux = (low_db - self.prev_low).max(0.0);
        self.prev_low = low_db;
        self.flux_avg += (flux - self.flux_avg) * k(0.5);
        self.refractory = (self.refractory - dt).max(0.0);
        if self.live && self.refractory <= 0.0 && flux > 0.045 && flux > self.flux_avg * 2.6 && low_db > 0.35 {
            self.beat = (self.beat + 0.6 + flux * 4.0).min(1.0);
            self.refractory = 0.18;
        }
        self.beat *= (-dt / 0.22).exp();
        if !self.live {
            self.beat *= (-dt / 0.1).exp();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_finds_a_sine_at_its_bin() {
        let mut f = Fft::new(FFT_N);
        let k = 64usize;
        let x: Vec<f32> = (0..FFT_N).map(|i| (2.0 * std::f32::consts::PI * k as f32 * i as f32 / FFT_N as f32).sin()).collect();
        let mut out = vec![0.0; FFT_N / 2];
        f.magnitudes(&x, &mut out);
        let (best, &peak) = out.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
        assert_eq!(best, k);
        assert!((peak - 1.0).abs() < 0.1, "peak {peak}");
    }

    #[test]
    fn synthetic_signal_lights_bands_and_beats() {
        let mut a = Analyzer::new();
        let mut beats = 0;
        let mut was = 0.0;
        for _ in 0..240 {
            a.update(None, true, 1.0 / 60.0, 48, true);
            if a.beat > 0.5 && was <= 0.5 {
                beats += 1;
            }
            was = a.beat;
        }
        assert_eq!(a.bars.len(), 48);
        assert!(a.bars.iter().any(|&b| b > 0.3));
        assert!(a.level > 0.05);
        // Kick every 0.5 s over 4 s.
        assert!((4..=10).contains(&beats), "beats {beats}");
        // Silence decays everything.
        for _ in 0..120 {
            a.update(None, false, 1.0 / 60.0, 48, false);
        }
        assert!(a.bars.iter().all(|&b| b < 1e-3) && a.beat < 0.01);
    }
}
