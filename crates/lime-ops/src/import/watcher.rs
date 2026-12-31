//! Watch folders for new downloads and hand complete "units" (a top-level
//! file, folder or zip inside a watch folder) to an import callback.
//!
//! File-system events (ReadDirectoryChangesW via `notify`) only mark a unit
//! as dirty; a unit is handed over once it has been quiet for
//! [`SETTLE`], has no download-in-progress files (`.part`, `.crdownload`…),
//! its files' sizes are stable across two looks, and every file can be
//! opened exclusively (no writer still has it open). Units that are not
//! ready are retried; after [`GIVE_UP`] they are dropped until the next event.

use super::{is_partial, is_zip, within};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Quiet period after the last event before a unit is checked.
pub const SETTLE: Duration = Duration::from_secs(4);
/// Gap between the two size looks.
pub const STABLE_GAP: Duration = Duration::from_millis(1500);
/// Stop retrying a unit that never becomes ready.
pub const GIVE_UP: Duration = Duration::from_secs(6 * 3600);

/// Keeps watching while alive.
pub struct ImportWatcher {
    _watcher: RecommendedWatcher,
    stop: Arc<AtomicBool>,
}

impl Drop for ImportWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The top-level entry of `root` that contains `p`.
pub fn unit_of(root: &Path, p: &Path) -> Option<PathBuf> {
    if !within(root, p) || super::lower(root) == super::lower(p) {
        return None;
    }
    // `within` ignores case, so strip the root by component count.
    let n = root.components().count();
    let first = p.components().nth(n)?;
    Some(root.join(first.as_os_str()))
}

/// The root with symlinks resolved, when that differs from the root as
/// given. macOS reports events under the real path (`/private/var/...` for
/// `/var/...`); those are mapped back to the root Lime was given. Windows
/// paths are left alone (`canonicalize` adds a `\\?\` prefix there).
fn resolved(root: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    std::fs::canonicalize(root).ok().filter(|c| c != root)
}

fn relevant(p: &Path) -> bool {
    lime_tags::is_audio_path(p) || is_zip(p) || p.extension().is_none() || is_partial(p)
}

/// Files of a unit.
fn files(unit: &Path) -> Vec<PathBuf> {
    if unit.is_file() {
        return vec![unit.to_path_buf()];
    }
    walkdir::WalkDir::new(unit).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.into_path()).collect()
}

/// Can `p` be opened with no sharing (nobody else has it open)?
pub fn can_open_exclusively(p: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(p).is_ok()
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(p).is_ok()
    }
}

/// Unit complete: something to import, nothing partial, sizes stable,
/// files openable exclusively. Blocks for [`STABLE_GAP`].
pub fn unit_ready(unit: &Path, gap: Duration) -> bool {
    let fs = files(unit);
    if fs.is_empty() || fs.iter().any(|f| is_partial(f)) {
        return false;
    }
    let wanted: Vec<&PathBuf> = fs.iter().filter(|f| lime_tags::is_audio_path(f) || is_zip(f)).collect();
    if wanted.is_empty() {
        return false;
    }
    let sizes = |v: &[&PathBuf]| v.iter().map(|f| std::fs::metadata(f).map(|m| m.len()).ok()).collect::<Vec<_>>();
    let a = sizes(&wanted);
    std::thread::sleep(gap);
    let b = sizes(&wanted);
    if a != b || a.iter().any(Option::is_none) {
        return false;
    }
    wanted.iter().all(|f| can_open_exclusively(f))
}

struct Pending {
    root: PathBuf,
    last: Instant,
    first: Instant,
}

