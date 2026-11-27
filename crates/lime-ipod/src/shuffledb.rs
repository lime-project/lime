//! shuffle database for iPod shuffle (spec 04 §12).
//!
//! Fields not pinned down by the spec (marked [I] there) follow the commonly
//! documented layout; see the per-field comments.

use crate::bytes::*;

/// Audio file kinds as coded in shuffle database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdFileType {
    Mp3,
    Aac,
    Audible,
    Wav,
    AppleLossless,
    Aiff,
}

impl SdFileType {
    /// Guess from a file extension; `None` for formats a shuffle can't play.
    pub fn from_extension(ext: &str) -> Option<Self> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "mp3" => Self::Mp3,
            "m4a" | "m4b" | "m4p" | "aac" | "mp4" => Self::Aac,
            "aa" | "aax" => Self::Audible,
            "wav" => Self::Wav,
            "aif" | "aiff" => Self::Aiff,
            _ => return None,
        })
    }
    /// New-format code (spec 04 §12.2, [O]).
    fn new_code(self) -> u32 {
        match self {
            Self::Mp3 => 1,
            Self::Aac => 2,
            Self::Audible => 3,
            Self::Wav => 4,
            Self::AppleLossless => 5,
            Self::Aiff => 6,
        }
    }
    /// Old-format code [I]: 1 MP3, 2 AAC, 4 WAV.
    fn old_code(self) -> u32 {
        match self {
            Self::Mp3 => 1,
            Self::Wav | Self::Aiff => 4,
            _ => 2,
        }
    }
}

/// One shuffle track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdTrack {
    /// Slash-separated path from the volume root: `/iPod_Control/Music/F00/ABCD.mp3`.
    pub path: String,
    pub file_type: SdFileType,
    pub duration_ms: u32,
    pub start_ms: u32,
    pub bookmark_ms: u32,
    /// -100..=100.
    pub volume: i32,
    pub skip_when_shuffling: bool,
    pub remember_position: bool,
    pub gapless_album: bool,
    pub track_no: u16,
    pub disc_no: u16,
    pub album_id: u32,
    pub artist_id: u32,
    pub dbid: u64,
    pub podcast: bool,
    pub audiobook: bool,
}

/// Shuffle playlist kinds (new format) [I].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdPlaylistKind {
    Master,
    Normal,
    Podcasts,
    Audiobooks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdPlaylist {
    pub kind: SdPlaylistKind,
    pub dbid: u64,
    /// Indices into the track list.
    pub tracks: Vec<u32>,
}

/// Old (shuffle 1G/2G) format: big-endian, 24-bit integers.
/// `version` is 0x010600, 0x010700 or 0x010800 depending on generation.
pub fn build_old(tracks: &[SdTrack], version: u32) -> Vec<u8> {
    const ENTRY: usize = 0x22E;
    let mut b = vec![0u8; 0x12];
    put_u24_be(&mut b, 0, tracks.len() as u32);
    put_u24_be(&mut b, 3, version);
    put_u24_be(&mut b, 6, 0x12);
    for t in tracks {
        let o = b.len();
        b.resize(o + ENTRY, 0);
        put_u24_be(&mut b, o, ENTRY as u32);
        put_u24_be(&mut b, o + 3, 0x5AA501);
        put_u24_be(&mut b, o + 6, 0); // start time
        put_u24_be(&mut b, o + 0x0F, 0); // stop time (0 = end)
        put_u24_be(&mut b, o + 0x18, (t.volume.clamp(-100, 100) + 100) as u32); // [I] 100 = unchanged
        put_u24_be(&mut b, o + 0x1B, t.file_type.old_code());
        put_u24_be(&mut b, o + 0x1E, 0x200);
        let path: String = t.path.replace('\\', "/");
        let enc = utf16le(&path);
        let n = enc.len().min(261 * 2 - 2);
        b[o + 0x21..o + 0x21 + n].copy_from_slice(&enc[..n]);
        b[o + 0x22B] = (!t.skip_when_shuffling) as u8;
        b[o + 0x22C] = t.remember_position as u8;
    }
    b
}

/// Parsed old-format entry (for tests / inspection).
pub fn parse_old_paths(b: &[u8]) -> Option<Vec<String>> {
    let n = u24_be_at(b, 0) as usize;
    let hl = u24_be_at(b, 6) as usize;
    let mut out = Vec::new();
    for i in 0..n {
        let o = hl + i * 0x22E;
        let raw = b.get(o + 0x21..o + 0x22B)?;
        let s = from_utf16le(raw);
        out.push(s.trim_end_matches('\0').to_string());
    }
    Some(out)
}

