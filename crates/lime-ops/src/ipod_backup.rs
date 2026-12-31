//! iPod database backups, taken before every sync and restorable later.
//!
//! Before Lime writes anything to an iPod, the database files (every plain
//! file in `iPod_Control/iTunes`, plus `iPod_Control/Artwork/ArtworkDB`) are
//! copied to `<root>/ipod-<device id>/<timestamp>/` (normally
//! [`default_root`]). Every copy is read back and checked
//! (size and SHA-1) before the backup's `backup.json` is written; a backup
//! without it is incomplete and ignored. The last [`KEEP`] backups per device
//! are kept. A sync whose backup fails does not start.
//!
//! [`restore`] only writes database files back (after verifying the backup
//! and taking a fresh backup of the current state); music files are never
//! touched.

use crate::ipod::device_key;
use lime_ipod::DeviceInfo;
use lime_safefs::SafeRoot;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Backups kept per device.
pub const KEEP: usize = 10;
/// Manifest written last into each backup folder.
pub const MANIFEST: &str = "backup.json";
/// Files larger than this in the database folder are not database files.
const MAX_FILE: u64 = 512 << 20;
/// Database files removed from the device on restore when the backup does
/// not contain them (they would describe a different database).
const STALE_ON_RESTORE: &[&str] = &["iTunesCDB", "iTunesSD", "Play Counts", "iTunesStats", "OTGPlaylistInfo", crate::ipod::MANIFEST_NAME];

