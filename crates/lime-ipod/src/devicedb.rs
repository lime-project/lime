//! device database reader / writer (spec 04 §3–§7).
//!
//! Model: the database is parsed into typed [`Track`] / [`Playlist`] values
//! that keep their raw header bytes and any mhods we do not model, so fields
//! we do not understand survive a read → modify → write cycle. Sections we do
//! not model (albums, artists, Genius, …) are kept verbatim unless the track
//! set changes, in which case the ones that reference tracks are dropped (see
//! [`DeviceDb::serialize`]). Lengths and counts are always computed on write.

use crate::bytes::*;
use crate::Error;
use std::collections::BTreeMap;

/// Header sizes written (spec 04 §3.1).
pub const MHBD_LEN: usize = 0xF4;
pub const MHSD_LEN: usize = 0x60;
pub const LIST_LEN: usize = 0x5C;
pub const MHIT_LEN: usize = 0x248;
pub const MHYP_LEN: usize = 0x8C;
pub const MHIP_LEN: usize = 0x4C;
pub const MHOD_LEN: usize = 0x18;
/// Database version written by the reference desktop software (10.11).
pub const DB_VERSION: u32 = 0x35;
/// First track id handed out by [`DeviceDb::renumber`].
pub const FIRST_TRACK_ID: u32 = 100;

const MAX_CHUNK: usize = 1 << 20;

/// mhod type numbers (spec 04 §5.4, §6.3).
pub mod mhod {
    pub const TITLE: u32 = 1;
    pub const LOCATION: u32 = 2;
    pub const ALBUM: u32 = 3;
    pub const ARTIST: u32 = 4;
    pub const GENRE: u32 = 5;
    pub const FILETYPE: u32 = 6;
    pub const EQ_PRESET: u32 = 7;
    pub const COMMENT: u32 = 8;
    pub const CATEGORY: u32 = 9;
    pub const COMPOSER: u32 = 12;
    pub const GROUPING: u32 = 13;
    pub const DESCRIPTION: u32 = 14;
    pub const PODCAST_ENCLOSURE_URL: u32 = 15;
    pub const PODCAST_RSS_URL: u32 = 16;
    pub const SUBTITLE: u32 = 18;
    pub const TV_SHOW: u32 = 19;
    pub const EPISODE_ID: u32 = 20;
    pub const TV_NETWORK: u32 = 21;
    pub const ALBUM_ARTIST: u32 = 22;
    pub const SORT_ARTIST: u32 = 23;
    pub const KEYWORDS: u32 = 24;
    pub const SORT_TITLE: u32 = 27;
    pub const SORT_ALBUM: u32 = 28;
    pub const SORT_ALBUM_ARTIST: u32 = 29;
    pub const SORT_COMPOSER: u32 = 30;
    pub const SORT_SHOW: u32 = 31;
    pub const SMART_PREFS: u32 = 50;
    pub const SMART_RULES: u32 = 51;
    pub const INDEX: u32 = 52;
    pub const INDEX_JUMP: u32 = 53;
    pub const POSITION: u32 = 100;

    /// Order in which string mhods are written (spec 04 §5.4).
    pub const WRITE_ORDER: &[u32] = &[
        1, 4, 22, 12, 3, 13, 5, 6, 7, 8, 9, 10, 2, 33, 34, 35, 19, 21, 20, 26, 27, 28, 23, 29, 30, 31, 37, 38, 18,
        25, 14, 15, 16, 24, 39, 36,
    ];

    /// Types with the UTF-16/UTF-8 string sub-header.
    pub fn is_string(t: u32) -> bool {
        matches!(t, 1..=14 | 18..=31 | 33..=39)
    }
    /// Types stored as raw UTF-8 with no sub-header.
    pub fn is_raw_utf8(t: u32) -> bool {
        matches!(t, 15 | 16)
    }
}

/// Section types (spec 04 §3.2).
pub mod section {
    pub const TRACKS: u32 = 1;
    pub const PLAYLISTS: u32 = 2;
    pub const PODCASTS: u32 = 3;
    pub const ALBUMS: u32 = 4;
    pub const SMART: u32 = 5;
    pub const AUX_TRACKS: u32 = 6;
    pub const ARTISTS: u32 = 8;
    pub const GENIUS: u32 = 9;
    pub const AUX_TRACKS2: u32 = 10;
    /// Write order observed in the reference desktop software.
    pub const WRITE_ORDER: &[u32] = &[4, 8, 1, 10, 6, 3, 2, 5, 9];
}

/// Media kind bit for audio (mhit+0xD0).
pub const MEDIA_KIND_AUDIO: u32 = 1;
pub const MEDIA_KIND_PODCAST: u32 = 4;
pub const MEDIA_KIND_AUDIOBOOK: u32 = 8;

