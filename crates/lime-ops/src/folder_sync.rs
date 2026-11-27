//! Folder sync (USB stick, SD card, phone as a drive) from the library.

use crate::Result;
use lime_db::{Db, TrackDetail};
use lime_sync::{Plan, Progress, Report, SyncOptions, SyncPlaylist, SyncTrack};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub fn sync_track(d: &TrackDetail) -> SyncTrack {
    SyncTrack {
        id: d.id as u64,
        src: PathBuf::from(&d.path),
        title: Some(d.title.clone()).filter(|t| !t.is_empty()),
        artist: d.artist.clone(),
        album_artist: d.album_artist.clone(),
        album: d.album.clone(),
        track_no: d.track_no.map(u32::from),
        disc_no: d.disc_no.map(u32::from),
        disc_count: d.disc_total.map(u32::from),
        compilation: d.compilation,
        duration_ms: d.duration_ms.min(u32::MAX as u64) as u32,
    }
}

/// What to sync: tracks (existing files only) and `.m3u8` playlists.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub tracks: Vec<SyncTrack>,
    pub playlists: Vec<SyncPlaylist>,
    /// Selected tracks skipped because their file is missing.
    pub missing: Vec<i64>,
}

/// Selection for `playlists` (the whole library, without playlists, when empty).
pub fn select(db: &Db, playlists: &[i64]) -> Result<Selection> {
    let mut sel = Selection::default();
    for id in crate::tracks_of_playlists(db, playlists)? {
        let Some(d) = db.track(id)? else { continue };
        if Path::new(&d.path).is_file() {
            sel.tracks.push(sync_track(&d));
        } else {
            sel.missing.push(id);
        }
    }
    let present: std::collections::HashSet<u64> = sel.tracks.iter().map(|t| t.id).collect();
    for &p in playlists {
        let Some(pl) = db.playlist(p)? else { continue };
        let ids = db.playlist_ids(p, None, None, false)?;
        sel.playlists.push(SyncPlaylist {
            name: pl.name,
            track_ids: ids.into_iter().map(|i| i as u64).filter(|i| present.contains(i)).collect(),
        });
    }
    Ok(sel)
}

/// Where Lime keeps its local records of what it wrote to sync targets:
/// `sync-records` next to the library database (normally
/// `%APPDATA%\Lime\sync-records`). `None` for an in-memory database.
pub fn record_dir(db: &Db) -> Option<PathBuf> {
    let p = db.conn().path().filter(|p| !p.is_empty())?;
    Some(Path::new(p).parent()?.join("sync-records"))
}

/// Plan (always) and, unless `dry_run`, execute a folder sync. Files the
/// destination manifest lists but Lime's local record does not confirm
/// are kept ([`sync_folder_with`] can remove them after the user agreed).
pub fn sync_folder(
    db: &Db,
    dest: &Path,
    playlists: &[i64],
    delete_removed: bool,
    dry_run: bool,
    progress: &mut dyn FnMut(&Progress),
    cancel: Option<&AtomicBool>,
) -> Result<(Selection, Plan, Option<Report>)> {
    sync_folder_with(db, dest, playlists, delete_removed, false, dry_run, progress, cancel)
}

/// [`sync_folder`]; with `remove_unverified` also deletes the files in
/// [`Plan::unverified`] (only after showing the user that list).
#[allow(clippy::too_many_arguments)]
pub fn sync_folder_with(
    db: &Db,
    dest: &Path,
    playlists: &[i64],
    delete_removed: bool,
    remove_unverified: bool,
    dry_run: bool,
    progress: &mut dyn FnMut(&Progress),
    cancel: Option<&AtomicBool>,
) -> Result<(Selection, Plan, Option<Report>)> {
    let sel = select(db, playlists)?;
    let opts = SyncOptions {
        dest_root: dest.to_path_buf(),
        delete_removed,
        record_dir: record_dir(db),
        remove_unverified,
        write_playlists: !sel.playlists.is_empty(),
        ..Default::default()
    };
    let plan = lime_sync::plan(&sel.tracks, &opts);
    if dry_run {
        return Ok((sel, plan, None));
    }
    let rep = lime_sync::execute(&sel.tracks, &sel.playlists, &plan, &opts, progress, cancel)?;
    Ok((sel, plan, Some(rep)))
}

// ------------------------------------------------------- planner flow --
//
// The same planner as the iPod sync: as much of the library as fits, at
// the best quality the target format allows ([`SyncSettings::folder_format`]),
// transcoded through the cache. The destination's `.lime-sync.json`
// manifest records each file's tier (`profile = "fit:<tier>"`).

