//! Lime library database (SQLite, WAL).
//!
//! Views hold only sorted id lists; rows are fetched in pages. Sort columns
//! store precomputed natural sort keys so ordering uses plain indexes.
#![forbid(unsafe_code)]

mod browse;
mod edit;
pub mod loudness;
mod lookups;
mod maintenance;
pub mod paths;
mod playlists;
mod search;
mod sortkey;
pub mod stats;

pub use lime_smart as smart;
pub use browse::{AlbumEntry, AlbumSort, BrowseEntry, BrowseFilter, COMPILATIONS_KEY};
pub use edit::{Artwork, TagEdit, TrackDetail, TrackStats};
pub use lookups::{AlbumMb, CachedResponse, ImportBatch, WatchFolder};
pub use maintenance::DupOptions;
pub use playlists::{Playlist, PlaylistKind, PlaylistNode};
pub use sortkey::sort_key;

use rusqlite::{functions::FunctionFlags, params, params_from_iter, Connection, OptionalExtension};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("smart playlist: {0}")]
    Smart(#[from] lime_smart::Error),
    #[error("no such item: {0}")]
    NotFound(i64),
    #[error("{0}")]
    Invalid(String),
}
pub type Result<T> = std::result::Result<T, Error>;

const SCHEMA_VERSION: i32 = 5;

const SCHEMA_V1: &str = r#"
CREATE TABLE tracks (
    id              INTEGER PRIMARY KEY,
    path            TEXT NOT NULL UNIQUE,
    size            INTEGER NOT NULL,
    mtime           INTEGER NOT NULL,
    title           TEXT,
    artist          TEXT,
    album_artist    TEXT,
    album           TEXT,
    composer        TEXT,
    genre           TEXT,
    year            INTEGER,
    track_no        INTEGER,
    track_total     INTEGER,
    disc_no         INTEGER,
    disc_total      INTEGER,
    compilation     INTEGER NOT NULL DEFAULT 0,
    duration_ms     INTEGER NOT NULL DEFAULT 0,
    bitrate         INTEGER,
    sample_rate     INTEGER,
    channels        INTEGER,
    bit_depth       INTEGER,
    codec           TEXT,
    rg_track_gain   REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL,
    has_artwork     INTEGER NOT NULL DEFAULT 0,
    -- explicit sort overrides from tags
    sort_title_tag  TEXT, sort_artist_tag TEXT, sort_album_artist_tag TEXT, sort_album_tag TEXT,
    -- computed natural sort keys
    k_title         TEXT NOT NULL DEFAULT '',
    k_artist        TEXT NOT NULL DEFAULT '',
    k_album_artist  TEXT NOT NULL DEFAULT '',
    k_album         TEXT NOT NULL DEFAULT '',
    k_genre         TEXT NOT NULL DEFAULT '',
    -- user data
    rating          INTEGER NOT NULL DEFAULT 0,      -- 0..100
    play_count      INTEGER NOT NULL DEFAULT 0,
    skip_count      INTEGER NOT NULL DEFAULT 0,
    last_played     INTEGER,                          -- unix seconds
    last_skipped    INTEGER,
    date_added      INTEGER NOT NULL,
    date_modified   INTEGER NOT NULL,
    checked         INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX ix_album_order ON tracks(k_album_artist, k_album, disc_no, track_no);
CREATE INDEX ix_artist      ON tracks(k_artist, k_album, disc_no, track_no);
CREATE INDEX ix_title       ON tracks(k_title, k_artist);
CREATE INDEX ix_genre       ON tracks(k_genre, k_album_artist, k_album);
CREATE INDEX ix_added       ON tracks(date_added);
CREATE INDEX ix_rating      ON tracks(rating);
CREATE INDEX ix_played      ON tracks(last_played);
CREATE INDEX ix_plays       ON tracks(play_count);

CREATE VIRTUAL TABLE tracks_fts USING fts5(
    title, artist, album_artist, album, composer, genre,
    content='tracks', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER tracks_ai AFTER INSERT ON tracks BEGIN
    INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, composer, genre)
    VALUES (new.id, new.title, new.artist, new.album_artist, new.album, new.composer, new.genre);
END;
CREATE TRIGGER tracks_ad AFTER DELETE ON tracks BEGIN
    INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album_artist, album, composer, genre)
    VALUES ('delete', old.id, old.title, old.artist, old.album_artist, old.album, old.composer, old.genre);