/// One `mhit`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Track {
    pub id: u32,
    /// 64-bit persistent id (mhit+0x70). Lime stores the library track's
    /// persistent id here so device play counts map back.
    pub dbid: u64,
    /// File type four-cc text, e.g. `*b"MP3 "`.
    pub filetype: [u8; 4],
    /// String mhods by type (see [`mhod`]).
    pub strings: BTreeMap<u32, String>,
    pub vbr: bool,
    pub mp3_marker: bool,
    pub compilation: bool,
    /// 0–100 (stars × 20).
    pub rating: u8,
    pub app_rating: u8,
    pub date_modified: u32,
    pub size: u64,
    pub duration_ms: u32,
    pub track_no: u32,
    pub track_count: u32,
    pub year: i32,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub volume: i32,
    pub start_ms: u32,
    pub stop_ms: u32,
    pub soundcheck: u32,
    pub play_count: u32,
    pub last_played: u32,
    pub disc_no: u32,
    pub disc_count: u32,
    pub date_added: u32,
    pub bookmark_ms: u32,
    /// mhit+0x78 is 0 when checked.
    pub unchecked: bool,
    pub bpm: u16,
    pub artwork_count: u16,
    pub artwork_size: u32,
    pub release_date: u32,
    pub skip_count: u32,
    pub last_skipped: u32,
    pub skip_when_shuffling: bool,
    pub remember_position: bool,
    pub podcast: bool,
    pub media_kind: u32,
    /// Artwork `mhii` id (mhit+0x160, [I]).
    pub artwork_id: u32,
    /// Audio format code (mhit+0x90, spec 04 §5.3): 12 = MPEG-1 layer 3,
    /// 51 = AAC-LC, 0 = other/unknown (see [`audio_format_code`]).
    pub audio_format: u16,
    /// Gapless playback (mhit+0xB8/0xBC/0xC8/0xF8, spec 04 §5.3.1): encoder
    /// delay in samples, total audible samples, trailing padding in samples,
    /// and the MP3 byte count up to the end of the audible data (0 for AAC/ALAC).
    pub pregap: u32,
    pub sample_count: u64,
    pub postgap: u32,
    pub gapless_data: u32,
    /// Track belongs to a gapless album (mhit+0x102).
    pub gapless_album: bool,
    /// Raw header bytes as read (fields above are patched over it on write).
    pub raw_header: Vec<u8>,
    /// Complete bytes of mhods we do not model (video info, …).
    pub extra_mhods: Vec<Vec<u8>>,
}

impl Track {
    pub fn get(&self, t: u32) -> Option<&str> {
        self.strings.get(&t).map(String::as_str)
    }
    pub fn set(&mut self, t: u32, v: impl Into<String>) {
        let v = v.into();
        if v.is_empty() {
            self.strings.remove(&t);
        } else {
            self.strings.insert(t, v);
        }
    }
    pub fn title(&self) -> Option<&str> {
        self.get(mhod::TITLE)
    }
    pub fn artist(&self) -> Option<&str> {
        self.get(mhod::ARTIST)
    }
    pub fn album(&self) -> Option<&str> {
        self.get(mhod::ALBUM)
    }
    /// Colon-separated device path, e.g. `:iPod_Control:Music:F03:ABCD.mp3`.
    pub fn location(&self) -> Option<&str> {
        self.get(mhod::LOCATION)
    }
}

/// One playlist entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlaylistItem {
    pub track_id: u32,
    pub added: u32,
}

/// One `mhyp`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Playlist {
    pub name: String,
    pub dbid: u64,
    /// Hidden master (library) playlist.
    pub master: bool,
    pub podcast: bool,
    pub created: u32,
    pub modified: u32,
    pub sort_order: u32,
    pub parent_id: u64,
    pub items: Vec<PlaylistItem>,
    pub raw_header: Vec<u8>,
    /// Complete bytes of other mhods (smart prefs/rules 50/51, UI prefs 100/101…).
    pub extra_mhods: Vec<Vec<u8>>,
}

impl Playlist {
    pub fn new(name: impl Into<String>, dbid: u64) -> Self {
        Playlist { name: name.into(), dbid, ..Default::default() }
    }
    pub fn is_smart(&self) -> bool {
        self.extra_mhods.iter().any(|m| u32_at(m, 0x0C) == mhod::SMART_RULES)
    }
    pub fn track_ids(&self) -> Vec<u32> {
        self.items.iter().map(|i| i.track_id).collect()
    }
}

/// A section kept verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct RawSection {
    pub kind: u32,
    /// The complete `mhsd` bytes.
    pub bytes: Vec<u8>,
}

/// Options for [`DeviceDb::serialize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    /// Use UTF-8 string mhods (device `UTF8DB`); else UTF-16LE.
    pub utf8: bool,
    /// Write the podcast-grouped playlist section (type 3).
    pub podcast_section: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions { utf8: false, podcast_section: true }
    }
}

/// A whole device database.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceDb {
    pub header: Vec<u8>,
    pub tracks: Vec<Track>,
    /// `playlists[0]` is the master playlist.
    pub playlists: Vec<Playlist>,
    pub other_sections: Vec<RawSection>,
    /// Set when tracks were added/removed/renumbered since reading; makes
    /// the writer drop preserved sections that reference track ids.
    pub tracks_changed: bool,
}

fn random_u64() -> u64 {
    fastrand::u64(1..)
}

impl DeviceDb {
    /// A fresh, empty database with a master playlist named `device_name`.
    pub fn new(device_name: &str) -> Self {
        let mut header = vec![0u8; MHBD_LEN];
        put_bytes(&mut header, 0, b"mhbd");
        put_u32(&mut header, 0x0C, 1);
        put_u32(&mut header, 0x10, DB_VERSION);
        put_u64(&mut header, 0x18, random_u64());
        put_u8(&mut header, 0x20, 2);
        put_u64(&mut header, 0x48, random_u64());
        put_u16(&mut header, 0xA4, 0x19);
        put_u16(&mut header, 0xA6, 0x0A);
        let mut master = Playlist::new(device_name, random_u64());
        master.master = true;
        DeviceDb { header, tracks: vec![], playlists: vec![master], other_sections: vec![], tracks_changed: false }
    }

