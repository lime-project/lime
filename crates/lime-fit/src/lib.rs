//! # lime-fit — the device fit planner
//!
//! Decides, for a portable device of a given capacity, **which tracks go on
//! it and at which encoding tier**, so that as much of the library as
//! possible fits while the music the user cares about most keeps the best
//! quality.
//!
//! The crate is pure Rust, has no dependencies and knows nothing about the
//! UI, the database or the encoders. Byte sizes of encoded tiers come from a
//! pluggable [`SizeModel`]; [`DefaultSizeModel`] is a bitrate/compression
//! based estimator that the integrator can replace with the encoder crate's
//! own estimate.
//!
//! ## Model
//!
//! * Every track has a **want** score from its listening signals (rating,
//!   plays, recency, skips, recently-added boost), smoothed towards its
//!   album's mean ([`WantBreakdown`]).
//! * Every possible tier of a track (Original, ALAC, AAC 320/256/192/160/
//!   128/96, Excluded) is an *option* with a byte cost (from the size model, plus an
//!   estimate margin, cluster rounding and per-file overhead) and a utility
//!   `dur^e · (presence·want + quality_weight · want^fav · q(tier))` where
//!   `q` is a concave quality curve. Options already on the device get a
//!   stability bonus so small library changes give small sync diffs.
//! * Choosing one option per track under a byte budget is a multiple-choice
//!   knapsack. We solve it with the Lagrangian / convex-hull greedy: every
//!   track's options are reduced to their upper concave hull, the hull
//!   "upgrade steps" of all tracks are sorted by utility-per-byte and taken
//!   while they fit. Two fix-up passes follow: *album completion* (adds the
//!   missing tracks of nearly complete albums when that is worth more than
//!   the lowest-value steps it displaces, including an album-cohesion bonus)
//!   and *fill* (spends the leftover slack on the best remaining moves).
//! * The result never exceeds the budget given the size model.
//!
//! ## Use
//!
//! ```
//! use lime_fit::*;
//! let tracks = vec![TrackInput {
//!     id: 1,
//!     duration_ms: 240_000,
//!     source_bytes: 30_000_000,
//!     format: SourceFormat { codec: Codec::Flac, bitrate_kbps: 1000, sample_rate: 44_100, bit_depth: 16, channels: 2 },
//!     ..Default::default()
//! }];
//! let device = DeviceProfile::ipod_classic(8_000_000_000);
//! let plan = fit(&tracks, &device, &FitConfig::default(), &DefaultSizeModel::default()).unwrap();
//! assert_eq!(plan.tier_of(1), Some(Tier::Alac));
//! println!("{}", plan.summary);
//! ```
//!
//! During the sync, [`Plan::session`] gives a [`SyncSession`] that takes the
//! actual sizes of finished encodes and downgrades or drops the lowest-value
//! pending items if the estimates were too low, so the device never
//! overflows.
#![forbid(unsafe_code)]

mod config;
mod plan;
mod session;
mod size;
mod solve;
#[doc(hidden)]
pub mod synth;
mod value;

use std::fmt;

pub use config::{FitConfig, Preset};
pub use plan::{Action, ChangeStats, Limit, Plan, PlanItem, PlanSummary, Reason, TierStat};
pub use session::{Outcome, SyncSession};
pub use size::{DefaultSizeModel, SizeEstimate, SizeModel};
pub use solve::fit;
pub use value::WantBreakdown;

/// Library track id (the `tracks.id` column of the library database).
pub type TrackId = i64;

/// The encoding tier a track is put on the device at.
///
/// The declaration order is a rough quality order used for display and for
/// the `min_tier` / `max_tier` constraints: `Aac96 < Aac128 < Aac160 <
/// Aac192 < Aac256 < Aac320 < Alac`. AAC 256 / 320 are only offered when
/// [`FitConfig::aac_tiers`] lists them (the encoder must support them). [`Tier::Original`] means "copy the source file as is";
/// for constraint purposes it ranks as `Alac` for lossless sources and as the
/// AAC tier closest below the source's effective bitrate for lossy sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Tier {
    /// Not on the device.
    #[default]
    Excluded,
    Aac96,
    Aac128,
    Aac160,
    Aac192,
    Aac256,
    Aac320,
    /// Apple Lossless, 16-bit, at most 48 kHz (what an iPod classic plays).
    Alac,
    /// The source file copied unchanged (only when the device can play it).
    Original,
}

