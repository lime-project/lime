//! Minimal ZIP extraction for downloaded albums: stored and deflated
//! entries (incl. ZIP64 sizes/offsets), names sanitised so nothing can be
//! written outside the target folder. Encrypted entries are rejected.
//!
//! Archives are untrusted (watch folders extract them automatically), so the
//! extractor bounds its output: every entry is decoded through a reader capped
//! at its declared size (+1 to detect lies), entries may not share or overlap
//! their data, and the declared totals, compression ratios and entry count are
//! capped before anything is written.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Most entries an archive may list.
pub const MAX_ENTRIES: u64 = 10_000;
/// Most bytes one archive may expand to (sum of declared sizes of the entries
/// being extracted).
pub const MAX_TOTAL: u64 = 4 << 30;
/// Highest accepted uncompressed:compressed ratio for one entry, unless the
/// entry is small (see [`RATIO_FREE`]).
pub const MAX_RATIO: u64 = 200;
/// Entries up to this size are exempt from the ratio check.
pub const RATIO_FREE: u64 = 1 << 20;
/// Free space kept in reserve on the destination volume.
const FREE_MARGIN: u64 = 256 << 20;

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub flags: u16,
    pub csize: u64,
    pub usize: u64,
    pub offset: u64,
    pub crc: u32,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/') || self.name.ends_with('\\')
    }
}

/// Central directory of `f`.
pub fn entries(f: &mut File) -> io::Result<Vec<Entry>> {
    entries_with_cd(f).map(|(v, _)| v)
}

/// Central directory of `f` and the offset where it starts.
fn entries_with_cd(f: &mut File) -> io::Result<(Vec<Entry>, u64)> {
    let len = f.seek(SeekFrom::End(0))?;
    let tail = len.min(66_000 + 22);
    f.seek(SeekFrom::Start(len - tail))?;
    let mut buf = vec![0u8; tail as usize];
    f.read_exact(&mut buf)?;
    let eocd = (0..buf.len().saturating_sub(21)).rev().find(|&i| buf[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or_else(|| bad("not a zip file"))?;
    let mut count = le16(&buf, eocd + 10);
    let mut cd_size = le32(&buf, eocd + 12);
    let mut cd_off = le32(&buf, eocd + 16);
    // ZIP64 end of central directory locator just before the EOCD.
    if eocd >= 20 && buf[eocd - 20..eocd - 16] == [0x50, 0x4b, 0x06, 0x07] {
        let z64 = le64(&buf, eocd - 20 + 8);
        let mut r = [0u8; 56];
        f.seek(SeekFrom::Start(z64))?;
        f.read_exact(&mut r)?;
        if r[..4] == [0x50, 0x4b, 0x06, 0x06] {
            count = le64(&r, 32);
            cd_size = le64(&r, 40);
            cd_off = le64(&r, 48);
        }
    }
    if cd_size > 256 << 20 {
        return Err(bad("central directory too large"));
    }
    f.seek(SeekFrom::Start(cd_off))?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd)?;
    if count > MAX_ENTRIES {
        return Err(bad("zip has too many entries"));
    }
    let mut out = Vec::new();
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || cd[p..p + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(bad("corrupt central directory"));
        }
        let flags = le16(&cd, p + 8) as u16;
        let method = le16(&cd, p + 10) as u16;
        let crc = le32(&cd, p + 16) as u32;
        let mut csize = le32(&cd, p + 20);
        let mut usize_ = le32(&cd, p + 24);
        let (nl, el, cl) = (le16(&cd, p + 28) as usize, le16(&cd, p + 30) as usize, le16(&cd, p + 32) as usize);
        let mut offset = le32(&cd, p + 42);
        if p + 46 + nl + el > cd.len() {
            return Err(bad("corrupt central directory"));
        }
        let raw = &cd[p + 46..p + 46 + nl];
        // Bit 11: UTF-8 names; otherwise CP437 — keep ASCII, replace the rest.
        let name = if flags & 0x800 != 0 { String::from_utf8_lossy(raw).into_owned() } else { raw.iter().map(|&b| if b < 0x80 { b as char } else { '_' }).collect() };
        // ZIP64 extra field.
        let mut e = p + 46 + nl;
        let end = e + el;
        while e + 4 <= end {
            let (id, sz) = (le16(&cd, e), le16(&cd, e + 2) as usize);
            if id == 1 {
                let mut q = e + 4;
                if usize_ == 0xFFFF_FFFF && q + 8 <= end {
                    usize_ = le64(&cd, q);
                    q += 8;
                }
                if csize == 0xFFFF_FFFF && q + 8 <= end {
                    csize = le64(&cd, q);
                    q += 8;
                }
                if offset == 0xFFFF_FFFF && q + 8 <= end {
                    offset = le64(&cd, q);
                }
            }
            e += 4 + sz;
        }
        out.push(Entry { name, method, flags, csize, usize: usize_, offset, crc });
        p += 46 + nl + el + cl;
    }
    Ok((out, cd_off))
}