    pub fn db_id(&self) -> u64 {
        u64_at(&self.header, 0x18)
    }
    pub fn version(&self) -> u32 {
        u32_at(&self.header, 0x10)
    }
    /// Device time-zone offset in seconds (mhbd+0x6C).
    pub fn tz_offset(&self) -> i32 {
        u32_at(&self.header, 0x6C) as i32
    }
    pub fn set_tz_offset(&mut self, secs: i32) {
        put_u32(&mut self.header, 0x6C, secs as u32);
    }

    pub fn master(&self) -> &Playlist {
        &self.playlists[0]
    }
    pub fn track(&self, id: u32) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }
    pub fn track_mut(&mut self, id: u32) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }
    pub fn track_by_dbid(&self, dbid: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.dbid == dbid)
    }
    pub fn next_track_id(&self) -> u32 {
        self.tracks.iter().map(|t| t.id + 1).max().unwrap_or(FIRST_TRACK_ID).max(FIRST_TRACK_ID)
    }

    /// Add a track (assigning an id if `track.id == 0`) and append it to the
    /// master playlist. Returns the id.
    pub fn add_track(&mut self, mut track: Track) -> u32 {
        if track.id == 0 || self.track(track.id).is_some() {
            track.id = self.next_track_id();
        }
        if track.dbid == 0 {
            track.dbid = random_u64();
        }
        let id = track.id;
        let added = track.date_added;
        self.tracks.push(track);
        self.playlists[0].items.push(PlaylistItem { track_id: id, added });
        self.tracks_changed = true;
        id
    }

    /// Remove a track from the DB and every playlist.
    pub fn remove_track(&mut self, id: u32) -> Option<Track> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        for p in &mut self.playlists {
            p.items.retain(|i| i.track_id != id);
        }
        self.tracks_changed = true;
        Some(self.tracks.remove(pos))
    }

    /// Renumber track ids densely from [`FIRST_TRACK_ID`], updating playlists.
    pub fn renumber(&mut self) {
        let mut map = BTreeMap::new();
        for (i, t) in self.tracks.iter_mut().enumerate() {
            let new = FIRST_TRACK_ID + i as u32;
            map.insert(t.id, new);
            if t.id != new {
                self.tracks_changed = true;
            }
            t.id = new;
        }
        for p in &mut self.playlists {
            p.items.retain_mut(|it| match map.get(&it.track_id) {
                Some(n) => {
                    it.track_id = *n;
                    true
                }
                None => false,
            });
        }
    }

    /// Make the master playlist list exactly the DB's tracks (DB order).
    pub fn rebuild_master(&mut self) {
        let old: BTreeMap<u32, u32> = self.playlists[0].items.iter().map(|i| (i.track_id, i.added)).collect();
        self.playlists[0].items = self
            .tracks
            .iter()
            .map(|t| PlaylistItem { track_id: t.id, added: old.get(&t.id).copied().unwrap_or(t.date_added) })
            .collect();
    }

    // ----------------------------------------------------------------- read

    pub fn parse(b: &[u8]) -> Result<Self, Error> {
        let m = magic_at(b, 0);
        if &m == b"dbhm" {
            return Err(Error::Unsupported("big-endian device database".into()));
        }
        if &m != b"mhbd" {
            return Err(Error::Format("not an iPod database (missing mhbd)".into()));
        }
        let hlen = u32_at(b, 4) as usize;
        let total = u32_at(b, 8) as usize;
        if !(0x14..=MAX_CHUNK).contains(&hlen) || hlen > b.len() {
            return Err(Error::Format("bad mhbd header length".into()));
        }
        if total != b.len() {
            return Err(Error::Format(format!("mhbd length {total} != file size {}", b.len())));
        }
        if u32_at(b, 0x0C) == 2 || u8_at(b, 0xA8) == 1 {
            return Err(Error::Unsupported("compressed device database".into()));
        }
        let mut header = b[..hlen].to_vec();
        if header.len() < MHBD_LEN {
            header.resize(MHBD_LEN, 0);
        }
        let mut db = DeviceDb { header, tracks: vec![], playlists: vec![], other_sections: vec![], tracks_changed: false };
        let nsec = u32_at(b, 0x14);
        let mut off = hlen;
        let mut podcast_lists = None;
        for _ in 0..nsec {
            // total_len: header <= total, section inside the file, and since
            // the header is >= 12 bytes every iteration makes progress.
            let (shl, stot) = total_len(b, off, b"mhsd")?;
            let kind = u32_at(b, off + 0x0C);
            let body = off + shl;
            match kind {
                section::TRACKS => db.tracks = parse_tracks(b, body)?,
                section::PLAYLISTS => db.playlists = parse_playlists(b, body)?,
                section::PODCASTS => podcast_lists = Some(parse_playlists(b, body)?),
                _ => db.other_sections.push(RawSection { kind, bytes: b[off..off + stot].to_vec() }),
            }
            off += stot;
        }
        if db.playlists.is_empty() {
            db.playlists = podcast_lists.unwrap_or_default();
        }
        if db.playlists.is_empty() || !db.playlists[0].master {
            let mut master = Playlist::new("iPod", random_u64());
            master.master = true;
            master.items = db.tracks.iter().map(|t| PlaylistItem { track_id: t.id, added: t.date_added }).collect();
            db.playlists.insert(0, master);
        }
        Ok(db)
    }

    pub fn read_file(path: &std::path::Path) -> Result<Self, Error> {
        Self::parse(&std::fs::read(path)?)
    }

    // ---------------------------------------------------------------- write

    /// Serialize. Hashes are left zero; apply them with [`crate::hash`].
    pub fn serialize(&self, opts: &WriteOptions) -> Vec<u8> {
        let mut sections: Vec<(u32, Vec<u8>)> = Vec::new();
        let tracks_body = {
            let mut b = list_header(b"mhlt", self.tracks.len() as u32);
            for t in &self.tracks {
                b.extend_from_slice(&write_track(t, opts.utf8));
            }
            b
        };
        sections.push((section::TRACKS, mhsd(section::TRACKS, &tracks_body)));
        sections.push((section::PLAYLISTS, mhsd(section::PLAYLISTS, &self.playlists_body(false, opts.utf8))));
        if opts.podcast_section {
            sections.push((section::PODCASTS, mhsd(section::PODCASTS, &self.playlists_body(true, opts.utf8))));
        }
        for s in &self.other_sections {
            let stale = matches!(s.kind, section::ALBUMS | section::ARTISTS | section::GENIUS);
            let aux = matches!(s.kind, section::AUX_TRACKS | section::AUX_TRACKS2);
            if self.tracks_changed && stale {
                continue;
            }
            if self.tracks_changed && aux {
                sections.push((s.kind, mhsd(s.kind, &list_header(b"mhlt", 0))));
                continue;
            }
            if matches!(s.kind, section::TRACKS | section::PLAYLISTS | section::PODCASTS) {
                continue;
            }
            sections.push((s.kind, s.bytes.clone()));
        }
        let rank = |k: u32| section::WRITE_ORDER.iter().position(|x| *x == k).unwrap_or(usize::MAX);
        sections.sort_by_key(|s| rank(s.0));

        let mut out = self.header.clone();
        if out.len() < MHBD_LEN {
            out.resize(MHBD_LEN, 0);
        }
        let hlen = out.len();
        put_bytes(&mut out, 0, b"mhbd");
        put_u32(&mut out, 4, hlen as u32);
        put_u32(&mut out, 0x0C, 1);
        put_u32(&mut out, 0x10, DB_VERSION.max(u32_at(&self.header, 0x10)));
        put_u32(&mut out, 0x14, sections.len() as u32);
        if u8_at(&out, 0x20) == 0 {
            put_u8(&mut out, 0x20, 2);
        }
        // Clear signatures; the signer sets what the device needs.
        put_u16(&mut out, 0x30, 0);
        out[0x58..0x6C].fill(0);
        put_u16(&mut out, 0x70, 0);
        out[0x72..0xA0].fill(0);
        put_u8(&mut out, 0xA8, 0);
        out[0xAB..0xE4].fill(0);
        for (_, s) in &sections {
            out.extend_from_slice(s);
        }
        let total = out.len() as u32;
        put_u32(&mut out, 8, total);
        out
    }

    fn playlists_body(&self, podcast_grouped: bool, utf8: bool) -> Vec<u8> {
        let mut b = list_header(b"mhlp", self.playlists.len() as u32);
        let mut group_id = 1u32;
        for (i, p) in self.playlists.iter().enumerate() {
            let mut pl = p.clone();
            if i == 0 {
                pl.master = true;
            }
            b.extend_from_slice(&write_playlist(&pl, self, podcast_grouped && p.podcast, utf8, &mut group_id));
        }
        b
    }
}