END;
CREATE TRIGGER tracks_au AFTER UPDATE OF title, artist, album_artist, album, composer, genre ON tracks BEGIN
    INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album_artist, album, composer, genre)
    VALUES ('delete', old.id, old.title, old.artist, old.album_artist, old.album, old.composer, old.genre);
    INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, composer, genre)
    VALUES (new.id, new.title, new.artist, new.album_artist, new.album, new.composer, new.genre);
END;

CREATE TABLE playlists (
    id          INTEGER PRIMARY KEY,
    parent_id   INTEGER REFERENCES playlists(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    kind        INTEGER NOT NULL,          -- 0 manual, 1 smart, 2 folder
    rules_json  TEXT,
    position    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    pos         INTEGER NOT NULL,
    track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, pos)
);
CREATE INDEX ix_pl_track ON playlist_items(track_id);

CREATE TABLE folders (
    id      INTEGER PRIMARY KEY,
    path    TEXT NOT NULL UNIQUE,
    watch   INTEGER NOT NULL DEFAULT 1
);
"#;

/// v3: playlists API, artwork table, extra editable tag fields, browse indexes.
const SCHEMA_V3: &str = r#"
CREATE TABLE artwork (
    id      INTEGER PRIMARY KEY,
    hash    TEXT NOT NULL UNIQUE,      -- content hash (lime-art ArtId, hex)
    mime    TEXT NOT NULL DEFAULT '',
    width   INTEGER NOT NULL DEFAULT 0,
    height  INTEGER NOT NULL DEFAULT 0
);
ALTER TABLE tracks ADD COLUMN grouping TEXT;
ALTER TABLE tracks ADD COLUMN comments TEXT;
ALTER TABLE tracks ADD COLUMN bpm INTEGER;
ALTER TABLE tracks ADD COLUMN album_rating INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tracks ADD COLUMN sort_composer_tag TEXT;
ALTER TABLE tracks ADD COLUMN artwork_id INTEGER REFERENCES artwork(id) ON DELETE SET NULL;
CREATE INDEX ix_artwork ON tracks(artwork_id);

ALTER TABLE playlists ADD COLUMN builtin TEXT;
ALTER TABLE playlists ADD COLUMN view_sort TEXT;
ALTER TABLE playlists ADD COLUMN view_desc INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX ix_pl_builtin ON playlists(builtin) WHERE builtin IS NOT NULL;
CREATE INDEX ix_pl_parent ON playlists(parent_id, position);

-- Column browser: covering indexes for the genre and (grouped, album-artist)
-- artist panes. The CASE expression must match browse.rs text-for-text.
CREATE INDEX ix_browse_artist ON tracks((CASE WHEN compilation != 0 THEN char(1) ELSE k_album_artist END),
    compilation, album_artist, artist);
CREATE INDEX ix_browse_genre ON tracks(k_genre, genre);
"#;

/// Fields written from a file's tags (user data is never touched by scans).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileRecord {
    pub path: String,
    pub size: i64,
    pub mtime: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub track_no: Option<u16>,
    pub track_total: Option<u16>,
    pub disc_no: Option<u16>,
    pub disc_total: Option<u16>,
    pub compilation: bool,
    pub duration_ms: u64,
    pub bitrate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bit_depth: Option<u8>,
    pub codec: String,
    pub rg: [Option<f32>; 4], // track gain, track peak, album gain, album peak
    pub has_artwork: bool,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_album: Option<String>,
    // v3 columns (tag-derived like the rest).
    pub sort_composer: Option<String>,
    pub grouping: Option<String>,
    pub comments: Option<String>,
    pub bpm: Option<u16>,
}

/// A row as shown in list views.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackRow {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_no: Option<u16>,
    pub disc_no: Option<u16>,
    pub duration_ms: u64,
    pub rating: u8,
    pub play_count: u32,
    pub last_played: Option<i64>,
    pub date_added: i64,
    pub bitrate: Option<u32>,
    pub size: i64,
    pub codec: String,
    pub rg: [Option<f32>; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    /// Album artist, album, disc, track Ã¢â‚¬â€ the library's natural order.
    Album,
    Artist,
    Title,
    Genre,
    DateAdded,
    Rating,
    PlayCount,
    LastPlayed,
    Duration,
    Year,
}

