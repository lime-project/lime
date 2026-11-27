//! Plain data model of a library XML file.
//!
//! Optional scalar fields are `Option` so that "absent" and "zero" stay distinguishable
//! (export writes exactly what was read). Booleans are `false` when absent. Keys the model
//! does not know are preserved verbatim in `extra`.

use crate::keys::EDU_COLLECTION;
use crate::location;
use crate::value::{PersistentId, PlistDate, Value};
use serde::{Deserialize, Serialize};

/// Top-level library metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LibraryHeader {
    pub major_version: Option<i64>,
    pub minor_version: Option<i64>,
    pub date: Option<PlistDate>,
    pub application_version: Option<String>,
    pub features: Option<i64>,
    pub show_content_ratings: Option<bool>,
    /// Raw `Music Folder` URL (e.g. `file://localhost/C:/Users/x/Music/Archive/Old%20Media/`).
    pub music_folder: Option<String>,
    pub library_persistent_id: Option<PersistentId>,
    /// Unknown top-level keys, in file order.
    pub extra: Vec<(String, Value)>,
}

impl LibraryHeader {
    /// The Music Folder as a local path (Windows separators for drive/UNC paths).
    pub fn music_folder_path(&self) -> Option<String> {
        self.music_folder.as_deref().and_then(location::url_to_path)
    }
}

/// A whole library: header, tracks (file order) and playlists (file order).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub header: LibraryHeader,
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
}

impl Library {
    /// Map Track ID -> index into `tracks`.
    pub fn track_index(&self) -> std::collections::HashMap<u32, usize> {
        self.tracks.iter().enumerate().map(|(i, t)| (t.track_id, i)).collect()
    }
}

/// `Track Type` values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackType {
    File,
    Url,
    Remote,
    Other(String),
}

impl TrackType {
    pub fn parse(s: &str) -> Self {
        match s {
            "File" => TrackType::File,
            "URL" => TrackType::Url,
            "Remote" => TrackType::Remote,
            o => TrackType::Other(o.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            TrackType::File => "File",
            TrackType::Url => "URL",
            TrackType::Remote => "Remote",
            TrackType::Other(s) => s,
        }
    }
}

/// Field codec between plist values and model field types.
pub(crate) trait PlistField {
    /// Sets the field; returns the value back on type mismatch.
    fn set(&mut self, v: Value) -> Result<(), Value>;
    /// The value to export, `None` = key omitted.
    fn get(&self) -> Option<Value>;
}

impl PlistField for Option<String> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::String(s) => {
                *self = Some(s);
                Ok(())
            }
            Value::Integer(i) => {
                *self = Some(i.to_string());
                Ok(())
            }
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        self.clone().map(Value::String)
    }
}

macro_rules! int_field {
    ($($t:ty),*) => {$(
        impl PlistField for Option<$t> {
            fn set(&mut self, v: Value) -> Result<(), Value> {
                let n = match &v {
                    Value::Integer(i) => *i,
                    Value::Real(r) if r.fract() == 0.0 => *r as i64,
                    Value::String(s) => match s.trim().parse::<i64>() { Ok(n) => n, Err(_) => return Err(v) },
                    _ => return Err(v),
                };
                match <$t>::try_from(n) {
                    Ok(x) => { *self = Some(x); Ok(()) }
                    Err(_) => Err(v),
                }
            }
            fn get(&self) -> Option<Value> {
                self.map(|x| Value::Integer(x as i64))
            }
        }
    )*};
}
int_field!(u8, u16, u32, i32, i64);

impl PlistField for Option<u64> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::Integer(i) if i >= 0 => {
                *self = Some(i as u64);
                Ok(())
            }
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        self.map(|x| Value::Integer(x.min(i64::MAX as u64) as i64))
    }
}

impl PlistField for bool {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::Bool(b) => {
                *self = b;
                Ok(())
            }
            Value::Integer(i) => {
                *self = i != 0;
                Ok(())
            }
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        if *self {
            Some(Value::Bool(true))
        } else {
            None
        }
    }
}

impl PlistField for Option<bool> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        let mut b = false;
        b.set(v)?;
        *self = Some(b);
        Ok(())
    }
    fn get(&self) -> Option<Value> {
        self.map(Value::Bool)
    }
}

