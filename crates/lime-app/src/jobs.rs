//! Background jobs: work on a thread with its own library connection, then
//! a completion on the UI thread (the Win32 build's `tools::run_bg`). The
//! status bar shows the job's note meanwhile.

use crate::app;
use crate::ui::{self, Msg};
use lime_db::Db;
use std::sync::Mutex;

/// What runs on the UI thread when a job is done.
pub type Done = Box<dyn FnOnce() + Send>;

static NOTE: Mutex<Option<String>> = Mutex::new(None);
static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The status-bar note of the running job (its latest progress).
pub fn note() -> Option<String> {
    NOTE.lock().ok().and_then(|n| n.clone())
}

/// A job is running.
pub fn busy() -> bool {
    RUNNING.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// Progress from the worker ("Writing tags... 3 of 12").
pub fn set_progress(s: String) {
    if let Ok(mut n) = NOTE.lock() {
        *n = Some(s);
    }
    if let Some(p) = lime_ui::proxy() {
        p.post(Box::new(Msg::JobProgress));
    }
}

/// Run `work` on a worker thread with its own database connection; the
/// closure it returns runs on the UI thread afterwards.
pub fn run<F>(note: &str, work: F)
where
    F: FnOnce(&mut Db) -> Done + Send + 'static,
{
    if let Ok(mut n) = NOTE.lock() {
        *n = Some(note.to_string());
    }
    RUNNING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    ui::refresh_status();
    let path = app::db_path();
    let proxy = lime_ui::proxy();
    let spawned = std::thread::Builder::new().name("lime job".into()).spawn(move || {
        let done: Done = match Db::open(&path) {
            Ok(mut db) => work(&mut db),
            Err(e) => {
                let m = format!("Could not open the library database:\n{e}");
                Box::new(move || lime_ui::sys::message_box(ui::win(), &m, true))
            }
        };
        if let Some(p) = proxy {
            p.post(Box::new(Msg::JobDone(done)));
        }
    });
    if spawned.is_err() {
        RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// UI thread: a job finished.
pub fn finished(done: Done) {
    if RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) <= 1 {
        if let Ok(mut n) = NOTE.lock() {
            *n = None;
        }
    }
    done();
    ui::refresh_status();
}

/// After a job changed the library: every view reloads.
pub fn refresh_all() {
    ui::sidebar_rebuild();
    app::reload_view(true);
    crate::grid::reload();
}