/// New (shuffle 3G/4G) `bdhs` format.
///
/// Layout notes: bdhs +0x0C track count, +0x10 playlist count [I],
/// +0x1D VoiceOver flag (written 0 = off), +0x20 non-podcast/non-audiobook
/// track count, +0x24/+0x28 offsets of `hths`/`hphs` [I]. VoiceOver clips
/// are not generated, so VoiceOver stays disabled.
pub fn build_new(tracks: &[SdTrack], playlists: &[SdPlaylist], newest_gen: bool) -> Vec<u8> {
    const HDR: usize = 0x40;
    const RTHS: usize = 0x174;
    let music_count = tracks.iter().filter(|t| !t.podcast && !t.audiobook).count();
    let mut b = vec![0u8; HDR];
    put_bytes(&mut b, 0, b"bdhs");
    put_u32(&mut b, 4, if newest_gen { 0x02010001 } else { 0x02000003 });
    put_u32(&mut b, 8, HDR as u32);
    put_u32(&mut b, 0x0C, tracks.len() as u32);
    put_u32(&mut b, 0x10, playlists.len() as u32);
    put_u8(&mut b, 0x1C, 0);
    put_u8(&mut b, 0x1D, 0);
    put_u32(&mut b, 0x20, music_count as u32);

    // hths
    let hths_off = b.len();
    let hths_len = 0x14 + 4 * tracks.len();
    b.resize(hths_off + hths_len, 0);
    put_bytes(&mut b, hths_off, b"hths");
    put_u32(&mut b, hths_off + 4, hths_len as u32);
    put_u32(&mut b, hths_off + 8, tracks.len() as u32);
    for (i, t) in tracks.iter().enumerate() {
        let o = b.len();
        put_u32(&mut b, hths_off + 0x14 + 4 * i, o as u32);
        b.resize(o + RTHS, 0);
        put_bytes(&mut b, o, b"rths");
        put_u32(&mut b, o + 4, RTHS as u32);
        put_u32(&mut b, o + 8, t.start_ms);
        put_u32(&mut b, o + 0x0C, t.duration_ms);
        put_u32(&mut b, o + 0x14, t.file_type.new_code());
        let path = t.path.replace('\\', "/");
        let pb = path.as_bytes();
        let n = pb.len().min(255);
        b[o + 0x18..o + 0x18 + n].copy_from_slice(&pb[..n]);
        put_u32(&mut b, o + 0x118, t.bookmark_ms);
        put_u8(&mut b, o + 0x11C, (!t.skip_when_shuffling) as u8);
        put_u8(&mut b, o + 0x11D, t.remember_position as u8);
        put_u8(&mut b, o + 0x11E, t.gapless_album as u8);
        put_u32(&mut b, o + 0x138, t.album_id);
        put_u16(&mut b, o + 0x13C, t.track_no);
        put_u16(&mut b, o + 0x13E, t.disc_no);
        put_u64(&mut b, o + 0x148, t.dbid);
        put_u32(&mut b, o + 0x150, t.artist_id);
    }

    // hphs + lphs
    let hphs_off = b.len();
    let hphs_len = 0x14 + 4 * playlists.len();
    b.resize(hphs_off + hphs_len, 0);
    put_bytes(&mut b, hphs_off, b"hphs");
    put_u32(&mut b, hphs_off + 4, hphs_len as u32);
    let count_kind = |k: SdPlaylistKind| playlists.iter().filter(|p| p.kind == k).count() as u16;
    put_u16(&mut b, hphs_off + 8, playlists.len() as u16);
    put_u16(&mut b, hphs_off + 0x0A, 0xFFFF);
    put_u16(&mut b, hphs_off + 0x0C, playlists.len() as u16 - count_kind(SdPlaylistKind::Podcasts));
    put_u16(&mut b, hphs_off + 0x0E, count_kind(SdPlaylistKind::Master));
    put_u16(&mut b, hphs_off + 0x10, playlists.len() as u16 - count_kind(SdPlaylistKind::Audiobooks));
    put_u16(&mut b, hphs_off + 0x12, 0xFFFF);
    for (i, p) in playlists.iter().enumerate() {
        let o = b.len();
        put_u32(&mut b, hphs_off + 0x14 + 4 * i, o as u32);
        let len = 0x2C + 4 * p.tracks.len();
        b.resize(o + len, 0);
        put_bytes(&mut b, o, b"lphs");
        put_u32(&mut b, o + 4, len as u32);
        put_u32(&mut b, o + 8, p.tracks.len() as u32);
        let music = p
            .tracks
            .iter()
            .filter(|i| tracks.get(**i as usize).is_some_and(|t| !t.podcast && !t.audiobook))
            .count();
        put_u32(&mut b, o + 0x0C, music as u32);
        put_u64(&mut b, o + 0x10, p.dbid);
        let kind = match p.kind {
            SdPlaylistKind::Master => 1,
            SdPlaylistKind::Normal => 2,
            SdPlaylistKind::Podcasts => 3,
            SdPlaylistKind::Audiobooks => 4,
        };
        put_u32(&mut b, o + 0x18, kind);
        for (j, ti) in p.tracks.iter().enumerate() {
            put_u32(&mut b, o + 0x2C + 4 * j, *ti);
        }
    }
    put_u32(&mut b, 0x24, hths_off as u32);
    put_u32(&mut b, 0x28, hphs_off as u32);
    b
}

