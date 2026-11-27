//! Folder watching: coalesce file-system events and signal "rescan needed".
//!
//! Because scans are incremental (unchanged files are skipped by size and
//! mtime), the watcher only needs to say *that* something changed; the app
//! then runs `scan`, which costs well under a second on an unchanged library.

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Keeps watching while alive.
pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
}

/// Quiet period after the last relevant event before `on_change` fires.
const SETTLE: Duration = Duration::from_secs(2);

impl FolderWatcher {
    /// Watch `roots` recursively; call `on_change` (on a background thread)
    /// once events have settled.
    pub fn start(roots: &[PathBuf], on_change: impl Fn() + Send + 'static) -> notify::Result<Self> {
        let (tx, rx) = mpsc::channel::<()>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(ev) = res else { return };
            let relevant = matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_))
                && ev.paths.iter().any(|p| lime_tags::is_audio_path(p) || p.extension().is_none());
            if relevant {
                let _ = tx.send(());
            }
        })?;
        for r in roots {
            watcher.watch(r, RecursiveMode::Recursive)?;
        }
        std::thread::Builder::new()
            .name("lime folder watch".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    // Debounce: wait until no events arrive for SETTLE.
                    let mut last = Instant::now();
                    loop {
                        match rx.recv_timeout(SETTLE.saturating_sub(last.elapsed())) {
                            Ok(()) => last = Instant::now(),
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    on_change();
                }
            })
            .expect("spawn watcher thread");
        Ok(Self { _watcher: watcher })
    }
}