use crate::fit::{self, DeviceLoc, DeviceTrack, ExecCtx, FitPhase, FitPlan, FitProgress, FitReport, Library, Removal, SyncSettings, TargetState, Written};
use lime_encode::EncodeOptions;
use lime_fit::{Action, DeviceProfile, Tier, TrackId};
use lime_sync::{make_dirs, owned_by_lime, prune_empty_dirs, rel_metadata, Manifest, ManifestEntry, Record, SafeRoot};
use std::collections::HashMap;

const PROFILE_PREFIX: &str = "fit:";

/// Settings key of a folder target.
pub fn folder_key(root: &Path) -> String {
    let abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    format!("folder:{}", abs.to_string_lossy().to_lowercase())
}

/// A destination folder read for the planner flow (nothing written yet).
#[derive(Debug, Clone)]
pub struct FolderFit {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub state: TargetState,
    /// Files listed in the manifest whose library track is gone (relative
    /// paths): removed only with [`FolderFit::confirm_removals`].
    pub orphans: Vec<String>,
    /// Lime's local record of what it wrote to this folder.
    pub record: Record,
    /// Also remove the files [`crate::fit::removal_preview`] marks as
    /// needing confirmation (orphans, files the record does not confirm).
    /// Set only after the user has seen that list and agreed.
    pub confirm_removals: bool,
}

/// Read a destination folder for planning: its manifest, which library
/// tracks are there at which tier, and the free space.
pub fn prepare_fit(db: &Db, root: &Path) -> Result<FolderFit> {
    let manifest = Manifest::load(root);
    let record = Record::load(record_dir(db).as_deref(), root);
    let sr = SafeRoot::open(root).ok();
    let mut managed: HashMap<TrackId, DeviceTrack> = HashMap::new();
    let mut orphans = Vec::new();
    let mut st = db.conn().prepare("SELECT size, mtime FROM tracks WHERE id = ?")?;
    for (rel, e) in &manifest.files {
        let id = e.track_id as i64;
        let src: Option<(i64, i64)> = st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        let Some((size, mtime)) = src.filter(|_| !managed.contains_key(&id)) else {
            orphans.push(rel.clone());
            continue;
        };
        let tier = match e.profile.as_deref() {
            None => Some(Tier::Original),
            Some(p) => p.strip_prefix(PROFILE_PREFIX).and_then(fit::tier_from_id),
        };
        let on_disk = rel_metadata(sr.as_ref(), rel).map(|m| m.len());
        let stale = tier.is_none() || on_disk != Some(e.dst_size) || e.src_size != size as u64 || e.src_mtime != mtime;
        managed.insert(
            id,
            DeviceTrack { tier: tier.unwrap_or(Tier::Original), bytes: on_disk.unwrap_or(0), stale, loc: DeviceLoc::Folder { rel: rel.clone() } },
        );
    }
    drop(st);
    // Orphans' space is not counted as free: they are only removed after
    // the user confirms.
    let (free, total) = lime_sync::disk_space(root).unwrap_or((0, 0));
    let state = TargetState {
        name: root.display().to_string(),
        key: folder_key(root),
        total_bytes: total,
        free_bytes: free,
        managed,
        profile: DeviceProfile::ipod_classic(0),
        encode: EncodeOptions::default(),
        art_bytes_per_album: 0,
        fixed_reserve: 4_000_000,
        max_tier: None,
        play_deltas: HashMap::new(),
        folder: true,
    };
    Ok(FolderFit { root: root.to_path_buf(), manifest, state, orphans, record, confirm_removals: false })
}

/// Whether the plan removes the managed track `d` (planned removal, or a
/// stale copy left off).
pub(crate) fn planned_removal(fp: &FitPlan, id: TrackId, d: &DeviceTrack) -> bool {
    let action = fp.plan.item(id).map(|i| i.action);
    action == Some(Action::Remove) || (d.stale && matches!(action, Some(Action::Skip) | None))
}

/// Every file a run of `fp` on `prep` would delete or replace.
pub(crate) fn removal_preview(prep: &FolderFit, fp: &FitPlan) -> Vec<Removal> {
    let sr = SafeRoot::open(&prep.root).ok();
    let owned = |rel: &str| owned_by_lime(&prep.record, sr.as_ref(), rel);
    let mut out: Vec<Removal> = prep
        .orphans
        .iter()
        .map(|r| Removal { path: r.clone(), reason: "its song is no longer in the library".into(), needs_confirmation: true })
        .collect();
    let transfers: std::collections::HashSet<TrackId> = fp.plan.transfers().iter().map(|i| i.id).collect();
    let mut managed: Vec<(&TrackId, &DeviceTrack)> = prep.state.managed.iter().collect();
    managed.sort_by_key(|(id, _)| **id);
    for (id, d) in managed {
        let DeviceLoc::Folder { rel } = &d.loc else { continue };
        let reason = if planned_removal(fp, *id, d) {
            "removed by the plan"
        } else if transfers.contains(id) {
            "replaced by a new copy"
        } else {
            continue;
        };
        out.push(Removal { path: rel.clone(), reason: reason.into(), needs_confirmation: !owned(rel) });
    }
    out
}

