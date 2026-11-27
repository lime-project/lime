//! CUETools DB: TOC string, TOC id, lookup URL, response parsing (entries
//! and metadata) and the whole-disc / per-track CRCs (spec 03 §3).
//!
//! Verified live (2026-11): the `toc` parameter uses plain LBAs (no +150),
//! the XML shape below, and `stride="5880"` (samples). The CRC edge rule
//! (§3.3) follows the documented open-source behaviour: the first stride
//! (5 880 samples) and the last stride plus the remainder
//! (5 880 + N mod 5 880 samples) are excluded.

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use super::HttpGet;
use crate::checksum::Crc32;
use crate::toc::{Toc, BYTES_PER_SAMPLE, SAMPLES_PER_SECTOR};

/// CUETools DB over HTTPS (`db.cuetools.net` has no valid certificate;
/// `db.cue.tools` serves the same API with one — verified 2026-11).
pub const CTDB_HOST: &str = "https://db.cue.tools";
/// CTDB stride in samples (10 sectors).
pub const CTDB_STRIDE_SAMPLES: u64 = 10 * SAMPLES_PER_SECTOR as u64;
/// Samples excluded at the start of the disc for the disc CRC.
pub const CTDB_EDGE_SAMPLES: u64 = CTDB_STRIDE_SAMPLES;

/// Samples excluded at the end of a disc of `total` samples.
pub fn ctdb_tail_samples(total: u64) -> u64 {
    CTDB_STRIDE_SAMPLES + total % CTDB_STRIDE_SAMPLES
}

/// `start:start:…:leadout` (LBA, data tracks prefixed with `-`).
pub fn toc_string(toc: &Toc) -> String {
    let mut parts: Vec<String> = toc
        .tracks
        .iter()
        .map(|t| if t.audio { t.start.to_string() } else { format!("-{}", t.start) })
        .collect();
    parts.push(toc.leadout.to_string());
    parts.join(":")
}

/// URL-safe Base64 variant shared with MusicBrainz (`+`→`.`, `/`→`_`, `=`→`-`).
pub(crate) fn mb_base64(digest: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(digest)
        .chars()
        .map(|c| match c {
            '+' => '.',
            '/' => '_',
            '=' => '-',
            c => c,
        })
        .collect()
}

/// CTDB TOC id: audio track starts relative to the first audio track (tracks
/// 2..N) and the audio length as 8-digit uppercase hex, zero-padded to 100
/// entries, SHA-1, URL-safe Base64.
pub fn toc_id(toc: &Toc) -> String {
    let audio: Vec<_> = toc.audio_tracks().collect();
    let first = audio.first().map(|t| t.start).unwrap_or(0);
    let mut s = String::new();
    for t in audio.iter().skip(1) {
        s.push_str(&format!("{:08X}", t.start - first));
    }
    s.push_str(&format!("{:08X}", toc.audio_leadout() - first));
    let entries = audio.len();
    s.push_str(&"0".repeat(100usize.saturating_sub(entries) * 8));
    mb_base64(&Sha1::digest(s.as_bytes()))
}

/// Lookup URL (`metadata` = none / fast / default / extensive).
pub fn lookup_url(toc: &Toc, metadata: &str, fuzzy: bool) -> String {
    format!(
        "{CTDB_HOST}/lookup2.php?version=3&ctdb=1&metadata={metadata}&fuzzy={}&toc={}",
        fuzzy as u8,
        toc_string(toc)
    )
}

/// One CTDB entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtdbEntry {
    pub id: String,
    pub crc32: u32,
    pub confidence: u32,
    pub npar: u32,
    pub stride: u32,
    pub has_parity: Option<String>,
    pub syndrome: Option<String>,
    pub track_crcs: Vec<u32>,
    pub toc: Option<String>,
}

/// Track of a CTDB metadata record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtdbMetaTrack {
    pub name: String,
    pub artist: Option<String>,
}