/// Read track paths back from a `bdhs` file (for tests / inspection).
pub fn parse_new_paths(b: &[u8]) -> Option<Vec<String>> {
    if !b.starts_with(b"bdhs") {
        return None;
    }
    let hths = u32_at(b, 0x24) as usize;
    if b.get(hths..hths + 4)? != b"hths" {
        return None;
    }
    let n = u32_at(b, hths + 8) as usize;
    let mut out = Vec::new();
    for i in 0..n {
        let o = u32_at(b, hths + 0x14 + 4 * i) as usize;
        if b.get(o..o + 4)? != b"rths" {
            return None;
        }
        let raw = b.get(o + 0x18..o + 0x118)?;
        let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
        out.push(String::from_utf8_lossy(&raw[..end]).into_owned());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(p: &str, podcast: bool) -> SdTrack {
        SdTrack {
            path: p.into(),
            file_type: SdFileType::Mp3,
            duration_ms: 1000,
            start_ms: 0,
            bookmark_ms: 0,
            volume: 0,
            skip_when_shuffling: false,
            remember_position: false,
            gapless_album: false,
            track_no: 1,
            disc_no: 1,
            album_id: 0,
            artist_id: 0,
            dbid: 7,
            podcast,
            audiobook: false,
        }
    }

    #[test]
    fn old_format_bytes() {
        let b = build_old(&[tr("/iPod_Control/Music/F00/ABCD.mp3", false)], 0x010800);
        assert_eq!(b.len(), 0x12 + 0x22E);
        assert_eq!(&b[0..3], &[0, 0, 1]);
        assert_eq!(&b[3..6], &[0x01, 0x08, 0x00]);
        assert_eq!(&b[0x12..0x15], &[0x00, 0x02, 0x2E]);
        assert_eq!(&b[0x15..0x18], &[0x5A, 0xA5, 0x01]);
        assert_eq!(b[0x12 + 0x22B], 1);
        assert_eq!(parse_old_paths(&b).unwrap(), vec!["/iPod_Control/Music/F00/ABCD.mp3"]);
    }

    #[test]
    fn new_format_bytes() {
        let tracks = vec![tr("/iPod_Control/Music/F00/AAAA.mp3", false), tr("/iPod_Control/Music/F01/BBBB.mp3", true)];
        let pls = vec![
            SdPlaylist { kind: SdPlaylistKind::Master, dbid: 1, tracks: vec![0, 1] },
            SdPlaylist { kind: SdPlaylistKind::Podcasts, dbid: 2, tracks: vec![1] },
        ];
        let b = build_new(&tracks, &pls, false);
        assert_eq!(&b[0..4], b"bdhs");
        assert_eq!(u32_at(&b, 4), 0x02000003);
        assert_eq!(u32_at(&b, 8), 0x40);
        assert_eq!(u32_at(&b, 0x0C), 2);
        assert_eq!(u32_at(&b, 0x20), 1);
        assert_eq!(u32_at(&b, 0x24), 0x40);
        let r0 = u32_at(&b, 0x40 + 0x14) as usize;
        assert_eq!(&b[r0..r0 + 4], b"rths");
        assert_eq!(u32_at(&b, r0 + 4), 0x174);
        assert_eq!(u32_at(&b, r0 + 0x14), 1);
        assert_eq!(parse_new_paths(&b).unwrap()[1], "/iPod_Control/Music/F01/BBBB.mp3");
        let hp = u32_at(&b, 0x28) as usize;
        assert_eq!(&b[hp..hp + 4], b"hphs");
        let l1 = u32_at(&b, hp + 0x18) as usize;
        assert_eq!(&b[l1..l1 + 4], b"lphs");
        assert_eq!(u32_at(&b, l1 + 0x18), 3);
        assert_eq!(u32_at(&b, l1 + 0x2C), 1);
    }
}
