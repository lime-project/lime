//! MusicBrainz web-service access for library lookups (missing tracks,
//! discography gaps, import tag matching): URLs, JSON parsing and a cached,
//! opt-in fetcher.
//!
//! Network access goes through an injected [`HttpGet`] (in the apps, the
//! lime-rip client: generic User-Agent, 1 request/second to
//! musicbrainz.org). Every response is cached in the library database
//! (`mb_cache`, with the time it was fetched), so repeated runs and offline
//! runs reuse what was fetched before. Without a network function only the
//! cache is used.

use lime_db::Db;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use lime_rip::verify::{HttpGet, HttpResponse};

const WS: &str = "https://musicbrainz.org/ws/2";

/// Cached responses younger than this are used without asking the network.
pub const DEFAULT_MAX_AGE_SECS: i64 = 30 * 86_400;

/// MusicBrainz artist id of "Various Artists".
pub const VARIOUS_ARTISTS_ID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

// ------------------------------------------------------------------ urls --

/// Percent-encode a query-string value (RFC 3986 unreserved kept).
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Lucene phrase: quotes and backslashes escaped.
fn phrase(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            o.push('\\');
        }
        o.push(c);
    }
    o.push('"');
    o
}

/// Lucene term list: words only (no operators), for the loose fallback.
fn words(s: &str) -> String {
    let w: Vec<String> = s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .filter(|w| !matches!(w.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT"))
        .map(str::to_string)
        .collect();
    format!("({})", w.join(" "))
}

pub fn valid_mbid(id: &str) -> bool {
    id.len() == 36 && id.chars().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Full release (media, tracks, recordings, artist credits, release group).
pub fn release_url(id: &str) -> String {
    format!("{WS}/release/{id}?inc=recordings+artist-credits+release-groups+media&fmt=json")
}

/// Release search by album title and artist. `strict` = quoted phrases;
/// otherwise a looser word query.
pub fn search_url(album: &str, artist: Option<&str>, strict: bool) -> String {
    let mut q = if strict { format!("release:{}", phrase(album)) } else { format!("release:{}", words(album)) };
    if let Some(a) = artist.filter(|a| !a.trim().is_empty()) {
        q.push_str(" AND artist:");
        q.push_str(&if strict { phrase(a) } else { words(a) });
    }
    format!("{WS}/release/?query={}&limit=15&fmt=json", enc(&q))
}

/// Releases (editions) of a release group.
pub fn group_releases_url(rg: &str) -> String {
    format!("{WS}/release?release-group={rg}&inc=media&limit=100&fmt=json")
}

/// Album and EP release groups of an artist that have an official
/// release (bootlegs and promos left out, as on the website).
pub fn artist_groups_url(artist: &str, offset: u32) -> String {
    format!("{WS}/release-group?artist={artist}&type=album%7Cep&release-group-status=website-default&limit=100&offset={offset}&fmt=json")
}

// --------------------------------------------------------------- fetcher --

/// Cached, optionally online, GET.
pub struct Fetcher<'a> {
    /// Network access; `None` = cache only.
    pub net: Option<HttpGet<'a>>,
    /// Ignore cached responses younger than `max_age` (re-fetch when online).
    pub refresh: bool,
    pub max_age_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// No network allowed and nothing cached.
    Offline,
    /// Not found (HTTP 404).
    NotFound,
    /// Transport / HTTP / parse failure.
    Failed(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Offline => write!(f, "library lookups are off and nothing is cached"),
            FetchError::NotFound => write!(f, "not found"),
            FetchError::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl<'a> Fetcher<'a> {
    pub fn offline() -> Fetcher<'static> {
        Fetcher { net: None, refresh: false, max_age_secs: DEFAULT_MAX_AGE_SECS }
    }

    pub fn online(get: HttpGet<'a>, refresh: bool) -> Fetcher<'a> {
        Fetcher { net: Some(get), refresh, max_age_secs: DEFAULT_MAX_AGE_SECS }
    }

    pub fn is_online(&self) -> bool {
        self.net.is_some()
    }

    /// Body of a 200 response (cached or fetched).
    pub fn get(&self, db: &Db, url: &str) -> Result<Vec<u8>, FetchError> {
        let cached = db.mb_cache_get(url).ok().flatten();
        let fresh = cached.as_ref().is_some_and(|c| lime_db::now_unix() - c.fetched < self.max_age_secs);
        let use_cache = |c: lime_db::CachedResponse| match c.status {
            200 => Ok(c.body),
            404 => Err(FetchError::NotFound),
            s => Err(FetchError::Failed(format!("HTTP {s}"))),
        };
        match (self.net, cached) {
            (None, Some(c)) => use_cache(c),
            (None, None) => Err(FetchError::Offline),
            (Some(_), Some(c)) if fresh && !self.refresh => use_cache(c),
            (Some(get), cached) => match get(url) {
                Ok(r) if r.status == 200 || r.status == 404 => {
                    let _ = db.mb_cache_put(url, r.status, &r.body);
                    if r.status == 200 {
                        Ok(r.body)
                    } else {
                        Err(FetchError::NotFound)
                    }
                }
                // Network trouble: fall back to a stale copy if there is one.
                Ok(r) => cached.map(use_cache).unwrap_or(Err(FetchError::Failed(format!("HTTP {}", r.status)))),
                Err(e) => cached.map(use_cache).unwrap_or(Err(FetchError::Failed(e))),
            },
        }
    }

    pub fn json(&self, db: &Db, url: &str) -> Result<Value, FetchError> {
        let body = self.get(db, url)?;
        serde_json::from_slice(&body).map_err(|e| FetchError::Failed(format!("MusicBrainz JSON: {e}")))
    }
}

// ----------------------------------------------------------------- model --

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelTrack {
    /// Position on the medium (1-based).
    pub position: u32,
    /// Printed number ("A1", "5").
    pub number: String,
    pub title: String,
    pub artist: String,
    pub length_ms: Option<u64>,
    pub recording_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Medium {
    pub position: u32,
    pub format: Option<String>,
    pub title: Option<String>,
    pub track_count: u32,
    pub tracks: Vec<RelTrack>,
}

impl Medium {
    /// Video and data media do not count towards an album's songs.
    pub fn is_audio(&self) -> bool {
        let f = self.format.as_deref().unwrap_or("").to_ascii_lowercase();
        !(f.contains("dvd-video") || f == "dvd" || f.contains("blu-ray") || f.contains("vhs") || f.contains("hd-dvd") || f.contains("vcd") || f.contains("umd") || f.contains("laserdisc"))
    }
}

/// A release with its tracklist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub release_group_id: Option<String>,
    pub primary_type: Option<String>,
    pub secondary_types: Vec<String>,
    pub date: Option<String>,
    pub original_date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub disambiguation: Option<String>,
    pub barcode: Option<String>,
    pub media: Vec<Medium>,
    pub has_front_cover: bool,
}

impl Release {
    pub fn audio_media(&self) -> Vec<&Medium> {
        let a: Vec<&Medium> = self.media.iter().filter(|m| m.is_audio()).collect();
        if a.is_empty() {
            self.media.iter().collect()
        } else {
            a
        }
    }

    pub fn year(&self) -> Option<u32> {
        self.date.as_deref().or(self.original_date.as_deref()).and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
    }

    /// "2×CD", "CD + DVD-Video", "Digital Media".
    pub fn formats(&self) -> String {
        formats_of(self.media.iter().map(|m| m.format.clone()))
    }
}

fn formats_of(it: impl Iterator<Item = Option<String>>) -> String {
    let mut groups: Vec<(String, u32)> = Vec::new();
    for f in it {
        let f = f.unwrap_or_else(|| "(unknown)".into());
        match groups.iter_mut().find(|g| g.0 == f) {
            Some(g) => g.1 += 1,
            None => groups.push((f, 1)),
        }
    }
    groups.into_iter().map(|(f, n)| if n > 1 { format!("{n}\u{d7}{f}") } else { f }).collect::<Vec<_>>().join(" + ")
}

/// A search / browse hit (no tracklist).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSummary {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub release_group_id: Option<String>,
    pub primary_type: Option<String>,
    pub date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub disambiguation: Option<String>,
    pub formats: String,
    /// Tracks on audio media.
    pub track_count: u32,
    pub media_count: u32,
    /// Search relevance 0–100 (100 for browse results).
    pub score: u32,
}

impl ReleaseSummary {
    /// One line for pickers: "2009 · GB · 2×CD · 24 tracks · Deluxe edition".
    pub fn describe(&self) -> String {
        let mut p: Vec<String> = Vec::new();
        if let Some(d) = &self.date {
            p.push(d.clone());
        }
        if let Some(c) = &self.country {
            p.push(c.clone());
        }
        if !self.formats.is_empty() {
            p.push(self.formats.clone());
        }
        p.push(format!("{} tracks", self.track_count));
        if let Some(d) = self.disambiguation.as_ref().filter(|d| !d.is_empty()) {
            p.push(d.clone());
        }
        if let Some(s) = self.status.as_ref().filter(|s| s.as_str() != "Official") {
            p.push(s.clone());
        }
        p.join(" \u{b7} ")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseGroup {
    pub id: String,
    pub title: String,
    pub primary_type: Option<String>,
    pub secondary_types: Vec<String>,
    pub first_release_date: Option<String>,
}

// --------------------------------------------------------------- parsing --

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string).filter(|x| !x.is_empty())
}

fn u(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(Value::as_u64)
}

/// "A feat. B" from an `artist-credit` array.
fn credit(v: &Value) -> Option<String> {
    let arr = v.get("artist-credit")?.as_array()?;
    let mut out = String::new();
    for c in arr {
        let name = c.get("name").and_then(Value::as_str).or_else(|| c.get("artist").and_then(|a| a.get("name")).and_then(Value::as_str)).unwrap_or("");
        out.push_str(name);
        out.push_str(c.get("joinphrase").and_then(Value::as_str).unwrap_or(""));
    }
    (!out.is_empty()).then_some(out)
}

fn credit_id(v: &Value) -> Option<String> {
    v.get("artist-credit")?.as_array()?.first()?.get("artist").and_then(|a| s(a, "id"))
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// Parse a `/release/{id}` lookup.
pub fn parse_release(v: &Value) -> Option<Release> {
    let id = s(v, "id")?;
    let artist = credit(v).unwrap_or_default();
    let rg = v.get("release-group");
    let media = v
        .get("media")
        .and_then(Value::as_array)
        .map(|ms| {
            ms.iter()
                .enumerate()
                .map(|(i, m)| {
                    let tracks: Vec<RelTrack> = m
                        .get("tracks")
                        .and_then(Value::as_array)
                        .map(|ts| {
                            ts.iter()
                                .enumerate()
                                .map(|(j, t)| {
                                    let rec = t.get("recording");
                                    RelTrack {
                                        position: u(t, "position").map(|p| p as u32).unwrap_or(j as u32 + 1),
                                        number: s(t, "number").unwrap_or_else(|| (j + 1).to_string()),
                                        title: s(t, "title").or_else(|| rec.and_then(|r| s(r, "title"))).unwrap_or_default(),
                                        artist: credit(t).or_else(|| rec.and_then(credit)).unwrap_or_else(|| artist.clone()),
                                        length_ms: u(t, "length").or_else(|| rec.and_then(|r| u(r, "length"))),
                                        recording_id: rec.and_then(|r| s(r, "id")),
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Medium {
                        position: u(m, "position").map(|p| p as u32).unwrap_or(i as u32 + 1),
                        format: s(m, "format"),
                        title: s(m, "title"),
                        track_count: u(m, "track-count").map(|n| n as u32).unwrap_or(tracks.len() as u32),
                        tracks,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Release {
        id,
        title: s(v, "title").unwrap_or_default(),
        artist_id: credit_id(v),
        artist,
        release_group_id: rg.and_then(|g| s(g, "id")),
        primary_type: rg.and_then(|g| s(g, "primary-type")),
        secondary_types: strings(rg.and_then(|g| g.get("secondary-types"))),
        date: s(v, "date"),
        original_date: rg.and_then(|g| s(g, "first-release-date")),
        country: s(v, "country"),
        status: s(v, "status"),
        disambiguation: s(v, "disambiguation"),
        barcode: s(v, "barcode"),
        media,
        has_front_cover: v.get("cover-art-archive").and_then(|c| c.get("front")).and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Parse search results or a release browse (`releases` array).
pub fn parse_release_list(v: &Value) -> Vec<ReleaseSummary> {
    let Some(arr) = v.get("releases").and_then(Value::as_array) else { return Vec::new() };
    arr.iter()
        .filter_map(|r| {
            let media: Vec<&Value> = r.get("media").and_then(Value::as_array).map(|m| m.iter().collect()).unwrap_or_default();
            let audio: Vec<&&Value> = media
                .iter()
                .filter(|m| Medium { format: s(m, "format"), ..Default::default() }.is_audio())
                .collect();
            let count_of = |m: &Value| u(m, "track-count").unwrap_or(0) as u32;
            let track_count = if audio.is_empty() { u(r, "track-count").map(|n| n as u32).unwrap_or(0) } else { audio.iter().map(|m| count_of(m)).sum() };
            let rg = r.get("release-group");
            Some(ReleaseSummary {
                id: s(r, "id")?,
                title: s(r, "title").unwrap_or_default(),
                artist: credit(r).unwrap_or_default(),
                release_group_id: rg.and_then(|g| s(g, "id")),
                primary_type: rg.and_then(|g| s(g, "primary-type")),
                date: s(r, "date"),
                country: s(r, "country"),
                status: s(r, "status"),
                disambiguation: s(r, "disambiguation"),
                formats: formats_of(media.iter().map(|m| s(m, "format"))),
                track_count,
                media_count: media.len() as u32,
                score: u(r, "score").map(|x| x as u32).unwrap_or(100),
            })
        })
        .collect()
}

pub fn parse_release_groups(v: &Value) -> (Vec<ReleaseGroup>, u32) {
    let total = u(v, "release-group-count").unwrap_or(0) as u32;
    let list = v
        .get("release-groups")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|g| {
                    Some(ReleaseGroup {
                        id: s(g, "id")?,
                        title: s(g, "title").unwrap_or_default(),
                        primary_type: s(g, "primary-type"),
                        secondary_types: strings(g.get("secondary-types")),
                        first_release_date: s(g, "first-release-date"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (list, total)
}

// ------------------------------------------------------------- requests --

pub fn release(f: &Fetcher, db: &Db, id: &str) -> Result<Release, FetchError> {
    if !valid_mbid(id) {
        return Err(FetchError::Failed(format!("invalid release id {id:?}")));
    }
    parse_release(&f.json(db, &release_url(id))?).ok_or_else(|| FetchError::Failed("unexpected release JSON".into()))
}

/// Strict search first, then a looser one when nothing came back.
pub fn search(f: &Fetcher, db: &Db, album: &str, artist: Option<&str>) -> Result<Vec<ReleaseSummary>, FetchError> {
    let v = parse_release_list(&f.json(db, &search_url(album, artist, true))?);
    if !v.is_empty() {
        return Ok(v);
    }
    Ok(parse_release_list(&f.json(db, &search_url(album, artist, false))?))
}

pub fn group_releases(f: &Fetcher, db: &Db, rg: &str) -> Result<Vec<ReleaseSummary>, FetchError> {
    if !valid_mbid(rg) {
        return Err(FetchError::Failed(format!("invalid release group id {rg:?}")));
    }
    Ok(parse_release_list(&f.json(db, &group_releases_url(rg))?))
}

/// All album/EP release groups of an artist (paged, at most 500).
pub fn artist_groups(f: &Fetcher, db: &Db, artist: &str) -> Result<Vec<ReleaseGroup>, FetchError> {
    if !valid_mbid(artist) {
        return Err(FetchError::Failed(format!("invalid artist id {artist:?}")));
    }
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let (page, total) = parse_release_groups(&f.json(db, &artist_groups_url(artist, offset))?);
        let n = page.len() as u32;
        out.extend(page);
        offset += n;
        if n == 0 || offset >= total || offset >= 500 {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_encoded() {
        let u = search_url("Hello \"World\"", Some("AC/DC"), true);
        assert!(u.starts_with("https://musicbrainz.org/ws/2/release/?query=release%3A%22Hello%20%5C%22World%5C%22%22%20AND%20artist%3A%22AC%2FDC%22"), "{u}");
        let loose = search_url("OK Computer (Deluxe)", None, false);
        assert!(loose.contains("release%3A%28OK%20Computer%20Deluxe%29"), "{loose}");
        assert!(artist_groups_url("x", 100).contains("type=album%7Cep&release-group-status=website-default&limit=100&offset=100"));
        assert!(valid_mbid("b1392450-e666-3926-a536-22c65f834433"));
        assert!(!valid_mbid("../../x"));
    }

    #[test]
    fn fetcher_uses_cache_and_never_network_when_offline() {
        let db = Db::open_in_memory().unwrap();
        let off = Fetcher::offline();
        assert_eq!(off.get(&db, "u"), Err(FetchError::Offline));
        let calls = std::cell::Cell::new(0);
        let get = |_: &str| -> Result<HttpResponse, String> {
            calls.set(calls.get() + 1);
            Ok(HttpResponse { status: 200, body: b"{\"a\":1}".to_vec() })
        };
        let on = Fetcher::online(&get, false);
        assert_eq!(on.get(&db, "u").unwrap(), b"{\"a\":1}");
        assert_eq!(on.get(&db, "u").unwrap(), b"{\"a\":1}");
        assert_eq!(calls.get(), 1, "second call from the cache");
        assert_eq!(off.get(&db, "u").unwrap(), b"{\"a\":1}", "offline reads the cache");
        let refresh = Fetcher::online(&get, true);
        refresh.get(&db, "u").unwrap();
        assert_eq!(calls.get(), 2);
        let nf = |_: &str| -> Result<HttpResponse, String> { Ok(HttpResponse { status: 404, body: vec![] }) };
        assert_eq!(Fetcher::online(&nf, false).get(&db, "v"), Err(FetchError::NotFound));
        assert_eq!(off.get(&db, "v"), Err(FetchError::NotFound), "404 cached too");
        let down = |_: &str| -> Result<HttpResponse, String> { Err("down".into()) };
        assert_eq!(Fetcher::online(&down, true).get(&db, "u").unwrap(), b"{\"a\":1}", "stale copy when the network fails");
    }
}
