//! `install.json`: written by the installer next to `Lime.exe`. Its presence
//! marks an installed (not portable) copy; the updater reads the channel and
//! install folder from it and the uninstaller the list of files it may delete.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "install.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub start_menu: bool,
    pub desktop: bool,
    /// "Open audio files with Lime" (Open with… entries, never the default).
    pub assoc: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { start_menu: true, desktop: false, assoc: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallInfo {
    pub product: String,
    pub channel: String,
    pub version: String,
    pub install_dir: String,
    /// "user" (per-user, %LOCALAPPDATA%\Programs); "machine" is not offered yet.
    pub scope: String,
    pub installed_at: String,
    pub options: Options,
    /// Files the installer put in `install_dir` (relative paths). The
    /// uninstaller deletes only these.
    pub files: Vec<String>,
}

impl Default for InstallInfo {
    fn default() -> Self {
        InstallInfo {
            product: crate::manifest::PRODUCT.into(),
            channel: crate::CHANNEL.into(),
            version: crate::VERSION.into(),
            install_dir: String::new(),
            scope: "user".into(),
            installed_at: String::new(),
            options: Options::default(),
            files: Vec::new(),
        }
    }
}

impl InstallInfo {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join(FILE_NAME)
    }

    pub fn load(dir: &Path) -> Option<InstallInfo> {
        let s = std::fs::read_to_string(Self::path(dir)).ok()?;
        // Tolerate a UTF-8 BOM (e.g. after the file was edited in Notepad).
        serde_json::from_str(s.strip_prefix('\u{feff}').unwrap_or(&s)).ok()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Install info of the running executable's folder (`None` = portable).
    pub fn for_current_exe() -> Option<InstallInfo> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let mut i = Self::load(dir)?;
        if i.install_dir.is_empty() {
            i.install_dir = dir.display().to_string();
        }
        Some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let mut i = InstallInfo { install_dir: r"C:\x\Lime".into(), files: vec!["Lime.exe".into()], ..Default::default() };
        i.options.desktop = true;
        let back: InstallInfo = serde_json::from_str(&i.to_json()).unwrap();
        assert_eq!(back, i);
        let old: InstallInfo = serde_json::from_str(r#"{"version":"0.1.0-alpha.1","extra":1}"#).unwrap();
        assert!(old.options.start_menu && !old.options.assoc);
        assert_eq!(old.channel, "alpha");
    }
}
