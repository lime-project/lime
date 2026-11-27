//! Playback engine.
//!
//! Threads:
//! * caller ("main") thread owns [`Engine`], sends commands, polls [`Status`]
//!   and [`Event`]s;
//! * a decode thread opens tracks, decodes, applies ReplayGain, resamples to the
//!   device format and fills a shared buffer, continuing straight into the next
//!   track at EOF (gapless) or mixing it in (crossfade);
//! * an output thread owns the cpal stream (device selection, hot switch,
//!   fallback on removal); its callback drains the buffer through the DSP
//!   chain (pause fade → EQ → volume → limiter) and turns track marks into
//!   events.
#![forbid(unsafe_code)]

pub mod check;
mod decode;
pub mod dsp;
mod engine;
pub mod events;
pub mod loudness;
mod order;
mod output;
pub mod replaygain;
pub mod tap;
#[cfg(test)]
mod testutil;
#[cfg(test)]
mod tests;

pub use decode::{parse_itunsmpb, GaplessInfo};
pub use dsp::{eq_preset, eq_presets, EqPreset, EqSettings, EQ_BANDS};
pub use engine::{Crossfade, Engine, QueueEntry, Settings, State, Status, UpNextEntry};
pub use events::{EndReason, Event, PlayItem};
pub use loudness::{analyze, analyze_album, AlbumLoudness, Analyzer, Loudness};
pub use order::PlaybackOrder;
pub use output::{output_devices, DeviceInfo};
pub use replaygain::{RgInfo, RgMode, RgProcessing, RgSettings};
pub use tap::{SampleTap, TAP_LEN};

/// One playable item.
#[derive(Debug, Clone)]
pub struct TrackSource {
    /// Local file-system path (scheme already stripped).
    pub path: std::path::PathBuf,
    pub replaygain: RgInfo,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Unable to open item for playback ({0})")]
    Open(String),
    #[error("Decoding failure ({0})")]
    Decode(String),
    #[error("Output: {0}")]
    Output(String),
}

/// Error records surfaced to the caller (spec 06 §3.4). `track_index` is
/// `usize::MAX` for queue items (see [`Event::TrackError`] for the id).
#[derive(Debug, Clone)]
pub struct PlaybackError {
    pub track_index: usize,
    pub message: String,
}
