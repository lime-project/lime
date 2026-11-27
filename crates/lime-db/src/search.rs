//! Library search index (schema v5).
//!
//! `tracks.search_text` holds [`lime_search::index_text`] of the searchable
//! tag fields (every word folded, joined and split: "A$AP Rocky" → "asap
//! rocky", "AC/DC" → "acdc ac dc"). The contentless FTS5 table `tracks_fts`
//! indexes it; persistent triggers (plain SQL) keep it in sync with the
//! column. Bulk writes (`upsert_files`) compute the column in Rust; any
//! other write that changes the tag fields without it is caught by
//! per-connection TEMP triggers calling the Rust normalizer, so an older Lime build writing the same
//! file never meets an unknown SQL function: its new rows are left with a
//! NULL `search_text` and filled in by [`backfill`] on the next start.

use crate::Result;
use rusqlite::{functions::FunctionFlags, Connection};

/// SQL function computing the search text from the six tag fields.
pub(crate) const SEARCH_TEXT_FN: &str = "lime_search_text";

/// Meta key holding the [`lime_search::VERSION`] the stored text was built with.
const META_KEY: &str = "search_norm";

/// Rows filled per transaction by [`backfill`] (keeps it resumable).
const CHUNK: usize = 5_000;

pub(crate) const SCHEMA_V5: &str = r#"
DROP TRIGGER IF EXISTS tracks_ai;
DROP TRIGGER IF EXISTS tracks_ad;
DROP TRIGGER IF EXISTS tracks_au;
DROP TABLE IF EXISTS tracks_fts;
ALTER TABLE tracks ADD COLUMN search_text TEXT;
CREATE INDEX ix_search_pending ON tracks(id) WHERE search_text IS NULL;
CREATE VIRTUAL TABLE tracks_fts USING fts5(
    body, content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER tracks_fts_ai AFTER INSERT ON tracks WHEN new.search_text IS NOT NULL BEGIN
    INSERT INTO tracks_fts(rowid, body) VALUES (new.id, new.search_text);
END;
CREATE TRIGGER tracks_fts_ad AFTER DELETE ON tracks BEGIN
    DELETE FROM tracks_fts WHERE rowid = old.id;
END;
CREATE TRIGGER tracks_fts_au AFTER UPDATE OF search_text ON tracks BEGIN
    DELETE FROM tracks_fts WHERE rowid = old.id;
    INSERT INTO tracks_fts(rowid, body) SELECT new.id, new.search_text WHERE new.search_text IS NOT NULL;
END;
"#;

const TEMP_TRIGGERS: &str = r#"
CREATE TEMP TRIGGER IF NOT EXISTS lime_search_ai AFTER INSERT ON main.tracks
WHEN new.search_text IS NULL
BEGIN
    UPDATE tracks SET search_text = lime_search_text(new.title, new.artist, new.album_artist,
        new.album, new.composer, new.genre) WHERE id = new.id;
END;
CREATE TEMP TRIGGER IF NOT EXISTS lime_search_au
AFTER UPDATE OF title, artist, album_artist, album, composer, genre ON main.tracks
WHEN new.search_text IS NULL OR (new.search_text IS old.search_text AND (
    new.title IS NOT old.title OR new.artist IS NOT old.artist
    OR new.album_artist IS NOT old.album_artist OR new.album IS NOT old.album
    OR new.composer IS NOT old.composer OR new.genre IS NOT old.genre))
BEGIN
    UPDATE tracks SET search_text = lime_search_text(new.title, new.artist, new.album_artist,
        new.album, new.composer, new.genre) WHERE id = new.id;
END;
"#;

/// Register the search SQL function (before any migration uses it).
pub(crate) fn register(conn: &Connection) -> Result<()> {
    conn.create_scalar_function(
        SEARCH_TEXT_FN,
        6,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let mut fields = Vec::with_capacity(6);
            for i in 0..6 {
                fields.push(ctx.get::<Option<String>>(i)?.unwrap_or_default());
            }
            Ok(lime_search::index_text(fields.iter().map(String::as_str)))
        },
    )?;
    Ok(())
}

/// Per-connection setup after migrations: TEMP triggers, a normalizer
/// version change, and filling rows that lack search text.
pub(crate) fn prepare(conn: &Connection) -> Result<()> {
    conn.execute_batch(TEMP_TRIGGERS)?;
    let stored: Option<i64> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [META_KEY], |r| r.get(0))
        .ok();
    if stored != Some(lime_search::VERSION) {
        // One transaction: either all rows are marked for a rebuild along
        // with the new version, or nothing changes. The rebuild itself is
        // resumable (marked rows stay NULL until filled).
        let tx = conn.unchecked_transaction()?;
        if stored.is_some() {
            tx.execute("UPDATE tracks SET search_text = NULL", [])?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            rusqlite::params![META_KEY, lime_search::VERSION],
        )?;
        tx.commit()?;
    }
    backfill(conn)?;
    Ok(())
}

/// Compute `search_text` for rows that lack it, [`CHUNK`] rows per
/// transaction. Returns the number of rows filled.
pub(crate) fn backfill(conn: &Connection) -> Result<usize> {
    let mut total = 0;
    let mut st = conn.prepare(
        "UPDATE tracks SET search_text = lime_search_text(title, artist, album_artist, album, composer, genre)
         WHERE id IN (SELECT id FROM tracks WHERE search_text IS NULL LIMIT ?1)",
    )?;
    loop {
        let n = st.execute([CHUNK as i64])?;
        total += n;
        if n < CHUNK {
            return Ok(total);
        }
    }
}

impl crate::Db {
    /// Distinct artist / album artist names that spell a word with a
    /// symbol letter ("A$AP Rocky", "P!nk", "Ke$ha"), for
    /// [`lime_search::symbol_variant`].
    pub fn symbol_names(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT artist FROM tracks WHERE artist GLOB '*[$@!]*'
             UNION SELECT album_artist FROM tracks WHERE album_artist GLOB '*[$@!]*'",
        )?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
