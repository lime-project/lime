//! Library edits: tags, checked state, statistics (importers), deletion,
//! artwork references, full track details.

use crate::{file_stem, now_unix, Db, Result, SortKeys};
use rusqlite::types::Value as SqlParam;
use rusqlite::{params, params_from_iter, OptionalExtension};

/// Partial tag update. `None` leaves a field alone. For text fields
/// `Some("")` clears the value; for numbers `Some(None)` clears it.
/// An emptied title falls back to the file name, like a scan does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagEdit {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub grouping: Option<String>,
    pub comments: Option<String>,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_album: Option<String>,
    pub sort_composer: Option<String>,
    pub year: Option<Option<u32>>,
    pub track_no: Option<Option<u16>>,
    pub track_total: Option<Option<u16>>,
    pub disc_no: Option<Option<u16>>,
    pub disc_total: Option<Option<u16>>,
    pub bpm: Option<Option<u16>>,
    pub compilation: Option<bool>,
}

impl TagEdit {
    fn assignments(&self) -> Vec<(&'static str, SqlParam)> {
        let mut out = Vec::new();
        let text = |v: &Option<String>| {
            v.as_ref().map(|s| {
                if s.is_empty() {
                    SqlParam::Null
                } else {
                    SqlParam::Text(s.clone())
                }
            })
        };
        for (col, v) in [
            ("title", &self.title),
            ("artist", &self.artist),
            ("album_artist", &self.album_artist),
            ("album", &self.album),
            ("composer", &self.composer),
            ("genre", &self.genre),
            ("grouping", &self.grouping),
            ("comments", &self.comments),
            ("sort_title_tag", &self.sort_title),
            ("sort_artist_tag", &self.sort_artist),
            ("sort_album_artist_tag", &self.sort_album_artist),
            ("sort_album_tag", &self.sort_album),
            ("sort_composer_tag", &self.sort_composer),
        ] {
            if let Some(p) = text(v) {
                out.push((col, p));
            }
        }
        let num = |v: Option<Option<u32>>| {
            v.map(|n| n.map_or(SqlParam::Null, |n| SqlParam::Integer(n as i64)))
        };
        let small = |v: Option<Option<u16>>| num(v.map(|n| n.map(u32::from)));
        for (col, v) in [
            ("year", num(self.year)),
            ("track_no", small(self.track_no)),
            ("track_total", small(self.track_total)),
            ("disc_no", small(self.disc_no)),
            ("disc_total", small(self.disc_total)),
            ("bpm", small(self.bpm)),
        ] {
            if let Some(p) = v {
                out.push((col, p));
            }
        }
        if let Some(c) = self.compilation {
            out.push(("compilation", SqlParam::Integer(c as i64)));
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.assignments().is_empty()
    }
}

/// Play statistics as set by an importer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrackStats {
    pub play_count: u32,
    pub skip_count: u32,
    pub last_played: Option<i64>,
    pub last_skipped: Option<i64>,
    /// `None` keeps the current Date Added.
    pub date_added: Option<i64>,
}

/// An artwork record (image bytes live in the art cache, keyed by `hash`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artwork {
    pub id: i64,
    pub hash: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

/// Every stored field of a track (tag editor, exporters).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackDetail {
    pub id: i64,
    pub path: String,
    pub size: i64,
    pub mtime: i64,
    pub title: String,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub grouping: Option<String>,
    pub comments: Option<String>,
    pub year: Option<u32>,
    pub track_no: Option<u16>,
    pub track_total: Option<u16>,
    pub disc_no: Option<u16>,
    pub disc_total: Option<u16>,
    pub bpm: Option<u16>,
    pub compilation: bool,
    pub duration_ms: u64,
    pub bitrate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bit_depth: Option<u8>,
    pub codec: String,
    pub rg: [Option<f32>; 4],
    pub has_artwork: bool,
    pub artwork_id: Option<i64>,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_album: Option<String>,
    pub sort_composer: Option<String>,
    pub rating: u8,
    pub album_rating: u8,
    pub play_count: u32,
    pub skip_count: u32,
    pub last_played: Option<i64>,
    pub last_skipped: Option<i64>,
    pub date_added: i64,
    pub date_modified: i64,
    pub checked: bool,
}

const DETAIL_COLS: &str = "id,path,size,mtime,title,artist,album_artist,album,composer,genre,grouping,comments,year,
    track_no,track_total,disc_no,disc_total,bpm,compilation,duration_ms,bitrate,sample_rate,channels,bit_depth,codec,
    rg_track_gain,rg_track_peak,rg_album_gain,rg_album_peak,has_artwork,artwork_id,sort_title_tag,sort_artist_tag,
    sort_album_artist_tag,sort_album_tag,sort_composer_tag,rating,album_rating,play_count,skip_count,last_played,
    last_skipped,date_added,date_modified,checked";

