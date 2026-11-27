//! Test helpers: temporary directories and a minimal WAV writer.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "lime-audio-test-{}-{}-{}",
            tag,
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 16-bit PCM WAV from interleaved f32.
pub fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
    let data: Vec<i16> = samples.iter().map(|x| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect();
    write_wav_i16(path, rate, channels, &data);
}

pub fn write_wav_i16(path: &Path, rate: u32, channels: u16, data: &[i16]) {
    let mut v = Vec::with_capacity(44 + data.len() * 2);
    let bytes = (data.len() * 2) as u32;
    v.extend(b"RIFF");
    v.extend((36 + bytes).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(channels.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * channels as u32 * 2).to_le_bytes());
    v.extend((channels * 2).to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(bytes.to_le_bytes());
    for s in data {
        v.extend(s.to_le_bytes());
    }
    std::fs::write(path, v).unwrap();
}

/// Mono-content stereo WAV whose samples encode (`base` + frame index)
/// modulo 32768 — lets tests identify exactly which frame they hear.
pub fn write_index_wav(path: &Path, rate: u32, frames: usize, base: i32) {
    let mut d = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = ((base + i as i32) % 32768) as i16;
        d.push(v);
        d.push(v);
    }
    write_wav_i16(path, rate, 2, &d);
}

/// Decode a sample written by [`write_index_wav`].
pub fn index_of(x: f32) -> i32 {
    (x * 32768.0).round() as i32
}