impl Tier {
    pub const ALL: [Tier; 9] = [
        Tier::Excluded,
        Tier::Aac96,
        Tier::Aac128,
        Tier::Aac160,
        Tier::Aac192,
        Tier::Aac256,
        Tier::Aac320,
        Tier::Alac,
        Tier::Original,
    ];
    /// The AAC tiers, lowest first.
    pub const AAC: [Tier; 6] = [
        Tier::Aac96,
        Tier::Aac128,
        Tier::Aac160,
        Tier::Aac192,
        Tier::Aac256,
        Tier::Aac320,
    ];
    /// Every tier a track can be on a device at, best first (display order).
    pub const ON_DEVICE: [Tier; 8] = [
        Tier::Original,
        Tier::Alac,
        Tier::Aac320,
        Tier::Aac256,
        Tier::Aac192,
        Tier::Aac160,
        Tier::Aac128,
        Tier::Aac96,
    ];

    /// The AAC tier of a bitrate, if there is one.
    pub fn from_aac_kbps(kbps: u32) -> Option<Tier> {
        Tier::AAC.into_iter().find(|t| t.aac_kbps() == Some(kbps))
    }

    pub const fn index(self) -> usize {
        self as usize
    }

    /// Target bitrate of an AAC tier.
    pub const fn aac_kbps(self) -> Option<u32> {
        match self {
            Tier::Aac96 => Some(96),
            Tier::Aac128 => Some(128),
            Tier::Aac160 => Some(160),
            Tier::Aac192 => Some(192),
            Tier::Aac256 => Some(256),
            Tier::Aac320 => Some(320),
            _ => None,
        }
    }

