//! Library → iPod sync: plan (diff), file placement, DB/shuffle database/artwork write.
//!
//! Inputs are plain structs ([`LibraryTrack`], [`LibraryPlaylist`]) the app
//! maps from its library DB. The library track's persistent key becomes the
//! device database `dbid`, which is how later syncs (and `Play Counts`) map device
//! tracks back to library tracks.

use crate::artwork::{write_artwork_db, ArtworkEntry, RgbaImage};
use crate::bytes::*;
use crate::device::{DeviceFamily, DeviceInfo, ShuffleDbFormat, Writability};
use crate::hash::{sign_for_device, Hash58KeyProvider};
use crate::devicedb::{mhod, DeviceDb, Playlist, PlaylistItem, Track, WriteOptions, MEDIA_KIND_AUDIO, MEDIA_KIND_AUDIOBOOK, MEDIA_KIND_PODCAST};
use crate::shuffledb::{self, SdFileType, SdPlaylist, SdPlaylistKind, SdTrack};
use crate::Error;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaKind {
    #[default]
    Music,
    Podcast,
    Audiobook,
}

/// A library track selected for the device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LibraryTrack {
    /// Library persistent id; becomes the device `dbid`. Must be non-zero.
    pub key: u64,
    pub path: PathBuf,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub grouping: Option<String>,
    pub comment: Option<String>,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_composer: Option<String>,
    pub year: Option<i32>,
    pub track_no: Option<u32>,
    pub track_count: Option<u32>,
    pub disc_no: Option<u32>,
    pub disc_count: Option<u32>,
    pub compilation: bool,
    pub duration_ms: u32,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    /// Codec hint (e.g. "ALAC") used for the file-type description.
    pub codec: Option<String>,
    /// 0–100.
    pub rating: u8,
    pub bpm: u16,
    pub play_count: u32,
    pub skip_count: u32,
    /// Unix seconds; 0 = never.
    pub last_played: i64,
    pub last_skipped: i64,
    pub date_added: i64,
    pub bookmark_ms: u32,
    pub kind: MediaKind,
    /// Source file size / mtime (unix secs) — change detection.
    pub file_size: u64,
    pub file_mtime: i64,
}

impl LibraryTrack {
    /// Build from a file on disk using the tag reader (size/mtime from fs).
    #[cfg(feature = "tags")]
    pub fn from_file(path: &Path, key: u64) -> Result<Self, Error> {
        let md = std::fs::metadata(path)?;
        let m = lime_tags::read(path).map_err(|e| Error::Format(e.to_string()))?;
        Ok(LibraryTrack {
            key,
            path: path.to_path_buf(),
            title: m.title,
            artist: m.artist,
            album_artist: m.album_artist,
            album: m.album,
            composer: m.composer,
            genre: m.genre,
            sort_title: m.sort_title,
            sort_artist: m.sort_artist,
            sort_album: m.sort_album,
            sort_album_artist: m.sort_album_artist,
            year: m.year.map(|y| y as i32),
            track_no: m.track_no.map(u32::from),
            track_count: m.track_total.map(u32::from),
            disc_no: m.disc_no.map(u32::from),
            disc_count: m.disc_total.map(u32::from),
            compilation: m.compilation,
            duration_ms: m.duration_ms.min(u32::MAX as u64) as u32,
            bitrate_kbps: m.bitrate_kbps.unwrap_or(0),
            sample_rate: m.sample_rate.unwrap_or(0),
            codec: Some(m.codec),
            file_size: md.len(),
            file_mtime: mtime_unix(&md),
            ..Default::default()
        })
    }

    fn extension(&self) -> String {
        self.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
    }
}

/// File modification time as Unix seconds (0 if unavailable).
pub fn mtime_unix(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A library playlist to put on the device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryPlaylist {
    /// Library persistent id; becomes the device playlist id.
    pub key: u64,
    pub name: String,
    pub track_keys: Vec<u64>,
}

/// Extensions an iPod can play without transcoding.
pub const IPOD_EXTENSIONS: &[&str] = &["mp3", "m4a", "m4b", "aac", "wav", "aif", "aiff", "mp4", "m4v", "mov"];

/// File type four-cc and description for an extension.
pub fn filetype_for(ext: &str, codec: Option<&str>) -> Option<([u8; 4], &'static str)> {
    let lossless = codec.is_some_and(|c| c.to_ascii_lowercase().contains("alac") || c.to_ascii_lowercase().contains("lossless"));
    Some(match ext {
        "mp3" => (*b"MP3 ", "MPEG audio file"),
        "m4a" | "aac" if lossless => (*b"M4A ", "Apple Lossless audio file"),
        "m4a" | "aac" => (*b"M4A ", "AAC audio file"),
        "m4b" => (*b"M4B ", "AAC audiobook file"),
        "wav" => (*b"WAV ", "WAV audio file"),
        "aif" | "aiff" => (*b"AIFF", "AIFF audio file"),
        "mp4" | "m4v" => (*b"M4V ", "MPEG-4 video file"),
        "mov" => (*b"MOV ", "QuickTime movie file"),
        _ => return None,
    })
}

/// One planned change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOp {
    /// Copy a new track.
    Add { key: u64 },
    /// File changed: copy again (old device file removed afterwards).
    Replace { key: u64, track_id: u32 },
    /// Only metadata differs.
    UpdateMeta { key: u64, track_id: u32 },
    /// Track no longer selected: delete from the device.
    Remove { track_id: u32, dbid: u64 },
}

