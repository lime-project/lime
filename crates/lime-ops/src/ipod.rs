//! Disk-mode iPod sync from the library.
//!
//! Two flows: [`sync_ipod`] copies a selection as is (iPod-playable files
//! only), and the planner flow ([`prepare_fit`] -> [`crate::fit::plan`] ->
//! [`execute_fit`]) fits as much of the library as possible at the best
//! quality, transcoding with lime-encode.
//!
//! Flow: read the device DB → merge its `Play Counts` back into the
//! library (plays/skips added, last played/skipped, on-device ratings) →
//! select tracks (playlists or whole library) → plan → preflight → apply.
//! Track keys (`dbid`) are the persistent ids of imported tracks
//! (so an iPod last synced from the same library is recognised) or Lime-generated ids.

use crate::ext_ids::{self, XML_PLAYLIST};
use crate::{Error, Result};
use lime_db::{Db, TrackDetail, TrackStats};
use lime_ipod::artwork::RgbaImage;
use lime_ipod::hash::Hash58KeyProvider;
use lime_ipod::playcounts::PlayCountDelta;
use lime_ipod::sync::{MediaKind, Progress, SyncHooks};
use lime_ipod::{DeviceInfo, LibraryPlaylist, LibraryTrack, SyncOptions, SyncPlan, SyncReport, Writability};
use std::path::Path;

/// Device track record input for a library row.
pub fn library_track(d: &TrackDetail, key: u64, md: &std::fs::Metadata) -> LibraryTrack {
    library_track_sized(d, key, md.len(), lime_ipod::sync::mtime_unix(md))
}

/// [`library_track`] with an explicit file size and mtime.
pub fn library_track_sized(d: &TrackDetail, key: u64, file_size: u64, file_mtime: i64) -> LibraryTrack {
    LibraryTrack {
        key,
        path: d.path.clone().into(),
        title: Some(d.title.clone()).filter(|t| !t.is_empty()),
        artist: d.artist.clone(),
        album_artist: d.album_artist.clone(),
        album: d.album.clone(),
        composer: d.composer.clone(),
        genre: d.genre.clone(),
        grouping: d.grouping.clone(),
        comment: d.comments.clone(),
        sort_title: d.sort_title.clone(),
        sort_artist: d.sort_artist.clone(),
        sort_album: d.sort_album.clone(),
        sort_album_artist: d.sort_album_artist.clone(),
        sort_composer: d.sort_composer.clone(),
        year: d.year.map(|y| y as i32),
        track_no: d.track_no.map(u32::from),
        track_count: d.track_total.map(u32::from),
        disc_no: d.disc_no.map(u32::from),
        disc_count: d.disc_total.map(u32::from),
        compilation: d.compilation,
        duration_ms: d.duration_ms.min(u32::MAX as u64) as u32,
        bitrate_kbps: d.bitrate.unwrap_or(0),
        sample_rate: d.sample_rate.unwrap_or(0),
        codec: Some(d.codec.clone()),
        rating: d.rating,
        bpm: d.bpm.unwrap_or(0),
        play_count: d.play_count,
        skip_count: d.skip_count,
        last_played: d.last_played.unwrap_or(0),
        last_skipped: d.last_skipped.unwrap_or(0),
        date_added: d.date_added,
        bookmark_ms: 0,
        kind: MediaKind::Music,
        file_size,
        file_mtime,
    }
}

/// Stable key of a playlist on the device.
pub fn playlist_key(db: &Db, id: i64) -> Result<u64> {
    Ok(ext_ids::get_ext(db, XML_PLAYLIST, id)?
        .and_then(|h| u64::from_str_radix(&h, 16).ok())
        .unwrap_or(ext_ids::LOCAL_KEY_PREFIX | 0x0000_E000_0000_0000 | id as u64))
}

/// Tracks and playlists to put on the device.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub tracks: Vec<LibraryTrack>,
    pub playlists: Vec<LibraryPlaylist>,
    /// Library ids skipped because the file is missing.
    pub missing: Vec<i64>,
}

pub fn select(db: &Db, playlists: &[i64]) -> Result<Selection> {
    let mut sel = Selection::default();
    let mut key_of = std::collections::HashMap::new();
    for id in crate::tracks_of_playlists(db, playlists)? {
        let Some(d) = db.track(id)? else { continue };
        match std::fs::metadata(&d.path) {
            Ok(md) if md.is_file() => {
                let key = ext_ids::track_key(db, id)?;
                key_of.insert(id, key);
                sel.tracks.push(library_track(&d, key, &md));
            }
            _ => sel.missing.push(id),
        }
    }
    for &p in playlists {
        let Some(pl) = db.playlist(p)? else { continue };
        let track_keys = db.playlist_ids(p, None, None, false)?.iter().filter_map(|i| key_of.get(i).copied()).collect();
        sel.playlists.push(LibraryPlaylist { key: playlist_key(db, p)?, name: pl.name, track_keys });
    }
    Ok(sel)
}