fn chunk(b: &[u8], off: usize, magic: &[u8; 4]) -> Result<(usize, usize), Error> {
    if &magic_at(b, off) != magic {
        return Err(Error::Format(format!(
            "expected {} at {off:#x}, found {:?}",
            String::from_utf8_lossy(magic),
            String::from_utf8_lossy(&magic_at(b, off))
        )));
    }
    let hlen = u32_at(b, off + 4) as usize;
    let tot = u32_at(b, off + 8) as usize;
    if !(12..=MAX_CHUNK).contains(&hlen) || off + hlen > b.len() {
        return Err(Error::Format(format!("bad header length in {} at {off:#x}", String::from_utf8_lossy(magic))));
    }
    Ok((hlen, tot))
}

/// For chunks whose third word is a total length: validate it.
fn total_len(b: &[u8], off: usize, magic: &[u8; 4]) -> Result<(usize, usize), Error> {
    let (h, t) = chunk(b, off, magic)?;
    if t < h || off + t > b.len() {
        return Err(Error::Format(format!("bad total length in {} at {off:#x}", String::from_utf8_lossy(magic))));
    }
    Ok((h, t))
}

/// Decode a string mhod body. Returns `None` if it doesn't look like one.
fn decode_string_mhod(b: &[u8], off: usize, hlen: usize, total: usize) -> Option<String> {
    let mtype = u32_at(b, off + 0x0C);
    let start = off + hlen;
    let end = off + total;
    if mhod::is_raw_utf8(mtype) {
        return Some(String::from_utf8_lossy(&b[start..end]).into_owned());
    }
    let enc = u32_at(b, start);
    let len = u32_at(b, start + 4) as usize;
    let s = start + 0x10;
    if s + len > end {
        return None;
    }
    let bytes = &b[s..s + len];
    Some(if enc == 2 { String::from_utf8_lossy(bytes).into_owned() } else { from_utf16le(bytes) })
}

