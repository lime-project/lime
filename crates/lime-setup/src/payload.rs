//! The payload appended to LimeSetup.exe by `lime-pack`:
//!
//! `[setup stub exe][payload zip][sha256 (32)][payload length u64 LE][b"LIMEPAY1"]`
//!
//! The zip holds the program files plus `payload.json` (version + file
//! list). Without a trailer the exe is a bare stub — the copy installed as
//! `uninstall.exe`.

use sha2::{Digest, Sha256};
use std::io::Read;

pub const MAGIC: &[u8; 8] = b"LIMEPAY1";
pub const TRAILER: usize = 32 + 8 + 8;

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Info {
    pub version: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub build_date: String,
}

pub struct Payload {
    pub info: Info,
    /// (relative path, bytes)
    pub files: Vec<(String, Vec<u8>)>,
    /// This exe without the payload (installed as uninstall.exe).
    pub stub: Vec<u8>,
}

impl Payload {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.1.len() as u64).sum::<u64>() + self.stub.len() as u64
    }
}

/// PE security directory (Authenticode certificate table) of `exe`:
/// `(offset of the directory entry, file offset, size)`. `None` when `exe`
/// is not a PE image or is unsigned.
fn security_dir(exe: &[u8]) -> Option<(usize, usize, usize)> {
    let rd32 = |o: usize| exe.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let rd16 = |o: usize| exe.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap()) as usize);
    if exe.get(..2)? != b"MZ" {
        return None;
    }
    let pe = rd32(0x3c)?;
    if exe.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let opt = pe + 24;
    let dd = match rd16(opt)? {
        0x20b => opt + 112,
        0x10b => opt + 96,
        _ => return None,
    };
    let entry = dd + 4 * 8;
    let (off, size) = (rd32(entry)?, rd32(entry + 4)?);
    (off != 0 && size != 0).then_some((entry, off, size))
}

/// End of our own data in `exe`: an Authenticode signature appended by
/// `signtool` after lime-pack built the setup (the certificate table at the
/// very end, preceded by up to 7 zero bytes of alignment) is skipped.
fn data_end(exe: &[u8]) -> Result<usize, String> {
    let Some((_, off, size)) = security_dir(exe) else { return Ok(exe.len()) };
    if off.checked_add(size) != Some(exe.len()) {
        return Err("the installer is damaged (bad signature table). Please download it again".into());
    }
    let mut end = off;
    while end > 0 && off - end < 7 && exe[end - 1] == 0 {
        end -= 1;
    }
    Ok(end)
}

/// Split an exe image into (stub, payload zip) after checking the trailer
/// and the payload hash. `Ok(None)` = no payload (bare stub). The stub is
/// what gets installed as `uninstall.exe`: a signed setup's security
/// directory entry is cleared in it (that signature covered the whole
/// setup, not the stub).
pub fn split(exe: &[u8]) -> Result<Option<(Vec<u8>, &[u8])>, String> {
    let end = data_end(exe)?;
    let body = &exe[..end];
    if body.len() < TRAILER || &body[body.len() - 8..] != MAGIC {
        return Ok(None);
    }
    let t = body.len() - TRAILER;
    let digest = &body[t..t + 32];
    let len = u64::from_le_bytes(body[t + 32..t + 40].try_into().unwrap());
    if len > t as u64 {
        return Err("the installer is damaged (bad payload length). Please download it again".into());
    }
    let start = t - len as usize;
    let zip = &body[start..t];
    if Sha256::digest(zip).as_slice() != digest {
        return Err("the installer is damaged (checksum mismatch). Please download it again".into());
    }
    let mut stub = body[..start].to_vec();
    if let Some((entry, _, _)) = security_dir(&stub) {
        stub[entry..entry + 8].fill(0);
    }
    Ok(Some((stub, zip)))
}

/// Largest single payload file / whole payload we accept (zip metadata is
/// not trusted for allocation sizes).
pub const MAX_FILE: u64 = 512 << 20;
pub const MAX_TOTAL: u64 = 1 << 30;

/// A plain file name for the (flat) install folder: no separators, no
/// drive/stream colon, no `..`, no trailing dot or space, no characters
/// Windows reserves, no device names (`CON`, `NUL.txt`, `COM1`, …).
pub fn safe_name(n: &str) -> bool {
    if n.is_empty() || n.len() > 200 || n.ends_with(['.', ' ']) || n.starts_with(' ') {
        return false;
    }
    if n.chars().any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return false;
    }
    let stem = n.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|r| {
            let mut c = r.chars();
            matches!((c.next(), c.next()), (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None))
        })
    };
    !(matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT"))
}

pub fn unzip(zip: &[u8]) -> Result<(Info, Vec<(String, Vec<u8>)>), String> {
    unzip_limited(zip, MAX_FILE, MAX_TOTAL)
}

pub fn unzip_limited(zip: &[u8], max_file: u64, max_total: u64) -> Result<(Info, Vec<(String, Vec<u8>)>), String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| format!("payload: {e}"))?;
    let mut info = None;
    let mut files = Vec::new();
    let mut total = 0u64;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(|e| format!("payload: {e}"))?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().to_string();
        if !safe_name(&name) {
            return Err(format!("payload: unsafe file name {name:?}"));
        }
        let mut b = Vec::with_capacity(f.size().min(zip.len() as u64 * 4).min(max_file) as usize);
        (&mut f).take(max_file + 1).read_to_end(&mut b).map_err(|e| format!("payload {name}: {e}"))?;
        total += b.len() as u64;
        if b.len() as u64 > max_file || total > max_total {
            return Err(format!("payload: {name} is too large"));
        }
        if name == "payload.json" {
            info = Some(serde_json::from_slice::<Info>(&b).map_err(|e| format!("payload.json: {e}"))?);
        } else {
            files.push((name, b));
        }
    }
    let info = info.ok_or("payload.json missing")?;
    lime_update::version::Version::parse(&info.version).map_err(|e| e.to_string())?;
    Ok((info, files))
}

