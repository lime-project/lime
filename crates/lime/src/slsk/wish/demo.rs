//! wish: debug demo of the wishlist and "Found on Soulseek", end to end
//! against the loopback mock (`LIME_SLSK_MOCK=1`, never the network):
//! `--open-dialog wish-demo` builds a small library with three incomplete
//! albums in `%USERPROFILE%\Music\Lime Wishlist Demo`, caches their
//! MusicBrainz releases (so the check needs no lookups), turns the
//! wishlist on, signs in to the mock (wishlist interval 20 s) and opens
//! the Missing view. With `LIME_WISH_DEMO_AUTO=1` it then also opens the
//! results of the first find, downloads the best folder and waits for the
//! album to complete, writing each stage to
//! `%LOCALAPPDATA%\Lime\wish-demo-stage.txt` (for screenshots).
//!
//! Only for a scratch profile: it adds a library folder and a watch folder.

use crate::slsk::mock::{self, DemoAlbum, DEMO_ALBUMS};
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Scan,
    Check,
    Watch,
    Found,
    Results,
    Download,
    Done,
}

pub struct Demo {
    phase: Phase,
    since: Instant,
    auto: bool,
}

fn root() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Music").join("Lime Wishlist Demo")
}

/// A valid, made-up MusicBrainz id.
fn mbid(kind: u32, k: usize) -> String {
    format!("{:08x}-5eed-4000-8000-{:012x}", 0x11e0_0000u32 + kind, k)
}

fn stage(name: &str) {
    if let Some(d) = lime_db::paths::local_dir() {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join("wish-demo-stage.txt"), name);
    }
}

/// Release lookup and search answers for `a`, as MusicBrainz sends them.
fn seed_mb(a: &DemoAlbum, k: usize) {
    let (artist, album, year, titles, ai, _) = *a;
    let rid = mbid(1, k);
    let credit = json!([{ "name": artist, "joinphrase": "", "artist": { "id": mbid(2, k), "name": artist } }]);
    let rg = json!({ "id": mbid(3, k), "title": album, "primary-type": "Album", "first-release-date": year.to_string() });
    let tracks: Vec<serde_json::Value> = titles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let ms = mock::track_secs(ai, i) * 1000;
            json!({ "position": i + 1, "number": (i + 1).to_string(), "title": t, "length": ms, "recording": { "id": mbid(4, k * 100 + i), "title": t, "length": ms } })
        })
        .collect();
    let release = json!({
        "id": rid, "title": album, "status": "Official", "date": year.to_string(), "country": "XW",
        "artist-credit": credit, "release-group": rg,
        "media": [{ "position": 1, "format": "Digital Media", "track-count": titles.len(), "tracks": tracks }],
    });
    let search = json!({ "releases": [{
        "id": rid, "score": 100, "title": album, "status": "Official", "date": year.to_string(), "country": "XW",
        "artist-credit": credit, "release-group": rg, "track-count": titles.len(),
        "media": [{ "format": "Digital Media", "track-count": titles.len() }],
    }]});
    crate::app::with(|app| {
        let _ = app.db.mb_cache_put(&lime_ops::mb::release_url(&rid), 200, release.to_string().as_bytes());
        let _ = app.db.mb_cache_put(&lime_ops::mb::search_url(album, Some(artist), true), 200, search.to_string().as_bytes());
    });
}

impl Demo {
    pub fn start() -> Demo {
        let lib = root().join("Library");
        let dl = root().join("Downloads");
        for (k, a) in DEMO_ALBUMS.iter().enumerate() {
            let dir = lib.join(a.0).join(format!("{} ({})", a.1, a.2));
            mock::demo_album(&dir, a, &mbid(1, k));
            seed_mb(a, k);
        }
        let lib_s = lib.to_string_lossy().into_owned();
        let have = crate::app::with(|a| a.db.folders().unwrap_or_default().contains(&lib_s)).unwrap_or(false);
        if have {
            crate::app::start_scan();
        } else {
            crate::app::add_folder(&lib_s);
        }
        // Downloads go to a watch folder: imported (moved into the
        // library) automatically.
        let _ = std::fs::create_dir_all(&dl);
        super::super::with(|s| {
            s.cfg.download_dir = Some(dl.to_string_lossy().into_owned());
            s.cfg.wishlist_missing = true;
        });
        super::super::save_cfg();
        if let Err(e) = super::super::add_download_dir_as_watch(&dl) {
            crate::win::message_box(&e);
        }
        if !super::super::unlocked() {
            super::super::accept_terms();
        }
        if !super::super::conn::status().is_connected() {
            super::super::login("lime_tester".into(), "mock-password".into(), true);
        }
        stage("setup");
        Demo { phase: Phase::Scan, since: Instant::now(), auto: std::env::var("LIME_WISH_DEMO_AUTO").is_ok_and(|v| v == "1") }
    }
}

fn go(d: &mut Demo, p: Phase) {
    d.phase = p;
    d.since = Instant::now();
}

fn key_of(album: &str) -> Option<String> {
    crate::app::with(|a| lime_ops::missing::stored_incomplete(&a.db).unwrap_or_default()).unwrap_or_default().into_iter().find(|r| r.album == album).map(|r| r.album_key)
}

/// UI timer: advance the demo.
pub fn step() {
    let Some((phase, since, auto)) = super::demo_state(|d| (d.phase, d.since.elapsed(), d.auto)) else { return };
    let next = match phase {
        Phase::Scan => {
            let albums = crate::app::with(|a| lime_ops::missing::local_albums(&a.db, None).map(|v| v.len()).unwrap_or(0)).unwrap_or(0);
            if since > Duration::from_secs(1) && !crate::app::is_scanning() && albums >= DEMO_ALBUMS.len() {
                crate::app::set_source(crate::app::Source::Missing);
                crate::missing_view::check(false);
                Some(Phase::Check)
            } else {
                None
            }
        }
        Phase::Check => {
            let ready = key_of(DEMO_ALBUMS[0].1).is_some() && super::status_line().is_some_and(|l| l.contains("next search"));
            if ready && since > Duration::from_secs(1) {
                stage("status");
                Some(Phase::Watch)
            } else {
                None
            }
        }
        Phase::Watch if auto => {
            if super::found_count() >= 2 {
                if let Some(k) = key_of(DEMO_ALBUMS[0].1) {
                    crate::missing_view::demo_found_details(&k);
                }
                stage("found");
                Some(Phase::Found)
            } else {
                None
            }
        }
        Phase::Found if since > Duration::from_secs(6) => {
            if let Some(k) = key_of(DEMO_ALBUMS[0].1) {
                super::show_results(&k);
            }
            stage("results");
            Some(Phase::Results)
        }
        Phase::Results if since > Duration::from_secs(6) => {
            crate::app::set_source(crate::app::Source::Missing);
            if let Some(k) = key_of(DEMO_ALBUMS[0].1) {
                let m = super::download_best(&k);
                crate::missing_view::set_note(&m);
            }
            stage("downloading");
            Some(Phase::Download)
        }
        Phase::Download if since > Duration::from_secs(3) => {
            if key_of(DEMO_ALBUMS[0].1).is_none() {
                stage("complete");
                Some(Phase::Done)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(p) = next {
        super::demo_state(|d| go(d, p));
    }
}