/// File-type codes Lime knows (human byte order).
const KNOWN_FILETYPES: &[&[u8; 4]] =
    &[b"MP3 ", b"M4A ", b"M4B ", b"M4P ", b"M4V ", b"MP4 ", b"MOV ", b"WAV ", b"AIFF", b"AAC ", b"ALAC", b"AUD "];

/// mhit+0x18 holds the file-type code as a little-endian 32-bit integer of
/// the big-endian four-cc, so `"MP3 "` is stored as the bytes `" 3PM"`
/// (spec 04 §5.3). Older Lime builds wrote it in text order; accept both.
pub fn filetype_from_disk(raw: [u8; 4]) -> [u8; 4] {
    let mut rev = raw;
    rev.reverse();
    if KNOWN_FILETYPES.contains(&&rev) || !KNOWN_FILETYPES.contains(&&raw) {
        rev
    } else {
        raw
    }
}

/// Inverse of [`filetype_from_disk`].
pub fn filetype_to_disk(ft: [u8; 4]) -> [u8; 4] {
    let mut d = ft;
    d.reverse();
    d
}

/// mhit+0x90 audio format code (spec 04 §5.3.2): the desktop software maps its codec id
/// `100 × layer + mpeg_version` (MPEG audio) to `10 × version + layer − 1`,
/// and its AAC ids 501…510 to 50…59 (AAC-LC = 51). Everything else is 0.
pub fn audio_format_code(filetype: [u8; 4], codec: Option<&str>, sample_rate: u32) -> u16 {
    let c = codec.unwrap_or("").to_ascii_lowercase();
    match &filetype {
        b"MP3 " => match sample_rate {
            0 | 32000.. => 12,    // MPEG-1 layer 3
            16000..=31999 => 22,  // MPEG-2 layer 3
            _ => 32,              // MPEG-2.5 layer 3
        },
        b"M4A " | b"M4B " | b"MP4 " | b"AAC " if !(c.contains("alac") || c.contains("lossless")) => 51,
        _ => 0,
    }
}

fn parse_tracks(b: &[u8], off: usize) -> Result<Vec<Track>, Error> {
    let (lh, count) = chunk(b, off, b"mhlt")?;
    let mut p = off + lh;
    let mut out = Vec::with_capacity(count.min(100_000));
    for _ in 0..count {
        let (h, t) = total_len(b, p, b"mhit")?;
        let raw = &b[p..p + h];
        let mut hdr = raw.to_vec();
        if hdr.len() < MHIT_LEN {
            hdr.resize(MHIT_LEN, 0);
        }
        let r = &hdr;
        let mut tr = Track {
            id: u32_at(r, 0x10),
            filetype: filetype_from_disk(magic_at(r, 0x18)),
            vbr: u8_at(r, 0x1C) != 0,
            mp3_marker: u8_at(r, 0x1D) != 0,
            compilation: u8_at(r, 0x1E) != 0,
            rating: u8_at(r, 0x1F),
            date_modified: u32_at(r, 0x20),
            duration_ms: u32_at(r, 0x28),
            track_no: u32_at(r, 0x2C),
            track_count: u32_at(r, 0x30),
            year: u32_at(r, 0x34) as i32,
            bitrate_kbps: u32_at(r, 0x38),
            sample_rate: u32_at(r, 0x3C) >> 16,
            volume: u32_at(r, 0x40) as i32,
            start_ms: u32_at(r, 0x44),
            stop_ms: u32_at(r, 0x48),
            soundcheck: u32_at(r, 0x4C),
            play_count: u32_at(r, 0x50),
            last_played: u32_at(r, 0x58),
            disc_no: u32_at(r, 0x5C),
            disc_count: u32_at(r, 0x60),
            date_added: u32_at(r, 0x68),
            bookmark_ms: u32_at(r, 0x6C),
            dbid: u64_at(r, 0x70),
            unchecked: u8_at(r, 0x78) != 0,
            app_rating: u8_at(r, 0x79),
            bpm: u16_at(r, 0x7A),
            artwork_count: u16_at(r, 0x7C),
            artwork_size: u32_at(r, 0x80),
            release_date: u32_at(r, 0x8C),
            skip_count: u32_at(r, 0x9C),
            last_skipped: u32_at(r, 0xA0),
            skip_when_shuffling: u8_at(r, 0xA5) != 0,
            remember_position: u8_at(r, 0xA6) != 0,
            podcast: u8_at(r, 0xA7) != 0,
            media_kind: u32_at(r, 0xD0),
            artwork_id: u32_at(r, 0x160),
            audio_format: u16_at(r, 0x90),
            pregap: u32_at(r, 0xB8),
            sample_count: u64_at(r, 0xBC),
            postgap: u32_at(r, 0xC8),
            gapless_data: u32_at(r, 0xF8),
            gapless_album: u8_at(r, 0x102) != 0,
            ..Default::default()
        };
        let full = u64_at(r, 0x12C);
        tr.size = if full != 0 { full } else { u32_at(r, 0x24) as u64 };
        let nmhod = u32_at(r, 0x0C);
        let mut q = p + h;
        let end = p + t;
        for _ in 0..nmhod {
            if q >= end {
                break;
            }
            let (mh, mt) = total_len(b, q, b"mhod")?;
            if q + mt > end {
                return Err(Error::Format("mhod overruns mhit".into()));
            }
            let mtype = u32_at(b, q + 0x0C);
            let decoded = if mhod::is_string(mtype) || mhod::is_raw_utf8(mtype) {
                decode_string_mhod(b, q, mh, mt)
            } else {
                None
            };
            match decoded {
                Some(s) => {
                    tr.strings.insert(mtype, s);
                }
                None => tr.extra_mhods.push(b[q..q + mt].to_vec()),
            }
            q += mt;
        }
        tr.raw_header = hdr;
        out.push(tr);
        p += t;
    }
    Ok(out)
}

