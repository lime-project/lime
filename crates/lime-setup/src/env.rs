//! Where things go. Everything the installer touches outside the install
//! folder is decided here, so tests can redirect all of it:
//!
//! `LIME_SETUP_TEST_ROOT=DIR` → install root `DIR\Programs`, shortcuts in
//! `DIR\StartMenu` / `DIR\Desktop`, user data `DIR\AppData\{Roaming,Local}\Lime`,
//! registry under `HKCU\Software\LimeSetupTest\…` instead of the real
//! Uninstall / Classes keys. Lime itself is not launched in test mode unless
//! `LIME_SETUP_TEST_LAUNCH=1`.

use std::path::PathBuf;

pub const TEST_ROOT_ENV: &str = "LIME_SETUP_TEST_ROOT";
/// Registry key (under HKCU) that holds everything written in test mode.
pub const TEST_REG_ROOT: &str = r"Software\LimeSetupTest";

pub fn test_root() -> Option<PathBuf> {
    std::env::var_os(TEST_ROOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Set by main for `/S` (no message boxes).
pub static SILENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_test() -> bool {
    test_root().is_some()
}

/// A per-user folder from the environment. Fails closed: a missing or
/// relative value falls back to the shell's known folder, and when that is
/// unavailable too setup stops instead of using the current directory.
fn env_dir(k: &str) -> PathBuf {
    if let Some(p) = std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute()) {
        return p;
    }
    let known = match k {
        "APPDATA" => crate::sys::known_app_data(false),
        "LOCALAPPDATA" => crate::sys::known_app_data(true),
        "USERPROFILE" => crate::sys::known_desktop().and_then(|d| d.parent().map(PathBuf::from)),
        _ => None,
    };
    match known.filter(|p| p.is_absolute()) {
        Some(p) => p,
        None => {
            let msg = format!("%{k}% is not set; setup cannot tell where your per-user folders are.");
            log(&msg);
            if !SILENT.load(std::sync::atomic::Ordering::Relaxed) {
                crate::ui::error_box(&msg);
            }
            std::process::exit(1);
        }
    }
}

/// Root under which a per-user install needs no extra protection (inherits
/// the profile's private ACL): `%LOCALAPPDATA%`, or the test root.
pub fn private_root() -> PathBuf {
    match test_root() {
        Some(r) => r,
        None => env_dir("LOCALAPPDATA"),
    }
}

/// Default per-user install folder: `%LOCALAPPDATA%\Programs\Lime`.
pub fn default_install_dir() -> PathBuf {
    match test_root() {
        Some(r) => r.join("Programs").join("Lime"),
        None => env_dir("LOCALAPPDATA").join("Programs").join("Lime"),
    }
}

/// Per-user Start Menu "Programs" folder.
pub fn start_menu_dir() -> PathBuf {
    match test_root() {
        Some(r) => r.join("StartMenu"),
        None => env_dir("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs"),
    }
}

pub fn desktop_dir() -> PathBuf {
    match test_root() {
        Some(r) => r.join("Desktop"),
        None => crate::sys::known_desktop().unwrap_or_else(|| env_dir("USERPROFILE").join("Desktop")),
    }
}

/// Lime's per-user data: library, settings (roaming) and caches (local).
pub fn data_dirs() -> [PathBuf; 2] {
    match test_root() {
        Some(r) => [r.join(r"AppData\Roaming\Lime"), r.join(r"AppData\Local\Lime")],
        None => [env_dir("APPDATA").join("Lime"), env_dir("LOCALAPPDATA").join("Lime")],
    }
}

/// HKCU uninstall entry.
pub fn uninstall_key() -> String {
    if is_test() {
        format!(r"{TEST_REG_ROOT}\Uninstall\Lime")
    } else {
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Lime".into()
    }
}

/// HKCU classes root (file associations).
pub fn classes_key() -> String {
    if is_test() {
        format!(r"{TEST_REG_ROOT}\Classes")
    } else {
        r"Software\Classes".into()
    }
}

/// HKCU `Software` root for `RegisteredApplications` and Lime's
/// `Capabilities` (Windows Settings > Default apps).
pub fn software_key() -> String {
    if is_test() {
        TEST_REG_ROOT.into()
    } else {
        "Software".into()
    }
}

pub fn may_launch_lime() -> bool {
    !is_test() || std::env::var("LIME_SETUP_TEST_LAUNCH").as_deref() == Ok("1")
}

pub fn log_path() -> PathBuf {
    std::env::temp_dir().join("LimeSetup.log")
}

pub fn log(msg: &str) {
    lime_update::log_to(&log_path(), msg);
}
