//! Drive abstraction.
//!
//! Everything the engine needs from an optical drive. The real Windows
//! implementation lives in [`crate::win`]; [`crate::sim::SimulatedDrive`]
//! implements the same trait for tests.

use serde::{Deserialize, Serialize};

use crate::toc::{from_bcd, to_bcd, Toc, BYTES_PER_SECTOR, C2_BYTES_PER_SECTOR, LEAD_IN_FRAMES};

/// Errors reported by a drive.
#[derive(Debug, thiserror::Error)]
pub enum DriveError {
    #[error("no disc in drive")]
    NoDisc,
    #[error("sector {lba} unreadable")]
    Unreadable { lba: i32 },
    #[error("LBA {0} outside the readable area")]
    OutOfRange(i32),
    #[error("not supported by this drive: {0}")]
    Unsupported(&'static str),
    #[error("SCSI check condition: sense key {key:#x}, ASC {asc:#04x}, ASCQ {ascq:#04x}")]
    Sense { key: u8, asc: u8, ascq: u8 },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Identity of a drive (from INQUIRY).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveInfo {
    pub vendor: String,
    pub product: String,
    pub revision: String,
    /// OS path, e.g. `\\.\E:`.
    pub path: String,
}

impl DriveInfo {
    /// `VENDOR - PRODUCT`, the naming used by AccurateRip's drive table.
    pub fn display_name(&self) -> String {
        format!("{} - {}", self.vendor.trim(), self.product.trim())
    }
}

/// Feature bits reported by the drive (MODE SENSE page 0x2A).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveCapabilities {
    pub cdda_supported: bool,
    pub accurate_stream: bool,
    pub c2_pointers: bool,
    pub isrc: bool,
    pub upc: bool,
    /// Drive buffer size in KiB, if reported.
    pub buffer_kib: Option<u32>,
    /// Maximum read speed in kB/s (MODE SENSE 2Ah bytes 8-9; obsolete in
    /// MMC-3+ but still reported by most drives). 1x = 176.4 kB/s.
    #[serde(default)]
    pub max_read_kbs: Option<u16>,
    /// Current read speed in kB/s, if reported.
    #[serde(default)]
    pub current_read_kbs: Option<u16>,
}

impl DriveCapabilities {
    /// Maximum read speed as a multiple of 1x (176.4 kB/s).
    pub fn max_read_speed_x(&self) -> Option<f64> {
        self.max_read_kbs.filter(|&k| k > 0).map(|k| k as f64 / 176.4)
    }
}

/// MMC feature codes reported by GET CONFIGURATION that matter for ripping.
pub mod feature {
    /// Removable medium (eject, lock).
    pub const REMOVABLE_MEDIUM: u16 = 0x0003;
    /// Multi-read (CD-R/RW reading).
    pub const MULTI_READ: u16 = 0x001D;
    /// CD Read (READ CD; descriptor carries C2 / CD-Text flags).
    pub const CD_READ: u16 = 0x001E;
    /// Power management.
    pub const POWER_MANAGEMENT: u16 = 0x0100;
    /// Real-time streaming (SET STREAMING / GET PERFORMANCE).
    pub const REAL_TIME_STREAMING: u16 = 0x0107;
}

/// Result of GET CONFIGURATION (feature list).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveFeatures {
    /// Current profile (0x0008 = CD-ROM, 0x0009 = CD-R, 0x000A = CD-RW ...).
    pub current_profile: u16,
    /// All feature codes the drive lists.
    pub codes: Vec<u16>,
    /// CD Read feature: C2 error pointers supported.
    pub cd_read_c2: bool,
    /// CD Read feature: CD-Text supported.
    pub cd_read_cd_text: bool,
}

impl DriveFeatures {
    pub fn has(&self, code: u16) -> bool {
        self.codes.contains(&code)
    }

