//! Low-level wire primitives: little-endian integers, length-prefixed
//! strings, message framing and zlib (de)compression.
//!
//! Every Soulseek message is `uint32 length` followed by `length` bytes; the
//! length does not include itself. Server and peer messages carry a `uint32`
//! code, peer-init and distributed messages a `uint8` code.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::error::ProtoError;

/// Largest frame we accept from the server.
pub const MAX_SERVER_FRAME: usize = 64 * 1024 * 1024;
/// Largest frame we accept from a peer: shared file lists are the big ones
/// (a share of a few hundred thousand files compresses to tens of MB).
pub const MAX_PEER_FRAME: usize = 64 * 1024 * 1024;
/// Largest decompressed payload we accept for any message (the per-type
/// caps in [`InflateLimits`] are much smaller).
pub const MAX_INFLATED: usize = 128 * 1024 * 1024;

/// Upper bound for `Vec::with_capacity` from a count read off the wire:
/// vectors start at most this big and grow as items actually decode.
pub const MAX_PREALLOC: usize = 4096;

/// Memory all concurrent decodes of peer data (inflated buffers plus the
/// decoded structures) may hold at once, process-wide.
pub const DECODE_BUDGET: usize = 512 * 1024 * 1024;

/// Fixed allowance on top of the ratio-based inflate / structure caps, so
/// small messages never trip them.
const RATIO_SLACK: usize = 1024 * 1024;

static DECODE_IN_USE: AtomicUsize = AtomicUsize::new(0);

/// Bytes currently reserved from [`DECODE_BUDGET`] (for tests/diagnostics).
pub fn decode_budget_in_use() -> usize {
    DECODE_IN_USE.load(Ordering::SeqCst)
}

/// A memory allowance for one decode: charged *before* memory is
/// allocated, limited per message and by the process-wide
/// [`DECODE_BUDGET`]. The global reservation is released on drop.
#[derive(Debug)]
pub struct Meter {
    left: usize,
    held: usize,
}

impl Meter {
    pub fn new(limit: usize) -> Self {
        Self {
            left: limit,
            held: 0,
        }
    }

    /// Unlimited per-message allowance (still bounded by the global budget).
    pub fn unlimited() -> Self {
        Self::new(usize::MAX)
    }

    /// Reserve `n` more bytes, or fail without reserving anything.
    pub fn charge(&mut self, n: usize) -> Result<(), ProtoError> {
        if n > self.left {
            return Err(ProtoError::TooLarge(self.held.saturating_add(n)));
        }
        let mut cur = DECODE_IN_USE.load(Ordering::SeqCst);
        loop {
            let next = match cur.checked_add(n) {
                Some(v) if v <= DECODE_BUDGET => v,
                _ => {
                    return Err(ProtoError::Invalid(
                        "decode memory budget exhausted".into(),
                    ))
                }
            };
            match DECODE_IN_USE.compare_exchange(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
        self.left -= n;
        self.held += n;
        Ok(())
    }

    /// Bytes charged so far.
    pub fn used(&self) -> usize {
        self.held
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        if self.held > 0 {
            DECODE_IN_USE.fetch_sub(self.held, Ordering::SeqCst);
        }
    }
}

/// Caps for one compressed message type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InflateLimits {
    /// Largest decompressed body.
    pub max_inflated: usize,
    /// Largest decompressed/compressed ratio (on top of a 1 MiB slack).
    /// Real file lists compress 3-10x; a zlib bomb is ~1000x.
    pub max_ratio: usize,
    /// Most memory the decoded structures may take.
    pub max_decoded: usize,
    /// Most decoded-structure bytes per inflated byte (on top of a 1 MiB
    /// slack). Real lists stay below 2x; lists of empty entries reach 4-6x.
    pub max_amplification: usize,
}

impl InflateLimits {
    /// `FileSearchResponse`: a few hundred results, rarely more.
    pub const SEARCH_RESPONSE: Self = Self {
        max_inflated: 8 * 1024 * 1024,
        max_ratio: 64,
        max_decoded: 24 * 1024 * 1024,
        max_amplification: 3,
    };
    /// `FolderContentsResponse`: one folder tree.
    pub const FOLDER_CONTENTS: Self = Self {
        max_inflated: 32 * 1024 * 1024,
        max_ratio: 64,
        max_decoded: 96 * 1024 * 1024,
        max_amplification: 3,
    };
    /// `SharedFileListResponse`: a whole share (hundreds of thousands of
    /// files compress to tens of MB).
    pub const SHARE_LIST: Self = Self {
        max_inflated: MAX_INFLATED,
        max_ratio: 64,
        max_decoded: 256 * 1024 * 1024,
        max_amplification: 3,
    };