/// Diff between library selection and device state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub ops: Vec<SyncOp>,
    /// Selected tracks the device can't play (key, reason).
    pub skipped: Vec<(u64, String)>,
    pub unchanged: usize,
    pub bytes_to_copy: u64,
    pub bytes_freed: u64,
}

impl SyncPlan {
    pub fn adds(&self) -> usize {
        self.ops.iter().filter(|o| matches!(o, SyncOp::Add { .. })).count()
    }
    pub fn removes(&self) -> usize {
        self.ops.iter().filter(|o| matches!(o, SyncOp::Remove { .. })).count()
    }
    /// Net bytes the volume must have free.
    pub fn net_bytes_needed(&self) -> u64 {
        self.bytes_to_copy.saturating_sub(self.bytes_freed)
    }
}

fn opt(s: &Option<String>) -> String {
    s.clone().unwrap_or_default()
}

/// Build the device track record for a library track (location excluded).
/// With `base`, fields not derived from `lt` (id, location, artwork,
/// unknown data) are kept from it.
pub fn track_record(lt: &LibraryTrack, tz: i32, base: Option<&Track>) -> Track {
    let ext = lt.extension();
    let (ft, desc) = filetype_for(&ext, lt.codec.as_deref()).unwrap_or((*b"MP3 ", "audio file"));
    let mut t = base.cloned().unwrap_or_default();
    t.dbid = lt.key;
    t.filetype = ft;
    t.mp3_marker = ext == "mp3";
    t.audio_format = crate::devicedb::audio_format_code(ft, lt.codec.as_deref(), lt.sample_rate);
    for (ty, v) in [
        (mhod::TITLE, &lt.title),
        (mhod::ARTIST, &lt.artist),
        (mhod::ALBUM_ARTIST, &lt.album_artist),
        (mhod::ALBUM, &lt.album),
        (mhod::COMPOSER, &lt.composer),
        (mhod::GENRE, &lt.genre),
        (mhod::GROUPING, &lt.grouping),
        (mhod::COMMENT, &lt.comment),
        (mhod::SORT_TITLE, &lt.sort_title),
        (mhod::SORT_ARTIST, &lt.sort_artist),
        (mhod::SORT_ALBUM, &lt.sort_album),
        (mhod::SORT_ALBUM_ARTIST, &lt.sort_album_artist),
        (mhod::SORT_COMPOSER, &lt.sort_composer),
    ] {
        t.set(ty, opt(v));
    }
    if t.title().is_none() {
        let stem = lt.path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown");
        t.set(mhod::TITLE, stem);
    }
    t.set(mhod::FILETYPE, desc);
    t.compilation = lt.compilation;
    t.rating = lt.rating.min(100);
    t.date_modified = unix_to_mac(lt.file_mtime, tz);
    t.size = lt.file_size;
    t.duration_ms = lt.duration_ms;
    t.track_no = lt.track_no.unwrap_or(0);
    t.track_count = lt.track_count.unwrap_or(0);
    t.disc_no = lt.disc_no.unwrap_or(0);
    t.disc_count = lt.disc_count.unwrap_or(0);
    t.year = lt.year.unwrap_or(0);
    t.bitrate_kbps = lt.bitrate_kbps;
    t.sample_rate = lt.sample_rate;
    t.bpm = lt.bpm;
    t.play_count = lt.play_count;
    t.skip_count = lt.skip_count;
    t.last_played = unix_to_mac(lt.last_played, tz);
    t.last_skipped = unix_to_mac(lt.last_skipped, tz);
    t.date_added = unix_to_mac(lt.date_added, tz);
    t.bookmark_ms = lt.bookmark_ms;
    let (kind, podcast, special) = match lt.kind {
        MediaKind::Music => (MEDIA_KIND_AUDIO, false, false),
        MediaKind::Podcast => (MEDIA_KIND_PODCAST, true, true),
        MediaKind::Audiobook => (MEDIA_KIND_AUDIOBOOK, false, true),
    };
    t.media_kind = kind;
    t.podcast = podcast;
    t.skip_when_shuffling = special;
    t.remember_position = special;
    t
}