    /// Parse a GET CONFIGURATION response (8-byte header + descriptors).
    pub fn parse(buf: &[u8]) -> DriveFeatures {
        let mut f = DriveFeatures::default();
        if buf.len() < 8 {
            return f;
        }
        let total = (u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize + 4).min(buf.len());
        f.current_profile = u16::from_be_bytes([buf[6], buf[7]]);
        let mut p = 8;
        while p + 4 <= total {
            let code = u16::from_be_bytes([buf[p], buf[p + 1]]);
            let len = buf[p + 3] as usize;
            let data = &buf[(p + 4).min(total)..(p + 4 + len).min(total)];
            if code == feature::CD_READ {
                if let Some(&b) = data.first() {
                    f.cd_read_c2 = b & 0x02 != 0;
                    f.cd_read_cd_text = b & 0x01 != 0;
                }
            }
            f.codes.push(code);
            p += 4 + len;
        }
        f
    }
}

/// Result of an audio read: `count × 2352` bytes, plus `count × 294` C2
/// bytes when C2 was requested and the drive supplied them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioRead {
    pub data: Vec<u8>,
    pub c2: Option<Vec<u8>>,
}

impl AudioRead {
    pub fn sectors(&self) -> usize {
        self.data.len() / BYTES_PER_SECTOR
    }
    pub fn sector(&self, i: usize) -> &[u8] {
        &self.data[i * BYTES_PER_SECTOR..(i + 1) * BYTES_PER_SECTOR]
    }
    /// Whether sector `i` has any C2 error bit set (false when no C2 data).
    pub fn sector_c2_flagged(&self, i: usize) -> bool {
        self.c2.as_ref().is_some_and(|c2| {
            c2[i * C2_BYTES_PER_SECTOR..(i + 1) * C2_BYTES_PER_SECTOR]
                .iter()
                .any(|&b| b != 0)
        })
    }
}

/// Requested read speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadSpeed {
    Max,
    /// Kilobytes per second (1× = 176).
    KBytesPerSec(u16),
}

impl ReadSpeed {
    pub fn times(x: u16) -> ReadSpeed {
        ReadSpeed::KBytesPerSec((x as u32 * 1764 / 10).min(0xFFFE) as u16)
    }
}

