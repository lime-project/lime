//! MusicBrainz disc id, web-service lookup (release candidates) and Cover
//! Art Archive front covers.
//!
//! Disc id (public algorithm): SHA-1 over the ASCII string `%02X` first
//! track, `%02X` last track, `%08X` lead-out (LBA + 150), then 99 × `%08X`
//! track offsets (LBA + 150, 0 for absent tracks); Base64 with `+/=`
//! replaced by `._-`. For Enhanced CDs only the audio session counts
//! (lead-out = data start − 11 400).
//!
//! Requests go through the caller's [`HttpGet`]; the built-in client in
//! [`crate::online`] enforces MusicBrainz's 1 request/second limit and a
//! generic User-Agent.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};

use super::ctdb::mb_base64;
use super::HttpGet;
use crate::session::{AlbumMetadata, TrackMetadata};
use crate::toc::{Toc, LEAD_IN_FRAMES};
use crate::RipError;

fn audio_bounds(toc: &Toc) -> (u8, u8, i32) {
    let first = toc.first_audio().map(|t| t.number).unwrap_or(1);
    let last = toc.last_audio().map(|t| t.number).unwrap_or(first);
    (first, last, toc.audio_leadout())
}

/// MusicBrainz disc id.
pub fn disc_id(toc: &Toc) -> String {
    let (first, last, leadout) = audio_bounds(toc);
    let mut s = format!("{first:02X}{last:02X}{:08X}", leadout + LEAD_IN_FRAMES);
    for n in 1..=99u8 {
        let off = if n >= first && n <= last {
            toc.track(n).map(|t| t.start + LEAD_IN_FRAMES).unwrap_or(0)
        } else {
            0
        };
        s.push_str(&format!("{off:08X}"));
    }
    mb_base64(&Sha1::digest(s.as_bytes()))
}

/// The `toc` parameter: `first+last+leadout+offset1+…` (frames incl. 150).
pub fn toc_param(toc: &Toc) -> String {
    let (first, last, leadout) = audio_bounds(toc);
    let mut parts = vec![first.to_string(), last.to_string(), (leadout + LEAD_IN_FRAMES).to_string()];
    for t in toc.tracks.iter().filter(|t| t.number >= first && t.number <= last) {
        parts.push((t.start + LEAD_IN_FRAMES).to_string());
    }
    parts.join("+")
}

/// Web-service lookup URL (JSON, with artist credits, recordings, labels
/// and release groups). The `toc` parameter makes MusicBrainz fall back to
/// a fuzzy TOC search when the disc id itself is unknown.
pub fn lookup_url(toc: &Toc) -> String {
    format!(
        "https://musicbrainz.org/ws/2/discid/{}?toc={}&inc=artist-credits+recordings+labels+release-groups&cdstubs=no&fmt=json",
        disc_id(toc),
        toc_param(toc)
    )
}

/// Browser URL to attach the disc id to a release.
pub fn submit_url(toc: &Toc) -> String {
    let (first, last, _) = audio_bounds(toc);
    format!(
        "https://musicbrainz.org/cdtoc/attach?id={}&tracks={}&toc={}",
        disc_id(toc),
        last - first + 1,
        toc_param(toc).replace('+', "%20")
    )
}

/// One track of a release candidate's medium.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MbTrack {
    /// 1-based position on the medium.
    pub position: u32,
    pub title: String,
    pub artist: String,
    pub length_ms: Option<u64>,
    pub recording_id: Option<String>,
}

/// A release candidate for the disc.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MbRelease {
    /// Release MBID.
    pub id: String,
    pub release_group_id: Option<String>,
    pub title: String,
    pub artist: String,
    /// Release date as given (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`).
    pub date: Option<String>,
    /// Year of this release (falls back to the release group's first date).
    pub year: Option<u32>,
    /// First release date of the release group.
    pub original_date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub barcode: Option<String>,
    pub label: Option<String>,
    pub catalog_number: Option<String>,
    pub disambiguation: Option<String>,
    /// Position of the matching medium (1-based) and number of media.
    pub disc_number: u32,
    pub disc_total: u32,
    pub medium_title: Option<String>,
    pub medium_format: Option<String>,
    /// Whether the medium lists our exact disc id (false = fuzzy TOC match).
    pub exact_disc_id: bool,
    pub tracks: Vec<MbTrack>,
    /// Cover Art Archive reports a front image.
    pub has_front_cover: bool,
}

