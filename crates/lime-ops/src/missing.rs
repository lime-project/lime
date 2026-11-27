//! Missing tracks finder: match each local album to a MusicBrainz release,
//! report the release's tracks the library lacks ("9 of 12"), and
//! optionally list an artist's albums/EPs the library has none of.
//!
//! Release choice per album:
//! 1. a release the user pinned (Change Release),
//! 2. the MusicBrainz release id in the album's tags,
//! 3. a search by album + artist; the top candidates' tracklists are
//!    compared with the local tracks (disc/track numbers, titles,
//!    durations) and the best fitting edition wins — the one that explains
//!    the most local tracks with the fewest extras, so a standard edition is
//!    preferred over a deluxe one the user does not own.
//!
//! Results are stored per album key in `album_mb` (have/total and the JSON
//! report); a later run reuses them unless the album's tracks changed or a
//! refresh is asked for. Dismissed albums are skipped.

use crate::mb::{self, FetchError, Fetcher, Release, ReleaseSummary};
use crate::Result;
use lime_db::{AlbumEntry, AlbumSort, BrowseFilter, Db};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

pub mod acquire;
pub use acquire::{AcquireProvider, MissingItem};

// ------------------------------------------------------------ local side --

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTrack {
    pub id: i64,
    pub title: String,
    pub track_no: Option<u16>,
    pub disc_no: Option<u16>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct LocalAlbum {
    pub key: String,
    pub album: String,
    pub artist: String,
    pub compilation: bool,
    pub first_track: i64,
    pub tracks: Vec<LocalTrack>,
}

impl LocalAlbum {
    /// Changes when tracks are added, removed or retagged.
    pub fn fingerprint(&self) -> String {
        let dur: u64 = self.tracks.iter().map(|t| t.duration_ms / 1000).sum();
        let nums: u64 = self.tracks.iter().map(|t| t.track_no.unwrap_or(0) as u64 * 31 + t.disc_no.unwrap_or(0) as u64).sum();
        format!("{}:{dur}:{nums}", self.tracks.len())
    }
}

/// Albums of the library (optionally one artist, case-insensitive substring).
pub fn local_albums(db: &Db, artist: Option<&str>) -> Result<Vec<LocalAlbum>> {
    let filter = BrowseFilter::default();
    let want = artist.map(|a| a.to_lowercase());
    let mut out = Vec::new();
    for a in db.browse_albums(&filter, AlbumSort::Artist)? {
        if let Some(w) = &want {
            if !a.artist.to_lowercase().contains(w.as_str()) {
                continue;
            }
        }
        out.push(load_album(db, &a)?);
    }
    Ok(out)
}

pub fn load_album(db: &Db, a: &AlbumEntry) -> Result<LocalAlbum> {
    let ids = db.album_tracks(&a.key)?;
    let mut tracks = Vec::with_capacity(ids.len());
    for c in ids.chunks(900) {
        for r in db.rows(c)? {
            tracks.push(LocalTrack { id: r.id, title: r.title, track_no: r.track_no, disc_no: r.disc_no, duration_ms: r.duration_ms });
        }
    }
    Ok(LocalAlbum { key: a.key.clone(), album: a.album.clone(), artist: a.artist.clone(), compilation: a.compilation, first_track: a.first_track, tracks })
}

/// MusicBrainz release id from the tags of the album's first readable file.
fn tagged_release(db: &Db, al: &LocalAlbum) -> Option<String> {
    for t in al.tracks.iter().take(3) {
        let path = db.path_of(t.id).ok().flatten()?;
        if let Ok(m) = lime_tags::read(std::path::Path::new(&path)) {
            return m.musicbrainz.release.filter(|r| mb::valid_mbid(r));
        }
    }
    None
}

// -------------------------------------------------------------- matching --

/// Lowercase, accents and punctuation dropped, bracketed qualifiers
/// ("(Remastered 2009)", "[Live]") and "feat." parts removed.
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            _ => {
                for l in c.to_lowercase() {
                    let l = fold_accent(l);
                    if l.is_alphanumeric() {
                        out.push(l);
                    } else if !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
            }
        }
    }
    let t = out.trim();
    let t = t.split(" feat ").next().unwrap_or(t);
    let t = t.split(" ft ").next().unwrap_or(t);
    let t = t.replace(" and ", " ").replace('&', " ");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fold_accent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        '’' | '‘' | '`' => '\'',
        c => c,
    }
}