    /// Inflate cap for a body of `compressed` bytes.
    pub fn inflate_cap(&self, compressed: usize) -> usize {
        self.max_inflated.min(
            compressed
                .saturating_mul(self.max_ratio)
                .saturating_add(RATIO_SLACK),
        )
    }

    /// Decoded-structure cap for `inflated` bytes.
    pub fn decoded_cap(&self, inflated: usize) -> usize {
        self.max_decoded.min(
            inflated
                .saturating_mul(self.max_amplification)
                .saturating_add(RATIO_SLACK),
        )
    }
}

/// Append-only message body builder.
#[derive(Debug, Default, Clone)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.buf.push(u8::from(v));
        self
    }
    /// Length-prefixed string, encoded as UTF-8.
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }
    /// Length-prefixed byte array.
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.buf.extend_from_slice(b);
        self
    }
    /// Raw bytes without a length prefix.
    pub fn raw(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

/// Cursor over a received message body.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }
    /// The unread remainder.
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        if self.remaining() < n {
            return Err(ProtoError::Truncated {
                needed: n - self.remaining(),
            });
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, ProtoError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    pub fn u32(&mut self) -> Result<u32, ProtoError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn i32(&mut self) -> Result<i32, ProtoError> {
        Ok(self.u32()? as i32)
    }
    pub fn u64(&mut self) -> Result<u64, ProtoError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    pub fn bool(&mut self) -> Result<bool, ProtoError> {
        Ok(self.u8()? != 0)
    }
    pub fn bytes(&mut self) -> Result<&'a [u8], ProtoError> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    /// Length-prefixed string; UTF-8 with a Latin-1 fallback for old clients.
    pub fn string(&mut self) -> Result<String, ProtoError> {
        Ok(decode_string(self.bytes()?))
    }
    /// Optional trailing u32 (present only in newer clients).
    pub fn opt_u32(&mut self) -> Result<Option<u32>, ProtoError> {
        if self.remaining() >= 4 {
            self.u32().map(Some)
        } else {
            Ok(None)
        }
    }
    /// An item count, rejected if the remaining bytes could not possibly
    /// hold that many items. Never pre-size a vector with it directly: use
    /// [`prealloc`] (decoded items are far bigger than their encoded
    /// minimum).
    pub fn count(&mut self, min_item_size: usize) -> Result<usize, ProtoError> {
        let n = self.u32()? as usize;
        let max = self.remaining() / min_item_size.max(1);
        if n > max {
            return Err(ProtoError::Invalid(format!(
                "count {n} exceeds what {} remaining bytes can hold",
                self.remaining()
            )));
        }
        Ok(n)
    }
}

/// Initial capacity for a vector of `n` untrusted items.
pub fn prealloc(n: usize) -> usize {
    n.min(MAX_PREALLOC)
}

/// Decode a protocol string: UTF-8, or Latin-1 if not valid UTF-8.
pub fn decode_string(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// Frame a message with a `uint32` code (server / peer messages).
pub fn frame_u32(code: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// Frame a message with a `uint8` code (peer-init / distributed messages).
pub fn frame_u8(code: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    out.extend_from_slice(&((body.len() + 1) as u32).to_le_bytes());
    out.push(code);
    out.extend_from_slice(body);
    out
}

/// Split a frame's content (after the length) into `(u32 code, body)`.
pub fn split_u32(content: &[u8]) -> Result<(u32, &[u8]), ProtoError> {
    let mut r = Reader::new(content);
    let code = r.u32()?;
    Ok((code, r.rest()))
}

/// Split a frame's content (after the length) into `(u8 code, body)`.
pub fn split_u8(content: &[u8]) -> Result<(u8, &[u8]), ProtoError> {
    let mut r = Reader::new(content);
    let code = r.u8()?;
    Ok((code, r.rest()))
}

/// Read one length-prefixed frame and return its content (code + body).
pub fn read_frame<R: Read>(r: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            ProtoError::TooLarge(len),
        ));
    }
    let mut buf = Vec::new();
    // Grow incrementally so a lying length prefix can't force a huge
    // allocation before data actually arrives.
    let got = r.take(len as u64).read_to_end(&mut buf)?;
    if got != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(buf)
}