/// Comparable view of the metadata we write.
fn meta_eq(a: &Track, b: &Track) -> bool {
    a.strings.iter().filter(|(k, _)| **k != mhod::LOCATION).eq(b.strings.iter().filter(|(k, _)| **k != mhod::LOCATION))
        && a.compilation == b.compilation
        && a.rating == b.rating
        && a.duration_ms == b.duration_ms
        && (a.track_no, a.track_count, a.disc_no, a.disc_count, a.year) == (b.track_no, b.track_count, b.disc_no, b.disc_count, b.year)
        && (a.play_count, a.skip_count, a.last_played) == (b.play_count, b.skip_count, b.last_played)
        && a.media_kind == b.media_kind
}

/// Compute the operations to make the device match the selection.
pub fn plan_sync(db: &DeviceDb, tracks: &[LibraryTrack], remove_unselected: bool) -> SyncPlan {
    let tz = db.tz_offset();
    let mut plan = SyncPlan::default();
    let mut on_device: HashMap<u64, &Track> = db.tracks.iter().map(|t| (t.dbid, t)).collect();
    let mut seen = HashSet::new();
    for lt in tracks {
        if !seen.insert(lt.key) {
            continue;
        }
        let ext = lt.extension();
        if !IPOD_EXTENSIONS.contains(&ext.as_str()) {
            plan.skipped.push((lt.key, format!("format .{ext} not playable on iPod (needs transcoding)")));
            continue;
        }
        match on_device.remove(&lt.key) {
            None => {
                plan.bytes_to_copy += lt.file_size;
                plan.ops.push(SyncOp::Add { key: lt.key });
            }
            Some(dt) => {
                if dt.size != lt.file_size || dt.date_modified != unix_to_mac(lt.file_mtime, tz) {
                    plan.bytes_to_copy += lt.file_size;
                    plan.bytes_freed += dt.size;
                    plan.ops.push(SyncOp::Replace { key: lt.key, track_id: dt.id });
                } else if !meta_eq(&track_record(lt, tz, Some(dt)), dt) {
                    plan.ops.push(SyncOp::UpdateMeta { key: lt.key, track_id: dt.id });
                } else {
                    plan.unchanged += 1;
                }
            }
        }
    }
    if remove_unselected {
        let mut rest: Vec<&Track> = on_device.into_values().collect();
        rest.sort_by_key(|t| t.id);
        for t in rest {
            plan.bytes_freed += t.size;
            plan.ops.push(SyncOp::Remove { track_id: t.id, dbid: t.dbid });
        }
    }
    plan
}

/// Progress phases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Removing,
    Copying,
    WritingArtwork,
    WritingDatabase,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: Option<PathBuf>,
}

/// Options for [`apply_sync`].
pub struct SyncOptions<'a> {
    /// Supplies the hash58 key for classic / nano 3G/4G.
    pub hash58_key: Option<&'a dyn Hash58KeyProvider>,
    /// Test hook / override for the free-space query.
    pub free_space_override: Option<u64>,
    /// Extra bytes to keep free (DB + artwork slack).
    pub reserve_bytes: u64,
    /// Number of `Fnn` folders to create on a fresh device (default 20, or
    /// 50 for classic).
    pub music_folders: Option<usize>,
    /// Delete `Play Counts` / the device stats file / `OTGPlaylistInfo` before the
    /// DB write. Merge them into the library first!
    pub delete_device_stats: bool,
    /// Name for the master playlist on a fresh device.
    pub device_name: String,
    /// Decides whether the file of a device track (`dbid`, location) may be
    /// deleted (removals, replaced files): only files the caller's local
    /// record confirms it wrote. `None` = never delete a device file;
    /// removals of such tracks are skipped with a warning.
    pub may_delete: Option<&'a dyn Fn(u64, &str) -> bool>,
}

impl Default for SyncOptions<'_> {
    fn default() -> Self {
        SyncOptions {
            hash58_key: None,
            free_space_override: None,
            reserve_bytes: 4 << 20,
            music_folders: None,
            delete_device_stats: true,
            device_name: "iPod".into(),
            may_delete: None,
        }
    }
}

