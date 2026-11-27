//! AccurateRip disc ids, URL, response parsing, track verification and
//! offset finding (spec 03 §2, §4).

use serde::{Deserialize, Serialize};

use super::{freedb_id, HttpGet};
use crate::checksum::{accuraterip_sector_crc, TrackChecksums, AR_OFFSET_SECTOR};
use crate::drive::{CdDrive, DriveInfo};
use crate::engine::CancelToken;
use crate::toc::{Toc, BYTES_PER_SAMPLE, SAMPLES_PER_SECTOR};
use crate::RipError;

/// Base URL of the AccurateRip database.
pub const AR_BASE_URL: &str = "https://www.accuraterip.com/accuraterip/";
/// Drive offsets table URL.
pub const AR_DRIVE_OFFSETS_URL: &str = "https://www.accuraterip.com/accuraterip/DriveOffsets.bin";

/// AccurateRip disc identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArDiscId {
    pub track_count: u8,
    pub id1: u32,
    pub id2: u32,
    pub id3: u32,
}

impl ArDiscId {
    /// Data tracks (first or last) are skipped and do not advance the per-track
    /// weight `k` (the 1-based index among audio tracks). The lead-out term
    /// always uses the disc's real lead-out (`toc.leadout`, end of the last
    /// session), **not** the audio lead-out of an Enhanced CD.
    pub fn from_toc(toc: &Toc) -> ArDiscId {
        let leadout = toc.leadout as u32;
        let mut id1 = 0u32;
        let mut id2 = 0u32;
        let mut n = 0u32;
        for (k, t) in toc.audio_tracks().enumerate() {
            let o = t.start.max(0) as u32;
            id1 = id1.wrapping_add(o);
            id2 = id2.wrapping_add(o.max(1).wrapping_mul(k as u32 + 1));
            n += 1;
        }
        id1 = id1.wrapping_add(leadout);
        id2 = id2.wrapping_add(leadout.wrapping_mul(n + 1));
        ArDiscId { track_count: n as u8, id1, id2, id3: freedb_id(toc) }
    }

    /// Relative path, e.g. `a/b/c/dBAR-012-...bin`.
    pub fn path(&self) -> String {
        format!(
            "{:x}/{:x}/{:x}/dBAR-{:03}-{:08x}-{:08x}-{:08x}.bin",
            self.id1 & 0xF,
            (self.id1 >> 4) & 0xF,
            (self.id1 >> 8) & 0xF,
            self.track_count,
            self.id1,
            self.id2,
            self.id3
        )
    }

    pub fn url(&self) -> String {
        format!("{AR_BASE_URL}{}", self.path())
    }

    /// Short form used in logs: `NNN-id1-id2-id3`.
    pub fn display(&self) -> String {
        format!("{:03}-{:08x}-{:08x}-{:08x}", self.track_count, self.id1, self.id2, self.id3)
    }
}

/// One database track entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArTrackEntry {
    pub confidence: u8,
    pub crc: u32,
    pub offset_crc: u32,
}

/// One response chunk (pressing/offset group).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArChunk {
    pub id1: u32,
    pub id2: u32,
    pub id3: u32,
    pub tracks: Vec<ArTrackEntry>,
}

/// Parse a `dBAR-*.bin` body.
pub fn parse_response(body: &[u8]) -> Result<Vec<ArChunk>, RipError> {
    let mut chunks = Vec::new();
    let mut p = 0usize;
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    while p < body.len() {
        if p + 13 > body.len() {
            return Err(RipError::Parse("truncated AccurateRip chunk header".into()));
        }
        let n = body[p] as usize;
        let need = 13 + n * 9;
        if p + need > body.len() {
            return Err(RipError::Parse("truncated AccurateRip chunk".into()));
        }
        let tracks = (0..n)
            .map(|k| {
                let q = p + 13 + k * 9;
                ArTrackEntry { confidence: body[q], crc: u32_at(body, q + 1), offset_crc: u32_at(body, q + 5) }
            })
            .collect();
        chunks.push(ArChunk { id1: u32_at(body, p + 1), id2: u32_at(body, p + 5), id3: u32_at(body, p + 9), tracks });
        p += need;
    }
    Ok(chunks)
}