impl ImportWatcher {
    /// Watch `roots`; `on_unit(root, unit)` runs on the watcher thread for
    /// each ready unit. With `sweep`, existing top-level entries are queued
    /// at start (the import skips files it has already handled).
    pub fn start(roots: &[PathBuf], sweep: bool, on_unit: impl Fn(PathBuf, PathBuf) + Send + 'static) -> notify::Result<ImportWatcher> {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let roots_ev: Vec<(PathBuf, Option<PathBuf>)> = roots.iter().map(|r| (r.clone(), resolved(r))).collect();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(ev) = res else { return };
            if !matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                return;
            }
            for p in ev.paths {
                if !relevant(&p) {
                    continue;
                }
                if roots_ev.iter().any(|(r, _)| within(r, &p)) {
                    let _ = tx.send(p);
                } else if let Some(p) = roots_ev.iter().find_map(|(r, real)| Some(r.join(p.strip_prefix(real.as_ref()?).ok()?))) {
                    let _ = tx.send(p);
                }
            }
        })?;
        for r in roots {
            watcher.watch(r, RecursiveMode::Recursive)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let roots = roots.to_vec();
        std::thread::Builder::new()
            .name("lime import watch".into())
            .spawn(move || {
                let mut pending: HashMap<PathBuf, Pending> = HashMap::new();
                let now = Instant::now();
                if sweep {
                    for r in &roots {
                        for e in std::fs::read_dir(r).into_iter().flatten().flatten() {
                            // Already settled: check right away.
                            pending.insert(e.path(), Pending { root: r.clone(), last: now - SETTLE, first: now });
                        }
                    }
                }
                loop {
                    if stop_t.load(Ordering::SeqCst) {
                        return;
                    }
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(p) => {
                            if let Some((root, unit)) = roots.iter().find_map(|r| unit_of(r, &p).map(|u| (r.clone(), u))) {
                                let now = Instant::now();
                                pending.entry(unit).and_modify(|x| x.last = now).or_insert(Pending { root, last: now, first: now });
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    let due: Vec<PathBuf> = pending.iter().filter(|(_, x)| x.last.elapsed() >= SETTLE).map(|(u, _)| u.clone()).collect();
                    for unit in due {
                        if stop_t.load(Ordering::SeqCst) {
                            return;
                        }
                        if !unit.exists() {
                            pending.remove(&unit);
                            continue;
                        }
                        if unit_ready(&unit, STABLE_GAP) {
                            if let Some(x) = pending.remove(&unit) {
                                // A decoder panic while importing must not kill the watcher.
                                let shown = unit.display().to_string();
                                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_unit(x.root, unit))).is_err() {
                                    eprintln!("lime import: importing {shown} panicked; skipped");
                                }
                            }
                        } else if let Some(x) = pending.get_mut(&unit) {
                            if x.first.elapsed() > GIVE_UP {
                                pending.remove(&unit);
                            } else {
                                x.last = Instant::now();
                            }
                        }
                    }
                }
            })
            .expect("spawn import watcher");
        Ok(ImportWatcher { _watcher: watcher, stop })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_and_readiness() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let album = root.join("Artist - Album");
        std::fs::create_dir_all(album.join("CD1")).unwrap();
        let f = album.join("CD1").join("01.flac");
        assert_eq!(unit_of(root, &f), Some(album.clone()));
        assert_eq!(unit_of(root, root), None);
        assert_eq!(unit_of(&root.join("other"), &f), None);
        // Nothing to import yet.
        assert!(!unit_ready(&album, Duration::ZERO));
        std::fs::write(&f, b"x").unwrap();
        std::fs::write(album.join("02.flac.part"), b"x").unwrap();
        assert!(!unit_ready(&album, Duration::ZERO), "partial download");
        std::fs::remove_file(album.join("02.flac.part")).unwrap();
        assert!(unit_ready(&album, Duration::ZERO));
        // Held open without sharing by a writer: not ready.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _w = std::fs::OpenOptions::new().write(true).share_mode(0).open(&f).unwrap();
            assert!(!can_open_exclusively(&f));
            assert!(!unit_ready(&album, Duration::ZERO));
        }
        assert!(can_open_exclusively(&f));
    }

    #[test]
    fn watcher_reports_a_new_album_once_complete() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let w = ImportWatcher::start(std::slice::from_ref(&root), false, move |r, u| {
            let _ = tx.send((r, u));
        })
        .unwrap();
        let album = root.join("New Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("01 a.flac"), b"data").unwrap();
        let (r, u) = rx.recv_timeout(Duration::from_secs(20)).expect("unit reported");
        assert_eq!((r, u), (root.clone(), album));
        drop(w);
    }
}