/// Abstraction over an optical drive.
pub trait CdDrive {
    fn info(&self) -> DriveInfo;
    fn capabilities(&mut self) -> Result<DriveCapabilities, DriveError> {
        Ok(DriveCapabilities::default())
    }
    fn read_toc(&mut self) -> Result<Toc, DriveError>;
    /// Read `count` raw audio sectors starting at `lba` (READ CD, CD-DA,
    /// user data; with C2 error pointers when `with_c2`). The data is *not*
    /// offset-corrected.
    fn read_audio(&mut self, lba: i32, count: u32, with_c2: bool) -> Result<AudioRead, DriveError>;
    /// Raw 12-byte Q sub-channel (10 data bytes + 2 CRC bytes, as recorded) of
    /// the sector at `lba`. Use [`QFrame::decode`] to interpret it.
    fn read_q(&mut self, lba: i32) -> Result<[u8; 12], DriveError>;
    /// Media catalogue number (UPC/EAN), if the disc carries one.
    fn read_mcn(&mut self) -> Result<Option<String>, DriveError>;
    /// ISRC of a track, if present.
    fn read_isrc(&mut self, track: u8) -> Result<Option<String>, DriveError>;
    /// Raw CD-Text packs (18 bytes each, without the READ TOC header).
    fn read_cd_text(&mut self) -> Result<Option<Vec<u8>>, DriveError> {
        Ok(None)
    }
    /// Force the drive to drop cached data around `lba` (READ(10) FUA with
    /// transfer length 0).
    fn flush_cache(&mut self, lba: i32) -> Result<(), DriveError>;
    fn set_read_speed(&mut self, speed: ReadSpeed) -> Result<(), DriveError>;
    fn lock_tray(&mut self, _lock: bool) -> Result<(), DriveError> {
        Ok(())
    }
    fn eject(&mut self) -> Result<(), DriveError>;
    /// GET CONFIGURATION feature list (`Unsupported` when not implemented).
    fn features(&mut self) -> Result<DriveFeatures, DriveError> {
        Err(DriveError::Unsupported("GET CONFIGURATION"))
    }
    /// TEST UNIT READY: `Ok(true)` when a disc is loaded and ready,
    /// `Ok(false)` for no medium / becoming ready. The default reads the TOC.
    fn media_ready(&mut self) -> Result<bool, DriveError> {
        match self.read_toc() {
            Ok(_) => Ok(true),
            Err(DriveError::NoDisc) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

impl<T: CdDrive + ?Sized> CdDrive for &mut T {
    fn info(&self) -> DriveInfo {
        (**self).info()
    }
    fn capabilities(&mut self) -> Result<DriveCapabilities, DriveError> {
        (**self).capabilities()
    }
    fn read_toc(&mut self) -> Result<Toc, DriveError> {
        (**self).read_toc()
    }
    fn read_audio(&mut self, lba: i32, count: u32, with_c2: bool) -> Result<AudioRead, DriveError> {
        (**self).read_audio(lba, count, with_c2)
    }
    fn read_q(&mut self, lba: i32) -> Result<[u8; 12], DriveError> {
        (**self).read_q(lba)
    }
    fn read_mcn(&mut self) -> Result<Option<String>, DriveError> {
        (**self).read_mcn()
    }
    fn read_isrc(&mut self, track: u8) -> Result<Option<String>, DriveError> {
        (**self).read_isrc(track)
    }
    fn read_cd_text(&mut self) -> Result<Option<Vec<u8>>, DriveError> {
        (**self).read_cd_text()
    }
    fn flush_cache(&mut self, lba: i32) -> Result<(), DriveError> {
        (**self).flush_cache(lba)
    }
    fn set_read_speed(&mut self, speed: ReadSpeed) -> Result<(), DriveError> {
        (**self).set_read_speed(speed)
    }
    fn lock_tray(&mut self, lock: bool) -> Result<(), DriveError> {
        (**self).lock_tray(lock)
    }
    fn eject(&mut self) -> Result<(), DriveError> {
        (**self).eject()
    }
    fn features(&mut self) -> Result<DriveFeatures, DriveError> {
        (**self).features()
    }
    fn media_ready(&mut self) -> Result<bool, DriveError> {
        (**self).media_ready()
    }
}

/// Decoded Q sub-channel frame of any of the three standard modes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QData {
    /// Mode 1: position.
    Position(QFrame),
    /// Mode 2: media catalogue number (13 digits).
    Mcn { control: u8, mcn: String },
    /// Mode 3: ISRC of the current track (12 characters).
    Isrc { control: u8, isrc: String },
}

fn nibble(raw: &[u8], first_byte: usize, i: usize) -> u8 {
    let b = raw[first_byte + i / 2];
    if i % 2 == 0 {
        b >> 4
    } else {
        b & 0x0F
    }
}

impl QData {
    /// Control nibble (bit 0 = pre-emphasis, bit 1 = copy permitted,
    /// bit 2 = data, bit 3 = four channel).
    pub fn control(&self) -> u8 {
        match self {
            QData::Position(q) => q.control,
            QData::Mcn { control, .. } | QData::Isrc { control, .. } => *control,
        }
    }

    /// Decode a raw 12-byte Q frame; `None` on CRC failure or unknown mode.
    pub fn decode(raw: &[u8; 12]) -> Option<QData> {
        let crc = !q_crc16(&raw[..10]);
        if crc != u16::from_be_bytes([raw[10], raw[11]]) {
            return None;
        }
        let control = raw[0] >> 4;
        match raw[0] & 0x0F {
            1 => QFrame::decode(raw).map(QData::Position),
            2 => {
                // 13 BCD digits from byte 1 (the 14th nibble is zero).
                let mut mcn = String::with_capacity(13);
                for i in 0..13 {
                    let d = nibble(raw, 1, i);
                    if d > 9 {
                        return None;
                    }
                    mcn.push((b'0' + d) as char);
                }
                Some(QData::Mcn { control, mcn })
            }
            3 => {
                // Five 6-bit characters (country + owner code) in bytes 1-4,
                // then seven BCD digits (year + serial) from byte 5.
                let bits = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) >> 2;
                let mut isrc = String::with_capacity(12);
                for i in 0..5 {
                    let c = ((bits >> (24 - 6 * i)) & 0x3F) as u8;
                    let ch = match c {
                        0..=9 => b'0' + c,
                        0x11..=0x2A => b'A' + (c - 0x11),
                        _ => return None,
                    };
                    isrc.push(ch as char);
                }
                for i in 0..7 {
                    let d = nibble(raw, 5, i);
                    if d > 9 {
                        return None;
                    }
                    isrc.push((b'0' + d) as char);
                }
                Some(QData::Isrc { control, isrc })
            }
            _ => None,
        }
    }

    fn seal(mut q: [u8; 12], aframe: u8) -> [u8; 12] {
        q[9] = to_bcd(aframe % 75);
        let crc = !q_crc16(&q[..10]);
        q[10..12].copy_from_slice(&crc.to_be_bytes());
        q
    }

    /// Encode a mode-2 (MCN) frame with valid CRC (`mcn` = 13 digits).
    pub fn encode_mcn(control: u8, mcn: &str, aframe: u8) -> [u8; 12] {
        let mut q = [0u8; 12];
        q[0] = (control << 4) | 2;
        let d: Vec<u8> = mcn.bytes().map(|b| b.wrapping_sub(b'0') & 0x0F).collect();
        for i in 0..13 {
            let v = d.get(i).copied().unwrap_or(0);
            q[1 + i / 2] |= if i % 2 == 0 { v << 4 } else { v };
        }
        Self::seal(q, aframe)
    }

    /// Encode a mode-3 (ISRC) frame with valid CRC.
    pub fn encode_isrc(control: u8, isrc: &str, aframe: u8) -> [u8; 12] {
        let mut q = [0u8; 12];
        q[0] = (control << 4) | 3;
        let b = isrc.as_bytes();
        let mut bits: u32 = 0;
        for i in 0..5 {
            let c = b.get(i).copied().unwrap_or(b'0').to_ascii_uppercase();
            let v = if c.is_ascii_digit() { c - b'0' } else { c.wrapping_sub(b'A').wrapping_add(0x11) };
            bits = (bits << 6) | (v as u32 & 0x3F);
        }
        q[1..5].copy_from_slice(&(bits << 2).to_be_bytes());
        for i in 0..7 {
            let v = b.get(5 + i).map(|c| c.wrapping_sub(b'0') & 0x0F).unwrap_or(0);
            q[5 + i / 2] |= if i % 2 == 0 { v << 4 } else { v };
        }
        Self::seal(q, aframe)
    }
}

/// CRC-16/CCITT (poly 0x1021, init 0) as used by the Q sub-channel; the
/// recorded value is the bitwise inverse.
pub fn q_crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// Decoded mode-1 (position) Q frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QFrame {
    pub control: u8,
    pub track: u8,
    pub index: u8,
    /// Relative time in frames as recorded (counts down inside a pre-gap).
    pub relative: i32,
    /// Absolute time in frames (LBA + 150).
    pub absolute: i32,
}

