//! Device-written files merged back on connect (spec 04 §10):
//! `Play Counts` and `OTGPlaylistInfo` (On-The-Go playlists).

use crate::bytes::*;
use crate::devicedb::DeviceDb;
use std::path::Path;

/// One `Play Counts` entry (in device database track order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayCountEntry {
    pub plays: u32,
    pub last_played: u32,
    pub bookmark_ms: u32,
    /// `None` = unchanged (short entries).
    pub rating: Option<u8>,
    pub skips: u32,
    pub last_skipped: u32,
}

/// Parse `Play Counts`. Returns `None` if the file is invalid or does not
/// belong to a DB with `expected_tracks` tracks (it is then ignored).
pub fn parse_play_counts(b: &[u8], expected_tracks: usize) -> Option<Vec<PlayCountEntry>> {
    let m = magic_at(b, 0);
    if &m != b"mhdp" {
        return None; // big-endian `pdhm` not supported
    }
    let hlen = u32_at(b, 4) as usize;
    let elen = u32_at(b, 8) as usize;
    let n = u32_at(b, 0x0C) as usize;
    if elen < 0x0C || hlen.checked_add(elen.checked_mul(n)?)? != b.len() || n != expected_tracks {
        return None;
    }
    Some(
        (0..n)
            .map(|i| {
                let e = &b[hlen + i * elen..hlen + (i + 1) * elen];
                PlayCountEntry {
                    plays: u32_at(e, 0),
                    last_played: u32_at(e, 4),
                    bookmark_ms: u32_at(e, 8),
                    rating: (elen > 0x0C).then(|| u8_at(e, 0x0C)),
                    skips: if elen >= 0x18 { u32_at(e, 0x14) } else { 0 },
                    last_skipped: if elen >= 0x1C { u32_at(e, 0x18) } else { 0 },
                }
            })
            .collect(),
    )
}

/// Build a `Play Counts` file (used by tests / simulators).
pub fn build_play_counts(entries: &[PlayCountEntry]) -> Vec<u8> {
    let (hlen, elen) = (0x60usize, 0x1Cusize);
    let mut b = vec![0u8; hlen];
    put_bytes(&mut b, 0, b"mhdp");
    put_u32(&mut b, 4, hlen as u32);
    put_u32(&mut b, 8, elen as u32);
    put_u32(&mut b, 0x0C, entries.len() as u32);
    for e in entries {
        let o = b.len();
        b.resize(o + elen, 0);
        put_u32(&mut b, o, e.plays);
        put_u32(&mut b, o + 4, e.last_played);
        put_u32(&mut b, o + 8, e.bookmark_ms);
        put_u8(&mut b, o + 0x0C, e.rating.unwrap_or(0));
        put_u32(&mut b, o + 0x14, e.skips);
        put_u32(&mut b, o + 0x18, e.last_skipped);
    }
    b
}

/// What changed for one track — hand these to the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayCountDelta {
    pub track_id: u32,
    /// Persistent id (= library key when Lime wrote the DB).
    pub dbid: u64,
    pub plays_added: u32,
    pub skips_added: u32,
    /// Unix seconds, if newer than the DB value and not in the future.
    pub last_played_unix: Option<i64>,
    pub last_skipped_unix: Option<i64>,
    pub rating: Option<u8>,
    pub bookmark_ms: u32,
}

/// Merge `Play Counts` into the DB in memory (counts added, newer dates
/// replace, rating replaces when present, dates later than now + 1 day are
/// distrusted). Returns the per-track deltas for the library.
pub fn merge_play_counts(db: &mut DeviceDb, entries: &[PlayCountEntry], now_unix: i64) -> Vec<PlayCountDelta> {
    let tz = db.tz_offset();
    let limit = unix_to_mac(now_unix + 86_400, tz);
    let mut out = Vec::new();
    for (t, e) in db.tracks.iter_mut().zip(entries) {
        let mut d = PlayCountDelta {
            track_id: t.id,
            dbid: t.dbid,
            plays_added: e.plays,
            skips_added: e.skips,
            last_played_unix: None,
            last_skipped_unix: None,
            rating: None,
            bookmark_ms: e.bookmark_ms,
        };
        t.play_count += e.plays;
        t.skip_count += e.skips;
        if e.last_played > t.last_played && e.last_played <= limit {
            t.last_played = e.last_played;
            d.last_played_unix = Some(mac_to_unix(e.last_played, tz));
        }
        if e.last_skipped > t.last_skipped && e.last_skipped <= limit {
            t.last_skipped = e.last_skipped;
            d.last_skipped_unix = Some(mac_to_unix(e.last_skipped, tz));
        }
        if let Some(r) = e.rating {
            if r != t.rating {
                t.rating = r;
                d.rating = Some(r);
            }
        }
        if e.bookmark_ms != 0 {
            t.bookmark_ms = e.bookmark_ms;
        }
        let changed = d.plays_added > 0
            || d.skips_added > 0
            || d.last_played_unix.is_some()
            || d.last_skipped_unix.is_some()
            || d.rating.is_some();
        if changed {
            out.push(d);
        }
    }
    out
}