/// Fold device play counts into the library. Returns how many tracks changed.
pub fn apply_play_counts(db: &mut Db, deltas: &[PlayCountDelta]) -> Result<usize> {
    let mut n = 0;
    db.batch(|db| {
        for d in deltas {
            let Some(id) = ext_ids::track_for_key(db, d.dbid)? else { continue };
            let Some(t) = db.track(id)? else { continue };
            if d.plays_added > 0 || d.skips_added > 0 {
                db.set_stats(
                    id,
                    &TrackStats {
                        play_count: t.play_count + d.plays_added,
                        skip_count: t.skip_count + d.skips_added,
                        last_played: t.last_played.max(d.last_played_unix),
                        last_skipped: t.last_skipped.max(d.last_skipped_unix),
                        date_added: None,
                    },
                )?;
            }
            if let Some(r) = d.rating {
                db.set_rating(id, r)?;
            }
            n += 1;
        }
        Ok(())
    })?;
    Ok(n)
}

/// Cover art for the device: the track's artwork decoded to RGBA (≤ 480 px).
pub fn artwork_rgba(path: &Path) -> Option<RgbaImage> {
    let bytes = lime_art::find_cover(path)?;
    let img = lime_art::decode_limited(&bytes)?.thumbnail(480, 480).to_rgba8();
    RgbaImage::new(img.width(), img.height(), img.into_raw())
}

#[derive(Debug, Clone, Default)]
pub struct IpodSyncOutcome {
    pub device: String,
    pub selected: usize,
    pub missing: usize,
    /// Device tracks whose play counts / ratings were folded into the library.
    pub play_counts_merged: usize,
    pub plan: SyncPlan,
    /// `None` for a dry run.
    pub report: Option<SyncReport>,
}

/// Sync `playlists` (whole library when empty) to the device. With
/// `dry_run` only the plan is computed (nothing written anywhere).
pub fn sync_ipod(
    db: &mut Db,
    dev: &DeviceInfo,
    playlists: &[i64],
    dry_run: bool,
    hash58: Option<&dyn Hash58KeyProvider>,
    backups: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<IpodSyncOutcome> {
    let name = dev.display_name();
    let mut out = IpodSyncOutcome { device: name.clone(), ..Default::default() };
    match &dev.capabilities.writability {
        Writability::ReadOnly(why) if !dry_run => return Err(Error::Other(format!("{name} is read-only: {why}"))),
        Writability::NeedsHash58Key if !dry_run => {
            let ok = dev.firewire_guid.as_deref().zip(hash58).is_some_and(|(g, p)| p.key_for_guid(g).is_some());
            if !ok {
                return Err(Error::NeedsHash58Key(name));
            }
        }
        _ => {}
    }
    let mut device_db = lime_ipod::sync::read_device_db(dev, &name)?;
    let deltas = lime_ipod::playcounts::merge_play_counts_file(&mut device_db, &dev.db_dir(), lime_db::now_unix());
    if !dry_run {
        out.play_counts_merged = apply_play_counts(db, &deltas)?;
    } else {
        out.play_counts_merged = deltas.len();
    }
    let sel = select(db, playlists)?;
    out.selected = sel.tracks.len();
    out.missing = sel.missing.len();
    out.plan = lime_ipod::plan_sync(&device_db, &sel.tracks, true);
    if dry_run {
        return Ok(out);
    }
    crate::ipod_backup::backup_before_sync(backups, dev)?;
    // Device files are only deleted when Lime's local record says it wrote
    // them (same location, same size).
    let mut record = IpodRecord::load(crate::folder_sync::record_dir(db).as_deref(), dev);
    let rec = record.clone();
    let may_delete = move |dbid: u64, loc: &str| rec.owns_file(dev, dbid, loc);
    let opts = SyncOptions { hash58_key: hash58, device_name: name, may_delete: Some(&may_delete), ..Default::default() };
    lime_ipod::sync::preflight(dev, &out.plan, &opts)?;
    let mut art = |t: &LibraryTrack| artwork_rgba(&t.path);
    let color = !dev.capabilities.artwork_formats.is_empty();
    let mut hooks = SyncHooks { artwork: None, progress: Some(progress), cancel: None };
    if color {
        hooks.artwork = Some(&mut art);
    }
    let rep = lime_ipod::apply_sync(dev, &mut device_db, &sel.tracks, &sel.playlists, &out.plan, &opts, &mut hooks)?;
    for (key, loc, bytes) in &rep.written {
        record.tracks.insert(hex_key(*key), RecordEntry { location: loc.clone(), bytes: *bytes });
    }
    let present: std::collections::HashSet<String> = device_db.tracks.iter().map(|t| hex_key(t.dbid)).collect();
    record.tracks.retain(|k, _| present.contains(k));
    let mut rep = rep;
    if let Err(e) = record.save() {
        rep.warnings.push(format!("could not save Lime's sync record: {e}"));
    }
    out.report = Some(rep);
    Ok(out)
}

// ------------------------------------------------------- planner flow --

use crate::fit::{self, DeviceLoc, DeviceTrack, ExecCtx, FitPhase, FitPlan, FitProgress, FitReport, Library, PlayDelta, Removal, TargetState, Written};
use lime_encode::EncodeOptions;
use lime_fit::{Action, DeviceProfile, Tier, TrackId};
use lime_ipod::devicedb::mhod;
use lime_ipod::playcounts::merge_play_counts_file;
use lime_ipod::sync::{default_music_folders, delete_device_file, device_file_metadata, finish_sync, music_root, path_to_location, track_record, Placer};
use lime_ipod::DeviceDb;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Lime's record of what it wrote (`LimeSync.json` in the device's database folder):
/// the tier of each managed track and the source it came from.
pub const MANIFEST_NAME: &str = "LimeSync.json";
/// Manifest name written before the app was renamed (aMuse → Lime): read as a
/// fallback so already-synced devices stay managed, removed once
/// [`MANIFEST_NAME`] has been written.
pub const LEGACY_MANIFEST_NAME: &str = "aMuseSync.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ManifestEntry {
    /// [`fit::tier_id`].
    pub tier: String,
    /// Library size / mtime of the source when it was written.
    pub src_size: u64,
    pub src_mtime: i64,
    /// File size on the device.
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct IpodManifest {
    pub version: u32,
    /// By device `dbid` (16 hex digits).
    pub tracks: BTreeMap<String, ManifestEntry>,
}