/// Cover-art provider: RGBA image for a library track.
pub type ArtworkFn<'a> = dyn FnMut(&LibraryTrack) -> Option<RgbaImage> + 'a;

/// Callbacks for [`apply_sync`].
#[derive(Default)]
pub struct SyncHooks<'a> {
    /// Cover art for a track (RGBA), for colour devices.
    pub artwork: Option<&'a mut ArtworkFn<'a>>,
    pub progress: Option<&'a mut dyn FnMut(&Progress)>,
    pub cancel: Option<&'a AtomicBool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub added: usize,
    pub replaced: usize,
    pub updated: usize,
    pub removed: usize,
    pub bytes_copied: u64,
    pub cancelled: bool,
    pub artwork_images: usize,
    /// Non-fatal problems (missing source file, …).
    pub warnings: Vec<String>,
    /// Files written: `(dbid, location, bytes)`.
    pub written: Vec<(u64, String, u64)>,
}

/// Whether `loc` is a music file location in the device layout:
/// `:iPod_Control:Music:Fnn:NAME.ext` (or the iOS control folder; `Fnn` = `F` +
/// 2–3 digits, `NAME` = letters, digits, `_`; 1–5 character extension;
/// ASCII case-insensitive). Anything else from a device database (`..`,
/// drive letters, UNC paths, extra levels) is refused.
pub fn valid_location(loc: &str) -> bool {
    let parts: Vec<&str> = loc.split(':').collect();
    if parts.len() != 5 || !parts[0].is_empty() {
        return false;
    }
    let ctl = parts[1].to_ascii_lowercase();
    let folder = parts[3].as_bytes();
    let Some((stem, ext)) = parts[4].rsplit_once('.') else { return false };
    crate::device::CONTROL_DIR_NAMES.iter().any(|c| c.eq_ignore_ascii_case(&ctl))
        && parts[2].eq_ignore_ascii_case("music")
        && (3..=4).contains(&folder.len())
        && folder[0].eq_ignore_ascii_case(&b'f')
        && folder[1..].iter().all(u8::is_ascii_digit)
        && !stem.is_empty()
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && (1..=5).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && !lime_safefs::is_reserved_name(parts[4])
}

/// `:iPod_Control:Music:F03:ABCD.mp3` → filesystem path under `root`;
/// `None` unless [`valid_location`].
pub fn location_to_path(root: &Path, loc: &str) -> Option<PathBuf> {
    if !valid_location(loc) {
        return None;
    }
    let mut p = root.to_path_buf();
    for part in loc.split(':').skip(1) {
        p.push(part);
    }
    Some(p)
}

/// The file of a device location, built from the device's own Music folder
/// (`None` unless [`valid_location`] and the control folder matches).
pub fn device_file(dev: &DeviceInfo, loc: &str) -> Option<PathBuf> {
    if !valid_location(loc) {
        return None;
    }
    let parts: Vec<&str> = loc.split(':').collect();
    let ctl = dev.control_dir.file_name()?.to_str()?;
    if !ctl.eq_ignore_ascii_case(parts[1]) {
        return None;
    }
    Some(dev.music_dir().join(parts[3]).join(parts[4]))
}

/// The device's Music folder as a [`lime_safefs::SafeRoot`], after checking
/// that neither it nor the control folder is a link.
pub fn music_root(dev: &DeviceInfo) -> std::io::Result<lime_safefs::SafeRoot> {
    check_device_dirs(dev)?;
    std::fs::create_dir_all(dev.music_dir())?;
    let root = lime_safefs::SafeRoot::open(&dev.root)?;
    root.check_dir(&dev.music_dir())?;
    lime_safefs::SafeRoot::open(&dev.music_dir())
}

/// Refuse a device whose control, database, Music or Artwork folder is a
/// link (junction / symlink) leading off the device.
pub fn check_device_dirs(dev: &DeviceInfo) -> std::io::Result<()> {
    let root = lime_safefs::SafeRoot::open(&dev.root)?;
    for d in [dev.control_dir.clone(), dev.db_dir(), dev.music_dir(), dev.artwork_dir()] {
        root.check(&d)?;
    }
    Ok(())
}

/// Metadata of the music file at `loc` (validated, never through a link).
pub fn device_file_metadata(dev: &DeviceInfo, loc: &str) -> Option<std::fs::Metadata> {
    let p = device_file(dev, loc)?;
    let root = lime_safefs::SafeRoot::open(&dev.music_dir()).ok()?;
    let p = root.check(&p).ok()?;
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_file())
}

