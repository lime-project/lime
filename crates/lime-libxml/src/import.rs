//! Import planning: resolves track files, orders/filters playlists, decodes smart rules and
//! produces an [`ImportReport`]. The caller (Lime DB layer) maps the plan into its tables.

use crate::model::{Library, Playlist, PlaylistItem, Track};
use crate::remap::{FileMatcher, MatchOutcome, PathRemapper};
use crate::smart::{decode_smart, SmartPlaylist};
use crate::value::PersistentId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Import options.
pub struct ImportOptions<'a> {
    /// Remap paths under the library's old Music Folder to this root.
    pub new_music_folder: Option<String>,
    /// Additional explicit prefix remaps (tried after the Music Folder remap).
    pub extra_remaps: Vec<PathRemapper>,
    /// Candidate files to match moved tracks by (size, duration, name).
    pub matcher: Option<&'a FileMatcher>,
    /// Include Master / distinguished / hidden built-in lists.
    pub include_builtin: bool,
    /// Existence check; defaults to the filesystem.
    pub exists: Box<dyn Fn(&str) -> bool + 'a>,
}

impl Default for ImportOptions<'_> {
    fn default() -> Self {
        ImportOptions {
            new_music_folder: None,
            extra_remaps: Vec::new(),
            matcher: None,
            include_builtin: false,
            exists: Box::new(|p| std::path::Path::new(p).exists()),
        }
    }
}

