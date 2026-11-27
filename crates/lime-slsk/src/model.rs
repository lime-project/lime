//! Data model shared by the codec and the client: files, folders, search
//! responses, user info.

use crate::error::ProtoError;
use crate::wire::{decode_string, prealloc, Meter, Reader, Writer};

/// Push onto a vector of untrusted length, charging any capacity growth to
/// `meter` before it is allocated.
pub(crate) fn push_metered<T>(v: &mut Vec<T>, item: T, meter: &mut Meter) -> Result<(), ProtoError> {
    if v.len() == v.capacity() {
        let cap = v.capacity();
        let new_cap = cap.saturating_mul(2).max(4);
        meter.charge((new_cap - cap).saturating_mul(std::mem::size_of::<T>()))?;
        v.reserve_exact(new_cap - v.len());
    }
    v.push(item);
    Ok(())
}

/// A vector for `n` untrusted items: capacity capped (see [`prealloc`]) and
/// charged to `meter`.
pub(crate) fn vec_metered<T>(n: usize, meter: &mut Meter) -> Result<Vec<T>, ProtoError> {
    let cap = prealloc(n);
    meter.charge(cap.saturating_mul(std::mem::size_of::<T>()))?;
    Ok(Vec::with_capacity(cap))
}

/// A length-prefixed string, its allocation charged to `meter` first.
pub(crate) fn string_metered(r: &mut Reader, meter: &mut Meter) -> Result<String, ProtoError> {
    let b = r.bytes()?;
    // Latin-1 fallback: up to two UTF-8 bytes per input byte.
    let cost = if std::str::from_utf8(b).is_ok() { b.len() } else { b.len().saturating_mul(2) };
    meter.charge(cost)?;
    Ok(decode_string(b))
}

/// File attribute codes as used in search results and file lists.
pub mod attr {
    pub const BITRATE: u32 = 0;
    pub const DURATION: u32 = 1;
    pub const VBR: u32 = 2;
    pub const ENCODER: u32 = 3;
    pub const SAMPLE_RATE: u32 = 4;
    pub const BIT_DEPTH: u32 = 5;
}

/// A file as described by a peer (search result, folder contents, share list).
///
/// In search results `path` is the full (virtual) path with `\` separators;
/// in folder listings it is just the file name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    /// Deprecated by the protocol; usually empty. Use [`FileEntry::ext`].
    pub extension: String,
    pub attrs: Vec<(u32, u32)>,
}

impl FileEntry {
    pub fn attr(&self, code: u32) -> Option<u32> {
        self.attrs.iter().find(|(c, _)| *c == code).map(|(_, v)| *v)
    }
    pub fn bitrate(&self) -> Option<u32> {
        self.attr(attr::BITRATE)
    }
    pub fn duration(&self) -> Option<u32> {
        self.attr(attr::DURATION)
    }
    pub fn vbr(&self) -> Option<bool> {
        self.attr(attr::VBR).map(|v| v != 0)
    }
    pub fn sample_rate(&self) -> Option<u32> {
        self.attr(attr::SAMPLE_RATE)
    }
    pub fn bit_depth(&self) -> Option<u32> {
        self.attr(attr::BIT_DEPTH)
    }
    /// Base name (after the last `\` or `/`).
    pub fn file_name(&self) -> &str {
        base_name(&self.path)
    }
    /// Directory part of `path` (empty if none).
    pub fn dir(&self) -> &str {
        match self.path.rfind(['\\', '/']) {
            Some(i) => &self.path[..i],
            None => "",
        }
    }
    /// Lower-case extension derived from the file name.
    pub fn ext(&self) -> String {
        let name = self.file_name();
        match name.rfind('.') {
            Some(i) if i + 1 < name.len() => name[i + 1..].to_ascii_lowercase(),
            _ => self.extension.to_ascii_lowercase(),
        }
    }

