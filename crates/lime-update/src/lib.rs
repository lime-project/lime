//! Release plumbing shared by Lime, the installer and the packager:
//!
//! * the version (single source: `[workspace.package] version` in the root
//!   `Cargo.toml`) and build info,
//! * [`version`]: SemVer parsing and pre-release ordering,
//! * [`manifest`]: the signed update feed (Ed25519),
//! * [`install`]: `install.json` written by the installer,
//! * [`client`] (feature `net`): HTTPS feed check, verified download and
//!   hand-off to the installer.

#![forbid(unsafe_code)]
pub mod install;
pub mod links;
pub mod manifest;
pub mod notices;
pub mod version;
#[cfg(feature = "net")]
pub mod client;

use std::io::Write as _;
use std::path::PathBuf;

/// The Lime version of this build ("0.1.0-alpha.1").
pub const VERSION: &str = env!("LIME_VERSION");
/// Build date (UTC, YYYY-MM-DD).
pub const BUILD_DATE: &str = env!("LIME_BUILD_DATE");
/// Short git commit, empty when not built from a git checkout.
pub const GIT_HASH: &str = env!("LIME_GIT_HASH");
/// Default update channel of this build.
pub const CHANNEL: &str = "alpha";
/// smtc: explicit AppUserModelID of Lime.exe (installed copies) and of the
/// installer's shortcuts: Windows resolves the media flyout's app name and
/// icon (and the taskbar grouping) through the shortcut carrying it.
pub const APP_USER_MODEL_ID: &str = "Lime.Lime";

/// Update feed URL; `{channel}` is replaced by the channel name. Served by
/// the website (`site/public/updates/<channel>.json`); the address comes
/// from `[workspace.package] homepage` in the root `Cargo.toml`.
pub const UPDATE_FEED_URL: &str = concat!(env!("CARGO_PKG_HOMEPAGE"), "/updates/{channel}.json");
/// Test-only override of the feed URL (e.g. `http://127.0.0.1:PORT/alpha.json`).
/// Honoured only when [`DEV_MODE`] is on.
pub const FEED_ENV: &str = "LIME_UPDATE_FEED";

/// Debug builds, or release builds with the `dev-feed` feature: the
/// [`FEED_ENV`] override and plain-http loopback URLs are accepted. Off in
/// shipped release builds, so neither an environment variable nor a local
/// listener can redirect the updater.
pub const DEV_MODE: bool = cfg!(debug_assertions) || cfg!(feature = "dev-feed");

/// Trusted update-signing public keys: one base64 Ed25519 key per line.
/// Swap the key by editing `crates/lime-update/keys/release_ed25519.pub`.
pub const RELEASE_KEYS: &str = include_str!("../keys/release_ed25519.pub");

pub fn version() -> version::Version {
    version::Version::parse(VERSION).expect("valid crate version")
}

/// "0.1.0-alpha.1 (2026-11-25)" or "0.1.0-alpha.1 (2026-11-25, 1a2b3c4d5e)".
pub fn build_info() -> String {
    if GIT_HASH.is_empty() {
        format!("{VERSION} ({BUILD_DATE})")
    } else {
        format!("{VERSION} ({BUILD_DATE}, {GIT_HASH})")
    }
}

/// Pre-release stage for the title bar ("alpha"), empty for a release.
pub fn stage() -> String {
    version().stage().unwrap_or("").to_string()
}

pub fn trusted_keys() -> Vec<ed25519_dalek::VerifyingKey> {
    manifest::parse_key_list(RELEASE_KEYS)
}

/// True while the embedded key is the development key (see the key file).
pub fn is_dev_key() -> bool {
    RELEASE_KEYS.contains("DEV KEY")
}

pub fn feed_url(channel: &str) -> String {
    feed_url_from(channel, std::env::var(FEED_ENV).ok(), DEV_MODE)
}

/// [`feed_url`] with the environment value and build mode passed in: the
/// override is ignored unless `dev`.
pub fn feed_url_from(channel: &str, env_override: Option<String>, dev: bool) -> String {
    match env_override {
        Some(u) if dev && !u.trim().is_empty() => u.trim().to_string(),
        _ => UPDATE_FEED_URL.replace("{channel}", channel),
    }
}

/// The cache folder (downloads, logs). Same folder as
/// `lime_db::paths::local_dir` (this crate stays free of the database):
/// `%LOCALAPPDATA%\Lime`, `~/Library/Caches/Lime` on macOS,
/// `$XDG_CACHE_HOME/lime` elsewhere.
pub fn local_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|a| PathBuf::from(a).join("Lime"))
    }
    #[cfg(not(windows))]
    {
        let home = || std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        if cfg!(target_os = "macos") {
            return home().map(|h| h.join("Library/Caches/Lime"));
        }
        let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".cache")))?;
        Some(base.join("lime"))
    }
}

/// Where downloaded setups are kept until installed.
pub fn updates_dir() -> Option<PathBuf> {
    local_dir().map(|d| d.join("updates"))
}

pub fn log_path() -> Option<PathBuf> {
    local_dir().map(|d| d.join("logs").join("update.log"))
}

/// Append a timestamped line to the update log (best effort).
pub fn log(msg: &str) {
    if let Some(p) = log_path() {
        log_to(&p, msg);
    }
}

pub fn log_to(p: &std::path::Path, msg: &str) {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Keep the log small: start over past 1 MB.
    if std::fs::metadata(p).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::remove_file(p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} [{}] {}", now_utc(), std::process::id(), msg);
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// (year, month, day) of a Unix time (UTC).
pub fn civil(secs: u64) -> (i64, u32, u32) {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

pub fn today() -> String {
    let (y, m, d) = civil(unix_now());
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn now_utc() -> String {
    let s = unix_now();
    let (y, m, d) = civil(s);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", s / 3600 % 24, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_constants() {
        assert!(version().is_prerelease() || !VERSION.contains('-'));
        assert_eq!(BUILD_DATE.len(), 10);
        assert!(build_info().starts_with(VERSION));
        assert!(!trusted_keys().is_empty(), "embedded key list must parse");
    }

    #[test]
    fn feed_override_only_in_dev_builds() {
        let evil = Some("http://127.0.0.1:1/alpha.json".to_string());
        assert_eq!(feed_url_from("alpha", evil.clone(), false), UPDATE_FEED_URL.replace("{channel}", "alpha"));
        assert_eq!(feed_url_from("alpha", evil.clone(), true), "http://127.0.0.1:1/alpha.json");
        assert_eq!(feed_url_from("beta", Some("  ".into()), true), UPDATE_FEED_URL.replace("{channel}", "beta"));
        // Shipped release builds (no debug assertions, no dev-feed) ignore it.
        if !cfg!(debug_assertions) && !cfg!(feature = "dev-feed") {
            assert!(!DEV_MODE);
        }
    }

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(951_782_400), (2000, 2, 29));
        assert_eq!(civil(1_795_564_800), (2026, 11, 25));
    }
}
