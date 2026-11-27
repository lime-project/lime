//! Lime album art.
//!
//! * [`source`] — where a track's artwork comes from: an embedded picture
//!   (front cover preferred, read with `lofty`) or an image in the track's
//!   folder (`cover`/`front`/`folder`/`album art`…, any image as last resort).
//! * [`ArtId`] — a stable id: the XXH3-128 hash of the source image bytes.
//! * [`ArtCache`] — sharded on-disk thumbnail cache (64/160/320 px JPEGs)
//!   plus a persistent source index so a warm lookup never re-reads audio
//!   files.
//! * [`ArtLoader`] — worker pool with a generation-cancellable request queue
//!   and an in-memory byte-budgeted LRU of decoded thumbs.
//! * [`sanitize`] — untrusted images (e.g. downloaded covers): magic-byte
//!   sniffing, bounded decoding, re-encoding from pixels only.
//! * [`color`] — average/dominant colour and background + text colours.
//!
//! Thumbnail pixels are premultiplied BGRA, top-down, stride `width * 4`:
//! ready for a top-down (negative height) 32-bit `CreateDIBSection` and
//! `AlphaBlend` with `AC_SRC_ALPHA`.

#![forbid(unsafe_code)]
mod cache;
pub mod color;
mod loader;
mod lru;
pub mod sanitize;
pub mod source;
mod thumb;

use std::fmt;

pub use cache::{ArtCache, CacheStats, PrunePolicy, PruneReport};
pub use color::{ArtColors, Rgb};
pub use loader::{ArtLoader, LoaderConfig, RequestStatus};
pub use source::{find_cover, find_cover_source, ArtOrigin, SourceArt};
pub use thumb::{Thumb, ThumbSize, MAX_DECODE_ALLOC, MAX_DECODE_DIM};

/// Errors from artwork lookup, decoding and caching. `Clone` so it can be
/// handed to loader callbacks freely.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArtError {
    #[error("no artwork found")]
    NoArt,
    #[error("i/o error: {0}")]
    Io(String),
    #[error("cannot decode image: {0}")]
    Decode(String),
    #[error("cannot encode thumbnail: {0}")]
    Encode(String),
}

impl From<std::io::Error> for ArtError {
    fn from(e: std::io::Error) -> Self {
        ArtError::Io(e.to_string())
    }
}

pub type Result<T, E = ArtError> = std::result::Result<T, E>;

/// Stable artwork id: XXH3-128 of the original (encoded) image bytes, so the
/// same cover embedded in 12 tracks maps to one id and one set of thumbs.
/// Suitable for the `artwork.hash` column (use [`ArtId::to_hex`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArtId(pub u128);

impl ArtId {
    pub fn of_bytes(bytes: &[u8]) -> Self {
        ArtId(xxhash_rust::xxh3::xxh3_128(bytes))
    }

    /// 32 lowercase hex digits.
    pub fn to_hex(self) -> String {
        format!("{:032x}", self.0)
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 32 {
            return None;
        }
        u128::from_str_radix(s, 16).ok().map(ArtId)
    }
}

impl fmt::Display for ArtId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// Decode any supported image with Lime's memory/dimension limits
/// ([`MAX_DECODE_DIM`]², [`MAX_DECODE_ALLOC`]); decoder panics become `None`.
/// Use this instead of `image::load_from_memory` for untrusted artwork.
pub fn decode_limited(bytes: &[u8]) -> Option<image::DynamicImage> {
    thumb::decode_image(bytes).ok()
}

/// Decoded straight (non-premultiplied) RGBA image, full size.
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Decode any supported image (JPEG/PNG/WebP/GIF/BMP) to RGBA at full size.
/// For list/grid display use [`ArtCache`] thumbnails instead.
pub fn decode(bytes: &[u8]) -> Option<Rgba> {
    let img = thumb::decode_image(bytes).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(Rgba { width, height, pixels: img.into_raw() })
}

#[cfg(test)]
mod tests;