impl SortBy {
    pub const ALL: [SortBy; 10] = [
        SortBy::Album,
        SortBy::Artist,
        SortBy::Title,
        SortBy::Genre,
        SortBy::DateAdded,
        SortBy::Rating,
        SortBy::PlayCount,
        SortBy::LastPlayed,
        SortBy::Duration,
        SortBy::Year,
    ];

    /// Stable name (stored per playlist).
    pub fn as_str(self) -> &'static str {
        match self {
            SortBy::Album => "album",
            SortBy::Artist => "artist",
            SortBy::Title => "title",
            SortBy::Genre => "genre",
            SortBy::DateAdded => "date_added",
            SortBy::Rating => "rating",
            SortBy::PlayCount => "play_count",
            SortBy::LastPlayed => "last_played",
            SortBy::Duration => "duration",
            SortBy::Year => "year",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// ORDER BY clause; column names are unqualified so it works with or
    /// without the `t` alias (all referenced columns are unique to `tracks`).
    pub(crate) fn order_sql(self, desc: bool) -> String {
        let d = if desc { "DESC" } else { "ASC" };
        match self {
            SortBy::Album => format!(
                "(k_album = '') , k_album_artist {d}, k_album {d}, disc_no, track_no, k_title"
            ),
            SortBy::Artist => format!("(k_artist = ''), k_artist {d}, k_album, disc_no, track_no"),
            SortBy::Title => format!("k_title {d}, k_artist"),
            SortBy::Genre => {
                format!("(k_genre = ''), k_genre {d}, k_album_artist, k_album, disc_no, track_no")
            }
            SortBy::DateAdded => {
                format!("date_added {d}, k_album_artist, k_album, disc_no, track_no")
            }
            SortBy::Rating => format!("rating {d}, k_album_artist, k_album, disc_no, track_no"),
            SortBy::PlayCount => {
                format!("play_count {d}, k_album_artist, k_album, disc_no, track_no")
            }
            SortBy::LastPlayed => format!("last_played {d}, k_album_artist, k_album"),
            SortBy::Duration => format!("duration_ms {d}, k_title"),
            SortBy::Year => format!("year {d}, k_album_artist, k_album, disc_no, track_no"),
        }
    }
}

/// Built-in library views shown in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Music,
    RecentlyAdded,
    RecentlyPlayed,
    TopRated,
    MostPlayed,
}

impl View {
    /// Key of the built-in smart playlist seeded for this view (see
    /// [`Db::builtin_playlist`]); `None` for the whole library.
    pub fn builtin_key(self) -> Option<&'static str> {
        match self {
            View::Music => None,
            View::RecentlyAdded => Some("recently_added"),
            View::RecentlyPlayed => Some("recently_played"),
            View::TopRated => Some("top_rated"),
            View::MostPlayed => Some("most_played"),
        }
    }

    /// (WHERE clause, fixed ORDER BY, LIMIT)
    fn sql(self) -> (Option<&'static str>, Option<&'static str>, Option<u32>) {
        match self {
            View::Music => (None, None, None),
            View::RecentlyAdded => (
                Some("t.date_added >= strftime('%s','now') - 30*86400"),
                Some("t.date_added DESC, t.k_album_artist, t.k_album, t.disc_no, t.track_no"),
                None,
            ),
            View::RecentlyPlayed => (
                Some("t.last_played IS NOT NULL"),
                Some("t.last_played DESC"),
                Some(250),
            ),
            View::TopRated => (Some("t.rating >= 80"), None, None),
            View::MostPlayed => (
                Some("t.play_count > 0"),
                Some("t.play_count DESC, t.last_played DESC"),
                Some(250),
            ),
        }
    }
}

/// (track id, path, ReplayGain [track gain, track peak, album gain, album peak]).
pub type Source = (i64, String, [Option<f32>; 4]);

/// Library totals for the status bar.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    pub count: u64,
    pub duration_ms: u64,
    pub size: u64,
}

