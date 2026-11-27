//! Decoding (symphonia) and the PCM conditioning chain for iPod targets:
//! downmix (>2 ch → stereo), resample (rubato), and requantise with TPDF
//! dither. When nothing needs changing, integer samples pass through
//! untouched (bit-exact).

use crate::Error;
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{CodecType, Decoder, DecoderOptions, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, Value};
use symphonia::core::probe::Hint;

/// What the decoder reports about the source.
#[derive(Debug, Clone, Copy)]
pub struct SourceFormat {
    pub rate: u32,
    pub channels: usize,
    /// Bit depth of an integer (lossless) source; `None` for lossy/float.
    pub bits: Option<u32>,
    /// Exact frame count after gapless trimming, when known.
    pub frames: Option<u64>,
    pub codec: CodecType,
}

pub enum Block {
    /// Interleaved, LSB-aligned at `SourceFormat::bits`.
    Int(Vec<i32>),
    /// Interleaved, full scale ±1.0.
    Float(Vec<f32>),
}

pub struct Source {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    pub info: SourceFormat,
    channel_mask: Option<Channels>,
    /// Raw-timeline trim window (iTunSMPB of AAC sources).
    lo: u64,
    hi: Option<u64>,
    pos: u64,
}

fn find_smpb(rev: Option<&MetadataRevision>) -> Option<(u64, u64)> {
    rev?.tags().iter().find_map(|t| {
        if !t.key.to_ascii_lowercase().ends_with("itunsmpb") {
            return None;
        }
        let Value::String(s) = &t.value else { return None };
        let f: Vec<&str> = s.split_whitespace().collect();
        let delay = u64::from_str_radix(f.get(1)?, 16).ok()?;
        let frames = u64::from_str_radix(f.get(3)?, 16).ok()?;
        (frames > 0).then_some((delay, frames))
    })
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path)?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let fmt_opts = FormatOptions { enable_gapless: true, ..Default::default() };
        let mut probed = symphonia::default::get_probe()
            .format(&hint, mss, &fmt_opts, &MetadataOptions::default())
            .map_err(|e| Error::Decode(format!("unsupported file format ({e})")))?;
        let mut smpb = probed.metadata.get().and_then(|m| find_smpb(m.current()));
        let mut format = probed.format;
        if smpb.is_none() {
            smpb = find_smpb(format.metadata().current());
        }
        let track = format.default_track().ok_or_else(|| Error::Decode("no audio track".into()))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| Error::Decode(format!("unsupported codec ({e})")))?;
        let rate = params.sample_rate.ok_or_else(|| Error::Decode("unknown sample rate".into()))?;
        let channels = params.channels.map(|c| c.count()).unwrap_or(0);
        let lossless = matches!(params.codec, CODEC_TYPE_FLAC | CODEC_TYPE_ALAC)
            || symphonia::default::get_codecs().get_codec(params.codec).is_some_and(|d| d.short_name.starts_with("pcm"));
        let bits = if lossless { params.bits_per_sample.filter(|b| (8..=32).contains(b)) } else { None };
        let (lo, hi) = match smpb {
            Some((d, n)) if params.delay.is_none() => (d, Some(d + n)),
            _ => (0, None),
        };
        let frames = match hi {
            Some(h) => Some(h - lo),
            None => params.n_frames,
        };
        Ok(Self {
            format,
            decoder,
            track_id,
            info: SourceFormat { rate, channels, bits, frames, codec: params.codec },
            channel_mask: params.channels,
            lo,
            hi,
            pos: 0,
        })
    }

    pub fn channel_mask(&self) -> Option<Channels> {
        self.channel_mask
    }

    /// Next block, or `None` at end of stream. Channel count is taken from
    /// the first block if the container did not state it.
    pub fn next_block(&mut self) -> Result<Option<Block>, Error> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(Error::Decode(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            if let Some(hi) = self.hi {
                if self.pos >= hi {
                    return Ok(None);
                }
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(b) => b,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(Error::Decode(e.to_string())),
            };
            let spec = *buf.spec();
            let n = buf.frames();
            if n == 0 {
                continue;
            }
            let ch = spec.channels.count();
            if self.info.channels == 0 {
                self.info.channels = ch;
                self.channel_mask = Some(spec.channels);
            }
            if ch != self.info.channels {
                return Err(Error::Decode("channel count changed mid-stream".into()));
            }
            let start = self.pos;
            self.pos += n as u64;
            let a = start.max(self.lo).min(start + n as u64);
            let b = self.hi.map_or(start + n as u64, |h| h.min(start + n as u64)).max(a);
            let (skip, take) = ((a - start) as usize, (b - a) as usize);
            if take == 0 {
                continue;
            }
            let range = skip * ch..(skip + take) * ch;
            return Ok(Some(match self.info.bits {
                Some(bits) => {
                    let mut sb = SampleBuffer::<i32>::new(buf.capacity() as u64, spec);
                    sb.copy_interleaved_ref(buf);
                    let sh = 32 - bits;
                    Block::Int(sb.samples()[range].iter().map(|&s| s >> sh).collect())
                }
                None => {
                    let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
                    sb.copy_interleaved_ref(buf);
                    Block::Float(sb.samples()[range].to_vec())
                }
            }));
        }
    }
}