impl QFrame {
    /// Decode a raw Q frame; `None` on CRC failure, non-position ADR or
    /// malformed BCD.
    pub fn decode(raw: &[u8; 12]) -> Option<QFrame> {
        let crc = !q_crc16(&raw[..10]);
        if crc != u16::from_be_bytes([raw[10], raw[11]]) {
            return None;
        }
        if raw[0] & 0x0F != 1 {
            return None;
        }
        let msf = |m: u8, s: u8, f: u8| -> Option<i32> {
            Some((from_bcd(m)? as i32 * 60 + from_bcd(s)? as i32) * 75 + from_bcd(f)? as i32)
        };
        Some(QFrame {
            control: raw[0] >> 4,
            track: from_bcd(raw[1])?,
            index: from_bcd(raw[2])?,
            relative: msf(raw[3], raw[4], raw[5])?,
            absolute: msf(raw[7], raw[8], raw[9])?,
        })
    }

    /// Encode as a raw mode-1 Q frame with valid CRC.
    pub fn encode(&self) -> [u8; 12] {
        let msf = |f: i32| -> [u8; 3] {
            let f = f.max(0);
            [to_bcd((f / 4500) as u8), to_bcd((f / 75 % 60) as u8), to_bcd((f % 75) as u8)]
        };
        let r = msf(self.relative);
        let a = msf(self.absolute);
        let mut q = [0u8; 12];
        q[0] = (self.control << 4) | 1;
        q[1] = to_bcd(self.track);
        q[2] = to_bcd(self.index);
        q[3..6].copy_from_slice(&r);
        q[7..10].copy_from_slice(&a);
        let crc = !q_crc16(&q[..10]);
        q[10..12].copy_from_slice(&crc.to_be_bytes());
        q
    }

