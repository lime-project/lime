//! Per-user data locations and the one-time move from the folders used
//! before the app was renamed (aMuse → Lime).
//!
//! * [`roaming_dir`] (`%APPDATA%\Lime` on Windows): library.db,
//!   settings.json, miniplayer.json and other data to keep.
//! * [`local_dir`] (`%LOCALAPPDATA%\Lime` on Windows): caches (album art,
//!   transcodes).
//!
//! The move from aMuse only ever happens on Windows.
//!
//! [`migrate_legacy`] runs at start-up in the GUI, before
//! anything opens these folders:
//!
//! * Roaming data is **copied** (the old folder stays as a backup). SQLite
//!   databases are snapshotted with `VACUUM INTO` from a read-only
//!   connection, which folds in the `-wal` file and gives a consistent copy;
//!   if that fails the database and its `-wal` are copied as files (never
//!   the `-shm`, SQLite rebuilds it). Every copied database must pass
//!   `PRAGMA quick_check`. The copy is built in a temporary sibling folder
//!   and renamed into place, so a crash never leaves a half-copied `Lime`.
//!   A marker in the old folder ([`LEGACY_MARKER`]) makes this happen once.
//! * Caches are renamed (same parent folder, so same volume); if the rename
//!   fails (files in use) they are copied instead.

use std::io;
use std::path::{Path, PathBuf};

/// Folder name under `%APPDATA%` / `%LOCALAPPDATA%`.
pub const APP_DIR: &str = "Lime";
/// Folder name used before the rename.
pub const LEGACY_APP_DIR: &str = "aMuse";
/// Written into a migrated `Lime` folder.
pub const MARKER: &str = ".migrated-from-aMuse";
/// Written into the old folder once it has been copied.
pub const LEGACY_MARKER: &str = "MIGRATED-TO-LIME.txt";

/// Library, settings and other data to keep:
/// * Windows: `%APPDATA%\Lime`
/// * macOS: `~/Library/Application Support/Lime`
/// * Linux and others: `$XDG_DATA_HOME/lime` (`~/.local/share/lime`)
pub fn roaming_dir() -> Option<PathBuf> {
    platform_dir(false)
}

/// Caches (album art, transcodes) that can be rebuilt:
/// * Windows: `%LOCALAPPDATA%\Lime`
/// * macOS: `~/Library/Caches/Lime`
/// * Linux and others: `$XDG_CACHE_HOME/lime` (`~/.cache/lime`)
pub fn local_dir() -> Option<PathBuf> {
    platform_dir(true)
}

#[cfg(windows)]
fn platform_dir(cache: bool) -> Option<PathBuf> {
    let var = if cache { "LOCALAPPDATA" } else { "APPDATA" };
    std::env::var_os(var).map(|a| PathBuf::from(a).join(APP_DIR))
}

#[cfg(target_os = "macos")]
fn platform_dir(cache: bool) -> Option<PathBuf> {
    let home = home_dir()?;
    let base = if cache { home.join("Library/Caches") } else { home.join("Library/Application Support") };
    Some(base.join(APP_DIR))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_dir(cache: bool) -> Option<PathBuf> {
    let (var, fallback) = if cache { ("XDG_CACHE_HOME", ".cache") } else { ("XDG_DATA_HOME", ".local/share") };
    // The XDG spec ignores relative values.
    let base = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home_dir().map(|h| h.join(fallback)))?;
    Some(base.join(APP_DIR.to_lowercase()))
}

#[cfg(not(windows))]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do (already migrated, or no old data).
    NotNeeded,
    /// Old folder copied; it is left in place.
    Copied { files: usize, bytes: u64 },
    /// Old folder renamed.
    Moved,
}

#[derive(Debug)]
pub struct MigrationReport {
    pub roaming: io::Result<Outcome>,
    pub local: io::Result<Outcome>,
}

/// True when the roaming data still has to be migrated.
pub fn migration_pending() -> bool {
    std::env::var_os("APPDATA").is_some_and(|a| roaming_pending(Path::new(&a)))
}

/// Migrate `%APPDATA%\aMuse` and `%LOCALAPPDATA%\aMuse` (see module docs).
pub fn migrate_legacy() -> MigrationReport {
    let roaming = match std::env::var_os("APPDATA") {
        Some(a) => migrate_roaming(Path::new(&a)),
        None => Ok(Outcome::NotNeeded),
    };
    let local = match std::env::var_os("LOCALAPPDATA") {
        Some(a) => migrate_local(Path::new(&a)),
        None => Ok(Outcome::NotNeeded),
    };
    MigrationReport { roaming, local }
}

fn roaming_pending(base: &Path) -> bool {
    let old = base.join(LEGACY_APP_DIR);
    !base.join(APP_DIR).exists() && old.is_dir() && !old.join(LEGACY_MARKER).exists()
}