/// Serialize chunks (inverse of [`parse_response`]; used by tests/simulators).
pub fn encode_response(chunks: &[ArChunk]) -> Vec<u8> {
    let mut out = Vec::new();
    for c in chunks {
        out.push(c.tracks.len() as u8);
        out.extend_from_slice(&c.id1.to_le_bytes());
        out.extend_from_slice(&c.id2.to_le_bytes());
        out.extend_from_slice(&c.id3.to_le_bytes());
        for t in &c.tracks {
            out.push(t.confidence);
            out.extend_from_slice(&t.crc.to_le_bytes());
            out.extend_from_slice(&t.offset_crc.to_le_bytes());
        }
    }
    out
}

/// Outcome of a lookup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArLookup {
    Found(Vec<ArChunk>),
    NotInDatabase,
    /// Network / parse failure: "not checked".
    Failed(String),
}

/// Fetch the AccurateRip entry for a disc.
pub fn lookup(id: &ArDiscId, get: HttpGet<'_>) -> ArLookup {
    match get(&id.url()) {
        Ok(r) if r.status == 404 => ArLookup::NotInDatabase,
        Ok(r) if r.status == 200 => match parse_response(&r.body) {
            Ok(c) if c.is_empty() => ArLookup::NotInDatabase,
            Ok(c) => ArLookup::Found(c),
            Err(e) => ArLookup::Failed(e.to_string()),
        },
        Ok(r) => ArLookup::Failed(format!("HTTP {}", r.status)),
        Err(e) => ArLookup::Failed(e),
    }
}

/// Per-track verification status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArStatus {
    Accurate,
    NotAccurate,
    NotPresent,
    NotFullyRipped,
}

/// Per-track verification result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArTrackResult {
    pub status: ArStatus,
    /// Summed confidence of matching entries (v1 + v2).
    pub confidence: u32,
    pub matched_v1: bool,
    pub matched_v2: bool,
    /// Summed confidence of entries matching the v1 CRC.
    #[serde(default)]
    pub v1_confidence: u32,
    /// Summed confidence of entries matching the v2 CRC.
    #[serde(default)]
    pub v2_confidence: u32,
    /// Sum of all DB confidences for this track (all pressings).
    #[serde(default)]
    pub total_db_confidence: u32,
    /// Highest confidence of any DB entry for this track (for "not accurate").
    pub best_db_confidence: u32,
    /// The DB CRC with the highest confidence (for the log).
    pub best_db_crc: Option<u32>,
    pub own_v1: u32,
    pub own_v2: u32,
}

/// Compare a track's checksums with the DB (`track_index` is 0-based among
/// audio tracks).
pub fn verify_track(chunks: &[ArChunk], track_index: usize, sums: &TrackChecksums) -> ArTrackResult {
    let mut r = ArTrackResult {
        status: ArStatus::NotPresent,
        confidence: 0,
        matched_v1: false,
        matched_v2: false,
        v1_confidence: 0,
        v2_confidence: 0,
        total_db_confidence: 0,
        best_db_confidence: 0,
        best_db_crc: None,
        own_v1: sums.accuraterip_v1,
        own_v2: sums.accuraterip_v2,
    };
    if !sums.complete() {
        r.status = ArStatus::NotFullyRipped;
        return r;
    }
    let mut present = false;
    for c in chunks {
        let Some(e) = c.tracks.get(track_index) else { continue };
        if e.confidence == 0 && e.crc == 0 {
            continue;
        }
        present = true;
        r.total_db_confidence += e.confidence as u32;
        if e.confidence as u32 > r.best_db_confidence {
            r.best_db_confidence = e.confidence as u32;
            r.best_db_crc = Some(e.crc);
        }
        if e.crc == sums.accuraterip_v1 {
            r.matched_v1 = true;
            r.v1_confidence += e.confidence as u32;
            r.confidence += e.confidence as u32;
        } else if e.crc == sums.accuraterip_v2 {
            r.matched_v2 = true;
            r.v2_confidence += e.confidence as u32;
            r.confidence += e.confidence as u32;
        }
    }
    r.status = if r.matched_v1 || r.matched_v2 {
        ArStatus::Accurate
    } else if present {
        ArStatus::NotAccurate
    } else {
        ArStatus::NotPresent
    };
    r
}