    /// LBA of this frame according to its absolute time.
    pub fn lba(&self) -> i32 {
        self.absolute - LEAD_IN_FRAMES
    }
}

/// Extract the 12 Q bytes from 96 bytes of raw interleaved P-W sub-channel
/// (bit 6 of each byte is the Q bit).
pub fn q_from_raw_pw(pw: &[u8]) -> [u8; 12] {
    let mut q = [0u8; 12];
    for (i, &b) in pw.iter().take(96).enumerate() {
        if b & 0x40 != 0 {
            q[i / 8] |= 0x80 >> (i % 8);
        }
    }
    q
}

/// Valid ISRC: 12 chars, `[A-Z0-9]`, not all zeros.
pub fn valid_isrc(s: &str) -> bool {
    s.len() == 12
        && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && s.bytes().any(|b| b != b'0')
}

/// Valid MCN/UPC: 13 digits, not all zeros.
pub fn valid_mcn(s: &str) -> bool {
    s.len() == 13 && s.bytes().all(|b| b.is_ascii_digit()) && s.bytes().any(|b| b != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_roundtrip_and_crc() {
        let q = QFrame { control: 0, track: 3, index: 0, relative: 140, absolute: 20_150 };
        let raw = q.encode();
        assert_eq!(QFrame::decode(&raw), Some(q));
        let mut bad = raw;
        bad[4] ^= 0x01;
        assert_eq!(QFrame::decode(&bad), None);
        assert_eq!(q.lba(), 20_000);
    }

    #[test]
    fn raw_pw_deinterleave() {
        let q = QFrame { control: 2, track: 12, index: 1, relative: 5, absolute: 9999 }.encode();
        let mut pw = [0u8; 96];
        for i in 0..96 {
            if q[i / 8] & (0x80 >> (i % 8)) != 0 {
                pw[i] |= 0x40;
            }
            pw[i] |= 0x80; // P bit noise must be ignored
        }
        assert_eq!(q_from_raw_pw(&pw), q);
    }

    #[test]
    fn mode2_mode3_roundtrip() {
        let m = QData::encode_mcn(0, "0724384260927", 12);
        assert_eq!(QData::decode(&m), Some(QData::Mcn { control: 0, mcn: "0724384260927".into() }));
        let i = QData::encode_isrc(1, "USRC17607839", 3);
        assert_eq!(QData::decode(&i), Some(QData::Isrc { control: 1, isrc: "USRC17607839".into() }));
        assert_eq!(QData::decode(&i).unwrap().control() & 1, 1, "pre-emphasis bit");
        let p = QFrame { control: 1, track: 2, index: 1, relative: 0, absolute: 300 }.encode();
        assert!(matches!(QData::decode(&p), Some(QData::Position(_))));
        assert_eq!(QFrame::decode(&i), None, "position decoder ignores mode 3");
    }

    #[test]
    fn get_configuration_parse() {
        // Header, profile 0x0008; CD Read with C2 + CD-Text; real-time streaming.
        let mut b = vec![0, 0, 0, 0, 0, 0, 0x00, 0x08];
        b.extend_from_slice(&[0x00, 0x1E, 0x09, 0x04, 0x03, 0, 0, 0]);
        b.extend_from_slice(&[0x01, 0x07, 0x09, 0x04, 0x1F, 0, 0, 0]);
        let len = (b.len() - 4) as u32;
        b[..4].copy_from_slice(&len.to_be_bytes());
        let f = DriveFeatures::parse(&b);
        assert_eq!(f.current_profile, 8);
        assert!(f.has(feature::CD_READ) && f.has(feature::REAL_TIME_STREAMING));
        assert!(f.cd_read_c2 && f.cd_read_cd_text);
    }

    #[test]
    fn isrc_mcn_validation() {
        assert!(valid_isrc("USRC17607839"));
        assert!(!valid_isrc("000000000000"));
        assert!(!valid_isrc("usrc17607839"));
        assert!(valid_mcn("0724384260927"));
        assert!(!valid_mcn("0000000000000"));
    }
}