fn parse_playlists(b: &[u8], off: usize) -> Result<Vec<Playlist>, Error> {
    let (lh, count) = chunk(b, off, b"mhlp")?;
    let mut p = off + lh;
    let mut out = Vec::new();
    for _ in 0..count {
        let (h, t) = total_len(b, p, b"mhyp")?;
        let mut hdr = b[p..p + h].to_vec();
        if hdr.len() < MHYP_LEN {
            hdr.resize(MHYP_LEN, 0);
        }
        let r = &hdr;
        let mut pl = Playlist {
            master: u8_at(r, 0x14) != 0,
            created: u32_at(r, 0x18),
            dbid: u64_at(r, 0x1C),
            podcast: u8_at(r, 0x2A) != 0,
            sort_order: u32_at(r, 0x2C),
            parent_id: u64_at(r, 0x30),
            modified: u32_at(r, 0x58),
            ..Default::default()
        };
        let end = p + t;
        let mut q = p + h;
        while q + 12 <= end {
            match &magic_at(b, q) {
                b"mhod" => {
                    let (mh, mt) = total_len(b, q, b"mhod")?;
                    let mtype = u32_at(b, q + 0x0C);
                    if mtype == mhod::TITLE {
                        pl.name = decode_string_mhod(b, q, mh, mt).unwrap_or_default();
                    } else if mtype != mhod::INDEX && mtype != mhod::INDEX_JUMP {
                        // index tables (52/53) go stale on any change: dropped.
                        pl.extra_mhods.push(b[q..q + mt].to_vec());
                    }
                    q += mt;
                }
                b"mhip" => {
                    let (_, mt) = total_len(b, q, b"mhip")?;
                    let group_header = u8_at(b, q + 0x10) != 0;
                    let track_id = u32_at(b, q + 0x18);
                    if !group_header && track_id != 0 {
                        pl.items.push(PlaylistItem { track_id, added: u32_at(b, q + 0x1C) });
                    }
                    q += mt;
                }
                _ => break,
            }
        }
        pl.raw_header = hdr;
        out.push(pl);
        p += t;
    }
    Ok(out)
}

fn list_header(magic: &[u8; 4], count: u32) -> Vec<u8> {
    let mut b = vec![0u8; LIST_LEN];
    put_bytes(&mut b, 0, magic);
    put_u32(&mut b, 4, LIST_LEN as u32);
    put_u32(&mut b, 8, count);
    b
}

fn mhsd(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; MHSD_LEN];
    put_bytes(&mut b, 0, b"mhsd");
    put_u32(&mut b, 4, MHSD_LEN as u32);
    put_u32(&mut b, 8, (MHSD_LEN + body.len()) as u32);
    put_u32(&mut b, 0x0C, kind);
    b.extend_from_slice(body);
    b
}

/// Build a string mhod (spec 04 §6.2), or a raw-UTF-8 one for types 15/16.
pub fn string_mhod(mtype: u32, s: &str, utf8: bool) -> Vec<u8> {
    let mut b = vec![0u8; MHOD_LEN];
    put_bytes(&mut b, 0, b"mhod");
    put_u32(&mut b, 4, MHOD_LEN as u32);
    put_u32(&mut b, 0x0C, mtype);
    if mhod::is_raw_utf8(mtype) {
        b.extend_from_slice(s.as_bytes());
    } else {
        let data = if utf8 { s.as_bytes().to_vec() } else { utf16le(s) };
        put_u32(&mut b, 0x18, if utf8 { 2 } else { 1 });
        put_u32(&mut b, 0x1C, data.len() as u32);
        put_u32(&mut b, 0x20, 1);
        put_u32(&mut b, 0x24, 0);
        b.extend_from_slice(&data);
    }
    let total = b.len() as u32;
    put_u32(&mut b, 8, total);
    b
}

fn position_mhod(pos: u32) -> Vec<u8> {
    let mut b = vec![0u8; MHOD_LEN + 0x14];
    put_bytes(&mut b, 0, b"mhod");
    put_u32(&mut b, 4, MHOD_LEN as u32);
    put_u32(&mut b, 8, (MHOD_LEN + 0x14) as u32);
    put_u32(&mut b, 0x0C, mhod::POSITION);
    put_u32(&mut b, 0x18, pos);
    b
}

