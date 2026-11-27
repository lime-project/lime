//! update: in-app updater.
//!
//! * Checks the signed feed (see `lime_update::manifest`) at start-up, at
//!   most once a day while "Automatically check for updates" is on (the
//!   request carries only the Lime version), and on Help ▸ Check for Updates.
//! * A newer version opens the update panel (`panel`): release notes,
//!   Download & Install / Later / Skip this version. Portable copies (no
//!   `install.json` next to Lime.exe) get "Open download page" instead.
//! * The download runs on a worker thread, is checked against the signed
//!   size + SHA-256, and "Restart to update" hands over to the new setup in
//!   silent update mode (it waits for Lime to exit, swaps the files with a
//!   rollback and starts Lime again).
//!
//! Network work never runs on the UI thread; results come back through
//! `WM_APP_UPDATE`. Everything is logged to `%LOCALAPPDATA%\Lime\logs\update.log`.

use serde::{Deserialize, Serialize};

/// Updater settings (stored in settings.json under "update").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Check once a day at start-up.
    pub auto_check: bool,
    /// Update channel ("alpha" for now).
    pub channel: String,
    /// Unix time of the last completed check.
    pub last_check: u64,
    /// Version the user chose to skip.
    pub skipped: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        UpdateSettings { auto_check: true, channel: lime_update::CHANNEL.into(), last_check: 0, skipped: String::new() }
    }
}

/// Seconds between automatic checks.
pub const CHECK_INTERVAL: u64 = 24 * 60 * 60;

/// Is an automatic check due?
pub fn due(s: &UpdateSettings, now: u64) -> bool {
    s.auto_check && (now < s.last_check || now - s.last_check >= CHECK_INTERVAL)
}

/// Window title: "Lime (alpha)" for pre-releases.
pub fn app_title() -> String {
    match lime_update::stage().as_str() {
        "" => "Lime".into(),
        st => format!("Lime ({st})"),
    }
}

#[cfg(windows)]
mod imp;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_check() {
        let mut s = UpdateSettings::default();
        assert!(s.auto_check && s.channel == "alpha");
        assert!(due(&s, 1_000_000));
        s.last_check = 1_000_000;
        assert!(!due(&s, 1_000_000 + 3600));
        assert!(due(&s, 1_000_000 + CHECK_INTERVAL));
        assert!(due(&s, 999_000), "clock went back: check");
        s.auto_check = false;
        assert!(!due(&s, 5_000_000));
        let back: UpdateSettings = serde_json::from_str(r#"{"skipped":"0.1.0-alpha.2"}"#).unwrap();
        assert!(back.auto_check && back.skipped == "0.1.0-alpha.2");
        assert!(app_title().starts_with("Lime"));
    }
}
