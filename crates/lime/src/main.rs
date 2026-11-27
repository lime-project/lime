#![windows_subsystem = "windows"]
//! Lime — library-first music manager, native Win32 front-end.
//!
//! Library state and playback (`app`), the custom virtual list control
//! (`list`), the main window (`win`), sidebar/playlists (`sidebar`), column
//! browser (`browser`), album grid (`grid`), song actions (`actions`),
//! library tools (`tools`), dialogs (`dialogs`), settings (`settings`),
//! the Direct3D 11 back end shared by Album Flow and the grid (`gpu`).

#[cfg(not(windows))]
fn main() {
    eprintln!("Lime currently targets Windows only.");
}

#[cfg(windows)]
mod about; // about: the About Lime box
#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod artpanel;
#[cfg(windows)]
mod browser;
#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod crash; // crash: panic hook, exception filter, crash reports
mod columns;
#[cfg(windows)]
mod albumflow;
#[cfg(windows)]
mod dark;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod frame;
mod gfx;
#[cfg(windows)]
mod lcd;
#[cfg(windows)]
mod gpu;
// App icon renderer (used by build.rs; here for its tests).
// smtc: also the media flyout's fallback thumbnail.
#[cfg_attr(not(test), allow(dead_code))]
mod icon;
// Per-filetype document icons (used by build.rs; here for its tests).
#[cfg_attr(not(test), allow(dead_code))]
mod filetype_icons;
#[cfg(windows)]
mod grid;
#[cfg(windows)]
mod importer;
#[cfg(windows)]
mod list;
mod loudscan; // background ReplayGain 2.0 measuring
#[cfg(windows)]
mod missing_view;
#[cfg(windows)]
mod miniplayer;
mod viz;
mod settings;
mod update; // update: in-app updater
#[cfg(windows)]
mod sidebar;
#[cfg(windows)]
mod slsk; // slsk: Soulseek screen
#[cfg(windows)]
mod ripview; // ripview: CD import view
#[cfg(windows)]
mod skin;
#[cfg(windows)]
mod status; // status: sidebar dots / badges, status-bar update badge
#[cfg(windows)]
mod smtc; // smtc: System Media Transport Controls
#[cfg(windows)]
mod taskbar; // smtc: thumbnail toolbar
#[cfg(windows)]
mod toast;
mod toastfx;
#[cfg(windows)]
mod tools;
#[cfg(windows)]
mod openwith;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    // DLL-planting hardening: before anything can trigger a delay-loaded
    // import (see link_hardening.rs), restrict the search to System32.
    harden_dll_search();
    crash::install(); // crash: before anything else can panic
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = cli::run(&args) {
        std::process::exit(code);
    }
    smtc::set_app_id(); // smtc: before any window exists
    if migrate_data() {
        crash::offer_previous(); // crash: a report from last time, once
        win::run();
    }
}

/// `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`: no DLL is ever
/// loaded from the exe's folder, the current directory or PATH.
#[cfg(windows)]
fn harden_dll_search() {
    use windows_sys::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

/// Copy data from the folders used before the rename (aMuse → Lime), see
/// [`lime_db::paths`]. Returns false to quit.
#[cfg(windows)]
fn migrate_data() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    if lime_db::paths::migration_pending() {
        // The old build keeps writing its library while it runs (play counts),
        // so copy only once it has been closed. Its main window class:
        let cls = win::w("AMuseMain");
        while !unsafe { FindWindowW(cls.as_ptr(), std::ptr::null()) }.is_null() {
            if !win::confirm(
                "aMuse is still running.\n\nClose it, then click Yes to copy your library, play counts and settings to Lime.\nClick No to quit.",
            ) {
                return false;
            }
        }
    }
    let r = lime_db::paths::migrate_legacy();
    if let Err(e) = &r.roaming {
        win::message_box(&format!(
            "Lime could not copy your aMuse library and settings:\n\n{e}\n\nThe old folder was not changed. Lime will quit; please try again."
        ));
        return false;
    }
    // A failed cache move is harmless: the caches are rebuilt.
    true
}