/// Copy `base\aMuse` to `base\Lime` (roaming data: library, settings).
pub fn migrate_roaming(base: &Path) -> io::Result<Outcome> {
    if !roaming_pending(base) {
        return Ok(Outcome::NotNeeded);
    }
    let old = base.join(LEGACY_APP_DIR);
    let new = base.join(APP_DIR);
    let (files, bytes) = match copy_via_tmp(base, &old, &new, true)? {
        Some(n) => n,
        None => return Ok(Outcome::NotNeeded), // another process finished first
    };
    let _ = std::fs::write(
        old.join(LEGACY_MARKER),
        format!(
            "This folder was copied to {} by Lime (formerly aMuse) and is no longer used.\r\n\
             It is kept as a backup; you may delete it once Lime works as expected.\r\n",
            new.display()
        ),
    );
    Ok(Outcome::Copied { files, bytes })
}

/// Move `base\aMuse` to `base\Lime` (caches), copying if the rename fails.
pub fn migrate_local(base: &Path) -> io::Result<Outcome> {
    let old = base.join(LEGACY_APP_DIR);
    let new = base.join(APP_DIR);
    if new.exists() || !old.is_dir() || old.join(LEGACY_MARKER).exists() {
        return Ok(Outcome::NotNeeded);
    }
    if std::fs::rename(&old, &new).is_ok() {
        let _ = std::fs::write(new.join(MARKER), format!("moved from {}\r\n", old.display()));
        return Ok(Outcome::Moved);
    }
    let Some((files, bytes)) = copy_via_tmp(base, &old, &new, false)? else { return Ok(Outcome::NotNeeded) };
    let _ = std::fs::write(old.join(LEGACY_MARKER), format!("This folder was copied to {} by Lime and is no longer used.\r\n", new.display()));
    Ok(Outcome::Copied { files, bytes })
}

/// Copy `old` into a temporary sibling, then rename it to `new`. `None` if
/// `new` appeared meanwhile (another instance migrated).
fn copy_via_tmp(base: &Path, old: &Path, new: &Path, sqlite_aware: bool) -> io::Result<Option<(usize, u64)>> {
    let tmp = base.join(format!("{APP_DIR}.migrating-{}", std::process::id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    let res = (|| {
        let mut n = (0usize, 0u64);
        copy_tree(old, &tmp, sqlite_aware, &mut n)?;
        std::fs::write(tmp.join(MARKER), format!("copied from {}\r\n", old.display()))?;
        Ok::<_, io::Error>(n)
    })();
    let n = match res {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::rename(&tmp, new) {
        let _ = std::fs::remove_dir_all(&tmp);
        return if new.exists() { Ok(None) } else { Err(e) };
    }
    Ok(Some(n))
}

fn is_sqlite(p: &Path) -> bool {
    use std::io::Read;
    let mut h = [0u8; 16];
    std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut h)).is_ok() && &h == b"SQLite format 3\0"
}

/// `-wal` / `-shm` / `-journal` companion of a SQLite file in `dir`.
fn is_sqlite_companion(dir: &Path, name: &str) -> bool {
    ["-wal", "-shm", "-journal"].iter().any(|s| name.strip_suffix(s).is_some_and(|b| is_sqlite(&dir.join(b))))
}

fn copy_tree(from: &Path, to: &Path, sqlite_aware: bool, n: &mut (usize, u64)) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if name_s == LEGACY_MARKER {
            continue;
        }
        let src = e.path();
        let dst = to.join(&name);
        if e.file_type()?.is_dir() {
            copy_tree(&src, &dst, sqlite_aware, n)?;
        } else if sqlite_aware && is_sqlite_companion(from, &name_s) {
            // folded into the database copy below
        } else if sqlite_aware && is_sqlite(&src) {
            copy_sqlite(&src, &dst)?;
            n.0 += 1;
            n.1 += std::fs::metadata(&dst)?.len();
        } else {
            n.1 += std::fs::copy(&src, &dst)?;
            n.0 += 1;
        }
    }
    Ok(())
}

fn sql_err(e: rusqlite::Error) -> io::Error {
    io::Error::other(e)
}

