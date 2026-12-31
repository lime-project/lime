//! Watch-folder auto-import in the app: a `lime_ops` import watcher over the
//! folders configured in Preferences ▸ Library, a single worker thread that
//! imports ready units one at a time (own database connection; MusicBrainz
//! only with Library lookups on), and the UI side: refresh, notification
//! toast, Undo and the tag review.

use crate::app;
use lime_db::Db;
use lime_ops::import::{self, ImportOptions, Mode};
use lime_ops::mb::Fetcher;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;


struct Done {
    summary: String,
    sub: String,
    batch: Option<i64>,
    review: bool,
    error: Option<String>,
}

static QUEUE: Mutex<Option<Sender<(PathBuf, PathBuf)>>> = Mutex::new(None);
static RESULTS: Mutex<Vec<Done>> = Mutex::new(Vec::new());
static ONLINE: AtomicBool = AtomicBool::new(false);
/// status: the import running now (songs, source folder name).
static ACTIVE: Mutex<Option<(usize, String)>> = Mutex::new(None);

/// status: (songs, watch folder name) while a watch-folder import runs.
pub fn activity() -> Option<(usize, String)> {
    ACTIVE.lock().ok().and_then(|a| a.clone())
}

/// Audio files under `p` (bounded walk; for the sidebar tooltip).
fn count_songs(p: &std::path::Path) -> usize {
    if p.is_file() {
        return usize::from(lime_tags::is_audio_path(p));
    }
    let mut n = 0;
    let mut stack = vec![p.to_path_buf()];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 20_000 {
                return n;
            }
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(path),
                Ok(t) if t.is_file() && lime_tags::is_audio_path(&path) => n += 1,
                _ => {}
            }
        }
    }
    n
}
static PAUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WATCHER: std::cell::RefCell<Option<import::watcher::ImportWatcher>> = const { std::cell::RefCell::new(None) };
}

/// Where imports (and organizing) keep their undo journals.
pub fn journal_dir() -> PathBuf {
    crate::settings::Settings::dir().join("organize-journals")
}

fn work_dir() -> PathBuf {
    std::env::temp_dir().join("Lime Import")
}

/// Start (or restart after a settings change) watching the configured folders.
pub fn start() {
    ONLINE.store(app::settings().online.library, Ordering::SeqCst);
    let folders = app::with(|a| a.db.watch_folders().unwrap_or_default()).unwrap_or_default();
    let roots: Vec<PathBuf> = folders.iter().filter(|w| w.enabled).map(|w| PathBuf::from(&w.path)).filter(|p| p.is_dir()).collect();
    WATCHER.with(|w| *w.borrow_mut() = None);
    if roots.is_empty() {
        return;
    }
    ensure_worker();
    let w = import::watcher::ImportWatcher::start(&roots, true, |root, unit| {
        if let Some(tx) = QUEUE.lock().unwrap().as_ref() {
            let _ = tx.send((root, unit));
        }
    });
    match w {
        Ok(w) => WATCHER.with(|c| *c.borrow_mut() = Some(w)),
        Err(e) => app::with(|a| a.scan_note = format!("Watch folders: {e}")).unwrap_or(()),
    }
}

/// Library lookups switched on/off in Preferences.
pub fn set_online(on: bool) {
    ONLINE.store(on, Ordering::SeqCst);
}

fn ensure_worker() {
    let mut q = QUEUE.lock().unwrap();
    if q.is_some() {
        return;
    }
    let (tx, rx) = channel::<(PathBuf, PathBuf)>();
    *q = Some(tx);
    let proxy = lime_ui::proxy();
    let db_path = app::db_path();
    std::thread::Builder::new()
        .name("lime import".into())
        .spawn(move || {
            let client = lime_rip::online::HttpClient::new(std::time::Duration::from_secs(20));
            let get = |u: &str| client.get(u);
            for (root, unit) in rx {
                while PAUSED.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                let from = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
                if let Ok(mut a) = ACTIVE.lock() {
                    *a = Some((count_songs(&unit), from));
                }
                let done = match Db::open(&db_path) {
                    Ok(mut db) => run_one(&mut db, &root, &unit, &get),
                    Err(e) => Some(Done { summary: String::new(), sub: String::new(), batch: None, review: false, error: Some(e.to_string()) }),
                };
                if let Ok(mut a) = ACTIVE.lock() {
                    *a = None;
                }
                if let Some(d) = done {
                    RESULTS.lock().unwrap().push(d);
                    if let Some(p) = &proxy {
                        p.post(Box::new(crate::ui::Msg::Imported));
                    }
                }
            }
        })
        .expect("spawn import worker");
}

