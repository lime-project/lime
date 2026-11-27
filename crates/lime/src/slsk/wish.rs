//! wish: the Soulseek wishlist of albums with missing songs, and what it
//! (or a "Search Soulseek" from the Missing view) found.
//!
//! **Plan.** Preferences ▸ Soulseek ▸ Advanced turns the albums from the
//! Missing view's last check into wishes ("artist album"). The server
//! searches one wish per interval (often about 12 minutes), so a long list
//! needs an order. Which albums are on the list (up to the size chosen in
//! Preferences): the ones most likely to be finished soon, by [`weight`]:
//! a high have/total ratio, few songs missing, newly found incomplete.
//! In what order: never searched first, then the longest wait (weighted).
//! An album searched less than [`cooldown`] ago is held back. Albums that
//! were dismissed, became complete or already have a fresh find are not
//! on the list.
//!
//! **Found.** Results of a wish (or of the Missing view's search for the
//! album) are matched with `match_tracklist` against the album's missing
//! songs, after the user's own filters (lossless, bitrate, quality, free
//! slot, queue). Folders with every missing song are kept, complete
//! folders first. Finds are stored with their time in
//! `%APPDATA%\Lime\soulseek-wishlist.json` and expire after
//! [`FOUND_DAYS`] days or when the album is complete.

use super::config::{self, FilterPrefs};
use super::model::{self, Sort};
use lime_ops::missing::{AlbumReport, MissingItem};
use lime_slsk::search::{AlbumCandidate, WantedTrack};
use lime_slsk::FileEntry;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Finds are shown this long (unless the album becomes complete first).
pub const FOUND_DAYS: u64 = 7;
/// Folders kept per find.
const KEEP: usize = 8;

// ------------------------------------------------------------------ store --

/// A file of a found folder (what the search result said).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileRec {
    pub path: String,
    pub size: u64,
    pub attrs: Vec<(u32, u32)>,
}

/// One folder that has every missing song.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FoundCand {
    pub user: String,
    pub dir: String,
    pub files: Vec<FileRec>,
    pub free_slot: bool,
    pub avg_speed: u32,
    pub queue_length: u32,
    /// "FLAC 16/44.1"
    pub format: String,
    /// Holds the whole album (at least as many songs as the release).
    pub complete: bool,
    pub tracks: u32,
    pub score: f64,
}

impl FoundCand {
    pub fn key(&self) -> (String, String) {
        (self.user.clone(), self.dir.clone())
    }
    pub fn candidate(&self) -> AlbumCandidate {
        AlbumCandidate {
            user: self.user.clone(),
            dir: self.dir.clone(),
            files: self.files.iter().map(|f| FileEntry { path: f.path.clone(), size: f.size, extension: String::new(), attrs: f.attrs.clone() }).collect(),
            free_slot: self.free_slot,
            avg_speed: self.avg_speed,
            queue_length: self.queue_length,
        }
    }
    fn slot_text(&self) -> String {
        if self.free_slot {
            "free slot".into()
        } else if self.queue_length > 0 {
            format!("{} in queue", self.queue_length)
        } else {
            "no free slot".into()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    /// When it was (last) found, Unix seconds.
    pub at: u64,
    /// "wishlist" or "search".
    pub via: String,
    pub query: String,
    /// Missing songs when it was found.
    pub missing: u32,
    pub cands: Vec<FoundCand>,
    /// "Download best" queued this folder (user, dir).
    pub queued: Option<(String, String)>,
    /// Its download was handed to the downloads / watch folder.
    pub delivered: bool,
}

impl Found {
    pub fn complete_count(&self) -> usize {
        self.cands.iter().filter(|c| c.complete).count()
    }
    pub fn fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.at) < FOUND_DAYS * 86_400
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub term: String,
    /// First seen with missing songs (Unix seconds).
    pub first_seen: u64,
    pub last_searched: Option<u64>,
    pub searches: u32,
    pub found: Option<Found>,
}

/// Per album key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub albums: BTreeMap<String, Entry>,
}