impl IpodManifest {
    pub fn load(dev: &DeviceInfo) -> IpodManifest {
        let dir = dev.db_dir();
        [MANIFEST_NAME, LEGACY_MANIFEST_NAME]
            .iter()
            .find_map(|n| std::fs::read(dir.join(n)).ok().and_then(|b| serde_json::from_slice(&b).ok()))
            .unwrap_or_default()
    }
    fn save(&self, dev: &DeviceInfo) -> std::io::Result<()> {
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(dev.db_dir())?;
        lime_ipod::fsutil::write_atomic(&dev.db_dir().join(MANIFEST_NAME), &data)?;
        let legacy = dev.db_dir().join(LEGACY_MANIFEST_NAME);
        if legacy.exists() {
            let _ = std::fs::remove_file(legacy);
        }
        Ok(())
    }
}

fn hex_key(dbid: u64) -> String {
    format!("{dbid:016X}")
}

/// One file Lime wrote to a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RecordEntry {
    /// device database location (`:iPod_Control:Music:Fnn:NAME.ext`).
    pub location: String,
    /// Size written.
    pub bytes: u64,
}

/// Lime's local record of the files it wrote to one device, kept on this
/// computer (`sync-records\ipod-<id>.json` next to the library, keyed by
/// [`device_key`]: FireWire GUID, else serial). The device's database and
/// `LimeSync.json` can be edited by anyone with the device, so a device
/// file is only deleted without asking when this record, `LimeSync.json`
/// and the device database agree on it and its size is what Lime wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IpodRecord {
    pub version: u32,
    pub device: String,
    /// By device `dbid` (16 hex digits).
    #[serde(default)]
    pub tracks: BTreeMap<String, RecordEntry>,
    #[serde(skip)]
    file: Option<std::path::PathBuf>,
}

