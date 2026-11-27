//! Acquire hook: a registry of sources that can fetch missing music (e.g. a
//! Soulseek client). The missing-tracks view shows one button per
//! registered provider and hands it the selected [`MissingItem`]s; with no
//! provider registered the buttons are simply absent.
//!
//! ```ignore
//! struct Slsk { /* client handle */ }
//! impl AcquireProvider for Slsk {
//!     fn id(&self) -> &str { "slsk" }
//!     fn label(&self) -> String { "Find on Soulseek".into() }
//!     fn acquire(&self, items: Vec<MissingItem>) -> Result<String, String> {
//!         // queue searches on the client's own thread; return at once
//!         Ok(format!("Searching Soulseek for {} songs…", items.len()))
//!     }
//! }
//! lime_ops::missing::acquire::register(std::sync::Arc::new(Slsk { .. }));
//! ```
//!
//! Downloads should land in a watch folder so the auto-import picks them up.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};

/// One thing to acquire: a track (`title` set) or a whole release / release
/// group (`title` = None). MusicBrainz ids are given when known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingItem {
    pub artist: String,
    pub album: String,
    pub title: Option<String>,
    /// Medium position and track position on the release.
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub length_ms: Option<u64>,
    pub year: Option<u32>,
    pub release_id: Option<String>,
    pub release_group_id: Option<String>,
    pub recording_id: Option<String>,
    pub artist_id: Option<String>,
    /// Library album key the item belongs to (None for discography gaps).
    pub album_key: Option<String>,
}

impl MissingItem {
    /// A plain search phrase ("Artist Album Title"), punctuation removed —
    /// what a peer-to-peer search box expects.
    pub fn search_query(&self) -> String {
        let mut parts = vec![self.artist.as_str()];
        match &self.title {
            Some(t) => parts.push(t),
            None => parts.push(&self.album),
        }
        let q = parts.join(" ");
        q.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
    }

    /// Whole album / release group rather than one track.
    pub fn is_album(&self) -> bool {
        self.title.is_none()
    }
}

/// A source that can fetch missing music.
pub trait AcquireProvider: Send + Sync {
    /// Stable id ("slsk").
    fn id(&self) -> &str;
    /// Button text ("Find on Soulseek").
    fn label(&self) -> String;
    /// False while the provider cannot take requests (e.g. not logged in);
    /// the button is shown disabled.
    fn available(&self) -> bool {
        true
    }
    /// Queue `items`; must not block (do the work on the provider's own
    /// thread). Returns a short status line for the UI, or an error.
    fn acquire(&self, items: Vec<MissingItem>) -> Result<String, String>;
}

static PROVIDERS: RwLock<Vec<Arc<dyn AcquireProvider>>> = RwLock::new(Vec::new());

/// Register a provider (replaces one with the same id).
pub fn register(p: Arc<dyn AcquireProvider>) {
    let mut v = PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
    v.retain(|x| x.id() != p.id());
    v.push(p);
}

pub fn unregister(id: &str) {
    PROVIDERS.write().unwrap_or_else(|e| e.into_inner()).retain(|x| x.id() != id);
}

/// Registered providers, in registration order.
pub fn providers() -> Vec<Arc<dyn AcquireProvider>> {
    PROVIDERS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Hand `items` to provider `id`.
pub fn acquire(id: &str, items: Vec<MissingItem>) -> Result<String, String> {
    let p = providers().into_iter().find(|p| p.id() == id).ok_or_else(|| format!("no provider {id:?}"))?;
    if !p.available() {
        return Err(format!("{} is not available right now", p.label()));
    }
    p.acquire(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake(Mutex<Vec<MissingItem>>);
    impl AcquireProvider for Fake {
        fn id(&self) -> &str {
            "fake"
        }
        fn label(&self) -> String {
            "Fake".into()
        }
        fn acquire(&self, items: Vec<MissingItem>) -> Result<String, String> {
            let n = items.len();
            self.0.lock().unwrap().extend(items);
            Ok(format!("queued {n}"))
        }
    }

    #[test]
    fn registry_and_query() {
        let f = Arc::new(Fake(Mutex::new(Vec::new())));
        register(f.clone());
        register(f.clone());
        assert_eq!(providers().iter().filter(|p| p.id() == "fake").count(), 1);
        let it = MissingItem { artist: "AC/DC".into(), album: "Back in Black".into(), title: Some("Hells Bells (Live)".into()), ..Default::default() };
        assert_eq!(it.search_query(), "AC DC Hells Bells Live");
        assert_eq!(acquire("fake", vec![it.clone()]).unwrap(), "queued 1");
        assert_eq!(f.0.lock().unwrap()[0], it);
        assert!(acquire("nope", vec![]).is_err());
        unregister("fake");
        assert!(providers().iter().all(|p| p.id() != "fake"));
    }
}