/// Safe relative path for an entry name (None = reject: absolute, `..`).
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let n = name.replace('\\', "/");
    // A drive letter ("C:/x", "C:x") is a prefix on Windows; refuse it on
    // every system so an archive extracts the same everywhere.
    if matches!(n.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = PathBuf::new();
    for part in Path::new(&n).components() {
        match part {
            Component::Normal(p) => {
                let s: String = p.to_string_lossy().chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32 { '_' } else { c }).collect();
                let s = s.trim_end_matches(['.', ' ']).to_string();
                if s.is_empty() {
                    return None;
                }
                // Reserved DOS device names (`CON`, `nul.txt`, `COM1`, ...)
                // would open the device instead of a file.
                let s = if is_reserved_name(&s) { format!("_{s}") } else { s };
                out.push(s);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM0-9`, `LPT0-9` (also with superscript
/// digits), with or without an extension — case-insensitive.
pub fn is_reserved_name(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let mut ch = stem.chars();
    let head: String = ch.by_ref().take(3).collect();
    let rest: Vec<char> = ch.collect();
    (head == "COM" || head == "LPT") && rest.len() == 1 && (rest[0].is_ascii_digit() || matches!(rest[0], '\u{b9}' | '\u{b2}' | '\u{b3}'))
}

/// Reject archives whose entries share or overlap data (the classic
/// "overlapping files" bomb) or point past the central directory.
fn check_layout(f: &mut File, list: &[Entry], cd_start: u64) -> io::Result<()> {
    let mut spans: Vec<(u64, u64)> = Vec::with_capacity(list.len());
    for e in list {
        // The local record: fixed header + its own name/extra + data.
        let mut lh = [0u8; 30];
        f.seek(SeekFrom::Start(e.offset))?;
        f.read_exact(&mut lh)?;
        if lh[..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(bad("corrupt local header"));
        }
        let end = e.offset.checked_add(30 + le16(&lh, 26) + le16(&lh, 28)).and_then(|v| v.checked_add(e.csize)).ok_or_else(|| bad("corrupt zip entry"))?;
        if end > cd_start {
            return Err(bad("zip entry overlaps the central directory"));
        }
        spans.push((e.offset, end));
    }
    spans.sort_unstable();
    for w in spans.windows(2) {
        if w[1].0 < w[0].1 {
            return Err(bad("zip entries overlap"));
        }
    }
    Ok(())
}

/// Free bytes on the volume that will hold `dest` (nearest existing ancestor).
fn free_space(dest: &Path) -> Option<u64> {
    let mut p = Some(dest);
    while let Some(d) = p {
        if d.exists() {
            return lime_ipod::fsutil::disk_space(d).map(|(a, _)| a);
        }
        p = d.parent();
    }
    None
}

/// Extract entries accepted by `want` (by relative path) into `dest`.
/// Returns the written files. Files that exist are not overwritten.
pub fn extract(zip: &Path, dest: &Path, want: impl Fn(&Path) -> bool) -> io::Result<Vec<PathBuf>> {
    let mut f = File::open(zip)?;
    let (list, cd_start) = entries_with_cd(&mut f)?;
    check_layout(&mut f, &list, cd_start)?;
    let mut todo = Vec::new();
    let mut total = 0u64;
    for e in list.iter().filter(|e| !e.is_dir()) {
        let Some(rel) = safe_rel(&e.name) else { continue };
        if !want(&rel) {
            continue;
        }
        if e.flags & 1 != 0 {
            return Err(bad("encrypted zip entries are not supported"));
        }
        total = total.saturating_add(e.usize);
        todo.push((e, rel));
    }
    if total > MAX_TOTAL {
        return Err(bad("zip expands to more than 4 GiB"));
    }
    if todo.iter().any(|(e, _)| e.usize > RATIO_FREE && e.usize / e.csize.max(1) > MAX_RATIO) {
        return Err(bad("zip entry compression ratio is implausible"));
    }
    if let Some(free) = free_space(dest) {
        if total.saturating_add(FREE_MARGIN) > free {
            return Err(bad("not enough free space to extract the zip"));
        }
    }
    let mut written = Vec::new();
    for (e, rel) in todo {
        let target = dest.join(&rel);
        if target.exists() {
            continue;
        }
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p)?;
        }
        // Local header: skip its name and extra field.
        let mut lh = [0u8; 30];
        f.seek(SeekFrom::Start(e.offset))?;
        f.read_exact(&mut lh)?;
        if lh[..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(bad("corrupt local header"));
        }
        let skip = le16(&lh, 26) + le16(&lh, 28);
        f.seek(SeekFrom::Current(skip as i64))?;
        let src = (&mut f).take(e.csize);
        let part = target.with_extension("lime-unzip");
        let res = (|| -> io::Result<()> {
            let mut out = io::BufWriter::new(File::create(&part)?);
            let mut hasher = Crc32::default();
            let mut sink = HashingWriter { w: &mut out, h: &mut hasher, n: 0 };
            // Never write more than the declared size (+1 byte to notice a lie).
            let cap = e.usize.saturating_add(1);
            match e.method {
                0 => {
                    io::copy(&mut io::BufReader::new(src).take(cap), &mut sink)?;
                }
                8 => {
                    io::copy(&mut flate2::read::DeflateDecoder::new(io::BufReader::new(src)).take(cap), &mut sink)?;
                }
                m => return Err(bad(&format!("unsupported compression method {m}"))),
            }
            let n = sink.n;
            out.flush()?;
            if n != e.usize || hasher.0 != e.crc {
                return Err(bad("zip entry failed its checksum"));
            }
            Ok(())
        })();
        if let Err(err) = res {
            let _ = std::fs::remove_file(&part);
            return Err(err);
        }
        std::fs::rename(&part, &target)?;
        written.push(target);
    }
    Ok(written)
}

struct HashingWriter<'a, W: Write> {
    w: &'a mut W,
    h: &'a mut Crc32,
    n: u64,
}

impl<W: Write> Write for HashingWriter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.w.write(b)?;
        self.h.update(&b[..n]);
        self.n += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// CRC-32 (IEEE) as used by ZIP.
#[derive(Default)]
struct Crc32(u32);

impl Crc32 {
    fn update(&mut self, data: &[u8]) {
        static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
        let t = TABLE.get_or_init(|| {
            let mut t = [0u32; 256];
            for (i, v) in t.iter_mut().enumerate() {
                let mut c = i as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
                *v = c;
            }
            t
        });
        let mut c = !self.0;
        for &b in data {
            c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.0 = !c;
    }
}

/// Write a small zip (stored or deflated entries) — test fixtures.
#[cfg(test)]
pub fn write_zip(path: &Path, files: &[(&str, &[u8], bool)]) -> io::Result<()> {
    use flate2::write::DeflateEncoder;
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data, deflate) in files {
        let mut c = Crc32::default();
        c.update(data);
        let body = if *deflate {
            let mut e = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data)?;
            e.finish()?
        } else {
            data.to_vec()
        };
        let off = out.len() as u32;
        let method: u16 = if *deflate { 8 } else { 0 };
        let mut lh = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0x08];
        lh.extend_from_slice(&method.to_le_bytes());
        lh.extend_from_slice(&[0, 0, 0, 0]);
        lh.extend_from_slice(&c.0.to_le_bytes());
        lh.extend_from_slice(&(body.len() as u32).to_le_bytes());
        lh.extend_from_slice(&(data.len() as u32).to_le_bytes());
        lh.extend_from_slice(&(name.len() as u16).to_le_bytes());
        lh.extend_from_slice(&[0, 0]);
        lh.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&lh);
        out.extend_from_slice(&body);
        let mut ch = vec![0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0x08];
        ch.extend_from_slice(&method.to_le_bytes());
        ch.extend_from_slice(&[0, 0, 0, 0]);
        ch.extend_from_slice(&c.0.to_le_bytes());
        ch.extend_from_slice(&(body.len() as u32).to_le_bytes());
        ch.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ch.extend_from_slice(&(name.len() as u16).to_le_bytes());
        ch.extend_from_slice(&[0; 12]);
        ch.extend_from_slice(&off.to_le_bytes());
        ch.extend_from_slice(name.as_bytes());
        cd.extend_from_slice(&ch);
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&cd);
    let mut eocd = vec![0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0];
    eocd.extend_from_slice(&(files.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(files.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    eocd.extend_from_slice(&cd_off.to_le_bytes());
    eocd.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&eocd);
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_slip_protection() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("a.zip");
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        write_zip(&z, &[("Album/01 a.flac", b"stored", false), ("Album/cover.jpg", &big, true), ("../evil.txt", b"x", false), ("C:/abs.txt", b"x", false)]).unwrap();
        let out = dir.path().join("out");
        let got = extract(&z, &out, |_| true).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(std::fs::read(out.join("Album").join("01 a.flac")).unwrap(), b"stored");
        assert_eq!(std::fs::read(out.join("Album").join("cover.jpg")).unwrap(), big);
        assert!(!dir.path().join("evil.txt").exists());
        assert_eq!(safe_rel("a/../../b"), None);
        assert_eq!(safe_rel("a/b?.flac"), Some(PathBuf::from("a").join("b_.flac")));
        // Not a zip.
        std::fs::write(dir.path().join("n.zip"), b"hello").unwrap();
        assert!(extract(&dir.path().join("n.zip"), &out, |_| true).is_err());
    }

    /// Raw archive builder: one local record per body, central entries may
    /// point at any body (to model shared/overlapping data) and lie about the
    /// uncompressed size.
    fn raw_zip(path: &Path, bodies: &[(&str, Vec<u8>, u16, u32, u32)], cd_entries: &[(String, usize, u32)]) {
        let mut out = Vec::new();
        let mut offs = Vec::new();
        for (name, body, method, crc, usz) in bodies {
            offs.push(out.len() as u32);
            out.extend_from_slice(&[0x50, 0x4b, 3, 4, 20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&usz.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(body);
        }
        let cd_off = out.len() as u32;
        let mut cd = Vec::new();
        for (name, bi, usz) in cd_entries {
            let (_, body, method, crc, _) = &bodies[*bi];
            cd.extend_from_slice(&[0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0]);
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&[0, 0, 0, 0]);
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
            cd.extend_from_slice(&usz.to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0; 12]);
            cd.extend_from_slice(&offs[*bi].to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        out.extend_from_slice(&cd);
        let n = (cd_entries.len() as u16).to_le_bytes();
        out.extend_from_slice(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0, n[0], n[1], n[0], n[1]]);
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        std::fs::write(path, out).unwrap();
    }

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn crc(data: &[u8]) -> u32 {
        let mut c = Crc32::default();
        c.update(data);
        c.0
    }

    fn dir_bytes(d: &Path) -> u64 {
        walk(d).iter().map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum()
    }

    fn walk(d: &Path) -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    v.extend(walk(&p));
                } else {
                    v.push(p);
                }
            }
        }
        v
    }

    /// Audit F4: many central entries sharing one local record (overlap bomb).
    #[test]
    fn zip_rejects_shared_local_records() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("bomb.zip");
        let data = vec![0u8; 1 << 20];
        let body = deflate(&data);
        let cd: Vec<_> = (0..100).map(|i| (format!("Album/{i:05}.flac"), 0usize, data.len() as u32)).collect();
        raw_zip(&z, &[("a.flac", body, 8, crc(&data), data.len() as u32)], &cd);
        let out = dir.path().join("out");
        assert!(extract(&z, &out, |_| true).is_err());
        assert_eq!(dir_bytes(&out), 0);
    }

    /// Audit F4: high-ratio single entry is refused before decoding.
    #[test]
    fn zip_rejects_ratio_bomb() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("r.zip");
        let data = vec![0u8; 64 << 20];
        let body = deflate(&data);
        assert!(data.len() / body.len() > MAX_RATIO as usize);
        raw_zip(&z, &[("big.flac", body, 8, crc(&data), data.len() as u32)], &[("big.flac".into(), 0, data.len() as u32)]);
        let out = dir.path().join("out");
        assert!(extract(&z, &out, |_| true).is_err());
        assert_eq!(dir_bytes(&out), 0);
    }

    /// Audit F4: an entry that decodes to more than its declared size is cut
    /// off at declared+1 bytes and rejected (nothing left behind).
    #[test]
    fn zip_caps_output_at_declared_size() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("l.zip");
        let data = vec![7u8; 8 << 20];
        let body = deflate(&data);
        raw_zip(&z, &[("liar.flac", body, 8, crc(&data), 100)], &[("liar.flac".into(), 0, 100)]);
        let out = dir.path().join("out");
        assert!(extract(&z, &out, |_| true).is_err());
        assert_eq!(dir_bytes(&out), 0);
        assert!(!out.join("liar.flac").exists());
    }

    /// Audit F4: entry count and declared total are capped.
    #[test]
    fn zip_caps_entry_count_and_total() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("n.zip");
        let bodies: Vec<(&str, Vec<u8>, u16, u32, u32)> = (0..(MAX_ENTRIES + 1)).map(|_| ("x", vec![1u8], 0, crc(&[1]), 1)).collect();
        let cd: Vec<_> = (0..bodies.len()).map(|i| (format!("{i}.flac"), i, 1)).collect();
        raw_zip(&z, &bodies, &cd);
        assert!(extract(&z, &dir.path().join("out"), |_| true).is_err());
        // Declared sizes summing past MAX_TOTAL: rejected before any write.
        let z2 = dir.path().join("t.zip");
        let body = vec![0u8; 16];
        let cd: Vec<_> = (0..2).map(|i| (format!("{i}.flac"), i, u32::MAX)).collect();
        raw_zip(&z2, &[("a", body.clone(), 0, crc(&body), 16), ("b", body.clone(), 0, crc(&body), 16)], &cd);
        let e = extract(&z2, &dir.path().join("out2"), |_| true).unwrap_err();
        assert!(e.to_string().contains("4 GiB"), "{e}");
        assert_eq!(dir_bytes(&dir.path().join("out2")), 0);
    }

    /// Audit F4/F11: reserved DOS device names never reach the filesystem.
    #[test]
    fn zip_reserved_names_are_renamed() {
        assert!(is_reserved_name("CON"));
        assert!(is_reserved_name("nul.txt"));
        assert!(is_reserved_name("Com1.flac"));
        assert!(is_reserved_name("lpt\u{b9}"));
        assert!(is_reserved_name("aux .x"));
        assert!(!is_reserved_name("console.flac"));
        assert!(!is_reserved_name("COM10"));
        assert_eq!(safe_rel("Album/CON.flac"), Some(PathBuf::from("Album").join("_CON.flac")));
        assert_eq!(safe_rel("nul/a.flac"), Some(PathBuf::from("_nul").join("a.flac")));
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("r.zip");
        write_zip(&z, &[("A/aux.flac", b"data", false)]).unwrap();
        let out = dir.path().join("out");
        let got = extract(&z, &out, |_| true).unwrap();
        assert_eq!(got, vec![out.join("A").join("_aux.flac")]);
        assert_eq!(std::fs::read(&got[0]).unwrap(), b"data");
    }
}
