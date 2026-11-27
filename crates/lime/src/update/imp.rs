//! update: state machine on the UI thread + worker threads.

use super::panel;
use crate::app;
use crate::win::{self, ui};
use lime_update::client::{self, Check};
use lime_update::install::InstallInfo;
use lime_update::manifest::{Decision, Manifest};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const WM_APP_UPDATE: u32 = 0x8000 + 60;

/// Worker → UI events.
enum Event {
    Checked { manual: bool, r: Result<Check, String> },
    Progress(u64, u64),
    Downloaded(Result<PathBuf, String>),
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    /// A newer version; `manual` = must be installed by hand (portable copy,
    /// or too old for an automatic update).
    Available { manual: bool },
    Downloading(u64, u64),
    Ready(PathBuf),
    Error(String),
}

pub struct State {
    pub phase: Phase,
    pub manifest: Option<Manifest>,
    /// status: a newer version (not skipped) found by the last check, kept
    /// after "Later" for the status-bar badge: (version, install by hand).
    pub available: Option<(String, bool)>,
    cancel: Arc<AtomicBool>,
    busy: bool,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State { phase: Phase::Idle, manifest: None, available: None, cancel: Arc::new(AtomicBool::new(false)), busy: false });
}

pub fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn push(e: Event) {
    if let Ok(mut v) = EVENTS.lock() {
        v.push(e);
    }
    let main = MAIN.load(Ordering::Relaxed);
    if main != 0 {
        win::post(main as isize, WM_APP_UPDATE);
    }
}

static MAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Installed copy (None = portable).
pub fn install_info() -> Option<InstallInfo> {
    InstallInfo::for_current_exe()
}

fn channel() -> String {
    let c = app::settings().update.channel;
    if c.is_empty() {
        lime_update::CHANNEL.into()
    } else {
        c
    }
}

/// After start-up: the daily check (silent unless there is an update).
pub fn startup() {
    MAIN.store(ui(|u| u.main) as usize, Ordering::Relaxed);
    let s = app::settings().update;
    lime_update::log(&format!("Lime {} started ({}), auto check {}", lime_update::VERSION, if install_info().is_some() { "installed" } else { "portable" }, s.auto_check));
    if super::due(&s, lime_update::unix_now()) && std::env::var_os("LIME_UPDATE_DISABLE").is_none() {
        spawn_check(false, 4);
    }
}

pub fn auto_on() -> bool {
    app::settings().update.auto_check
}

pub fn toggle_auto() -> bool {
    let mut on = false;
    app::update_settings(|s| {
        s.update.auto_check = !s.update.auto_check;
        on = s.update.auto_check;
    });
    lime_update::log(&format!("automatic checks {}", if on { "on" } else { "off" }));
    on
}

/// Help ▸ Check for Updates.
pub fn check_now() {
    MAIN.store(ui(|u| u.main) as usize, Ordering::Relaxed);
    let phase = with(|s| s.phase.clone());
    match phase {
        // A download in progress or ready: just show it.
        Phase::Downloading(..) | Phase::Ready(_) => panel::show(),
        _ => {
            with(|s| s.phase = Phase::Checking);
            panel::show();
            spawn_check(true, 0);
        }
    }
}

fn spawn_check(manual: bool, delay_s: u64) {
    if with(|s| std::mem::replace(&mut s.busy, true)) {
        return;
    }
    let ch = channel();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(delay_s));
        let r = client::check(&ch).map_err(|e| e.to_string());
        push(Event::Checked { manual, r });
    });
}

/// Drain worker events (WM_APP_UPDATE).
pub fn on_app() {
    let evs: Vec<Event> = EVENTS.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    for e in evs {
        match e {
            Event::Checked { manual, r } => {
                with(|s| s.busy = false);
                match r {
                    Ok(c) => {
                        app::update_settings(|s| s.update.last_check = lime_update::unix_now());
                        on_checked(c, manual);
                    }
                    Err(e) => {
                        if manual {
                            with(|s| s.phase = Phase::Error(format!("Could not check for updates: {e}")));
                            panel::refresh();
                        } else {
                            with(|s| s.phase = Phase::Idle);
                        }
                    }
                }
            }
            Event::Progress(d, t) => {
                if matches!(with(|s| s.phase.clone()), Phase::Downloading(..)) {
                    with(|s| s.phase = Phase::Downloading(d, t));
                    panel::refresh();
                }
            }
            Event::Downloaded(r) => {
                with(|s| s.busy = false);
                match r {
                    Ok(p) => with(|s| s.phase = Phase::Ready(p)),
                    Err(e) if e == "cancelled" => with(|s| s.phase = Phase::Available { manual: false }),
                    Err(e) => with(|s| s.phase = Phase::Error(format!("The update could not be downloaded: {e}"))),
                }
                panel::show();
            }
        }
    }
}

fn on_checked(c: Check, manual: bool) {
    let skipped = app::settings().update.skipped;
    let phase = match c.decision {
        Decision::UpToDate => Phase::UpToDate,
        Decision::Available { manual: too_old } => Phase::Available { manual: too_old || install_info().is_none() },
    };
    let is_new = matches!(phase, Phase::Available { .. });
    with(|s| {
        s.phase = phase.clone();
        s.manifest = Some(c.manifest.clone());
        // status: remembered for the status-bar badge.
        s.available = match &phase {
            Phase::Available { manual } if c.manifest.version != skipped => Some((c.manifest.version.clone(), *manual)),
            _ => None,
        };
    });
    crate::win::refresh_status(); // status:
    if manual {
        panel::show();
    } else if is_new && c.manifest.version != skipped {
        panel::show();
    } else {
        with(|s| s.phase = Phase::Idle);
    }
}

