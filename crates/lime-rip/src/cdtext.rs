//! CD-Text pack parsing (READ TOC format 5 payload, public format).
//!
//! Each pack is 18 bytes: pack type, track number (bit 7 = extension flag),
//! sequence number, block/character-position byte, 12 payload bytes and a
//! 2-byte CRC. Text fields are NUL-terminated strings concatenated across
//! packs; a single TAB (0x09) means "same as previous track". Only block 0
//! (normally English, ISO-8859-1) is decoded.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::drive::q_crc16;

/// Text fields for the album (track 0) or one track.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdTextFields {
    pub title: Option<String>,
    pub performer: Option<String>,
    pub songwriter: Option<String>,
    pub composer: Option<String>,
    pub arranger: Option<String>,
    pub message: Option<String>,
    /// UPC/EAN for the album, ISRC for tracks.
    pub code: Option<String>,
}

/// Parsed CD-Text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdText {
    pub album: CdTextFields,
    pub tracks: BTreeMap<u8, CdTextFields>,
}

fn field(f: &mut CdTextFields, pack_type: u8) -> Option<&mut Option<String>> {
    Some(match pack_type {
        0x80 => &mut f.title,
        0x81 => &mut f.performer,
        0x82 => &mut f.songwriter,
        0x83 => &mut f.composer,
        0x84 => &mut f.arranger,
        0x85 => &mut f.message,
        0x8E => &mut f.code,
        _ => return None,
    })
}

/// Parse raw packs (without the 4-byte READ TOC header). Packs with a bad
/// CRC are skipped. Returns `None` if nothing could be decoded.
pub fn parse(packs: &[u8]) -> Option<CdText> {
    let mut out = CdText::default();
    // Accumulate per pack type the payload stream starting at its first track.
    let mut streams: BTreeMap<u8, (u8, Vec<u8>)> = BTreeMap::new();
    let mut any = false;
    for p in packs.chunks_exact(18) {
        let crc = !q_crc16(&p[..16]);
        if crc != u16::from_be_bytes([p[16], p[17]]) {
            continue;
        }
        let ty = p[0];
        let block = (p[3] >> 4) & 0x07;
        let dbcs = p[3] & 0x80 != 0;
        if block != 0 || dbcs || !(0x80..=0x8E).contains(&ty) || p[1] & 0x80 != 0 {
            continue;
        }
        let e = streams.entry(ty).or_insert_with(|| (p[1] & 0x7F, Vec::new()));
        e.1.extend_from_slice(&p[4..16]);
        any = true;
    }
    if !any {
        return None;
    }
    for (ty, (first_track, data)) in streams {
        let mut track = first_track;
        let mut prev: Option<String> = None;
        for raw in data.split(|&b| b == 0) {
            if raw.is_empty() {
                // Trailing padding or empty field.
                track = track.saturating_add(1);
                prev = None;
                continue;
            }
            let text: String = if raw == [0x09] {
                prev.clone().unwrap_or_default()
            } else {
                raw.iter().map(|&b| b as char).collect()
            };
            let fields = if track == 0 { &mut out.album } else { out.tracks.entry(track).or_default() };
            if let Some(slot) = field(fields, ty) {
                *slot = Some(text.trim().to_string());
            }
            prev = Some(text);
            track = track.saturating_add(1);
        }
    }
    Some(out)
}

/// Build CD-Text packs (used by tests and the simulator).
pub fn build(entries: &[(u8, Vec<&str>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seq = 0u8;
    for (ty, texts) in entries {
        let mut stream = Vec::new();
        for t in texts {
            stream.extend_from_slice(t.as_bytes());
            stream.push(0);
        }
        while stream.len() % 12 != 0 {
            stream.push(0);
        }
        for (i, chunk) in stream.chunks(12).enumerate() {
            let mut p = [0u8; 18];
            p[0] = *ty;
            // Track number of the first character in this pack.
            let consumed = &stream[..i * 12];
            p[1] = consumed.iter().filter(|&&b| b == 0).count() as u8;
            p[2] = seq;
            seq = seq.wrapping_add(1);
            p[3] = 0;
            p[4..16].copy_from_slice(chunk);
            let crc = !q_crc16(&p[..16]);
            p[16..18].copy_from_slice(&crc.to_be_bytes());
            out.extend_from_slice(&p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let packs = build(&[
            (0x80, vec!["Album Title", "First Song", "Second Song That Is Long"]),
            (0x81, vec!["The Artist", "The Artist", "\t"]),
        ]);
        let t = parse(&packs).unwrap();
        assert_eq!(t.album.title.as_deref(), Some("Album Title"));
        assert_eq!(t.album.performer.as_deref(), Some("The Artist"));
        assert_eq!(t.tracks[&1].title.as_deref(), Some("First Song"));
        assert_eq!(t.tracks[&2].title.as_deref(), Some("Second Song That Is Long"));
        assert_eq!(t.tracks[&2].performer.as_deref(), Some("The Artist"));
    }

    #[test]
    fn bad_crc_ignored() {
        let mut packs = build(&[(0x80, vec!["X", "Y"])]);
        packs[17] ^= 1;
        assert!(parse(&packs).is_none());
    }
}