impl PlistField for Option<PlistDate> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::Date(d) => {
                *self = Some(d);
                Ok(())
            }
            Value::String(ref s) => match PlistDate::parse(s) {
                Some(d) => {
                    *self = Some(d);
                    Ok(())
                }
                None => Err(v),
            },
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        self.map(Value::Date)
    }
}

impl PlistField for Option<PersistentId> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::String(ref s) => match PersistentId::parse(s) {
                Some(p) => {
                    *self = Some(p);
                    Ok(())
                }
                None => Err(v),
            },
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        self.map(|p| Value::String(p.to_string()))
    }
}

impl PlistField for Option<TrackType> {
    fn set(&mut self, v: Value) -> Result<(), Value> {
        match v {
            Value::String(s) => {
                *self = Some(TrackType::parse(&s));
                Ok(())
            }
            o => Err(o),
        }
    }
    fn get(&self) -> Option<Value> {
        self.as_ref().map(|t| Value::String(t.as_str().to_string()))
    }
}

pub(crate) enum KeyResult {
    Applied,
    Unknown(Value),
    Mismatch(Value),
}

macro_rules! dict_fields {
    ($ty:ident { $($key:tt => $field:ident),* $(,)? }) => {
        impl $ty {
            /// Applies a key/value pair to the matching field.
            pub(crate) fn apply_key(&mut self, key: &str, v: Value) -> KeyResult {
                match key {
                    $($key => match self.$field.set(v) {
                        Ok(()) => KeyResult::Applied,
                        Err(v) => KeyResult::Mismatch(v),
                    },)*
                    _ => KeyResult::Unknown(v),
                }
            }

            /// Emits known keys in canonical order.
            pub(crate) fn for_each_key(&self, mut f: impl FnMut(&'static str, Value)) {
                $( if let Some(v) = self.$field.get() { f($key, v); } )*
            }

            /// All known keys (excluding the id key handled separately).
            pub const KNOWN_KEYS: &'static [&'static str] = &[$($key),*];
        }
    };
}

/// One track (spec 03 §1.3). Dates are UTC; `play_date_mac` is the legacy integer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub track_id: u32,
    pub name: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub composer: Option<String>,
    pub album: Option<String>,
    pub grouping: Option<String>,
    pub genre: Option<String>,
    pub kind: Option<String>,
    pub size: Option<u64>,
    /// Milliseconds.
    pub total_time: Option<u64>,
    pub start_time: Option<u64>,
    pub stop_time: Option<u64>,
    pub disc_number: Option<u32>,
    pub disc_count: Option<u32>,
    pub track_number: Option<u32>,
    pub track_count: Option<u32>,
    pub year: Option<i32>,
    pub bpm: Option<u32>,
    pub date_modified: Option<PlistDate>,
    pub date_added: Option<PlistDate>,
    pub date_backed_up: Option<PlistDate>,
    /// kbit/s.
    pub bit_rate: Option<u32>,
    /// Hz.
    pub sample_rate: Option<u32>,
    pub part_of_gapless_album: bool,
    pub volume_adjustment: Option<i32>,
    pub equalizer: Option<String>,
    pub comments: Option<String>,
    pub play_count: Option<u32>,
    /// Legacy `Play Date`: seconds since 1904-01-01 (local time per spec, [I]).
    pub play_date_mac: Option<i64>,
    pub play_date_utc: Option<PlistDate>,
    pub skip_count: Option<u32>,
    pub skip_date: Option<PlistDate>,
    pub release_date: Option<PlistDate>,
    /// 0–100 (stars × 20).
    pub rating: Option<u8>,
    pub rating_computed: bool,
    pub album_rating: Option<u8>,
    pub album_rating_computed: bool,
    pub loved: bool,
    pub disliked: bool,
    /// Sound Check value (1000 = 0 dB).
    pub normalization: Option<u32>,
    pub compilation: bool,
    pub artwork_count: Option<u32>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub series: Option<String>,
    pub episode: Option<String>,
    pub season: Option<i64>,
    pub episode_order: Option<i64>,
    pub sort_album: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_composer: Option<String>,
    pub sort_name: Option<String>,
    pub sort_series: Option<String>,
    pub persistent_id: Option<PersistentId>,
    /// "Unchecked" in the UI.
    pub disabled: bool,
    pub clean: bool,
    pub explicit: bool,
    pub content_rating: Option<String>,
    pub track_type: Option<TrackType>,
    pub protected: bool,
    pub purchased: bool,
    pub podcast: bool,
    pub edu_collection: bool,
    pub unplayed: bool,
    pub has_video: bool,
    pub hd: bool,
    pub movie: bool,
    pub music_video: bool,
    pub tv_show: bool,
    pub audiobook: bool,
    pub video_width: Option<u32>,
    pub video_height: Option<u32>,
    /// Raw `Location` URL.
    pub location: Option<String>,
    pub file_type: Option<i64>,
    pub file_folder_count: Option<i64>,
    pub library_folder_count: Option<i64>,
    /// Unknown keys (store metadata etc.), in file order.
    pub extra: Vec<(String, Value)>,
}

