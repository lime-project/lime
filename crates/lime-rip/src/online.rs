//! Opt-in network access (spec 03 §6): a small blocking HTTP client and the
//! one-call "look everything up" helper used before / after a rip.
//!
//! Nothing in this crate touches the network unless the caller passes an
//! [`OnlineOptions`] with `enabled` and the individual service switches set.
//! Every lookup also exists in an injectable form (taking an
//! [`HttpGet`] closure) so tests and hosts with their
//! own HTTP stack never need this module's client.
//!
//! Privacy: requests carry only disc identifiers / TOCs and a generic
//! User-Agent ([`USER_AGENT`]); no user, machine or drive information.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use sha1::{Digest, Sha1};

use serde::{Deserialize, Serialize};

use crate::session::{DiscInfo, Verification};
use crate::verify::accuraterip::{self, ArLookup, DriveOffsetLookup};
use crate::verify::ctdb::{self, CtdbLookup};
use crate::verify::musicbrainz::{self, CoverArt, MbLookup};
use crate::verify::{HttpGet, HttpResponse};

/// Generic User-Agent sent with every request. MusicBrainz requires a
/// meaningful one with a way to contact the application's maintainers: the
/// project's web address from `[workspace.package] homepage` in the root
/// `Cargo.toml` (set once there before a release, see RELEASING.md). It
/// never contains anything about the user.
pub const USER_AGENT: &str = concat!("Lime/", env!("CARGO_PKG_VERSION"), " ( ", env!("CARGO_PKG_HOMEPAGE"), " )");

/// Largest response body accepted (cover art is the biggest payload).
pub const MAX_BODY_BYTES: u64 = 24 * 1024 * 1024;

/// Minimum spacing between requests to `musicbrainz.org` (their limit is
/// one request per second per client).
pub const MUSICBRAINZ_MIN_INTERVAL: Duration = Duration::from_millis(1100);
/// Retries after an HTTP 503 from MusicBrainz (2 s, then 4 s back-off).
const MUSICBRAINZ_RETRIES: u32 = 2;

/// Which online services may be used. Everything is off by default; with
/// the default value the crate behaves exactly as an offline build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlineOptions {
    /// Master switch: nothing is fetched unless this is set.
    pub enabled: bool,
    /// AccurateRip disc lookup (and the drive offset table).
    pub accuraterip: bool,
    /// CUETools DB lookup.
    pub ctdb: bool,
    /// MusicBrainz release lookup by disc id.
    pub musicbrainz: bool,
    /// Cover Art Archive front cover for the best MusicBrainz candidate.
    pub cover_art: bool,
    /// Per-request timeout (connect + read).
    pub timeout: Duration,
    /// Disk cache for MusicBrainz and Cover Art Archive responses (`None` =
    /// no cache). AccurateRip / CTDB are never cached (they change).
    #[serde(default)]
    pub cache_dir: Option<PathBuf>,
    /// Cached responses older than this are fetched again.
    #[serde(default = "default_cache_age")]
    pub cache_max_age: Duration,
    /// Bypass cached responses (they are still refreshed) — "retry lookup".
    #[serde(default)]
    pub refresh: bool,
    /// Extra attempts after a failed MusicBrainz lookup (transport error /
    /// rate limit), with 2 s, 4 s ... back-off.
    #[serde(default = "default_retries")]
    pub retries: u32,
    /// Back-off unit between MusicBrainz retries.
    #[serde(default = "default_backoff")]
    pub retry_backoff: Duration,
}

fn default_backoff() -> Duration {
    Duration::from_secs(2)
}

fn default_cache_age() -> Duration {
    Duration::from_secs(30 * 24 * 3600)
}

fn default_retries() -> u32 {
    1
}

impl Default for OnlineOptions {
    fn default() -> Self {
        OnlineOptions {
            enabled: false,
            accuraterip: false,
            ctdb: false,
            musicbrainz: false,
            cover_art: false,
            timeout: Duration::from_secs(15),
            cache_dir: None,
            cache_max_age: default_cache_age(),
            refresh: false,
            retries: default_retries(),
            retry_backoff: default_backoff(),
        }
    }
}

