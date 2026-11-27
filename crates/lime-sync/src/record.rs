//! Lime's local record of what it wrote to a destination folder.
//!
//! The on-target manifest (`.lime-sync.json`) can be edited by anyone who
//! can write to the destination, so it is only a hint. The authoritative
//! record lives on this computer (`%APPDATA%\Lime\sync-records`, per target
//! id = volume serial number + path on the volume): a file is only deleted
//! or moved when the manifest *and* this record list it and its size still
//! matches what Lime wrote.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    /// [`lime_safefs::target_id`] of the destination.
    pub target: String,
    /// Files Lime wrote: lower-case relative path → size written.
    #[serde(default)]
    pub files: BTreeMap<String, u64>,
    /// Playlists Lime wrote (lower-case relative paths).
    #[serde(default)]
    pub playlists: BTreeSet<String>,
    /// Folders Lime created (lower-case relative paths).
    #[serde(default)]
    pub dirs: BTreeSet<String>,
    #[serde(skip)]
    file: Option<PathBuf>,
    /// Where to bind later when the destination did not exist yet.
    #[serde(skip)]
    pending: Option<(PathBuf, PathBuf)>,
}

fn key(rel: &str) -> String {
    rel.to_lowercase()
}

impl Record {
    /// The record for destination `root` from `dir` (empty — nothing
    /// verified — when `dir` is `None`, the root does not exist or no
    /// record was written yet).
    pub fn load(dir: Option<&Path>, root: &Path) -> Record {
        let Some(dir) = dir else { return Record::default() };
        let Ok(target) = lime_safefs::target_id(root) else {
            return Record { pending: Some((dir.to_path_buf(), root.to_path_buf())), ..Record::default() };
        };
        let file = dir.join(format!("folder-{}.json", lime_safefs::fnv_hex(&target)));
        let mut r = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Record>(&b).ok())
            .filter(|r| r.target == target)
            .unwrap_or_default();
        r.version = VERSION;
        r.target = target;
        r.file = Some(file);
        r
    }

    /// Whether this record can be saved (has a location).
    pub fn is_bound(&self) -> bool {
        self.file.is_some()
    }

    /// Bind a record loaded before its destination existed (call once the
    /// folder has been created). Entries added meanwhile are kept.
    pub fn ensure_bound(&mut self) {
        if self.file.is_some() {
            return;
        }
        let Some((dir, root)) = self.pending.take() else { return };
        let mut r = Record::load(Some(&dir), &root);
        if !r.is_bound() {
            self.pending = Some((dir, root));
            return;
        }
        r.files.append(&mut self.files);
        r.playlists.append(&mut self.playlists);
        r.dirs.append(&mut self.dirs);
        *self = r;
    }

    /// Size Lime wrote for `rel`, if it wrote it.
    pub fn file_size(&self, rel: &str) -> Option<u64> {
        self.files.get(&key(rel)).copied()
    }
    pub fn add_file(&mut self, rel: &str, size: u64) {
        self.files.insert(key(rel), size);
    }
    pub fn forget_file(&mut self, rel: &str) {
        self.files.remove(&key(rel));
    }
    pub fn has_playlist(&self, rel: &str) -> bool {
        self.playlists.contains(&key(rel))
    }
    pub fn add_playlist(&mut self, rel: &str) {
        self.playlists.insert(key(rel));
    }
    pub fn forget_playlist(&mut self, rel: &str) {
        self.playlists.remove(&key(rel));
    }
    pub fn has_dir(&self, rel: &str) -> bool {
        self.dirs.contains(&key(rel))
    }
    pub fn add_dir(&mut self, rel: &str) {
        self.dirs.insert(key(rel));
    }
    pub fn forget_dir(&mut self, rel: &str) {
        self.dirs.remove(&key(rel));
    }

    /// Write the record (no-op when unbound).
    pub fn save(&self) -> std::io::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, file)
    }
}
