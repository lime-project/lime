//! Decoder wrapper (symphonia) + format conversion to the device layout.
//!
//! Sample accuracy:
//! * MP3: symphonia trims LAME/Xing encoder delay and padding itself
//!   (`enable_gapless`).
//! * MP4/AAC (and anything else without codec-level delay info): the
//!   `iTunSMPB` tag (or a caller-supplied [`GaplessInfo`]) gives priming and
//!   padding, trimmed here by timestamp.
//! * Seeks land on the exact requested frame: the decoder seeks to the
//!   preceding packet and the frames before the target are discarded.

use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, Value};
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

/// Encoder delay / padding of a track (frames at the track's own rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GaplessInfo {
    /// Priming frames to drop at the start.
    pub delay: u32,
    /// Padding frames to drop at the end.
    pub padding: u32,
    /// Valid frame count (0 = unknown → only `delay`/`padding` are used).
    pub frames: u64,
}

/// Parse an `iTunSMPB` value: " 00000000 DDDDDDDD PPPPPPPP NNNNNNNNNNNNNNNN …"
/// (hex fields: reserved, delay, padding, original sample count). Lenient on
/// whitespace; rejects a zero sample count like reference decoders do.
pub fn parse_itunsmpb(s: &str) -> Option<GaplessInfo> {
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 4 {
        return None;
    }
    let delay = u32::from_str_radix(f[1], 16).ok()?;
    let padding = u32::from_str_radix(f[2], 16).ok()?;
    let frames = u64::from_str_radix(f[3], 16).ok()?;
    (frames > 0).then_some(GaplessInfo { delay, padding, frames })
}

/// Which part of a decoded block (starting at raw frame `start`, `n` frames)
/// lies inside the window `[lo, hi)`. Returns (skip, take).
pub(crate) fn trim_window(start: u64, n: usize, lo: u64, hi: Option<u64>) -> (usize, usize) {
    let end = start + n as u64;
    let a = start.max(lo).min(end);
    let b = hi.map_or(end, |h| h.min(end)).max(a);
    ((a - start) as usize, (b - a) as usize)
}

/// Run decoder code on an untrusted file. Its demuxers and codecs can panic
/// on malformed input (AAC does); that must fail the file, never take down
/// the playback, loudness or download-check thread that is reading it.
pub(crate) fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(BROKEN.into()))
}

const BROKEN: &str = "The file is damaged";

/// Formats worth decoding: a made-up header (0 channels, 4 GHz) would
/// otherwise reach the resampler, which allocates by sample rate.
fn sane_format(rate: u32, channels: usize) -> bool {
    (1_000..=1_536_000).contains(&rate) && (1..=32).contains(&channels)
}

pub struct Source {
    /// A decoder panicked: its state is unknown, so it isn't used again.
    broken: bool,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    pub rate: u32,
    time_base: Option<TimeBase>,
    /// Delay already removed by the codec/demuxer (MP3 LAME) — only used to
    /// map seek targets to the raw timeline.
    codec_delay: u64,
    /// Our own trimming (iTunSMPB): raw-timeline frame window.
    manual: Option<GaplessInfo>,
    /// Discard raw frames before this (seek target / priming).
    lo: u64,
    hi: Option<u64>,
    pub length: Option<f64>,
}