impl OnlineOptions {
    /// Everything enabled.
    pub fn all() -> Self {
        OnlineOptions { enabled: true, accuraterip: true, ctdb: true, musicbrainz: true, cover_art: true, ..Default::default() }
    }
    pub fn use_accuraterip(&self) -> bool {
        self.enabled && self.accuraterip
    }
    pub fn use_ctdb(&self) -> bool {
        self.enabled && self.ctdb
    }
    pub fn use_musicbrainz(&self) -> bool {
        self.enabled && self.musicbrainz
    }
    pub fn use_cover_art(&self) -> bool {
        self.enabled && self.cover_art
    }
    /// Any service enabled at all.
    pub fn any(&self) -> bool {
        self.use_accuraterip() || self.use_ctdb() || self.use_musicbrainz() || self.use_cover_art()
    }
}

static MB_LAST: Mutex<Option<Instant>> = Mutex::new(None);

fn is_musicbrainz(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', ':']).next().unwrap_or("");
    host == "musicbrainz.org" || host.ends_with(".musicbrainz.org")
}

/// Process-wide MusicBrainz rate limiter: blocks until at least
/// [`MUSICBRAINZ_MIN_INTERVAL`] has passed since the previous request.
fn musicbrainz_throttle() {
    let mut last = MB_LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = *last {
        let since = t.elapsed();
        if since < MUSICBRAINZ_MIN_INTERVAL {
            std::thread::sleep(MUSICBRAINZ_MIN_INTERVAL - since);
        }
    }
    *last = Some(Instant::now());
}

/// Blocking HTTP client (ureq + rustls, redirects followed). HTTPS only:
/// every service Lime talks to (AccurateRip, CTDB, MusicBrainz, Cover Art
/// Archive) supports it, so plain-HTTP URLs and redirects to `http://` are
/// refused instead of being readable/alterable on the network.
#[derive(Clone, Debug)]
pub struct HttpClient {
    agent: ureq::Agent,
}

impl HttpClient {
    pub fn new(timeout: Duration) -> HttpClient {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(timeout)
            .timeout(timeout)
            .user_agent(USER_AGENT)
            .redirects(5)
            .https_only(true)
            .build();
        HttpClient { agent }
    }

    /// GET `url`. Any HTTP status is returned as a response; only transport
    /// failures are errors.
    pub fn get(&self, url: &str) -> Result<HttpResponse, String> {
        if !is_musicbrainz(url) {
            return self.get_once(url);
        }
        // MusicBrainz answers 503 when it (or this IP) is over the limit;
        // back off and retry a couple of times.
        let mut attempt = 0;
        loop {
            musicbrainz_throttle();
            let r = self.get_once(url)?;
            if r.status != 503 || attempt >= MUSICBRAINZ_RETRIES {
                return Ok(r);
            }
            attempt += 1;
            std::thread::sleep(Duration::from_secs(2 * attempt as u64));
        }
    }

    fn get_once(&self, url: &str) -> Result<HttpResponse, String> {
        if !url.starts_with("https://") {
            return Err(format!("refusing non-HTTPS URL {url}"));
        }
        let resp = match self.agent.get(url).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(e.to_string()),
        };
        let status = resp.status();
        let mut body = Vec::new();
        use std::io::Read as _;
        resp.into_reader()
            .take(MAX_BODY_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|e| format!("reading response: {e}"))?;
        if body.len() as u64 > MAX_BODY_BYTES {
            return Err("response too large".into());
        }
        Ok(HttpResponse { status, body })
    }
}

/// On-disk response cache (one file per URL, named by the URL's SHA-1;
/// only HTTP 200 bodies are stored; age = file modification time).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseCache {
    pub dir: PathBuf,
    pub max_age: Duration,
}