/// One `<metadata>` record (MusicBrainz / Discogs / freedb mirror).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtdbMetadata {
    pub source: String,
    pub id: String,
    pub artist: String,
    pub album: String,
    pub year: Option<String>,
    pub disc_number: Option<u32>,
    pub disc_count: Option<u32>,
    pub barcode: Option<String>,
    pub label: Option<String>,
    pub catalog_number: Option<String>,
    pub tracks: Vec<CtdbMetaTrack>,
    /// Primary cover image URL, if any.
    pub cover_uri: Option<String>,
}

/// Parsed CTDB response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtdbResponse {
    pub entries: Vec<CtdbEntry>,
    #[serde(default)]
    pub metadata: Vec<CtdbMetadata>,
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(j) = tail.find(';').filter(|&j| j <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..j];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[j + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let pat = format!(" {name}=\"");
    let i = tag.find(&pat)? + pat.len();
    let j = tag[i..].find('"')? + i;
    Some(unescape(&tag[i..j]))
}

/// `(element name, tag text)` of every start / empty-element tag.
fn tags(xml: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        let Some(end) = after.find('>') else { break };
        let tag = &after[..end];
        rest = &after[end + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        out.push((name, tag));
    }
    out
}

/// Minimal parser for a CTDB XML response (entries + metadata records).
pub fn parse_response(xml: &str) -> CtdbResponse {
    let mut resp = CtdbResponse::default();
    let hex = |s: Option<String>| s.and_then(|v| u32::from_str_radix(v.trim(), 16).ok()).unwrap_or(0);
    let num = |s: Option<String>| s.and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    for (name, tag) in tags(xml) {
        match name {
            "entry" => resp.entries.push(CtdbEntry {
                id: attr(tag, "id").unwrap_or_default(),
                crc32: hex(attr(tag, "crc32")),
                confidence: num(attr(tag, "confidence")),
                npar: num(attr(tag, "npar")),
                stride: num(attr(tag, "stride")),
                has_parity: attr(tag, "hasparity"),
                syndrome: attr(tag, "syndrome"),
                track_crcs: attr(tag, "trackcrcs")
                    .map(|v| v.split_whitespace().filter_map(|x| u32::from_str_radix(x, 16).ok()).collect())
                    .unwrap_or_default(),
                toc: attr(tag, "toc"),
            }),
            "metadata" => resp.metadata.push(CtdbMetadata {
                source: attr(tag, "source").unwrap_or_default(),
                id: attr(tag, "id").unwrap_or_default(),
                artist: attr(tag, "artist").unwrap_or_default(),
                album: attr(tag, "album").unwrap_or_default(),
                year: attr(tag, "year").filter(|y| !y.is_empty()),
                disc_number: attr(tag, "discnumber").and_then(|v| v.parse().ok()),
                disc_count: attr(tag, "disccount").and_then(|v| v.parse().ok()),
                barcode: attr(tag, "barcode").filter(|v| !v.is_empty()),
                ..Default::default()
            }),
            "track" => {
                if let Some(m) = resp.metadata.last_mut() {
                    m.tracks.push(CtdbMetaTrack {
                        name: attr(tag, "name").unwrap_or_default(),
                        artist: attr(tag, "artist").filter(|a| !a.is_empty()),
                    });
                }
            }
            "label" => {
                if let Some(m) = resp.metadata.last_mut() {
                    if m.label.is_none() {
                        m.label = attr(tag, "name").filter(|v| !v.is_empty());
                        m.catalog_number = attr(tag, "catno").filter(|v| !v.is_empty());
                    }
                }
            }
            "coverart" => {
                if let Some(m) = resp.metadata.last_mut() {
                    let primary = attr(tag, "primary").map(|p| p == "1" || p == "true").unwrap_or(false);
                    if m.cover_uri.is_none() || primary {
                        if let Some(u) = attr(tag, "uri") {
                            m.cover_uri = Some(u);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    resp
}

/// Lookup outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtdbLookup {
    Found(CtdbResponse),
    NotInDatabase,
    Failed(String),
}

/// Look the disc up (exact TOC, with cached metadata).
pub fn lookup(toc: &Toc, get: HttpGet<'_>) -> CtdbLookup {
    match get(&lookup_url(toc, "default", false)) {
        Ok(r) if r.status == 404 => CtdbLookup::NotInDatabase,
        Ok(r) if r.status == 200 => {
            let resp = parse_response(&String::from_utf8_lossy(&r.body));
            if resp.entries.is_empty() && resp.metadata.is_empty() {
                CtdbLookup::NotInDatabase
            } else {
                CtdbLookup::Found(resp)
            }
        }
        Ok(r) => CtdbLookup::Failed(format!("HTTP {}", r.status)),
        Err(e) => CtdbLookup::Failed(e),
    }
}

/// Streaming whole-disc CRC-32 (plus optional per-track CRCs) with the CTDB
/// edge rule applied.
#[derive(Clone, Debug)]
pub struct CtdbDiscCrc {
    crc: Crc32,
    total: u64,
    pos: u64,
    lo: u64,
    hi: u64,
    /// (start, end) sample ranges per track, clipped to [lo, hi).
    tracks: Vec<(u64, u64, Crc32)>,
}

impl CtdbDiscCrc {
    /// `total_samples` = all audio samples from track 1 index 01 to the audio lead-out.
    pub fn new(total_samples: u64) -> Self {
        Self::with_tracks(total_samples, &[])
    }

    /// Also compute per-track CRCs; `track_starts` are sample offsets of the
    /// audio tracks relative to the disc start (first = 0).
    pub fn with_tracks(total_samples: u64, track_starts: &[u64]) -> Self {
        let lo = CTDB_EDGE_SAMPLES.min(total_samples);
        let hi = total_samples.saturating_sub(ctdb_tail_samples(total_samples)).max(lo);
        let tracks = track_starts
            .iter()
            .enumerate()
            .map(|(i, &a)| {
                let b = track_starts.get(i + 1).copied().unwrap_or(total_samples);
                (a.clamp(lo, hi), b.clamp(lo, hi), Crc32::new())
            })
            .collect();
        CtdbDiscCrc { crc: Crc32::new(), total: total_samples, pos: 0, lo, hi, tracks }
    }

    /// Feed consecutive whole samples.
    pub fn update(&mut self, bytes: &[u8]) {
        let n = (bytes.len() / BYTES_PER_SAMPLE) as u64;
        let slice = |a: u64, b: u64, pos: u64| -> Option<(usize, usize)> {
            let lo = a.max(pos);
            let hi = b.min(pos + n);
            (lo < hi).then(|| (((lo - pos) as usize) * BYTES_PER_SAMPLE, ((hi - pos) as usize) * BYTES_PER_SAMPLE))
        };
        if let Some((a, b)) = slice(self.lo, self.hi, self.pos) {
            self.crc.update(&bytes[a..b]);
        }
        let pos = self.pos;
        for (ta, tb, c) in self.tracks.iter_mut() {
            if let Some((a, b)) = slice(*ta, *tb, pos) {
                c.update(&bytes[a..b]);
            }
        }
        self.pos += n;
    }
    pub fn samples(&self) -> u64 {
        self.pos
    }
    pub fn complete(&self) -> bool {
        self.pos == self.total
    }
    pub fn finish(&self) -> u32 {
        self.crc.finish()
    }
    /// Per-track CRCs (empty when created with [`CtdbDiscCrc::new`]).
    pub fn track_crcs(&self) -> Vec<u32> {
        self.tracks.iter().map(|(_, _, c)| c.finish()).collect()
    }
}

/// Disc-level CTDB status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtdbStatus {
    Verified { confidence: u32, entries: usize },
    /// Entries exist but none has our CRC (repair/offset analysis via
    /// parity is out of scope).
    Differs { best_confidence: u32 },
    NotPresent,
    NotChecked(String),
}

/// Per-track CTDB status (track CRCs of the best entry).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtdbTrackStatus {
    /// Track CRC equals that of entries totalling `confidence`.
    Accurate { confidence: u32 },
    /// Entries carry track CRCs but none matches.
    Differs,
    NotPresent,
}

fn toc_matches(e: &CtdbEntry, toc: Option<&str>) -> bool {
    match (e.toc.as_deref(), toc) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Disc verdict; entries with a different TOC (fuzzy results) are ignored
/// when `toc` (our [`toc_string`]) is given.
pub fn verify_disc(resp: &CtdbResponse, disc_crc: u32, toc: Option<&str>) -> CtdbStatus {
    let entries: Vec<_> = resp.entries.iter().filter(|e| toc_matches(e, toc)).collect();
    let matched: Vec<_> = entries.iter().filter(|e| e.crc32 == disc_crc).collect();
    if !matched.is_empty() {
        CtdbStatus::Verified { confidence: matched.iter().map(|e| e.confidence).sum(), entries: matched.len() }
    } else if let Some(best) = entries.iter().map(|e| e.confidence).max() {
        CtdbStatus::Differs { best_confidence: best }
    } else {
        CtdbStatus::NotPresent
    }
}

/// Backwards-compatible disc verdict (no TOC filtering).
pub fn verify(resp: &CtdbResponse, disc_crc: u32) -> CtdbStatus {
    verify_disc(resp, disc_crc, None)
}

/// Per-track verdicts from the entries' `trackcrcs` (index = 0-based audio
/// track).
pub fn verify_tracks(resp: &CtdbResponse, track_crcs: &[u32], toc: Option<&str>) -> Vec<CtdbTrackStatus> {
    track_crcs
        .iter()
        .enumerate()
        .map(|(i, &own)| {
            let mut present = false;
            let mut conf = 0;
            for e in resp.entries.iter().filter(|e| toc_matches(e, toc)) {
                if let Some(&c) = e.track_crcs.get(i) {
                    present = true;
                    if c == own {
                        conf += e.confidence;
                    }
                }
            }
            if conf > 0 {
                CtdbTrackStatus::Accurate { confidence: conf }
            } else if present {
                CtdbTrackStatus::Differs
            } else {
                CtdbTrackStatus::NotPresent
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::crc32;
    use crate::toc::TocTrack;

    fn toc() -> Toc {
        let mut data = TocTrack::audio(3, 40_000);
        data.audio = false;
        data.session = 2;
        Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 15_000), data], 60_000).unwrap()
    }

    #[test]
    fn toc_string_and_id() {
        assert_eq!(toc_string(&toc()), "0:15000:-40000:60000");
        assert!(lookup_url(&toc(), "fast", true).ends_with("metadata=fast&fuzzy=1&toc=0:15000:-40000:60000"));
        // Self-consistency: id equals the documented construction.
        let mut s = format!("{:08X}{:08X}", 15_000, 40_000 - 11_400);
        s.push_str(&"0".repeat(98 * 8));
        assert_eq!(toc_id(&toc()), mb_base64(&Sha1::digest(s.as_bytes())));
        assert_eq!(toc_id(&toc()).len(), 28);
    }

    #[test]
    fn parse_entries() {
        let xml = r#"<?xml version="1.0"?><ctdb xmlns="http://db.cuetools.net/ns/mmd-1.0#">
<entry confidence="17" crc32="a1b2c3d4" hasparity="http://p/1" id="123" npar="16" stride="5880" syndrome="AAAA" toc="0:100:200" trackcrcs="0000000a 0000000b" />
<entry confidence="3" crc32="deadbeef" id="124" npar="8" stride="5880" toc="0:100:200" /></ctdb>"#;
        let r = parse_response(xml);
        assert_eq!(r.entries.len(), 2);
        assert_eq!(r.entries[0].crc32, 0xa1b2c3d4);
        assert_eq!(r.entries[0].track_crcs, vec![10, 11]);
        assert_eq!(r.entries[0].has_parity.as_deref(), Some("http://p/1"));
        assert_eq!(verify(&r, 0xa1b2c3d4), CtdbStatus::Verified { confidence: 17, entries: 1 });
        assert_eq!(verify(&r, 1), CtdbStatus::Differs { best_confidence: 17 });
        assert_eq!(verify_disc(&r, 0xa1b2c3d4, Some("0:1:2")), CtdbStatus::NotPresent);
        assert_eq!(
            verify_tracks(&r, &[10, 12], Some("0:100:200")),
            vec![CtdbTrackStatus::Accurate { confidence: 17 }, CtdbTrackStatus::Differs]
        );
    }

    /// Recorded response (2026-11) for the MusicBrainz documentation disc
    /// (TOC 0:15213:32164:46442:63264:80339:95312).
    #[test]
    fn parse_recorded_fixture() {
        let xml = include_str!("fixtures/ctdb_49HHV7Eb8UKF3aQiNmu1GR8vKTY.xml");
        let r = parse_response(xml);
        assert_eq!(r.entries.len(), 1);
        let e = &r.entries[0];
        assert_eq!(e.crc32, 0xb5c5fa8d);
        assert_eq!(e.confidence, 1);
        assert_eq!(e.stride, 5880);
        assert_eq!(e.npar, 8);
        assert_eq!(e.track_crcs.len(), 6);
        assert_eq!(e.track_crcs[0], 0x3298fe20);
        let starts = [0, 15213, 32164, 46442, 63264, 80339];
        let t = Toc::new(starts.iter().enumerate().map(|(i, &s)| TocTrack::audio(i as u8 + 1, s)).collect(), 95312)
            .unwrap();
        assert_eq!(e.toc.as_deref(), Some(toc_string(&t).as_str()));
        let m = &r.metadata[0];
        assert_eq!(m.source, "musicbrainz");
        assert_eq!(m.artist, "Ettella Diamant");
        assert_eq!(m.album, "Ettella Diamant");
        assert_eq!(m.year.as_deref(), Some("2004"));
        assert_eq!((m.disc_number, m.disc_count), (Some(1), Some(1)));
        assert_eq!(m.tracks.len(), 6);
        assert_eq!(m.tracks[1].name, "Nicotine");
        assert_eq!(m.label.as_deref(), Some("Deadred Records"));
        assert_eq!(m.catalog_number.as_deref(), Some("DR E006"));
        assert!(m.cover_uri.as_deref().unwrap().contains("coverartarchive.org"));
    }

    #[test]
    fn entities() {
        assert_eq!(unescape("a &amp; b &lt;c&gt; &quot;d&quot; &#233; &#x263A; & x"), "a & b <c> \"d\" é ☺ & x");
    }

    #[test]
    fn disc_crc_edges_and_tracks() {
        let total = 70 * 588u64 + 123;
        let data: Vec<u8> = (0..total * 4).map(|i| (i * 31 % 253) as u8).collect();
        let starts = [0u64, 20 * 588, 50 * 588];
        let mut c = CtdbDiscCrc::with_tracks(total, &starts);
        for ch in data.chunks(4 * 1000 + 4) {
            c.update(ch);
        }
        assert!(c.complete());
        let head = CTDB_EDGE_SAMPLES as usize * 4;
        let tail = ctdb_tail_samples(total) as usize * 4;
        assert_eq!(ctdb_tail_samples(total), 5880 + (70 * 588 + 123) % 5880);
        assert_eq!(c.finish(), crc32(&data[head..data.len() - tail]));
        let tc = c.track_crcs();
        assert_eq!(tc[0], crc32(&data[head..20 * 588 * 4]));
        assert_eq!(tc[1], crc32(&data[20 * 588 * 4..50 * 588 * 4]));
        assert_eq!(tc[2], crc32(&data[50 * 588 * 4..data.len() - tail]));
    }
}
