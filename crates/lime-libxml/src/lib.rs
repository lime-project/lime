//! Library XML interoperability for Lime (playlists, play counts and ratings
//! exchanged as an XML property list).
//!
//! * [`reader`]: streaming parser for library XML files
//!   (Apple XML property list) into the plain data model in [`model`].
//! * [`smart`]: decoding/encoding of the binary `Smart Info` / `Smart Criteria` blobs into
//!   a neutral, serde-serializable rule model.
//! * [`location`]: `file://` URL <-> Windows path conversion.
//! * [`remap`]: Music Folder prefix remapping and (size, duration, name) file matching.
//! * [`import`]: turns a parsed [`model::Library`] into an import plan + [`import::ImportReport`].
//! * [`export`]: writes a library XML in the same format from the model.
//!
//! This crate deliberately has no dependency on the Lime database; callers map the model.
#![forbid(unsafe_code)]

pub mod export;
pub mod import;
pub mod keys;
pub mod location;
pub mod model;
pub mod reader;
pub mod remap;
pub mod smart;
pub mod value;

pub use export::{write_library, write_library_file};
pub use import::{plan_import, ImportOptions, ImportPlan, ImportReport};
pub use location::{path_to_url, url_to_path};
pub use model::{Library, LibraryHeader, Playlist, PlaylistItem, Track, TrackType};
pub use reader::{
    parse_library, parse_library_file, parse_streaming, LibraryVisitor, ParseError, ParsedLibrary,
};
pub use remap::{FileCandidate, FileMatcher, MatchOutcome, PathRemapper};
pub use smart::{decode_smart, encode_smart, SmartError, SmartPlaylist};
pub use value::{PersistentId, PlistDate, Value};