impl ResponseCache {
    pub fn new(dir: impl Into<PathBuf>, max_age: Duration) -> ResponseCache {
        ResponseCache { dir: dir.into(), max_age }
    }

    fn path(&self, url: &str) -> PathBuf {
        let h = Sha1::digest(url.as_bytes());
        self.dir.join(format!("{}.bin", crate::util::hex(&h)))
    }

    /// Fresh cached body for `url`.
    pub fn get(&self, url: &str) -> Option<HttpResponse> {
        let p = self.path(url);
        let age = std::fs::metadata(&p).ok()?.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok())?;
        if age > self.max_age {
            return None;
        }
        std::fs::read(&p).ok().map(|body| HttpResponse { status: 200, body })
    }

    /// Store a successful response (other statuses are ignored).
    pub fn put(&self, url: &str, r: &HttpResponse) {
        if r.status != 200 {
            return;
        }
        if std::fs::create_dir_all(&self.dir).is_ok() {
            let p = self.path(url);
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, &r.body).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    /// Cached GET: the cache unless `refresh`, else `get` (and store).
    pub fn fetch(&self, url: &str, get: HttpGet<'_>, refresh: bool) -> Result<HttpResponse, String> {
        if !refresh {
            if let Some(r) = self.get(url) {
                return Ok(r);
            }
        }
        let r = get(url)?;
        self.put(url, &r);
        Ok(r)
    }

    /// Remove every cached response.
    pub fn clear(&self) -> std::io::Result<()> {
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    if e.path().extension().is_some_and(|x| x == "bin") {
                        std::fs::remove_file(e.path())?;
                    }
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Whether `url` has a fresh entry.
    pub fn contains(&self, url: &str) -> bool {
        self.get(url).is_some()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn is_cacheable(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', ':']).next().unwrap_or("");
    is_musicbrainz(url) || host == "coverartarchive.org" || host.ends_with(".archive.org")
}

/// Results of [`lookup_all`]. `None` = service not enabled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OnlineResults {
    pub accuraterip: Option<ArLookup>,
    pub ctdb: Option<CtdbLookup>,
    pub musicbrainz: Option<MbLookup>,
    /// Front cover of the first MusicBrainz candidate that has one.
    pub cover_art: Option<CoverArt>,
    /// Suggested read offset for this drive model from AccurateRip's table.
    pub drive_offset: Option<DriveOffsetLookup>,
}

impl OnlineResults {
    /// The parts [`crate::session::RipSession::rip`] needs for verification.
    pub fn verification(&self) -> Verification {
        Verification { accuraterip: self.accuraterip.clone(), ctdb: self.ctdb.clone() }
    }
}

/// Run every enabled lookup for `info` with the built-in client.
pub fn lookup_all(info: &DiscInfo, opts: &OnlineOptions) -> OnlineResults {
    if !opts.any() {
        return OnlineResults::default();
    }
    let client = HttpClient::new(opts.timeout);
    let get = |u: &str| client.get(u);
    lookup_all_with(info, opts, &get)
}

/// [`lookup_all`] over an injected HTTP function (MusicBrainz and cover
/// art go through the disk cache when `opts.cache_dir` is set).
pub fn lookup_all_with(info: &DiscInfo, opts: &OnlineOptions, raw_get: HttpGet<'_>) -> OnlineResults {
    let cache = opts.cache_dir.as_ref().map(|d| ResponseCache::new(d, opts.cache_max_age));
    let cached = |u: &str| -> Result<HttpResponse, String> {
        match &cache {
            Some(c) if is_cacheable(u) => c.fetch(u, raw_get, opts.refresh),
            _ => raw_get(u),
        }
    };
    let get: HttpGet<'_> = &cached;
    let mut r = OnlineResults::default();
    if opts.use_accuraterip() {
        r.accuraterip = Some(accuraterip::lookup(&info.ids.accuraterip, get));
        r.drive_offset = Some(accuraterip::lookup_drive_offset(&info.drive, get));
    }
    if opts.use_ctdb() {
        r.ctdb = Some(ctdb::lookup(&info.toc, get));
    }
    if opts.use_musicbrainz() {
        r.musicbrainz = Some(musicbrainz::lookup_with_retry(&info.toc, get, opts.retries, opts.retry_backoff));
    }
    if opts.use_cover_art() {
        if let Some(MbLookup::Found(releases)) = &r.musicbrainz {
            r.cover_art = releases
                .iter()
                .filter(|rel| rel.has_front_cover)
                .find_map(|rel| musicbrainz::fetch_front_cover(&rel.id, get).ok());
        }
    }
    r
}

/// Fetch the front cover of a chosen release (`release_id` = MusicBrainz
/// release MBID) with the built-in client, if cover art is enabled.
pub fn fetch_cover(release_id: &str, opts: &OnlineOptions) -> Option<CoverArt> {
    if !opts.use_cover_art() {
        return None;
    }
    let client = HttpClient::new(opts.timeout);
    fetch_cover_with(release_id, opts, &|u: &str| client.get(u))
}

/// [`fetch_cover`] over an injected HTTP function (uses the disk cache).
pub fn fetch_cover_with(release_id: &str, opts: &OnlineOptions, get: HttpGet<'_>) -> Option<CoverArt> {
    if !opts.use_cover_art() {
        return None;
    }
    let cache = opts.cache_dir.as_ref().map(|d| ResponseCache::new(d, opts.cache_max_age));
    let cached = |u: &str| match &cache {
        Some(c) => c.fetch(u, get, opts.refresh),
        None => get(u),
    };
    musicbrainz::fetch_front_cover(release_id, &cached).ok()
}

/// Explicit "retry MusicBrainz": bypasses the cache and retries
/// `opts.retries.max(2)` times. Built-in client.
pub fn retry_musicbrainz(info: &DiscInfo, opts: &OnlineOptions) -> MbLookup {
    let client = HttpClient::new(opts.timeout);
    retry_musicbrainz_with(info, opts, &|u: &str| client.get(u))
}

/// [`retry_musicbrainz`] over an injected HTTP function.
pub fn retry_musicbrainz_with(info: &DiscInfo, opts: &OnlineOptions, get: HttpGet<'_>) -> MbLookup {
    let o = OnlineOptions {
        enabled: true,
        musicbrainz: true,
        accuraterip: false,
        ctdb: false,
        cover_art: false,
        refresh: true,
        retries: opts.retries.max(2),
        ..opts.clone()
    };
    lookup_all_with(info, &o, get).musicbrainz.unwrap_or_else(|| MbLookup::Failed("not run".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_offline() {
        let o = OnlineOptions::default();
        assert!(!o.any());
        let mut o2 = OnlineOptions { accuraterip: true, musicbrainz: true, ..Default::default() };
        assert!(!o2.any(), "master switch off");
        o2.enabled = true;
        assert!(o2.use_accuraterip() && o2.use_musicbrainz() && !o2.use_ctdb());
        assert!(OnlineOptions::all().use_cover_art());
    }

    #[test]
    fn user_agent_is_generic() {
        assert!(USER_AGENT.starts_with("Lime/"));
        assert!(!USER_AGENT.contains('@'));
        // Contact URL in parentheses, as MusicBrainz asks.
        assert!(USER_AGENT.contains("( https://") && USER_AGENT.ends_with(" )"), "{USER_AGENT}");
        assert!(!USER_AGENT.contains("example.invalid"));
    }

    #[test]
    fn response_cache_and_retry() {
        use crate::session::{InspectOptions, RipSession};
        use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
        use crate::toc::{Toc, TocTrack};
        use std::cell::Cell;
        let dir = std::env::temp_dir().join(format!("lime-rip-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let disc = SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 300)], 600).unwrap(), 1);
        let s = RipSession::inspect(SimulatedDrive::new(disc, SimConfig::default()), &InspectOptions::default()).unwrap();
        let info = s.info().clone();
        let body = format!(
            r#"{{"releases":[{{"id":"r1","title":"T","artist-credit":[{{"name":"A"}}],"media":[{{"position":1,"track-count":2,"discs":[{{"id":"{}"}}],"tracks":[{{"title":"x"}},{{"title":"y"}}]}}]}}]}}"#,
            info.ids.musicbrainz
        );
        let calls = Cell::new(0);
        let fail_first = Cell::new(1);
        let get = |u: &str| -> Result<HttpResponse, String> {
            assert!(is_musicbrainz(u), "{u}");
            calls.set(calls.get() + 1);
            if fail_first.get() > 0 {
                fail_first.set(fail_first.get() - 1);
                return Ok(HttpResponse { status: 503, body: vec![] });
            }
            Ok(HttpResponse { status: 200, body: body.clone().into_bytes() })
        };
        let opts = OnlineOptions {
            enabled: true,
            musicbrainz: true,
            cache_dir: Some(dir.clone()),
            retries: 0,
            retry_backoff: Duration::ZERO,
            ..Default::default()
        };
        // 503 without retries: failed, nothing cached.
        assert!(matches!(lookup_all_with(&info, &opts, &get).musicbrainz, Some(MbLookup::Failed(_))));
        assert_eq!(calls.get(), 1);
        // Explicit retry: succeeds and fills the cache.
        fail_first.set(1);
        let r = retry_musicbrainz_with(&info, &opts, &get);
        assert!(matches!(r, MbLookup::Found(ref v) if v[0].id == "r1"), "{r:?}");
        assert_eq!(calls.get(), 3);
        // Cached now: no network.
        assert!(matches!(lookup_all_with(&info, &opts, &get).musicbrainz, Some(MbLookup::Found(_))));
        assert_eq!(calls.get(), 3);
        let c = ResponseCache::new(&dir, opts.cache_max_age);
        assert!(c.contains(&musicbrainz::lookup_url(&info.toc)));
        // Expired entries are refetched.
        let old = ResponseCache::new(&dir, Duration::ZERO);
        std::thread::sleep(Duration::from_millis(20));
        assert!(old.get(&musicbrainz::lookup_url(&info.toc)).is_none());
        c.clear().unwrap();
        assert!(!c.contains(&musicbrainz::lookup_url(&info.toc)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_detection() {
        assert!(is_musicbrainz("https://musicbrainz.org/ws/2/discid/x"));
        assert!(is_musicbrainz("https://beta.musicbrainz.org/ws/2"));
        assert!(!is_musicbrainz("https://coverartarchive.org/release/x"));
        assert!(!is_musicbrainz("http://db.cuetools.net/lookup2.php?u=musicbrainz.org"));
    }

    /// Every online service is reached over HTTPS (finding N-8), and the
    /// built-in client refuses plain HTTP outright.
    #[test]
    fn all_service_urls_are_https() {
        use crate::toc::{Toc, TocTrack};
        use crate::verify::{accuraterip, ctdb};
        let toc = Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 15213)], 32164).unwrap();
        let urls = [
            accuraterip::AR_BASE_URL.to_string(),
            accuraterip::AR_DRIVE_OFFSETS_URL.to_string(),
            accuraterip::ArDiscId::from_toc(&toc).url(),
            ctdb::CTDB_HOST.to_string(),
            ctdb::lookup_url(&toc, "fast", true),
            musicbrainz::lookup_url(&toc),
            musicbrainz::front_cover_url("d3dc4be9-9749-4959-99e5-133d0cb467fe"),
        ];
        for u in urls {
            assert!(u.starts_with("https://"), "{u}");
        }
        let e = HttpClient::new(Duration::from_secs(1)).get("http://www.accuraterip.com/accuraterip/DriveOffsets.bin").unwrap_err();
        assert!(e.contains("non-HTTPS"), "{e}");
    }
}