fn find_smpb(rev: Option<&MetadataRevision>) -> Option<GaplessInfo> {
    rev?.tags().iter().find_map(|t| {
        if !t.key.to_ascii_lowercase().ends_with("itunsmpb") {
            return None;
        }
        match &t.value {
            Value::String(s) => parse_itunsmpb(s),
            _ => None,
        }
    })
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with(path, None)
    }

    /// Open; `fallback` gapless info is used when the file carries none.
    pub fn open_with(path: &Path, fallback: Option<GaplessInfo>) -> Result<Self, String> {
        guarded(|| Self::open_inner(path, fallback))
    }

    fn open_inner(path: &Path, fallback: Option<GaplessInfo>) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let fmt_opts = FormatOptions { enable_gapless: true, ..Default::default() };
        let mut probed = symphonia::default::get_probe()
            .format(&hint, mss, &fmt_opts, &MetadataOptions::default())
            .map_err(|e| format!("Unsupported file format ({e})"))?;
        let mut smpb = probed.metadata.get().and_then(|m| find_smpb(m.current()));
        let mut format = probed.format;
        if smpb.is_none() {
            smpb = find_smpb(format.metadata().current());
        }
        // The first audio track there is a decoder for. Not the container's
        // default track: in a music video (MP4 / M4V / MOV) that is the
        // video, and its audio comes second.
        let codecs = symphonia::default::get_codecs();
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some() && codecs.get_codec(t.codec_params.codec).is_some())
            .or_else(|| format.default_track())
            .ok_or_else(|| "no audio track".to_string())?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let decoder = codecs
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("Unsupported codec ({e})"))?;
        let rate = params.sample_rate.ok_or("unknown sample rate")?;
        if !sane_format(rate, params.channels.map_or(1, |c| c.count())) {
            return Err(BROKEN.into());
        }
        let codec_delay = params.delay.unwrap_or(0) as u64;
        let manual = if params.delay.is_some() { None } else { smpb.or(fallback) };
        let (lo, hi, length) = match manual {
            Some(g) => {
                let lo = g.delay as u64;
                let hi = if g.frames > 0 {
                    Some(lo + g.frames)
                } else {
                    params.n_frames.map(|n| n.saturating_sub(g.padding as u64))
                };
                (lo, hi, hi.map(|h| h.saturating_sub(lo) as f64 / rate as f64))
            }
            None => (0, None, params.n_frames.map(|n| n as f64 / rate as f64)),
        };
        Ok(Self { broken: false, format, decoder, track_id, rate, time_base: params.time_base, codec_delay, manual, lo, hi, length })
    }

    /// Timestamp → frames at the track rate.
    fn ts_to_frames(&self, ts: u64) -> u64 {
        match self.time_base {
            Some(tb) if !(tb.numer == 1 && tb.denom == self.rate) => {
                (ts as u128 * tb.numer as u128 * self.rate as u128 / tb.denom.max(1) as u128) as u64
            }
            _ => ts,
        }
    }

    fn frames_to_ts(&self, f: u64) -> u64 {
        match self.time_base {
            Some(tb) if !(tb.numer == 1 && tb.denom == self.rate) => {
                (f as u128 * tb.denom as u128 / (tb.numer.max(1) as u128 * self.rate as u128)) as u64
            }
            _ => f,
        }
    }

    /// Next block of interleaved f32 samples; Ok(None) at end of stream.
    /// Also returns the block's (rate, channels), which may change mid-stream.
    pub fn next_block(&mut self) -> Result<Option<(Vec<f32>, u32, usize)>, String> {
        self.guard(Self::next_block_inner)
    }

    fn guard<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.broken {
            return Err(BROKEN.into());
        }
        self.broken = true; // stays set if `f` panics
        guarded(|| {
            let r = f(self);
            self.broken = false;
            r
        })
    }

    fn next_block_inner(&mut self) -> Result<Option<(Vec<f32>, u32, usize)>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let start = self.ts_to_frames(packet.ts()) + packet.trim_start() as u64;
            if let Some(hi) = self.hi {
                if start >= hi {
                    return Ok(None);
                }
            }
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    let spec = *buf.spec();
                    let n = buf.frames();
                    if !sane_format(spec.rate, spec.channels.count()) {
                        return Err(BROKEN.into());
                    }
                    if n == 0 {
                        continue;
                    }
                    let (skip, take) = trim_window(start, n, self.lo, self.hi);
                    if take == 0 {
                        continue;
                    }
                    let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
                    sb.copy_interleaved_ref(buf);
                    let ch = spec.channels.count();
                    let s = sb.samples();
                    return Ok(Some((s[skip * ch..(skip + take) * ch].to_vec(), spec.rate, ch)));
                }
                // A corrupt packet: skip it, like a tolerant decoder would.
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Seek so that the next decoded frame is exactly at `secs` (track
    /// timeline, i.e. after priming). Returns the position reached.
    pub fn seek(&mut self, secs: f64) -> Result<f64, String> {
        self.guard(|s| s.seek_inner(secs))
    }

    fn seek_inner(&mut self, secs: f64) -> Result<f64, String> {
        let secs = secs.max(0.0);
        let target = (secs * self.rate as f64).round() as u64;
        let (seek_to, raw_target) = match self.manual {
            Some(g) => {
                let raw = target + g.delay as u64;
                (SeekTo::TimeStamp { ts: self.frames_to_ts(raw), track_id: self.track_id }, raw)
            }
            None => (
                SeekTo::Time { time: Time::from(secs), track_id: Some(self.track_id) },
                target + self.codec_delay,
            ),
        };
        self.format
            .seek(SeekMode::Accurate, seek_to)
            .map_err(|e| format!("Unable to seek to {secs:.3} ({e})"))?;
        self.decoder.reset();
        let base = self.manual.map_or(0, |g| g.delay as u64);
        self.lo = raw_target.max(base);
        Ok(target as f64 / self.rate as f64)
    }
}