impl IpodRecord {
    /// The record for `dev` in `dir` (empty when `dir` is `None` or none
    /// was written yet).
    pub fn load(dir: Option<&Path>, dev: &DeviceInfo) -> IpodRecord {
        let Some(dir) = dir else { return IpodRecord::default() };
        let device = device_key(dev);
        let file = dir.join(format!("ipod-{}.json", lime_safefs::fnv_hex(&device)));
        let mut r = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<IpodRecord>(&b).ok())
            .filter(|r| r.device == device)
            .unwrap_or_default();
        r.version = 1;
        r.device = device;
        r.file = Some(file);
        r
    }

    /// Write the record (no-op when it has no location).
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

    /// Lime wrote `loc` for `dbid` and the file still has the size it wrote
    /// (or is gone).
    pub fn owns_file(&self, dev: &DeviceInfo, dbid: u64, loc: &str) -> bool {
        self.tracks.get(&hex_key(dbid)).is_some_and(|e| {
            e.location.eq_ignore_ascii_case(loc)
                && lime_ipod::sync::valid_location(loc)
                && device_file_metadata(dev, loc).is_none_or(|m| m.len() == e.bytes)
        })
    }

    /// [`IpodRecord::owns_file`] for a device track, also requiring that
    /// `LimeSync.json` lists it.
    pub fn owns(&self, manifest: &IpodManifest, dev: &DeviceInfo, t: &lime_ipod::Track) -> bool {
        manifest.tracks.contains_key(&hex_key(t.dbid)) && t.location().is_some_and(|loc| self.owns_file(dev, t.dbid, loc))
    }
}

/// Settings key of an iPod: its FireWire GUID, serial, or mount point.
pub fn device_key(dev: &DeviceInfo) -> String {
    if let Some(g) = &dev.firewire_guid {
        return format!("ipod:{}", g.iter().map(|b| format!("{b:02X}")).collect::<String>());
    }
    if let Some(s) = dev.serial.as_deref().filter(|s| !s.is_empty()) {
        return format!("ipod:{s}");
    }
    format!("ipod:{}", dev.root.display())
}

/// Refuse devices Lime cannot write.
pub fn check_writable(dev: &DeviceInfo, hash58: Option<&dyn Hash58KeyProvider>) -> Result<()> {
    let name = dev.display_name();
    match &dev.capabilities.writability {
        Writability::ReadOnly(why) => Err(Error::Other(format!("{name} is read-only: {why}"))),
        Writability::NeedsHash58Key => {
            let ok = dev.firewire_guid.as_deref().zip(hash58).is_some_and(|(g, p)| p.key_for_guid(g).is_some());
            if ok {
                Ok(())
            } else {
                Err(Error::NeedsHash58Key(name))
            }
        }
        Writability::ReadWrite => Ok(()),
    }
}

/// A device read for the planner flow (nothing written yet).
#[derive(Debug, Clone)]
pub struct IpodFit {
    pub dev: DeviceInfo,
    /// The device database with its `Play Counts` merged.
    pub device_db: DeviceDb,
    pub manifest: IpodManifest,
    pub state: TargetState,
    /// `(track id, size)` of device tracks that look like Lime's (manifest
    /// entry or Lime key) whose library track is gone: removed only with
    /// [`IpodFit::confirm_removals`].
    pub orphans: Vec<(u32, u64)>,
    /// Lime's local record of what it wrote to this device.
    pub record: IpodRecord,
    /// Also remove what [`crate::fit::removal_preview`] marks as needing
    /// confirmation. Set only after the user has seen that list and agreed.
    pub confirm_removals: bool,
    deltas: Vec<lime_ipod::playcounts::PlayCountDelta>,
}

/// Infer the tier of a device track Lime has no manifest entry for
/// (written by an older Lime or by other software). `None` = unknown.
fn infer_tier(t: &lime_ipod::Track, src_size: u64) -> Option<Tier> {
    if t.size == src_size {
        return Some(Tier::Original);
    }
    let lossless = t.get(mhod::FILETYPE).is_some_and(|d| d.contains("Lossless"));
    if &t.filetype == b"M4A " && lossless {
        return Some(Tier::Alac);
    }
    if &t.filetype == b"M4A " {
        return fit::aac_tier_for_bitrate(t.bitrate_kbps);
    }
    None
}

