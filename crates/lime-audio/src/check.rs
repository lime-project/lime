//! Checking what a file really contains (downloads): the codec and stream
//! properties as the decoder sees them, and whether it decodes cleanly to
//! the end (FLAC: optionally against the MD5 of the audio in STREAMINFO).
//!
//! Independent of playback: no resampling, no output, nothing kept but
//! counters. Runs on the caller's (worker) thread.

use std::fs::File;
use std::path::Path;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// What the decoder found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamCheck {
    /// Decoder short name: "flac", "mp3", "aac", "alac", "vorbis", "pcm_s16le" …
    pub codec: String,
    pub lossless: bool,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u32>,
    /// Length the container / stream header promises (FLAC STREAMINFO,
    /// MP3 Xing/Info, MP4 …), if it says.
    pub expected_secs: Option<f64>,
    /// Audio actually decoded.
    pub decoded_secs: f64,
    /// Packets the decoder rejected (skipped).
    pub decode_errors: u32,
    /// Position of the first rejected packet.
    pub first_error_at: Option<f64>,
    /// Reading stopped with an error at this position (not a clean end).
    pub broken_at: Option<f64>,
    /// FLAC MD5 of the decoded audio vs STREAMINFO (`None` = not checked /
    /// no checksum in the file / stopped early).
    pub md5_ok: Option<bool>,
}

/// True for codecs that keep every sample.
pub fn codec_is_lossless(short: &str) -> bool {
    matches!(short, "flac" | "alac" | "wavpack" | "ape" | "tta") || (short.starts_with("pcm_") && !short.contains("law"))
}

/// Decode `path` from start to end (at most `max_secs` of audio), counting
/// frames and errors; `verify_md5` checks FLAC's audio checksum.
pub fn check_stream(path: &Path, verify_md5: bool, max_secs: f64) -> Result<StreamCheck, String> {
    crate::decode::guarded(|| check_stream_inner(path, verify_md5, max_secs))
}

fn check_stream_inner(path: &Path, verify_md5: bool, max_secs: f64) -> Result<StreamCheck, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions { enable_gapless: false, ..Default::default() }, &MetadataOptions::default())
        .map_err(|e| format!("unrecognised format ({e})"))?;
    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| "no audio track".to_string())?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let codecs = symphonia::default::get_codecs();
    let short = codecs.get_codec(params.codec).map(|d| d.short_name.to_string()).unwrap_or_else(|| "unknown".into());
    let mut decoder = codecs.make(&params, &DecoderOptions { verify: verify_md5 }).map_err(|e| format!("unsupported codec {short} ({e})"))?;
    let dp = decoder.codec_params().clone();
    let rate = dp.sample_rate.or(params.sample_rate);
    let mut out = StreamCheck {
        lossless: codec_is_lossless(&short),
        codec: short,
        sample_rate: rate,
        bit_depth: dp.bits_per_sample.or(params.bits_per_sample),
        channels: dp.channels.or(params.channels).map(|c| c.count() as u32),
        expected_secs: match (params.n_frames.or(dp.n_frames), rate) {
            (Some(n), Some(r)) if r > 0 && n > 0 => Some(n as f64 / r as f64),
            _ => None,
        },
        ..Default::default()
    };
    let mut frames: u64 = 0;
    let mut block_rate = rate.unwrap_or(44_100).max(1);
    let mut clean_end = false;
    loop {
        if frames as f64 / block_rate as f64 > max_secs {
            break;
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                clean_end = true;
                break;
            }
            Err(SymError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => {
                out.broken_at = Some(frames as f64 / block_rate as f64);
                break;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                block_rate = buf.spec().rate.max(1);
                frames += buf.frames() as u64;
            }
            Err(SymError::DecodeError(_)) => {
                out.decode_errors += 1;
                out.first_error_at.get_or_insert(frames as f64 / block_rate as f64);
            }
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                clean_end = true;
                break;
            }
            Err(_) => {
                out.broken_at = Some(frames as f64 / block_rate as f64);
                break;
            }
        }
    }
    out.decoded_secs = frames as f64 / block_rate as f64;
    let fin = decoder.finalize();
    if verify_md5 && clean_end && out.broken_at.is_none() {
        out.md5_ok = fin.verify_ok;
    }
    Ok(out)
}