    pub(crate) fn encode(&self, w: &mut Writer) {
        w.u8(1)
            .str(&self.path)
            .u64(self.size)
            .str(&self.extension)
            .u32(self.attrs.len() as u32);
        for (c, v) in &self.attrs {
            w.u32(*c).u32(*v);
        }
    }

    #[cfg(test)]
    pub(crate) fn decode(r: &mut Reader) -> Result<Self, ProtoError> {
        Self::decode_metered(r, &mut Meter::unlimited())
    }

    pub(crate) fn decode_metered(r: &mut Reader, m: &mut Meter) -> Result<Self, ProtoError> {
        let code = r.u8()?;
        if code == 0 {
            return Err(ProtoError::Invalid("file entry code 0".into()));
        }
        let path = string_metered(r, m)?;
        let size = r.u64()?;
        let extension = string_metered(r, m)?;
        let n = r.count(8)?;
        let mut attrs = vec_metered(n, m)?;
        for _ in 0..n {
            push_metered(&mut attrs, (r.u32()?, r.u32()?), m)?;
        }
        Ok(Self {
            path,
            size,
            extension,
            attrs,
        })
    }
}

/// Base name of a Soulseek path (either separator).
pub fn base_name(path: &str) -> &str {
    match path.rfind(['\\', '/']) {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

pub(crate) fn encode_files(w: &mut Writer, files: &[FileEntry]) {
    w.u32(files.len() as u32);
    for f in files {
        f.encode(w);
    }
}

/// Decode a file list. Memory for the entries is charged to `m` as they
/// decode; the count only bounds the loop (an entry needs at least 21
/// encoded bytes but ~80 in memory, so it must never size an allocation).
pub(crate) fn decode_files(r: &mut Reader, m: &mut Meter) -> Result<Vec<FileEntry>, ProtoError> {
    // Minimum encoded file entry: 1 + 4 + 8 + 4 + 4 = 21 bytes.
    let n = r.count(21)?;
    let mut v = vec_metered(n, m)?;
    for _ in 0..n {
        let f = FileEntry::decode_metered(r, m)?;
        push_metered(&mut v, f, m)?;
    }
    Ok(v)
}

/// A directory with its files (file `path`s are base names).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Folder {
    pub path: String,
    pub files: Vec<FileEntry>,
}

impl Folder {
    /// Full remote path of a file in this folder.
    pub fn file_path(&self, f: &FileEntry) -> String {
        if f.path.contains('\\') || self.path.is_empty() {
            f.path.clone()
        } else {
            format!("{}\\{}", self.path.trim_end_matches('\\'), f.path)
        }
    }
}

pub(crate) fn encode_folders(w: &mut Writer, folders: &[Folder]) {
    w.u32(folders.len() as u32);
    for d in folders {
        w.str(&d.path);
        encode_files(w, &d.files);
    }
}

pub(crate) fn decode_folders(r: &mut Reader, m: &mut Meter) -> Result<Vec<Folder>, ProtoError> {
    let n = r.count(8)?;
    let mut v = vec_metered(n, m)?;
    for _ in 0..n {
        let path = string_metered(r, m)?;
        let files = decode_files(r, m)?;
        push_metered(&mut v, Folder { path, files }, m)?;
    }
    Ok(v)
}

/// Peer connection type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnType {
    /// Peer messages.
    Peer,
    /// File transfer.
    File,
    /// Distributed network.
    Distributed,
}

impl ConnType {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnType::Peer => "P",
            ConnType::File => "F",
            ConnType::Distributed => "D",
        }
    }
    pub fn parse(s: &str) -> Result<Self, ProtoError> {
        match s {
            "P" => Ok(ConnType::Peer),
            "F" => Ok(ConnType::File),
            "D" => Ok(ConnType::Distributed),
            o => Err(ProtoError::Invalid(format!(
                "unknown connection type {o:?}"
            ))),
        }
    }
}

/// Online status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserStatus {
    Offline,
    Away,
    Online,
}