/// Read the device for planning: its database (with `Play Counts` merged
/// in memory), Lime's manifest, which library tracks are on it at which
/// tier, and the free space. Nothing is written.
pub fn prepare_fit(db: &Db, dev: &DeviceInfo) -> Result<IpodFit> {
    let name = dev.display_name();
    let mut device_db = lime_ipod::sync::read_device_db(dev, &name)?;
    let deltas = merge_play_counts_file(&mut device_db, &dev.db_dir(), lime_db::now_unix());
    let manifest = IpodManifest::load(dev);
    let record = IpodRecord::load(crate::folder_sync::record_dir(db).as_deref(), dev);
    let mut managed: HashMap<TrackId, DeviceTrack> = HashMap::new();
    let mut orphans = Vec::new();
    let mut src_stmt = db.conn().prepare("SELECT size, mtime FROM tracks WHERE id = ?")?;
    for t in &device_db.tracks {
        let entry = manifest.tracks.get(&hex_key(t.dbid));
        let lib_id = crate::ext_ids::track_for_key(db, t.dbid)?;
        let Some(id) = lib_id.filter(|id| !managed.contains_key(id)) else {
            let ours = entry.is_some() || t.dbid & 0xFFFF_0000_0000_0000 == crate::ext_ids::LOCAL_KEY_PREFIX;
            if lib_id.is_none() && ours {
                orphans.push((t.id, t.size));
            }
            continue;
        };
        let (src_size, src_mtime): (i64, i64) = src_stmt.query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        // Device-supplied locations are validated before any file access.
        let on_disk = t.location().and_then(|l| device_file_metadata(dev, l)).map(|m| m.len());
        let (tier, mut stale) = match entry.and_then(|e| fit::tier_from_id(&e.tier).map(|t| (t, e))) {
            Some((tier, e)) => (tier, e.src_size != src_size as u64 || e.src_mtime != src_mtime),
            None => match infer_tier(t, src_size as u64) {
                Some(tier) => (tier, false),
                None => (Tier::Original, true),
            },
        };
        if on_disk.is_none() {
            stale = true;
        }
        managed.insert(id, DeviceTrack { tier, bytes: on_disk.unwrap_or(0), stale, loc: DeviceLoc::Ipod { track_id: t.id, dbid: t.dbid } });
    }
    drop(src_stmt);
    let mut play_deltas = HashMap::new();
    for d in &deltas {
        if let Some(id) = crate::ext_ids::track_for_key(db, d.dbid)? {
            play_deltas.insert(
                id,
                PlayDelta { plays: d.plays_added, skips: d.skips_added, last_played: d.last_played_unix.unwrap_or(0), rating: d.rating },
            );
        }
    }
    let (free, total) =
        lime_ipod::fsutil::disk_space(&dev.root).unwrap_or((dev.free_bytes.unwrap_or(0), dev.capacity_bytes.unwrap_or(0)));
    // Orphans' space is not counted as free: they are only removed after
    // the user confirms.
    let art_bytes_per_album: u64 = if dev.capabilities.shuffle_db.is_none() {
        dev.capabilities.cover_art_formats().iter().map(|f| f.image_size() as u64).sum()
    } else {
        0
    };
    let state = TargetState {
        name: name.clone(),
        key: device_key(dev),
        total_bytes: total,
        free_bytes: free,
        managed,
        profile: DeviceProfile::ipod_classic(0),
        encode: EncodeOptions { copy_art: false, ..EncodeOptions::default() },
        art_bytes_per_album,
        fixed_reserve: 32_000_000,
        max_tier: None,
        play_deltas,
        folder: false,
    };
    Ok(IpodFit { dev: dev.clone(), device_db, manifest, state, orphans, record, confirm_removals: false, deltas })
}

/// Every device file a run of `fp` on `prep` would delete or replace.
pub(crate) fn removal_preview(prep: &IpodFit, fp: &FitPlan) -> Vec<Removal> {
    let label = |t: &lime_ipod::Track| {
        let name = [t.get(mhod::ARTIST), t.get(mhod::TITLE)].into_iter().flatten().collect::<Vec<_>>().join(" - ");
        format!("{} ({name})", t.location().unwrap_or("?"))
    };
    let mut out = Vec::new();
    for (track_id, _) in &prep.orphans {
        if let Some(t) = prep.device_db.track(*track_id) {
            out.push(Removal { path: label(t), reason: "its song is no longer in the library".into(), needs_confirmation: true });
        }
    }
    let transfers: std::collections::HashSet<TrackId> = fp.plan.transfers().iter().map(|i| i.id).collect();
    let mut managed: Vec<(&TrackId, &DeviceTrack)> = prep.state.managed.iter().collect();
    managed.sort_by_key(|(id, _)| **id);
    for (id, d) in managed {
        let DeviceLoc::Ipod { track_id, .. } = d.loc else { continue };
        let Some(t) = prep.device_db.track(track_id) else { continue };
        let reason = if crate::folder_sync::planned_removal(fp, *id, d) {
            "removed by the plan"
        } else if transfers.contains(id) {
            "replaced by a new copy"
        } else {
            continue;
        };
        out.push(Removal { path: label(t), reason: reason.into(), needs_confirmation: !prep.record.owns(&prep.manifest, &prep.dev, t) });
    }
    out
}