impl MbRelease {
    /// Short one-line description for pickers.
    pub fn summary(&self) -> String {
        let mut s = format!("{} - {}", self.artist, self.title);
        if let Some(y) = self.year {
            s.push_str(&format!(" ({y})"));
        }
        if self.disc_total > 1 {
            s.push_str(&format!(" [disc {}/{}]", self.disc_number, self.disc_total));
        }
        let extra: Vec<&str> = [self.country.as_deref(), self.label.as_deref(), self.disambiguation.as_deref()]
            .into_iter()
            .flatten()
            .filter(|x| !x.is_empty())
            .collect();
        if !extra.is_empty() {
            s.push_str(&format!(" \u{b7} {}", extra.join(", ")));
        }
        s
    }

    /// Album metadata for the ripper: medium track `i` maps to the disc's
    /// `i`-th audio track.
    pub fn to_metadata(&self, toc: &Toc) -> AlbumMetadata {
        let mut m = AlbumMetadata {
            artist: self.artist.clone(),
            title: self.title.clone(),
            date: self.date.clone().or_else(|| self.original_date.clone()),
            genre: None,
            disc_number: (self.disc_total > 1).then_some(self.disc_number),
            disc_total: (self.disc_total > 1).then_some(self.disc_total),
            tracks: Default::default(),
            compilation: self.artist.eq_ignore_ascii_case(crate::session::VARIOUS_ARTISTS),
            label: self.label.clone(),
            catalog_number: self.catalog_number.clone(),
            barcode: self.barcode.clone(),
            original_date: self.original_date.clone(),
            musicbrainz_release_id: Some(self.id.clone()).filter(|x| !x.is_empty()),
            musicbrainz_release_group_id: self.release_group_id.clone(),
            notes: None,
        };
        for (i, t) in toc.audio_tracks().enumerate() {
            let title = self.tracks.get(i).map(|x| x.title.clone()).unwrap_or_else(|| format!("Track {:02}", t.number));
            let artist = self.tracks.get(i).map(|x| x.artist.clone()).filter(|a| !a.is_empty() && *a != self.artist);
            let recording_id = self.tracks.get(i).and_then(|x| x.recording_id.clone());
            m.tracks.insert(t.number, TrackMetadata { title, artist, composer: None, recording_id });
        }
        m
    }
}

/// Lookup outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MbLookup {
    /// Candidates, exact disc-id matches first.
    Found(Vec<MbRelease>),
    NotFound,
    Failed(String),
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string).filter(|x| !x.is_empty())
}

/// Join an `artist-credit` array ("A feat. B").
fn credit(v: &Value) -> Option<String> {
    let arr = v.get("artist-credit")?.as_array()?;
    let mut out = String::new();
    for c in arr {
        let name = c
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| c.get("artist").and_then(|a| a.get("name")).and_then(Value::as_str))
            .unwrap_or("");
        out.push_str(name);
        out.push_str(c.get("joinphrase").and_then(Value::as_str).unwrap_or(""));
    }
    (!out.is_empty()).then_some(out)
}

