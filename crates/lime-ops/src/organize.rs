//! Organize / consolidate the media folder with the database following the
//! files. Planning uses the stored tags (no file reads), so a preview of a
//! large library is quick.

use crate::Result;
use lime_db::{Db, TrackDetail};
use lime_organize::{ExecReport, Item, Journal, Options, Plan, UndoReport};
use lime_tags::TrackMeta;
use std::path::{Path, PathBuf};

/// The tag view lime-organize needs, from a library row.
pub fn meta_of(d: &TrackDetail) -> TrackMeta {
    TrackMeta {
        title: Some(d.title.clone()).filter(|t| !t.is_empty()),
        artist: d.artist.clone(),
        album_artist: d.album_artist.clone(),
        album: d.album.clone(),
        composer: d.composer.clone(),
        genre: d.genre.clone(),
        year: d.year,
        track_no: d.track_no,
        track_total: d.track_total,
        disc_no: d.disc_no,
        disc_total: d.disc_total,
        compilation: d.compilation,
        sort_title: d.sort_title.clone(),
        sort_artist: d.sort_artist.clone(),
        sort_album_artist: d.sort_album_artist.clone(),
        sort_album: d.sort_album.clone(),
        sort_composer: d.sort_composer.clone(),
        duration_ms: d.duration_ms,
        codec: d.codec.clone(),
        grouping: d.grouping.clone(),
        comment: d.comments.clone(),
        bpm: d.bpm,
        ..Default::default()
    }
}

/// Organize items for `ids` (all tracks when empty).
pub fn items(db: &Db, ids: &[i64]) -> Result<Vec<Item>> {
    let all;
    let ids = if ids.is_empty() {
        all = crate::all_track_ids(db)?;
        &all
    } else {
        ids
    };
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        if let Some(d) = db.track(id)? {
            out.push(Item { id, path: PathBuf::from(&d.path), meta: meta_of(&d) });
        }
    }
    Ok(out)
}

/// Preview: what would move where.
pub fn plan(db: &Db, ids: &[i64], opts: &Options) -> Result<Plan> {
    Ok(lime_organize::plan(&items(db, ids)?, opts))
}

/// Default journal location for a run (next to the database or in temp).
pub fn default_journal_path(dir: &Path) -> PathBuf {
    dir.join(format!("organize-{}.json", lime_db::now_unix()))
}

/// Perform `plan`, writing the undo journal to `journal`, and point the
/// library at the new locations (moves and consolidate copies alike).
/// Returns the execution report and how many library rows were updated.
pub fn execute(db: &mut Db, plan: &Plan, journal: Option<&Path>) -> Result<(ExecReport, usize)> {
    let rep = lime_organize::execute(plan, journal);
    let mut updated = 0;
    db.batch(|db| {
        for m in &rep.done {
            db.set_track_path(m.id, &m.to.to_string_lossy())?;
            updated += 1;
        }
        Ok(())
    })?;
    Ok((rep, updated))
}

/// Reverse a journal and point the library back at the old locations.
pub fn undo(db: &mut Db, journal: &Journal) -> Result<(UndoReport, usize)> {
    let rep = lime_organize::undo(journal);
    let mut updated = 0;
    db.batch(|db| {
        for e in &rep.restored {
            if db.path_of(e.id)?.is_some() {
                db.set_track_path(e.id, &e.from.to_string_lossy())?;
                updated += 1;
            }
        }
        Ok(())
    })?;
    Ok((rep, updated))
}
