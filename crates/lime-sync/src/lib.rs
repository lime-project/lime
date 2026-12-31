//! Generic folder sync: mirror selected tracks into a destination folder
//! (USB stick, SD card, phone mounted as a drive, …).
//!
//! * Files are laid out with a simple built-in template
//!   `Artist/Album/NN Title.ext` (sanitized for FAT/NTFS).
//! * A manifest (`.lime-sync.json` at the destination root) remembers what
//!   was written, so unchanged files are skipped (size + mtime, or a content
//!   hash), moved files are renamed instead of re-copied, and — optionally —
//!   files for tracks no longer selected are deleted.
//! * The manifest on the destination is only a hint: every path in it is
//!   validated strictly ([`valid_manifest_rel`]) and a file is only deleted
//!   or moved when Lime's local [`Record`] (kept on this computer) agrees
//!   that Lime wrote it and its size is unchanged. Other files the manifest
//!   lists are reported in [`Plan::unverified`] and deleted only with
//!   [`SyncOptions::remove_unverified`] (after showing the user the list).
//! * All file operations go through [`lime_safefs::SafeRoot`]: nothing
//!   outside the destination is touched and junctions / symlinks inside it
//!   are never followed.
//! * Playlists are written as UTF-8 `.m3u8` with relative `/` paths.
//! * Transcoding is pluggable through [`Transcoder`]; [`Passthrough`] copies.

mod naming;
mod record;
mod transcode;

pub use lime_safefs::SafeRoot;
pub use naming::{relative_path, sanitize_component, track_rel_path};
pub use record::Record;
pub use transcode::{Passthrough, TranscodeProfile, Transcoder};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MANIFEST_NAME: &str = ".lime-sync.json";
/// Manifest name written before the app was renamed (aMuse → Lime): read as a
/// fallback so already-synced folders stay managed, removed once
/// [`MANIFEST_NAME`] has been written.
pub const LEGACY_MANIFEST_NAME: &str = ".amuse-sync.json";
const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("not enough space at destination: need {needed} bytes, {available} available")]
    InsufficientSpace { needed: u64, available: u64 },
}

/// A track selected for sync.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncTrack {
    /// Stable library id.
    pub id: u64,
    pub src: PathBuf,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub disc_count: Option<u32>,
    pub compilation: bool,
    pub duration_ms: u32,
}

/// A playlist to write as `.m3u8`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncPlaylist {
    pub name: String,
    pub track_ids: Vec<u64>,
}

/// How to decide that a destination file is up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareMode {
    /// Source size + mtime as recorded in the manifest (fast).
    #[default]
    SizeMtime,
    /// 64-bit FNV-1a hash of the source contents (reads every source).
    Hash,
}

pub struct SyncOptions<'a> {
    pub dest_root: PathBuf,
    /// Delete files (from the manifest) whose tracks are no longer selected.
    pub delete_removed: bool,
    /// Folder holding Lime's local records of what it wrote ([`Record`]);
    /// `None` = no record, so no file can be verified as Lime's.
    pub record_dir: Option<PathBuf>,
    /// Also delete the files in [`Plan::unverified`] (listed in the
    /// manifest, but not confirmed by the local record). Only set this
    /// after the user has seen that list and agreed.
    pub remove_unverified: bool,
    pub compare: CompareMode,
    /// Write `.m3u8` playlists.
    pub write_playlists: bool,
    /// Folder for playlists, relative to `dest_root` ("" = root).
    pub playlist_dir: String,
    pub transcoder: Option<(&'a dyn Transcoder, TranscodeProfile)>,
    /// Test hook / override for the free-space query.
    pub free_space_override: Option<u64>,
    /// Max characters per path component.
    pub max_component_len: usize,
}

impl Default for SyncOptions<'_> {
    fn default() -> Self {
        SyncOptions {
            dest_root: PathBuf::new(),
            delete_removed: false,
            record_dir: None,
            remove_unverified: false,
            compare: CompareMode::SizeMtime,
            write_playlists: true,
            playlist_dir: String::new(),
            transcoder: None,
            free_space_override: None,
            max_component_len: 100,
        }
    }
}

/// Manifest entry for one destination file (key = relative path with `/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub track_id: u64,
    pub src_size: u64,
    pub src_mtime: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_hash: Option<String>,
    pub dst_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Manifest {
    pub version: u32,
    pub files: BTreeMap<String, ManifestEntry>,
    /// Playlist files written by us (relative paths).
    #[serde(default)]
    pub playlists: BTreeSet<String>,
}

