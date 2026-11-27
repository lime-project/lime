//! Soulseek settings (`%APPDATA%\Lime\soulseek.json`, separate from
//! `settings.json`): the accepted agreement, the account (password only
//! ever stored DPAPI-encrypted for the current Windows user), network,
//! folders, search history/filters and sharing (off by default).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Bump when the agreement text changes materially: everyone is asked again.
pub const TERMS_VERSION: u32 = 1;

/// wish: wishlist sizes offered in Preferences (0 = all albums).
pub const WISHLIST_SIZES: [u32; 5] = [50, 100, 200, 500, 0];
pub const WISHLIST_DEFAULT: u32 = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlskSettings {
    /// Agreement version the user accepted (0 = never / revoked).
    pub terms_version: u32,
    /// When it was accepted (Unix seconds).
    pub terms_accepted_at: Option<u64>,
    pub username: String,
    /// DPAPI blob (hex) of the password; only with `remember`.
    pub password_dpapi: Option<String>,
    pub remember: bool,
    /// Connect when Lime starts (needs a remembered password).
    pub auto_connect: bool,
    pub listen_port: u16,
    pub upnp: bool,
    /// None = the default (`%USERPROFILE%\Music\Lime Downloads`).
    pub download_dir: Option<String>,
    /// None = `%LOCALAPPDATA%\Lime\Soulseek Incomplete`.
    pub incomplete_dir: Option<String>,
    /// How "Import" adds finished downloads outside watch folders:
    /// `in_place`, `copy` or `move` (lime_ops::import::Mode).
    pub import_mode: String,
    /// Album covers from Soulseek (see [`CoverMode`]); `None` only while
    /// loading an older file (then taken from `fetch_cover`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_mode: Option<CoverMode>,
    /// Older files: "Fetch album cover from the folder" (read, never
    /// written; migrated to `cover_mode`).
    #[serde(skip_serializing)]
    pub fetch_cover: Option<bool>,
    /// Recent searches, newest first.
    pub history: Vec<String>,
    pub filter: FilterPrefs,
    /// "score" | "speed" | "size"
    pub sort: String,
    pub share: SharePrefs,
    /// Advanced: check each downloaded song against the search filter
    /// (by its real contents, not just its name). On by default.
    pub check_files: bool,
    /// Advanced: decode FLAC files fully and compare the audio checksum.
    pub verify_flac: bool,
    /// Keep looking for albums with missing songs in the background (the
    /// Soulseek wishlist, at the server's interval). Off by default.
    pub wishlist_missing: bool,
    /// wish: how many of those albums the wishlist keeps looking for (the
    /// most wanted first; 0 = all of them).
    pub wishlist_albums: u32,
}

/// What Lime does with the images of a remote album folder. Every image is
/// only ever fetched into quarantine and re-encoded from pixels before it
/// is used, whatever the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoverMode {
    /// Show the (safe) candidates; nothing is fetched until the user
    /// previews or picks one. The default.
    #[default]
    Ask,
    /// Pick and fetch the best-named image automatically.
    Auto,
    /// Never fetch images (embedded art / Cover Art Archive still apply).
    Never,
}

