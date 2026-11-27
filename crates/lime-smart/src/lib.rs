//! Lime smart playlists (spec 02).
//!
//! * [`SmartPlaylist`] — the rule model stored as JSON in `playlists.rules_json`:
//!   a nested [`RuleSet`] (match all / any), an optional [`Limit`] with a
//!   "selected by" order, "match only checked items" and "live updating".
//! * [`compile_filter`] / [`compile_select`] — turn the model into SQL over the
//!   `tracks` table (alias `t`) plus positional (`?`) parameters.
//!
//! The crate knows the column names of the `tracks` / `playlist_items` tables
//! but has no database dependency. Text comparisons call the SQL function
//! [`FOLD_FN`], which the database layer registers with [`fold`] as its body
//! (case- and diacritic-insensitive matching).
#![forbid(unsafe_code)]

mod compile;
mod day;
mod fold;

pub use compile::{compile_filter, compile_select, Ctx, PlaylistRef, Sql, SqlValue};
pub use day::Day;
pub use fold::fold;

use serde::{Deserialize, Serialize};

/// Name of the SQL scalar function (1 argument, deterministic) that must be
/// registered on the connection and compute [`fold`].
pub const FOLD_FN: &str = "lime_fold";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("operator {op:?} is not valid for field {field:?}")]
    InvalidOp { field: Field, op: Op },
    #[error("value {value:?} does not fit field {field:?} with operator {op:?}")]
    InvalidValue { field: Field, op: Op, value: Value },
    #[error("smart playlist references itself through playlist {0}")]
    Cycle(i64),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}
pub type Result<T> = std::result::Result<T, Error>;

/// Value class of a field, which decides the operators it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Text,
    Number,
    Date,
    Bool,
    Playlist,
}

/// Rule fields (the music-relevant subset of spec 02 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    // text
    Title,
    Album,
    Artist,
    AlbumArtist,
    Composer,
    Genre,
    Grouping,
    Comments,
    /// File kind / codec ("FLAC", "MP3", …).
    Kind,
    /// File location.
    Path,
    SortTitle,
    SortAlbum,
    SortArtist,
    SortAlbumArtist,
    SortComposer,
    // numbers
    Year,
    TrackNumber,
    DiscNumber,
    Bpm,
    /// kbit/s.
    BitRate,
    /// Hz.
    SampleRate,
    /// Bytes (the UI shows MB).
    Size,
    /// Milliseconds (the UI shows m:ss).
    Time,
    Plays,
    Skips,
    /// 0…100, one star = 20.
    Rating,
    AlbumRating,
    // dates (unix seconds in the database)
    DateAdded,
    DateModified,
    LastPlayed,
    LastSkipped,
    // booleans
    Compilation,
    Checked,
    HasArtwork,
    /// Membership in another playlist ("Playlist is / is not").
    Playlist,
}

