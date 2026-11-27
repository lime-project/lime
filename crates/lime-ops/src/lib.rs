//! Lime library operations used by the GUI.
//!
//! Each module maps between the library database ([`lime_db::Db`]) and one
//! of the special-purpose crates, which deliberately know nothing about the
//! database:
//!
//! * [`library_xml`] — import a library XML file (tracks, statistics,
//!   ratings, playlists, folders, smart playlists) and export one.
//! * [`smart_map`] — library XML smart-playlist rules → Lime smart rules.
//! * [`organize`] — "keep media folder organised" / consolidate, with the
//!   database following the files (and undo).
//! * [`folder_sync`] — mirror tracks/playlists to a folder with `.m3u8`s.
//! * [`ipod`] — disk-mode iPod sync incl. play-count merge back.
//! * [`fit`] — planner-driven sync (lime-fit + lime-encode): settings,
//!   size model, planning and the parallel encode/copy loop used by the
//!   iPod and folder executors.
//! * [`tags`] — write tags to a file and refresh its library row.
//! * [`analyze`] — EBU R128 loudness → ReplayGain values in the DB.
//! * [`rip`] — CD ripping glue (drives, disc report, rip, simulated drive).
//! * [`ext_ids`] — stable external ids (library XML persistent ids) per track /
//!   playlist, kept in a side table.
//! * [`mb`], [`missing`] — MusicBrainz library lookups: missing tracks per
//!   album, discography gaps, and the acquire hook for download sources.
//! * [`import`] — watch-folder auto-import (zips, organize, tag review, undo).
#![forbid(unsafe_code)]

pub mod analyze;
pub mod ext_ids;
pub mod fit;
pub mod folder_sync;
pub mod import;
pub mod ipod;
pub mod ipod_backup;
pub mod library_xml;
pub mod mb;
pub mod missing;
pub mod organize;
pub mod rip;
pub mod smart_map;
pub mod tags;
pub mod zipread;

use lime_db::{Db, SortBy};
use std::collections::HashSet;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] lime_db::Error),
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("tags: {0}")]
    Tags(#[from] lime_tags::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("library XML: {0}")]
    LibraryXml(#[from] lime_libxml::ParseError),
    #[error("iPod: {0}")]
    Ipod(#[from] lime_ipod::Error),
    /// The iPod model signs its database with hash58 and no key provider
    /// was supplied; nothing was written.
    #[error("this iPod ({0}) needs a hash58-signed database and no key is available; nothing was written")]
    NeedsHash58Key(String),
    #[error("folder sync: {0}")]
    Sync(#[from] lime_sync::Error),
    #[error("rip: {0}")]
    Rip(#[from] lime_rip::RipError),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Every track id in album order.
pub fn all_track_ids(db: &Db) -> Result<Vec<i64>> {
    Ok(db.query_ids(None, SortBy::Album, false)?)
}

/// Tracks of several playlists (folders included), de-duplicated, in
/// first-seen order. An empty list selects the whole library.
pub fn tracks_of_playlists(db: &Db, playlists: &[i64]) -> Result<Vec<i64>> {
    if playlists.is_empty() {
        return all_track_ids(db);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &p in playlists {
        for id in db.playlist_ids(p, None, None, false)? {
            if seen.insert(id) {
                out.push(id);
            }
        }
    }
    Ok(out)
}