/// Delete the music file at `loc`: only a valid location, only inside the
/// device's Music folder, never through a link. A missing file is `Ok`.
pub fn delete_device_file(dev: &DeviceInfo, loc: &str) -> std::io::Result<()> {
    let p = device_file(dev, loc)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("refusing to delete invalid device location {loc:?}")))?;
    let root = music_root(dev)?;
    match root.remove_file(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Filesystem path under `root` → colon location.
pub fn path_to_location(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut s = String::new();
    for c in rel.components() {
        s.push(':');
        s.push_str(c.as_os_str().to_str()?);
    }
    Some(s)
}

fn random_name(ext: &str) -> String {
    const CH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let n: String = (0..4).map(|_| CH[fastrand::usize(..CH.len())] as char).collect();
    if ext.is_empty() {
        n
    } else {
        format!("{n}.{ext}")
    }
}

/// Picks `Fnn` folders, spreading files evenly.
pub struct Placer {
    music: PathBuf,
    counts: BTreeMap<String, usize>,
}

impl Placer {
    /// Scan (or create `default_folders`) `Fnn` folders under `music`.
    pub fn new(music: &Path, default_folders: usize) -> std::io::Result<Self> {
        std::fs::create_dir_all(music)?;
        let mut counts = BTreeMap::new();
        for e in std::fs::read_dir(music)?.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let plain_dir = std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir() && !lime_safefs::is_reparse(&m));
            if plain_dir && n.len() >= 2 && n.starts_with(['F', 'f']) && n[1..].chars().all(|c| c.is_ascii_digit()) {
                let c = std::fs::read_dir(e.path()).map(|r| r.count()).unwrap_or(0);
                counts.insert(n, c);
            }
        }
        if counts.is_empty() {
            for i in 0..default_folders.max(1) {
                let n = format!("F{i:02}");
                std::fs::create_dir_all(music.join(&n))?;
                counts.insert(n, 0);
            }
        }
        Ok(Placer { music: music.to_path_buf(), counts })
    }

    /// A fresh random file name in the least used folder.
    pub fn next_path(&mut self, ext: &str) -> PathBuf {
        let (folder, _) = self.counts.iter().min_by_key(|(_, c)| **c).map(|(k, v)| (k.clone(), *v)).unwrap();
        *self.counts.get_mut(&folder).unwrap() += 1;
        let dir = self.music.join(&folder);
        loop {
            let p = dir.join(random_name(ext));
            if !p.exists() {
                return p;
            }
        }
    }
}

/// Number of `Fnn` music folders to create on a fresh device.
pub fn default_music_folders(dev: &DeviceInfo) -> usize {
    match dev.capabilities.family {
        DeviceFamily::Classic | DeviceFamily::Video => 50,
        DeviceFamily::Shuffle(_) => 3,
        _ => 20,
    }
}

/// Copy with progress and cancel; writes to a temp name then renames.
/// Returns `Ok(false)` when cancelled (nothing left behind).
pub fn copy_file(
    src: &Path,
    dst: &Path,
    on_bytes: &mut dyn FnMut(u64),
    cancel: Option<&AtomicBool>,
) -> std::io::Result<bool> {
    let tmp = dst.with_extension("lime-part");
    let res = (|| {
        let mut r = std::fs::File::open(src)?;
        let mut w = std::fs::File::create(&tmp)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Ok(false);
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            on_bytes(n as u64);
        }
        w.flush()?;
        Ok(true)
    })();
    match res {
        Ok(true) => {
            std::fs::rename(&tmp, dst)?;
            Ok(true)
        }
        other => {
            let _ = std::fs::remove_file(&tmp);
            other
        }
    }
}

/// Check the device can be written and has room for `plan`.
pub fn preflight(dev: &DeviceInfo, plan: &SyncPlan, opts: &SyncOptions) -> Result<(), Error> {
    match &dev.capabilities.writability {
        Writability::ReadOnly(why) => return Err(Error::Unsupported(why.clone())),
        Writability::NeedsHash58Key => {
            let ok = dev
                .firewire_guid
                .as_deref()
                .zip(opts.hash58_key)
                .is_some_and(|(g, p)| p.key_for_guid(g).is_some());
            if !ok {
                return Err(Error::Unsupported(
                    "this iPod needs a hash58-signed database; no key provider available".into(),
                ));
            }
        }
        Writability::ReadWrite => {}
    }
    let free = opts.free_space_override.or_else(|| crate::fsutil::disk_space(&dev.root).map(|s| s.0));
    if let Some(free) = free {
        let need = plan.net_bytes_needed() + opts.reserve_bytes;
        if need > free {
            return Err(Error::InsufficientSpace { needed: need, available: free });
        }
    }
    Ok(())
}