    /// True for tiers that need an encoder (AAC and ALAC).
    pub const fn is_encoded(self) -> bool {
        !matches!(self, Tier::Excluded | Tier::Original)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Tier::Excluded => "Excluded",
            Tier::Aac96 => "AAC 96",
            Tier::Aac128 => "AAC 128",
            Tier::Aac160 => "AAC 160",
            Tier::Aac192 => "AAC 192",
            Tier::Aac256 => "AAC 256",
            Tier::Aac320 => "AAC 320",
            Tier::Alac => "ALAC",
            Tier::Original => "Original",
        }
    }

    /// Quality rank used by min/max tier constraints (0 = excluded,
    /// 1 = AAC 96 … 7 = lossless). `Original` should be ranked with
    /// [`SourceFormat`] information, see [`Tier`].
    pub(crate) fn rank(self) -> u8 {
        match self {
            Tier::Excluded => 0,
            Tier::Aac96 => 1,
            Tier::Aac128 => 2,
            Tier::Aac160 => 3,
            Tier::Aac192 => 4,
            Tier::Aac256 => 5,
            Tier::Aac320 => 6,
            Tier::Alac | Tier::Original => 7,
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Audio codec of a library file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Codec {
    Mp3,
    Aac,
    Alac,
    Wav,
    Aiff,
    Flac,
    Opus,
    Vorbis,
    Wma,
    #[default]
    Other,
}

impl Codec {
    pub const fn is_lossless(self) -> bool {
        matches!(self, Codec::Alac | Codec::Wav | Codec::Aiff | Codec::Flac)
    }

    /// Parse a codec name as stored by the scanner (`"FLAC"`, `"MP3"`,
    /// `"AAC/ALAC"`, `"Vorbis"`, …). The ambiguous MP4 name `"AAC/ALAC"` is
    /// resolved with the bit depth (only ALAC has one) and bitrate.
    pub fn from_name(name: &str, bit_depth: u8, bitrate_kbps: u32) -> Codec {
        let n = name.trim().to_ascii_lowercase();
        match n.as_str() {
            "mp3" | "mpeg" | "mpeg-1 layer 3" | "mp2" => Codec::Mp3,
            "aac" | "m4a" | "he-aac" => Codec::Aac,
            "alac" | "apple lossless" => Codec::Alac,
            "wav" | "wave" | "pcm" => Codec::Wav,
            "aiff" | "aif" | "aifc" => Codec::Aiff,
            "flac" => Codec::Flac,
            "opus" => Codec::Opus,
            "vorbis" | "ogg" | "ogg vorbis" => Codec::Vorbis,
            "wma" | "asf" => Codec::Wma,
            "aac/alac" | "mp4" | "m4a/mp4" => {
                if bit_depth > 0 || bitrate_kbps > 480 {
                    Codec::Alac
                } else {
                    Codec::Aac
                }
            }
            _ => Codec::Other,
        }
    }

    /// Perceptual efficiency relative to AAC-LC at the same bitrate.
    pub(crate) const fn efficiency(self) -> f64 {
        match self {
            Codec::Mp3 => 0.8,
            Codec::Aac => 1.0,
            Codec::Opus => 1.35,
            Codec::Vorbis => 1.1,
            Codec::Wma => 0.85,
            _ => 0.9,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Codec::Mp3 => "MP3",
            Codec::Aac => "AAC",
            Codec::Alac => "ALAC",
            Codec::Wav => "WAV",
            Codec::Aiff => "AIFF",
            Codec::Flac => "FLAC",
            Codec::Opus => "Opus",
            Codec::Vorbis => "Vorbis",
            Codec::Wma => "WMA",
            Codec::Other => "other",
        }
    }
}

/// Technical format of the source file. Zero means unknown for every field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SourceFormat {
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub bit_depth: u8,
    pub channels: u8,
}

impl SourceFormat {
    /// Bitrate in kbps, falling back to size / duration.
    pub fn effective_kbps(&self, source_bytes: u64, duration_ms: u64) -> f64 {
        if self.bitrate_kbps > 0 {
            self.bitrate_kbps as f64
        } else if duration_ms > 0 {
            source_bytes as f64 * 8.0 / duration_ms as f64
        } else {
            0.0
        }
    }

    pub(crate) fn describe(&self) -> String {
        if self.codec.is_lossless() && self.bit_depth > 0 && self.sample_rate > 0 {
            let sr = self.sample_rate as f64 / 1000.0;
            format!(
                "{} {}/{}",
                self.codec.label(),
                self.bit_depth,
                trim_float(sr)
            )
        } else if self.bitrate_kbps > 0 {
            format!("{} {} kbps", self.codec.label(), self.bitrate_kbps)
        } else {
            self.codec.label().to_string()
        }
    }
}

fn trim_float(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

/// The track as currently present on the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnDevice {
    pub tier: Tier,
    /// Actual size of the file on the device.
    pub bytes: u64,
}

/// User constraints for one track (the integrator resolves playlist rules
/// such as "always include this playlist" or "max AAC 192 for podcasts"
/// into these per-track fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackConstraints {
    /// Must be on the device (from a chosen playlist). If all must-includes
    /// cannot fit even at their smallest tier, [`fit`] returns
    /// [`FitError::MustIncludeTooLarge`].
    pub must_include: bool,
    /// Never put on the device. Wins over `must_include`.
    pub excluded: bool,
    /// Lowest acceptable tier (relaxed when the source cannot reach it).
    pub min_tier: Option<Tier>,
    /// Highest acceptable tier (`Aac192` = "no lossless").
    pub max_tier: Option<Tier>,
}

/// One library track as seen by the planner.
#[derive(Debug, Clone, Default)]
pub struct TrackInput {
    pub id: TrackId,
    pub duration_ms: u64,
    /// Size of the source file in bytes.
    pub source_bytes: u64,
    pub format: SourceFormat,
    /// 0 = unrated, 20 = 1 star … 100 = 5 stars.
    pub rating: u8,
    pub play_count: u32,
    pub skip_count: u32,
    /// Unix seconds.
    pub last_played: Option<i64>,
    /// Unix seconds.
    pub date_added: i64,
    /// Tracks sharing a key form an album (see [`album_key`]); `None` for
    /// singles.
    pub album_key: Option<u64>,
    pub on_device: Option<OnDevice>,
    pub constraints: TrackConstraints,
}