/// What [`read_frame_routed`] should do with a frame, decided from its
/// `u32` code before the body is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Read it, refusing a frame longer than this (code + body).
    Accept(usize),
    /// Unwanted: skip the body without buffering it (at most `max` bytes).
    Skip(usize),
}

/// Read one `u32`-coded frame, deciding from its length and code whether
/// to buffer it. `Ok(None)`: the frame was skipped. Frames longer than the
/// route allows are an error (the connection should be closed).
pub fn read_frame_routed<R: Read>(
    r: &mut R,
    route: impl FnOnce(u32) -> Route,
) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            ProtoError::Truncated { needed: 4 - len },
        ));
    }
    let mut code = [0u8; 4];
    r.read_exact(&mut code)?;
    let too_large = || io::Error::new(io::ErrorKind::InvalidData, ProtoError::TooLarge(len));
    match route(u32::from_le_bytes(code)) {
        Route::Skip(max) => {
            if len > max {
                return Err(too_large());
            }
            let rest = (len - 4) as u64;
            let skipped = io::copy(&mut r.take(rest), &mut io::sink())?;
            if skipped != rest {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(None)
        }
        Route::Accept(max) => {
            if len > max {
                return Err(too_large());
            }
            let mut buf = code.to_vec();
            let got = r.take((len - 4) as u64).read_to_end(&mut buf)?;
            if got != len - 4 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(Some(buf))
        }
    }
}

/// Write a complete frame.
pub fn write_frame<W: Write>(w: &mut W, frame: &[u8]) -> io::Result<()> {
    w.write_all(frame)?;
    w.flush()
}

/// zlib-compress a message body.
pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    // Writing into a Vec cannot fail.
    e.write_all(data).expect("in-memory zlib write");
    e.finish().expect("in-memory zlib finish")
}

/// zlib-decompress a message body, refusing output larger than [`MAX_INFLATED`].
pub fn zlib_decompress(data: &[u8]) -> Result<Vec<u8>, ProtoError> {
    zlib_decompress_limit(data, MAX_INFLATED)
}

pub fn zlib_decompress_limit(data: &[u8], limit: usize) -> Result<Vec<u8>, ProtoError> {
    zlib_decompress_metered(data, limit, &mut Meter::unlimited())
}