impl UserStatus {
    pub fn code(self) -> u32 {
        match self {
            UserStatus::Offline => 0,
            UserStatus::Away => 1,
            UserStatus::Online => 2,
        }
    }
    pub fn from_code(c: u32) -> Self {
        match c {
            1 => UserStatus::Away,
            2 => UserStatus::Online,
            _ => UserStatus::Offline,
        }
    }
}

/// Transfer direction in `TransferRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// The sender wants to download from the receiver (legacy).
    Download,
    /// The sender is about to upload to the receiver.
    Upload,
}

impl Direction {
    pub fn code(self) -> u32 {
        match self {
            Direction::Download => 0,
            Direction::Upload => 1,
        }
    }
}

/// A search response from one peer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchResponse {
    pub username: String,
    pub token: u32,
    pub files: Vec<FileEntry>,
    pub free_slot: bool,
    /// Average upload speed, bytes/s.
    pub avg_speed: u32,
    pub queue_length: u32,
    /// Results the peer only shares with buddies (usually not downloadable).
    pub private_files: Vec<FileEntry>,
}

/// User info (`UserInfoResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserInfo {
    pub description: String,
    pub picture: Option<Vec<u8>>,
    pub upload_slots: u32,
    pub queue_size: u32,
    pub slots_free: bool,
    pub upload_permission: Option<u32>,
}

/// Aggregate share stats of a user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UserStats {
    pub avg_speed: u32,
    pub upload_num: u32,
    pub files: u32,
    pub dirs: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_entry_helpers() {
        let f = FileEntry {
            path: "@@music\\Artist\\Album\\01 - Song.FLAC".into(),
            size: 10,
            extension: String::new(),
            attrs: vec![
                (attr::DURATION, 200),
                (attr::SAMPLE_RATE, 44100),
                (attr::BIT_DEPTH, 16),
            ],
        };
        assert_eq!(f.file_name(), "01 - Song.FLAC");
        assert_eq!(f.dir(), "@@music\\Artist\\Album");
        assert_eq!(f.ext(), "flac");
        assert_eq!(f.duration(), Some(200));
        assert_eq!(f.bitrate(), None);
        assert_eq!(f.bit_depth(), Some(16));
    }

    #[test]
    fn file_entry_golden() {
        let f = FileEntry {
            path: "a".into(),
            size: 3,
            extension: String::new(),
            attrs: vec![(0, 320)],
        };
        let mut w = Writer::new();
        f.encode(&mut w);
        let b = w.into_inner();
        #[rustfmt::skip]
        let want = vec![
            1,
            1, 0, 0, 0, b'a',
            3, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0,
            1, 0, 0, 0,
            0, 0, 0, 0, 0x40, 0x01, 0, 0,
        ];
        assert_eq!(b, want);
        assert_eq!(FileEntry::decode(&mut Reader::new(&b)).unwrap(), f);
        let mut bad = b.clone();
        bad[0] = 0;
        assert!(FileEntry::decode(&mut Reader::new(&bad)).is_err());
    }

    /// N-1: a huge claimed count must not size an allocation, and decoded
    /// memory is charged to the meter as items appear.
    #[test]
    fn untrusted_counts_do_not_presize() {
        // 1M "empty" folders claimed, 8 bytes each encoded (zeros).
        let n = 1_000_000u32;
        let mut raw = n.to_le_bytes().to_vec();
        raw.resize(4 + n as usize * 8, 0);
        let mut m = Meter::new(64 * 1024);
        let r = decode_folders(&mut Reader::new(&raw), &mut m);
        assert!(r.is_err(), "meter must stop the decode");
        assert!(m.used() <= 64 * 1024);
        // The same data decodes with enough allowance.
        let mut m = Meter::unlimited();
        assert_eq!(decode_folders(&mut Reader::new(&raw), &mut m).unwrap().len(), n as usize);
    }
}