pub struct Db {
    conn: Connection,
    /// Local offset from UTC in seconds, for calendar-day rules.
    utc_offset: i64,
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let conn = Connection::open(path)?;
        backup_before_migration(&conn, path);
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
             PRAGMA temp_store=MEMORY; PRAGMA cache_size=-65536;",
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.create_scalar_function(
            lime_smart::FOLD_FN,
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                Ok(lime_smart::fold(
                    &ctx.get::<Option<String>>(0)?.unwrap_or_default(),
                ))
            },
        )?;
        search::register(&conn)?;
        let v: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v < SCHEMA_VERSION {
            let tx = conn.unchecked_transaction()?;
            if v < 1 {
                tx.execute_batch(SCHEMA_V1)?;
            }
            if v < 2 {
                tx.execute_batch(
                    "CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
                )?;
            }
            if v < 3 {
                tx.execute_batch(SCHEMA_V3)?;
            }
            if v < 4 {
                tx.execute_batch(lookups::SCHEMA_V4)?;
            }
            if v < 5 {
                tx.execute_batch(search::SCHEMA_V5)?;
            }
            tx.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))?;
            tx.commit()?;
        }
        conn.execute_batch(loudness::SCHEMA)?;
        search::prepare(&conn)?;
        let utc_offset = conn
            .query_row(
                "SELECT strftime('%s','now','localtime') - strftime('%s','now')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let db = Self { conn, utc_offset };
        db.seed_builtin_playlists()?;
        Ok(db)
    }

    /// Run `f` atomically. Inside an open transaction (e.g. [`Db::batch`])
    /// it joins that transaction instead of nesting a savepoint: nested
    /// savepoints make large imports several times slower, and the batch
    /// rolls back as a whole when the error is propagated.
    pub(crate) fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f();
        }
        self.conn.execute_batch("SAVEPOINT lime_sp")?;
        match f() {
            Ok(v) => {
                self.conn.execute_batch("RELEASE lime_sp")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO lime_sp; RELEASE lime_sp");
                Err(e)
            }
        }
    }

    /// Run many operations in one transaction (bulk import): everything `f`
    /// does is committed together, or rolled back if it returns an error.
    /// All `Db` methods may be called inside, including other batches.
    /// Propagate errors out of `f` (`?`): an error swallowed inside may
    /// leave that one call's partial changes in the batch.
    pub fn batch<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("SAVEPOINT lime_batch")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("RELEASE lime_batch")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO lime_batch; RELEASE lime_batch");
                Err(e)
            }
        }
    }

    /// Local UTC offset in seconds used for calendar-day smart rules.
    pub fn utc_offset(&self) -> i64 {
        self.utc_offset
    }

    /// Override the UTC offset (tests, or a user time-zone setting).
    pub fn set_utc_offset(&mut self, secs: i64) {
        self.utc_offset = secs;
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Default database location: `%APPDATA%\Lime\library.db`.
    pub fn default_path() -> Option<std::path::PathBuf> {
        paths::roaming_dir().map(|d| d.join("library.db"))
    }

    // ------------------------------------------------------------- meta --

    pub fn meta_get(&self, key: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)",
            params![key, value],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------- folders --

    pub fn add_folder(&self, path: &str) -> Result<()> {
        self.conn
            .execute("INSERT OR IGNORE INTO folders(path) VALUES (?)", [path])?;
        Ok(())
    }

    pub fn folders(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT path FROM folders ORDER BY path")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------------ scans --

    /// (path Ã¢â€ â€™ (id, size, mtime)) for change detection.
    pub fn file_index(&self) -> Result<std::collections::HashMap<String, (i64, i64, i64)>> {
        let mut st = self
            .conn
            .prepare("SELECT path, id, size, mtime FROM tracks")?;
        let mut out = std::collections::HashMap::new();
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            out.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?));
        }
        Ok(out)
    }

    /// Insert or update file-derived fields for many records in one transaction.
    pub fn upsert_files(&mut self, recs: &[FileRecord]) -> Result<()> {
        let now = now_unix();
        self.atomic(|| {
            let mut st = self.conn.prepare_cached(
                "INSERT INTO tracks (path,size,mtime,title,artist,album_artist,album,composer,genre,year,
                    track_no,track_total,disc_no,disc_total,compilation,duration_ms,bitrate,sample_rate,channels,
                    bit_depth,codec,rg_track_gain,rg_track_peak,rg_album_gain,rg_album_peak,has_artwork,
                    sort_title_tag,sort_artist_tag,sort_album_artist_tag,sort_album_tag,
                    k_title,k_artist,k_album_artist,k_album,k_genre,date_added,date_modified,
                    sort_composer_tag,grouping,comments,bpm,search_text)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,
                    ?27,?28,?29,?30,?31,?32,?33,?34,?35,?36,?36,?37,?38,?39,?40,?41)
                 ON CONFLICT(path) DO UPDATE SET
                    size=excluded.size, mtime=excluded.mtime, title=excluded.title, artist=excluded.artist,
                    album_artist=excluded.album_artist, album=excluded.album, composer=excluded.composer,
                    genre=excluded.genre, year=excluded.year, track_no=excluded.track_no,
                    track_total=excluded.track_total, disc_no=excluded.disc_no, disc_total=excluded.disc_total,
                    compilation=excluded.compilation, duration_ms=excluded.duration_ms, bitrate=excluded.bitrate,
                    sample_rate=excluded.sample_rate, channels=excluded.channels, bit_depth=excluded.bit_depth,
                    codec=excluded.codec, rg_track_gain=excluded.rg_track_gain, rg_track_peak=excluded.rg_track_peak,
                    rg_album_gain=excluded.rg_album_gain, rg_album_peak=excluded.rg_album_peak,
                    has_artwork=excluded.has_artwork, sort_title_tag=excluded.sort_title_tag,
                    sort_artist_tag=excluded.sort_artist_tag, sort_album_artist_tag=excluded.sort_album_artist_tag,
                    sort_album_tag=excluded.sort_album_tag, k_title=excluded.k_title, k_artist=excluded.k_artist,
                    k_album_artist=excluded.k_album_artist, k_album=excluded.k_album, k_genre=excluded.k_genre,
                    date_modified=excluded.date_modified, sort_composer_tag=excluded.sort_composer_tag,
                    grouping=excluded.grouping, comments=excluded.comments, bpm=excluded.bpm,
                    search_text=excluded.search_text",
            )?;
            for r in recs {
                let title = r.title.clone().unwrap_or_else(|| file_stem(&r.path));
                let [k_title, k_artist, k_album_artist, k_album, k_genre] = SortKeys {
                    title: &title,
                    artist: r.artist.as_deref(),
                    album_artist: r.album_artist.as_deref(),
                    album: r.album.as_deref(),
                    genre: r.genre.as_deref(),
                    compilation: r.compilation,
                    sort_title: r.sort_title.as_deref(),
                    sort_artist: r.sort_artist.as_deref(),
                    sort_album_artist: r.sort_album_artist.as_deref(),
                    sort_album: r.sort_album.as_deref(),
                }
                .compute();
                // Same fields and order as the search SQL function.
                let search_text = lime_search::index_text(
                    [Some(title.as_str()), r.artist.as_deref(), r.album_artist.as_deref(), r.album.as_deref(), r.composer.as_deref(), r.genre.as_deref()]
                        .into_iter()
                        .map(|f| f.unwrap_or("")),
                );
                st.execute(params![
                    r.path, r.size, r.mtime, title, r.artist, r.album_artist, r.album, r.composer, r.genre, r.year,
                    r.track_no, r.track_total, r.disc_no, r.disc_total, r.compilation, r.duration_ms as i64,
                    r.bitrate, r.sample_rate, r.channels, r.bit_depth, r.codec, r.rg[0], r.rg[1], r.rg[2], r.rg[3],
                    r.has_artwork, r.sort_title, r.sort_artist, r.sort_album_artist, r.sort_album,
                    k_title, k_artist, k_album_artist, k_album, k_genre, now,
                    r.sort_composer, r.grouping, r.comments, r.bpm, search_text,
                ])?;
            }
            Ok(())
        })
    }

    /// Delete tracks from the library (also from every playlist).
    pub fn remove_ids(&mut self, ids: &[i64]) -> Result<()> {
        self.delete_tracks(ids)
    }

    // ---------------------------------------------------------- queries --

    /// Track ids for a view, optionally filtered by a search string, sorted.
    pub fn query_ids(&self, search: Option<&str>, sort: SortBy, desc: bool) -> Result<Vec<i64>> {
        let order = sort.order_sql(desc);
        let ids = match search.map(fts_query).filter(|q| !q.is_empty()) {
            Some(q) => {
                let sql = format!(
                    "SELECT t.id FROM tracks t JOIN tracks_fts f ON f.rowid = t.id
                     WHERE tracks_fts MATCH ?1 ORDER BY {order}"
                );
                let mut st = self.conn.prepare_cached(&sql)?;
                let rows = st.query_map([q], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            }
            None => {
                let sql = format!("SELECT id FROM tracks ORDER BY {order}");
                let mut st = self.conn.prepare_cached(&sql)?;
                let rows = st.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            }
        };
        Ok(ids)
    }

    /// Ids for a built-in library view, optionally narrowed by a search.
    pub fn view_ids(
        &self,
        view: View,
        search: Option<&str>,
        sort: SortBy,
        desc: bool,
    ) -> Result<Vec<i64>> {
        let (filter, order_override, limit) = view.sql();
        let order = order_override
            .map(str::to_string)
            .unwrap_or_else(|| sort.order_sql(desc));
        let fts = search.map(fts_query).filter(|q| !q.is_empty());
        let mut sql = String::from("SELECT t.id FROM tracks t");
        if fts.is_some() {
            sql.push_str(" JOIN tracks_fts f ON f.rowid = t.id");
        }
        let mut conds = Vec::new();
        if let Some(f) = filter {
            conds.push(f.to_string());
        }
        if fts.is_some() {
            conds.push("tracks_fts MATCH ?1".to_string());
        }
        if !conds.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conds.join(" AND "));
        }
        sql.push_str(&format!(" ORDER BY {order}"));
        if let Some(l) = limit {
            sql.push_str(&format!(" LIMIT {l}"));
        }
        let mut st = self.conn.prepare_cached(&sql)?;
        let ids = match fts {
            Some(q) => st
                .query_map([q], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?,
            None => st
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?,
        };
        Ok(ids)
    }

    /// (path, ReplayGain) for each id, in order â€” what the player needs.
    pub fn sources(&self, ids: &[i64]) -> Result<Vec<Source>> {
        let mut by_id = std::collections::HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(900) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, path, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak FROM tracks WHERE id IN ({marks})"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows = st.query_map(params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                ))
            })?;
            for row in rows {
                let (id, path, rg) = row?;
                by_id.insert(id, (path, rg));
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| by_id.remove(id).map(|(p, rg)| (*id, p, rg)))
            .collect())
    }

    /// Fetch rows for a page of ids, returned in the same order as `ids`.
    pub fn rows(&self, ids: &[i64]) -> Result<Vec<TrackRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT id,path,title,artist,album_artist,album,genre,year,track_no,disc_no,duration_ms,rating,
                    play_count,last_played,date_added,bitrate,size,codec,
                    rg_track_gain,rg_track_peak,rg_album_gain,rg_album_peak
             FROM tracks WHERE id IN ({marks})"
        );
        let mut st = self.conn.prepare(&sql)?;
        let mut by_id = std::collections::HashMap::with_capacity(ids.len());
        let rows = st.query_map(params_from_iter(ids.iter()), |r| {
            Ok(TrackRow {
                id: r.get(0)?,
                path: r.get(1)?,
                title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                artist: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                album_artist: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                album: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                genre: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                year: r.get(7)?,
                track_no: r.get(8)?,
                disc_no: r.get(9)?,
                duration_ms: r.get::<_, i64>(10)? as u64,
                rating: r.get(11)?,
                play_count: r.get(12)?,
                last_played: r.get(13)?,
                date_added: r.get(14)?,
                bitrate: r.get(15)?,
                size: r.get(16)?,
                codec: r.get::<_, Option<String>>(17)?.unwrap_or_default(),
                rg: [r.get(18)?, r.get(19)?, r.get(20)?, r.get(21)?],
            })
        })?;
        for row in rows {
            let row = row?;
            by_id.insert(row.id, row);
        }
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    pub fn totals(&self, ids: Option<&[i64]>) -> Result<Totals> {
        let map = |r: &rusqlite::Row<'_>| {
            Ok(Totals {
                count: r.get::<_, i64>(0)? as u64,
                duration_ms: r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u64,
                size: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
            })
        };
        match ids {
            None => Ok(self.conn.query_row(
                "SELECT COUNT(*), SUM(duration_ms), SUM(size) FROM tracks",
                [],
                map,
            )?),
            Some(ids) => {
                let mut t = Totals::default();
                for chunk in ids.chunks(900) {
                    let marks = vec!["?"; chunk.len()].join(",");
                    let sql = format!("SELECT COUNT(*), SUM(duration_ms), SUM(size) FROM tracks WHERE id IN ({marks})");
                    let part = self
                        .conn
                        .query_row(&sql, params_from_iter(chunk.iter()), map)?;
                    t.count += part.count;
                    t.duration_ms += part.duration_ms;
                    t.size += part.size;
                }
                Ok(t)
            }
        }
    }

    pub fn track_count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get::<_, i64>(0))?
            as u64)
    }

    pub fn path_of(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT path FROM tracks WHERE id = ?", [id], |r| r.get(0))
            .optional()?)
    }

    // ------------------------------------------------------- user data --

    pub fn set_rating(&self, id: i64, rating: u8) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET rating = ? WHERE id = ?",
            params![rating.min(100), id],
        )?;
        Ok(())
    }

    /// Apply the play/skip rule (see `stats`) when playback of a track ends.
    pub fn record_playback_end(
        &self,
        id: i64,
        ended: stats::PlaybackEnd,
    ) -> Result<stats::Outcome> {
        let outcome = stats::classify(ended);
        let now = now_unix();
        match outcome {
            stats::Outcome::Play => {
                self.conn.execute(
                    "UPDATE tracks SET play_count = play_count + 1, last_played = ? WHERE id = ?",
                    params![now, id],
                )?;
            }
            stats::Outcome::Skip => {
                self.conn.execute(
                    "UPDATE tracks SET skip_count = skip_count + 1, last_skipped = ? WHERE id = ?",
                    params![now, id],
                )?;
            }
            stats::Outcome::Nothing => {}
        }
        Ok(outcome)
    }
}