fn year_of(d: &Option<String>) -> Option<u32> {
    d.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

/// Parse a `/ws/2/discid/…?fmt=json` response. `disc_id` selects the
/// matching medium; `track_count` (audio tracks) is the fallback criterion
/// for fuzzy TOC matches.
pub fn parse_discid_response(json: &str, disc_id: &str, track_count: usize) -> Result<Vec<MbRelease>, RipError> {
    let root: Value = serde_json::from_str(json).map_err(|e| RipError::Parse(format!("MusicBrainz JSON: {e}")))?;
    let releases = root.get("releases").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Vec::new();
    for r in &releases {
        let media = r.get("media").and_then(Value::as_array).cloned().unwrap_or_default();
        let has_disc = |m: &Value| {
            m.get("discs")
                .and_then(Value::as_array)
                .is_some_and(|ds| ds.iter().any(|d| d.get("id").and_then(Value::as_str) == Some(disc_id)))
        };
        let count_of = |m: &Value| {
            m.get("track-count")
                .and_then(Value::as_u64)
                .or_else(|| m.get("tracks").and_then(Value::as_array).map(|t| t.len() as u64))
                .unwrap_or(0) as usize
        };
        let (medium, exact) = match media.iter().find(|m| has_disc(m)) {
            Some(m) => (Some(m), true),
            None => (media.iter().find(|m| count_of(m) == track_count).or(media.first()), false),
        };
        let Some(medium) = medium else { continue };
        let artist = credit(r).unwrap_or_else(|| "Unknown Artist".into());
        let tracks = medium
            .get("tracks")
            .and_then(Value::as_array)
            .map(|ts| {
                ts.iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let rec = t.get("recording");
                        MbTrack {
                            position: t.get("position").and_then(Value::as_u64).map(|p| p as u32).unwrap_or(i as u32 + 1),
                            title: s(t, "title").or_else(|| rec.and_then(|r| s(r, "title"))).unwrap_or_default(),
                            artist: credit(t).or_else(|| rec.and_then(credit)).unwrap_or_else(|| artist.clone()),
                            length_ms: t.get("length").and_then(Value::as_u64),
                            recording_id: rec.and_then(|r| s(r, "id")),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rg = r.get("release-group");
        let date = s(r, "date");
        let original_date = rg.and_then(|g| s(g, "first-release-date"));
        let li = r.get("label-info").and_then(Value::as_array).and_then(|a| a.first());
        out.push(MbRelease {
            id: s(r, "id").unwrap_or_default(),
            release_group_id: rg.and_then(|g| s(g, "id")),
            title: s(r, "title").unwrap_or_default(),
            year: year_of(&date).or_else(|| year_of(&original_date)),
            date,
            original_date,
            country: s(r, "country"),
            status: s(r, "status"),
            barcode: s(r, "barcode"),
            label: li.and_then(|l| l.get("label")).and_then(|l| s(l, "name")),
            catalog_number: li.and_then(|l| s(l, "catalog-number")),
            disambiguation: s(r, "disambiguation"),
            disc_number: medium.get("position").and_then(Value::as_u64).unwrap_or(1) as u32,
            disc_total: media.len().max(1) as u32,
            medium_title: s(medium, "title"),
            medium_format: s(medium, "format"),
            exact_disc_id: exact,
            tracks,
            has_front_cover: r
                .get("cover-art-archive")
                .and_then(|c| c.get("front"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            artist,
        });
    }
    // Exact matches first, official before others; otherwise keep MB order.
    out.sort_by_key(|r| (!r.exact_disc_id, r.status.as_deref() != Some("Official")));
    Ok(out)
}

/// Look the disc up on MusicBrainz.
pub fn lookup(toc: &Toc, get: HttpGet<'_>) -> MbLookup {
    match get(&lookup_url(toc)) {
        Ok(r) if r.status == 404 => MbLookup::NotFound,
        Ok(r) if r.status == 200 => {
            match parse_discid_response(&String::from_utf8_lossy(&r.body), &disc_id(toc), toc.audio_track_count()) {
                Ok(v) if v.is_empty() => MbLookup::NotFound,
                Ok(v) => MbLookup::Found(v),
                Err(e) => MbLookup::Failed(e.to_string()),
            }
        }
        Ok(r) if r.status == 503 => MbLookup::Failed("MusicBrainz rate limit (HTTP 503)".into()),
        Ok(r) => MbLookup::Failed(format!("HTTP {}", r.status)),
        Err(e) => MbLookup::Failed(e),
    }
}

/// [`lookup`] with up to `retries` extra attempts after a failure
/// (transport error, rate limit, 5xx), sleeping `backoff × attempt`.
pub fn lookup_with_retry(toc: &Toc, get: HttpGet<'_>, retries: u32, backoff: std::time::Duration) -> MbLookup {
    let mut attempt = 0;
    loop {
        let r = lookup(toc, get);
        if !matches!(r, MbLookup::Failed(_)) || attempt >= retries {
            return r;
        }
        attempt += 1;
        if !backoff.is_zero() {
            std::thread::sleep(backoff * attempt);
        }
    }
}

/// A downloaded cover image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverArt {
    pub release_id: String,
    /// `image/jpeg`, `image/png`, `image/gif` or `image/webp`.
    pub mime: String,
    pub data: Vec<u8>,
}

/// MIME type from magic bytes (images only).
pub fn sniff_image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"GIF8") {
        Some("image/gif")
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn valid_mbid(id: &str) -> bool {
    id.len() == 36
        && id.chars().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Cover Art Archive URL of the 500 px front image of a release.
pub fn front_cover_url(release_id: &str) -> String {
    format!("https://coverartarchive.org/release/{release_id}/front-500")
}

/// Validate and re-encode downloaded cover bytes from pixels (same
/// treatment as covers from Soulseek peers: magic-byte check, bounded
/// decode with a timeout and a memory budget, fresh JPEG/PNG with no
/// metadata or appended data). Everything Lime embeds or writes as
/// `cover.*` from the Cover Art Archive goes through here.
pub fn sanitize_cover(release_id: &str, data: Vec<u8>) -> Result<CoverArt, String> {
    let l = lime_art::sanitize::Limits { max_input_bytes: 20 * 1024 * 1024, max_out_dim: 1500, ..Default::default() };
    let c = lime_art::sanitize::sanitize(data, &l).map_err(|e| format!("cover rejected: {e}"))?;
    let mime = if c.ext == "png" { "image/png" } else { "image/jpeg" };
    Ok(CoverArt { release_id: release_id.to_string(), mime: mime.into(), data: c.bytes })
}

/// Fetch the front cover of a release from the Cover Art Archive. The
/// image is sanitised ([`sanitize_cover`]) before it is returned.
pub fn fetch_front_cover(release_id: &str, get: HttpGet<'_>) -> Result<CoverArt, String> {
    if !valid_mbid(release_id) {
        return Err(format!("invalid release id {release_id:?}"));
    }
    let r = get(&front_cover_url(release_id))?;
    match r.status {
        200 => {
            sniff_image_mime(&r.body).ok_or("cover is not a recognised image")?;
            sanitize_cover(release_id, r.body)
        }
        404 => Err("no front cover".into()),
        s => Err(format!("HTTP {s}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toc::TocTrack;
    use crate::verify::HttpResponse;

    fn doc_toc() -> Toc {
        let offsets = [150, 15363, 32314, 46592, 63414, 80489];
        Toc::new(
            offsets.iter().enumerate().map(|(i, &o)| TocTrack::audio(i as u8 + 1, o - 150)).collect(),
            95462 - 150,
        )
        .unwrap()
    }

    /// Worked example published in the MusicBrainz disc id documentation.
    #[test]
    fn published_example() {
        let toc = doc_toc();
        assert_eq!(disc_id(&toc), "49HHV7Eb8UKF3aQiNmu1GR8vKTY-");
        assert_eq!(toc_param(&toc), "1+6+95462+150+15363+32314+46592+63414+80489");
        assert!(lookup_url(&toc).starts_with("https://musicbrainz.org/ws/2/discid/49HHV7Eb8UKF3aQiNmu1GR8vKTY-?toc=1+6+95462+150"));
    }

    /// Response recorded 2026-11 for the documentation disc.
    #[test]
    fn parse_recorded_fixture() {
        let json = include_str!("fixtures/mb_discid_49HHV7Eb8UKF3aQiNmu1GR8vKTY.json");
        let v = parse_discid_response(json, "49HHV7Eb8UKF3aQiNmu1GR8vKTY-", 6).unwrap();
        assert_eq!(v.len(), 1);
        let r = &v[0];
        assert_eq!(r.id, "d3dc4be9-9749-4959-99e5-133d0cb467fe");
        assert_eq!(r.title, "Ettella Diamant");
        assert_eq!(r.artist, "Ettella Diamant");
        assert_eq!(r.year, Some(2004));
        assert_eq!(r.country.as_deref(), Some("SK"));
        assert_eq!(r.barcode.as_deref(), Some("8586010200415"));
        assert_eq!(r.label.as_deref(), Some("Deadred Records"));
        assert_eq!(r.catalog_number.as_deref(), Some("DR E006"));
        assert_eq!((r.disc_number, r.disc_total), (1, 1));
        assert!(r.exact_disc_id && r.has_front_cover);
        let titles: Vec<_> = r.tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Rysperdal Gstp", "Nicotine", "Genius", "Twilight", "Dunkelheit", "Smog"]);
        assert_eq!(r.tracks[0].length_ms, Some(202840));
        let m = r.to_metadata(&doc_toc());
        assert_eq!(m.artist, "Ettella Diamant");
        assert_eq!(m.date.as_deref(), Some("2004"));
        assert_eq!(m.tracks[&6].title, "Smog");
        assert_eq!(m.tracks[&6].artist, None);
        assert_eq!(m.disc_number, None);
    }

    /// Crafted multi-disc / multi-candidate response in the documented shape.
    #[test]
    fn multi_disc_candidates() {
        let json = r#"{"releases":[
          {"id":"00000000-0000-0000-0000-000000000001","title":"Box","status":"Bootleg",
           "artist-credit":[{"name":"Various Artists","joinphrase":""}],
           "media":[{"position":1,"track-count":2,"tracks":[]},{"position":2,"track-count":3,"tracks":[]}]},
          {"id":"00000000-0000-0000-0000-000000000002","title":"Best Of","status":"Official","date":"1999-05-01",
           "artist-credit":[{"name":"A","joinphrase":" & "},{"name":"B","joinphrase":""}],
           "release-group":{"id":"rg","first-release-date":"1998"},
           "cover-art-archive":{"front":false},
           "media":[{"position":1,"track-count":3,"tracks":[]},
                    {"position":2,"track-count":3,"discs":[{"id":"DISC"}],"format":"CD","tracks":[
              {"position":1,"title":"x","artist-credit":[{"name":"A","joinphrase":""}]},
              {"position":2,"title":"y","artist-credit":[{"name":"C","joinphrase":" feat. "},{"name":"D","joinphrase":""}]},
              {"position":3,"title":"z"}]}]}]}"#;
        let v = parse_discid_response(json, "DISC", 3).unwrap();
        assert_eq!(v.len(), 2);
        let best = &v[0];
        assert_eq!(best.id, "00000000-0000-0000-0000-000000000002", "exact disc id first");
        assert_eq!(best.artist, "A & B");
        assert_eq!((best.disc_number, best.disc_total), (2, 2));
        assert_eq!(best.year, Some(1999));
        assert_eq!(best.original_date.as_deref(), Some("1998"));
        assert_eq!(best.tracks[1].artist, "C feat. D");
        assert_eq!(best.tracks[2].artist, "A & B");
        assert!(!best.has_front_cover);
        assert!(best.summary().contains("[disc 2/2]"));
        let fuzzy = &v[1];
        assert!(!fuzzy.exact_disc_id);
        assert_eq!(fuzzy.disc_number, 2, "fuzzy match picks the medium with the right track count");
        let toc = Toc::new((0..3).map(|i| TocTrack::audio(i + 1, i as i32 * 1000)).collect(), 3000).unwrap();
        let m = best.to_metadata(&toc);
        assert_eq!(m.disc_number, Some(2));
        assert_eq!(m.tracks[&2].artist.as_deref(), Some("C feat. D"));
        assert!(parse_discid_response("not json", "x", 1).is_err());
    }

    #[test]
    fn lookup_statuses() {
        let toc = doc_toc();
        let nf = |_: &str| -> Result<HttpResponse, String> { Ok(HttpResponse { status: 404, body: b"{}".to_vec() }) };
        assert_eq!(lookup(&toc, &nf), MbLookup::NotFound);
        let body = include_bytes!("fixtures/mb_discid_49HHV7Eb8UKF3aQiNmu1GR8vKTY.json").to_vec();
        let url = lookup_url(&toc);
        let ok = move |u: &str| -> Result<HttpResponse, String> {
            assert_eq!(u, url);
            Ok(HttpResponse { status: 200, body: body.clone() })
        };
        assert!(matches!(lookup(&toc, &ok), MbLookup::Found(v) if v.len() == 1));
        let off = |_: &str| -> Result<HttpResponse, String> { Err("offline".into()) };
        assert!(matches!(lookup(&toc, &off), MbLookup::Failed(_)));
    }

    #[test]
    fn cover_art() {
        let id = "d3dc4be9-9749-4959-99e5-133d0cb467fe";
        let mut real = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut real, 90)
            .encode_image(&image::RgbImage::from_fn(40, 30, |x, y| image::Rgb([x as u8 * 5, y as u8 * 7, 90])))
            .unwrap();
        // A polyglot: valid JPEG + appended ZIP/script.
        real.extend_from_slice(b"PK\x03\x04evil.js;alert(1)");
        let jpeg = move |u: &str| -> Result<HttpResponse, String> {
            assert_eq!(u, "https://coverartarchive.org/release/d3dc4be9-9749-4959-99e5-133d0cb467fe/front-500");
            Ok(HttpResponse { status: 200, body: real.clone() })
        };
        let c = fetch_front_cover(id, &jpeg).unwrap();
        assert_eq!(c.mime, "image/jpeg");
        // Finding N-10: re-encoded from pixels, the appended data is gone.
        assert!(!c.data.windows(4).any(|w| w == b"PK\x03\x04"));
        assert_eq!(&c.data[c.data.len() - 2..], &[0xFF, 0xD9]);
        // Magic bytes alone (undecodable) are no longer enough.
        let fake = |_: &str| -> Result<HttpResponse, String> { Ok(HttpResponse { status: 200, body: vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2] }) };
        assert!(fetch_front_cover(id, &fake).is_err());
        let html = |_: &str| -> Result<HttpResponse, String> { Ok(HttpResponse { status: 200, body: b"<html>".to_vec() }) };
        assert!(fetch_front_cover(id, &html).is_err());
        assert!(fetch_front_cover("../../etc", &jpeg).is_err());
        assert_eq!(sniff_image_mime(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
    }
}