/// Execute `plan` against the device. `db` is the device database as read
/// (with Play Counts already merged); it is updated in place and written.
pub fn apply_sync(
    dev: &DeviceInfo,
    db: &mut DeviceDb,
    tracks: &[LibraryTrack],
    playlists: &[LibraryPlaylist],
    plan: &SyncPlan,
    opts: &SyncOptions,
    hooks: &mut SyncHooks,
) -> Result<SyncReport, Error> {
    preflight(dev, plan, opts)?;
    let music = music_root(dev)?;
    let tz = db.tz_offset();
    let mut report = SyncReport::default();
    let may_delete = |dbid: u64, loc: &str| opts.may_delete.is_some_and(|f| f(dbid, loc));
    let by_key: HashMap<u64, &LibraryTrack> = tracks.iter().map(|t| (t.key, t)).collect();
    let cancel = hooks.cancel;
    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let emit = |p: Progress, hooks: &mut SyncHooks| {
        if let Some(cb) = hooks.progress.as_mut() {
            cb(&p);
        }
    };

    // 1. removals
    let removes: Vec<(u32, u64)> =
        plan.ops.iter().filter_map(|o| if let SyncOp::Remove { track_id, dbid } = o { Some((*track_id, *dbid)) } else { None }).collect();
    for (i, (id, dbid)) in removes.iter().enumerate() {
        emit(
            Progress { phase: Phase::Removing, files_done: i, files_total: removes.len(), bytes_done: 0, bytes_total: 0, current: None },
            hooks,
        );
        let loc = db.track(*id).and_then(|t| t.location()).map(str::to_string);
        if let Some(loc) = &loc {
            if !may_delete(*dbid, loc) {
                report.warnings.push(format!("kept {loc}: not confirmed as written by Lime"));
                continue;
            }
            if let Err(e) = delete_device_file(dev, loc) {
                report.warnings.push(format!("could not delete {loc}: {e}"));
                continue;
            }
        }
        if db.remove_track(*id).is_some() {
            report.removed += 1;
        }
    }

    // 2. copies
    let copies: Vec<(u64, Option<u32>)> = plan
        .ops
        .iter()
        .filter_map(|o| match o {
            SyncOp::Add { key } => Some((*key, None)),
            SyncOp::Replace { key, track_id } => Some((*key, Some(*track_id))),
            _ => None,
        })
        .collect();
    let default_folders = opts.music_folders.unwrap_or_else(|| default_music_folders(dev));
    let mut placer = Placer::new(&dev.music_dir(), default_folders)?;
    let bytes_total: u64 = copies.iter().filter_map(|(k, _)| by_key.get(k)).map(|t| t.file_size).sum();
    let mut bytes_done = 0u64;
    for (i, (key, replace)) in copies.iter().enumerate() {
        if is_cancelled() {
            report.cancelled = true;
            break;
        }
        let Some(lt) = by_key.get(key) else { continue };
        emit(
            Progress {
                phase: Phase::Copying,
                files_done: i,
                files_total: copies.len(),
                bytes_done,
                bytes_total,
                current: Some(lt.path.clone()),
            },
            hooks,
        );
        let dst = placer.next_path(&lt.extension());
        let mut copied = 0u64;
        let ok = match music.copy_into(&lt.path, &dst, &mut |n| copied += n, cancel) {
            Ok(ok) => ok,
            Err(e) => {
                report.warnings.push(format!("copy failed for {}: {e}", lt.path.display()));
                continue;
            }
        };
        if !ok {
            report.cancelled = true;
            break;
        }
        bytes_done += copied;
        report.bytes_copied += copied;
        let loc = path_to_location(&dev.root, &dst).ok_or_else(|| Error::Format("bad device path".into()))?;
        report.written.push((*key, loc.clone(), copied));
        match replace {
            Some(old_id) => {
                if let Some(t) = db.track_mut(*old_id) {
                    if let Some(old) = t.location().map(str::to_string) {
                        if may_delete(t.dbid, &old) {
                            if let Err(e) = delete_device_file(dev, &old) {
                                report.warnings.push(format!("could not delete {old}: {e}"));
                            }
                        } else {
                            report.warnings.push(format!("kept the old file {old}: not confirmed as written by Lime"));
                        }
                    }

                    let mut nt = track_record(lt, tz, Some(t));
                    crate::audioinfo::apply(&mut nt, &crate::audioinfo::analyze(&lt.path));
                    nt.set(mhod::LOCATION, loc);
                    nt.id = *old_id;
                    *t = nt;
                }
                report.replaced += 1;
            }
            None => {
                let mut nt = track_record(lt, tz, None);
                crate::audioinfo::apply(&mut nt, &crate::audioinfo::analyze(&lt.path));
                nt.set(mhod::LOCATION, loc);
                db.add_track(nt);
                report.added += 1;
            }
        }
    }

    // 3. metadata updates (only for tracks still on the device)
    for op in &plan.ops {
        if let SyncOp::UpdateMeta { key, track_id } = op {
            if let (Some(lt), Some(t)) = (by_key.get(key), db.track_mut(*track_id)) {
                let loc = t.location().map(str::to_string);
                let id = t.id;
                let mut nt = track_record(lt, tz, Some(t));
                nt.id = id;
                if let Some(l) = loc {
                    nt.set(mhod::LOCATION, l);
                }
                *t = nt;
                report.updated += 1;
            }
        }
    }

    finish_sync(dev, db, tracks, playlists, opts, hooks, &mut report, bytes_done, bytes_total)?;
    Ok(report)
}