/// Run a plan made from `prep`: delete removals, encode and copy the
/// transfers (`Artist/Album/NN Title.ext`), write `.m3u8` files for the
/// always-include / manual playlists and save the manifest (also after a
/// cancel). Only files Lime's local record confirms it wrote are deleted
/// without [`FolderFit::confirm_removals`]; nothing outside the folder is
/// touched and links inside it are never followed.
pub fn execute_fit(db: &Db, prep: FolderFit, lib: &Library, fp: &FitPlan, settings: &SyncSettings, ctx: &mut ExecCtx) -> Result<FitReport> {
    let preview = removal_preview(&prep, fp);
    let FolderFit { root, mut manifest, state, orphans, mut record, confirm_removals } = prep;
    std::fs::create_dir_all(&root)?;
    record.ensure_bound();
    let sr = SafeRoot::open(&root)?;
    let mut report = FitReport::default();
    let cancel = ctx.cancel;
    // lowercase rel → track id, for unique destination names
    let mut used: HashMap<String, u64> = manifest.files.iter().map(|(k, e)| (k.to_lowercase(), e.track_id)).collect();
    let mut kept = 0usize;

    let res: Result<()> = (|| {
        let gated: std::collections::HashMap<&str, bool> = preview.iter().map(|r| (r.path.as_str(), r.needs_confirmation)).collect();
        let mut removals: Vec<String> = orphans.clone();
        for (id, d) in &state.managed {
            if let (true, DeviceLoc::Folder { rel }) = (planned_removal(fp, *id, d), &d.loc) {
                removals.push(rel.clone());
            }
        }
        for (i, rel) in removals.iter().enumerate() {
            (ctx.progress)(&FitProgress { phase: FitPhase::Removing, done: i, total: removals.len(), bytes_written: 0, encoding: 0, current: rel.clone() });
            // Re-check right before deleting.
            let confirmed = owned_by_lime(&record, Some(&sr), rel) && !orphans.contains(rel);
            if !confirmed && !(confirm_removals && gated.contains_key(rel.as_str())) {
                kept += 1;
                continue;
            }
            match sr.join_rel(rel).and_then(|p| sr.remove_file(&p)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    report.warnings.push(format!("delete {rel}: {e}"));
                    continue;
                }
            }
            manifest.files.remove(rel);
            used.remove(&rel.to_lowercase());
            record.forget_file(rel);
            report.removed += 1;
            prune_empty_dirs(&sr, &mut record, rel);
        }

        let mut session = fp.plan.session();
        let (mut added, mut replaced) = (0usize, 0usize);
        let mut write = |t: &fit::LibTrack, tier: Tier, out: &lime_encode::JobOutput| -> Written {
            let id = t.input.id;
            let d = match db.track(id) {
                Ok(Some(d)) => d,
                Ok(None) => return Written::Failed("no longer in the library".into()),
                Err(e) => return Written::Failed(e.to_string()),
            };
            let mut was_replace = false;
            if let Some(DeviceTrack { loc: DeviceLoc::Folder { rel }, .. }) = state.managed.get(&id) {
                if manifest.files.contains_key(rel) {
                    let ok = owned_by_lime(&record, Some(&sr), rel) || (confirm_removals && gated.contains_key(rel.as_str()));
                    let deleted = ok
                        && match sr.join_rel(rel).and_then(|p| sr.remove_file(&p)) {
                            Ok(()) => true,
                            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                        };
                    if deleted {
                        manifest.files.remove(rel);
                        used.remove(&rel.to_lowercase());
                        record.forget_file(rel);
                        was_replace = true;
                    } else {
                        // Keep the unconfirmed file; the new copy gets another name.
                        used.insert(rel.to_lowercase(), u64::MAX);
                        kept += 1;
                    }
                }
            }
            let ext = match tier {
                Tier::Original => t.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase(),
                _ => "m4a".to_string(),
            };
            let base = lime_sync::track_rel_path(&sync_track(&d), &ext, 100);
            let mut rel = base.clone();
            let mut n = 2;
            // Taken by another track, or a file there that Lime did not write.
            let taken = |rel: &str, used: &HashMap<String, u64>| {
                used.get(&rel.to_lowercase()).is_some_and(|o| *o != id as u64)
                    || (!used.contains_key(&rel.to_lowercase()) && record.file_size(rel).is_none() && rel_metadata(Some(&sr), rel).is_some())
            };
            while taken(&rel, &used) {
                rel = match base.rsplit_once('.') {
                    Some((stem, e)) => format!("{stem} ({n}).{e}"),
                    None => format!("{base} ({n})"),
                };
                n += 1;
            }
            let dst = match sr.join_rel(&rel) {
                Ok(p) => p,
                Err(e) => return Written::Failed(e.to_string()),
            };
            if let Err(e) = make_dirs(&sr, &mut record, &rel) {
                return Written::Failed(e.to_string());
            }
            match sr.copy_into(&out.path, &dst, &mut |_| {}, Some(cancel)) {
                Ok(true) => {}
                Ok(false) => return Written::Cancelled,
                Err(e) => return Written::Failed(format!("copy failed: {e}")),
            }
            let size = std::fs::symlink_metadata(&dst).map(|m| m.len()).unwrap_or(out.report.output_bytes);
            used.insert(rel.to_lowercase(), id as u64);
            record.add_file(&rel, size);
            manifest.files.insert(
                rel,
                ManifestEntry {
                    track_id: id as u64,
                    src_size: t.input.source_bytes,
                    src_mtime: t.mtime,
                    src_hash: None,
                    dst_size: size,
                    profile: Some(format!("{PROFILE_PREFIX}{}", fit::tier_id(tier))),
                },
            );
            if was_replace {
                replaced += 1;
            } else {
                added += 1;
            }
            Written::Ok(size)
        };
        fit::run_transfers(lib, fp, &mut session, ctx, &mut report, &mut write);
        report.added = added;
        report.replaced = replaced;
        Ok(())
    })();
    if kept > 0 {
        report.warnings.push(format!(
            "{kept} files were kept: their songs are no longer in the library or Lime cannot confirm it wrote them (see \u{201c}Files to remove\u{201d})"
        ));
    }

    // Playlists of the chosen lists, then the manifest (always).
    let changed = report.removed + report.added + report.replaced > 0;
    let lists: Vec<i64> = if settings.manual { settings.manual_playlists.clone() } else { settings.always_playlists.clone() };
    let dest_of: HashMap<u64, String> = manifest.files.iter().map(|(k, e)| (e.track_id, k.clone())).collect();
    let mut written = std::collections::BTreeSet::new();
    for id in lists {
        let Some(p) = lib.playlist(id) else { continue };
        let name = lime_sync::sanitize_component(&p.name, 90);
        let rel = format!("{name}.m3u8");
        let mut text = String::from("#EXTM3U\n");
        for tid in &p.members {
            let (Some(t), Some(dst)) = (lib.get(*tid), dest_of.get(&(*tid as u64))) else { continue };
            text.push_str(&format!("#EXTINF:{},{}\n", t.input.duration_ms.div_ceil(1000), t.label.replace(['\r', '\n'], " ")));
            text.push_str(&lime_sync::relative_path("", dst));
            text.push('\n');
        }
        let path = sr.join_rel(&rel)?;
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            sr.write_atomic(&path, text.as_bytes())?;
        }
        record.add_playlist(&rel);
        written.insert(rel.clone());
        manifest.playlists.insert(rel);
    }
    let stale_lists: Vec<String> = manifest.playlists.iter().filter(|p| !written.contains(*p)).cloned().collect();
    for p in &stale_lists {
        // Only playlists Lime's record confirms it wrote are deleted.
        if record.has_playlist(p) {
            if let Ok(path) = sr.join_rel(p) {
                match sr.remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => report.warnings.push(format!("delete playlist {p}: {e}")),
                }
            }
            record.forget_playlist(p);
        }
        manifest.playlists.remove(p);
    }
    if changed || !stale_lists.is_empty() || !root.join(lime_sync::MANIFEST_NAME).exists() {
        manifest.version = manifest.version.max(1);
        manifest.save(&root)?;
        report.wrote_db = true;
    }
    if let Err(e) = record.save() {
        report.warnings.push(format!("could not save Lime's sync record: {e}"));
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        report.cancelled = true;
    }
    (ctx.progress)(&FitProgress { phase: FitPhase::Done, done: 0, total: 0, bytes_written: report.bytes_written, encoding: 0, current: String::new() });
    res.map(|_| report)
}