impl CoverMode {
    pub const ALL: [CoverMode; 3] = [CoverMode::Ask, CoverMode::Auto, CoverMode::Never];
    pub fn label(self) -> &'static str {
        match self {
            CoverMode::Ask => "Let me choose",
            CoverMode::Auto => "Download automatically",
            CoverMode::Never => "Never",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterPrefs {
    pub lossless: bool,
    /// kbps; 0 = any.
    pub min_bitrate: u32,
    /// Index into [`QUALITIES`].
    pub min_quality: usize,
    pub free_slot: bool,
    /// 0 = any.
    pub max_queue: u32,
    pub complete: bool,
}

impl Default for FilterPrefs {
    fn default() -> Self {
        FilterPrefs { lossless: false, min_bitrate: 0, min_quality: 0, free_slot: false, max_queue: 0, complete: false }
    }
}

/// Minimum sample rate / bit depth choices: (label, bits, rate).
pub const QUALITIES: [(&str, u32, u32); 4] = [("Any", 0, 0), ("16/44.1", 16, 44_100), ("24/48", 24, 48_000), ("24/96", 24, 96_000)];
pub const BITRATES: [u32; 4] = [0, 192, 256, 320];
pub const QUEUES: [u32; 4] = [0, 10, 50, 200];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharePrefs {
    /// Master switch; OFF by default.
    pub enabled: bool,
    pub folders: Vec<String>,
    pub exclude: Vec<String>,
    pub upload_slots: u32,
    /// KiB/s; 0 = unlimited.
    pub speed_limit_kib: u32,
    pub max_queued_per_user: u32,
    pub banned: Vec<String>,
}

impl Default for SharePrefs {
    fn default() -> Self {
        let d = lime_slsk::ShareConfig::default();
        SharePrefs { enabled: false, folders: Vec::new(), exclude: Vec::new(), upload_slots: d.upload_slots, speed_limit_kib: d.speed_limit_kib, max_queued_per_user: d.max_queued_per_user, banned: Vec::new() }
    }
}

impl SharePrefs {
    pub fn to_config(&self) -> lime_slsk::ShareConfig {
        lime_slsk::ShareConfig {
            enabled: self.enabled && !self.folders.is_empty(),
            folders: self.folders.iter().map(|p| lime_slsk::SharedFolder { path: PathBuf::from(p), virtual_name: None }).collect(),
            exclude: self.exclude.clone(),
            upload_slots: self.upload_slots.max(1),
            speed_limit_kib: self.speed_limit_kib,
            max_queued_per_user: self.max_queued_per_user.max(1),
            banned_users: self.banned.clone(),
            ..Default::default()
        }
    }
}

impl Default for SlskSettings {
    fn default() -> Self {
        SlskSettings {
            terms_version: 0,
            terms_accepted_at: None,
            username: String::new(),
            password_dpapi: None,
            remember: true,
            auto_connect: true,
            listen_port: 2234,
            upnp: true,
            download_dir: None,
            incomplete_dir: None,
            import_mode: "copy".into(),
            // Unset: `from_json` tells an older file from a new one.
            cover_mode: None,
            fetch_cover: None,
            history: Vec::new(),
            filter: FilterPrefs::default(),
            sort: "score".into(),
            share: SharePrefs::default(),
            check_files: true,
            verify_flac: true,
            wishlist_missing: false,
            wishlist_albums: WISHLIST_DEFAULT,
        }
    }
}

impl SlskSettings {
    pub fn path() -> PathBuf {
        crate::settings::Settings::dir().join("soulseek.json")
    }

    pub fn from_json(s: &str) -> Self {
        // Tolerate a UTF-8 BOM (files edited by hand / PowerShell).
        let mut s: SlskSettings = serde_json::from_str(s.trim_start_matches('\u{feff}')).unwrap_or_default();
        s.migrate();
        s
    }

    /// Older files: an explicit "Fetch album cover" off becomes "Never";
    /// anything else becomes the new default "Let me choose".
    fn migrate(&mut self) {
        if self.cover_mode.is_none() {
            self.cover_mode = Some(if self.fetch_cover == Some(false) { CoverMode::Never } else { CoverMode::Ask });
        }
        self.fetch_cover = None;
    }

    pub fn cover_mode(&self) -> CoverMode {
        self.cover_mode.unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).map(|s| Self::from_json(&s)).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, self.to_json()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// The current agreement was accepted.
    pub fn unlocked(&self) -> bool {
        self.terms_version == TERMS_VERSION && self.terms_accepted_at.is_some()
    }

    pub fn accept_terms(&mut self, now: u64) {
        self.terms_version = TERMS_VERSION;
        self.terms_accepted_at = Some(now);
    }

    pub fn revoke_terms(&mut self) {
        self.terms_version = 0;
        self.terms_accepted_at = None;
    }

    pub fn download_dir(&self) -> PathBuf {
        match self.download_dir.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(d) => PathBuf::from(d),
            None => default_download_dir(),
        }
    }

    pub fn incomplete_dir(&self) -> PathBuf {
        match self.incomplete_dir.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(d) => PathBuf::from(d),
            None => self.incomplete_dir_default(),
        }
    }

    /// Outside the downloads folder: a watch folder must never see `.part`
    /// files.
    pub fn incomplete_dir_default(&self) -> PathBuf {
        lime_db::paths::local_dir().unwrap_or_else(std::env::temp_dir).join("Soulseek Incomplete")
    }

    /// Remember a search (newest first, no duplicates, at most 20).
    pub fn push_history(&mut self, q: &str) {
        let q = q.trim();
        if q.is_empty() {
            return;
        }
        self.history.retain(|h| !h.eq_ignore_ascii_case(q));
        self.history.insert(0, q.to_string());
        self.history.truncate(20);
    }
}

/// `%USERPROFILE%\Music\Lime Downloads`.
pub fn default_download_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join("Music").join("Lime Downloads")
}