/// How a track's file was located.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Original location exists.
    Original,
    /// Found under the remapped Music Folder / prefix.
    Remapped,
    /// Found by (size, duration, name) matching.
    Matched,
    /// Local file track whose file could not be found (imported as missing).
    Missing,
    /// Stream / remote track (no local file).
    NotAFile,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedTrack {
    /// Index into `Library::tracks`.
    pub index: usize,
    pub track_id: u32,
    /// Resolved local path (or original decoded path when `Missing`).
    pub path: Option<String>,
    pub resolution: Resolution,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlannedKind {
    Folder,
    Static,
    /// Decoded smart playlist; `items` still holds the file's snapshot.
    Smart { smart: SmartPlaylist },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedPlaylist {
    /// Index into `Library::playlists`.
    pub index: usize,
    pub name: String,
    pub persistent_id: Option<PersistentId>,
    /// Parent folder (guaranteed to appear earlier in `ImportPlan::playlists`), else `None`.
    pub parent: Option<PersistentId>,
    pub kind: PlannedKind,
    /// Track ids (`Track ID`) in playlist order, only those present in the library.
    pub track_ids: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedTrack {
    pub track_id: u32,
    pub name: Option<String>,
    pub location: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedPlaylist {
    pub name: String,
    pub reason: String,
}

/// Summary of an import.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportReport {
    pub tracks_total: usize,
    pub tracks_found: usize,
    pub tracks_remapped: usize,
    pub tracks_matched: usize,
    pub tracks_missing: usize,
    pub tracks_not_file: usize,
    pub playlists_total: usize,
    pub playlists_imported: usize,
    pub folders: usize,
    pub smart_playlists: usize,
    /// Smart playlists whose blobs failed to decode and fell back to static item lists.
    pub smart_fallback_static: usize,
    /// Smart playlists containing rules kept raw (unsupported fields/operators).
    pub smart_with_unsupported: usize,
    pub playlist_items_dangling: usize,
    pub unmatched: Vec<UnmatchedTrack>,
    pub skipped_playlists: Vec<SkippedPlaylist>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportPlan {
    pub tracks: Vec<PlannedTrack>,
    /// Folders/parents before children; otherwise file order.
    pub playlists: Vec<PlannedPlaylist>,
    pub report: ImportReport,
}

/// Builds an import plan for `lib`. `parse_warnings` (from the reader) are copied into the report.
pub fn plan_import(lib: &Library, opts: &ImportOptions<'_>, parse_warnings: &[String]) -> ImportPlan {
    let mut report = ImportReport { warnings: parse_warnings.to_vec(), ..Default::default() };

    // ---- tracks ----
    let mut remappers: Vec<PathRemapper> = Vec::new();
    if let (Some(new_root), Some(mf)) = (&opts.new_music_folder, &lib.header.music_folder) {
        match PathRemapper::from_music_folder(mf, new_root) {
            Some(r) => remappers.push(r),
            None => report.warnings.push(format!("Music Folder {mf:?} is not a file URL; no remap")),
        }
    }
    remappers.extend(opts.extra_remaps.iter().cloned());

    let mut tracks = Vec::with_capacity(lib.tracks.len());
    let mut seen_ids = HashSet::with_capacity(lib.tracks.len());
    for (index, t) in lib.tracks.iter().enumerate() {
        report.tracks_total += 1;
        if !seen_ids.insert(t.track_id) {
            report.warnings.push(format!("duplicate Track ID {}", t.track_id));
        }
        let (path, resolution, reason) = resolve_track(t, &remappers, opts);
        match resolution {
            Resolution::Original => report.tracks_found += 1,
            Resolution::Remapped => report.tracks_remapped += 1,
            Resolution::Matched => report.tracks_matched += 1,
            Resolution::NotAFile => report.tracks_not_file += 1,
            Resolution::Missing => {
                report.tracks_missing += 1;
                report.unmatched.push(UnmatchedTrack {
                    track_id: t.track_id,
                    name: t.name.clone(),
                    location: t.location.clone(),
                    reason: reason.unwrap_or_else(|| "file not found".into()),
                });
            }
        }
        tracks.push(PlannedTrack { index, track_id: t.track_id, path, resolution });
    }

    // ---- playlists ----
    let pid_to_track: HashMap<PersistentId, u32> =
        lib.tracks.iter().filter_map(|t| t.persistent_id.map(|p| (p, t.track_id))).collect();

    let mut candidates: Vec<(usize, &Playlist)> = Vec::new();
    for (i, p) in lib.playlists.iter().enumerate() {
        report.playlists_total += 1;
        let name = p.name.clone().unwrap_or_default();
        if !opts.include_builtin {
            if let Some(reason) = p.builtin_reason() {
                report.skipped_playlists.push(SkippedPlaylist { name, reason });
                continue;
            }
        }
        candidates.push((i, p));
    }

    let kept_pids: HashSet<PersistentId> = candidates.iter().filter_map(|(_, p)| p.persistent_id).collect();
    let folder_pids: HashSet<PersistentId> =
        candidates.iter().filter(|(_, p)| p.folder).filter_map(|(_, p)| p.persistent_id).collect();

    let mut planned: Vec<PlannedPlaylist> = Vec::with_capacity(candidates.len());
    for (index, p) in &candidates {
        let name = p.name.clone().unwrap_or_default();
        let parent = match p.parent_persistent_id {
            Some(pp) if folder_pids.contains(&pp) => Some(pp),
            Some(pp) => {
                let why = if kept_pids.contains(&pp) { "is not a folder" } else { "was not imported" };
                report.warnings.push(format!("playlist {name:?}: parent {pp} {why}; placed at top level"));
                None
            }
            None => None,
        };
        let kind = if p.folder {
            report.folders += 1;
            PlannedKind::Folder
        } else if p.is_smart() {
            report.smart_playlists += 1;
            match decode_smart(p.smart_info.as_deref(), p.smart_criteria.as_deref()) {
                Ok((smart, w)) => {
                    if smart.has_unsupported() {
                        report.smart_with_unsupported += 1;
                    }
                    for r in smart.referenced_playlists() {
                        if !kept_pids.contains(&r) {
                            report
                                .warnings
                                .push(format!("smart playlist {name:?} references missing playlist {r}"));
                        }
                    }
                    report.warnings.extend(w.into_iter().map(|w| format!("smart playlist {name:?}: {w}")));
                    PlannedKind::Smart { smart }
                }
                Err(e) => {
                    report.smart_fallback_static += 1;
                    report
                        .warnings
                        .push(format!("smart playlist {name:?}: {e}; imported as static list"));
                    PlannedKind::Static
                }
            }
        } else {
            PlannedKind::Static
        };
        let mut track_ids = Vec::with_capacity(p.items.len());
        for item in &p.items {
            let id = match item {
                PlaylistItem::TrackId(id) if seen_ids.contains(id) => Some(*id),
                PlaylistItem::PersistentId(pid) => pid_to_track.get(pid).copied(),
                _ => None,
            };
            match id {
                Some(id) => track_ids.push(id),
                None => report.playlist_items_dangling += 1,
            }
        }
        planned.push(PlannedPlaylist {
            index: *index,
            name,
            persistent_id: p.persistent_id,
            parent,
            kind,
            track_ids,
        });
    }
    report.playlists_imported = planned.len();
    if report.playlist_items_dangling > 0 {
        report
            .warnings
            .push(format!("{} playlist items reference unknown tracks", report.playlist_items_dangling));
    }

    ImportPlan { tracks, playlists: order_parents_first(planned, &mut report.warnings), report }
}

fn resolve_track(
    t: &Track,
    remappers: &[PathRemapper],
    opts: &ImportOptions<'_>,
) -> (Option<String>, Resolution, Option<String>) {
    if !t.is_file() {
        return (None, Resolution::NotAFile, None);
    }
    let orig = t.path();
    if let Some(p) = &orig {
        if (opts.exists)(p) {
            return (orig, Resolution::Original, None);
        }
        for r in remappers {
            if let Some(np) = r.remap(p) {
                if (opts.exists)(&np) {
                    return (Some(np), Resolution::Remapped, None);
                }
            }
        }
    }
    let mut reason = if orig.is_none() { Some("no usable Location".to_string()) } else { None };
    if let Some(m) = opts.matcher {
        match m.find(t) {
            MatchOutcome::Ambiguous(c) => reason = Some(format!("ambiguous match ({} candidates)", c.len())),
            o => {
                if let Some(p) = o.path() {
                    return (Some(p.to_string()), Resolution::Matched, None);
                }
            }
        }
    }
    (orig, Resolution::Missing, reason)
}

/// Stable topological order: every playlist comes after its parent folder.
fn order_parents_first(list: Vec<PlannedPlaylist>, warnings: &mut Vec<String>) -> Vec<PlannedPlaylist> {
    let pos: HashMap<PersistentId, usize> =
        list.iter().enumerate().filter_map(|(i, p)| p.persistent_id.map(|pid| (pid, i))).collect();
    let mut emitted = vec![false; list.len()];
    let mut order = Vec::with_capacity(list.len());
    for start in 0..list.len() {
        // Walk up the ancestor chain, then emit top-down.
        let mut chain = Vec::new();
        let mut cur = Some(start);
        let mut guard = HashSet::new();
        while let Some(i) = cur {
            if emitted[i] || !guard.insert(i) {
                break;
            }
            chain.push(i);
            cur = list[i].parent.and_then(|pp| pos.get(&pp).copied());
        }
        for &i in chain.iter().rev() {
            emitted[i] = true;
            order.push(i);
        }
    }
    let mut slots: Vec<Option<PlannedPlaylist>> = list.into_iter().map(Some).collect();
    let mut out: Vec<PlannedPlaylist> = order.into_iter().filter_map(|i| slots[i].take()).collect();
    // Break parent cycles: a parent must appear earlier.
    let mut seen = HashSet::new();
    for p in &mut out {
        if let Some(pp) = p.parent {
            if !seen.contains(&pp) {
                warnings.push(format!("playlist {:?}: folder cycle; placed at top level", p.name));
                p.parent = None;
            }
        }
        if let Some(pid) = p.persistent_id {
            seen.insert(pid);
        }
    }
    out
}