/// Disc-level summary of a lookup result (for logs / UI).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArDiscSummary {
    /// Number of response chunks (pressings / submission groups).
    pub pressings: usize,
    /// Highest per-track confidence across the disc.
    pub max_confidence: u32,
}

pub fn disc_summary(chunks: &[ArChunk]) -> ArDiscSummary {
    ArDiscSummary {
        pressings: chunks.len(),
        max_confidence: chunks.iter().flat_map(|c| c.tracks.iter().map(|t| t.confidence as u32)).max().unwrap_or(0),
    }
}

/// Entry of `DriveOffsets.bin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveOffsetEntry {
    /// "VENDOR - PRODUCT" as stored (vendor padded to 8 characters).
    pub name: String,
    /// Read offset correction in samples (the sign convention of the AccurateRip drive offset list).
    pub offset: i16,
    /// Number of agreeing submissions (the table saturates at 255).
    pub submissions: u32,
}

/// Record size of `DriveOffsets.bin`, verified against the live file
/// (339 204 bytes = 4 916 records) — spec 03 §2.7.
pub const DRIVE_OFFSET_RECORD: usize = 69;
const DRIVE_NAME_LEN: usize = 33;

/// Parse `DriveOffsets.bin`: 69-byte records = i16 LE offset, 33-byte
/// NUL-padded ASCII name, u32 LE submission count, 30 reserved bytes.
pub fn parse_drive_offsets(body: &[u8]) -> Vec<DriveOffsetEntry> {
    let (records, _) = body.as_chunks::<DRIVE_OFFSET_RECORD>();
    records
        .iter()
        .filter_map(|r| {
            let offset = i16::from_le_bytes([r[0], r[1]]);
            let name_raw = &r[2..2 + DRIVE_NAME_LEN];
            let end = name_raw.iter().position(|&b| b == 0).unwrap_or(name_raw.len());
            let name = String::from_utf8_lossy(&name_raw[..end]).trim().to_string();
            let o = 2 + DRIVE_NAME_LEN;
            let submissions = u32::from_le_bytes([r[o], r[o + 1], r[o + 2], r[o + 3]]);
            (!name.is_empty()).then_some(DriveOffsetEntry { name, offset, submissions })
        })
        .collect()
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase()
}

/// Look a drive up by its INQUIRY identity ("VENDOR - PRODUCT"); with
/// several exact entries the one with most submissions wins.
pub fn find_drive_offset_entry<'a>(entries: &'a [DriveOffsetEntry], drive: &DriveInfo) -> Option<&'a DriveOffsetEntry> {
    let want = normalize(&drive.display_name());
    entries.iter().filter(|e| normalize(&e.name) == want).max_by_key(|e| e.submissions)
}

/// Offset only (see [`find_drive_offset_entry`]).
pub fn find_drive_offset(entries: &[DriveOffsetEntry], drive: &DriveInfo) -> Option<i16> {
    find_drive_offset_entry(entries, drive).map(|e| e.offset)
}

/// Result of looking the drive up in the online offset table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriveOffsetLookup {
    Found(DriveOffsetEntry),
    NotInTable,
    Failed(String),
}

impl DriveOffsetLookup {
    pub fn offset(&self) -> Option<i32> {
        match self {
            DriveOffsetLookup::Found(e) => Some(e.offset as i32),
            _ => None,
        }
    }
}