/// Read and merge `Play Counts` (device database folder) if present and valid.
/// The caller deletes the file (see [`delete_device_stats`]) after the
/// library has absorbed the deltas and before the next DB write.
pub fn merge_play_counts_file(db: &mut DeviceDb, db_dir: &Path, now_unix: i64) -> Vec<PlayCountDelta> {
    match std::fs::read(db_dir.join("Play Counts")) {
        Ok(b) => match parse_play_counts(&b, db.tracks.len()) {
            Some(e) => merge_play_counts(db, &e, now_unix),
            None => vec![],
        },
        Err(_) => vec![],
    }
}

/// Delete the device-written stats files once merged.
pub fn delete_device_stats(db_dir: &Path) -> std::io::Result<()> {
    for n in ["Play Counts", crate::names::STATS_FILE, "OTGPlaylistInfo"] {
        match std::fs::remove_file(db_dir.join(n)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Parse an On-The-Go playlist file: a header (`mhpo`, u32 header length,
/// u32 at +0x08, u32 entry count at +0x0C) followed by u32 indices into the
/// device database track order. Spec 04 §13.10 lists the format as unknown; this
/// layout is [I] and validated strictly (size must match), so a mismatch
/// returns `None` instead of guessing.
pub fn parse_otg(b: &[u8], track_count: usize) -> Option<Vec<usize>> {
    if &magic_at(b, 0) != b"mhpo" {
        return None;
    }
    let hlen = u32_at(b, 4) as usize;
    if hlen < 0x10 || hlen > b.len() {
        return None;
    }
    let n = [u32_at(b, 0x0C) as usize, u32_at(b, 0x08) as usize]
        .into_iter()
        .find(|n| hlen + n * 4 == b.len())?;
    let idx: Vec<usize> = (0..n).map(|i| u32_at(b, hlen + i * 4) as usize).collect();
    idx.iter().all(|i| *i < track_count).then_some(idx)
}

/// Read `OTGPlaylistInfo` (and numbered variants `OTGPlaylistInfo_1`, …) and
/// return each as a list of track ids from `db`.
pub fn read_otg_playlists(db: &DeviceDb, db_dir: &Path) -> Vec<Vec<u32>> {
    let mut out = Vec::new();
    let mut names = vec!["OTGPlaylistInfo".to_string()];
    names.extend((1..=20).map(|i| format!("OTGPlaylistInfo_{i}")));
    for n in names {
        if let Ok(b) = std::fs::read(db_dir.join(&n)) {
            if let Some(idx) = parse_otg(&b, db.tracks.len()) {
                if !idx.is_empty() {
                    out.push(idx.into_iter().map(|i| db.tracks[i].id).collect());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devicedb::Track;

    fn db3() -> DeviceDb {
        let mut db = DeviceDb::new("t");
        for i in 0..3u64 {
            db.add_track(Track { dbid: 1000 + i, last_played: 10, ..Default::default() });
        }
        db
    }

    #[test]
    fn play_counts_merge() {
        let mut db = db3();
        let now = 1_700_000_000;
        let lp = unix_to_mac(now - 100, 0);
        let future = unix_to_mac(now + 3 * 86_400, 0);
        let entries = vec![
            PlayCountEntry { plays: 2, last_played: lp, rating: Some(80), ..Default::default() },
            PlayCountEntry::default(),
            PlayCountEntry { plays: 1, last_played: future, skips: 3, ..Default::default() },
        ];
        let file = build_play_counts(&entries);
        assert!(parse_play_counts(&file, 2).is_none());
        let parsed = parse_play_counts(&file, 3).unwrap();
        assert_eq!(parsed[0].rating, Some(80));
        let d = merge_play_counts(&mut db, &parsed, now);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].dbid, 1000);
        assert_eq!(d[0].last_played_unix, Some(now - 100));
        assert_eq!(db.tracks[0].play_count, 2);
        assert_eq!(db.tracks[0].rating, 80);
        assert_eq!(db.tracks[2].last_played, 10, "future date distrusted");
        assert_eq!(db.tracks[2].skip_count, 3);
    }

    #[test]
    fn otg_parse() {
        let mut b = vec![0u8; 0x14];
        b[0..4].copy_from_slice(b"mhpo");
        put_u32(&mut b, 4, 0x14);
        put_u32(&mut b, 0x0C, 2);
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_otg(&b, 3), Some(vec![2, 0]));
        assert_eq!(parse_otg(&b, 2), None);
    }
}