/// Device playlists: every library playlist with songs on the device.
fn device_playlists(db: &Db, lib: &Library, on_device: &HashMap<TrackId, u64>) -> Result<Vec<LibraryPlaylist>> {
    let mut out = Vec::new();
    for p in lib.playlists.iter().filter(|p| !p.folder) {
        let keys: Vec<u64> = p.members.iter().filter_map(|id| on_device.get(id).copied()).collect();
        if !keys.is_empty() {
            out.push(LibraryPlaylist { key: playlist_key(db, p.id)?, name: p.name.clone(), track_keys: keys });
        }
    }
    Ok(out)
}

/// Copy the device-file facts of `dt` (format, size, gapless, Sound Check)
/// onto a record rebuilt from library metadata.
fn keep_file_facts(nt: &mut lime_ipod::Track, dt: &lime_ipod::Track) {
    nt.filetype = dt.filetype;
    nt.mp3_marker = dt.mp3_marker;
    nt.audio_format = dt.audio_format;
    nt.size = dt.size;
    nt.bitrate_kbps = dt.bitrate_kbps;
    nt.sample_rate = dt.sample_rate;
    nt.duration_ms = dt.duration_ms;
    nt.date_modified = dt.date_modified;
    nt.soundcheck = dt.soundcheck;
    nt.pregap = dt.pregap;
    nt.postgap = dt.postgap;
    nt.sample_count = dt.sample_count;
    nt.gapless_data = dt.gapless_data;
    match dt.get(mhod::FILETYPE) {
        Some(v) => nt.set(mhod::FILETYPE, v.to_string()),
        None => {
            nt.strings.remove(&mhod::FILETYPE);
        }
    }
}

