//! Background loudness measuring (Settings > Advanced > "Analyze songs
//! without ReplayGain automatically"). Ported from the Win32 build.
//!
//! One low-priority thread measures the library album by album with the
//! ReplayGain 2.0 analyser (`lime_ops::analyze::measure_next`) and stores
//! the results in the `loudness` table (files are never written). Songs
//! without ReplayGain tags go first, then the tagged ones (their tags are
//! often streaming-service or ReplayGain 1 values; see
//! `Settings::rg_use_measured`). Progress is the table itself, so it resumes
//! where it stopped; once done it looks for new songs every minute.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

static ENABLED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static NOTE: Mutex<Option<String>> = Mutex::new(None);
static NOTE_GEN: AtomicU64 = AtomicU64::new(0);

/// Status-bar note while measuring.
pub fn note() -> Option<String> {
    NOTE.lock().unwrap().clone()
}

/// Changes whenever the note changes (poll timer → status bar refresh).
pub fn note_gen() -> u64 {
    NOTE_GEN.load(Ordering::Relaxed)
}

fn set_note(n: Option<String>) {
    let mut g = NOTE.lock().unwrap();
    if *g != n {
        *g = n;
        NOTE_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// Start or stop the background measuring.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        set_note(None);
        return;
    }
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let path = crate::app::db_path();
    let spawned = std::thread::Builder::new().name("lime loudness scan".into()).spawn(move || {
        background_priority();
        // Let startup and the library scan go first.
        pause(Duration::from_secs(15));
        let mut db = None;
        while ENABLED.load(Ordering::Relaxed) {
            if db.is_none() {
                db = lime_db::Db::open(&path).ok();
            }
            let Some(d) = db.as_ref() else {
                pause(Duration::from_secs(60));
                continue;
            };
            match lime_ops::analyze::measure_next(d) {
                Ok(n) if n > 0 => {
                    if let Ok((done, total)) = d.loudness_progress() {
                        if done < total {
                            set_note(Some(format!("Measuring loudness\u{2026} {done} of {total} songs")));
                        }
                    }
                    pause(Duration::from_millis(200));
                }
                // All measured (or the database is busy): look again later.
                _ => {
                    set_note(None);
                    pause(Duration::from_secs(60));
                }
            }
        }
        set_note(None);
        RUNNING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Sleep, waking early when measuring is switched off.
fn pause(d: Duration) {
    let step = Duration::from_millis(100);
    let mut left = d;
    while ENABLED.load(Ordering::Relaxed) && !left.is_zero() {
        let s = left.min(step);
        std::thread::sleep(s);
        left -= s;
    }
}

/// Background CPU and I/O priority for this thread.
fn background_priority() {
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
    }
    // Linux: niceness is per thread (0 = the calling thread).
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
}