/// The last steps of a sync, for callers that place the files themselves:
/// order the device tracks like `tracks`, renumber, rebuild the master and
/// the given playlists, write artwork (via `hooks.artwork`, keyed by the
/// `tracks` entry with the same `key`), delete the device play statistics
/// (if `opts.delete_device_stats`), sign and write the device database and, for a
/// shuffle, the shuffle database.
#[allow(clippy::too_many_arguments)]
pub fn finish_sync(
    dev: &DeviceInfo,
    db: &mut DeviceDb,
    tracks: &[LibraryTrack],
    playlists: &[LibraryPlaylist],
    opts: &SyncOptions,
    hooks: &mut SyncHooks,
    report: &mut SyncReport,
    bytes_done: u64,
    bytes_total: u64,
) -> Result<(), Error> {
    check_device_dirs(dev)?;
    let tz = db.tz_offset();
    let by_key: HashMap<u64, &LibraryTrack> = tracks.iter().map(|t| (t.key, t)).collect();
    let emit = |p: Progress, hooks: &mut SyncHooks| {
        if let Some(cb) = hooks.progress.as_mut() {
            cb(&p);
        }
    };
    // 4. order tracks like the selection, renumber, rebuild playlists
    let order: HashMap<u64, usize> = tracks.iter().enumerate().map(|(i, t)| (t.key, i)).collect();
    db.tracks.sort_by_key(|t| order.get(&t.dbid).copied().unwrap_or(usize::MAX));
    db.renumber();
    db.rebuild_master();
    if db.playlists[0].name.is_empty() {
        db.playlists[0].name = opts.device_name.clone();
    }
    let id_of: HashMap<u64, (u32, u32)> = db.tracks.iter().map(|t| (t.dbid, (t.id, t.date_added))).collect();
    let mut new_pls = vec![db.playlists[0].clone()];
    for lp in playlists {
        let mut p = db.playlists.iter().find(|p| p.dbid == lp.key && !p.master).cloned().unwrap_or_else(|| {
            let mut p = Playlist::new(&lp.name, lp.key);
            p.created = unix_to_mac(now_unix(), tz);
            p
        });
        p.name = lp.name.clone();
        p.items = lp
            .track_keys
            .iter()
            .filter_map(|k| id_of.get(k))
            .map(|(id, added)| PlaylistItem { track_id: *id, added: *added })
            .collect();
        new_pls.push(p);
    }
    let podcast_ids: Vec<PlaylistItem> = db
        .tracks
        .iter()
        .filter(|t| t.podcast)
        .map(|t| PlaylistItem { track_id: t.id, added: t.date_added })
        .collect();
    if !podcast_ids.is_empty() {
        let mut p = db.playlists.iter().find(|p| p.podcast).cloned().unwrap_or_else(|| {
            let mut p = Playlist::new("Podcasts", fastrand::u64(1..));
            p.podcast = true;
            p
        });
        p.items = podcast_ids;
        new_pls.push(p);
    }
    db.playlists = new_pls;

    // 5. artwork
    let caps = &dev.capabilities;
    let formats = caps.cover_art_formats();
    if !formats.is_empty() && caps.shuffle_db.is_none() && hooks.artwork.is_some() {
        {
            emit(
                Progress { phase: Phase::WritingArtwork, files_done: 0, files_total: 0, bytes_done, bytes_total, current: None },
                hooks,
            );
            let art = hooks.artwork.as_mut().unwrap();
            let mut entries = Vec::new();
            for t in &db.tracks {
                if let Some(lt) = by_key.get(&t.dbid) {
                    if let Some(img) = art(lt) {
                        entries.push(ArtworkEntry { track_dbid: t.dbid, image: img });
                    }
                }
            }
            let refs = write_artwork_db(&dev.artwork_dir(), &formats, &entries, caps.max_thumb_file_size)?;
            let by_dbid: HashMap<u64, _> = refs.iter().map(|r| (r.track_dbid, *r)).collect();
            for t in &mut db.tracks {
                match by_dbid.get(&t.dbid) {
                    Some(r) => {
                        t.artwork_id = r.image_id;
                        t.artwork_count = 1;
                        t.artwork_size = r.source_size;
                    }
                    None => {
                        t.artwork_id = 0;
                        t.artwork_count = 0;
                        t.artwork_size = 0;
                    }
                }
            }
            report.artwork_images = refs.len();
        }
    }

    // 6. database
    emit(
        Progress { phase: Phase::WritingDatabase, files_done: 0, files_total: 0, bytes_done, bytes_total, current: None },
        hooks,
    );
    let db_dir = dev.db_dir();
    std::fs::create_dir_all(&db_dir)?;
    if opts.delete_device_stats {
        crate::playcounts::delete_device_stats(&db_dir)?;
    }
    write_device_db(dev, db, opts.hash58_key)?;

    // 7. shuffle database
    if let Some(fmt) = caps.shuffle_db {
        let sd_tracks: Vec<SdTrack> = db.tracks.iter().map(sd_track).collect();
        let bytes = match fmt {
            ShuffleDbFormat::Old => shuffledb::build_old(&sd_tracks, 0x010800),
            ShuffleDbFormat::New => {
                let index: HashMap<u32, u32> = db.tracks.iter().enumerate().map(|(i, t)| (t.id, i as u32)).collect();
                let pls: Vec<SdPlaylist> = db
                    .playlists
                    .iter()
                    .enumerate()
                    .map(|(i, p)| SdPlaylist {
                        kind: if i == 0 {
                            SdPlaylistKind::Master
                        } else if p.podcast {
                            SdPlaylistKind::Podcasts
                        } else {
                            SdPlaylistKind::Normal
                        },
                        dbid: p.dbid,
                        tracks: p.items.iter().filter_map(|it| index.get(&it.track_id).copied()).collect(),
                    })
                    .collect();
                shuffledb::build_new(&sd_tracks, &pls, false)
            }
        };
        crate::fsutil::write_atomic(&db_dir.join(crate::names::SHUFFLE_DB_FILE), &bytes)?;
    }
    emit(Progress { phase: Phase::Done, files_done: 0, files_total: 0, bytes_done, bytes_total, current: None }, hooks);
    Ok(())
}

