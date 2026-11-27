//! Tag editing that keeps the library in step: write the file, then
//! re-read it into its library row (size/mtime included, so the next scan
//! does not re-read it again) and refresh its artwork link.

use crate::Result;
use lime_db::Db;
use std::path::Path;

/// Outcome of [`write_and_refresh`].
#[derive(Debug, Clone, Default)]
pub struct TagWriteOutcome {
    /// Library id of the file, if it is in the library.
    pub track: Option<i64>,
}

/// Write `edit` to `path`. If the file is in the library, refresh its row
/// (and apply an edited rating to the library rating too).
pub fn write_and_refresh(db: &mut Db, path: &Path, edit: &lime_tags::TagEdit) -> Result<TagWriteOutcome> {
    lime_tags::write(path, edit)?;
    let key = path.to_string_lossy().into_owned();
    let Some(id) = db.id_for_path(&key)? else {
        return Ok(TagWriteOutcome { track: None });
    };
    let opts = lime_scan::ScanOptions { artwork: true, import_rating: false };
    lime_scan::refresh_files(db, &[path.to_path_buf()], &opts)?;
    if let Some(r) = edit.rating {
        db.set_rating(id, r.unwrap_or(0))?;
    }
    Ok(TagWriteOutcome { track: Some(id) })
}