/// Stereo downmix matrix for a channel mask (rows: source channels in
/// interleave order; (left, right) gains), normalised so it cannot clip.
pub fn downmix_matrix(mask: Option<Channels>, channels: usize) -> Vec<(f32, f32)> {
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let positions: Vec<Channels> = match mask {
        Some(m) if m.count() == channels => m.iter().collect(),
        _ => Vec::new(),
    };
    let mut rows: Vec<(f32, f32)> = (0..channels)
        .map(|i| match positions.get(i).copied() {
            Some(c) if c == Channels::FRONT_LEFT || c == Channels::FRONT_LEFT_CENTRE || c == Channels::FRONT_LEFT_WIDE => (1.0, 0.0),
            Some(c) if c == Channels::FRONT_RIGHT || c == Channels::FRONT_RIGHT_CENTRE || c == Channels::FRONT_RIGHT_WIDE => (0.0, 1.0),
            Some(c) if c == Channels::FRONT_CENTRE => (H, H),
            Some(c) if c == Channels::LFE1 || c == Channels::LFE2 => (0.0, 0.0),
            Some(c) if c == Channels::SIDE_LEFT || c == Channels::REAR_LEFT || c == Channels::REAR_LEFT_CENTRE => (H, 0.0),
            Some(c) if c == Channels::SIDE_RIGHT || c == Channels::REAR_RIGHT || c == Channels::REAR_RIGHT_CENTRE => (0.0, H),
            Some(_) => (0.5, 0.5),
            // Unknown layout: WAV order FL FR FC LFE BL BR SL SR.
            None => match i {
                0 => (1.0, 0.0),
                1 => (0.0, 1.0),
                2 => (H, H),
                3 => (0.0, 0.0),
                i if i % 2 == 0 => (H, 0.0),
                _ => (0.0, H),
            },
        })
        .collect();
    let sl: f32 = rows.iter().map(|r| r.0).sum();
    let sr: f32 = rows.iter().map(|r| r.1).sum();
    let norm = sl.max(sr).max(1.0);
    for r in &mut rows {
        r.0 /= norm;
        r.1 /= norm;
    }
    rows
}

/// iPod-safe output rate for a source rate (family-preserving).
pub fn target_rate(src: u32, max_rate: u32, aac: bool) -> u32 {
    let max_rate = max_rate.max(8000);
    if aac {
        // The Windows AAC encoder takes 44.1 or 48 kHz only.
        return if src.is_multiple_of(11025) || src < 44100 { 44100 } else { 48000 }.min(max_rate.max(44100));
    }
    if src <= max_rate {
        return src;
    }
    if src.is_multiple_of(44100) && max_rate >= 44100 {
        44100
    } else if max_rate >= 48000 {
        48000
    } else {
        max_rate
    }
}

/// Fixed-ratio resampler with delay compensation and exact output length.
pub struct Resample {
    rs: FftFixedIn<f32>,
    ch: usize,
    pending: Vec<Vec<f32>>,
    skip: usize,
    in_frames: u64,
    out_frames: u64,
    ratio: (u64, u64),
}

const RS_CHUNK: usize = 4096;

impl Resample {
    pub fn new(from: u32, to: u32, ch: usize) -> Result<Self, Error> {
        let rs = FftFixedIn::<f32>::new(from as usize, to as usize, RS_CHUNK, 2, ch).map_err(|e| Error::Encode(format!("resampler: {e}")))?;
        let skip = rs.output_delay();
        Ok(Self { rs, ch, pending: vec![Vec::new(); ch], skip, in_frames: 0, out_frames: 0, ratio: (to as u64, from as u64) })
    }

