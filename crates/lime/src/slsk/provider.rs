//! Missing-tracks integration: Soulseek as a `lime_ops::missing::acquire`
//! provider. "Search Soulseek" on a missing album/track opens this screen
//! with an "artist album" query and ranks candidates with
//! `match_tracklist` against the wanted songs.

use lime_ops::missing::{acquire, AcquireProvider, MissingItem};
use lime_slsk::search::WantedTrack;
use std::sync::{Arc, Mutex};

static PENDING: Mutex<Option<Vec<MissingItem>>> = Mutex::new(None);

struct Slsk;

impl AcquireProvider for Slsk {
    fn id(&self) -> &str {
        "slsk"
    }
    fn label(&self) -> String {
        "Search Soulseek".into()
    }
    /// Disabled while not connected (the Missing view greys the button).
    fn available(&self) -> bool {
        super::unlocked() && super::conn::status().is_connected()
    }
    fn acquire(&self, items: Vec<MissingItem>) -> Result<String, String> {
        if items.is_empty() {
            return Err("nothing to search for".into());
        }
        let (q, _, label) = plan(&items);
        request(items);
        // Handled on the UI thread (never blocks the caller).
        super::conn::post_request();
        Ok(format!("Searching the Soulseek network for {label} (\u{201C}{q}\u{201D})"))
    }
}

pub fn register() {
    acquire::register(Arc::new(Slsk));
}

pub fn unregister() {
    acquire::unregister("slsk");
}

pub fn request(items: Vec<MissingItem>) {
    *PENDING.lock().unwrap() = Some(items);
}

/// Query, wanted tracklist and a label for the first album in `items`;
/// further albums (discography gaps) go to the search history.
pub fn plan(items: &[MissingItem]) -> (String, Vec<WantedTrack>, String) {
    let first = &items[0];
    let same: Vec<&MissingItem> = items.iter().filter(|i| i.artist == first.artist && i.album == first.album).collect();
    let album_item = MissingItem { title: None, ..first.clone() };
    let q = if first.album.trim().is_empty() { first.search_query() } else { album_item.search_query() };
    let wanted: Vec<WantedTrack> = same.iter().filter_map(|i| i.title.as_ref().map(|t| WantedTrack { title: t.clone(), duration_secs: i.length_ms.map(|ms| ((ms + 500) / 1000) as u32) })).collect();
    let label = if wanted.is_empty() {
        format!("{} by {}", first.album, first.artist)
    } else {
        format!("{} missing songs of {} by {}", wanted.len(), first.album, first.artist)
    };
    (q, wanted, label)
}

/// Show complete album folders (vs. single files) for a missing-tracks
/// search: yes for a whole missing album (no song titles) or most of one
/// (3+ songs), no for one or two songs.
pub fn albums_for(wanted: &[WantedTrack]) -> bool {
    wanted.is_empty() || wanted.len() >= 3
}

/// UI thread: open the screen and run the pending request.
pub fn take_pending() {
    let Some(items) = PENDING.lock().unwrap().take() else { return };
    if items.is_empty() {
        return;
    }
    let (q, wanted, label) = plan(&items);
    // Other albums (e.g. several discography gaps): offer them in history.
    let mut others: Vec<String> = Vec::new();
    for i in &items {
        if i.artist != items[0].artist || i.album != items[0].album {
            let s = MissingItem { title: None, ..i.clone() }.search_query();
            if !others.contains(&s) {
                others.push(s);
            }
        }
    }
    super::with(|s| {
        for o in others.iter().rev() {
            s.cfg.push_history(o);
        }
    });
    crate::app::set_source(crate::app::Source::Soulseek);
    // Whole album wanted: complete album folders; a song or two: files.
    let albums = albums_for(&wanted);
    super::with(|s| s.complete_override = Some(albums));
    super::start_search(&q, wanted, label);
    // wish: its results may become the album's "Found on Soulseek".
    super::wish::set_search(super::with(|s| s.token).flatten(), items[0].album_key.clone());
    if !others.is_empty() {
        super::with(|s| s.note = format!("{} more albums are in the search history (\u{25BE}).", others.len()));
        super::refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_album_query_and_wanted() {
        let it = |t: &str, ms| MissingItem { artist: "Northern Lights Ensemble".into(), album: "Quiet Harbour".into(), title: Some(t.into()), length_ms: Some(ms), ..Default::default() };
        let (q, wanted, label) = plan(&[it("Undertow", 199_600), it("Ferry Lights", 15_000)]);
        assert_eq!(q, "Northern Lights Ensemble Quiet Harbour");
        assert_eq!(wanted.len(), 2);
        assert_eq!(wanted[0].duration_secs, Some(200));
        assert!(label.starts_with("2 missing songs"));
        let gap = MissingItem { artist: "AC/DC".into(), album: "Powerage".into(), ..Default::default() };
        let (q, wanted, _) = plan(&[gap]);
        assert_eq!(q, "AC DC Powerage");
        assert!(wanted.is_empty());
        // Whole album -> complete albums; single songs -> files.
        assert!(albums_for(&wanted));
        let (_, one, _) = plan(&[it("Undertow", 199_600)]);
        assert!(!albums_for(&one));
    }
}