fn sd_track(t: &Track) -> SdTrack {
    let path = t.location().unwrap_or("").replace(':', "/");
    let ext = path.rsplit('.').next().unwrap_or("");
    SdTrack {
        file_type: SdFileType::from_extension(ext).unwrap_or(SdFileType::Mp3),
        path,
        duration_ms: t.duration_ms,
        start_ms: t.start_ms,
        bookmark_ms: t.bookmark_ms,
        volume: t.volume.clamp(-100, 100),
        skip_when_shuffling: t.skip_when_shuffling,
        remember_position: t.remember_position,
        gapless_album: false,
        track_no: t.track_no.min(u16::MAX as u32) as u16,
        disc_no: t.disc_no.min(u16::MAX as u32) as u16,
        album_id: 0,
        artist_id: 0,
        dbid: t.dbid,
        podcast: t.podcast,
        audiobook: t.media_kind == MEDIA_KIND_AUDIOBOOK,
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Serialize, sign for the device and atomically replace its device database.
pub fn write_device_db(dev: &DeviceInfo, db: &DeviceDb, hash58: Option<&dyn Hash58KeyProvider>) -> Result<(), Error> {
    let caps = &dev.capabilities;
    if let Writability::ReadOnly(why) = &caps.writability {
        return Err(Error::Unsupported(why.clone()));
    }
    let mut bytes = db.serialize(&WriteOptions { utf8: caps.utf8_db, podcast_section: caps.podcasts });
    sign_for_device(&mut bytes, caps, dev.firewire_guid.as_deref(), hash58)?;
    crate::fsutil::write_atomic(&dev.db_path(), &bytes)?;
    Ok(())
}

/// Read the device's database, or start an empty one if none exists.
pub fn read_device_db(dev: &DeviceInfo, name: &str) -> Result<DeviceDb, Error> {
    let p = dev.db_path();
    if p.exists() {
        DeviceDb::read_file(&p)
    } else {
        Ok(DeviceDb::new(name))
    }
}
