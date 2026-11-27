//! Transcoding hook.
//!
//! Lime has no encoders yet. A real implementation (e.g. FLAC → MP3/AAC
//! for players that can't decode FLAC) plugs in here: return the target
//! extension from [`Transcoder::output_extension`] for sources that need
//! conversion, and write the encoded file in [`Transcoder::transcode`].

use std::path::Path;

/// Target settings handed to a transcoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscodeProfile {
    /// Stable name; recorded in the manifest so a profile change re-encodes.
    pub name: String,
    /// Output extension, e.g. "mp3" or "m4a".
    pub target_ext: String,
    pub bitrate_kbps: Option<u32>,
    /// Source extensions (lowercase) that need conversion; others are copied.
    pub convert_exts: Vec<String>,
}

pub trait Transcoder: Send + Sync {
    /// `Some(ext)` when `src` must be converted for `profile`; `None` to copy.
    fn output_extension(&self, src: &Path, profile: &TranscodeProfile) -> Option<String> {
        let ext = src.extension()?.to_str()?.to_ascii_lowercase();
        profile.convert_exts.contains(&ext).then(|| profile.target_ext.clone())
    }

    /// Write the converted file to `dst` (a temp path the caller renames).
    fn transcode(&self, src: &Path, dst: &Path, profile: &TranscodeProfile) -> std::io::Result<()>;
}

/// Copies files unchanged (never asks for conversion).
pub struct Passthrough;

impl Transcoder for Passthrough {
    fn output_extension(&self, _src: &Path, _profile: &TranscodeProfile) -> Option<String> {
        None
    }
    fn transcode(&self, src: &Path, dst: &Path, _profile: &TranscodeProfile) -> std::io::Result<()> {
        std::fs::copy(src, dst).map(|_| ())
    }
}