fn write_track(t: &Track, utf8: bool) -> Vec<u8> {
    let mut mhods: Vec<Vec<u8>> = Vec::new();
    for ty in mhod::WRITE_ORDER {
        if let Some(s) = t.strings.get(ty).filter(|s| !s.is_empty()) {
            mhods.push(string_mhod(*ty, s, utf8));
        }
    }
    for (ty, s) in &t.strings {
        if !mhod::WRITE_ORDER.contains(ty) && !s.is_empty() {
            mhods.push(string_mhod(*ty, s, utf8));
        }
    }
    mhods.extend(t.extra_mhods.iter().cloned());
    let body: Vec<u8> = mhods.concat();

    let mut h = t.raw_header.clone();
    if h.len() < MHIT_LEN {
        h.resize(MHIT_LEN, 0);
    }
    let hl = h.len();
    put_bytes(&mut h, 0, b"mhit");
    put_u32(&mut h, 4, hl as u32);
    put_u32(&mut h, 8, (hl + body.len()) as u32);
    put_u32(&mut h, 0x0C, mhods.len() as u32);
    put_u32(&mut h, 0x10, t.id);
    put_u32(&mut h, 0x14, 1);
    put_bytes(&mut h, 0x18, &filetype_to_disk(t.filetype));
    put_u8(&mut h, 0x1C, t.vbr as u8);
    put_u8(&mut h, 0x1D, t.mp3_marker as u8);
    put_u8(&mut h, 0x1E, t.compilation as u8);
    put_u8(&mut h, 0x1F, t.rating);
    put_u32(&mut h, 0x20, t.date_modified);
    put_u32(&mut h, 0x24, t.size.min(u32::MAX as u64) as u32);
    put_u32(&mut h, 0x28, t.duration_ms);
    put_u32(&mut h, 0x2C, t.track_no);
    put_u32(&mut h, 0x30, t.track_count);
    put_u32(&mut h, 0x34, t.year as u32);
    put_u32(&mut h, 0x38, t.bitrate_kbps);
    put_u32(&mut h, 0x3C, t.sample_rate.min(0xFFFF) << 16);
    put_u32(&mut h, 0x40, t.volume as u32);
    put_u32(&mut h, 0x44, t.start_ms);
    put_u32(&mut h, 0x48, t.stop_ms);
    put_u32(&mut h, 0x4C, t.soundcheck);
    put_u32(&mut h, 0x50, t.play_count);
    put_u32(&mut h, 0x54, t.play_count);
    put_u32(&mut h, 0x58, t.last_played);
    put_u32(&mut h, 0x5C, t.disc_no);
    put_u32(&mut h, 0x60, t.disc_count);
    put_u32(&mut h, 0x64, 0); // DRM-related, write 0
    put_u32(&mut h, 0x68, t.date_added);
    put_u32(&mut h, 0x6C, t.bookmark_ms);
    put_u64(&mut h, 0x70, t.dbid);
    put_u8(&mut h, 0x78, t.unchecked as u8);
    put_u8(&mut h, 0x79, t.app_rating);
    put_u16(&mut h, 0x7A, t.bpm);
    put_u16(&mut h, 0x7C, t.artwork_count);
    put_u32(&mut h, 0x80, t.artwork_size);
    put_u32(&mut h, 0x88, (t.sample_rate as f32).to_bits());
    put_u32(&mut h, 0x8C, t.release_date);
    put_u16(&mut h, 0x90, t.audio_format);
    put_u32(&mut h, 0x9C, t.skip_count);
    put_u32(&mut h, 0xA0, t.last_skipped);
    put_u8(&mut h, 0xA4, if t.artwork_count > 0 { 1 } else { 2 });
    put_u8(&mut h, 0xA5, t.skip_when_shuffling as u8);
    put_u8(&mut h, 0xA6, t.remember_position as u8);
    put_u8(&mut h, 0xA7, t.podcast as u8);
    let mk = if t.media_kind == 0x100000 { 0x100001 } else if t.media_kind == 0 { MEDIA_KIND_AUDIO } else { t.media_kind };
    put_u32(&mut h, 0xD0, mk);
    if u64_at(&h, 0xA8) == 0 {
        put_u64(&mut h, 0xA8, t.dbid); // second persistent id; reference databases fill it
    }
    put_u32(&mut h, 0xB8, t.pregap);
    put_u64(&mut h, 0xBC, t.sample_count);
    put_u32(&mut h, 0xC8, t.postgap);
    put_u32(&mut h, 0xF8, t.gapless_data);
    put_u8(&mut h, 0x100, 1); // always set in reference databases (gapless info valid)
    put_u8(&mut h, 0x102, t.gapless_album as u8);
    put_u64(&mut h, 0x12C, t.size);
    put_u32(&mut h, 0x160, t.artwork_id);
    h.extend_from_slice(&body);
    h
}