/// `ipod-backups` in `%LOCALAPPDATA%\Lime` on Windows. Elsewhere in the
/// data folder ([`lime_db::paths::roaming_dir`]), not the cache folder:
/// macOS and Linux desktops may empty caches on their own.
pub fn default_root() -> Option<PathBuf> {
    let dir = if cfg!(windows) { lime_db::paths::local_dir() } else { lime_db::paths::roaming_dir() };
    dir.map(|d| d.join("ipod-backups"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFile {
    /// `iTunes/<name>` or `Artwork/ArtworkDB`.
    pub rel: String,
    pub size: u64,
    /// SHA-1, lower-case hex.
    pub sha1: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupInfo {
    pub version: u32,
    pub device_key: String,
    pub device_name: String,
    pub created_unix: i64,
    /// Songs in the backed-up iTunesDB (`None` when it has none or it
    /// could not be read).
    pub song_count: Option<usize>,
    /// Why it was taken ("sync", "before restore").
    pub reason: String,
    pub files: Vec<BackupFile>,
    /// The backup folder.
    #[serde(skip)]
    pub dir: PathBuf,
}

impl BackupInfo {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Files written to the device.
    pub restored: Vec<String>,
    /// Database files removed from the device because the backup did not
    /// have them.
    pub removed: Vec<String>,
    /// Backup of the state before the restore (`None` if there was nothing
    /// to back up).
    pub safety_backup: Option<BackupInfo>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha1_hex(data: &[u8]) -> String {
    hex(&lime_ipod::sha1::sha1(data))
}

fn device_dir(root: &Path, dev: &DeviceInfo) -> PathBuf {
    root.join(format!("ipod-{}", lime_safefs::fnv_hex(&device_key(dev))))
}

/// `YYYYMMDD-HHMMSS` (UTC) for `unix`.
fn stamp(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn not_link(p: &Path) -> io::Result<std::fs::Metadata> {
    let m = std::fs::symlink_metadata(p)?;
    if lime_safefs::is_reparse(&m) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is a link", p.display())));
    }
    Ok(m)
}

/// The device's database files as `(rel, path)`.
fn source_files(dev: &DeviceInfo) -> io::Result<Vec<(String, PathBuf)>> {
    lime_ipod::sync::check_device_dirs(dev)?;
    let mut out = Vec::new();
    match std::fs::read_dir(dev.db_dir()) {
        Ok(rd) => {
            for e in rd {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || lime_safefs::check_component(&name).is_err() {
                    continue;
                }
                let m = match not_link(&e.path()) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if m.is_file() && m.len() <= MAX_FILE {
                    out.push((format!("iTunes/{name}"), e.path()));
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let art = dev.artwork_dir().join("ArtworkDB");
    if let Ok(m) = not_link(&art) {
        if m.is_file() && m.len() <= MAX_FILE {
            out.push(("Artwork/ArtworkDB".into(), art));
        }
    }
    out.sort();
    Ok(out)
}

/// Where `rel` lives on the device.
fn device_path(dev: &DeviceInfo, rel: &str) -> Option<PathBuf> {
    let (dir, name) = rel.split_once('/')?;
    lime_safefs::check_component(name).ok()?;
    match dir {
        "iTunes" if !name.starts_with('.') => Some(dev.db_dir().join(name)),
        "Artwork" if name == "ArtworkDB" => Some(dev.artwork_dir().join(name)),
        _ => None,
    }
}

fn song_count(itunesdb: Option<&[u8]>) -> Option<usize> {
    lime_ipod::DeviceDb::parse(itunesdb?).ok().map(|d| d.tracks.len())
}

fn read_manifest(dir: &Path) -> Option<BackupInfo> {
    let b = std::fs::read(dir.join(MANIFEST)).ok()?;
    let mut info: BackupInfo = serde_json::from_slice(&b).ok()?;
    if info.files.iter().any(|f| lime_safefs::validate_rel(&f.rel).is_err()) {
        return None;
    }
    info.dir = dir.to_path_buf();
    Some(info)
}

/// Complete backups of `dev`, newest first.
pub fn list_backups(root: &Path, dev: &DeviceInfo) -> Vec<BackupInfo> {
    let key = device_key(dev);
    let mut v: Vec<BackupInfo> = std::fs::read_dir(device_dir(root, dev))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| read_manifest(&e.path()))
        .filter(|b| b.device_key == key)
        .collect();
    v.sort_by(|a, b| b.created_unix.cmp(&a.created_unix).then_with(|| b.dir.cmp(&a.dir)));
    v
}

/// Check every file of `b` (size and SHA-1).
pub fn verify(b: &BackupInfo) -> io::Result<()> {
    for f in &b.files {
        let p = b.dir.join(&f.rel);
        not_link(&p)?;
        let data = std::fs::read(&p)?;
        if data.len() as u64 != f.size || sha1_hex(&data) != f.sha1 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the backup copy of {} does not match its checksum", f.rel)));
        }
    }
    Ok(())
}

/// Back up the database files of `dev` into `root`. Returns `None` when the
/// device has no database files yet. When they are identical to the newest
/// backup, that backup is returned and no new one is made.
pub fn backup_device(root: &Path, dev: &DeviceInfo, reason: &str) -> io::Result<Option<BackupInfo>> {
    if root.as_os_str().is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no backup folder"));
    }
    let sources = source_files(dev)?;
    if sources.is_empty() {
        return Ok(None);
    }
    let mut files = Vec::with_capacity(sources.len());
    let mut data = Vec::with_capacity(sources.len());
    for (rel, p) in &sources {
        let b = std::fs::read(p)?;
        files.push(BackupFile { rel: rel.clone(), size: b.len() as u64, sha1: sha1_hex(&b) });
        data.push(b);
    }
    if let Some(last) = list_backups(root, dev).into_iter().next() {
        if last.files == files && verify(&last).is_ok() {
            return Ok(Some(last));
        }
    }
    std::fs::create_dir_all(root)?;
    let safe = SafeRoot::open(root)?;
    let ddir = device_dir(root, dev);
    safe.create_dir_all(&ddir)?;
    let now = lime_db::now_unix();
    let base = stamp(now);
    let mut dir = ddir.join(&base);
    let mut n = 2;
    while std::fs::symlink_metadata(&dir).is_ok() {
        dir = ddir.join(format!("{base}-{n}"));
        n += 1;
    }
    safe.create_dir_all(&dir)?;
    let itunesdb = files.iter().position(|f| f.rel == "iTunes/iTunesDB").map(|i| data[i].as_slice());
    let info = BackupInfo {
        version: 1,
        device_key: device_key(dev),
        device_name: dev.display_name(),
        created_unix: now,
        song_count: song_count(itunesdb),
        reason: reason.into(),
        files,
        dir: dir.clone(),
    };
    let res = (|| -> io::Result<()> {
        for (f, b) in info.files.iter().zip(&data) {
            safe.write_atomic(&safe.join_rel(&format!("{}/{}", rel_of(root, &dir)?, f.rel))?, b)?;
        }
        verify(&info)?;
        let json = serde_json::to_vec_pretty(&info).map_err(io::Error::other)?;
        safe.write_atomic(&dir.join(MANIFEST), &json)
    })();
    if let Err(e) = res {
        remove_backup_dir(&safe, &info);
        return Err(e);
    }
    prune(root, dev);
    Ok(Some(info))
}

/// `dir` relative to `root`, `/`-separated.
fn rel_of(root: &Path, dir: &Path) -> io::Result<String> {
    let r = dir.strip_prefix(root).map_err(|_| io::Error::other("backup folder outside the backup root"))?;
    Ok(r.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

/// Delete the files a backup lists, its manifest and its (then empty)
/// folders. Nothing else is deleted.
fn remove_backup_dir(safe: &SafeRoot, b: &BackupInfo) {
    for f in &b.files {
        let _ = safe.remove_file(&b.dir.join(&f.rel));
    }
    let _ = safe.remove_file(&b.dir.join(MANIFEST));
    for sub in ["iTunes", "Artwork"] {
        let _ = safe.remove_empty_dir(&b.dir.join(sub));
    }
    let _ = safe.remove_empty_dir(&b.dir);
}

/// Keep the newest [`KEEP`] backups of `dev`.
fn prune(root: &Path, dev: &DeviceInfo) {
    let Ok(safe) = SafeRoot::open(root) else { return };
    for old in list_backups(root, dev).iter().skip(KEEP) {
        remove_backup_dir(&safe, old);
    }
}

/// Backup before a sync: the error is the message shown to the user.
pub fn backup_before_sync(root: &Path, dev: &DeviceInfo) -> crate::Result<Option<BackupInfo>> {
    backup_device(root, dev, "sync").map_err(|e| {
        crate::Error::Other(format!(
            "Lime could not back up the iPod's database, so the sync did not start and nothing was written to the iPod.

Backup folder: {}
{e}",
            root.display()
        ))
    })
}

/// Restore backup `b` onto `dev`: verify the backup, back up the current
/// database files, remove database files the backup does not have
/// ([`STALE_ON_RESTORE`]), and write the backed-up files. Music files are
/// never touched.
pub fn restore(root: &Path, dev: &DeviceInfo, b: &BackupInfo) -> crate::Result<RestoreReport> {
    if let lime_ipod::Writability::ReadOnly(why) = &dev.capabilities.writability {
        return Err(crate::Error::Other(format!("{} is read-only: {why}", dev.display_name())));
    }
    if b.device_key != device_key(dev) {
        return Err(crate::Error::Other("This backup belongs to a different iPod.".into()));
    }
    let targets: Vec<(&BackupFile, PathBuf)> = b
        .files
        .iter()
        .map(|f| device_path(dev, &f.rel).map(|p| (f, p)).ok_or_else(|| crate::Error::Other(format!("unexpected file in the backup: {}", f.rel))))
        .collect::<crate::Result<_>>()?;
    verify(b).map_err(|e| crate::Error::Other(format!("The backup is damaged, nothing was restored.\n\n{e}")))?;
    let safety = backup_device(root, dev, "before restore")
        .map_err(|e| crate::Error::Other(format!("Lime could not back up the iPod's current database, so nothing was restored.\n\n{e}")))?;
    lime_ipod::sync::check_device_dirs(dev)?;
    let safe = SafeRoot::open(&dev.root)?;
    let mut rep = RestoreReport { safety_backup: safety, ..Default::default() };
    for name in STALE_ON_RESTORE {
        let rel = format!("iTunes/{name}");
        if b.files.iter().any(|f| f.rel == rel) {
            continue;
        }
        let p = dev.db_dir().join(name);
        if std::fs::symlink_metadata(&p).is_ok() {
            safe.remove_file(&p)?;
            rep.removed.push(rel);
        }
    }
    for (f, dest) in targets {
        let data = std::fs::read(b.dir.join(&f.rel))?;
        if sha1_hex(&data) != f.sha1 {
            return Err(crate::Error::Other(format!("the backup copy of {} changed while restoring", f.rel)));
        }
        safe.write_atomic(&dest, &data)?;
        rep.restored.push(f.rel.clone());
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path) -> DeviceInfo {
        std::fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
        std::fs::write(root.join("iPod_Control/Device/SysInfo"), "iPodFamily: 11\nModelNumStr: xA623\nFirewireGuid: 0x000A27001A2B3C4D\n").unwrap();
        lime_ipod::device::probe_with(root, false).unwrap()
    }

    fn write_db(dev: &DeviceInfo, tracks: usize) -> Vec<u8> {
        let mut db = lime_ipod::DeviceDb::new("Test");
        for i in 0..tracks {
            let mut t = lime_ipod::Track { dbid: 1000 + i as u64, ..Default::default() };
            t.set(lime_ipod::devicedb::mhod::TITLE, format!("Song {i}"));
            db.add_track(t);
        }
        let bytes = db.serialize(&lime_ipod::WriteOptions::default());
        std::fs::create_dir_all(dev.db_dir()).unwrap();
        std::fs::write(dev.db_path(), &bytes).unwrap();
        bytes
    }

    #[test]
    fn stamp_format() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_000_000), "20261118-110640");
    }

    #[test]
    fn backup_dedupe_restore_and_prune() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = fake(&tmp.path().join("ipod"));
        let root = tmp.path().join("backups");
        assert!(backup_device(&root, &dev, "sync").unwrap().is_none(), "nothing to back up yet");

        let v1 = write_db(&dev, 3);
        std::fs::write(dev.db_dir().join("Play Counts"), b"pc").unwrap();
        std::fs::create_dir_all(dev.artwork_dir()).unwrap();
        std::fs::write(dev.artwork_dir().join("ArtworkDB"), b"art1").unwrap();
        std::fs::write(dev.artwork_dir().join("F1_1.ithmb"), b"pixels").unwrap();
        std::fs::create_dir_all(dev.music_dir().join("F00")).unwrap();
        std::fs::write(dev.music_dir().join("F00/ABCD.m4a"), b"music").unwrap();
        let b1 = backup_device(&root, &dev, "sync").unwrap().unwrap();
        assert_eq!(b1.song_count, Some(3));
        let rels: Vec<&str> = b1.files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["Artwork/ArtworkDB", "iTunes/Play Counts", "iTunes/iTunesDB"]);
        assert_eq!(std::fs::read(b1.dir.join("iTunes/iTunesDB")).unwrap(), v1);
        verify(&b1).unwrap();

        // Same files: no new backup.
        let again = backup_device(&root, &dev, "sync").unwrap().unwrap();
        assert_eq!(again.dir, b1.dir);
        assert_eq!(list_backups(&root, &dev).len(), 1);

        // The device changes (new database, Play Counts consumed, a CDB appears).
        write_db(&dev, 5);
        std::fs::remove_file(dev.db_dir().join("Play Counts")).unwrap();
        std::fs::write(dev.db_dir().join("iTunesCDB"), b"cdb").unwrap();
        std::fs::write(dev.artwork_dir().join("ArtworkDB"), b"art2").unwrap();

        let rep = restore(&root, &dev, &b1).unwrap();
        assert_eq!(std::fs::read(dev.db_path()).unwrap(), v1);
        assert_eq!(std::fs::read(dev.db_dir().join("Play Counts")).unwrap(), b"pc");
        assert_eq!(std::fs::read(dev.artwork_dir().join("ArtworkDB")).unwrap(), b"art1");
        assert!(!dev.db_dir().join("iTunesCDB").exists());
        assert_eq!(rep.removed, ["iTunes/iTunesCDB"]);
        assert_eq!(rep.restored.len(), 3);
        // Music and artwork image files untouched.
        assert_eq!(std::fs::read(dev.music_dir().join("F00/ABCD.m4a")).unwrap(), b"music");
        assert_eq!(std::fs::read(dev.artwork_dir().join("F1_1.ithmb")).unwrap(), b"pixels");
        // The pre-restore state was backed up and can be restored too.
        let safety = rep.safety_backup.unwrap();
        assert_eq!(safety.song_count, Some(5));
        assert_eq!(safety.reason, "before restore");
        let list = list_backups(&root, &dev);
        assert_eq!(list.len(), 2);

        // A damaged backup is refused before anything is written.
        std::fs::write(b1.dir.join("iTunes/iTunesDB"), b"garbage").unwrap();
        assert!(restore(&root, &dev, &b1).is_err());
        assert_eq!(std::fs::read(dev.db_path()).unwrap(), v1);

        // Rotation keeps the newest KEEP.
        for i in 0..KEEP + 3 {
            std::fs::write(dev.db_dir().join("iTunesPrefs"), format!("p{i}")).unwrap();
            backup_device(&root, &dev, "sync").unwrap().unwrap();
        }
        assert_eq!(list_backups(&root, &dev).len(), KEEP);
    }

    #[test]
    fn other_device_backup_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = fake(&tmp.path().join("ipod"));
        let root = tmp.path().join("backups");
        write_db(&dev, 1);
        let mut b = backup_device(&root, &dev, "sync").unwrap().unwrap();
        b.device_key = "ipod:OTHER".into();
        assert!(restore(&root, &dev, &b).is_err());
    }
}
