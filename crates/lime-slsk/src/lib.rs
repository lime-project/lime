//! Lime's native Soulseek client.
//!
//! UI-independent: the [`Client`] handle runs its own threads and reports
//! everything through an [`Event`] channel the UI polls.
//!
//! Layers:
//! * [`wire`] / [`proto`]: framing and message codecs (server, peer-init,
//!   peer, distributed, file).
//! * [`model`]: files, folders, search responses.
//! * [`search`]: grouping results into album folders, filtering and scoring.
//! * [`query`]: what the search box text means (words sent, words checked,
//!   exclusions, result filters); [`results`]: per-search result sets;
//!   [`throttle`]: outgoing search rate limit; [`wishlist`]: background
//!   searches at the server's wishlist interval.
//! * [`share`]: optional share index (off by default).
//! * [`nat`]: minimal UPnP-IGD port mapping.
//! * [`cover`]: which files of a remote folder are fetched, which image is
//!   the album cover (name rules only; bytes are validated by the UI).
//! * [`client`]: the runtime (server session, peer connections, transfers).

pub mod client;
pub mod cover;
pub mod error;
pub mod model;
pub mod nat;
pub mod proto;
pub mod query;
pub mod results;
pub mod search;
pub mod share;
pub mod throttle;
pub mod verify;
pub mod wire;
pub mod wishlist;

pub use client::{
    BrowseError, Client, ClientConfig, DownloadInfo, DownloadState, Event, Password, UploadInfo, UploadState,
    DEFAULT_SERVER, LIME_MINOR_VERSION,
};
pub use error::{Error, ProtoError, Result};
pub use model::{
    ConnType, Direction, FileEntry, Folder, SearchResponse, UserInfo, UserStats, UserStatus,
};
pub use query::{ResultFilter, SearchQuery};
pub use results::SearchStats;
pub use search::{AlbumCandidate, Filter, Preferences, WantedTrack};
pub use share::{ShareConfig, SharedFolder};