/// "2026-11-25" for Unix seconds (UTC).
pub fn fmt_date(secs: u64) -> String {
    // Civil-from-days (Howard Hinnant).
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ------------------------------------------------------------------ DPAPI --

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

const ENTROPY: &[u8] = b"Lime Soulseek password v1";

/// Encrypt for the current Windows user (DPAPI, user scope). Hex blob.
#[cfg(windows)]
pub fn protect(secret: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let mut data = secret.as_bytes().to_vec();
    let mut ent = ENTROPY.to_vec();
    let inp = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
    let ent_b = CRYPT_INTEGER_BLOB { cbData: ent.len() as u32, pbData: ent.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe { CryptProtectData(&inp, std::ptr::null(), &ent_b, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) } != 0;
    // Wipe the plain copy.
    data.iter_mut().for_each(|b| *b = 0);
    if !ok || out.pbData.is_null() {
        return None;
    }
    let blob = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as _) };
    Some(hex(&blob))
}

/// Decrypt a blob from [`protect`] (same Windows user only).
#[cfg(windows)]
pub fn unprotect(blob_hex: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let mut blob = unhex(blob_hex)?;
    let mut ent = ENTROPY.to_vec();
    let inp = CRYPT_INTEGER_BLOB { cbData: blob.len() as u32, pbData: blob.as_mut_ptr() };
    let ent_b = CRYPT_INTEGER_BLOB { cbData: ent.len() as u32, pbData: ent.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe { CryptUnprotectData(&inp, std::ptr::null_mut(), &ent_b, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) } != 0;
    if !ok || out.pbData.is_null() {
        return None;
    }
    let plain = unsafe { std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize) };
    let s = String::from_utf8(plain.to_vec()).ok();
    plain.iter_mut().for_each(|b| *b = 0);
    unsafe { LocalFree(out.pbData as _) };
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_locked_and_not_sharing() {
        let s = SlskSettings::default();
        assert!(!s.unlocked());
        assert!(!s.share.enabled);
        assert!(!s.share.to_config().enabled);
        assert!(s.password_dpapi.is_none());
        // Covers: "Let me choose" by default.
        assert_eq!(s.cover_mode(), CoverMode::Ask);
        // Download checks on by default, also for older files.
        assert!(s.check_files && s.verify_flac);
        let old = SlskSettings::from_json(r#"{"username":"x"}"#);
        assert!(old.check_files && old.verify_flac);
    }

    /// The old "Fetch album cover from the folder" boolean: explicit false
    /// → Never, true / missing → Let me choose; the new value persists and
    /// the old key is not written again.
    #[test]
    fn cover_mode_migration() {
        let m = |j: &str| SlskSettings::from_json(j).cover_mode();
        assert_eq!(m(r#"{"username":"x"}"#), CoverMode::Ask);
        assert_eq!(m(r#"{"fetch_cover":true}"#), CoverMode::Ask);
        assert_eq!(m(r#"{"fetch_cover":false}"#), CoverMode::Never);
        assert_eq!(m(r#"{"cover_mode":"auto","fetch_cover":false}"#), CoverMode::Auto);
        assert_eq!(m(r#"{"cover_mode":"never"}"#), CoverMode::Never);
        assert_eq!(m("not json"), CoverMode::Ask);
        let mut s = SlskSettings::from_json(r#"{"fetch_cover":false,"username":"bob"}"#);
        let j = s.to_json();
        assert!(!j.contains("fetch_cover") && j.contains(r#""cover_mode": "never""#), "{j}");
        s.cover_mode = Some(CoverMode::Auto);
        let back = SlskSettings::from_json(&s.to_json());
        assert_eq!((back.cover_mode(), back.username.as_str()), (CoverMode::Auto, "bob"));
        assert_eq!(CoverMode::ALL.map(|c| c.label()), ["Let me choose", "Download automatically", "Never"]);
    }

    #[test]
    fn terms_version_gate() {
        let mut s = SlskSettings::default();
        s.accept_terms(1_764_028_800);
        assert!(s.unlocked());
        assert_eq!(fmt_date(1_764_028_800), "2025-11-25");
        let back = SlskSettings::from_json(&s.to_json());
        assert!(back.unlocked());
        // An older accepted version asks again.
        let old = SlskSettings::from_json(r#"{"terms_version":0,"terms_accepted_at":5}"#);
        assert!(!old.unlocked());
        s.revoke_terms();
        assert!(!s.unlocked());
    }

    #[test]
    fn history_dedup() {
        let mut s = SlskSettings::default();
        s.push_history("a b");
        s.push_history("c");
        s.push_history("A B");
        assert_eq!(s.history, vec!["A B".to_string(), "c".into()]);
    }

    #[test]
    fn sharing_needs_folders() {
        let mut p = SharePrefs { enabled: true, ..Default::default() };
        assert!(!p.to_config().enabled);
        p.folders.push("C:\\Music".into());
        assert!(p.to_config().enabled);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_never_plain() {
        let blob = protect("hunter2-secret").expect("dpapi");
        assert!(!blob.contains(&hex(b"hunter2")));
        assert_eq!(unprotect(&blob).as_deref(), Some("hunter2-secret"));
        assert!(unprotect("zz").is_none());
    }
}