/// Whether a manifest path is one Lime could have written: a valid
/// relative path ([`lime_safefs::validate_rel`]) whose components are all
/// already sanitized ([`sanitize_component`]).
pub fn valid_manifest_rel(rel: &str) -> bool {
    lime_safefs::validate_rel(rel).is_ok_and(|parts| parts.iter().all(|c| sanitize_component(c, usize::MAX) == *c))
}

fn valid_playlist_rel(rel: &str) -> bool {
    valid_manifest_rel(rel) && rel.to_ascii_lowercase().ends_with(".m3u8")
}

impl Manifest {
    /// The manifest at `root`, with invalid entries dropped (see
    /// [`Manifest::load_checked`]).
    pub fn load(root: &Path) -> Manifest {
        Self::load_checked(root).0
    }

    /// The manifest at `root` and the paths that were rejected as invalid
    /// (absolute, `..`, reserved names, …; logged and ignored). A manifest
    /// that is itself a link is not read.
    pub fn load_checked(root: &Path) -> (Manifest, Vec<String>) {
        let mut m = [MANIFEST_NAME, LEGACY_MANIFEST_NAME]
            .iter()
            .find_map(|n| {
                let p = root.join(n);
                let md = std::fs::symlink_metadata(&p).ok()?;
                if !md.is_file() || lime_safefs::is_reparse(&md) {
                    return None;
                }
                std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            })
            .unwrap_or(Manifest { version: MANIFEST_VERSION, ..Default::default() });
        let mut rejected = Vec::new();
        m.files.retain(|k, _| {
            valid_manifest_rel(k) || {
                rejected.push(k.clone());
                false
            }
        });
        m.playlists.retain(|k| {
            valid_playlist_rel(k) || {
                rejected.push(k.clone());
                false
            }
        });
        for r in &rejected {
            eprintln!("lime-sync: ignoring invalid path in {}: {r:?}", root.join(MANIFEST_NAME).display());
        }
        (m, rejected)
    }

    /// Write the manifest atomically to `root`.
    pub fn save(&self, root: &Path) -> Result<(), Error> {
        let data = serde_json::to_vec_pretty(self)?;
        let sr = SafeRoot::open(root)?;
        sr.write_atomic(&sr.path().join(MANIFEST_NAME), &data)?;
        let legacy = sr.path().join(LEGACY_MANIFEST_NAME);
        if std::fs::symlink_metadata(&legacy).is_ok() {
            let _ = sr.remove_file(&legacy);
        }
        Ok(())
    }
}

/// One planned action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Copy (or transcode) a source to `dst` (relative path).
    Copy { track_id: u64, dst: String, overwrite: bool },
    /// Rename an existing destination file (track moved in the template).
    Move { track_id: u64, from: String, to: String },
    /// Delete a file we wrote earlier.
    Delete { path: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub ops: Vec<Op>,
    pub unchanged: usize,
    /// Relative destination path per track id.
    pub dest_of: BTreeMap<u64, String>,
    /// Sources that could not be read (id, error).
    pub missing: Vec<(u64, String)>,
    pub bytes_to_copy: u64,
    pub bytes_freed: u64,
    /// Files the manifest says should go but that Lime's local record does
    /// not confirm it wrote (relative paths): deleted only with
    /// [`SyncOptions::remove_unverified`].
    pub unverified: Vec<String>,
    /// Manifest entries ignored as invalid paths.
    pub rejected: Vec<String>,
}