/// Converts arbitrary (rate, channels) blocks to the fixed device format.
///
/// The resampler's group delay is compensated (leading output dropped,
/// tail flushed on [`Converter::drain`]) so the output length is exactly
/// `input × out_rate / in_rate` — needed for sample-accurate gapless joins
/// and positions.
pub struct Converter {
    out_rate: u32,
    out_ch: usize,
    in_rate: u32,
    in_ch: usize,
    rs: Option<FftFixedIn<f32>>,
    /// Pending planar input not yet consumed by the resampler.
    pending: Vec<Vec<f32>>,
    /// Output frames still to drop (resampler delay).
    skip_out: usize,
    in_total: u64,
    out_total: u64,
}

const CHUNK: usize = 1024;

impl Converter {
    pub fn new(out_rate: u32, out_ch: usize) -> Self {
        Self {
            out_rate,
            out_ch,
            in_rate: 0,
            in_ch: 0,
            rs: None,
            pending: Vec::new(),
            skip_out: 0,
            in_total: 0,
            out_total: 0,
        }
    }

    /// Output frames owed for input already pushed (resampler latency).
    pub fn pending_out_frames(&self) -> u64 {
        if self.rs.is_none() {
            return 0;
        }
        (self.in_total * self.out_rate as u64 / self.in_rate.max(1) as u64).saturating_sub(self.out_total)
    }

    fn reconfigure(&mut self, rate: u32, ch: usize, out: &mut Vec<f32>) {
        self.drain(out);
        self.in_rate = rate;
        self.in_ch = ch;
        self.pending = vec![Vec::new(); self.out_ch];
        self.rs = (rate != self.out_rate).then(|| {
            FftFixedIn::<f32>::new(rate as usize, self.out_rate as usize, CHUNK, 2, self.out_ch).expect("resampler")
        });
        self.restart_counters();
    }

    fn restart_counters(&mut self) {
        self.skip_out = self.rs.as_ref().map_or(0, |r| r.output_delay());
        self.in_total = 0;
        self.out_total = 0;
    }

    fn emit(&mut self, planar: &[Vec<f32>], out: &mut Vec<f32>, limit: Option<u64>) {
        let n = planar.first().map_or(0, Vec::len);
        let skip = self.skip_out.min(n);
        self.skip_out -= skip;
        let mut end = n;
        if let Some(l) = limit {
            end = end.min(skip + l.saturating_sub(self.out_total) as usize);
        }
        if end > skip {
            interleave_range(planar, skip, end, out);
            self.out_total += (end - skip) as u64;
        }
    }

    /// Feed interleaved input; appends interleaved device-format output.
    pub fn push(&mut self, input: &[f32], rate: u32, ch: usize, gain: f32, out: &mut Vec<f32>) {
        if rate != self.in_rate || ch != self.in_ch {
            self.reconfigure(rate, ch, out);
        }
        let frames = input.len() / ch.max(1);
        let mut planar = vec![Vec::with_capacity(frames); self.out_ch];
        for f in input.chunks_exact(ch) {
            for (o, p) in planar.iter_mut().enumerate() {
                p.push(map_channel(f, o, self.out_ch) * gain);
            }
        }
        if self.rs.is_none() {
            interleave_range(&planar, 0, frames, out);
            return;
        }
        self.in_total += frames as u64;
        for (p, add) in self.pending.iter_mut().zip(planar) {
            p.extend(add);
        }
        loop {
            let rs = self.rs.as_mut().expect("resampler");
            let n = rs.input_frames_next();
            if self.pending[0].len() < n {
                break;
            }
            let chunk: Vec<&[f32]> = self.pending.iter().map(|p| &p[..n]).collect();
            let res = rs.process(&chunk, None);
            for p in &mut self.pending {
                p.drain(..n);
            }
            if let Ok(res) = res {
                self.emit(&res, out, None);
            }
        }
    }