dict_fields!(Track {
    "Name" => name,
    "Artist" => artist,
    "Album Artist" => album_artist,
    "Composer" => composer,
    "Album" => album,
    "Grouping" => grouping,
    "Genre" => genre,
    "Kind" => kind,
    "Size" => size,
    "Total Time" => total_time,
    "Start Time" => start_time,
    "Stop Time" => stop_time,
    "Disc Number" => disc_number,
    "Disc Count" => disc_count,
    "Track Number" => track_number,
    "Track Count" => track_count,
    "Year" => year,
    "BPM" => bpm,
    "Date Modified" => date_modified,
    "Date Added" => date_added,
    "Date Backed Up" => date_backed_up,
    "Bit Rate" => bit_rate,
    "Sample Rate" => sample_rate,
    "Part Of Gapless Album" => part_of_gapless_album,
    "Volume Adjustment" => volume_adjustment,
    "Equalizer" => equalizer,
    "Comments" => comments,
    "Play Count" => play_count,
    "Play Date" => play_date_mac,
    "Play Date UTC" => play_date_utc,
    "Skip Count" => skip_count,
    "Skip Date" => skip_date,
    "Release Date" => release_date,
    "Rating" => rating,
    "Rating Computed" => rating_computed,
    "Album Rating" => album_rating,
    "Album Rating Computed" => album_rating_computed,
    "Loved" => loved,
    "Disliked" => disliked,
    "Normalization" => normalization,
    "Compilation" => compilation,
    "Artwork Count" => artwork_count,
    "Description" => description,
    "Category" => category,
    "Series" => series,
    "Episode" => episode,
    "Season" => season,
    "Episode Order" => episode_order,
    "Sort Album" => sort_album,
    "Sort Album Artist" => sort_album_artist,
    "Sort Artist" => sort_artist,
    "Sort Composer" => sort_composer,
    "Sort Name" => sort_name,
    "Sort Series" => sort_series,
    "Persistent ID" => persistent_id,
    "Disabled" => disabled,
    "Clean" => clean,
    "Explicit" => explicit,
    "Content Rating" => content_rating,
    "Track Type" => track_type,
    "Protected" => protected,
    "Purchased" => purchased,
    "Podcast" => podcast,
    EDU_COLLECTION => edu_collection,
    "Unplayed" => unplayed,
    "Has Video" => has_video,
    "HD" => hd,
    "Movie" => movie,
    "Music Video" => music_video,
    "TV Show" => tv_show,
    "Audiobook" => audiobook,
    "Video Width" => video_width,
    "Video Height" => video_height,
    "Location" => location,
    "File Type" => file_type,
    "File Folder Count" => file_folder_count,
    "Library Folder Count" => library_folder_count,
});

impl Track {
    pub fn new(track_id: u32) -> Self {
        Track { track_id, ..Default::default() }
    }

    /// Decoded local path of `Location` (Windows separators for drive/UNC paths).
    pub fn path(&self) -> Option<String> {
        self.location.as_deref().and_then(location::url_to_path)
    }