impl Plan {
    pub fn copies(&self) -> usize {
        self.ops.iter().filter(|o| matches!(o, Op::Copy { .. })).count()
    }
    pub fn deletes(&self) -> usize {
        self.ops.iter().filter(|o| matches!(o, Op::Delete { .. })).count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Planning,
    Deleting,
    Copying,
    Playlists,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub copied: usize,
    pub moved: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub playlists_written: usize,
    pub bytes_copied: u64,
    pub cancelled: bool,
    pub warnings: Vec<String>,
}

fn mtime_unix(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 64-bit FNV-1a of a file's contents, as 16 hex digits.
pub fn hash_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h: u64 = 0xcbf29ce484222325;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for b in &buf[..n] {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    Ok(format!("{h:016x}"))
}

/// Metadata of the plain file at `rel` (never through a link).
pub fn rel_metadata(sr: Option<&SafeRoot>, rel: &str) -> Option<std::fs::Metadata> {
    let p = sr?.join_rel(rel).ok()?;
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_file())
}

/// Lime wrote `rel` (local record) and it still has the size it wrote (or
/// is gone).
pub fn owned_by_lime(record: &Record, sr: Option<&SafeRoot>, rel: &str) -> bool {
    let Some(size) = record.file_size(rel) else { return false };
    match sr.and_then(|s| s.join_rel(rel).ok()) {
        None => false,
        Some(p) => match std::fs::symlink_metadata(p) {
            Ok(m) => m.is_file() && m.len() == size,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        },
    }
}

/// Create the folders of `rel_file` below the root, recording the ones
/// Lime creates.
pub fn make_dirs(sr: &SafeRoot, record: &mut Record, rel_file: &str) -> std::io::Result<()> {
    let Some((dir, _)) = rel_file.rsplit_once('/') else { return Ok(()) };
    let created = sr.create_dir_all(&sr.join_rel(dir)?)?;
    let parts: Vec<&str> = dir.split('/').collect();
    for i in parts.len().saturating_sub(created.len())..parts.len() {
        record.add_dir(&parts[..=i].join("/"));
    }
    Ok(())
}

/// Remove now-empty folders above `rel` that Lime created, up to the root.
pub fn prune_empty_dirs(sr: &SafeRoot, record: &mut Record, rel: &str) {
    let mut cur = rel;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if !record.has_dir(parent) {
            break;
        }
        let Ok(p) = sr.join_rel(parent) else { break };
        if sr.remove_empty_dir(&p).is_err() {
            break;
        }
        record.forget_dir(parent);
        cur = parent;
    }
}

fn profile_name(opts: &SyncOptions) -> Option<String> {
    opts.transcoder.as_ref().map(|(_, p)| p.name.clone())
}

/// Output extension for a source under the options' transcoder.
fn out_ext(src: &Path, opts: &SyncOptions) -> String {
    if let Some((t, p)) = &opts.transcoder {
        if let Some(e) = t.output_extension(src, p) {
            return e;
        }
    }
    src.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Compute what has to happen. Reads the manifest and stats sources; makes
/// no changes.
pub fn plan(tracks: &[SyncTrack], opts: &SyncOptions) -> Plan {
    let root = &opts.dest_root;
    let sr = SafeRoot::open(root).ok();
    let sr = sr.as_ref();
    let (manifest, rejected) = Manifest::load_checked(root);
    let record = Record::load(opts.record_dir.as_deref(), root);
    let profile = profile_name(opts);
    let mut plan = Plan { rejected, ..Default::default() };
    let mut used: HashMap<String, u64> = HashMap::new(); // lowercase rel → track id
    // Previous location of each track id.
    let mut old_by_track: HashMap<u64, Vec<&String>> = HashMap::new();
    for (k, e) in &manifest.files {
        old_by_track.entry(e.track_id).or_default().push(k);
    }
    let mut keep: BTreeSet<String> = BTreeSet::new();

    for t in tracks {
        if plan.dest_of.contains_key(&t.id) {
            continue;
        }
        let md = match std::fs::metadata(&t.src) {
            Ok(m) => m,
            Err(e) => {
                plan.missing.push((t.id, e.to_string()));
                continue;
            }
        };
        let (size, mtime) = (md.len(), mtime_unix(&md));
        // Destination path, de-duplicated case-insensitively.
        let base = track_rel_path(t, &out_ext(&t.src, opts), opts.max_component_len);
        let mut rel = base.clone();
        let mut n = 2;
        while used.get(&rel.to_lowercase()).is_some_and(|id| *id != t.id) {
            rel = naming::with_suffix(&base, n);
            n += 1;
        }
        used.insert(rel.to_lowercase(), t.id);
        plan.dest_of.insert(t.id, rel.clone());
        keep.insert(rel.clone());

        let src_hash = || if opts.compare == CompareMode::Hash { hash_file(&t.src).ok() } else { None };
        let same_source = |e: &ManifestEntry, h: &Option<String>| {
            e.track_id == t.id
                && e.profile == profile
                && match opts.compare {
                    CompareMode::SizeMtime => e.src_size == size && e.src_mtime == mtime,
                    CompareMode::Hash => e.src_hash.is_some() && e.src_hash == *h,
                }
        };
        let dst_ok = |r: &str, e: &ManifestEntry| rel_metadata(sr, r).is_some_and(|m| m.len() == e.dst_size);
        let h = src_hash();
        if let Some(e) = manifest.files.get(&rel) {
            if same_source(e, &h) && dst_ok(&rel, e) {
                plan.unchanged += 1;
                continue;
            }
        } else if opts.transcoder.is_none() && opts.compare == CompareMode::SizeMtime {
            // Not ours yet but already there with the same size: adopt it.
            if rel_metadata(sr, &rel).is_some_and(|m| m.len() == size) {
                plan.unchanged += 1;
                continue;
            }
        }
        // Moved within the template (retag) with unchanged source → rename
        // (only files Lime's record confirms it wrote).
        let moved_from = old_by_track.get(&t.id).into_iter().flatten().find(|old| {
            **old != &rel
                && !keep.contains(old.as_str())
                && same_source(&manifest.files[old.as_str()], &h)
                && dst_ok(old, &manifest.files[old.as_str()])
                && owned_by_lime(&record, sr, old)
        });
        if let Some(from) = moved_from {
            keep.insert((*from).clone());
            plan.ops.push(Op::Move { track_id: t.id, from: (*from).clone(), to: rel });
            continue;
        }
        let existing = rel_metadata(sr, &rel);
        if let Some(m) = &existing {
            plan.bytes_freed += m.len();
        }
        plan.bytes_to_copy += size;
        plan.ops.push(Op::Copy { track_id: t.id, dst: rel, overwrite: existing.is_some() });
    }

    // Files we wrote earlier that nothing maps to any more. Superseded files
    // of still-selected tracks (renamed + changed) always go; files of
    // deselected tracks only with `delete_removed`.
    for (k, e) in &manifest.files {
        let superseded = plan.dest_of.contains_key(&e.track_id);
        if keep.contains(k) || !(superseded || opts.delete_removed) {
            continue;
        }
        if plan.ops.iter().any(|o| matches!(o, Op::Move { from, .. } if from == k)) {
            continue;
        }
        if !owned_by_lime(&record, sr, k) {
            plan.unverified.push(k.clone());
            continue;
        }
        if rel_metadata(sr, k).is_some() {
            plan.bytes_freed += e.dst_size;
        }
        plan.ops.push(Op::Delete { path: k.clone() });
    }
    plan
}

/// `(available, total)` bytes on the volume holding `path` (or its nearest
/// existing ancestor).
#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut p = path;
    while !p.exists() {
        p = p.parent()?;
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: valid NUL-terminated wide string and out-pointers to u64s.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((avail, total))
}

#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let mut p = path;
    while !p.exists() {
        p = p.parent()?;
    }
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid NUL-terminated path and a zeroed out-struct.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frag = st.f_frsize as u64;
    Some((st.f_bavail as u64 * frag, st.f_blocks as u64 * frag))
}