impl Db {
    /// Full record of one track.
    pub fn track(&self, id: i64) -> Result<Option<TrackDetail>> {
        let sql = format!("SELECT {DETAIL_COLS} FROM tracks WHERE id = ?");
        Ok(self
            .conn
            .query_row(&sql, [id], |r| {
                Ok(TrackDetail {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    size: r.get(2)?,
                    mtime: r.get(3)?,
                    title: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    artist: r.get(5)?,
                    album_artist: r.get(6)?,
                    album: r.get(7)?,
                    composer: r.get(8)?,
                    genre: r.get(9)?,
                    grouping: r.get(10)?,
                    comments: r.get(11)?,
                    year: r.get(12)?,
                    track_no: r.get(13)?,
                    track_total: r.get(14)?,
                    disc_no: r.get(15)?,
                    disc_total: r.get(16)?,
                    bpm: r.get(17)?,
                    compilation: r.get(18)?,
                    duration_ms: r.get::<_, i64>(19)? as u64,
                    bitrate: r.get(20)?,
                    sample_rate: r.get(21)?,
                    channels: r.get(22)?,
                    bit_depth: r.get(23)?,
                    codec: r.get::<_, Option<String>>(24)?.unwrap_or_default(),
                    rg: [r.get(25)?, r.get(26)?, r.get(27)?, r.get(28)?],
                    has_artwork: r.get(29)?,
                    artwork_id: r.get(30)?,
                    sort_title: r.get(31)?,
                    sort_artist: r.get(32)?,
                    sort_album_artist: r.get(33)?,
                    sort_album: r.get(34)?,
                    sort_composer: r.get(35)?,
                    rating: r.get(36)?,
                    album_rating: r.get(37)?,
                    play_count: r.get(38)?,
                    skip_count: r.get(39)?,
                    last_played: r.get(40)?,
                    last_skipped: r.get(41)?,
                    date_added: r.get(42)?,
                    date_modified: r.get(43)?,
                    checked: r.get(44)?,
                })
            })
            .optional()?)
    }