/// Stable album key from album artist (or artist) and album title,
/// case-insensitive. Returns `None` when the album title is empty.
pub fn album_key(album_artist: &str, album: &str) -> Option<u64> {
    let album = album.trim();
    if album.is_empty() {
        return None;
    }
    // FNV-1a 64 over the case-folded "artist\u{1}album".
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |s: &str| {
        for c in s.chars().flat_map(char::to_lowercase) {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    };
    feed(album_artist.trim());
    feed("\u{1}");
    feed(album);
    Some(h)
}

/// What the device can hold and play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceProfile {
    /// Bytes available to music managed by Lime: free space on the device
    /// plus the size of the Lime-managed tracks already on it.
    pub capacity_bytes: u64,
    /// Space the user wants kept free.
    pub reserve_bytes: u64,
    /// File system allocation unit; every file is rounded up to it.
    pub cluster_bytes: u64,
    /// Extra bytes accounted per file (directory entry, database record).
    pub per_file_overhead_bytes: u64,
    /// Highest sample rate the device plays.
    pub max_sample_rate: u32,
    /// Highest lossless bit depth the device plays.
    pub max_lossless_bit_depth: u8,
    /// The player decodes FLAC natively (folder / USB targets).
    pub plays_flac: bool,
    /// The player decodes Ogg Vorbis and Opus natively.
    pub plays_ogg: bool,
}

impl DeviceProfile {
    /// iPod classic / video / nano style device (FAT32, 32 KiB clusters,
    /// 16-bit up to 48 kHz lossless).
    pub fn ipod_classic(capacity_bytes: u64) -> Self {
        Self {
            capacity_bytes,
            reserve_bytes: 0,
            cluster_bytes: 32 * 1024,
            per_file_overhead_bytes: 4 * 1024,
            max_sample_rate: 48_000,
            max_lossless_bit_depth: 16,
            plays_flac: false,
            plays_ogg: false,
        }
    }

    /// A generic player that plays everything up to 24-bit / 192 kHz,
    /// including FLAC and Ogg (folder sync to a modern player or phone).
    pub fn universal(capacity_bytes: u64) -> Self {
        Self {
            max_sample_rate: 192_000,
            max_lossless_bit_depth: 24,
            plays_flac: true,
            plays_ogg: true,
            ..Self::ipod_classic(capacity_bytes)
        }
    }

    /// Can the source file be copied to the device unchanged?
    pub fn can_play_original(&self, f: &SourceFormat) -> bool {
        let sr_ok = f.sample_rate == 0 || f.sample_rate <= self.max_sample_rate;
        let depth_ok = f.bit_depth == 0 || f.bit_depth <= self.max_lossless_bit_depth;
        match f.codec {
            Codec::Mp3 | Codec::Aac => sr_ok,
            Codec::Alac | Codec::Wav | Codec::Aiff => sr_ok && depth_ok,
            Codec::Flac => self.plays_flac && sr_ok && depth_ok,
            Codec::Vorbis | Codec::Opus => self.plays_ogg,
            _ => false,
        }
    }
}

/// Errors from [`fit`].
#[derive(Debug, Clone, PartialEq)]
pub enum FitError {
    /// The must-include tracks do not fit even at their smallest tier.
    MustIncludeTooLarge {
        tracks: usize,
        required_bytes: u64,
        budget_bytes: u64,
    },
    /// The same track id appears twice in the input.
    DuplicateTrack(TrackId),
}

impl fmt::Display for FitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FitError::MustIncludeTooLarge {
                tracks,
                required_bytes,
                budget_bytes,
            } => write!(
                f,
                "the {tracks} songs that must be included need at least {} but only {} is available on the device",
                fmt_bytes(*required_bytes),
                fmt_bytes(*budget_bytes)
            ),
            FitError::DuplicateTrack(id) => write!(f, "track {id} appears twice in the input"),
        }
    }
}

impl std::error::Error for FitError {}

/// Human readable decimal byte size ("12.3 GB").
pub fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{b:.0} B")
    }
}