    /// Flush resampler tail (end of stream / format change).
    pub fn drain(&mut self, out: &mut Vec<f32>) {
        if self.rs.is_some() {
            let expected = self.in_total * self.out_rate as u64 / self.in_rate.max(1) as u64;
            if !self.pending.is_empty() && !self.pending[0].is_empty() {
                let chunk: Vec<Vec<f32>> = std::mem::take(&mut self.pending);
                let res = self.rs.as_mut().expect("rs").process_partial(Some(&chunk), None);
                self.pending = vec![Vec::new(); self.out_ch];
                if let Ok(res) = res {
                    self.emit(&res, out, Some(expected));
                }
            }
            let mut guard = 0;
            while self.out_total < expected && guard < 16 {
                guard += 1;
                let res = self.rs.as_mut().expect("rs").process_partial::<Vec<f32>>(None, None);
                match res {
                    Ok(res) if res.first().is_some_and(|c| !c.is_empty()) => self.emit(&res, out, Some(expected)),
                    _ => break,
                }
            }
            if let Some(rs) = self.rs.as_mut() {
                rs.reset();
            }
            self.restart_counters();
        }
        for p in &mut self.pending {
            p.clear();
        }
    }

    /// Discard state (seek / manual track change).
    pub fn reset(&mut self) {
        if let Some(rs) = self.rs.as_mut() {
            rs.reset();
        }
        for p in &mut self.pending {
            p.clear();
        }
        self.restart_counters();
    }
}

/// Simple channel mapping into `out_ch` outputs. Mono is duplicated; extra
/// input channels beyond the output count are folded: centre (index 2) and
/// surrounds go to both sides at −3 dB. Good enough for stereo devices.
fn map_channel(frame: &[f32], o: usize, out_ch: usize) -> f32 {
    let n = frame.len();
    if n == 1 {
        return frame[0];
    }
    if n <= out_ch {
        return frame.get(o).copied().unwrap_or(0.0);
    }
    if out_ch == 1 {
        return frame.iter().sum::<f32>() / n as f32;
    }
    if out_ch == 2 && o < 2 {
        const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let mut v = frame[o];
        if n >= 3 {
            v += frame[2] * K;
        }
        // Surround pairs: (4,5) or (6,7) etc. — even = left, odd = right.
        for (i, s) in frame.iter().enumerate().skip(4) {
            if i % 2 == o % 2 {
                v += s * K;
            }
        }
        return v;
    }
    frame.get(o).copied().unwrap_or(0.0)
}

fn interleave_range(planar: &[Vec<f32>], from: usize, to: usize, out: &mut Vec<f32>) {
    out.reserve(to.saturating_sub(from) * planar.len());
    for i in from..to {
        for p in planar {
            out.push(p[i]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smpb_parsing() {
        let s = " 00000000 00000840 000001CA 00000000003F31F6 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000";
        let g = parse_itunsmpb(s).unwrap();
        assert_eq!(g, GaplessInfo { delay: 0x840, padding: 0x1CA, frames: 0x3F31F6 });
        assert!(parse_itunsmpb(" 00000000 00000840 000001CA 0000000000000000").is_none());
        assert!(parse_itunsmpb("garbage").is_none());
    }

    #[test]
    fn trim_windows() {
        // Priming spans the first block entirely and part of the second.
        assert_eq!(trim_window(0, 1024, 2112, Some(2112 + 5000)).1, 0);
        assert_eq!(trim_window(2048, 1024, 2112, Some(7112)), (64, 960));
        // End padding.
        assert_eq!(trim_window(6144, 1024, 2112, Some(7112)), (0, 968));
        assert_eq!(trim_window(7168, 1024, 2112, Some(7112)).1, 0);
        // Unbounded.
        assert_eq!(trim_window(10, 5, 0, None), (0, 5));
    }

    #[test]
    fn resampler_length_is_exact() {
        for (a, b) in [(48000u32, 44100u32), (44100, 48000), (96000, 44100)] {
            let mut c = Converter::new(b, 2);
            let mut out = Vec::new();
            let n = 12_345usize;
            let input = crate::dsp::sine(440.0, 0.5, a, 2, n);
            for chunk in input.chunks(2 * 999) {
                c.push(chunk, a, 2, 1.0, &mut out);
            }
            c.drain(&mut out);
            let expected = n as u64 * b as u64 / a as u64;
            assert_eq!((out.len() / 2) as u64, expected, "{a}->{b}");
            // Delay compensated: the sine starts at phase 0 (value ≈ 0, rising).
            assert!(out[0].abs() < 0.05, "{a}->{b} first {}", out[0]);
        }
    }
}