#[cfg(not(any(windows, unix)))]
pub fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}


/// Plan and run a sync.
pub fn sync(
    tracks: &[SyncTrack],
    playlists: &[SyncPlaylist],
    opts: &SyncOptions,
    progress: &mut dyn FnMut(&Progress),
    cancel: Option<&AtomicBool>,
) -> Result<Report, Error> {
    progress(&Progress { phase: Phase::Planning, files_done: 0, files_total: 0, bytes_done: 0, bytes_total: 0, current: None });
    let p = plan(tracks, opts);
    execute(tracks, playlists, &p, opts, progress, cancel)
}

/// Run a previously computed plan.
pub fn execute(
    tracks: &[SyncTrack],
    playlists: &[SyncPlaylist],
    plan: &Plan,
    opts: &SyncOptions,
    progress: &mut dyn FnMut(&Progress),
    cancel: Option<&AtomicBool>,
) -> Result<Report, Error> {
    let root = &opts.dest_root;
    std::fs::create_dir_all(root)?;
    let sr = SafeRoot::open(root)?;
    let free = opts.free_space_override.or_else(|| disk_space(root).map(|s| s.0));
    if let Some(free) = free {
        let need = plan.bytes_to_copy.saturating_sub(plan.bytes_freed);
        if need > free {
            return Err(Error::InsufficientSpace { needed: need, available: free });
        }
    }
    let mut manifest = Manifest::load(root);
    manifest.version = MANIFEST_VERSION;
    let mut record = Record::load(opts.record_dir.as_deref(), root);
    let profile = profile_name(opts);
    let by_id: HashMap<u64, &SyncTrack> = tracks.iter().map(|t| (t.id, t)).collect();
    let mut report = Report { unchanged: plan.unchanged, ..Default::default() };
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    // Deletes first (frees space): files the record confirms, plus the
    // unverified ones only when the user agreed to them.
    let mut deletes: Vec<(&String, bool)> =
        plan.ops.iter().filter_map(|o| if let Op::Delete { path } = o { Some((path, true)) } else { None }).collect();
    if opts.remove_unverified {
        deletes.extend(plan.unverified.iter().map(|p| (p, false)));
    }
    for (i, (rel, verified)) in deletes.iter().enumerate() {
        progress(&Progress { phase: Phase::Deleting, files_done: i, files_total: deletes.len(), bytes_done: 0, bytes_total: 0, current: Some((*rel).clone()) });
        // Re-check right before deleting: still listed, still ours.
        if !manifest.files.contains_key(*rel) {
            continue;
        }
        if *verified && !owned_by_lime(&record, Some(&sr), rel) {
            report.warnings.push(format!("not deleted (changed since Lime wrote it): {rel}"));
            continue;
        }
        let p = match sr.join_rel(rel) {
            Ok(p) => p,
            Err(e) => {
                report.warnings.push(format!("not deleted: {e}"));
                continue;
            }
        };
        match sr.remove_file(&p) {
            Ok(()) => report.deleted += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                report.warnings.push(format!("delete {rel}: {e}"));
                continue;
            }
        }
        manifest.files.remove(*rel);
        record.forget_file(rel);
        prune_empty_dirs(&sr, &mut record, rel);
    }

    // Moves.
    for op in &plan.ops {
        if let Op::Move { from, to, .. } = op {
            if !manifest.files.contains_key(from) || !owned_by_lime(&record, Some(&sr), from) {
                report.warnings.push(format!("not moved (not confirmed as written by Lime): {from}"));
                continue;
            }
            let r = (|| {
                let a = sr.join_rel(from)?;
                let b = sr.join_rel(to)?;
                make_dirs(&sr, &mut record, to)?;
                sr.rename(&a, &b, false)
            })();
            match r {
                Ok(()) => {
                    if let Some(e) = manifest.files.remove(from) {
                        manifest.files.insert(to.clone(), e);
                    }
                    let size = record.file_size(from).unwrap_or(0);
                    record.forget_file(from);
                    record.add_file(to, size);
                    report.moved += 1;
                    prune_empty_dirs(&sr, &mut record, from);
                }
                Err(e) => report.warnings.push(format!("move {from} -> {to}: {e}")),
            }
        }
    }

    // Copies.
    let copies: Vec<(u64, &String)> =
        plan.ops.iter().filter_map(|o| if let Op::Copy { track_id, dst, .. } = o { Some((*track_id, dst)) } else { None }).collect();
    let mut bytes_done = 0u64;
    for (i, (id, rel)) in copies.iter().enumerate() {
        if cancelled() {
            report.cancelled = true;
            break;
        }
        let Some(t) = by_id.get(id) else { continue };
        progress(&Progress {
            phase: Phase::Copying,
            files_done: i,
            files_total: copies.len(),
            bytes_done,
            bytes_total: plan.bytes_to_copy,
            current: Some((*rel).clone()),
        });
        let dst = match sr.join_rel(rel).and_then(|d| make_dirs(&sr, &mut record, rel).map(|_| d)) {
            Ok(d) => d,
            Err(e) => {
                report.warnings.push(format!("copy {} -> {rel}: {e}", t.src.display()));
                continue;
            }
        };
        let md = match std::fs::metadata(&t.src) {
            Ok(m) => m,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", t.src.display()));
                continue;
            }
        };
        let transcode = opts.transcoder.as_ref().filter(|(tc, p)| tc.output_extension(&t.src, p).is_some());
        let result = match transcode {
            Some((tc, p)) => {
                let tmp = sr.temp_path(&dst, "lime-part");
                let r = sr.check(&tmp).and_then(|tmp| tc.transcode(&t.src, &tmp, p)).and_then(|_| sr.rename(&tmp, &dst, true));
                if r.is_err() {
                    let _ = sr.remove_file(&tmp);
                }
                r.map(|_| true)
            }
            None => {
                let mut cb = |n: u64| {
                    bytes_done += n;
                };
                sr.copy_into(&t.src, &dst, &mut cb, cancel)
            }
        };
        match result {
            Ok(true) => {
                let dst_size = std::fs::symlink_metadata(&dst).map(|m| m.len()).unwrap_or(0);
                report.copied += 1;
                report.bytes_copied += dst_size;
                record.add_file(rel, dst_size);
                manifest.files.insert(
                    (*rel).clone(),
                    ManifestEntry {
                        track_id: *id,
                        src_size: md.len(),
                        src_mtime: mtime_unix(&md),
                        src_hash: if opts.compare == CompareMode::Hash { hash_file(&t.src).ok() } else { None },
                        dst_size,
                        profile: profile.clone(),
                    },
                );
            }
            Ok(false) => {
                report.cancelled = true;
                break;
            }
            Err(e) => report.warnings.push(format!("copy {} -> {rel}: {e}", t.src.display())),
        }
    }

    // Record unchanged files that were adopted / verified (in the manifest
    // only: Lime did not write them, so the local record does not list them).
    for t in tracks {
        if let Some(rel) = plan.dest_of.get(&t.id) {
            if !manifest.files.contains_key(rel) && !copies.iter().any(|(_, r)| *r == rel) {
                if let (Ok(md), Some(dm)) = (std::fs::metadata(&t.src), rel_metadata(Some(&sr), rel)) {
                    manifest.files.insert(
                        rel.clone(),
                        ManifestEntry {
                            track_id: t.id,
                            src_size: md.len(),
                            src_mtime: mtime_unix(&md),
                            src_hash: if opts.compare == CompareMode::Hash { hash_file(&t.src).ok() } else { None },
                            dst_size: dm.len(),
                            profile: profile.clone(),
                        },
                    );
                }
            }
        }
    }

    // Playlists (only reference files that exist).
    if opts.write_playlists && !report.cancelled {
        progress(&Progress { phase: Phase::Playlists, files_done: 0, files_total: playlists.len(), bytes_done, bytes_total: plan.bytes_to_copy, current: None });
        let pl_dir = opts.playlist_dir.trim_matches('/').to_string();
        let mut written = BTreeSet::new();
        for pl in playlists {
            let mut name = sanitize_component(&pl.name, opts.max_component_len.saturating_sub(6).max(1));
            let mut n = 2;
            while written.contains(&rel_join(&pl_dir, &format!("{name}.m3u8")).to_lowercase()) {
                name = format!("{} ({n})", sanitize_component(&pl.name, opts.max_component_len.saturating_sub(10).max(1)));
                n += 1;
            }
            let rel = rel_join(&pl_dir, &format!("{name}.m3u8"));
            let mut text = String::from("#EXTM3U\n");
            for id in &pl.track_ids {
                let (Some(t), Some(dst)) = (by_id.get(id), plan.dest_of.get(id)) else { continue };
                if !manifest.files.contains_key(dst) {
                    continue;
                }
                let artist = t.artist.as_deref().or(t.album_artist.as_deref()).unwrap_or("");
                let title = t.title.clone().unwrap_or_else(|| {
                    t.src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                });
                let label = if artist.is_empty() { title } else { format!("{artist} - {title}") };
                text.push_str(&format!("#EXTINF:{},{}\n", t.duration_ms.div_ceil(1000), label.replace(['\r', '\n'], " ")));
                text.push_str(&relative_path(&pl_dir, dst));
                text.push('\n');
            }
            let path = match sr.join_rel(&rel) {
                Ok(p) => p,
                Err(e) => {
                    report.warnings.push(format!("playlist {}: {e}", pl.name));
                    continue;
                }
            };
            make_dirs(&sr, &mut record, &rel)?;
            sr.write_atomic(&path, text.as_bytes())?;
            written.insert(rel.to_lowercase());
            record.add_playlist(&rel);
            manifest.playlists.insert(rel);
            report.playlists_written += 1;
        }
        // Remove playlists we wrote before that are gone now (only ones the
        // local record confirms).
        let stale: Vec<String> =
            manifest.playlists.iter().filter(|p| !written.contains(&p.to_lowercase())).cloned().collect();
        for p in stale {
            if record.has_playlist(&p) {
                if let Ok(path) = sr.join_rel(&p) {
                    match sr.remove_file(&path) {
                        Ok(()) => prune_empty_dirs(&sr, &mut record, &p),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => report.warnings.push(format!("delete playlist {p}: {e}")),
                    }
                }
                record.forget_playlist(&p);
            }
            manifest.playlists.remove(&p);
        }
    }

    manifest.save(root)?;
    if let Err(e) = record.save() {
        report.warnings.push(format!("could not save Lime's sync record: {e}"));
    }
    progress(&Progress { phase: Phase::Done, files_done: copies.len(), files_total: copies.len(), bytes_done, bytes_total: plan.bytes_to_copy, current: None });
    Ok(report)
}

fn rel_join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}