impl Field {
    pub const ALL: &'static [Field] = &[
        Field::Title,
        Field::Album,
        Field::Artist,
        Field::AlbumArtist,
        Field::Composer,
        Field::Genre,
        Field::Grouping,
        Field::Comments,
        Field::Kind,
        Field::Path,
        Field::SortTitle,
        Field::SortAlbum,
        Field::SortArtist,
        Field::SortAlbumArtist,
        Field::SortComposer,
        Field::Year,
        Field::TrackNumber,
        Field::DiscNumber,
        Field::Bpm,
        Field::BitRate,
        Field::SampleRate,
        Field::Size,
        Field::Time,
        Field::Plays,
        Field::Skips,
        Field::Rating,
        Field::AlbumRating,
        Field::DateAdded,
        Field::DateModified,
        Field::LastPlayed,
        Field::LastSkipped,
        Field::Compilation,
        Field::Checked,
        Field::HasArtwork,
        Field::Playlist,
    ];

    pub fn ty(self) -> FieldType {
        use Field::*;
        match self {
            Title | Album | Artist | AlbumArtist | Composer | Genre | Grouping | Comments
            | Kind | Path | SortTitle | SortAlbum | SortArtist | SortAlbumArtist | SortComposer => {
                FieldType::Text
            }
            Year | TrackNumber | DiscNumber | Bpm | BitRate | SampleRate | Size | Time | Plays
            | Skips | Rating | AlbumRating => FieldType::Number,
            DateAdded | DateModified | LastPlayed | LastSkipped => FieldType::Date,
            Compilation | Checked | HasArtwork => FieldType::Bool,
            Playlist => FieldType::Playlist,
        }
    }

    /// Column in `tracks` (empty for [`Field::Playlist`]).
    pub fn column(self) -> &'static str {
        use Field::*;
        match self {
            Title => "title",
            Album => "album",
            Artist => "artist",
            AlbumArtist => "album_artist",
            Composer => "composer",
            Genre => "genre",
            Grouping => "grouping",
            Comments => "comments",
            Kind => "codec",
            Path => "path",
            SortTitle => "sort_title_tag",
            SortAlbum => "sort_album_tag",
            SortArtist => "sort_artist_tag",
            SortAlbumArtist => "sort_album_artist_tag",
            SortComposer => "sort_composer_tag",
            Year => "year",
            TrackNumber => "track_no",
            DiscNumber => "disc_no",
            Bpm => "bpm",
            BitRate => "bitrate",
            SampleRate => "sample_rate",
            Size => "size",
            Time => "duration_ms",
            Plays => "play_count",
            Skips => "skip_count",
            Rating => "rating",
            AlbumRating => "album_rating",
            DateAdded => "date_added",
            DateModified => "date_modified",
            LastPlayed => "last_played",
            LastSkipped => "last_skipped",
            Compilation => "compilation",
            Checked => "checked",
            HasArtwork => "has_artwork",
            Playlist => "",
        }
    }

    /// English label for the rule editor.
    pub fn label(self) -> &'static str {
        use Field::*;
        match self {
            Title => "Name",
            Album => "Album",
            Artist => "Artist",
            AlbumArtist => "Album Artist",
            Composer => "Composer",
            Genre => "Genre",
            Grouping => "Grouping",
            Comments => "Comments",
            Kind => "Kind",
            Path => "Location",
            SortTitle => "Sort Name",
            SortAlbum => "Sort Album",
            SortArtist => "Sort Artist",
            SortAlbumArtist => "Sort Album Artist",
            SortComposer => "Sort Composer",
            Year => "Year",
            TrackNumber => "Track Number",
            DiscNumber => "Disc Number",
            Bpm => "BPM",
            BitRate => "Bit Rate",
            SampleRate => "Sample Rate",
            Size => "Size",
            Time => "Time",
            Plays => "Plays",
            Skips => "Skips",
            Rating => "Rating",
            AlbumRating => "Album Rating",
            DateAdded => "Date Added",
            DateModified => "Date Modified",
            LastPlayed => "Last Played",
            LastSkipped => "Last Skipped",
            Compilation => "Compilation",
            Checked => "Checked",
            HasArtwork => "Has Artwork",
            Playlist => "Playlist",
        }
    }

    /// Operators the editor offers for this field (each also with `negate`
    /// where [`Op::negatable`] says so).
    pub fn ops(self) -> &'static [Op] {
        match self.ty() {
            FieldType::Text => &[Op::Contains, Op::Is, Op::StartsWith, Op::EndsWith],
            FieldType::Number => &[Op::Is, Op::Greater, Op::Less, Op::InRange],
            FieldType::Date => &[Op::Is, Op::Greater, Op::Less, Op::InLast, Op::InRange],
            FieldType::Bool | FieldType::Playlist => &[Op::Is],
        }
    }
}

/// Base comparison. UI wording: "does not contain" = `Contains` + negate,
/// "is not" = `Is` + negate, "is after" = `Greater`, "is before" = `Less`,
/// "is not in the last" = `InLast` + negate, "is false" = `Is` + `Bool(false)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Is,
    Contains,
    StartsWith,
    EndsWith,
    Greater,
    Less,
    /// Inclusive range (dates: whole days, both ends included).
    InRange,
    /// Relative date: within the last N units up to now.
    InLast,
}