impl Store {
    pub fn path() -> PathBuf {
        crate::settings::Settings::dir().join("soulseek-wishlist.json")
    }
    pub fn load() -> Store {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
    /// Fresh finds (albums still incomplete: complete ones are pruned).
    pub fn found_count(&self, now: u64) -> usize {
        self.albums.values().filter(|e| e.found.as_ref().is_some_and(|f| f.fresh(now))).count()
    }
}

// ------------------------------------------------------------------- plan --

/// The wish for an album: "artist album" as on the release.
pub fn term_of(r: &AlbumReport) -> String {
    let pick = |a: &str, b: &str| if a.trim().is_empty() { b.to_string() } else { a.to_string() };
    MissingItem { artist: pick(&r.release.artist, &r.artist), album: pick(&r.release.title, &r.album), ..Default::default() }.search_query()
}

/// How much an album is wanted: 1 plus its have/total ratio, plus up to
/// 0.5 for few missing songs (0.5 for one), plus up to 1 while it is new
/// to the Missing view (fading over a week).
pub fn weight(r: &AlbumReport, first_seen: u64, now: u64) -> f64 {
    let have = r.have as f64 / r.total.max(1) as f64;
    let missing = r.total.saturating_sub(r.have).max(1) as f64;
    let age = now.saturating_sub(first_seen) as f64;
    let week = 7.0 * 86_400.0;
    let fresh = if age < week { 1.0 - age / week } else { 0.0 };
    1.0 + have + 0.5 / missing + fresh
}

/// An album searched less than this long ago is not searched again: 60
/// wishlist intervals (12 h at the usual 12 minutes), at most 12 h.
pub fn cooldown(interval: Option<Duration>) -> u64 {
    interval.map_or(12 * 3600, |i| (i.as_secs() * 60).clamp(60, 12 * 3600))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub key: String,
    pub term: String,
    /// Held back until (Unix seconds).
    pub hold_until: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// In search order.
    pub items: Vec<Planned>,
    /// Incomplete albums that could be wishes (before the size limit).
    pub candidates: usize,
    /// Albums left out because they have a fresh find.
    pub found: usize,
}

/// Update `store` for the current incomplete albums (new ones get a first
/// seen time; finds expire; albums no longer incomplete are dropped) and
/// plan the wishlist: up to `cap` albums (0 = all).
pub fn plan(reports: &[AlbumReport], store: &mut Store, cap: usize, now: u64, cooldown: u64) -> Plan {
    let keys: HashSet<&str> = reports.iter().map(|r| r.album_key.as_str()).collect();
    store.albums.retain(|k, _| keys.contains(k.as_str()));
    for e in store.albums.values_mut() {
        if e.found.as_ref().is_some_and(|f| !f.fresh(now)) {
            e.found = None;
        }
    }
    let mut pool: Vec<(f64, u64, &AlbumReport)> = Vec::new();
    let mut seen_terms: HashSet<String> = HashSet::new();
    let mut found = 0;
    for r in reports {
        let term = term_of(r);
        let e = store.albums.entry(r.album_key.clone()).or_insert_with(|| Entry { term: term.clone(), first_seen: now, ..Default::default() });
        e.term = term.clone();
        if e.found.is_some() {
            found += 1;
            continue;
        }
        if !lime_slsk::SearchQuery::parse(&term).is_searchable() || !seen_terms.insert(term.to_lowercase()) {
            continue;
        }
        pool.push((weight(r, e.first_seen, now), e.first_seen, r));
    }
    let candidates = pool.len();
    // On the list: the most wanted.
    pool.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.album_key.cmp(&b.2.album_key)));
    if cap > 0 {
        pool.truncate(cap);
    }
    // In turn: never searched first (most wanted first), then the longest
    // weighted wait.
    let mut items: Vec<(bool, f64, Planned)> = pool
        .into_iter()
        .map(|(w, _, r)| {
            let e = &store.albums[&r.album_key];
            let (searched, prio) = match e.last_searched {
                None => (false, w),
                Some(t) => (true, now.saturating_sub(t) as f64 * w),
            };
            let hold = e.last_searched.map(|t| t + cooldown).filter(|&h| h > now);
            (searched, prio, Planned { key: r.album_key.clone(), term: e.term.clone(), hold_until: hold })
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(a.2.key.cmp(&b.2.key)));
    Plan { items: items.into_iter().map(|x| x.2).collect(), candidates, found }
}

// ------------------------------------------------------------------ found --

/// The album's missing songs as a wanted tracklist.
pub fn wanted_of(r: &AlbumReport) -> Vec<WantedTrack> {
    r.missing.iter().map(|m| WantedTrack { title: m.title.clone(), duration_secs: m.length_ms.map(|ms| ((ms + 500) / 1000) as u32) }).collect()
}

/// Folders among `groups` that pass the user's filters and hold every
/// missing song of `r`: complete folders first, then by score.
pub fn match_found(groups: Vec<AlbumCandidate>, r: &AlbumReport, filter: &FilterPrefs) -> Vec<FoundCand> {
    let wanted = wanted_of(r);
    if wanted.is_empty() {
        return Vec::new();
    }
    let f = FilterPrefs { complete: false, ..filter.clone() };
    let mut v: Vec<FoundCand> = model::build(groups, &f, &wanted, Sort::Score)
        .into_iter()
        .filter(|c| c.tl.as_ref().is_some_and(|m| m.is_complete()))
        .map(|c| {
            let tracks = c.c.track_count() as u32;
            FoundCand {
                user: c.c.user.clone(),
                dir: c.c.dir.clone(),
                files: c.c.files.iter().map(|f| FileRec { path: f.path.clone(), size: f.size, attrs: f.attrs.clone() }).collect(),
                free_slot: c.c.free_slot,
                avg_speed: c.c.avg_speed,
                queue_length: c.c.queue_length,
                format: c.format.clone(),
                complete: tracks >= r.total,
                tracks,
                score: c.score,
            }
        })
        .collect();
    v.sort_by(|a, b| b.complete.cmp(&a.complete).then(b.free_slot.cmp(&a.free_slot)).then(b.score.total_cmp(&a.score)).then(a.user.cmp(&b.user)));
    v.truncate(KEEP);
    v
}