fn run_one(db: &mut Db, root: &std::path::Path, unit: &std::path::Path, get: lime_ops::mb::HttpGet<'_>) -> Option<Done> {
    let w = db.watch_folders().ok()?.into_iter().find(|w| import::within(std::path::Path::new(&w.path), root) && import::within(root, std::path::Path::new(&w.path)))?;
    let mode = Mode::parse(&w.mode).unwrap_or(Mode::InPlace);
    let mut o = ImportOptions::new(mode, journal_dir(), work_dir());
    o.library_root = db.folders().ok()?.first().map(PathBuf::from);
    o.auto_tags = w.auto_tags;
    o.allowed_roots = vec![root.to_path_buf()];
    let f = Fetcher::online(get, false);
    let online = ONLINE.load(Ordering::SeqCst);
    match import::import_path(db, unit, &o, online.then_some(&f)) {
        Ok(r) if r.summary.is_empty() => None,
        Ok(r) => {
            let mut sub = match mode {
                Mode::InPlace => "Added in place".to_string(),
                Mode::Copy => "Copied into your library".to_string(),
                Mode::Move => "Moved into your library".to_string(),
            };
            if r.auto_filled > 0 {
                sub.push_str(&format!(" \u{b7} {} tags filled from MusicBrainz", r.auto_filled));
            }
            if !r.reviews.is_empty() {
                sub.push_str(" \u{b7} tag changes to review");
            }
            if !r.failed.is_empty() {
                sub.push_str(&format!(" \u{b7} {} files failed", r.failed.len()));
            }
            Some(Done { summary: r.summary, sub, batch: r.batch_id, review: !r.reviews.is_empty(), error: None })
        }
        Err(e) => Some(Done { summary: String::new(), sub: String::new(), batch: None, review: false, error: Some(format!("{}: {e}", unit.display())) }),
    }
}

/// UI thread: show finished imports.
pub fn on_done() {
    let done: Vec<Done> = std::mem::take(&mut *RESULTS.lock().unwrap());
    if done.is_empty() {
        return;
    }
    crate::jobs::refresh_all();
    for d in done {
        match d.error {
            Some(e) => crate::toast::show_problem("Import failed", &e),
            None => crate::toast::show(&d.summary, &d.sub, d.batch, d.review),
        }
    }
}

/// Toast ▸ Undo / Library ▸ Undo Last Import.
pub fn undo(batch: i64) {
    if crate::jobs::busy() {
        return;
    }
    PAUSED.store(true, Ordering::SeqCst);
    app::with(|a| a.suspend_scan = true);
    crate::jobs::run("Undoing import\u{2026}", move |db| {
        let res = import::undo(db, batch);
        Box::new(move || {
            PAUSED.store(false, Ordering::SeqCst);
            app::resume_scans();
            crate::jobs::refresh_all();
            match res {
                Ok(o) => {
                    let mut t = format!("Removed {} songs from the library", o.removed_from_library);
                    if o.files_restored > 0 {
                        t.push_str(&format!(", restored {} files", o.files_restored));
                    }
                    if !o.failed.is_empty() {
                        t.push_str(&format!(" ({} could not be restored)", o.failed.len()));
                    }
                    crate::toast::show("Import undone", &t, None, false);
                }
                Err(e) => crate::ui::message(&format!("Could not undo the import:\n{e}")),
            }
        })
    });
}

pub fn undo_last() {
    let last = app::with(|a| a.db.import_batches(20).unwrap_or_default().into_iter().find(|b| !b.undone)).flatten();
    match last {
        Some(b) => {
            if crate::ui::confirm(&format!("Undo the import \u{201C}{}\u{201D}?\n\n{}", b.summary, b.source)) {
                undo(b.id);
            }
        }
        None => crate::ui::message("There is no import to undo."),
    }
}

/// Debug/screenshots: show a toast for the latest import.
pub fn demo_toast() {
    let last = app::with(|a| a.db.import_batches(1).unwrap_or_default().into_iter().next()).flatten();
    match last {
        Some(b) => crate::toast::show(&b.summary, "Copied into your library \u{b7} tag changes to review", Some(b.id), b.review.is_some()),
        None => crate::toast::show("Imported 12 songs (Mezzanine by Massive Attack)", "Copied into your library", Some(0), true),
    }
}
