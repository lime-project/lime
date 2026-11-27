//! Lime's own loudness measurements (ReplayGain 2.0, −18 LUFS reference),
//! kept apart from the ReplayGain values read from the files' tags so the
//! player can choose between them (tags are often missing, or carry
//! streaming-service / ReplayGain 1 values that are several dB off).
//!
//! A row is valid for the file's `mtime` at measuring time; a changed file
//! is measured again. Created on open with `IF NOT EXISTS` (no schema bump).

use crate::browse::ALBUM_KEY;
use crate::{Db, Result};
use rusqlite::{params, params_from_iter, OptionalExtension};
use std::collections::HashMap;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS loudness (
    track_id   INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    mtime      INTEGER NOT NULL,
    track_gain REAL,
    track_peak REAL,
    album_gain REAL,
    album_peak REAL
);
"#;

/// [track gain, track peak, album gain, album peak].
pub type Rg = [Option<f32>; 4];

impl Db {
    /// Store a measurement (None gains = the file could not be measured;
    /// it is not retried until it changes).
    pub fn set_loudness(&self, id: i64, rg: Rg) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO loudness (track_id, mtime, track_gain, track_peak, album_gain, album_peak)
             SELECT id, mtime, ?, ?, ?, ? FROM tracks WHERE id = ?",
            params![rg[0], rg[1], rg[2], rg[3], id],
        )?;
        Ok(())
    }

    /// Valid measurements for `ids` (rows of changed files are skipped).
    pub fn loudness(&self, ids: &[i64]) -> Result<HashMap<i64, Rg>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(900) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT l.track_id, l.track_gain, l.track_peak, l.album_gain, l.album_peak
                 FROM loudness l JOIN tracks t ON t.id = l.track_id AND t.mtime = l.mtime
                 WHERE l.track_id IN ({marks}) AND l.track_gain IS NOT NULL"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows = st.query_map(params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]))
            })?;
            for row in rows {
                let (id, rg) = row?;
                out.insert(id, rg);
            }
        }
        Ok(out)
    }

    /// Next track still to measure: songs without ReplayGain tags first,
    /// then the rest (to check their tags). None when all are measured.
    pub fn loudness_next(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT t.id FROM tracks t LEFT JOIN loudness l ON l.track_id = t.id
                 WHERE l.track_id IS NULL OR l.mtime != t.mtime
                 ORDER BY (t.rg_track_gain IS NOT NULL), t.id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The tracks measured together with `id` (its album, for album gain;
    /// just itself when it has no album title): (id, path).
    pub fn loudness_group(&self, id: i64) -> Result<Vec<(i64, String)>> {
        let key: Option<(String, String, String)> = self
            .conn
            .query_row(
                &format!("SELECT {ALBUM_KEY}, coalesce(k_album, ''), path FROM tracks WHERE id = ?"),
                [id],
                |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((key, album, path)) = key else { return Ok(Vec::new()) };
        if album.trim().is_empty() {
            return Ok(vec![(id, path)]);
        }
        let sql = format!("SELECT id, path FROM tracks WHERE {ALBUM_KEY} = ? ORDER BY disc_no, track_no, id");
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// (measured, total) track counts.
    pub fn loudness_progress(&self) -> Result<(u64, u64)> {
        Ok(self.conn.query_row(
            "SELECT (SELECT count(*) FROM loudness l JOIN tracks t ON t.id = l.track_id AND t.mtime = l.mtime),
                    (SELECT count(*) FROM tracks)",
            [],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?)
    }
}