    /// Feed interleaved input; append interleaved output to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), Error> {
        let n = input.len() / self.ch;
        self.in_frames += n as u64;
        for (i, s) in input.iter().enumerate() {
            self.pending[i % self.ch].push(*s);
        }
        while self.pending[0].len() >= self.rs.input_frames_next() {
            let need = self.rs.input_frames_next();
            let chunk: Vec<Vec<f32>> = self.pending.iter_mut().map(|p| p.drain(..need).collect()).collect();
            let res = self.rs.process(&chunk, None).map_err(|e| Error::Encode(format!("resampler: {e}")))?;
            self.emit(&res, out, None);
        }
        Ok(())
    }

    /// Flush: pad with silence until the expected length is produced.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), Error> {
        let expected = (self.in_frames * self.ratio.0).div_ceil(self.ratio.1);
        let mut guard = 0;
        while self.out_frames < expected && guard < 64 {
            guard += 1;
            let need = self.rs.input_frames_next();
            let chunk: Vec<Vec<f32>> = self
                .pending
                .iter_mut()
                .map(|p| {
                    let mut v: Vec<f32> = std::mem::take(p);
                    v.resize(need, 0.0);
                    v
                })
                .collect();
            let res = self.rs.process(&chunk, None).map_err(|e| Error::Encode(format!("resampler: {e}")))?;
            self.emit(&res, out, Some(expected));
        }
        Ok(())
    }

    fn emit(&mut self, res: &[Vec<f32>], out: &mut Vec<f32>, cap: Option<u64>) {
        let n = res[0].len();
        let start = self.skip.min(n);
        self.skip -= start;
        let mut take = n - start;
        if let Some(c) = cap {
            take = take.min(c.saturating_sub(self.out_frames) as usize);
        }
        for i in start..start + take {
            for c in res {
                out.push(c[i]);
            }
        }
        self.out_frames += take as u64;
    }
}

/// TPDF-dithered requantiser from float to `bits`-bit integers.
pub struct Quantizer {
    bits: u32,
    rng: u64,
}

impl Quantizer {
    pub fn new(bits: u32) -> Self {
        Self { bits, rng: 0x2545_F491_4F6C_DD1D }
    }

    #[inline]
    fn rand(&mut self) -> f32 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let v = self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 40) as f32 / (1u64 << 24) as f32
    }

    pub fn quantize(&mut self, input: &[f32], out: &mut Vec<i32>) {
        let scale = (1u64 << (self.bits - 1)) as f32;
        let max = scale - 1.0;
        for &x in input {
            let d = self.rand() - self.rand(); // TPDF, ±1 LSB
            let v = (x * scale + d).round().clamp(-scale, max);
            out.push(v as i32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates() {
        assert_eq!(target_rate(44100, 48000, false), 44100);
        assert_eq!(target_rate(88200, 48000, false), 44100);
        assert_eq!(target_rate(176400, 48000, false), 44100);
        assert_eq!(target_rate(96000, 48000, false), 48000);
        assert_eq!(target_rate(192000, 48000, false), 48000);
        assert_eq!(target_rate(32000, 48000, false), 32000);
        assert_eq!(target_rate(32000, 48000, true), 44100);
        assert_eq!(target_rate(96000, 48000, true), 48000);
        assert_eq!(target_rate(88200, 48000, true), 44100);
    }

    #[test]
    fn downmix_51_normalised() {
        let m = Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::FRONT_CENTRE | Channels::LFE1 | Channels::SIDE_LEFT | Channels::SIDE_RIGHT;
        let rows = downmix_matrix(Some(m), 6);
        let sl: f32 = rows.iter().map(|r| r.0).sum();
        assert!((sl - 1.0).abs() < 1e-6);
        assert_eq!(rows[3], (0.0, 0.0));
    }

    #[test]
    fn resample_length_exact() {
        let mut r = Resample::new(96000, 48000, 2).unwrap();
        let input: Vec<f32> = (0..2 * 96001).map(|i| ((i / 2) as f32 * 0.01).sin() * 0.5).collect();
        let mut out = Vec::new();
        for c in input.chunks(2 * 1000) {
            r.push(c, &mut out).unwrap();
        }
        r.finish(&mut out).unwrap();
        assert_eq!(out.len() / 2, 48001);
    }
}