/// Streaming zlib decompression with a hard output limit. Buffer capacity
/// is charged to `meter` before it is allocated, so a bomb fails as soon as
/// it crosses `limit` (or the meter / the global budget).
pub fn zlib_decompress_metered(
    data: &[u8],
    limit: usize,
    meter: &mut Meter,
) -> Result<Vec<u8>, ProtoError> {
    let mut dec = ZlibDecoder::new(data);
    let mut out: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = match dec.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ProtoError::Zlib(e.to_string())),
        };
        let need = out.len() + n;
        if need > limit {
            return Err(ProtoError::TooLarge(need));
        }
        if need > out.capacity() {
            let new_cap = out
                .capacity()
                .saturating_mul(2)
                .max(need)
                .max(64 * 1024)
                .min(limit);
            meter.charge(new_cap - out.capacity())?;
            out.reserve_exact(new_cap - out.len());
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_roundtrip() {
        let mut w = Writer::new();
        w.u8(7)
            .u16(0x1234)
            .u32(0xdead_beef)
            .i32(-2)
            .u64(0x0102_0304_0506_0708)
            .bool(true)
            .str("héllo");
        let b = w.into_inner();
        assert_eq!(&b[0..3], &[7, 0x34, 0x12]);
        let mut r = Reader::new(&b);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u16().unwrap(), 0x1234);
        assert_eq!(r.u32().unwrap(), 0xdead_beef);
        assert_eq!(r.i32().unwrap(), -2);
        assert_eq!(r.u64().unwrap(), 0x0102_0304_0506_0708);
        assert!(r.bool().unwrap());
        assert_eq!(r.string().unwrap(), "héllo");
        assert!(r.is_empty());
        assert!(matches!(r.u8(), Err(ProtoError::Truncated { needed: 1 })));
    }

    #[test]
    fn string_golden_and_latin1_fallback() {
        let mut w = Writer::new();
        w.str("ab");
        assert_eq!(w.into_inner(), vec![2, 0, 0, 0, b'a', b'b']);
        // 0xE9 alone is not valid UTF-8 -> Latin-1 'é'.
        let raw = [1u8, 0, 0, 0, 0xE9];
        assert_eq!(Reader::new(&raw).string().unwrap(), "é");
    }

    #[test]
    fn framing() {
        assert_eq!(frame_u32(32, &[]), vec![4, 0, 0, 0, 32, 0, 0, 0]);
        assert_eq!(frame_u8(0, &[1, 0, 0, 0]), vec![5, 0, 0, 0, 0, 1, 0, 0, 0]);
        let f = frame_u32(5, &[9, 9]);
        let content = read_frame(&mut &f[..], 100).unwrap();
        assert_eq!(split_u32(&content).unwrap(), (5, &[9u8, 9][..]));
        assert!(read_frame(&mut &f[..], 3).is_err());
        // Truncated frame.
        assert!(read_frame(&mut &f[..f.len() - 1], 100).is_err());
    }

    #[test]
    fn hostile_count_rejected() {
        let raw = [0xff, 0xff, 0xff, 0x7f, 1, 2];
        assert!(Reader::new(&raw).count(4).is_err());
    }

    #[test]
    fn zlib_roundtrip_and_limit() {
        let data: Vec<u8> = (0..10_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let z = zlib_compress(&data);
        assert!(z.len() < data.len());
        assert_eq!(zlib_decompress(&z).unwrap(), data);
        assert!(matches!(
            zlib_decompress_limit(&z, 100),
            Err(ProtoError::TooLarge(_))
        ));
        assert!(zlib_decompress(b"not zlib").is_err());
    }

    #[test]
    fn metered_inflate_stops_at_meter_and_releases_budget() {
        let data = vec![0u8; 8 * 1024 * 1024];
        let z = zlib_compress(&data);
        {
            let mut m = Meter::new(1024 * 1024);
            assert!(zlib_decompress_metered(&z, usize::MAX, &mut m).is_err());
            assert!(m.used() <= 1024 * 1024);
        }
        // Hard output limit independent of the meter.
        assert!(matches!(
            zlib_decompress_metered(&z, 4096, &mut Meter::unlimited()),
            Err(ProtoError::TooLarge(_))
        ));
        let mut m = Meter::unlimited();
        assert_eq!(zlib_decompress_metered(&z, usize::MAX, &mut m).unwrap().len(), data.len());
        assert!(m.used() >= data.len());
    }

    #[test]
    fn routed_frames_skip_without_buffering() {
        let mut data = frame_u32(5, &[7u8; 1000]);
        data.extend(frame_u32(9, &[1, 2]));
        data.extend(frame_u32(41, &[3; 100]));
        let mut rd = &data[..];
        assert_eq!(read_frame_routed(&mut rd, |_| Route::Skip(10_000)).unwrap(), None);
        assert_eq!(
            read_frame_routed(&mut rd, |c| Route::Accept(if c == 9 { 100 } else { 0 })).unwrap(),
            Some(vec![9, 0, 0, 0, 1, 2])
        );
        // Over the per-code limit: error, nothing buffered.
        assert!(read_frame_routed(&mut rd, |_| Route::Accept(50)).is_err());
        // Length shorter than a code.
        assert!(read_frame_routed(&mut &[2u8, 0, 0, 0, 1, 1][..], |_| Route::Accept(10)).is_err());
    }

    #[test]
    fn meter_respects_global_budget() {
        let mut m = Meter::unlimited();
        assert!(m.charge(DECODE_BUDGET + 1).is_err());
        assert_eq!(m.used(), 0);
    }

    #[test]
    fn ratio_caps() {
        let l = InflateLimits::SEARCH_RESPONSE;
        assert_eq!(l.inflate_cap(1000), 64_000 + 1024 * 1024);
        assert_eq!(l.inflate_cap(usize::MAX), l.max_inflated);
        assert_eq!(l.decoded_cap(usize::MAX), l.max_decoded);
        assert_eq!(prealloc(u32::MAX as usize), MAX_PREALLOC);
    }
}