    /// Whether this is a local-file track (`Track Type` = File, or absent with a file URL).
    pub fn is_file(&self) -> bool {
        match &self.track_type {
            Some(TrackType::File) => true,
            None => self.location.as_deref().is_some_and(|l| l.starts_with("file:")),
            _ => false,
        }
    }

    /// Last-played time in Unix seconds: `Play Date UTC`, else the legacy Mac-epoch value
    /// (treated as UTC since its local-time basis is unknown).
    pub fn last_played_unix(&self) -> Option<i64> {
        self.play_date_utc
            .map(PlistDate::unix)
            .or_else(|| self.play_date_mac.map(|m| PlistDate::from_mac(m).unix()))
    }

    /// The "checked" state as shown in the UI.
    pub fn checked(&self) -> bool {
        !self.disabled
    }

    /// User rating (0–100) only if it was not computed.
    pub fn user_rating(&self) -> Option<u8> {
        if self.rating_computed {
            None
        } else {
            self.rating
        }
    }
}

/// An entry of `Playlist Items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistItem {
    TrackId(u32),
    PersistentId(PersistentId),
}

/// Built-in list marks (spec 03 §1.4); any of these set means a special built-in list.
pub const BUILTIN_MARK_KEYS: &[&str] = &[
    "Music",
    "Movies",
    "TV Shows",
    "Podcasts",
    "Audiobooks",
    "Books",
    "Purchased Music",
    "Party Shuffle",
    EDU_COLLECTION,
    "Voice Memos",
    "Genius",
];

/// One playlist (spec 03 §1.4).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub name: Option<String>,
    pub description: Option<String>,
    pub master: bool,
    pub playlist_id: Option<i64>,
    pub persistent_id: Option<PersistentId>,
    pub parent_persistent_id: Option<PersistentId>,
    pub workout_template_id: Option<i64>,
    pub distinguished_kind: Option<i64>,
    /// `Visible` as written (`Some(false)` = hidden internal list).
    pub visible: Option<bool>,
    pub all_items: bool,
    pub folder: bool,
    pub genius_track_id: Option<i64>,
    /// Built-in marks (keys from [`BUILTIN_MARK_KEYS`]) that were `true`.
    pub builtin_marks: Vec<String>,
    #[serde(with = "opt_b64")]
    pub smart_info: Option<Vec<u8>>,
    #[serde(with = "opt_b64")]
    pub smart_criteria: Option<Vec<u8>>,
    pub items: Vec<PlaylistItem>,
    pub extra: Vec<(String, Value)>,
}


dict_fields!(Playlist {
    "Name" => name,
    "Description" => description,
    "Master" => master,
    "Playlist ID" => playlist_id,
    "Playlist Persistent ID" => persistent_id,
    "Parent Persistent ID" => parent_persistent_id,
    "Workout Template ID" => workout_template_id,
    "Distinguished Kind" => distinguished_kind,
    "Visible" => visible,
    "All Items" => all_items,
    "Folder" => folder,
    "Genius Track ID" => genius_track_id,
});

impl Playlist {
    pub fn new(name: impl Into<String>) -> Self {
        Playlist { name: Some(name.into()), ..Default::default() }
    }

    pub fn is_smart(&self) -> bool {
        self.smart_info.is_some() || self.smart_criteria.is_some()
    }

    /// Why this list is a built-in/special list that a plain import should skip.
    pub fn builtin_reason(&self) -> Option<String> {
        if self.master {
            Some("master library list".into())
        } else if let Some(k) = self.distinguished_kind {
            Some(format!("distinguished kind {k}"))
        } else if self.visible == Some(false) {
            Some("hidden (Visible = false)".into())
        } else {
            self.builtin_marks.first().map(|m| format!("built-in list ({m})"))
        }
    }

    /// Track ids of items that carry a Track ID.
    pub fn track_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().filter_map(|i| match i {
            PlaylistItem::TrackId(id) => Some(*id),
            PlaylistItem::PersistentId(_) => None,
        })
    }
}

mod opt_b64 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(b) => s.serialize_some(&crate::value::base64_encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let s = Option::<String>::deserialize(d)?;
        s.map(|s| crate::value::base64_decode(&s).ok_or_else(|| serde::de::Error::custom("invalid base64")))
            .transpose()
    }
}