/// Read our own exe. `Ok(None)` when we are a bare stub (uninstaller).
pub fn load_self() -> Result<Option<Payload>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    match split(&bytes)? {
        None => Ok(None),
        Some((stub, zip)) => {
            let (info, files) = unzip(zip)?;
            Ok(Some(Payload { info, files, stub }))
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    pub fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (n, d) in files {
            z.start_file(*n, o).unwrap();
            z.write_all(d).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    pub fn make_exe(stub: &[u8], zip: &[u8]) -> Vec<u8> {
        let mut v = stub.to_vec();
        v.extend_from_slice(zip);
        v.extend_from_slice(&Sha256::digest(zip));
        v.extend_from_slice(&(zip.len() as u64).to_le_bytes());
        v.extend_from_slice(MAGIC);
        v
    }

    #[test]
    fn split_and_unzip() {
        let zip = make_zip(&[("payload.json", br#"{"version":"0.1.0-alpha.2"}"#), ("Lime.exe", b"MZ lime"), ("README.txt", b"hi")]);
        let exe = make_exe(b"MZ stub", &zip);
        let (stub, z) = split(&exe).unwrap().unwrap();
        assert_eq!(stub, b"MZ stub".to_vec());
        let (info, files) = unzip(z).unwrap();
        assert_eq!(info.version, "0.1.0-alpha.2");
        assert_eq!(files.len(), 2);
        assert!(split(b"MZ just a stub").unwrap().is_none());
        // Corruption is detected.
        let mut bad = exe.clone();
        bad[10] ^= 0xFF;
        assert!(split(&bad).is_err());
        for bad in ["..\\evil.exe", "sub/evil.exe", "sub\\evil.exe", "evil.exe.", "evil.exe ", "NUL", "con.txt", "COM1.dll", "lpt9", "a:b", "/abs", ".."] {
            let evil = make_zip(&[("payload.json", br#"{"version":"0.1.0"}"#), (bad, b"x")]);
            assert!(unzip(&evil).is_err(), "{bad:?} accepted");
        }
        for ok in ["Lime.exe", "uninstall.exe", "THIRD-PARTY-NOTICES.txt", "console.txt", "COM.dll", "LPT10.txt"] {
            assert!(safe_name(ok), "{ok:?} rejected");
        }
    }

    /// Minimal PE32+ header (security directory empty).
    pub fn fake_pe() -> Vec<u8> {
        let mut v = vec![0u8; 0x200];
        v[..2].copy_from_slice(b"MZ");
        v[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        v[0x80..0x84].copy_from_slice(b"PE\0\0");
        v[0x80 + 24..0x80 + 26].copy_from_slice(&0x20bu16.to_le_bytes());
        v.extend_from_slice(b"code");
        v
    }

    /// What `signtool sign` does to a file: pad to 8 bytes, append the
    /// certificate table, point the security directory at it.
    pub fn sign_like_signtool(unsigned: &[u8], cert: &[u8]) -> Vec<u8> {
        let mut v = unsigned.to_vec();
        while v.len() % 8 != 0 {
            v.push(0);
        }
        let off = v.len() as u32;
        v.extend_from_slice(cert);
        let pe = u32::from_le_bytes(v[0x3c..0x40].try_into().unwrap()) as usize;
        let entry = pe + 24 + 112 + 4 * 8;
        v[entry..entry + 4].copy_from_slice(&off.to_le_bytes());
        v[entry + 4..entry + 8].copy_from_slice(&(cert.len() as u32).to_le_bytes());
        v
    }

    #[test]
    fn signed_setup_still_finds_its_payload() {
        let zip = make_zip(&[("payload.json", br#"{"version":"0.1.0-alpha.2"}"#), ("Lime.exe", b"MZ lime")]);
        let stub = fake_pe();
        for pad in 0..8 {
            // Every alignment of the unsigned image.
            let mut s = stub.clone();
            s.extend(std::iter::repeat_n(b'x', pad));
            let exe = make_exe(&s, &zip);
            let signed = sign_like_signtool(&exe, b"\x08\x02\0\0WIN_CERTIFICATE pkcs7");
            let (st, z) = split(&signed).unwrap().unwrap();
            assert_eq!(z, zip.as_slice());
            assert_eq!(st.len(), s.len());
            assert!(security_dir(&st).is_none(), "uninstall.exe must not claim a signature it does not have");
            assert!(unzip(z).is_ok());
        }
        // A certificate table that does not end the file = damage.
        let exe = make_exe(&stub, &zip);
        let mut signed = sign_like_signtool(&exe, b"cert");
        signed.push(1);
        assert!(split(&signed).is_err());
        // Signed bare stub: no payload.
        assert!(split(&sign_like_signtool(&stub, b"cert")).unwrap().is_none());
    }

    #[test]
    fn oversized_entries_are_refused() {
        let big = vec![0u8; 5000];
        let z = make_zip(&[("payload.json", br#"{"version":"0.1.0"}"#), ("Lime.exe", &big)]);
        assert!(unzip_limited(&z, 4999, 1 << 20).unwrap_err().contains("too large"));
        assert!(unzip_limited(&z, 5000, 5000).unwrap_err().contains("too large"));
        assert!(unzip_limited(&z, 5000, 6000).is_ok());
    }
}