fn lev(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Title similarity 0..1 on normalized strings.
pub fn similarity(a: &str, b: &str) -> f32 {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    if (a.len() >= 4 && b.contains(&a)) || (b.len() >= 4 && a.contains(&b)) {
        return 0.85;
    }
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let d = lev(&ca, &cb);
    1.0 - d as f32 / ca.len().max(cb.len()) as f32
}

fn dur_score(local_ms: u64, rel_ms: Option<u64>) -> f32 {
    let Some(r) = rel_ms.filter(|r| *r > 0) else { return 0.3 };
    if local_ms == 0 {
        return 0.3;
    }
    let d = (local_ms as i64 - r as i64).unsigned_abs();
    if d <= 2_500 {
        1.0
    } else if d <= 6_000 {
        0.6
    } else if d <= 15_000 {
        0.2
    } else {
        0.0
    }
}

/// Track of a release, flattened: (index of medium among audio media, medium position, track).
type Flat<'a> = (usize, u32, &'a mb::RelTrack);

/// Local track index → flattened release track index.
#[derive(Debug, Clone, Default)]
pub struct Assignment {
    pub pairs: Vec<(usize, usize)>,
    pub score: f32,
}

fn flatten(rel: &Release) -> Vec<Flat<'_>> {
    rel.audio_media().iter().enumerate().flat_map(|(mi, m)| m.tracks.iter().map(move |t| (mi, m.position, t))).collect()
}

/// Greedy best-pair assignment of local tracks to release tracks.
pub fn assign(local: &[LocalTrack], rel: &Release) -> Assignment {
    let flat = flatten(rel);
    let discs: HashSet<u16> = local.iter().filter_map(|t| t.disc_no).collect();
    let has_discs = discs.iter().any(|d| *d > 1);
    let mut cands: Vec<(f32, usize, usize)> = Vec::new();
    for (li, l) in local.iter().enumerate() {
        for (ri, (mi, mpos, t)) in flat.iter().enumerate() {
            let title = similarity(&l.title, &t.title);
            let dur = dur_score(l.duration_ms, t.length_ms);
            let pos = match (l.disc_no, l.track_no) {
                (_, Some(n)) if n as u32 != t.position => 0.0,
                (Some(d), Some(_)) if has_discs => {
                    if d as u32 == *mpos {
                        1.5
                    } else {
                        0.0
                    }
                }
                (_, Some(_)) => {
                    if *mi == 0 {
                        1.0
                    } else {
                        0.4
                    }
                }
                _ => 0.0,
            };
            let score = title * 3.0 + dur * 2.0 + pos;
            // Accept: good title, or right position with a plausible length.
            if title >= 0.75 || (pos >= 1.0 && dur >= 0.6) || (title >= 0.5 && dur >= 0.6) {
                cands.push((score, li, ri));
            }
        }
    }
    cands.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut lu, mut ru) = (vec![false; local.len()], vec![false; flat.len()]);
    let mut a = Assignment::default();
    for (s, li, ri) in cands {
        if lu[li] || ru[ri] {
            continue;
        }
        lu[li] = true;
        ru[ri] = true;
        a.pairs.push((li, ri));
        a.score += s;
    }
    a
}

// ---------------------------------------------------------------- report --

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingTrack {
    /// Medium position (1-based) and track position on it.
    pub disc: u32,
    pub position: u32,
    pub number: String,
    pub title: String,
    pub artist: String,
    pub length_ms: Option<u64>,
    pub recording_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub release_group_id: Option<String>,
    pub date: Option<String>,
    pub country: Option<String>,
    pub formats: String,
    pub disambiguation: Option<String>,
    pub status: Option<String>,
    pub media: u32,
    #[serde(default)]
    pub has_front_cover: bool,
}

impl ReleaseInfo {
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
        if let Some(d) = self.disambiguation.as_ref().filter(|d| !d.is_empty()) {
            p.push(d.clone());
        }
        p.join(" \u{b7} ")
    }
}

/// How the release was chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Search,
    Tags,
    Pinned,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlbumReport {
    pub album_key: String,
    pub album: String,
    pub artist: String,
    pub first_track: i64,
    pub release: ReleaseInfo,
    pub source: Source,
    pub have: u32,
    pub total: u32,
    pub missing: Vec<MissingTrack>,
    /// Local songs not on this release (bonus tracks of another edition).
    pub extras: Vec<String>,
    /// Share of the local tracks found on the release (0..1).
    pub confidence: f32,
    pub fingerprint: String,
    pub multi_disc: bool,
}