/// Inputs for the materialised `k_*` sort keys (spec 01 Â§2).
pub(crate) struct SortKeys<'a> {
    pub title: &'a str,
    pub artist: Option<&'a str>,
    pub album_artist: Option<&'a str>,
    pub album: Option<&'a str>,
    pub genre: Option<&'a str>,
    pub compilation: bool,
    pub sort_title: Option<&'a str>,
    pub sort_artist: Option<&'a str>,
    pub sort_album_artist: Option<&'a str>,
    pub sort_album: Option<&'a str>,
}

impl SortKeys<'_> {
    /// [k_title, k_artist, k_album_artist, k_album, k_genre]
    pub fn compute(&self) -> [String; 5] {
        let artist = self.artist.unwrap_or("");
        let album_artist = self.album_artist.filter(|s| !s.is_empty());
        let k_album_artist = if self.compilation && album_artist.is_none() {
            sort_key(None, "compilations")
        } else {
            sort_key(self.sort_album_artist, album_artist.unwrap_or(artist))
        };
        [
            sort_key(self.sort_title, self.title),
            sort_key(self.sort_artist, artist),
            k_album_artist,
            sort_key(self.sort_album, self.album.unwrap_or("")),
            sort_key(None, self.genre.unwrap_or("")),
        ]
    }
}

/// Build an FTS5 query over `tracks_fts` (see [`lime_search::fts_query`]):
/// every word must match as a prefix, folded like the index.
pub(crate) fn fts_query(input: &str) -> String {
    lime_search::fts_query(input)
}

/// Before an existing database is migrated to a newer schema, keep a
/// consistent copy next to it (`library.db.bak-v4`), once per old version.
/// Best effort: a failed backup does not block opening the library.
fn backup_before_migration(conn: &Connection, path: &Path) {
    let v: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if v < 1 || v >= SCHEMA_VERSION {
        return;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".bak-v{v}"));
    let bak = std::path::PathBuf::from(name);
    if bak.exists() {
        return;
    }
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    if conn
        .execute("VACUUM INTO ?1", [bak.to_string_lossy()])
        .is_err()
    {
        let _ = std::fs::remove_file(&bak);
    }
}

pub(crate) fn file_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_v3;

#[cfg(test)]
mod tests_search;
