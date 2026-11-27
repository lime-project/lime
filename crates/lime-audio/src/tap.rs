//! Lock-free sample tap for visualizers.
//!
//! The render callback writes the last [`TAP_LEN`] rendered frames, folded
//! to mono, into a fixed ring of atomics (post-EQ, before the volume stage so
//! a quiet or muted player still has something to show). The UI thread
//! copies out the most recent window whenever it likes. The writer never
//! allocates, locks or waits; a reader that races a wrap may see a few
//! samples from the next block, which is harmless for display purposes.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Ring length in mono frames (power of two).
pub const TAP_LEN: usize = 4096;
const MASK: u64 = TAP_LEN as u64 - 1;

pub struct SampleTap {
    ring: Box<[AtomicU32]>,
    /// Total mono frames ever written (the ring head).
    written: AtomicU64,
    rate: AtomicU32,
    /// Audible track position (s, f64 bits) at the end of the last block;
    /// NaN bits when nothing is audible.
    position: AtomicU64,
}

impl SampleTap {
    pub fn new() -> Self {
        SampleTap {
            ring: (0..TAP_LEN).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            rate: AtomicU32::new(44_100),
            position: AtomicU64::new(f64::NAN.to_bits()),
        }
    }

    /// Output sample rate of the samples in the ring.
    pub fn rate(&self) -> u32 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Total frames written so far; it stops advancing while the output is
    /// paused or idle, so readers can tell stale data apart.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Audible track position (seconds) at the newest sample, if any.
    pub fn position(&self) -> Option<f64> {
        let p = f64::from_bits(self.position.load(Ordering::Relaxed));
        (!p.is_nan()).then_some(p)
    }

    /// Copy the newest `out.len()` (≤ [`TAP_LEN`]) mono samples, oldest
    /// first. Returns the ring head at the time of the copy.
    pub fn read_latest(&self, out: &mut [f32]) -> u64 {
        let n = out.len().min(TAP_LEN);
        let head = self.written.load(Ordering::Acquire);
        let start = head.wrapping_sub(n as u64);
        for (i, o) in out[..n].iter_mut().enumerate() {
            let idx = (start.wrapping_add(i as u64) & MASK) as usize;
            *o = if head < n as u64 && (i as u64) < n as u64 - head {
                0.0
            } else {
                f32::from_bits(self.ring[idx].load(Ordering::Relaxed))
            };
        }
        out[n..].fill(0.0);
        head
    }

    pub(crate) fn set_rate(&self, rate: u32) {
        self.rate.store(rate.max(1), Ordering::Relaxed);
    }

    pub(crate) fn set_position(&self, pos: Option<f64>) {
        self.position
            .store(pos.unwrap_or(f64::NAN).to_bits(), Ordering::Relaxed);
    }

    /// Append interleaved frames (audio thread; no allocation, no locks).
    pub(crate) fn push_interleaved(&self, data: &[f32], channels: usize) {
        let ch = channels.max(1);
        let k = 1.0 / ch as f32;
        let mut head = self.written.load(Ordering::Relaxed);
        for f in data.chunks_exact(ch) {
            let m = f.iter().sum::<f32>() * k;
            self.ring[(head & MASK) as usize].store(m.to_bits(), Ordering::Relaxed);
            head = head.wrapping_add(1);
        }
        self.written.store(head, Ordering::Release);
    }
}

impl Default for SampleTap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_to_mono_and_reads_newest() {
        let t = SampleTap::new();
        let mut out = [9.0f32; 4];
        assert_eq!(t.read_latest(&mut out), 0);
        assert_eq!(out, [0.0; 4]);
        t.push_interleaved(&[1.0, 0.0, 0.5, 0.5, -1.0, -1.0], 2);
        let n = t.read_latest(&mut out);
        assert_eq!(n, 3);
        assert_eq!(out, [0.0, 0.5, 0.5, -1.0]);
        // Wrap around the ring.
        let block: Vec<f32> = (0..TAP_LEN + 10).map(|i| i as f32).collect();
        t.push_interleaved(&block, 1);
        let mut last = [0.0f32; 3];
        t.read_latest(&mut last);
        let e = (TAP_LEN + 9) as f32;
        assert_eq!(last, [e - 2.0, e - 1.0, e]);
    }
}