impl Op {
    /// Whether the editor offers a negated form ("is not", "does not
    /// contain", "is not in the last").
    pub fn negatable(self) -> bool {
        matches!(self, Op::Is | Op::Contains | Op::InLast)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateUnit {
    Days,
    Weeks,
    Months,
}

impl DateUnit {
    pub fn seconds(self) -> i64 {
        match self {
            DateUnit::Days => 86_400,
            DateUnit::Weeks => 604_800,
            DateUnit::Months => 2_628_000,
        }
    }
}

/// Rule operand. Which variant is valid depends on field type and operator:
///
/// | type | Is / Greater / Less | InRange | InLast | other |
/// |---|---|---|---|---|
/// | text | `Text` | – | – | `Text` |
/// | number | `Int` | `Range` | – | – |
/// | date | `Date` | `DateRange` | `Relative` | – |
/// | bool | `Bool` (Is only) | | | |
/// | playlist | `Playlist` (Is only) | | | |
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Text(String),
    Int(i64),
    Range(i64, i64),
    Date(Day),
    DateRange(Day, Day),
    Relative {
        n: u32,
        unit: DateUnit,
    },
    Bool(bool),
    /// Lime playlist id.
    Playlist(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub field: Field,
    pub op: Op,
    #[serde(default, skip_serializing_if = "is_false")]
    pub negate: bool,
    pub value: Value,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Rule {
    pub fn new(field: Field, op: Op, value: Value) -> Self {
        Self {
            field,
            op,
            negate: false,
            value,
        }
    }

    pub fn not(field: Field, op: Op, value: Value) -> Self {
        Self {
            field,
            op,
            negate: true,
            value,
        }
    }

    /// Check operator and operand against the field type.
    pub fn validate(&self) -> Result<()> {
        let ty = self.field.ty();
        if !self.field.ops().contains(&self.op) {
            return Err(Error::InvalidOp {
                field: self.field,
                op: self.op,
            });
        }
        let ok = matches!(
            (ty, self.op, &self.value),
            (FieldType::Text, _, Value::Text(_))
                | (FieldType::Number, Op::InRange, Value::Range(..))
                | (
                    FieldType::Number,
                    Op::Is | Op::Greater | Op::Less,
                    Value::Int(_)
                )
                | (FieldType::Date, Op::InRange, Value::DateRange(..))
                | (FieldType::Date, Op::InLast, Value::Relative { .. })
                | (
                    FieldType::Date,
                    Op::Is | Op::Greater | Op::Less,
                    Value::Date(_)
                )
                | (FieldType::Bool, Op::Is, Value::Bool(_))
                | (FieldType::Playlist, Op::Is, Value::Playlist(_))
        );
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidValue {
                field: self.field,
                op: self.op,
                value: self.value.clone(),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    #[default]
    All,
    Any,
}

/// An entry of a rule set: a condition, a nested group, or a rule we could
/// not interpret (kept verbatim, e.g. from a library XML import; it is ignored
/// when evaluating and flagged by [`SmartPlaylist::has_unsupported`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Rule(Rule),
    Group(RuleSet),
    Unsupported(serde_json::Value),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleSet {
    #[serde(rename = "match", default)]
    pub match_: Match,
    #[serde(default)]
    pub rules: Vec<Node>,
}

impl RuleSet {
    pub fn all(rules: impl IntoIterator<Item = Node>) -> Self {
        Self {
            match_: Match::All,
            rules: rules.into_iter().collect(),
        }
    }

    pub fn any(rules: impl IntoIterator<Item = Node>) -> Self {
        Self {
            match_: Match::Any,
            rules: rules.into_iter().collect(),
        }
    }

    fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        for n in &self.rules {
            f(n);
            if let Node::Group(g) = n {
                g.walk(f);
            }
        }
    }
}

impl From<Rule> for Node {
    fn from(r: Rule) -> Self {
        Node::Rule(r)
    }
}

impl From<RuleSet> for Node {
    fn from(g: RuleSet) -> Self {
        Node::Group(g)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitUnit {
    Items,
    Minutes,
    Hours,
    #[serde(rename = "mb")]
    MB,
    #[serde(rename = "gb")]
    GB,
}

/// "Selected by" orders; the "lowest / least" entries are the reverse of the
/// "highest / most" ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectBy {
    Random,
    Album,
    Artist,
    Genre,
    Title,
    HighestRating,
    LowestRating,
    MostPlayed,
    LeastPlayed,
    MostRecentlyPlayed,
    LeastRecentlyPlayed,
    MostRecentlyAdded,
    LeastRecentlyAdded,
}

impl SelectBy {
    pub const ALL: &'static [SelectBy] = &[
        SelectBy::Random,
        SelectBy::Album,
        SelectBy::Artist,
        SelectBy::Genre,
        SelectBy::Title,
        SelectBy::HighestRating,
        SelectBy::LowestRating,
        SelectBy::MostPlayed,
        SelectBy::LeastPlayed,
        SelectBy::MostRecentlyPlayed,
        SelectBy::LeastRecentlyPlayed,
        SelectBy::MostRecentlyAdded,
        SelectBy::LeastRecentlyAdded,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SelectBy::Random => "random",
            SelectBy::Album => "album",
            SelectBy::Artist => "artist",
            SelectBy::Genre => "genre",
            SelectBy::Title => "name",
            SelectBy::HighestRating => "highest rating",
            SelectBy::LowestRating => "lowest rating",
            SelectBy::MostPlayed => "most often played",
            SelectBy::LeastPlayed => "least often played",
            SelectBy::MostRecentlyPlayed => "most recently played",
            SelectBy::LeastRecentlyPlayed => "least recently played",
            SelectBy::MostRecentlyAdded => "most recently added",
            SelectBy::LeastRecentlyAdded => "least recently added",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub value: u32,
    pub unit: LimitUnit,
    pub selected_by: SelectBy,
}

impl Limit {
    pub fn new(value: u32, unit: LimitUnit, selected_by: SelectBy) -> Self {
        Self {
            value,
            unit,
            selected_by,
        }
    }
}

/// A complete smart playlist definition (the `rules_json` payload).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartPlaylist {
    /// Conditions; an empty set matches every track.
    pub rules: RuleSet,
    pub limit: Option<Limit>,
    /// Match only checked items.
    pub only_checked: bool,
    /// Live updating: re-evaluated on every query. When off, the database
    /// keeps a snapshot that is refreshed only when the rules change.
    pub live: bool,
    /// Seed for [`SelectBy::Random`] so a random selection is stable until
    /// re-shuffled (the database changes it on refresh).
    pub random_seed: u64,
}

impl Default for SmartPlaylist {
    fn default() -> Self {
        Self {
            rules: RuleSet::default(),
            limit: None,
            only_checked: false,
            live: true,
            random_seed: 0,
        }
    }
}

impl SmartPlaylist {
    pub fn new(rules: RuleSet) -> Self {
        Self {
            rules,
            ..Default::default()
        }
    }

    pub fn with_limit(mut self, limit: Limit) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("smart playlist serializes")
    }

    pub fn from_json(s: &str) -> Result<Self> {
        Ok(serde_json::from_str(s)?)
    }

    /// Validate every rule (recursively).
    pub fn validate(&self) -> Result<()> {
        let mut res = Ok(());
        self.rules.walk(&mut |n| {
            if let (Node::Rule(r), Ok(())) = (n, &res) {
                res = r.validate();
            }
        });
        res
    }

    /// Fields this playlist depends on (rules, limit order, flags) — a live
    /// playlist needs re-evaluation when one of them changes. Always includes
    /// the fields used by the limit and `Checked` when `only_checked` is set.
    pub fn fields_used(&self) -> Vec<Field> {
        let mut out = Vec::new();
        let mut add = |f: Field| {
            if !out.contains(&f) {
                out.push(f);
            }
        };
        self.rules.walk(&mut |n| {
            if let Node::Rule(r) = n {
                add(r.field);
            }
        });
        if self.only_checked {
            add(Field::Checked);
        }
        if let Some(l) = self.limit {
            match l.unit {
                LimitUnit::Minutes | LimitUnit::Hours => add(Field::Time),
                LimitUnit::MB | LimitUnit::GB => add(Field::Size),
                LimitUnit::Items => {}
            }
            match l.selected_by {
                SelectBy::Random => {}
                SelectBy::Album => add(Field::Album),
                SelectBy::Artist => add(Field::Artist),
                SelectBy::Genre => add(Field::Genre),
                SelectBy::Title => add(Field::Title),
                SelectBy::HighestRating | SelectBy::LowestRating => add(Field::Rating),
                SelectBy::MostPlayed | SelectBy::LeastPlayed => add(Field::Plays),
                SelectBy::MostRecentlyPlayed | SelectBy::LeastRecentlyPlayed => {
                    add(Field::LastPlayed)
                }
                SelectBy::MostRecentlyAdded | SelectBy::LeastRecentlyAdded => add(Field::DateAdded),
            }
        }
        out
    }

    /// Ids of playlists referenced by "Playlist is / is not" rules.
    pub fn referenced_playlists(&self) -> Vec<i64> {
        let mut out = Vec::new();
        self.rules.walk(&mut |n| {
            if let Node::Rule(Rule {
                value: Value::Playlist(id),
                ..
            }) = n
            {
                if !out.contains(id) {
                    out.push(*id);
                }
            }
        });
        out
    }

    /// Contains rules that could not be interpreted (they are ignored).
    pub fn has_unsupported(&self) -> bool {
        let mut found = false;
        self.rules
            .walk(&mut |n| found |= matches!(n, Node::Unsupported(_)));
        found
    }

    /// Whether the result depends on the current time (relative dates), so
    /// a live view should be refreshed periodically even without edits.
    pub fn is_time_dependent(&self) -> bool {
        let mut found = false;
        self.rules
            .walk(&mut |n| found |= matches!(n, Node::Rule(Rule { op: Op::InLast, .. })));
        found
    }
}

#[cfg(test)]
mod tests;
