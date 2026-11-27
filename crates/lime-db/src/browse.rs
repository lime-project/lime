//! Column browser (Genre / Artist / Album panes) and album grid queries.
//!
//! Each pane lists distinct keys filtered by the selections in the panes to
//! its left and by the search; an empty selection means "All". Keys are the
//! materialised sort keys, so lists come out in natural order.

use crate::{fts_query, Db, Result, SortBy};
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlParam;

/// Artist key of the collapsed "Compilations" entry (sorts first).
pub const COMPILATIONS_KEY: &str = "\u{1}";

/// Selections and options for the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseFilter {
    /// Selected genre keys (empty = all).
    pub genres: Vec<String>,
    /// Selected artist keys (empty = all).
    pub artists: Vec<String>,
    /// Selected album keys (empty = all).
    pub albums: Vec<String>,
    pub search: Option<String>,
    /// All compilation tracks appear under one "Compilations" artist.
    pub group_compilations: bool,
    /// Artist pane lists Album Artist (falling back to Artist).
    pub use_album_artists: bool,
}

impl Default for BrowseFilter {
    fn default() -> Self {
        Self {
            genres: Vec::new(),
            artists: Vec::new(),
            albums: Vec::new(),
            search: None,
            group_compilations: true,
            use_album_artists: true,
        }
    }
}

/// One row of the genre or artist pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseEntry {
    /// Selection key (pass back in [`BrowseFilter`]).
    pub key: String,
    /// Display name ("" = unknown; "Compilations" for the grouped entry).
    pub name: String,
    pub tracks: u32,
}

/// One album (album pane / grid cell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumEntry {
    pub key: String,
    pub album: String,
    /// Album artist (falling back to artist); "Compilations" for
    /// compilations without an album artist.
    pub artist: String,
    pub compilation: bool,
    pub year: Option<u32>,
    pub tracks: u32,
    pub duration_ms: u64,
    /// First track by disc/track number (for artwork and "play album").
    pub first_track: i64,
    /// Some artwork record of the album (highest id), if any track has one.
    pub artwork_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlbumSort {
    #[default]
    Artist,
    Title,
    ArtistYear,
    Year,
}

// These expressions must match the v3 expression indexes text-for-text.
pub(crate) const ALBUM_KEY: &str = "(CASE WHEN compilation != 0 THEN char(1) || k_album ELSE k_album_artist || char(31) || k_album END)";

fn artist_key(f: &BrowseFilter) -> &'static str {
    match (f.group_compilations, f.use_album_artists) {
        (true, true) => "(CASE WHEN compilation != 0 THEN char(1) ELSE k_album_artist END)",
        (true, false) => "(CASE WHEN compilation != 0 THEN char(1) ELSE k_artist END)",
        (false, true) => "k_album_artist",
        (false, false) => "k_artist",
    }
}

fn artist_name(f: &BrowseFilter) -> &'static str {
    match (f.group_compilations, f.use_album_artists) {
        (true, true) => {
            "(CASE WHEN compilation != 0 THEN 'Compilations' ELSE coalesce(nullif(album_artist, ''), artist, '') END)"
        }
        (true, false) => "(CASE WHEN compilation != 0 THEN 'Compilations' ELSE coalesce(artist, '') END)",
        (false, true) => "(CASE WHEN compilation != 0 AND coalesce(album_artist, '') = '' THEN 'Compilations' \
                          ELSE coalesce(nullif(album_artist, ''), artist, '') END)",
        (false, false) => "coalesce(artist, '')",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pane {
    Genre,
    Artist,
    Album,
    Tracks,
}

/// WHERE clause (without the keyword) for the panes left of `upto`.
fn conditions(f: &BrowseFilter, upto: Pane) -> (String, Vec<SqlParam>) {
    let mut conds = Vec::new();
    let mut params = Vec::new();
    let mut add_in = |expr: &str, keys: &[String]| {
        if !keys.is_empty() {
            conds.push(format!("{expr} IN ({})", vec!["?"; keys.len()].join(",")));
            params.extend(keys.iter().map(|k| SqlParam::Text(k.clone())));
        }
    };
    if upto > Pane::Genre {
        add_in("k_genre", &f.genres);
    }
    if upto > Pane::Artist {
        add_in(artist_key(f), &f.artists);
    }
    if upto > Pane::Album {
        add_in(ALBUM_KEY, &f.albums);
    }
    if let Some(q) = f.search.as_deref().map(fts_query).filter(|q| !q.is_empty()) {
        conds.push("id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?)".into());
        params.push(SqlParam::Text(q));
    }
    let w = if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    };
    (w, params)
}