impl AlbumReport {
    pub fn is_incomplete(&self) -> bool {
        self.have < self.total
    }

    /// Acquire-hook items for the missing tracks.
    pub fn missing_items(&self) -> Vec<MissingItem> {
        self.missing
            .iter()
            .map(|m| MissingItem {
                artist: if m.artist.is_empty() { self.release.artist.clone() } else { m.artist.clone() },
                album: self.release.title.clone(),
                title: Some(m.title.clone()),
                disc: Some(m.disc),
                track: Some(m.position),
                length_ms: m.length_ms,
                release_id: Some(self.release.id.clone()),
                release_group_id: self.release.release_group_id.clone(),
                recording_id: m.recording_id.clone(),
                artist_id: self.release.artist_id.clone(),
                album_key: Some(self.album_key.clone()),
                year: self.release.date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok()),
            })
            .collect()
    }

    /// Plain-text list (Copy list).
    pub fn to_text(&self) -> String {
        let mut s = format!("{} - {}  ({} of {})\n", self.artist, self.album, self.have, self.total);
        for m in &self.missing {
            let n = if self.multi_disc { format!("{}-{:02}", m.disc, m.position) } else { format!("{:02}", m.position) };
            let len = m.length_ms.map(|l| format!("  {}", fmt_len(l))).unwrap_or_default();
            s.push_str(&format!("  {n}  {}{len}\n", m.title));
        }
        s
    }
}