fn write_playlist(p: &Playlist, db: &DeviceDb, grouped: bool, utf8: bool, group_id: &mut u32) -> Vec<u8> {
    let mut mhods = vec![string_mhod(mhod::TITLE, &p.name, utf8)];
    mhods.extend(p.extra_mhods.iter().cloned());
    let mut mhips: Vec<Vec<u8>> = Vec::new();
    let mut push_item = |track_id: u32, added: u32, group_header: bool, group_ref: u32, name: Option<&str>, pos: u32| {
        let gid = *group_id;
        *group_id += 1;
        let child = match name {
            Some(n) => string_mhod(mhod::TITLE, n, utf8),
            None => position_mhod(pos),
        };
        let mut b = vec![0u8; MHIP_LEN];
        put_bytes(&mut b, 0, b"mhip");
        put_u32(&mut b, 4, MHIP_LEN as u32);
        put_u32(&mut b, 8, (MHIP_LEN + child.len()) as u32);
        put_u32(&mut b, 0x0C, 1);
        put_u8(&mut b, 0x10, if group_header { 1 } else { 0 });
        put_u32(&mut b, 0x14, gid);
        put_u32(&mut b, 0x18, track_id);
        put_u32(&mut b, 0x1C, added);
        put_u32(&mut b, 0x20, group_ref);
        b.extend_from_slice(&child);
        mhips.push(b);
        gid
    };
    if grouped {
        // Podcast list grouped by album (show): a header item per show, then
        // its episodes pointing back at the header (spec 04 §7.2 [I]).
        let mut groups: Vec<(String, Vec<PlaylistItem>)> = Vec::new();
        for it in &p.items {
            let show = db.track(it.track_id).and_then(|t| t.album()).unwrap_or("").to_string();
            match groups.iter_mut().find(|g| g.0 == show) {
                Some(g) => g.1.push(*it),
                None => groups.push((show, vec![*it])),
            }
        }
        let mut pos = 0;
        for (show, items) in groups {
            let hdr = push_item(0, 0, true, 0, Some(&show), 0);
            for it in items {
                push_item(it.track_id, it.added, false, hdr, None, pos);
                pos += 1;
            }
        }
    } else {
        for (i, it) in p.items.iter().enumerate() {
            push_item(it.track_id, it.added, false, 0, None, i as u32);
        }
    }
    let body: Vec<u8> = mhods.iter().chain(mhips.iter()).flatten().copied().collect();
    let mut h = p.raw_header.clone();
    if h.len() < MHYP_LEN {
        h.resize(MHYP_LEN, 0);
    }
    let hl = h.len();
    put_bytes(&mut h, 0, b"mhyp");
    put_u32(&mut h, 4, hl as u32);
    put_u32(&mut h, 8, (hl + body.len()) as u32);
    put_u32(&mut h, 0x0C, mhods.len() as u32);
    put_u32(&mut h, 0x10, mhips.len() as u32);
    put_u8(&mut h, 0x14, p.master as u8);
    put_u32(&mut h, 0x18, p.created);
    put_u64(&mut h, 0x1C, p.dbid);
    put_u8(&mut h, 0x2A, p.podcast as u8);
    put_u32(&mut h, 0x2C, p.sort_order);
    put_u64(&mut h, 0x30, p.parent_id);
    put_u32(&mut h, 0x58, p.modified);
    h.extend_from_slice(&body);
    h
}

#[cfg(test)]
mod robustness_tests {
    use super::*;

    fn seed() -> Vec<u8> {
        let mut db = DeviceDb::new("x");
        for i in 0..5 {
            let mut t = Track::default();
            t.set(mhod::TITLE, format!("Song {i}"));
            t.set(mhod::LOCATION, format!(":iPod_Control:Music:F00:A{i}.mp3"));
            db.add_track(t);
        }
        let mut pl = Playlist::new("pl", 7);
        pl.items.push(PlaylistItem { track_id: db.tracks[0].id, added: 0 });
        db.playlists.push(pl);
        db.serialize(&WriteOptions::default())
    }

    /// Audit F6: an mhsd whose total length runs past the file is a format
    /// error, not a slice panic.
    #[test]
    fn mhsd_total_length_is_validated() {
        let mut b = seed();
        let off = b.windows(4).position(|w| w == b"mhsd").unwrap();
        b[off + 8..off + 12].copy_from_slice(&0x7fff_fff0u32.to_le_bytes());
        b[off + 12..off + 16].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(DeviceDb::parse(&b), Err(Error::Format(_))));
        // Total shorter than the header (no forward progress) is rejected too.
        let mut b = seed();
        let off = b.windows(4).position(|w| w == b"mhsd").unwrap();
        b[off + 8..off + 12].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(DeviceDb::parse(&b), Err(Error::Format(_))));
    }

    /// Deterministic mutation fuzz (the audit ran 300k iterations of the same
    /// mutator; a smaller run keeps the test fast): no panics.
    #[test]
    fn mutated_databases_never_panic() {
        let seed = seed();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        for _ in 0..20_000 {
            let mut b = seed.clone();
            for _ in 0..1 + rnd(7) {
                if b.is_empty() {
                    break;
                }
                let i = rnd(b.len());
                match rnd(4) {
                    0 => b[i] = rnd(256) as u8,
                    1 => {
                        let v = [0u32, 1, 0xFFFF_FFFF, 0x7FFF_FFFF, 12, rnd(usize::MAX) as u32][rnd(6)];
                        let i = i & !3;
                        if i + 4 <= b.len() {
                            b[i..i + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                    2 => b.truncate(i),
                    _ => b[i] ^= 0x80,
                }
            }
            let r = std::panic::catch_unwind(|| {
                let _ = DeviceDb::parse(&b);
            });
            assert!(r.is_ok(), "panic on mutated input {:02x?}", &b[..b.len().min(64)]);
        }
    }
}