/// Merge a new set of matches into a find: same folders are refreshed,
/// new ones added; true if anything new turned up.
pub fn merge(old: &mut Found, new: Vec<FoundCand>) -> bool {
    let mut grew = false;
    for c in new {
        match old.cands.iter_mut().find(|o| o.key() == c.key()) {
            Some(o) => *o = c,
            None => {
                old.cands.push(c);
                grew = true;
            }
        }
    }
    old.cands.sort_by(|a, b| b.complete.cmp(&a.complete).then(b.free_slot.cmp(&a.free_slot)).then(b.score.total_cmp(&a.score)).then(a.user.cmp(&b.user)));
    old.cands.truncate(KEEP);
    grew
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The Found pill's one fact: "Found on Soulseek: 2 complete folders"
/// (format, user and slot are in [`badge_facts`] / [`details_lines`]).
#[cfg(test)]
pub fn badge_text(f: &Found) -> String {
    badge_variants(f).into_iter().next().unwrap_or_default()
}

/// The Found pill's headline, longest first; the view draws the first one
/// that fits ("Found on Soulseek: 2 complete folders", "2 complete
/// folders", "Found: 2 folders", "On Soulseek").
pub fn badge_variants(f: &Found) -> Vec<String> {
    if f.cands.is_empty() {
        return Vec::new();
    }
    let n = f.complete_count();
    let (what, short) = if n > 0 {
        (plural(n, "complete folder", "complete folders"), plural(n, "folder", "folders"))
    } else {
        (plural(f.cands.len(), "folder with the songs", "folders with the songs"), plural(f.cands.len(), "folder", "folders"))
    };
    vec![format!("Found on Soulseek: {what}"), what, format!("Found: {short}"), "On Soulseek".into()]
}

/// Secondary facts the pill adds only while they fit: the best folder's
/// format ("FLAC 16/44.1").
pub fn badge_facts(f: &Found) -> Vec<String> {
    f.cands.first().map(|b| b.format.clone()).filter(|s| !s.is_empty()).into_iter().collect()
}

/// Plain facts for the Details expander.
pub fn details_lines(f: &Found, now: u64) -> Vec<String> {
    let via = if f.via == "search" { "your search" } else { "the wishlist" };
    let mut v = vec![format!("Found by {via} for \u{201C}{}\u{201D} {} ago; shown until {} from then.", f.query, fmt_dur(now.saturating_sub(f.at)), plural(FOUND_DAYS as usize, "day", "days"))];
    for c in &f.cands {
        let speed = if c.avg_speed > 0 { format!(" \u{b7} {}", model::fmt_speed(c.avg_speed as u64)) } else { String::new() };
        v.push(format!("{}: {} \u{b7} {} songs \u{b7} {}{} \u{b7} {}{}", c.user, c.dir, c.tracks, c.format, if c.complete { " \u{b7} complete" } else { "" }, c.slot_text(), speed));
    }
    v
}

/// "7 min", "40 h", "3 days".
pub fn fmt_dur(secs: u64) -> String {
    match secs {
        0..=89 => format!("{} s", secs.max(1)),
        90..=5399 => format!("{} min", (secs + 30) / 60),
        5400..=259_199 => format!("{} h", (secs + 1800) / 3600),
        _ => format!("{} days", (secs + 43_200) / 86_400),
    }
}

/// The Missing view's wishlist line.
pub fn status_text(on: bool, connected: bool, p: &Plan, interval: Option<Duration>, next_in: Option<Duration>) -> Option<String> {
    if !on {
        return None;
    }
    let n = p.items.len();
    let mut s = if n < p.candidates { format!("Wishlist: {} of {} albums", n, p.candidates) } else { format!("Wishlist: {}", plural(n, "album", "albums")) };
    if n == 0 {
        s = if p.found > 0 { "Wishlist: every album with missing songs has a find".to_string() } else { "Wishlist: no albums to look for".to_string() };
        return Some(s);
    }
    if !connected {
        s.push_str(" \u{b7} paused while Soulseek is disconnected");
        return Some(s);
    }
    match (interval, next_in) {
        (None, _) => s.push_str(" \u{b7} waiting for the server\u{2019}s search interval"),
        (Some(_), None) => {}
        (Some(iv), Some(next)) => {
            s.push_str(&format!(" \u{b7} next search in {}", fmt_dur(next.as_secs())));
            let each = (iv.as_secs() * n as u64).max(cooldown(Some(iv)));
            s.push_str(&format!(" \u{b7} each album about every {}", fmt_dur(each)));
        }
    }
    Some(s)
}

/// The Missing row's sidebar indicator with the number of found albums.
pub fn with_found(ind: Option<crate::status::Indicator>, found: usize) -> Option<crate::status::Indicator> {
    if found == 0 {
        return ind;
    }
    let mut i = ind.unwrap_or_default();
    i.found = crate::status::count_badge(found);
    if !i.tip.is_empty() {
        i.tip.push('\n');
    }
    i.tip.push_str(&format!("{} found on Soulseek", plural(found, "album", "albums")));
    Some(i)
}

// ---------------------------------------------------------------- runtime --

#[derive(Default)]
struct W {
    loaded: bool,
    store: Store,
    reports: Vec<AlbumReport>,
    plan: Plan,
    /// Wish token → album key.
    tokens: HashMap<u32, String>,
    /// Wish tokens with new results (since).
    dirty: HashMap<u32, Instant>,
    /// The Soulseek view's search started from the Missing view: (token,
    /// album key).
    search: Option<(u32, String)>,
    /// Groups of a found folder queued by "Download best" (for folder
    /// stats and the fallback when the listing never comes).
    groups: Vec<AlbumCandidate>,
    /// A found download was delivered: check the album again (since).
    recheck: Option<Instant>,
    demo: Option<demo::Demo>,
}

thread_local! {
    static WS: RefCell<W> = RefCell::new(W::default());
}

fn ws<R>(f: impl FnOnce(&mut W) -> R) -> Option<R> {
    WS.with(|w| w.try_borrow_mut().ok().map(|mut w| {
        if !w.loaded {
            w.loaded = true;
            w.store = Store::load();
        }
        f(&mut w)
    }))
}

fn reports_from_db() -> Vec<AlbumReport> {
    crate::app::with(|a| lime_ops::missing::stored_incomplete(&a.db).unwrap_or_default()).unwrap_or_default()
}

/// Re-plan from the Missing view's stored results and give the client the
/// wishlist (empty when the preference is off).
pub fn sync() {
    let reports = reports_from_db();
    let (on, cap) = super::with(|s| (s.cfg.wishlist_missing, s.cfg.wishlist_albums as usize)).unwrap_or((false, 0));
    let client = super::conn::client();
    let interval = client.as_ref().and_then(|c| c.wishlist_interval());
    let now = config::now_unix();
    let plan = ws(|w| {
        w.reports = reports.clone();
        let p = plan(&reports, &mut w.store, cap, now, cooldown(interval));
        w.store.save();
        w.plan = p.clone();
        p
    })
    .unwrap_or_default();
    let Some(c) = client else { return };
    let at = |u: u64| Instant::now() + Duration::from_secs(u.saturating_sub(now));
    let list: Vec<(String, Option<Instant>)> = if on { plan.items.iter().map(|p| (p.term.clone(), p.hold_until.map(at))).collect() } else { Vec::new() };
    let tokens = c.set_wishlist_plan(&list);
    let by_term: HashMap<String, String> = plan.items.iter().map(|p| (p.term.to_lowercase(), p.key.clone())).collect();
    ws(|w| w.tokens = tokens.iter().filter_map(|(t, k)| by_term.get(&t.to_lowercase()).map(|key| (*k, key.clone()))).collect());
    super::with(|s| s.wishes = tokens.into_iter().map(|(t, k)| (k, t)).collect());
    crate::missing_view::refresh();
}

/// A wish token got results.
pub fn on_results(token: u32) -> bool {
    ws(|w| {
        if w.tokens.contains_key(&token) {
            w.dirty.entry(token).or_insert_with(Instant::now);
            true
        } else {
            false
        }
    })
    .unwrap_or(false)
}

/// The server searched a wish: note it and re-plan (it moves to the back).
pub fn on_searched(token: u32) {
    flush(true);
    let now = config::now_unix();
    ws(|w| {
        if let Some(key) = w.tokens.get(&token).cloned() {
            if let Some(e) = w.store.albums.get_mut(&key) {
                e.last_searched = Some(now);
                e.searches += 1;
            }
        }
    });
    sync();
}

/// Record a find for `key`; true if it is new or grew.
fn record(key: &str, cands: Vec<FoundCand>, via: &str, query: &str) -> bool {
    if cands.is_empty() {
        return false;
    }
    let now = config::now_unix();
    ws(|w| {
        let missing = w.reports.iter().find(|r| r.album_key == key).map(|r| r.missing.len() as u32).unwrap_or(0);
        let e = w.store.albums.entry(key.to_string()).or_default();
        let grew = match &mut e.found {
            Some(f) => {
                let g = merge(f, cands);
                f.at = now;
                f.missing = missing;
                g
            }
            None => {
                e.found = Some(Found { at: now, via: via.into(), query: query.into(), missing, cands, ..Default::default() });
                true
            }
        };
        w.store.save();
        grew
    })
    .unwrap_or(false)
}

fn report_of(key: &str) -> Option<AlbumReport> {
    let r = ws(|w| w.reports.iter().find(|r| r.album_key == key).cloned()).flatten();
    r.or_else(|| {
        let all = reports_from_db();
        let r = all.iter().find(|r| r.album_key == key).cloned();
        ws(|w| w.reports = all);
        r
    })
}

/// Evaluate wish tokens whose results settled (`all`: every dirty one).
fn flush(all: bool) {
    let due: Vec<(u32, String)> = ws(|w| {
        let ready: Vec<u32> = w.dirty.iter().filter(|(_, t)| all || t.elapsed() >= Duration::from_millis(1500)).map(|(k, _)| *k).collect();
        ready.into_iter().filter_map(|t| {
            w.dirty.remove(&t);
            w.tokens.get(&t).map(|k| (t, k.clone()))
        }).collect()
    })
    .unwrap_or_default();
    if due.is_empty() {
        return;
    }
    let Some(c) = super::conn::client() else { return };
    let filter = super::with(|s| s.cfg.filter.clone()).unwrap_or_default();
    let mut any = false;
    for (token, key) in due {
        let Some(r) = report_of(&key) else { continue };
        let found = match_found(c.grouped_results(token), &r, &filter);
        let n = found.len();
        let term = term_of(&r);
        if record(&key, found, "wishlist", &term) {
            any = true;
            super::with(|s| s.cfg.push_history(&term));
            crate::missing_view::set_note(&format!("The wishlist found {} on Soulseek ({}).", if r.album.is_empty() { &term } else { &r.album }, plural(n, "folder", "folders")));
        }
    }
    if any {
        super::save_cfg();
        // A found album leaves the wishlist until its find expires.
        sync();
        changed();
    }
}

fn changed() {
    crate::missing_view::refresh();
    crate::sidebar::refresh();
    crate::status::kick();
}

/// The Soulseek view searches for a Missing album (provider): remember it.
pub fn set_search(token: Option<u32>, album_key: Option<String>) {
    ws(|w| w.search = token.zip(album_key));
}

/// The Soulseek view rebuilt its results: if they are for a Missing album
/// (its "Search Soulseek", or the same words typed), look for a find.
pub fn on_search_groups(token: Option<u32>, query: &str, groups: &[AlbumCandidate]) {
    let Some(token) = token else { return };
    if groups.is_empty() {
        return;
    }
    let key = ws(|w| {
        w.search.as_ref().filter(|(t, _)| *t == token).map(|(_, k)| k.clone()).or_else(|| {
            let q = query.trim().to_lowercase();
            w.store.albums.iter().find(|(_, e)| e.term.to_lowercase() == q).map(|(k, _)| k.clone())
        })
    })
    .flatten();
    let Some(key) = key else { return };
    let Some(r) = report_of(&key) else { return };
    let filter = super::with(|s| s.cfg.filter.clone()).unwrap_or_default();
    if record(&key, match_found(groups.to_vec(), &r, &filter), "search", query.trim()) {
        sync();
        changed();
    }
}

/// UI timer (500 ms, Soulseek unlocked).
pub fn tick() {
    flush(false);
    demo::step();
    // Downloads queued from a find: delivered yet?
    let queued: Vec<(String, (String, String))> = ws(|w| w.store.albums.iter().filter_map(|(k, e)| e.found.as_ref().filter(|f| !f.delivered).and_then(|f| f.queued.clone()).map(|q| (k.clone(), q))).collect()).unwrap_or_default();
    for (key, (user, dir)) in queued {
        let delivered = super::with(|s| s.jobs.iter().any(|j| j.user == user && j.remote_dir == dir && j.delivered)).unwrap_or(false);
        if delivered {
            ws(|w| {
                if let Some(f) = w.store.albums.get_mut(&key).and_then(|e| e.found.as_mut()) {
                    f.delivered = true;
                }
                w.store.save();
                w.recheck = Some(Instant::now());
            });
            crate::missing_view::refresh();
        }
    }
    // Import done (see `library_changed`) or a minute without one.
    let late = ws(|w| w.recheck.is_some_and(|t| t.elapsed() > Duration::from_secs(60))).unwrap_or(false);
    if late {
        recheck();
    }
}

/// The library changed (an import finished): check albums with a
/// delivered find again, so a completed album leaves the Missing view.
pub fn library_changed() {
    if ws(|w| w.recheck.is_some()).unwrap_or(false) {
        recheck();
    }
}

fn recheck() {
    ws(|w| w.recheck = None);
    crate::missing_view::check(false);
}

/// The Missing view's results changed (check, dismiss, restore).
pub fn reports_changed() {
    sync();
    changed();
}

// ----------------------------------------------------------- missing view --

/// What the Missing view shows for an album with a find.
#[derive(Debug, Clone, Default)]
pub struct FoundView {
    /// Pill headline, longest first (see [`badge_variants`]).
    pub badge: Vec<String>,
    /// Secondary pill facts, added while they fit.
    pub facts: Vec<String>,
    pub details: Vec<String>,
    /// The separate status chip once "Download best" was clicked:
    /// "Queued", "Downloading 45%", "Checking files", "Downloaded",
    /// "Adding to library".
    pub state: Option<model::DlView>,
}

/// The status chip for a queued find: short text, the Soulseek pill look
/// (`kind` / `frac`), the job's full state in `tip`.
pub fn chip_view(v: Option<model::DlView>, user: &str, delivered: bool, importing: bool) -> model::DlView {
    use model::DlKind;
    let chip = |kind, frac, text: &str, tip: String| model::DlView { kind, frac, text: text.into(), tip, job: 0, file: None };
    if delivered && importing {
        return chip(DlKind::Checking, 1.0, "Adding to library", format!("Downloaded from {user}. Lime is adding it to your library."));
    }
    if delivered {
        return chip(DlKind::Done, 1.0, "Added", format!("Downloaded from {user} and added to your library."));
    }
    let Some(v) = v else { return chip(DlKind::Waiting, 0.0, "Queued", format!("Queued from {user}")) };
    let text = match v.kind {
        DlKind::Waiting => v.text.clone(),
        DlKind::Transfer => format!("Downloading {}%", (v.frac * 100.0).floor() as u32),
        DlKind::Checking => "Checking files".into(),
        DlKind::Done => "Downloaded".into(),
        DlKind::Partial => v.text.replace(" \u{2713}", " downloaded"),
        DlKind::Failed => v.text.clone(),
    };
    model::DlView { text, tip: format!("From {user}: {}", v.tip), ..v }
}

pub fn found_views() -> HashMap<String, FoundView> {
    let now = config::now_unix();
    let queued: Vec<(String, String)> = ws(|w| w.store.albums.values().filter_map(|e| e.found.as_ref()?.queued.clone()).collect()).unwrap_or_default();
    let jobs: HashMap<(String, String), model::DlView> =
        if queued.is_empty() { HashMap::new() } else { super::with(|s| queued.iter().filter_map(|q| model::folder_view(&s.jobs, &q.0, &q.1).map(|v| (q.clone(), v))).collect()).unwrap_or_default() };
    ws(|w| {
        w.store
            .albums
            .iter()
            .filter_map(|(k, e)| {
                let f = e.found.as_ref().filter(|f| f.fresh(now) && !f.cands.is_empty())?;
                let state = f.queued.as_ref().map(|(u, d)| chip_view(jobs.get(&(u.clone(), d.clone())).cloned(), u, f.delivered, w.recheck.is_some()));
                Some((k.clone(), FoundView { badge: badge_variants(f), facts: badge_facts(f), details: details_lines(f, now), state }))
            })
            .collect()
    })
    .unwrap_or_default()
}

pub fn found_count() -> usize {
    let now = config::now_unix();
    ws(|w| w.store.found_count(now)).unwrap_or(0)
}

/// The Missing view's header line about the wishlist.
pub fn status_line() -> Option<String> {
    let on = super::unlocked() && super::with(|s| s.cfg.wishlist_missing).unwrap_or(false);
    if !on {
        return None;
    }
    let client = super::conn::client();
    let connected = super::conn::status().is_connected();
    let interval = client.as_ref().and_then(|c| c.wishlist_interval());
    let next = client.as_ref().and_then(|c| c.wishlist_next_due()).map(|t| t.saturating_duration_since(Instant::now()));
    let p = ws(|w| w.plan.clone()).unwrap_or_default();
    let found = found_count();
    let line = status_text(true, connected, &p, interval, next)?;
    if found > 0 && !p.items.is_empty() {
        return Some(format!("{line} \u{b7} {} found (not searched again for {FOUND_DAYS} days)", plural(found, "album", "albums")));
    }
    Some(line)
}

/// "Show results": the Soulseek search view with the folders found for
/// the album (no new search is sent).
pub fn show_results(key: &str) {
    let Some(f) = ws(|w| w.store.albums.get(key).and_then(|e| e.found.clone())).flatten() else { return };
    let r = report_of(key);
    let wanted = r.as_ref().map(wanted_of).unwrap_or_default();
    let label = r.as_ref().map(|r| format!("{} missing songs of {} by {}", wanted.len(), r.album, r.artist)).unwrap_or_default();
    let groups: Vec<AlbumCandidate> = f.cands.iter().map(FoundCand::candidate).collect();
    super::end_search();
    super::with(|s| {
        s.query = f.query.clone();
        s.wanted = wanted;
        s.wanted_label = label;
        s.cands.clear();
        s.files.clear();
        s.fsel.clear();
        s.fanchor = None;
        s.last_groups = groups;
        s.expanded.clear();
        s.sel = None;
        s.sel_files.clear();
        s.scroll[0] = 0;
        s.tab = super::Tab::Search;
        // Albums view, only folders with every missing song.
        s.complete_override = Some(true);
        s.note = format!("{} the wishlist found {} ago. Search again for fresh results.", plural(f.cands.len(), "folder", "folders"), fmt_dur(config::now_unix().saturating_sub(f.at)));
    });
    super::view::set_search_text(&f.query);
    crate::app::set_source(crate::app::Source::Soulseek);
    super::rebuild();
}

/// "Download best": the top folder, whole, through the normal checked
/// download (staging, checks, cover, then the downloads / watch folder).
pub fn download_best(key: &str) -> String {
    let Some(f) = ws(|w| w.store.albums.get(key).and_then(|e| e.found.clone())).flatten() else { return String::new() };
    let Some(best) = f.cands.first().cloned() else { return String::new() };
    if super::conn::client().is_none() {
        return "Connect to Soulseek first (Soulseek \u{25B8} Sign in).".into();
    }
    let c = best.candidate();
    ws(|w| {
        w.groups.retain(|g| !(g.user == c.user && g.dir == c.dir));
        w.groups.push(c.clone());
        if let Some(f) = w.store.albums.get_mut(key).and_then(|e| e.found.as_mut()) {
            f.queued = Some(best.key());
            f.delivered = false;
        }
        w.store.save();
    });
    super::fetch_folder(&c.user, &c.dir, false);
    let folder = c.folder_name().to_string();
    format!("Queued {folder} from {}. It is checked, then added to your library. Progress: Soulseek \u{25B8} Transfers.", c.user)
}

/// A folder queued from a find (stats and files for `fetch_folder`).
pub fn group(key: &(String, String)) -> Option<AlbumCandidate> {
    ws(|w| w.groups.iter().find(|g| g.user == key.0 && g.dir == key.1).cloned()).flatten()
}

// ------------------------------------------------------------------- demo --

pub mod demo;

/// Debug: `--open-dialog wish-demo` (scratch profile + `LIME_SLSK_MOCK=1`).
pub fn start_demo() {
    if !super::mock::enabled() {
        crate::win::message_box("The wishlist demo runs only with the Soulseek mock (LIME_SLSK_MOCK=1) and a scratch profile.");
        return;
    }
    let d = demo::Demo::start();
    ws(|w| w.demo = Some(d));
}

fn demo_state<R>(f: impl FnOnce(&mut demo::Demo) -> R) -> Option<R> {
    ws(|w| w.demo.as_mut().map(f)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lime_ops::missing::MissingTrack;

    fn rep(key: &str, album: &str, have: u32, total: u32, missing: &[(&str, u64)]) -> AlbumReport {
        AlbumReport {
            album_key: key.into(),
            album: album.into(),
            artist: "Northern Lights Ensemble".into(),
            have,
            total,
            release: lime_ops::missing::ReleaseInfo { title: album.into(), artist: "Northern Lights Ensemble".into(), ..Default::default() },
            missing: missing.iter().enumerate().map(|(i, (t, ms))| MissingTrack { disc: 1, position: (have as usize + i + 1) as u32, number: String::new(), title: t.to_string(), artist: String::new(), length_ms: Some(*ms), recording_id: None }).collect(),
            ..Default::default()
        }
    }

    fn file(path: &str, secs: u32) -> FileEntry {
        // attr 1 = duration, 4 = sample rate, 5 = bit depth
        FileEntry { path: path.into(), size: 20_000_000, extension: String::new(), attrs: vec![(1, secs), (4, 44_100), (5, 16)] }
    }

    #[test]
    fn plan_priority_rotation_and_holds() {
        let now = 1_000_000;
        let reports = vec![
            rep("a", "One Missing", 9, 10, &[("x", 1000)]),
            rep("b", "Half", 5, 10, &[("x", 1000)]),
            rep("c", "Mostly There", 8, 10, &[("x", 1000)]),
        ];
        let mut st = Store::default();
        // Cap 2: the two most wanted (a: 9/10, c: 8/10).
        let p = plan(&reports, &mut st, 2, now, 3600);
        assert_eq!(p.candidates, 3);
        assert_eq!(p.items.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(), vec!["a", "c"]);
        assert!(p.items.iter().all(|x| x.hold_until.is_none()));
        // a was just searched: c goes first, a is held for the cooldown.
        st.albums.get_mut("a").unwrap().last_searched = Some(now);
        let p = plan(&reports, &mut st, 2, now + 10, 3600);
        assert_eq!(p.items[0].key, "c");
        assert_eq!(p.items[1].hold_until, Some(now + 3600));
        // Both searched: the longer (weighted) wait goes first.
        st.albums.get_mut("c").unwrap().last_searched = Some(now + 100);
        let p = plan(&reports, &mut st, 0, now + 20_000, 3600);
        assert_eq!(p.items.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(), vec!["b", "a", "c"], "never searched first, then the longest wait");
        // A fresh find leaves the list; an old one expires; a completed
        // album is dropped from the store.
        st.albums.get_mut("b").unwrap().found = Some(Found { at: now + 20_000, cands: vec![FoundCand::default()], ..Default::default() });
        let p = plan(&reports[..2], &mut st, 0, now + 20_000, 3600);
        assert_eq!(p.items.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(p.found, 1);
        assert!(!st.albums.contains_key("c"));
        let later = now + 20_000 + FOUND_DAYS * 86_400;
        let p = plan(&reports[..2], &mut st, 0, later, 3600);
        assert_eq!(p.items.len(), 2);
        assert!(st.albums["b"].found.is_none());
    }

    #[test]
    fn new_albums_weigh_more() {
        let r = rep("a", "A", 5, 10, &[("x", 1000)]);
        assert!(weight(&r, 1000, 1000) > weight(&r, 0, 30 * 86_400));
        let few = rep("b", "B", 5, 6, &[("x", 1000)]);
        assert!(weight(&few, 0, 30 * 86_400) > weight(&r, 0, 30 * 86_400));
    }

    #[test]
    fn found_needs_every_missing_song_and_the_filters() {
        let r = rep("k", "Quiet Harbour", 5, 8, &[("Ferry Lights", 17_000), ("Undertow", 20_000), ("Home Before Dark", 14_000)]);
        let names = ["Tidewater", "Lanterns on the Pier", "Salt and Cedar", "Grey Morning", "The Long Swell", "Ferry Lights", "Undertow", "Home Before Dark"];
        let secs = [14, 17, 20, 14, 17, 17, 20, 14];
        let folder = |user: &str, n: usize, ext: &str, free: bool| AlbumCandidate {
            user: user.into(),
            dir: format!("@@{user}\\Quiet Harbour"),
            files: (0..n).map(|i| file(&format!("@@{user}\\Quiet Harbour\\{:02} - {}.{ext}", i + 1, names[i], ), secs[i])).collect(),
            free_slot: free,
            avg_speed: 400_000,
            queue_length: 0,
        };
        let groups = vec![folder("full", 8, "flac", true), folder("part", 5, "flac", true), folder("busy", 8, "flac", false), folder("lossy", 8, "mp3", true)];
        let f = FilterPrefs { lossless: true, ..Default::default() };
        let found = match_found(groups, &r, &f);
        assert_eq!(found.iter().map(|c| c.user.as_str()).collect::<Vec<_>>(), vec!["full", "busy"], "partial and lossy folders left out; free slot first");
        assert!(found[0].complete);
        assert_eq!(found[0].format, "FLAC 16/44.1");
        let fd = Found { at: 0, via: "wishlist".into(), query: "q".into(), missing: 3, cands: found, ..Default::default() };
        assert_eq!(badge_text(&fd), "Found on Soulseek: 2 complete folders");
        assert_eq!(badge_facts(&fd), vec!["FLAC 16/44.1".to_string()]);
        assert_eq!(badge_variants(&fd).last().map(String::as_str), Some("On Soulseek"));
        assert!(details_lines(&fd, 0)[1].starts_with("full: @@full\\Quiet Harbour \u{b7} 8 songs \u{b7} FLAC 16/44.1 \u{b7} complete \u{b7} free slot"), "{:?}", details_lines(&fd, 0));
        // The status chip: one short fact.
        let chip = |kind, frac: f32, text: &str| Some(model::DlView { kind, frac, text: text.into(), tip: String::new(), job: 0, file: None });
        assert_eq!(chip_view(chip(model::DlKind::Transfer, 0.456, "45% \u{b7} 3/8"), "full", false, false).text, "Downloading 45%");
        assert_eq!(chip_view(chip(model::DlKind::Checking, 1.0, "Checking\u{2026}"), "full", false, false).text, "Checking files");
        assert_eq!(chip_view(chip(model::DlKind::Done, 1.0, "Downloaded \u{2713}"), "full", false, false).text, "Downloaded");
        assert_eq!(chip_view(None, "full", false, false).text, "Queued");
        assert_eq!(chip_view(None, "full", true, true).text, "Adding to library");
        assert_eq!(chip_view(None, "full", true, false).text, "Added");
        // Merge: a second run with one new folder.
        let mut fd2 = fd.clone();
        let extra = FoundCand { user: "other".into(), dir: "d".into(), format: "FLAC".into(), ..Default::default() };
        assert!(merge(&mut fd2, vec![fd.cands[0].clone(), extra]));
        assert_eq!(fd2.cands.len(), 3);
        assert!(!merge(&mut fd2, vec![fd.cands[1].clone()]));
    }

    #[test]
    fn status_line_words() {
        let items = |n: usize| (0..n).map(|i| Planned { key: i.to_string(), term: i.to_string(), hold_until: None }).collect::<Vec<_>>();
        let p = Plan { items: items(200), candidates: 200, found: 0 };
        let iv = Some(Duration::from_secs(720));
        assert_eq!(status_text(true, true, &p, iv, Some(Duration::from_secs(420))).unwrap(), "Wishlist: 200 albums \u{b7} next search in 7 min \u{b7} each album about every 40 h");
        let p2 = Plan { items: items(200), candidates: 350, found: 0 };
        assert!(status_text(true, true, &p2, iv, Some(Duration::from_secs(60))).unwrap().starts_with("Wishlist: 200 of 350 albums \u{b7} next search in 60 s"));
        assert_eq!(status_text(true, false, &p, iv, None).unwrap(), "Wishlist: 200 albums \u{b7} paused while Soulseek is disconnected");
        assert!(status_text(false, true, &p, iv, None).is_none());
        // Few albums: the cooldown sets the pace.
        let p3 = Plan { items: items(2), candidates: 2, found: 1 };
        assert_eq!(status_text(true, true, &p3, Some(Duration::from_secs(20)), Some(Duration::from_secs(12))).unwrap(), "Wishlist: 2 albums \u{b7} next search in 12 s \u{b7} each album about every 20 min");
        assert_eq!(fmt_dur(3 * 86_400), "3 days");
    }

    #[test]
    fn sidebar_found_count() {
        assert!(with_found(None, 0).is_none());
        let i = with_found(crate::missing_view::indicator(Some(3), None), 2).unwrap();
        assert_eq!((i.badge.as_deref(), i.found.as_deref()), (Some("3"), Some("2")));
        assert_eq!(i.tip, "3 albums with missing songs\n2 albums found on Soulseek");
    }

    #[test]
    fn store_round_trip() {
        let mut st = Store::default();
        st.albums.insert("k".into(), Entry { term: "t".into(), first_seen: 5, last_searched: Some(9), searches: 2, found: Some(Found { at: 9, cands: vec![FoundCand { user: "u".into(), files: vec![FileRec { path: "p".into(), size: 1, attrs: vec![(1, 2)] }], ..Default::default() }], ..Default::default() }) });
        let s = serde_json::to_string(&st).unwrap();
        assert_eq!(serde_json::from_str::<Store>(&s).unwrap(), st);
    }
}