pub fn fmt_len(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

fn info_of(r: &Release) -> ReleaseInfo {
    ReleaseInfo {
        id: r.id.clone(),
        title: r.title.clone(),
        artist: r.artist.clone(),
        artist_id: r.artist_id.clone(),
        release_group_id: r.release_group_id.clone(),
        date: r.date.clone(),
        country: r.country.clone(),
        formats: r.formats(),
        disambiguation: r.disambiguation.clone(),
        status: r.status.clone(),
        media: r.media.len() as u32,
        has_front_cover: r.has_front_cover,
    }
}

/// "Album (Disc 2)", "Album [CD 1]", "Album - Disc 1" → the disc number.
fn disc_hint(album: &str) -> Option<u32> {
    let l = album.to_lowercase();
    for kw in ["disc ", "disk ", "cd ", "cd"] {
        if let Some(i) = l.rfind(kw) {
            let rest = &l[i + kw.len()..];
            let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = n.parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

/// Build the report for `local` against `rel`.
pub fn report(local: &LocalAlbum, rel: &Release, source: Source) -> AlbumReport {
    let a = assign(&local.tracks, rel);
    let flat = flatten(rel);
    let used: HashSet<usize> = a.pairs.iter().map(|p| p.1).collect();
    let matched_local: HashSet<usize> = a.pairs.iter().map(|p| p.0).collect();
    // An album split per disc ("Album (Disc 2)") only owes its own medium.
    let media_of_matches: HashSet<usize> = a.pairs.iter().map(|p| flat[p.1].0).collect();
    let restrict = (media_of_matches.len() == 1 && rel.audio_media().len() > 1 && disc_hint(&local.album).is_some()).then(|| *media_of_matches.iter().next().unwrap());
    let in_scope = |ri: usize| restrict.is_none_or(|m| flat[ri].0 == m);
    let total = (0..flat.len()).filter(|&ri| in_scope(ri)).count() as u32;
    let missing = (0..flat.len())
        .filter(|ri| in_scope(*ri) && !used.contains(ri))
        .map(|ri| {
            let (_, mpos, t) = flat[ri];
            MissingTrack {
                disc: mpos,
                position: t.position,
                number: t.number.clone(),
                title: t.title.clone(),
                artist: if t.artist == rel.artist { String::new() } else { t.artist.clone() },
                length_ms: t.length_ms,
                recording_id: t.recording_id.clone(),
            }
        })
        .collect();
    let extras = local.tracks.iter().enumerate().filter(|(i, _)| !matched_local.contains(i)).map(|(_, t)| t.title.clone()).collect();
    let have = a.pairs.iter().filter(|p| in_scope(p.1)).count() as u32;
    AlbumReport {
        album_key: local.key.clone(),
        album: local.album.clone(),
        artist: local.artist.clone(),
        first_track: local.first_track,
        release: info_of(rel),
        source,
        have,
        total,
        missing,
        extras,
        confidence: if local.tracks.is_empty() { 0.0 } else { a.pairs.len() as f32 / local.tracks.len() as f32 },
        fingerprint: local.fingerprint(),
        multi_disc: restrict.is_none() && rel.audio_media().len() > 1,
    }
}

/// Rank for picking among candidate releases: explains most local tracks,
/// fewest extras, then fewest missing, then official.
/// Then official, then the usual formats (CD, digital) over cassettes & co.
fn fitness(r: &AlbumReport, official: bool) -> (u32, i64, i64, bool, u8) {
    (r.have, -(r.extras.len() as i64), -(r.missing.len() as i64), official, format_rank(&r.release.formats))
}

fn format_rank(formats: &str) -> u8 {
    let f = formats.to_ascii_lowercase();
    if f.contains("cd") {
        3
    } else if f.contains("digital") {
        2
    } else if f.contains("vinyl") {
        1
    } else {
        0
    }
}

/// Pre-rank search hits before fetching tracklists.
fn rank_candidates(local: &LocalAlbum, hits: Vec<ReleaseSummary>) -> Vec<ReleaseSummary> {
    let n = local.tracks.len() as i64;
    let mut v: Vec<(f32, ReleaseSummary)> = hits
        .into_iter()
        .filter(|h| h.score >= 60)
        .filter(|h| similarity(&h.title, &local.album) >= 0.6 || norm(&h.title).starts_with(&norm(&local.album)))
        .filter(|h| local.compilation || local.artist.is_empty() || similarity(&h.artist, &local.artist) >= 0.5 || h.artist.to_lowercase().contains(&local.artist.to_lowercase()))
        .map(|h| {
            let tc = h.track_count as i64;
            let count = if tc >= n { 1.0 / (1.0 + (tc - n) as f32 * 0.25) } else { 0.3 / (1.0 + (n - tc) as f32) };
            let official = if h.status.as_deref() == Some("Official") { 0.3 } else { 0.0 };
            let s = count * 2.0 + official + h.score as f32 / 100.0 + similarity(&h.title, &local.album) + format_rank(&h.formats) as f32 * 0.1;
            (s, h)
        })
        .collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

/// Outcome of matching one album.
#[derive(Debug, Clone, PartialEq)]
pub enum Match {
    Found(Box<AlbumReport>),
    NoMatch,
}

/// Candidate releases fetched per album when searching.
pub const SEARCH_DEPTH: usize = 4;

/// Match one album (network/cache through `f`).
pub fn match_album(db: &Db, f: &Fetcher, local: &LocalAlbum, pinned: Option<&str>) -> std::result::Result<Match, FetchError> {
    if let Some(id) = pinned {
        let rel = mb::release(f, db, id)?;
        return Ok(Match::Found(Box::new(report(local, &rel, Source::Pinned))));
    }
    if let Some(id) = tagged_release(db, local) {
        match mb::release(f, db, &id) {
            Ok(rel) => return Ok(Match::Found(Box::new(report(local, &rel, Source::Tags)))),
            Err(FetchError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    if local.album.trim().is_empty() {
        return Ok(Match::NoMatch);
    }
    let artist = (!local.compilation && !local.artist.is_empty()).then_some(local.artist.as_str());
    let ranked = rank_candidates(local, mb::search(f, db, &local.album, artist)?);
    // Editions with the same track count and format almost always share a
    // tracklist: fetch one of each (in rank order) so a standard, a
    // deluxe and a regional edition all get compared.
    let mut seen_shapes = HashSet::new();
    let hits: Vec<&ReleaseSummary> = ranked.iter().filter(|h| seen_shapes.insert((h.track_count, format_rank(&h.formats)))).collect();
    let mut best: Option<(AlbumReport, bool)> = None;
    for h in hits.into_iter().take(SEARCH_DEPTH) {
        // With every local track explained and no extras, only an edition
        // with fewer tracks could still win.
        if let Some((b, _)) = &best {
            if b.extras.is_empty() && b.have as usize == local.tracks.len() && h.track_count >= b.total {
                continue;
            }
        }
        let rel = match mb::release(f, db, &h.id) {
            Ok(r) => r,
            Err(FetchError::NotFound) => continue,
            Err(e) => return Err(e),
        };
        let r = report(local, &rel, Source::Search);
        let official = rel.status.as_deref() == Some("Official");
        let perfect = r.extras.is_empty() && r.missing.is_empty();
        if best.as_ref().is_none_or(|(b, bo)| fitness(&r, official) > fitness(b, *bo)) {
            best = Some((r, official));
        }
        if perfect {
            break;
        }
    }
    match best {
        Some((r, _)) if r.confidence >= 0.5 && r.have > 0 => Ok(Match::Found(Box::new(r))),
        _ => Ok(Match::NoMatch),
    }
}

/// Editions to offer in Change Release: the release group's releases.
pub fn alternatives(db: &Db, f: &Fetcher, report: &AlbumReport) -> std::result::Result<Vec<ReleaseSummary>, FetchError> {
    let Some(rg) = &report.release.release_group_id else { return Ok(Vec::new()) };
    let mut v = mb::group_releases(f, db, rg)?;
    v.sort_by(|a, b| (a.status.as_deref() != Some("Official"), a.date.clone().unwrap_or_default()).cmp(&(b.status.as_deref() != Some("Official"), b.date.clone().unwrap_or_default())));
    Ok(v)
}

/// Search results to offer when the album has no match yet.
pub fn search_candidates(db: &Db, f: &Fetcher, local: &LocalAlbum) -> std::result::Result<Vec<ReleaseSummary>, FetchError> {
    let artist = (!local.compilation && !local.artist.is_empty()).then_some(local.artist.as_str());
    mb::search(f, db, &local.album, artist)
}

// ------------------------------------------------------------------ scan --

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub artist: Option<String>,
    /// Re-match every album (ignore stored results and fresh cache).
    pub refresh: bool,
    /// Albums with fewer tracks are skipped unless their tags carry a
    /// MusicBrainz release id (loose singles are noise).
    pub min_tracks: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub album: String,
    pub looked_up: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ScanSummary {
    /// Incomplete, not dismissed, in display order.
    pub incomplete: Vec<AlbumReport>,
    pub complete: usize,
    pub no_match: usize,
    pub skipped: usize,
    pub dismissed: usize,
    pub errors: Vec<(String, String)>,
    /// Albums that need a lookup but none could be made (offline, no cache).
    pub offline: usize,
    pub cancelled: bool,
}

/// Match every album and store the results.
pub fn scan(db: &Db, f: &Fetcher, opts: &ScanOptions, cancel: &AtomicBool, mut progress: impl FnMut(&Progress)) -> Result<ScanSummary> {
    let albums = local_albums(db, opts.artist.as_deref())?;
    let stored: HashMap<String, lime_db::AlbumMb> = db.album_mb_all()?.into_iter().map(|m| (m.album_key.clone(), m)).collect();
    let mut sum = ScanSummary::default();
    let mut p = Progress { total: albums.len(), ..Default::default() };
    for al in &albums {
        if cancel.load(Ordering::Relaxed) {
            sum.cancelled = true;
            break;
        }
        p.album = format!("{} - {}", al.artist, al.album);
        progress(&p);
        p.done += 1;
        let st = stored.get(&al.key);
        if st.is_some_and(|s| s.dismissed) {
            sum.dismissed += 1;
            continue;
        }
        let pinned = st.filter(|s| s.pinned).and_then(|s| s.release_id.clone());
        // Reuse a stored result while the album is unchanged.
        if !opts.refresh {
            if let Some(s) = st {
                let rep: Option<AlbumReport> = s.report.as_deref().and_then(|j| serde_json::from_str(j).ok());
                match (&rep, s.status.as_str()) {
                    (Some(r), "matched") if r.fingerprint == al.fingerprint() && (pinned.is_none() || pinned.as_deref() == Some(r.release.id.as_str())) => {
                        if r.is_incomplete() {
                            sum.incomplete.push(r.clone());
                        } else {
                            sum.complete += 1;
                        }
                        continue;
                    }
                    (None, "no_match") if s.report.is_none() && s.checked > 0 && !f.refresh => {
                        sum.no_match += 1;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if al.tracks.len() < opts.min_tracks.max(1) && pinned.is_none() && tagged_release(db, al).is_none() {
            sum.skipped += 1;
            continue;
        }
        p.looked_up += 1;
        match match_album(db, f, al, pinned.as_deref()) {
            Ok(Match::Found(r)) => {
                let json = serde_json::to_string(&*r).ok();
                db.album_mb_store(&al.key, Some(&r.release.id), Some((r.have, r.total)), "matched", json.as_deref())?;
                if r.is_incomplete() {
                    sum.incomplete.push(*r);
                } else {
                    sum.complete += 1;
                }
            }
            Ok(Match::NoMatch) => {
                db.album_mb_store(&al.key, None, None, "no_match", None)?;
                sum.no_match += 1;
            }
            Err(FetchError::Offline) => sum.offline += 1,
            Err(e) => sum.errors.push((p.album.clone(), e.to_string())),
        }
    }
    p.album.clear();
    progress(&p);
    Ok(sum)
}

/// Stored incomplete albums (no network), for showing the last results.
pub fn stored_incomplete(db: &Db) -> Result<Vec<AlbumReport>> {
    let mut v: Vec<AlbumReport> = db
        .album_mb_all()?
        .into_iter()
        .filter(|m| !m.dismissed && m.status == "matched")
        .filter_map(|m| m.report.and_then(|j| serde_json::from_str::<AlbumReport>(&j).ok()))
        .filter(|r| r.is_incomplete())
        .collect();
    v.sort_by(|a, b| (a.artist.to_lowercase(), a.album.to_lowercase()).cmp(&(b.artist.to_lowercase(), b.album.to_lowercase())));
    Ok(v)
}

/// Pin `release_id` for an album and re-match it right away.
pub fn change_release(db: &Db, f: &Fetcher, album_key: &str, release_id: &str) -> Result<std::result::Result<AlbumReport, FetchError>> {
    let Some(entry) = db.browse_albums(&BrowseFilter::default(), AlbumSort::Artist)?.into_iter().find(|a| a.key == album_key) else {
        return Ok(Err(FetchError::Failed("the album is no longer in the library".into())));
    };
    let local = load_album(db, &entry)?;
    let rel = match mb::release(f, db, release_id) {
        Ok(r) => r,
        Err(e) => return Ok(Err(e)),
    };
    db.album_mb_pin(album_key, Some(release_id))?;
    let r = report(&local, &rel, Source::Pinned);
    let json = serde_json::to_string(&r).ok();
    db.album_mb_store(album_key, Some(&r.release.id), Some((r.have, r.total)), "matched", json.as_deref())?;
    Ok(Ok(r))
}

// --------------------------------------------------- discography gaps --

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistGaps {
    pub artist: String,
    pub artist_id: String,
    pub owned: usize,
    pub missing: Vec<mb::ReleaseGroup>,
}

impl ArtistGaps {
    pub fn items(&self) -> Vec<MissingItem> {
        self.missing
            .iter()
            .map(|g| MissingItem {
                artist: self.artist.clone(),
                album: g.title.clone(),
                release_group_id: Some(g.id.clone()),
                artist_id: Some(self.artist_id.clone()),
                year: g.first_release_date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok()),
                ..Default::default()
            })
            .collect()
    }
}

/// Studio albums and EPs (no secondary type such as Live or Compilation)
/// of each matched artist that the library has no release of.
pub fn discography_gaps(db: &Db, f: &Fetcher, artist: Option<&str>, cancel: &AtomicBool, mut progress: impl FnMut(usize, usize, &str)) -> Result<Vec<ArtistGaps>> {
    let want = artist.map(|a| a.to_lowercase());
    let mut owned: HashMap<String, (String, HashSet<String>)> = HashMap::new();
    for m in db.album_mb_all()? {
        let Some(r) = m.report.and_then(|j| serde_json::from_str::<AlbumReport>(&j).ok()) else { continue };
        let (Some(aid), Some(rg)) = (r.release.artist_id.clone(), r.release.release_group_id.clone()) else { continue };
        if aid == mb::VARIOUS_ARTISTS_ID || want.as_ref().is_some_and(|w| !r.release.artist.to_lowercase().contains(w.as_str())) {
            continue;
        }
        owned.entry(aid).or_insert_with(|| (r.release.artist.clone(), HashSet::new())).1.insert(rg);
    }
    let mut out = Vec::new();
    let mut artists: Vec<_> = owned.into_iter().collect();
    artists.sort_by(|a, b| a.1 .0.to_lowercase().cmp(&b.1 .0.to_lowercase()));
    let total = artists.len();
    for (i, (aid, (name, have))) in artists.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(i, total, &name);
        let groups = match mb::artist_groups(f, db, &aid) {
            Ok(g) => g,
            Err(FetchError::Offline) => continue,
            Err(_) => continue,
        };
        let mut missing: Vec<mb::ReleaseGroup> = groups
            .into_iter()
            .filter(|g| g.secondary_types.is_empty() && matches!(g.primary_type.as_deref(), Some("Album") | Some("EP")) && !have.contains(&g.id))
            .collect();
        missing.sort_by(|a, b| a.first_release_date.cmp(&b.first_release_date));
        if !missing.is_empty() {
            out.push(ArtistGaps { artist: name, artist_id: aid, owned: have.len(), missing });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