/// Consistent copy of a SQLite database (including its WAL contents).
fn copy_sqlite(src: &Path, dst: &Path) -> io::Result<()> {
    use rusqlite::{Connection, OpenFlags};
    let snapshot = || -> rusqlite::Result<()> {
        let c = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        c.execute("VACUUM INTO ?1", [dst.to_string_lossy()])?;
        Ok(())
    };
    if snapshot().is_err() {
        // Raw copy: the database plus its WAL (SQLite replays it on open).
        let _ = std::fs::remove_file(dst);
        std::fs::copy(src, dst)?;
        let wal = |p: &Path| PathBuf::from(format!("{}-wal", p.display()));
        if wal(src).exists() {
            std::fs::copy(wal(src), wal(dst))?;
        }
    }
    let c = rusqlite::Connection::open(dst).map_err(sql_err)?;
    let ok: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0)).map_err(sql_err)?;
    if ok != "ok" {
        return Err(io::Error::other(format!("{}: copy failed integrity check: {ok}", src.display())));
    }
    // Fold any replayed WAL back in so the folder holds a plain database.
    let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn legacy_library(base: &Path) -> PathBuf {
        let old = base.join(LEGACY_APP_DIR);
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::write(old.join("settings.json"), b"{\"volume\":0.5}").unwrap();
        std::fs::write(old.join("miniplayer.json"), b"{}").unwrap();
        std::fs::write(old.join("logs").join("rip.log"), b"log").unwrap();
        old
    }

    /// Writes rows and keeps the connection open so they stay in the WAL.
    fn write_rows(db_path: &Path, n: i64) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(db_path).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=3;
             CREATE TABLE t (id INTEGER PRIMARY KEY, plays INTEGER);",
        )
        .unwrap();
        for i in 0..n {
            c.execute("INSERT INTO t (plays) VALUES (?1)", [i]).unwrap();
        }
        c
    }

    #[test]
    fn roaming_copy_keeps_wal_data_and_old_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let old = legacy_library(base);
        let writer = write_rows(&old.join("library.db"), 500);
        assert!(old.join("library.db-wal").exists(), "rows still in the WAL");
        assert!(roaming_pending(base));

        let out = migrate_roaming(base).unwrap();
        assert!(matches!(out, Outcome::Copied { files: 4, .. }), "{out:?}");
        drop(writer);

        let new = base.join(APP_DIR);
        assert!(new.join(MARKER).exists());
        assert_eq!(std::fs::read(new.join("settings.json")).unwrap(), b"{\"volume\":0.5}");
        assert!(new.join("miniplayer.json").exists());
        assert_eq!(std::fs::read(new.join("logs").join("rip.log")).unwrap(), b"log");
        assert!(!new.join("library.db-shm").exists());
        let c = rusqlite::Connection::open(new.join("library.db")).unwrap();
        let (n, sum): (i64, i64) = c.query_row("SELECT count(*), sum(plays) FROM t", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((n, sum), (500, 499 * 500 / 2));
        let v: i32 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 3);
        drop(c);

        // Old folder untouched apart from the marker.
        assert!(old.join("library.db").exists() && old.join("settings.json").exists());
        assert!(old.join(LEGACY_MARKER).exists());
        assert!(!new.join(LEGACY_MARKER).exists());

        // Only once: even if the new folder is removed later.
        assert_eq!(migrate_roaming(base).unwrap(), Outcome::NotNeeded);
        std::fs::remove_dir_all(&new).unwrap();
        assert_eq!(migrate_roaming(base).unwrap(), Outcome::NotNeeded);
        assert!(!new.exists());
        // No temporary folders left behind.
        let left: Vec<_> = std::fs::read_dir(base).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[test]
    fn real_schema_opens_after_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let old = base.join(LEGACY_APP_DIR);
        {
            let db = Db::open(&old.join("library.db")).unwrap();
            db.conn().execute_batch("CREATE TABLE extra (x); INSERT INTO extra VALUES (42);").unwrap();
        }
        migrate_roaming(base).unwrap();
        let db = Db::open(&base.join(APP_DIR).join("library.db")).unwrap();
        let x: i64 = db.conn().query_row("SELECT x FROM extra", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 42);
    }

    #[test]
    fn nothing_to_migrate() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(migrate_roaming(tmp.path()).unwrap(), Outcome::NotNeeded);
        assert_eq!(migrate_local(tmp.path()).unwrap(), Outcome::NotNeeded);
        assert!(!tmp.path().join(APP_DIR).exists());
        // An existing new folder is never overwritten.
        legacy_library(tmp.path());
        std::fs::create_dir_all(tmp.path().join(APP_DIR)).unwrap();
        assert_eq!(migrate_roaming(tmp.path()).unwrap(), Outcome::NotNeeded);
        assert!(!tmp.path().join(APP_DIR).join("settings.json").exists());
    }

    #[test]
    fn local_cache_is_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let old = base.join(LEGACY_APP_DIR);
        std::fs::create_dir_all(old.join("art").join("ab")).unwrap();
        std::fs::write(old.join("art").join("ab").join("x.thumb"), b"img").unwrap();
        std::fs::create_dir_all(old.join("transcode")).unwrap();
        std::fs::write(old.join("transcode").join("k.m4a"), b"aac").unwrap();
        assert_eq!(migrate_local(base).unwrap(), Outcome::Moved);
        let new = base.join(APP_DIR);
        assert_eq!(std::fs::read(new.join("art").join("ab").join("x.thumb")).unwrap(), b"img");
        assert_eq!(std::fs::read(new.join("transcode").join("k.m4a")).unwrap(), b"aac");
        assert!(!old.exists());
        assert_eq!(migrate_local(base).unwrap(), Outcome::NotNeeded);
    }

    #[test]
    fn local_cache_copy_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let old = base.join(LEGACY_APP_DIR);
        std::fs::create_dir_all(old.join("art")).unwrap();
        std::fs::write(old.join("art").join("a"), b"1").unwrap();
        let out = copy_via_tmp(base, &old, &base.join(APP_DIR), false).unwrap();
        assert_eq!(out, Some((1, 1)));
        assert_eq!(std::fs::read(base.join(APP_DIR).join("art").join("a")).unwrap(), b"1");
        // A finished concurrent migration wins; ours is discarded.
        assert_eq!(copy_via_tmp(base, &old, &base.join(APP_DIR), false).unwrap(), None);
        let left: Vec<_> = std::fs::read_dir(base).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }
}