/// Download `DriveOffsets.bin` and look `drive` up. Only the public table
/// is fetched; nothing about the drive is sent.
pub fn lookup_drive_offset(drive: &DriveInfo, get: HttpGet<'_>) -> DriveOffsetLookup {
    match get(AR_DRIVE_OFFSETS_URL) {
        Ok(r) if r.status == 200 => {
            let entries = parse_drive_offsets(&r.body);
            if entries.is_empty() {
                return DriveOffsetLookup::Failed("empty or invalid drive offset table".into());
            }
            match find_drive_offset_entry(&entries, drive) {
                Some(e) => DriveOffsetLookup::Found(e.clone()),
                None => DriveOffsetLookup::NotInTable,
            }
        }
        Ok(r) => DriveOffsetLookup::Failed(format!("HTTP {}", r.status)),
        Err(e) => DriveOffsetLookup::Failed(e),
    }
}

/// Largest |offset| searched by [`detect_read_offset`] (5 sectors − 1
/// sample, the AccurateRip edge window).
pub const MAX_DETECT_OFFSET: i32 = 5 * SAMPLES_PER_SECTOR as i32 - 1;

/// Find the read offset from uncorrected data. `raw` holds samples read with
/// offset 0, starting at sample `raw_start` relative to the track start;
/// it must cover sector 450 ± `max_offset`. Returns the offset `o` such that
/// the sector-450 CRC of `raw` shifted by `o` equals `db_offset_crc`.
pub fn find_read_offset(raw: &[u8], raw_start: i64, db_offset_crc: u32, max_offset: i32) -> Option<i32> {
    offsets_matching(raw, raw_start, &[db_offset_crc], max_offset).into_iter().next().map(|(o, _)| o)
}

/// All offsets in ±`max_offset` (smallest |o| first) whose shifted
/// sector-450 CRC is one of `crcs`, with the matching CRC.
fn offsets_matching(raw: &[u8], raw_start: i64, crcs: &[u32], max_offset: i32) -> Vec<(i32, u32)> {
    let spsec = SAMPLES_PER_SECTOR as i64;
    let sector = (AR_OFFSET_SECTOR as i64) * spsec;
    let total = (raw.len() / BYTES_PER_SAMPLE) as i64;
    let mut cands: Vec<i32> = (-max_offset..=max_offset).collect();
    cands.sort_by_key(|o| (o.abs(), *o));
    cands
        .into_iter()
        .filter_map(|o| {
            let a = sector + o as i64 - raw_start;
            let b = a + spsec;
            if a < 0 || b > total {
                return None;
            }
            let c = accuraterip_sector_crc(&raw[a as usize * 4..b as usize * 4]);
            crcs.contains(&c).then_some((o, c))
        })
        .collect()
}

/// One offset that matched the database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetCandidate {
    pub offset: i32,
    /// Tracks whose offset-finding CRC matched at this offset.
    pub tracks_matched: u32,
    /// Summed confidence of the matching DB entries.
    pub confidence: u32,
}

/// Result of [`detect_read_offset`] on one key disc.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetDetection {
    /// Tracks that were read and had DB offset CRCs to compare.
    pub tracks_checked: u32,
    /// Best first (most tracks, then confidence, then smallest |offset|).
    pub candidates: Vec<OffsetCandidate>,
}

impl OffsetDetection {
    /// The offset this disc supports: the top candidate, if it matched at
    /// least two tracks (or every track when fewer were checked) and is not
    /// tied with the runner-up.
    pub fn best(&self) -> Option<i32> {
        let top = self.candidates.first()?;
        if top.tracks_matched < self.tracks_checked.clamp(1, 2) {
            return None;
        }
        if let Some(second) = self.candidates.get(1) {
            if second.tracks_matched == top.tracks_matched && second.confidence == top.confidence {
                return None;
            }
        }
        Some(top.offset)
    }
}

