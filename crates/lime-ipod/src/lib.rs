//! Lime support for disk-mode iPods (classic / nano / mini / shuffle).
//!
//! * [`device`] — find mounted iPods, read `SysInfo` / `SysInfoExtended`,
//!   derive [`device::Capabilities`].
//! * [`devicedb`] — read / modify / write the track database preserving unknown data.
//! * [`hash`] — header signatures (hash58 with built-in GUID key derivation;
//!   hash72/hashAB refused).
//! * [`vpd`] — read-only SCSI INQUIRY of the extended device plist.
//! * [`playcounts`] — merge `Play Counts`, read On-The-Go playlists.
//! * [`shuffledb`] — shuffle databases (old 24-bit and new `bdhs` formats).
//! * [`artwork`] — ArtworkDB + `.ithmb` thumbnails from RGBA images.
//! * [`sync`] — plan and apply a library → device sync.

pub mod artwork;
pub mod audioinfo;
mod bytes;
pub mod device;
pub mod fsutil;
pub mod devicedb;
pub mod hash;
pub mod names;
pub mod playcounts;
pub mod plist;
pub mod sha1;
pub mod shuffledb;
pub mod sync;
pub mod vpd;

pub use bytes::{mac_to_unix, unix_to_mac, MAC_EPOCH_OFFSET};
pub use device::{detect_devices, probe, Capabilities, DeviceFamily, DeviceInfo, HashScheme, Writability};
pub use devicedb::{DeviceDb, Playlist, PlaylistItem, Track, WriteOptions};
pub use sync::{apply_sync, plan_sync, LibraryPlaylist, LibraryTrack, SyncOp, SyncOptions, SyncPlan, SyncReport};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed database: {0}")]
    Format(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("not enough space on device: need {needed} bytes, {available} available")]
    InsufficientSpace { needed: u64, available: u64 },
}
