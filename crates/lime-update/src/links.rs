//! Every external link Lime shows or contacts lives here: one place to
//! fill in once the repository and website exist.
//!
//! The values come from `[workspace.package] repository` / `homepage` in the
//! root `Cargo.toml` (the single place to set them; lime-rip's User-Agent
//! reads the same `homepage`). PLACEHOLDERS: `OWNER` / `REPO` are the same
//! placeholders the website uses (`site/src/config.ts`: `REPO_URL`,
//! `SITE_URL_DEFAULT` + `BASE_PATH_DEFAULT`). Replace them in both places
//! together.

/// GitHub repository (source code).
pub const REPO_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Public website (`SITE_URL` + `BASE_PATH` of the site).
pub const SITE_URL: &str = concat!(env!("CARGO_PKG_HOMEPAGE"), "/");

/// The project's canonical URL: what Lime names as its home page and
/// contact (About box "Website", network User-Agent contact strings).
pub const PROJECT_URL: &str = SITE_URL;

/// All releases.
pub const RELEASES_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");

/// New issue form (bug reports).
pub const NEW_ISSUE_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new");

/// Release page of one version (`<repo>/releases/tag/v<version>`, the tag
/// scheme of the website's `releasePage`).
pub fn release_page(version: &str) -> String {
    format!("{RELEASES_URL}/tag/v{version}")
}

/// Download folder of one version's release assets
/// (`<repo>/releases/download/v<version>`).
pub fn release_download_base(version: &str) -> String {
    format!("{RELEASES_URL}/download/v{version}")
}

/// True while the links still hold the `OWNER` / `REPO` placeholders.
pub fn is_placeholder() -> bool {
    [REPO_URL, SITE_URL, RELEASES_URL, NEW_ISSUE_URL].iter().any(|u| u.contains("OWNER") || u.contains("/REPO"))
}

/// Only plain `https://` URLs without whitespace or control characters
/// may be handed to the shell.
pub fn is_safe_https(url: &str) -> bool {
    url.len() > "https://".len() && url.starts_with("https://") && !url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_consistent_https() {
        for u in [REPO_URL, SITE_URL, PROJECT_URL, RELEASES_URL, NEW_ISSUE_URL] {
            assert!(is_safe_https(u), "{u}");
        }
        assert!(RELEASES_URL.starts_with(REPO_URL) && NEW_ISSUE_URL.starts_with(REPO_URL));
        assert!(!is_safe_https("http://example.com"));
        assert!(!is_safe_https("file:///C:/Windows"));
        assert!(!is_safe_https("https://a b"));
        assert!(!is_safe_https("https://"));
    }
}