/// Combine detections from several key discs: the offset found on most
/// discs and how many discs agree (AccurateRip wants 3 before trusting it).
pub fn combine_detections(discs: &[OffsetDetection]) -> Option<(i32, usize)> {
    let mut counts: Vec<(i32, usize)> = Vec::new();
    for o in discs.iter().filter_map(|d| d.best()) {
        match counts.iter_mut().find(|(x, _)| *x == o) {
            Some((_, n)) => *n += 1,
            None => counts.push((o, 1)),
        }
    }
    counts.into_iter().max_by_key(|&(o, n)| (n, -(o.abs())))
}

/// Margin (sectors) read on each side of sector 450 for offset detection.
const DETECT_MARGIN_SECTORS: i32 = 6;

/// "Detect read offset" with a key disc (spec 03 §4): read a few sectors
/// around sector 450 of up to `max_tracks` audio tracks **without** offset
/// correction (read-only, nothing written), then search
/// ±[`MAX_DETECT_OFFSET`] samples for shifts whose sector CRC matches a
/// database offset-finding CRC. Each window is read twice and must match.
pub fn detect_read_offset<D: CdDrive + ?Sized>(
    drive: &mut D,
    toc: &Toc,
    chunks: &[ArChunk],
    max_tracks: usize,
    cancel: &CancelToken,
) -> Result<OffsetDetection, RipError> {
    let spsec = SAMPLES_PER_SECTOR as i64;
    let mut det = OffsetDetection::default();
    let mut tally: Vec<OffsetCandidate> = Vec::new();
    let audio: Vec<_> = toc.audio_tracks().cloned().collect();
    for (k, t) in audio.iter().enumerate() {
        if det.tracks_checked as usize >= max_tracks {
            break;
        }
        if cancel.is_cancelled() {
            return Err(RipError::Cancelled);
        }
        let len = toc.track_length(t.number).unwrap_or(0);
        if len < AR_OFFSET_SECTOR as i32 + 2 + DETECT_MARGIN_SECTORS {
            continue;
        }
        let db: Vec<(u32, u32)> = chunks
            .iter()
            .filter_map(|c| c.tracks.get(k))
            .filter(|e| e.offset_crc != 0)
            .map(|e| (e.offset_crc, e.confidence as u32))
            .collect();
        if db.is_empty() {
            continue;
        }
        let first = t.start + AR_OFFSET_SECTOR as i32 - DETECT_MARGIN_SECTORS;
        let count = (2 * DETECT_MARGIN_SECTORS + 1) as u32;
        let mut raw = None;
        for _ in 0..4 {
            let a = drive.read_audio(first, count, false)?.data;
            let b = drive.read_audio(first, count, false)?.data;
            if a == b {
                raw = Some(a);
                break;
            }
        }
        let Some(raw) = raw else { continue };
        det.tracks_checked += 1;
        let raw_start = (AR_OFFSET_SECTOR as i64 - DETECT_MARGIN_SECTORS as i64) * spsec;
        let crcs: Vec<u32> = db.iter().map(|d| d.0).collect();
        for (o, c) in offsets_matching(&raw, raw_start, &crcs, MAX_DETECT_OFFSET) {
            let conf: u32 = db.iter().filter(|d| d.0 == c).map(|d| d.1).sum();
            match tally.iter_mut().find(|x| x.offset == o) {
                Some(x) => {
                    x.tracks_matched += 1;
                    x.confidence += conf;
                }
                None => tally.push(OffsetCandidate { offset: o, tracks_matched: 1, confidence: conf }),
            }
        }
    }
    tally.sort_by_key(|c| (std::cmp::Reverse(c.tracks_matched), std::cmp::Reverse(c.confidence), c.offset.abs()));
    det.candidates = tally;
    Ok(det)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::TrackChecksummer;
    use crate::toc::TocTrack;

    fn toc() -> Toc {
        let starts = [0, 15213, 32164, 46442, 63264, 80339];
        Toc::new(starts.iter().enumerate().map(|(i, &s)| TocTrack::audio(i as u8 + 1, s)).collect(), 95312).unwrap()
    }

    #[test]
    fn disc_id_and_url() {
        let id = ArDiscId::from_toc(&toc());
        let sum: u32 = 15213 + 32164 + 46442 + 63264 + 80339 + 95312;
        assert_eq!(id.id1, sum);
        let id2: u32 = 1 + 15213 * 2 + 32164 * 3 + 46442 * 4 + 63264 * 5 + 80339 * 6 + 95312 * 7;
        assert_eq!(id.id2, id2);
        assert_eq!(id.track_count, 6);
        let hex1 = format!("{:08x}", id.id1);
        let c: Vec<char> = hex1.chars().rev().collect();
        assert_eq!(
            id.url(),
            format!(
                "https://www.accuraterip.com/accuraterip/{}/{}/{}/dBAR-006-{:08x}-{:08x}-{:08x}.bin",
                c[0], c[1], c[2], id.id1, id.id2, id.id3
            )
        );
    }

    /// Build a TOC from LBAs; `data` marks tracks as data in session 2 (last)
    /// or session 1 (first).
    fn mixed_toc(starts: &[i32], data: &[usize], leadout: i32) -> Toc {
        let tracks = starts
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let n = i as u8 + 1;
                if data.contains(&i) {
                    let session = if i == starts.len() - 1 && i > 0 { 2 } else { 1 };
                    TocTrack::from_control(n, s, 0x04, session)
                } else {
                    TocTrack::audio(n, s)
                }
            })
            .collect();
        Toc::new(tracks, leadout).unwrap()
    }

    /// A commercially released enhanced CD (13 audio tracks + data). Confirmed in the
    /// live database (HTTP 200); the old audio-lead-out rule produced
    /// `013-0010c73e-00ac3298-9c11350e`, which 404s.
    #[test]
    fn enhanced_cd_live_example() {
        let starts = [
            0, 1008, 15103, 31148, 44277, 56593, 71906, 84064, 98877, 113587, 126750, 140165, 151020, 176484,
        ];
        let toc = mixed_toc(&starts, &[13], 330444);
        assert_eq!(toc.audio_leadout(), 176484 - 11400, "extents still end before the session gap");
        let id = ArDiscId::from_toc(&toc);
        assert_eq!(id.display(), "013-00134d2e-00cf85b8-9c11350e");
        assert_eq!(id.url(), format!("{AR_BASE_URL}e/2/d/dBAR-013-00134d2e-00cf85b8-9c11350e.bin"));
    }

    /// Published example from the `cdtoc` crate's test-suite (CDTOC
    /// `D+96+…+2F974+35D56+514C8`: 13 audio tracks, data track at 0x35D56,
    /// lead-out 0x514C8, all with the 150-frame lead-in). Also live in AR.
    #[test]
    fn enhanced_cd_published_example() {
        let abs = [
            0x96, 0x3B5D, 0x78E3, 0xB441, 0xEC83, 0x134F4, 0x17225, 0x1A801, 0x1EA5C, 0x23B5B, 0x27CEF, 0x2B58B,
            0x2F974, 0x35D56,
        ];
        let starts: Vec<i32> = abs.iter().map(|a| a - 150).collect();
        let toc = mixed_toc(&starts, &[13], 0x514C8 - 150);
        assert_eq!(ArDiscId::from_toc(&toc).display(), "013-001802ed-00f8ee31-b611560e");
    }

    /// Data track first (mixed mode): the data track is skipped, the first
    /// audio track gets weight 1, the lead-out weight is audio count + 1.
    #[test]
    fn mixed_mode_data_first() {
        let toc = mixed_toc(&[0, 20000, 35000, 50000], &[0], 70000);
        let id = ArDiscId::from_toc(&toc);
        assert_eq!(id.track_count, 3);
        assert_eq!(id.id1, 20000 + 35000 + 50000 + 70000);
        assert_eq!(id.id2, 20000 + 35000 * 2 + 50000 * 3 + 70000 * 4);
        assert_eq!(id.id3, freedb_id(&toc));
        assert_eq!(id.id3 & 0xFF, 4, "freedb id counts the data track");
    }

    #[test]
    fn parse_and_verify() {
        let sums = {
            let mut c = TrackChecksummer::new(1000, false, false);
            c.update(&(0..4000u32).map(|i| i as u8).collect::<Vec<_>>());
            c.finish()
        };
        let chunks = vec![
            ArChunk {
                id1: 1,
                id2: 2,
                id3: 3,
                tracks: vec![ArTrackEntry { confidence: 12, crc: sums.accuraterip_v1, offset_crc: 0 }],
            },
            ArChunk {
                id1: 1,
                id2: 2,
                id3: 3,
                tracks: vec![ArTrackEntry { confidence: 5, crc: sums.accuraterip_v2, offset_crc: 0 }],
            },
            ArChunk { id1: 1, id2: 2, id3: 3, tracks: vec![ArTrackEntry { confidence: 30, crc: 0xDEAD, offset_crc: 0 }] },
        ];
        let body = encode_response(&chunks);
        assert_eq!(body.len(), 3 * (13 + 9));
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed, chunks);
        let r = verify_track(&parsed, 0, &sums);
        assert_eq!(r.status, ArStatus::Accurate);
        assert_eq!(r.confidence, 17);
        assert!(r.matched_v1 && r.matched_v2);
        assert_eq!(r.best_db_confidence, 30);
        assert_eq!(verify_track(&parsed, 1, &sums).status, ArStatus::NotPresent);
        assert_eq!(verify_track(&parsed[2..], 0, &sums).status, ArStatus::NotAccurate);
        assert!(parse_response(&body[..20]).is_err());
    }

    #[test]
    fn lookup_with_injected_http() {
        let id = ArDiscId::from_toc(&toc());
        let url = id.url();
        let get = |u: &str| -> Result<super::super::HttpResponse, String> {
            assert_eq!(u, url);
            Ok(super::super::HttpResponse { status: 404, body: vec![] })
        };
        assert_eq!(lookup(&id, &get), ArLookup::NotInDatabase);
        let fail = |_: &str| -> Result<super::super::HttpResponse, String> { Err("offline".into()) };
        assert!(matches!(lookup(&id, &fail), ArLookup::Failed(_)));
    }

    #[test]
    fn drive_offsets_table() {
        // Excerpt of the live DriveOffsets.bin (9 records, recorded 2026-11).
        let body = include_bytes!("fixtures/DriveOffsets_excerpt.bin");
        assert_eq!(body.len() % DRIVE_OFFSET_RECORD, 0);
        let e = parse_drive_offsets(body);
        assert_eq!(e.len(), 9);
        let bp = e.iter().find(|x| x.name.contains("BP60NB10")).unwrap();
        assert_eq!(bp.name, "HL-DT-ST - BD-RE BP60NB10");
        assert_eq!((bp.offset, bp.submissions), (6, 255));
        let info = DriveInfo { vendor: "HL-DT-ST".into(), product: "BD-RE  BP60NB10 ".into(), ..Default::default() };
        assert_eq!(find_drive_offset(&e, &info), Some(6));
        let px = DriveInfo { vendor: "PLEXTOR ".into(), product: "DVDR   PX-716A  ".into(), ..Default::default() };
        assert_eq!(find_drive_offset(&e, &px), Some(30));
        let gh = DriveInfo { vendor: "HL-DT-ST".into(), product: "DVDRAM GH24NS95".into(), ..Default::default() };
        assert_eq!(find_drive_offset(&e, &gh), Some(6));
        let unknown = DriveInfo { vendor: "NOBODY".into(), product: "X".into(), ..Default::default() };
        assert_eq!(find_drive_offset(&e, &unknown), None);

        let body = body.to_vec();
        let get = move |u: &str| -> Result<super::super::HttpResponse, String> {
            assert_eq!(u, AR_DRIVE_OFFSETS_URL);
            Ok(super::super::HttpResponse { status: 200, body: body.clone() })
        };
        assert_eq!(lookup_drive_offset(&info, &get).offset(), Some(6));
        assert_eq!(lookup_drive_offset(&unknown, &get), DriveOffsetLookup::NotInTable);
    }

    #[test]
    fn detect_offset_with_key_disc() {
        use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
        let toc = Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 600), TocTrack::audio(3, 1300)], 2000).unwrap();
        let disc = SimDisc::generated(toc.clone(), 11);
        let crc450 = |n: u8| {
            let s = (toc.track(n).unwrap().start as i64 + 450) * 588;
            accuraterip_sector_crc(&disc.true_samples(s, s + 588))
        };
        let entry = |n: u8, conf: u8| ArTrackEntry { confidence: conf, crc: 1, offset_crc: crc450(n) };
        let chunks = vec![
            ArChunk { id1: 0, id2: 0, id3: 0, tracks: vec![entry(1, 9), entry(2, 9), entry(3, 9)] },
            // A different pressing with junk offset CRCs.
            ArChunk {
                id1: 0,
                id2: 0,
                id3: 0,
                tracks: vec![ArTrackEntry { confidence: 2, crc: 5, offset_crc: 0x1234_5678 }; 3],
            },
        ];
        for offset in [6, -472, 667, 1858] {
            let mut drive = SimulatedDrive::new(disc.clone(), SimConfig { read_offset: offset, ..Default::default() });
            let det = detect_read_offset(&mut drive, &toc, &chunks, 8, &CancelToken::new()).unwrap();
            assert_eq!(det.tracks_checked, 3);
            assert_eq!(det.best(), Some(offset), "{det:?}");
            assert_eq!(det.candidates[0].tracks_matched, 3);
            assert_eq!(det.candidates[0].confidence, 27);
        }
        // Not a key disc: nothing matches.
        let other = vec![ArChunk { id1: 0, id2: 0, id3: 0, tracks: vec![ArTrackEntry { confidence: 1, crc: 1, offset_crc: 7 }; 3] }];
        let mut drive = SimulatedDrive::new(disc.clone(), SimConfig { read_offset: 6, ..Default::default() });
        let det = detect_read_offset(&mut drive, &toc, &other, 8, &CancelToken::new()).unwrap();
        assert_eq!(det.best(), None);
        let three = [6, 6, 30].map(|o| OffsetDetection {
            tracks_checked: 2,
            candidates: vec![OffsetCandidate { offset: o, tracks_matched: 2, confidence: 4 }],
        });
        assert_eq!(combine_detections(&three), Some((6, 2)));
    }

    #[test]
    fn verify_track_confidence_split() {
        let sums = {
            let mut c = TrackChecksummer::new(1000, false, false);
            c.update(&(0..4000u32).map(|i| (i * 7) as u8).collect::<Vec<_>>());
            c.finish()
        };
        let e = |conf: u8, crc: u32| ArChunk { id1: 0, id2: 0, id3: 0, tracks: vec![ArTrackEntry { confidence: conf, crc, offset_crc: 0 }] };
        let chunks = [e(10, sums.accuraterip_v1), e(4, sums.accuraterip_v2), e(3, 99)];
        let r = verify_track(&chunks, 0, &sums);
        assert_eq!((r.v1_confidence, r.v2_confidence, r.confidence, r.total_db_confidence), (10, 4, 14, 17));
        assert_eq!(disc_summary(&chunks), ArDiscSummary { pressings: 3, max_confidence: 10 });
    }
    #[test]
    fn offset_finding() {
        use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
        use crate::CdDrive;
        let toc = Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 600)], 1200).unwrap();
        let disc = SimDisc::generated(toc, 4);
        let track_start = 600i64 * 588;
        let s450 = track_start + 450 * 588;
        let db_crc = accuraterip_sector_crc(&disc.true_samples(s450, s450 + 588));
        let mut drive = SimulatedDrive::new(disc, SimConfig { read_offset: 667, ..Default::default() });
        // Raw read (no correction) of sectors 600+440 .. 600+460.
        let raw = drive.read_audio(1040, 20, false).unwrap().data;
        let found = find_read_offset(&raw, 440 * 588, db_crc, 3000);
        assert_eq!(found, Some(667));
    }
}