impl Db {
    fn entries(&self, sql: &str, params: Vec<SqlParam>) -> Result<Vec<BrowseEntry>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(params_from_iter(params), |r| {
            Ok(BrowseEntry {
                key: r.get(0)?,
                name: r.get(1)?,
                tracks: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Genre pane (filtered by the search only). Unknown genre ("" key) last.
    pub fn browse_genres(&self, f: &BrowseFilter) -> Result<Vec<BrowseEntry>> {
        let (w, p) = conditions(f, Pane::Genre);
        let sql = format!(
            "SELECT k_genre, min(coalesce(genre, '')), count(*) FROM tracks{w} GROUP BY k_genre ORDER BY k_genre = '', k_genre"
        );
        self.entries(&sql, p)
    }

    /// Artist pane, filtered by selected genres and the search.
    /// "Compilations" first (when grouped), unknown artist last.
    pub fn browse_artists(&self, f: &BrowseFilter) -> Result<Vec<BrowseEntry>> {
        let (w, p) = conditions(f, Pane::Artist);
        let (k, n) = (artist_key(f), artist_name(f));
        let sql = format!(
            "SELECT {k} AS k, min({n}), count(*) FROM tracks{w} GROUP BY k ORDER BY k = '', k"
        );
        self.entries(&sql, p)
    }

    /// Album pane / grid, filtered by selected genres, artists and search.
    pub fn browse_albums(&self, f: &BrowseFilter, sort: AlbumSort) -> Result<Vec<AlbumEntry>> {
        let (w, p) = conditions(f, Pane::Album);
        let order = match sort {
            AlbumSort::Artist => "ak = '', ak, min(k_album)",
            AlbumSort::Title => "min(k_album) = '', min(k_album), ak",
            AlbumSort::ArtistYear => "ak = '', ak, max(year), min(k_album)",
            AlbumSort::Year => "max(year) IS NULL, max(year), ak, min(k_album)",
        };
        let sql = format!(
            "SELECT {ALBUM_KEY} AS key,
                    min(coalesce(album, '')),
                    min(CASE WHEN compilation != 0 AND coalesce(album_artist, '') = '' THEN 'Compilations'
                             ELSE coalesce(nullif(album_artist, ''), artist, '') END),
                    max(compilation), max(year), count(*), sum(duration_ms),
                    -- first track by disc/track number, packed with its id
                    min((min(coalesce(disc_no, 0), 65535) * 1000 + min(coalesce(track_no, 0), 999)) * 4294967296 + id),
                    max(artwork_id),
                    min(CASE WHEN compilation != 0 THEN '' ELSE k_album_artist END) AS ak
             FROM tracks{w} GROUP BY key ORDER BY {order}"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params_from_iter(p), |r| {
            Ok(AlbumEntry {
                key: r.get(0)?,
                album: r.get(1)?,
                artist: r.get(2)?,
                compilation: r.get(3)?,
                year: r.get(4)?,
                tracks: r.get(5)?,
                duration_ms: r.get::<_, i64>(6)? as u64,
                first_track: r.get::<_, i64>(7)? & 0xFFFF_FFFF,
                artwork_id: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Track ids for the current browser selection, sorted.
    pub fn browse_ids(&self, f: &BrowseFilter, sort: SortBy, desc: bool) -> Result<Vec<i64>> {
        let (w, p) = conditions(f, Pane::Tracks);
        let sql = format!("SELECT id FROM tracks{w} ORDER BY {}", sort.order_sql(desc));
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params_from_iter(p), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Number of distinct albums in the library (keys as in [`AlbumEntry::key`]).
    pub fn album_count(&self) -> Result<u64> {
        let sql = format!("SELECT count(DISTINCT {ALBUM_KEY}) FROM tracks");
        Ok(self.conn.query_row(&sql, [], |r| r.get::<_, i64>(0))? as u64)
    }

    /// (track id, album key) of every track, keys as in [`AlbumEntry::key`]
    /// (Album Flow maps any view's track list onto albums with this).
    pub fn track_album_keys(&self) -> Result<Vec<(i64, String)>> {
        let sql = format!("SELECT id, {ALBUM_KEY} FROM tracks");
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Tracks of one album key in disc/track order.
    pub fn album_tracks(&self, album_key: &str) -> Result<Vec<i64>> {
        let sql = format!(
            "SELECT id FROM tracks WHERE {ALBUM_KEY} = ? ORDER BY disc_no, track_no, k_title"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map([album_key], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
