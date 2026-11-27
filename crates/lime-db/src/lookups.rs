//! Schema v4 side tables for library lookups and watch-folder imports.
//!
//! * `mb_cache` — raw MusicBrainz / Cover Art Archive responses by URL with
//!   the time they were fetched (the online client consults it first).
//! * `album_mb` — per album (album key as in [`crate::AlbumEntry::key`]):
//!   the matched release, whether the user pinned / dismissed it, the
//!   have/total counts and the serialized report (JSON, owned by lime-ops).
//! * `watch_folders`, `import_seen`, `import_batches` — watch-folder
//!   auto-import: configured folders, files already handled, and each
//!   import with what is needed to undo it.
//!
//! JSON payloads are opaque text here; lime-db has no serde dependency.

use crate::{now_unix, Db, Result};
use rusqlite::{params, OptionalExtension};

pub(crate) const SCHEMA_V4: &str = r#"
CREATE TABLE mb_cache (
    url     TEXT PRIMARY KEY,
    status  INTEGER NOT NULL,
    body    BLOB NOT NULL,
    fetched INTEGER NOT NULL
);
CREATE TABLE album_mb (
    album_key  TEXT PRIMARY KEY,
    release_id TEXT,
    pinned     INTEGER NOT NULL DEFAULT 0,
    dismissed  INTEGER NOT NULL DEFAULT 0,
    have       INTEGER,
    total      INTEGER,
    status     TEXT NOT NULL DEFAULT '',
    report     TEXT,
    checked    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE watch_folders (
    id        INTEGER PRIMARY KEY,
    path      TEXT NOT NULL UNIQUE,
    mode      TEXT NOT NULL DEFAULT 'in_place',
    auto_tags INTEGER NOT NULL DEFAULT 0,
    enabled   INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE import_seen (
    path  TEXT PRIMARY KEY,
    size  INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    batch INTEGER,
    at    INTEGER NOT NULL
);
CREATE TABLE import_batches (
    id        INTEGER PRIMARY KEY,
    created   INTEGER NOT NULL,
    source    TEXT NOT NULL,
    mode      TEXT NOT NULL,
    summary   TEXT NOT NULL DEFAULT '',
    track_ids TEXT NOT NULL DEFAULT '',
    journal   TEXT,
    review    TEXT,
    undone    INTEGER NOT NULL DEFAULT 0
);
"#;

/// A cached HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Unix seconds.
    pub fetched: i64,
}

/// Stored match state of one album.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumMb {
    pub album_key: String,
    pub release_id: Option<String>,
    /// The user chose this release (Change Release); never replaced by a search.
    pub pinned: bool,
    /// The user dismissed the album from the missing-tracks list.
    pub dismissed: bool,
    pub have: Option<u32>,
    pub total: Option<u32>,
    /// `matched`, `no_match`, `error`, or empty.
    pub status: String,
    /// Serialized report (lime-ops `missing::AlbumReport` JSON).
    pub report: Option<String>,
    pub checked: i64,
}

/// A watch folder for auto-import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchFolder {
    pub id: i64,
    pub path: String,
    /// `in_place`, `copy` or `move` (the latter two organize into the library).
    pub mode: String,
    /// Apply MusicBrainz tag fixes without review when the match is confident.
    pub auto_tags: bool,
    pub enabled: bool,
}

/// One import (for the notification and Undo).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportBatch {
    pub id: i64,
    pub created: i64,
    pub source: String,
    pub mode: String,
    pub summary: String,
    pub track_ids: Vec<i64>,
    /// Path of the organize undo journal (copy/move modes).
    pub journal: Option<String>,
    /// Pending tag review (JSON, owned by lime-ops), if any.
    pub review: Option<String>,
    pub undone: bool,
}

