//! Lime transcoding for iPod sync: turn any library file into an
//! iPod-playable `.m4a`.
//!
//! * [`transcode`] — one file: decode (symphonia) → downmix/resample/dither
//!   to iPod limits → ALAC (own encoder) or AAC-LC (Windows Media
//!   Foundation, or Apple's encoder on macOS) → MP4 with all tags, front cover, Sound Check and gapless
//!   info.
//! * [`estimate_size`] — output size prediction for the space planner.
//! * [`TranscodeCache`] — content-keyed on-disk cache with LRU eviction and
//!   parallel batch encoding ([`TranscodeCache::transcode_many`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

// AAC-LC: Media Foundation on Windows, AudioToolbox on macOS (same API).
#[cfg(windows)]
mod aac;
#[cfg(target_os = "macos")]
#[path = "aac_mac.rs"]
mod aac;
mod alac;
mod cache;
mod estimate;
mod meta;
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))] // the AAC writer is only used with a system encoder
mod mp4;
mod pcm;

pub use cache::{CacheStats, Job, JobOutput, TranscodeCache};
pub use estimate::{estimate_size, estimate_size_with, SourceDesc};
pub use meta::{itunsmpb, replaygain_to_itunnorm, replaygain_to_soundcheck};

/// Bump whenever encoder output changes; part of every cache key.
/// v2: encoder tag (©too) renamed "aMuse" → "Lime".
pub const ENCODER_VERSION: u32 = 2;

/// AAC bitrates (kbps) every Windows Media Foundation AAC encoder accepts
/// (Microsoft documents exactly these four). Newer Windows builds accept
/// more; [`aac_bitrates`] reports what this machine supports.
pub const AAC_BITRATES: [u32; 4] = [96, 128, 160, 192];

/// Highest AAC bitrate Lime encodes at (kbps). Some Windows builds accept
/// 256 and 320 too, but Microsoft documents only up to 192, so Lime offers
/// the documented range everywhere.
pub const AAC_MAX_KBPS: u32 = 192;

/// AAC bitrates (kbps) Lime encodes at on this machine: the ones the
/// installed encoder accepts (probed once per process) that are in
/// [`AAC_BITRATES`]. Empty without a system AAC encoder (Windows, macOS).
pub fn aac_bitrates() -> &'static [u32] {
    static RATES: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    RATES.get_or_init(|| {
        #[cfg(any(windows, target_os = "macos"))]
        {
            // Probe on a fresh thread: COM apartment state stays untouched.
            let probed = std::thread::spawn(aac::probe_bitrates).join().ok().and_then(|r| r.ok()).unwrap_or_default();
            supported_aac(&probed)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Vec::new()
        }
    })
}

/// The tier bitrates out of the encoder's accepted ones (`probed`); the
/// documented four when probing found none of them.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn supported_aac(probed: &[u32]) -> Vec<u32> {
    let v: Vec<u32> = AAC_BITRATES.iter().copied().filter(|k| probed.contains(k) && *k <= AAC_MAX_KBPS).collect();
    if v.is_empty() {
        AAC_BITRATES.to_vec()
    } else {
        v
    }
}

/// Output profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Apple Lossless in .m4a (≤ `EncodeOptions::max_bits` / `max_rate`).
    Alac,
    /// AAC-LC in .m4a; `kbps` must be one of [`aac_bitrates`] (always
    /// includes [`AAC_BITRATES`]).
    Aac { kbps: u32 },
    /// Copy the file unchanged (already iPod-playable).
    Copy,
}

impl Profile {
    /// Stable short id (cache keys, logs): "alac", "aac192", "copy".
    pub fn id(&self) -> String {
        match self {
            Profile::Alac => "alac".into(),
            Profile::Aac { kbps } => format!("aac{kbps}"),
            Profile::Copy => "copy".into(),
        }
    }

    /// Output file extension.
    pub fn extension(&self, src: &Path) -> String {
        match self {
            Profile::Copy => src.extension().and_then(|e| e.to_str()).unwrap_or("bin").to_ascii_lowercase(),
            _ => "m4a".into(),
        }
    }
}