/// Run a plan made from `prep` (see [`crate::fit::plan`]): merge the device
/// play counts into the library, delete removals, encode and copy the
/// transfers (parallel encodes, real sizes fed back to the planner's
/// session before copying), update changed song info, then write
/// playlists, artwork, the signed device database and Lime's manifest. A
/// cancelled or failed run still writes a valid database describing exactly
/// what is on the device. When nothing changes the device is not written.
pub fn execute_fit(
    db: &mut Db,
    prep: IpodFit,
    lib: &Library,
    fp: &FitPlan,
    hash58: Option<&dyn Hash58KeyProvider>,
    ctx: &mut ExecCtx,
) -> Result<FitReport> {
    check_writable(&prep.dev, hash58)?;
    // Back up the device database before anything is written to it.
    crate::ipod_backup::backup_before_sync(ctx.backups, &prep.dev)?;
    // Refuse a device whose control / Music folders are links.
    let music = music_root(&prep.dev)?;
    let IpodFit { dev, mut device_db, mut manifest, state, orphans, mut record, confirm_removals, deltas } = prep;
    let mut report = FitReport { play_counts_merged: apply_play_counts(db, &deltas)?, ..Default::default() };
    let mut kept = 0usize;
    let db: &Db = db;
    let tz = device_db.tz_offset();
    let cancel = ctx.cancel;
    let name = dev.display_name();

    let res: Result<()> = (|| {
        // 1. removals (planned removals, stale files left off, orphans).
        // Orphans and files Lime's record does not confirm only with the
        // user's confirmation.
        let mut removals: Vec<(u32, bool)> = orphans.iter().map(|o| (o.0, true)).collect();
        for (id, d) in &state.managed {
            if let (true, DeviceLoc::Ipod { track_id, .. }) = (crate::folder_sync::planned_removal(fp, *id, d), &d.loc) {
                removals.push((*track_id, false));
            }
        }
        for (i, (track_id, orphan)) in removals.iter().enumerate() {
            (ctx.progress)(&FitProgress { phase: FitPhase::Removing, done: i, total: removals.len(), bytes_written: 0, encoding: 0, current: String::new() });
            let Some(t) = device_db.track(*track_id) else { continue };
            let confirmed = !orphan && record.owns(&manifest, &dev, t);
            if !confirmed && !confirm_removals {
                kept += 1;
                continue;
            }
            if let Some(loc) = t.location() {
                if let Err(e) = delete_device_file(&dev, loc) {
                    report.warnings.push(format!("could not delete {loc}: {e}"));
                    continue;
                }
            }
            if let Some(t) = device_db.remove_track(*track_id) {
                manifest.tracks.remove(&hex_key(t.dbid));
                record.tracks.remove(&hex_key(t.dbid));
                report.removed += 1;
            }
        }

        // 2. transfers
        let mut placer = Placer::new(&dev.music_dir(), default_music_folders(&dev))?;
        let mut session = fp.plan.session();
        let (mut added, mut replaced) = (0usize, 0usize);
        let mut write = |t: &fit::LibTrack, tier: Tier, out: &lime_encode::JobOutput| -> Written {
            let id = t.input.id;
            let d = match db.track(id) {
                Ok(Some(d)) => d,
                Ok(None) => return Written::Failed("no longer in the library".into()),
                Err(e) => return Written::Failed(e.to_string()),
            };
            let key = match crate::ext_ids::track_key(db, id) {
                Ok(k) => k,
                Err(e) => return Written::Failed(e.to_string()),
            };
            // Delete before replace: the old file and record go first (the
            // old file only when Lime's record confirms it, or the user did).
            let mut was_replace = false;
            if let Some(DeviceTrack { loc: DeviceLoc::Ipod { track_id, .. }, .. }) = state.managed.get(&id) {
                let ok = device_db.track(*track_id).is_some_and(|t| record.owns(&manifest, &dev, t)) || confirm_removals;
                if let Some(old) = device_db.remove_track(*track_id) {
                    match old.location() {
                        Some(loc) if ok => {
                            let _ = delete_device_file(&dev, loc);
                        }
                        Some(_) => kept += 1,
                        None => {}
                    }
                    manifest.tracks.remove(&hex_key(old.dbid));
                    record.tracks.remove(&hex_key(old.dbid));
                    was_replace = true;
                }
            }
            let ext = match tier {
                Tier::Original => t.path.extension().and_then(|e| e.to_str()).unwrap_or("mp3").to_ascii_lowercase(),
                _ => "m4a".to_string(),
            };
            let dst = placer.next_path(&ext);
            match music.copy_into(&out.path, &dst, &mut |_| {}, Some(cancel)) {
                Ok(true) => {}
                Ok(false) => return Written::Cancelled,
                Err(e) => return Written::Failed(format!("copy to the iPod failed: {e}")),
            }
            let size = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(out.report.output_bytes);
            let Some(loc) = path_to_location(&dev.root, &dst).filter(|l| lime_ipod::sync::valid_location(l)) else {
                let _ = music.remove_file(&dst);
                return Written::Failed("bad device path".into());
            };
            let rep = &out.report;
            let mut lt = library_track_sized(&d, key, size, t.mtime);
            lt.path = dst.clone();
            if tier != Tier::Original {
                lt.codec = Some(if tier == Tier::Alac { "ALAC".into() } else { "AAC".into() });
                lt.bitrate_kbps = rep.bitrate_kbps.round().max(0.0) as u32;
                lt.sample_rate = rep.sample_rate;
                if rep.duration_ms > 0 {
                    lt.duration_ms = rep.duration_ms.min(u32::MAX as u64) as u32;
                }
            }
            let mut nt = track_record(&lt, tz, None);
            match (tier, rep.gapless) {
                (Tier::Original, _) => lime_ipod::audioinfo::apply(&mut nt, &lime_ipod::audioinfo::analyze(&dst)),
                (_, Some(g)) => {
                    nt.pregap = g.delay;
                    nt.postgap = g.padding;
                    nt.sample_count = g.frames;
                    nt.gapless_data = 0;
                }
                (_, None) => {
                    // ALAC: no encoder delay or padding.
                    nt.pregap = 0;
                    nt.postgap = 0;
                    nt.sample_count = rep.frames;
                    nt.gapless_data = 0;
                }
            }
            if let Some(sc) = rep.sound_check {
                nt.soundcheck = sc;
            } else if tier != Tier::Original {
                if let Some(sc) = lime_ipod::audioinfo::analyze(&dst).soundcheck {
                    nt.soundcheck = sc;
                }
            }
            record.tracks.insert(hex_key(key), RecordEntry { location: loc.clone(), bytes: size });
            nt.set(mhod::LOCATION, loc);
            device_db.add_track(nt);
            manifest.tracks.insert(
                hex_key(key),
                ManifestEntry { tier: fit::tier_id(tier).into(), src_size: t.input.source_bytes, src_mtime: t.mtime, bytes: size },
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
        if kept > 0 {
            report.warnings.push(format!(
                "{kept} files were kept: their songs are no longer in the library or Lime cannot confirm it wrote them (see \u{201c}Files to remove\u{201d})"
            ));
        }

        // 3. song info of the tracks left in place
        let unchanged: Vec<(TrackId, u32)> = state
            .managed
            .iter()
            .filter(|(id, d)| !d.stale && fp.plan.item(**id).is_some_and(|i| i.action == Action::Unchanged))
            .filter_map(|(id, d)| match d.loc {
                DeviceLoc::Ipod { track_id, .. } => Some((*id, track_id)),
                _ => None,
            })
            .collect();
        for (i, (id, track_id)) in unchanged.iter().enumerate() {
            if i % 200 == 0 {
                (ctx.progress)(&FitProgress { phase: FitPhase::UpdatingInfo, done: i, total: unchanged.len(), bytes_written: report.bytes_written, encoding: 0, current: String::new() });
            }
            let (Some(d), Some(dt)) = (db.track(*id)?, device_db.track(*track_id).cloned()) else { continue };
            let lt = library_track_sized(&d, dt.dbid, dt.size, 0);
            let mut nt = track_record(&lt, tz, Some(&dt));
            keep_file_facts(&mut nt, &dt);
            if nt != dt {
                if let Some(slot) = device_db.track_mut(*track_id) {
                    *slot = nt;
                    report.updated += 1;
                }
            }
            // Adopt tracks written without a manifest entry.
            if !manifest.tracks.contains_key(&hex_key(dt.dbid)) {
                manifest.tracks.insert(
                    hex_key(dt.dbid),
                    ManifestEntry {
                        tier: fit::tier_id(state.managed[id].tier).into(),
                        src_size: d.size.max(0) as u64,
                        src_mtime: d.mtime,
                        bytes: dt.size,
                    },
                );
                report.updated += 1;
            }
        }
        Ok(())
    })();

    // 4. playlists, artwork, database, manifest: always, so the database
    // matches the files even after a cancel or an error.
    let mut key_of: HashMap<TrackId, u64> = HashMap::new();
    let mut tracks: Vec<(usize, LibraryTrack)> = Vec::new();
    for t in &device_db.tracks {
        if let Some(id) = crate::ext_ids::track_for_key(db, t.dbid)? {
            if let Some(&li) = lib.index.get(&id) {
                key_of.insert(id, t.dbid);
                let l = LibraryTrack { key: t.dbid, path: lib.tracks[li].path.clone(), file_size: t.size, ..Default::default() };
                tracks.push((li, l));
            }
        }
    }
    // Library (album) order on the device.
    tracks.sort_by_key(|(li, _)| *li);
    let tracks: Vec<LibraryTrack> = tracks.into_iter().map(|(_, l)| l).collect();
    let playlists = device_playlists(db, lib, &key_of)?;
    let same_playlists = {
        let cur: Vec<(u64, String, Vec<u64>)> = device_db
            .playlists
            .iter()
            .skip(1)
            .filter(|p| !p.podcast)
            .map(|p| (p.dbid, p.name.clone(), p.items.iter().filter_map(|i| device_db.track(i.track_id).map(|t| t.dbid)).collect()))
            .collect();
        let new: Vec<(u64, String, Vec<u64>)> = playlists.iter().map(|p| (p.key, p.name.clone(), p.track_keys.clone())).collect();
        cur == new
    };
    let changed = report.removed + report.added + report.replaced + report.updated > 0
        || !deltas.is_empty()
        || !same_playlists
        || (!dev.db_path().exists() && !device_db.tracks.is_empty());
    if changed {
        manifest.version = 1;
        let mut srep = SyncReport::default();
        let bytes = report.bytes_written;
        let mut art = |t: &LibraryTrack| artwork_rgba(&t.path);
        let progress = &mut *ctx.progress;
        let mut on_progress = |p: &Progress| {
            let phase = match p.phase {
                lime_ipod::sync::Phase::WritingArtwork => FitPhase::WritingArtwork,
                lime_ipod::sync::Phase::Done => FitPhase::Done,
                _ => FitPhase::WritingDatabase,
            };
            progress(&FitProgress { phase, done: 0, total: 0, bytes_written: bytes, encoding: 0, current: String::new() });
        };
        let mut hooks = SyncHooks { artwork: None, progress: Some(&mut on_progress), cancel: None };
        if !dev.capabilities.artwork_formats.is_empty() {
            hooks.artwork = Some(&mut art);
        }
        let opts = SyncOptions { hash58_key: hash58, device_name: name, ..Default::default() };
        finish_sync(&dev, &mut device_db, &tracks, &playlists, &opts, &mut hooks, &mut srep, bytes, bytes)?;
        report.artwork_images = srep.artwork_images;
        report.wrote_db = true;
        let present: std::collections::HashSet<String> = device_db.tracks.iter().map(|t| hex_key(t.dbid)).collect();
        manifest.tracks.retain(|k, _| present.contains(k));
        manifest.save(&dev)?;
        record.tracks.retain(|k, _| present.contains(k));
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