fn ids_text(ids: &[i64]) -> String {
    ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

fn parse_ids(s: &str) -> Vec<i64> {
    s.split(',').filter_map(|x| x.trim().parse().ok()).collect()
}

impl Db {
    // --------------------------------------------------------- mb cache --

    pub fn mb_cache_get(&self, url: &str) -> Result<Option<CachedResponse>> {
        Ok(self
            .conn
            .query_row("SELECT status, body, fetched FROM mb_cache WHERE url = ?", [url], |r| {
                Ok(CachedResponse { status: r.get::<_, i64>(0)? as u16, body: r.get(1)?, fetched: r.get(2)? })
            })
            .optional()?)
    }

    pub fn mb_cache_put(&self, url: &str, status: u16, body: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO mb_cache (url, status, body, fetched) VALUES (?1, ?2, ?3, ?4)",
            params![url, status as i64, body, now_unix()],
        )?;
        Ok(())
    }

    /// Drop cached responses older than `max_age_secs` (0 = all).
    pub fn mb_cache_prune(&self, max_age_secs: i64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM mb_cache WHERE fetched <= ?", [now_unix() - max_age_secs])?)
    }

    // --------------------------------------------------------- album_mb --

    pub fn album_mb(&self, key: &str) -> Result<Option<AlbumMb>> {
        Ok(self
            .conn
            .query_row(
                "SELECT album_key, release_id, pinned, dismissed, have, total, status, report, checked
                 FROM album_mb WHERE album_key = ?",
                [key],
                row_album_mb,
            )
            .optional()?)
    }

    pub fn album_mb_all(&self) -> Result<Vec<AlbumMb>> {
        let mut st = self.conn.prepare(
            "SELECT album_key, release_id, pinned, dismissed, have, total, status, report, checked FROM album_mb",
        )?;
        let rows = st.query_map([], row_album_mb)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store a computed match (keeps `pinned` / `dismissed`).
    pub fn album_mb_store(
        &self,
        key: &str,
        release_id: Option<&str>,
        have_total: Option<(u32, u32)>,
        status: &str,
        report: Option<&str>,
    ) -> Result<()> {
        let (have, total) = have_total.map_or((None, None), |(h, t)| (Some(h), Some(t)));
        self.conn.execute(
            "INSERT INTO album_mb (album_key, release_id, have, total, status, report, checked)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(album_key) DO UPDATE SET release_id = excluded.release_id, have = excluded.have,
                total = excluded.total, status = excluded.status, report = excluded.report, checked = excluded.checked",
            params![key, release_id, have, total, status, report, now_unix()],
        )?;
        Ok(())
    }

    /// Pin a release for an album (`None` = unpin, back to automatic).
    pub fn album_mb_pin(&self, key: &str, release_id: Option<&str>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO album_mb (album_key, release_id, pinned) VALUES (?1, ?2, ?3)
             ON CONFLICT(album_key) DO UPDATE SET release_id = excluded.release_id, pinned = excluded.pinned",
            params![key, release_id, release_id.is_some()],
        )?;
        Ok(())
    }

    pub fn album_mb_dismiss(&self, key: &str, dismissed: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO album_mb (album_key, dismissed) VALUES (?1, ?2)
             ON CONFLICT(album_key) DO UPDATE SET dismissed = excluded.dismissed",
            params![key, dismissed],
        )?;
        Ok(())
    }

    /// (have, total) of an album when a match is known.
    pub fn album_completeness(&self, key: &str) -> Result<Option<(u32, u32)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT have, total FROM album_mb WHERE album_key = ? AND have IS NOT NULL AND total IS NOT NULL",
                [key],
                |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)),
            )
            .optional()?)
    }

    // ---------------------------------------------------- watch folders --

    pub fn watch_folders(&self) -> Result<Vec<WatchFolder>> {
        let mut st = self.conn.prepare("SELECT id, path, mode, auto_tags, enabled FROM watch_folders ORDER BY path")?;
        let rows = st.query_map([], |r| {
            Ok(WatchFolder { id: r.get(0)?, path: r.get(1)?, mode: r.get(2)?, auto_tags: r.get(3)?, enabled: r.get(4)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Add (or update the mode of) a watch folder; returns its id.
    pub fn watch_folder_set(&self, path: &str, mode: &str, auto_tags: bool) -> Result<i64> {
        if !matches!(mode, "in_place" | "copy" | "move") {
            return Err(crate::Error::Invalid(format!("unknown watch mode {mode:?}")));
        }
        self.conn.execute(
            "INSERT INTO watch_folders (path, mode, auto_tags) VALUES (?1, ?2, ?3)
             ON CONFLICT(path) DO UPDATE SET mode = excluded.mode, auto_tags = excluded.auto_tags",
            params![path, mode, auto_tags],
        )?;
        Ok(self.conn.query_row("SELECT id FROM watch_folders WHERE path = ?", [path], |r| r.get(0))?)
    }

    pub fn watch_folder_remove(&self, path_or_id: &str) -> Result<bool> {
        let n = match path_or_id.parse::<i64>() {
            Ok(id) => self.conn.execute("DELETE FROM watch_folders WHERE id = ?", [id])?,
            Err(_) => self.conn.execute("DELETE FROM watch_folders WHERE path = ?", [path_or_id])?,
        };
        Ok(n > 0)
    }

    // -------------------------------------------------------- import log --

    /// Was this file (same size and mtime) already handled by an import?
    pub fn import_seen(&self, path: &str, size: i64, mtime: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM import_seen WHERE path = ?1 AND size = ?2 AND mtime = ?3", params![path, size, mtime], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn import_mark_seen(&self, path: &str, size: i64, mtime: i64, batch: Option<i64>) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO import_seen (path, size, mtime, batch, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path, size, mtime, batch, now_unix()],
        )?;
        Ok(())
    }

    pub fn import_batch_add(&self, b: &ImportBatch) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO import_batches (created, source, mode, summary, track_ids, journal, review, undone)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                if b.created > 0 { b.created } else { now_unix() },
                b.source,
                b.mode,
                b.summary,
                ids_text(&b.track_ids),
                b.journal,
                b.review,
                b.undone
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn import_batch(&self, id: i64) -> Result<Option<ImportBatch>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, created, source, mode, summary, track_ids, journal, review, undone FROM import_batches WHERE id = ?",
                [id],
                row_batch,
            )
            .optional()?)
    }

    /// Most recent imports first.
    pub fn import_batches(&self, limit: u32) -> Result<Vec<ImportBatch>> {
        let mut st = self.conn.prepare(
            "SELECT id, created, source, mode, summary, track_ids, journal, review, undone
             FROM import_batches ORDER BY id DESC LIMIT ?",
        )?;
        let rows = st.query_map([limit], row_batch)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn import_batch_update(&self, b: &ImportBatch) -> Result<()> {
        self.conn.execute(
            "UPDATE import_batches SET summary = ?2, track_ids = ?3, journal = ?4, review = ?5, undone = ?6 WHERE id = ?1",
            params![b.id, b.summary, ids_text(&b.track_ids), b.journal, b.review, b.undone],
        )?;
        Ok(())
    }
}

fn row_album_mb(r: &rusqlite::Row<'_>) -> rusqlite::Result<AlbumMb> {
    Ok(AlbumMb {
        album_key: r.get(0)?,
        release_id: r.get(1)?,
        pinned: r.get(2)?,
        dismissed: r.get(3)?,
        have: r.get(4)?,
        total: r.get(5)?,
        status: r.get(6)?,
        report: r.get(7)?,
        checked: r.get(8)?,
    })
}

fn row_batch(r: &rusqlite::Row<'_>) -> rusqlite::Result<ImportBatch> {
    Ok(ImportBatch {
        id: r.get(0)?,
        created: r.get(1)?,
        source: r.get(2)?,
        mode: r.get(3)?,
        summary: r.get(4)?,
        track_ids: parse_ids(&r.get::<_, String>(5)?),
        journal: r.get(6)?,
        review: r.get(7)?,
        undone: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_album_and_watch_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.mb_cache_get("u").unwrap().is_none());
        db.mb_cache_put("u", 200, b"{}").unwrap();
        let c = db.mb_cache_get("u").unwrap().unwrap();
        assert_eq!((c.status, c.body.as_slice()), (200, &b"{}"[..]));
        assert!(c.fetched > 0);
        assert_eq!(db.mb_cache_prune(3600).unwrap(), 0);

        db.album_mb_store("k", Some("rel"), Some((9, 12)), "matched", Some("{}")).unwrap();
        assert_eq!(db.album_completeness("k").unwrap(), Some((9, 12)));
        db.album_mb_dismiss("k", true).unwrap();
        db.album_mb_pin("k", Some("rel2")).unwrap();
        db.album_mb_store("k", Some("rel2"), Some((9, 14)), "matched", None).unwrap();
        let a = db.album_mb("k").unwrap().unwrap();
        assert!(a.pinned && a.dismissed, "store keeps the user's choices");
        assert_eq!((a.release_id.as_deref(), a.have, a.total), (Some("rel2"), Some(9), Some(14)));
        db.album_mb_pin("k", None).unwrap();
        assert!(!db.album_mb("k").unwrap().unwrap().pinned);
        assert_eq!(db.album_mb_all().unwrap().len(), 1);

        let id = db.watch_folder_set(r"C:\Dl\Music", "move", true).unwrap();
        assert_eq!(db.watch_folder_set(r"C:\Dl\Music", "copy", false).unwrap(), id);
        assert!(db.watch_folder_set(r"C:\x", "nope", false).is_err());
        let w = db.watch_folders().unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].mode.as_str(), w[0].auto_tags, w[0].enabled), ("copy", false, true));
        assert!(db.watch_folder_remove(&id.to_string()).unwrap());
        assert!(!db.watch_folder_remove(r"C:\Dl\Music").unwrap());

        assert!(!db.import_seen("f", 1, 2).unwrap());
        db.import_mark_seen("f", 1, 2, None).unwrap();
        assert!(db.import_seen("f", 1, 2).unwrap());
        assert!(!db.import_seen("f", 1, 3).unwrap(), "changed file is new again");
        let b = ImportBatch { source: "s".into(), mode: "copy".into(), summary: "x".into(), track_ids: vec![3, 4], ..Default::default() };
        let bid = db.import_batch_add(&b).unwrap();
        let mut got = db.import_batch(bid).unwrap().unwrap();
        assert_eq!(got.track_ids, vec![3, 4]);
        got.undone = true;
        db.import_batch_update(&got).unwrap();
        assert!(db.import_batches(5).unwrap()[0].undone);
    }
}