    pub fn id_for_path(&self, path: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT id FROM tracks WHERE path = ?", [path], |r| r.get(0))
            .optional()?)
    }

    /// Partial tag update of one track; sort keys and search index follow.
    pub fn update_tags(&self, id: i64, edit: &TagEdit) -> Result<()> {
        self.update_tags_many(&[id], edit)
    }

    /// Apply the same partial edit to many tracks (multi-item Song Info).
    pub fn update_tags_many(&self, ids: &[i64], edit: &TagEdit) -> Result<()> {
        let sets = edit.assignments();
        if sets.is_empty() || ids.is_empty() {
            return Ok(());
        }
        let assign: Vec<String> = sets.iter().map(|(c, _)| format!("{c} = ?")).collect();
        let sql = format!(
            "UPDATE tracks SET {}, date_modified = ? WHERE id = ?",
            assign.join(", ")
        );
        let now = now_unix();
        self.atomic(|| {
            let mut st = self.conn.prepare(&sql)?;
            for &id in ids {
                let mut p: Vec<SqlParam> = sets.iter().map(|(_, v)| v.clone()).collect();
                p.push(SqlParam::Integer(now));
                p.push(SqlParam::Integer(id));
                st.execute(params_from_iter(p))?;
                self.recompute_keys(id)?;
            }
            Ok(())
        })
    }

    /// Re-derive the `k_*` sort keys (and a missing title) from stored tags.
    fn recompute_keys(&self, id: i64) -> Result<()> {
        let row = self
            .conn
            .query_row(
                "SELECT path,title,artist,album_artist,album,genre,compilation,sort_title_tag,sort_artist_tag,
                        sort_album_artist_tag,sort_album_tag FROM tracks WHERE id = ?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, bool>(6)?,
                        [r.get::<_, Option<String>>(7)?, r.get(8)?, r.get(9)?, r.get(10)?],
                    ))
                },
            )
            .optional()?;
        let Some((path, title, artist, aa, album, genre, comp, sorts)) = row else {
            return Ok(());
        };
        let title = title
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| file_stem(&path));
        let keys = SortKeys {
            title: &title,
            artist: artist.as_deref(),
            album_artist: aa.as_deref(),
            album: album.as_deref(),
            genre: genre.as_deref(),
            compilation: comp,
            sort_title: sorts[0].as_deref(),
            sort_artist: sorts[1].as_deref(),
            sort_album_artist: sorts[2].as_deref(),
            sort_album: sorts[3].as_deref(),
        }
        .compute();
        self.conn.execute(
            "UPDATE tracks SET title = ?, k_title = ?, k_artist = ?, k_album_artist = ?, k_album = ?, k_genre = ? WHERE id = ?",
            params![title, keys[0], keys[1], keys[2], keys[3], keys[4], id],
        )?;
        Ok(())
    }

    /// Check / uncheck tracks (unchecked tracks are skipped in playback and
    /// excluded by "match only checked" smart playlists).
    pub fn set_checked(&self, ids: &[i64], checked: bool) -> Result<()> {
        self.atomic(|| {
            let mut st = self
                .conn
                .prepare_cached("UPDATE tracks SET checked = ? WHERE id = ?")?;
            for id in ids {
                st.execute(params![checked, id])?;
            }
            Ok(())
        })
    }

    pub fn set_album_rating(&self, ids: &[i64], rating: u8) -> Result<()> {
        self.atomic(|| {
            let mut st = self
                .conn
                .prepare_cached("UPDATE tracks SET album_rating = ? WHERE id = ?")?;
            for id in ids {
                st.execute(params![rating.min(100), id])?;
            }
            Ok(())
        })
    }

    /// Overwrite play statistics (library importers).
    pub fn set_stats(&self, id: i64, s: &TrackStats) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET play_count = ?, skip_count = ?, last_played = ?, last_skipped = ?,
                date_added = coalesce(?, date_added) WHERE id = ?",
            params![
                s.play_count,
                s.skip_count,
                s.last_played,
                s.last_skipped,
                s.date_added,
                id
            ],
        )?;
        Ok(())
    }

    /// Point a track at a new file location (organize / consolidate /
    /// relocate). Fails if another track already has that path.
    pub fn set_track_path(&self, id: i64, path: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET path = ? WHERE id = ?",
            params![path, id],
        )?;
        Ok(())
    }

    /// Store ReplayGain values (track gain, track peak, album gain, album
    /// peak) — e.g. from loudness analysis. `None` clears a value.
    pub fn set_replaygain(&self, id: i64, rg: [Option<f32>; 4]) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET rg_track_gain = ?, rg_track_peak = ?, rg_album_gain = ?, rg_album_peak = ?
             WHERE id = ?",
            params![rg[0], rg[1], rg[2], rg[3], id],
        )?;
        Ok(())
    }

    /// "Reset plays" / "reset skips".
    pub fn reset_stats(&self, ids: &[i64], plays: bool, skips: bool) -> Result<()> {
        self.atomic(|| {
            for id in ids {
                if plays {
                    self.conn.execute(
                        "UPDATE tracks SET play_count = 0, last_played = NULL WHERE id = ?",
                        [id],
                    )?;
                }
                if skips {
                    self.conn.execute(
                        "UPDATE tracks SET skip_count = 0, last_skipped = NULL WHERE id = ?",
                        [id],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// Delete tracks from the library and from every playlist (files on disk
    /// are not touched).
    pub fn delete_tracks(&self, ids: &[i64]) -> Result<()> {
        self.atomic(|| {
            let mut items = self
                .conn
                .prepare_cached("DELETE FROM playlist_items WHERE track_id = ?")?;
            let mut tracks = self
                .conn
                .prepare_cached("DELETE FROM tracks WHERE id = ?")?;
            for id in ids {
                items.execute([id])?;
                tracks.execute([id])?;
            }
            Ok(())
        })
    }

    // ----------------------------------------------------------- artwork --

    /// Register an artwork record by content hash (idempotent); returns its id.
    pub fn upsert_artwork(&self, hash: &str, mime: &str, width: u32, height: u32) -> Result<i64> {
        Ok(self.conn.query_row(
            "INSERT INTO artwork (hash, mime, width, height) VALUES (?, ?, ?, ?)
             ON CONFLICT(hash) DO UPDATE SET mime = excluded.mime, width = excluded.width, height = excluded.height
             RETURNING id",
            params![hash, mime, width, height],
            |r| r.get(0),
        )?)
    }

    /// Point a track at an artwork (registered by hash); returns the artwork id.
    pub fn set_track_artwork(
        &self,
        track: i64,
        hash: &str,
        mime: &str,
        width: u32,
        height: u32,
    ) -> Result<i64> {
        self.atomic(|| {
            let art = self.upsert_artwork(hash, mime, width, height)?;
            self.set_artwork(&[track], Some(art))?;
            Ok(art)
        })
    }

    /// Set or clear (`None`) the artwork of tracks; keeps `has_artwork` in step.
    pub fn set_artwork(&self, tracks: &[i64], artwork: Option<i64>) -> Result<()> {
        self.atomic(|| {
            let mut st = self
                .conn
                .prepare_cached("UPDATE tracks SET artwork_id = ?, has_artwork = ? WHERE id = ?")?;
            for t in tracks {
                st.execute(params![artwork, artwork.is_some(), t])?;
            }
            Ok(())
        })
    }

    pub fn artwork(&self, id: i64) -> Result<Option<Artwork>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, hash, mime, width, height FROM artwork WHERE id = ?",
                [id],
                |r| {
                    Ok(Artwork {
                        id: r.get(0)?,
                        hash: r.get(1)?,
                        mime: r.get(2)?,
                        width: r.get(3)?,
                        height: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn track_artwork(&self, track: i64) -> Result<Option<Artwork>> {
        let id: Option<i64> = self
            .conn
            .query_row("SELECT artwork_id FROM tracks WHERE id = ?", [track], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        match id {
            Some(a) => self.artwork(a),
            None => Ok(None),
        }
    }

    /// Delete artwork records no track references; returns how many.
    pub fn prune_artwork(&self) -> Result<usize> {
        Ok(self
            .conn
            .execute("DELETE FROM artwork WHERE id NOT IN (SELECT artwork_id FROM tracks WHERE artwork_id IS NOT NULL)", [])?)
    }
}