/// status: the version the status-bar badge offers.
pub fn available() -> Option<String> {
    with(|s| s.available.as_ref().map(|a| a.0.clone()))
}

/// status: the badge was clicked: show the update panel again.
pub fn show_available() {
    MAIN.store(ui(|u| u.main) as usize, Ordering::Relaxed);
    let Some((_, manual)) = with(|s| s.available.clone()) else { return };
    with(|s| {
        if !matches!(s.phase, Phase::Downloading(..) | Phase::Ready(_)) {
            s.phase = Phase::Available { manual };
        }
    });
    panel::show();
}

/// Download & Install.
pub fn download() {
    let Some(m) = with(|s| s.manifest.clone()) else { return };
    let Some(dir) = lime_update::updates_dir() else {
        with(|s| s.phase = Phase::Error("%LOCALAPPDATA% is not set".into()));
        panel::refresh();
        return;
    };
    if with(|s| std::mem::replace(&mut s.busy, true)) {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    with(|s| {
        s.cancel = cancel.clone();
        s.phase = Phase::Downloading(0, m.setup.size);
    });
    panel::refresh();
    std::thread::spawn(move || {
        let mut last = std::time::Instant::now();
        let r = client::download(&m, &dir, &cancel, |d, t| {
            if last.elapsed().as_millis() > 80 || d == t {
                last = std::time::Instant::now();
                push(Event::Progress(d, t));
            }
        });
        push(Event::Downloaded(r.map_err(|e| e.to_string())));
    });
}

pub fn cancel_download() {
    with(|s| s.cancel.store(true, Ordering::Relaxed));
}

pub fn skip() {
    if let Some(m) = with(|s| s.manifest.clone()) {
        lime_update::log(&format!("user skipped {}", m.version));
        app::update_settings(|s| s.update.skipped = m.version.clone());
    }
    with(|s| s.available = None); // status: no badge for a skipped version
    crate::win::refresh_status();
    later();
}

/// Close the panel; a finished download stays ready for next time.
pub fn later() {
    with(|s| {
        if !matches!(s.phase, Phase::Downloading(..) | Phase::Ready(_)) {
            s.phase = Phase::Idle;
        }
    });
    panel::hide();
}

pub fn open_page() {
    let Some(m) = with(|s| s.manifest.clone()) else { return };
    let url = if m.page_url.is_empty() { m.setup.url.clone() } else { m.page_url.clone() };
    if lime_update::manifest::url_allowed(&url) {
        let op = win::w("open");
        let u = win::w(&url);
        unsafe { windows_sys::Win32::UI::Shell::ShellExecuteW(ui(|u| u.main), op.as_ptr(), u.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    }
    later();
}

/// Restart to update: start the setup (it waits for us), then quit.
pub fn restart() {
    let (Some(m), Phase::Ready(path)) = with(|s| (s.manifest.clone(), s.phase.clone())) else { return };
    let Some(info) = install_info() else { return };
    let dir = PathBuf::from(&info.install_dir);
    match client::launch_setup(&m, &path, &dir, std::process::id(), true) {
        Ok(()) => {
            lime_update::log("restarting into the update");
            panel::hide();
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(ui(|u| u.main)) };
        }
        Err(e) => {
            with(|s| s.phase = Phase::Error(format!("The update could not be started: {e}")));
            panel::refresh();
        }
    }
}

/// `--open-dialog update-demo | update-progress | update-ready | update-check`
/// (screenshots; the demo states use a made-up feed and touch nothing).
pub fn debug(name: &str) {
    MAIN.store(ui(|u| u.main) as usize, Ordering::Relaxed);
    if name == "update-check" {
        check_now();
        return;
    }
    let next = lime_update::version::Version::parse(lime_update::VERSION)
        .map(|mut v| {
            v.pre = vec![lime_update::version::Ident::Text("alpha".into()), lime_update::version::Ident::Num(2)];
            v.to_string()
        })
        .unwrap_or_default();
    let m = Manifest {
        format: 1,
        product: "Lime".into(),
        channel: "alpha".into(),
        version: next.clone(),
        release_date: lime_update::today(),
        min_supported_version: lime_update::VERSION.into(),
        notes: format!("What's new in {next}\n\n- Album Flow renders on the GPU and scrolls at full frame rate.\n- Soulseek: browse a user's shared folders.\n- Rip CD remembers the drive offset per model.\n- Fixed: the mini player could open off-screen after changing monitors.\n- Fixed: some FLAC files with large artwork were skipped by the scanner."),
        page_url: lime_update::links::release_page(&next),
        setup: lime_update::manifest::SetupFile { url: format!("{}/LimeSetup-{next}.exe", lime_update::links::release_download_base(&next)), size: 14_680_064, sha256: "0".repeat(64) },
        expires: lime_update::unix_now() + lime_update::manifest::DEFAULT_VALIDITY,
        key_id: String::new(),
        signature: String::new(),
    };
    let phase = match name {
        n if n.starts_with("update-progress") => Phase::Downloading(6_291_456, 14_680_064),
        "update-ready" => Phase::Ready(PathBuf::from("LimeSetup.exe")),
        "update-error" => Phase::Error("Could not check for updates: the update feed signature is invalid (the feed was modified or not made by the Lime developers)".into()),
        "update-uptodate" => Phase::UpToDate,
        _ => Phase::Available { manual: install_info().is_none() && name == "update-portable" },
    };
    with(|s| {
        s.available = match &phase {
            Phase::Available { manual } => Some((next.clone(), *manual)), // status: badge
            _ => None,
        };
        s.manifest = Some(m);
        s.phase = phase;
    });
    crate::win::refresh_status();
    panel::show();
}