/// Encoding options. `Default` is iPod classic/nano safe.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EncodeOptions {
    /// Max ALAC bit depth (16 for iPod classic/nano; 24 allowed).
    pub max_bits: u32,
    /// Max output sample rate (48000 for iPods). Higher rates are
    /// converted within their family (88.2/176.4 → 44.1, 96/192 → 48).
    pub max_rate: u32,
    /// Copy text tags.
    pub copy_tags: bool,
    /// Copy the front cover (JPEG/PNG only).
    pub copy_art: bool,
    /// Write Sound Check (`iTunNORM`) from ReplayGain track gain (album
    /// gain as fallback); measure EBU R128 loudness when neither exists.
    pub sound_check: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self { max_bits: 16, max_rate: 48000, copy_tags: true, copy_art: true, sound_check: true }
    }
}

/// Gapless parameters of an AAC output (frames at the output rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gapless {
    /// Encoder priming frames.
    pub delay: u32,
    /// Padding frames after the last real frame.
    pub padding: u32,
    /// Real (original) frame count.
    pub frames: u64,
}

/// What a transcode produced.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodeReport {
    pub profile: Profile,
    /// Output file size.
    pub output_bytes: u64,
    /// Playable duration.
    pub duration_ms: u64,
    /// Audio payload bitrate (excluding tags/art/container).
    pub bitrate_kbps: f64,
    pub sample_rate: u32,
    pub channels: u32,
    /// Output bit depth (16 for AAC).
    pub bits: u32,
    /// Valid audio frames in the output.
    pub frames: u64,
    /// AAC only: priming/padding as written to `iTunSMPB`.
    pub gapless: Option<Gapless>,
    /// device database Sound Check value (also written as `iTunNORM`).
    pub sound_check: Option<u32>,
    /// Wall time spent encoding (0 for cache hits).
    pub encode_secs: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("tags: {0}")]
    Tags(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Transcode `src` into `dst` (written via a temp file, then renamed;
/// an existing `dst` is replaced). `progress` gets 0.0..=1.0.
pub fn transcode(src: &Path, dst: &Path, profile: Profile, opts: &EncodeOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<EncodeReport> {
    let t0 = Instant::now();
    let tmp = sibling(dst, ".lime-part");
    let res = match profile {
        Profile::Copy => copy_file(src, &tmp, cancel),
        Profile::Alac => encode(src, &tmp, profile, opts, progress, cancel),
        Profile::Aac { kbps } => {
            if !aac_bitrates().contains(&kbps) {
                return Err(Error::Unsupported(format!("AAC bitrate {kbps} kbps (supported: {:?})", aac_bitrates())));
            }
            encode(src, &tmp, profile, opts, progress, cancel)
        }
    };
    let mut rep = match res {
        Ok(r) => r,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = replace_file(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    rep.encode_secs = t0.elapsed().as_secs_f64();
    progress(1.0);
    Ok(rep)
}

fn sibling(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

pub(crate) fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    // std::fs::rename replaces an existing file on Windows (MoveFileEx).
    std::fs::rename(from, to)
}

fn copy_file(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<EncodeReport> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let bytes = std::fs::copy(src, dst)?;
    let (duration_ms, rate, ch, bits, br) = match lofty::read_from_path(src) {
        Ok(f) => {
            use lofty::file::AudioFile;
            let p = f.properties();
            (p.duration().as_millis() as u64, p.sample_rate().unwrap_or(0), p.channels().unwrap_or(0) as u32, p.bit_depth().unwrap_or(16) as u32, p.audio_bitrate().unwrap_or(0) as f64)
        }
        Err(_) => (0, 0, 0, 0, 0.0),
    };
    Ok(EncodeReport {
        profile: Profile::Copy,
        output_bytes: bytes,
        duration_ms,
        bitrate_kbps: br,
        sample_rate: rate,
        channels: ch,
        bits,
        frames: duration_ms * rate as u64 / 1000,
        gapless: None,
        sound_check: None,
        encode_secs: 0.0,
    })
}

/// Packet sink for the selected codec.
enum Codec {
    Alac { enc: alac::AlacEncoder, buf: Vec<i32>, pkt: Vec<u8> },
    #[cfg(any(windows, target_os = "macos"))]
    Aac { enc: Box<aac::AacEncoder> },
}

fn encode(src: &Path, dst: &Path, profile: Profile, opts: &EncodeOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<EncodeReport> {
    let tags = if opts.copy_tags || opts.copy_art || opts.sound_check {
        Some(meta::read_source(src, opts.copy_art))
    } else {
        None
    };
    let mut source = pcm::Source::open(src)?;
    let info = source.info;
    if info.channels == 0 {
        return Err(Error::Decode("unknown channel count".into()));
    }
    let in_ch = source.info.channels;
    let is_aac = matches!(profile, Profile::Aac { .. });
    let out_ch = in_ch.min(2);
    let out_rate = pcm::target_rate(info.rate, opts.max_rate, is_aac);
    let out_bits = if is_aac {
        16
    } else {
        match info.bits {
            Some(b) if b > 16 => b.min(opts.max_bits.clamp(16, 24)),
            _ => 16,
        }
    };
    let downmix = in_ch > 2;
    let resample = out_rate != info.rate;
    let int_path = !downmix && !resample && info.bits.is_some_and(|b| b <= out_bits);
    let in_bits = info.bits.unwrap_or(16);

    let mut dm = if downmix { Some(pcm::downmix_matrix(source.channel_mask(), in_ch)) } else { None };
    let mut rs = if resample { Some(pcm::Resample::new(info.rate, out_rate, out_ch)?) } else { None };
    let mut q = pcm::Quantizer::new(out_bits);

    let rg = tags.as_ref().and_then(|t| t.rg_track_gain.or(t.rg_album_gain));
    let mut loud = if opts.sound_check && rg.is_none() {
        ebur128::EbuR128::new(out_ch as u32, out_rate, ebur128::Mode::I | ebur128::Mode::SAMPLE_PEAK).ok()
    } else {
        None
    };

    let mut writer = mp4::Mp4Writer::new(sibling(dst, ".mdat"))?;
    let mut codec = match profile {
        Profile::Alac => Codec::Alac { enc: alac::AlacEncoder::new(out_ch, out_bits), buf: Vec::with_capacity(alac::FRAME_LEN * out_ch), pkt: Vec::new() },
        #[cfg(any(windows, target_os = "macos"))]
        Profile::Aac { kbps } => Codec::Aac { enc: Box::new(aac::AacEncoder::new(out_rate, out_ch as u32, kbps)?) },
        #[cfg(not(any(windows, target_os = "macos")))]
        Profile::Aac { .. } => return Err(Error::Unsupported("AAC encoding is not available on this system yet".into())),
        Profile::Copy => unreachable!(),
    };

    let total_in = info.frames.unwrap_or(0);
    let mut done_in = 0u64;
    let mut out_frames = 0u64;
    let mut fbuf: Vec<f32> = Vec::new();
    let mut mixed: Vec<f32> = Vec::new();
    let mut rsout: Vec<f32> = Vec::new();
    let mut ints: Vec<i32> = Vec::new();
    let mut last_prog = -1.0f32;

    let feed = |ints: &[i32], codec: &mut Codec, writer: &mut mp4::Mp4Writer, loud: &mut Option<ebur128::EbuR128>| -> Result<()> {
        if let Some(l) = loud.as_mut() {
            let s = (1u64 << (out_bits - 1)) as f32;
            let f: Vec<f32> = ints.iter().map(|&x| x as f32 / s).collect();
            let _ = l.add_frames_f32(&f);
        }
        match codec {
            Codec::Alac { enc, buf, pkt } => {
                let full = alac::FRAME_LEN * out_ch;
                let mut rest = ints;
                while !rest.is_empty() {
                    let take = (full - buf.len()).min(rest.len());
                    buf.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];
                    if buf.len() == full {
                        pkt.clear();
                        enc.encode_frame(buf, pkt);
                        writer.write_packet(pkt, alac::FRAME_LEN as u32)?;
                        buf.clear();
                    }
                }
                Ok(())
            }
            #[cfg(any(windows, target_os = "macos"))]
            Codec::Aac { enc } => enc.push(ints, &mut |au| writer.write_packet(au, aac::AAC_FRAME).map_err(Error::from)),
        }
    };

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let Some(block) = source.next_block()? else { break };
        ints.clear();
        let n_in;
        match block {
            pcm::Block::Int(v) if int_path => {
                n_in = v.len() / in_ch;
                let up = out_bits - in_bits;
                ints.extend(v.iter().map(|&x| x << up));
            }
            other => {
                fbuf.clear();
                match other {
                    pcm::Block::Int(v) => {
                        let s = (1u64 << (in_bits - 1)) as f32;
                        fbuf.extend(v.iter().map(|&x| x as f32 / s));
                    }
                    pcm::Block::Float(v) => fbuf.extend_from_slice(&v),
                }
                n_in = fbuf.len() / in_ch;
                let stage: &[f32] = if let Some(m) = dm.as_mut() {
                    mixed.clear();
                    for fr in fbuf.chunks_exact(in_ch) {
                        let (mut l, mut r) = (0f32, 0f32);
                        for (x, g) in fr.iter().zip(m.iter()) {
                            l += x * g.0;
                            r += x * g.1;
                        }
                        mixed.push(l);
                        mixed.push(r);
                    }
                    &mixed
                } else {
                    &fbuf
                };
                let stage: &[f32] = if let Some(r) = rs.as_mut() {
                    rsout.clear();
                    r.push(stage, &mut rsout)?;
                    &rsout
                } else {
                    stage
                };
                q.quantize(stage, &mut ints);
            }
        }
        out_frames += (ints.len() / out_ch) as u64;
        feed(&ints, &mut codec, &mut writer, &mut loud)?;
        done_in += n_in as u64;
        if total_in > 0 {
            let p = (done_in as f32 / total_in as f32).min(1.0) * 0.98;
            if p - last_prog >= 0.01 {
                last_prog = p;
                progress(p);
            }
        }
    }
    if let Some(r) = rs.as_mut() {
        rsout.clear();
        r.finish(&mut rsout)?;
        ints.clear();
        q.quantize(&rsout, &mut ints);
        out_frames += (ints.len() / out_ch) as u64;
        feed(&ints, &mut codec, &mut writer, &mut loud)?;
    }
    if out_frames == 0 {
        return Err(Error::Decode("no audio decoded".into()));
    }

    // Flush the codec and describe the track.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut gapless: Option<Gapless> = None;
    let track = match &mut codec {
        Codec::Alac { enc, buf, pkt } => {
            if !buf.is_empty() {
                pkt.clear();
                enc.encode_frame(buf, pkt);
                writer.write_packet(pkt, (buf.len() / out_ch) as u32)?;
            }
            let secs = out_frames as f64 / out_rate as f64;
            let avg = (writer.data_len() as f64 * 8.0 / secs) as u32;
            mp4::TrackInfo {
                sample_rate: out_rate,
                channels: out_ch as u16,
                entry: mp4::SampleEntry::Alac { cookie: enc.cookie(out_rate, avg), bits: out_bits as u16 },
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        Codec::Aac { enc } => {
            enc.finish(&mut |au| writer.write_packet(au, aac::AAC_FRAME).map_err(Error::from))?;
            let coded = writer.packet_count() as u64 * aac::AAC_FRAME as u64;
            let delay = aac::ENCODER_DELAY;
            let padding = coded.saturating_sub(delay as u64 + out_frames);
            let frames = out_frames.min(coded.saturating_sub(delay as u64));
            gapless = Some(Gapless { delay, padding: padding as u32, frames });
            let secs = frames as f64 / out_rate as f64;
            let avg = (writer.data_len() as f64 * 8.0 / secs) as u32;
            let max = writer.max_packet();
            mp4::TrackInfo {
                sample_rate: out_rate,
                channels: out_ch as u16,
                entry: mp4::SampleEntry::Aac {
                    asc: enc.asc().to_vec(),
                    max_bitrate: (max as u64 * 8 * out_rate as u64 / aac::AAC_FRAME as u64) as u32,
                    avg_bitrate: avg,
                    buffer_size: max.max(768 * out_ch as u32),
                },
            }
        }
    };
    let frames = gapless.map_or(out_frames, |g| g.frames);

    // Tags, Sound Check, gapless.
    let mut extras: Vec<(&str, String)> = Vec::new();
    let mut sound_check = None;
    if opts.sound_check {
        let (gain, peak) = match rg {
            Some(g) => (Some(g), tags.as_ref().and_then(|t| t.rg_track_peak)),
            None => match loud.as_ref() {
                Some(l) => {
                    let lufs = l.loudness_global().ok().filter(|v| v.is_finite());
                    let peak = (0..out_ch as u32).filter_map(|c| l.sample_peak(c).ok()).fold(0f64, f64::max);
                    (lufs.map(|v| (-18.0 - v) as f32), Some(peak as f32))
                }
                None => (None, None),
            },
        };
        if let Some(g) = gain {
            sound_check = Some(replaygain_to_soundcheck(g));
            extras.push(("iTunNORM", replaygain_to_itunnorm(g, peak)));
        }
    }
    if let Some(g) = gapless {
        extras.push(("iTunSMPB", itunsmpb(g.delay, g.padding, g.frames)));
    }
    let tag = match tags {
        Some(t) if opts.copy_tags => {
            let mut tag = t.tag;
            if !opts.copy_art {
                tag.remove_picture_type(lofty::picture::PictureType::CoverFront);
            }
            tag
        }
        Some(t) => {
            let mut tag = lofty::tag::Tag::new(lofty::tag::TagType::Mp4Ilst);
            for p in t.tag.pictures() {
                tag.push_picture(p.clone());
            }
            tag
        }
        None => lofty::tag::Tag::new(lofty::tag::TagType::Mp4Ilst),
    };
    let udta = meta::udta_box(tag, &extras)?;

    let data_len = writer.data_len();
    let output_bytes = writer.finish(dst, &track, Some(&udta))?;
    let secs = frames as f64 / out_rate as f64;
    Ok(EncodeReport {
        profile,
        output_bytes,
        duration_ms: (frames * 1000) / out_rate as u64,
        bitrate_kbps: if secs > 0.0 { data_len as f64 * 8.0 / secs / 1000.0 } else { 0.0 },
        sample_rate: out_rate,
        channels: out_ch as u32,
        bits: out_bits,
        frames,
        gapless,
        sound_check,
        encode_secs: 0.0,
    })
}

/// Can an iPod (classic/nano) play this file as-is? MP3, AAC-LC .m4a,
/// ALAC ≤16-bit/≤48 kHz, and 16-bit WAV/AIFF qualify.
pub fn is_ipod_native(src: &Path) -> bool {
    let Ok(s) = pcm::Source::open(src) else { return false };
    let i = s.info;
    use symphonia::core::codecs::*;
    let stereo = (1..=2).contains(&i.channels);
    match i.codec {
        CODEC_TYPE_MP3 | CODEC_TYPE_AAC => stereo && i.rate <= 48000,
        CODEC_TYPE_ALAC | CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S16BE => stereo && i.rate <= 48000 && i.bits.unwrap_or(16) <= 16,
        _ => false,
    }
}

/// Bitrates the installed system AAC encoder accepts (44.1 kHz stereo).
/// Should include [`AAC_BITRATES`]; exposed for diagnostics.
#[cfg(any(windows, target_os = "macos"))]
pub fn probe_aac_bitrates() -> Result<Vec<u32>> {
    aac::probe_bitrates()
}

#[cfg(test)]
mod tests;
