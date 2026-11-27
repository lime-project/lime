//! Little helpers for fixed-offset binary records.
//!
//! Readers are tolerant: reading past the end of a slice yields zero, which
//! mirrors the "copy min(header_len, known), zero-fill the rest" rule (spec 04
//! §3.1) without bounds juggling at every call site.

pub(crate) fn u8_at(b: &[u8], off: usize) -> u8 {
    b.get(off).copied().unwrap_or(0)
}

pub(crate) fn u16_at(b: &[u8], off: usize) -> u16 {
    match b.get(off..off + 2) {
        Some(s) => u16::from_le_bytes([s[0], s[1]]),
        None => 0,
    }
}

pub(crate) fn u32_at(b: &[u8], off: usize) -> u32 {
    match b.get(off..off + 4) {
        Some(s) => u32::from_le_bytes([s[0], s[1], s[2], s[3]]),
        None => 0,
    }
}

pub(crate) fn u64_at(b: &[u8], off: usize) -> u64 {
    match b.get(off..off + 8) {
        Some(s) => u64::from_le_bytes(s.try_into().unwrap()),
        None => 0,
    }
}

pub(crate) fn magic_at(b: &[u8], off: usize) -> [u8; 4] {
    match b.get(off..off + 4) {
        Some(s) => [s[0], s[1], s[2], s[3]],
        None => [0; 4],
    }
}

/// Grow `b` with zeros so that `len` bytes are addressable.
fn ensure(b: &mut Vec<u8>, len: usize) {
    if b.len() < len {
        b.resize(len, 0);
    }
}

pub(crate) fn put_u8(b: &mut Vec<u8>, off: usize, v: u8) {
    ensure(b, off + 1);
    b[off] = v;
}

pub(crate) fn put_u16(b: &mut Vec<u8>, off: usize, v: u16) {
    ensure(b, off + 2);
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

pub(crate) fn put_u32(b: &mut Vec<u8>, off: usize, v: u32) {
    ensure(b, off + 4);
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

pub(crate) fn put_u64(b: &mut Vec<u8>, off: usize, v: u64) {
    ensure(b, off + 8);
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

pub(crate) fn put_bytes(b: &mut Vec<u8>, off: usize, v: &[u8]) {
    ensure(b, off + v.len());
    b[off..off + v.len()].copy_from_slice(v);
}

/// Big-endian 24-bit store (old shuffle database).
pub(crate) fn put_u24_be(b: &mut Vec<u8>, off: usize, v: u32) {
    ensure(b, off + 3);
    b[off] = (v >> 16) as u8;
    b[off + 1] = (v >> 8) as u8;
    b[off + 2] = v as u8;
}

pub(crate) fn u24_be_at(b: &[u8], off: usize) -> u32 {
    match b.get(off..off + 3) {
        Some(s) => (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32,
        None => 0,
    }
}

pub(crate) fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

pub(crate) fn from_utf16le(b: &[u8]) -> String {
    let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units)
}

/// Seconds between 1904-01-01 (Mac epoch) and 1970-01-01 (Unix epoch).
pub const MAC_EPOCH_OFFSET: i64 = 2_082_844_800;

/// Unix seconds (UTC) → device Mac-epoch timestamp in device local time
/// (`tz_offset_secs` as stored in mhbd+0x6C). 0 stays 0 ("never").
pub fn unix_to_mac(unix: i64, tz_offset_secs: i32) -> u32 {
    if unix <= 0 {
        return 0;
    }
    (unix + MAC_EPOCH_OFFSET + tz_offset_secs as i64).clamp(0, u32::MAX as i64) as u32
}

/// Device Mac-epoch timestamp → Unix seconds (UTC). 0 stays 0.
pub fn mac_to_unix(mac: u32, tz_offset_secs: i32) -> i64 {
    if mac == 0 {
        return 0;
    }
    mac as i64 - MAC_EPOCH_OFFSET - tz_offset_secs as i64
}
