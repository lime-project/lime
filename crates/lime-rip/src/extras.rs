//! Extra files written next to a rip — `.nfo` (CP437, Lime ASCII-art
//! header, user-editable template), `.sfv`, `.md5`, `.sha256`, cover image
//! — and [`verify_folder`] to check them later (plus the FLAC-internal MD5).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use md5::Md5;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::checksum::Crc32;
use crate::util::hex;
use crate::RipError;

/// Which extra files a rip writes. Everything except the `.md5` / `.sha256`
/// manifests is on by default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraFiles {
    pub nfo: bool,
    pub sfv: bool,
    pub md5: bool,
    pub sha256: bool,
    /// Write the cover image (when the host supplies one) as `cover.<ext>`.
    pub cover: bool,
    /// Write `<album>.lime-rip.json` (the structured outcome) so a later
    /// "re-rip failed tracks" can merge into this rip.
    pub state_json: bool,
    /// `.nfo` template (see [`DEFAULT_NFO_TEMPLATE`] for the placeholders);
    /// `None` = built-in template.
    pub nfo_template: Option<String>,
    /// File name of the cover image without extension.
    pub cover_name: String,
}

impl Default for ExtraFiles {
    fn default() -> Self {
        ExtraFiles {
            nfo: true,
            sfv: true,
            md5: false,
            sha256: false,
            cover: true,
            state_json: true,
            nfo_template: None,
            cover_name: "cover".into(),
        }
    }
}

impl ExtraFiles {
    /// No extra files at all.
    pub fn none() -> Self {
        ExtraFiles { nfo: false, sfv: false, md5: false, sha256: false, cover: false, state_json: false, ..Default::default() }
    }
}

/// Kind of an extra file (for events / outcome listings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtraKind {
    Cue,
    Log,
    Nfo,
    Sfv,
    Md5,
    Sha256,
    Cover,
    State,
}

// --------------------------------------------------------------- CP437 ----

/// Code page 437, bytes 0x80..=0xFF.
const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// Encode text as CP437 (characters without a CP437 form are
/// transliterated where obvious, otherwise `?`). Line endings become CRLF.
pub fn to_cp437(text: &str) -> Vec<u8> {
    let high: Vec<char> = CP437_HIGH.chars().collect();
    let mut out = Vec::with_capacity(text.len() + text.len() / 40);
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\n' => out.extend_from_slice(b"\r\n"),
            c if (c as u32) < 0x80 => out.push(c as u8),
            c => {
                if let Some(i) = high.iter().position(|&h| h == c) {
                    out.push(0x80 + i as u8);
                } else {
                    for t in transliterate(c).chars() {
                        let b = if (t as u32) < 0x80 { t as u8 } else { high.iter().position(|&h| h == t).map(|i| 0x80 + i as u8).unwrap_or(b'?') };
                        out.push(b);
                    }
                }
            }
        }
    }
    out
}

/// Decode CP437 bytes (for reading an `.nfo` back / tests).
pub fn from_cp437(bytes: &[u8]) -> String {
    let high: Vec<char> = CP437_HIGH.chars().collect();
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { high[(b - 0x80) as usize] }).collect()
}

fn transliterate(c: char) -> String {
    let s = match c {
        'À' | 'Á' | 'Â' | 'Ã' => "A",
        'ã' | 'á' => "a",
        'È' | 'Ê' | 'Ë' => "E",
        'Ì' | 'Í' | 'Î' | 'Ï' => "I",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ø' => "O",
        'õ' | 'ø' => "o",
        'Ù' | 'Ú' | 'Û' => "U",
        'Ý' | 'Ÿ' => "Y",
        'ý' => "y",
        'Ñ' => "Ñ",
        'Š' => "S",
        'š' => "s",
        'Ž' => "Z",
        'ž' => "z",
        'Ł' => "L",
        'ł' => "l",
        'Œ' => "OE",
        'œ' => "oe",
        'ß' => "ß",
        '–' | '—' | '‐' => "-",
        '‘' | '’' | '´' | '`' => "'",
        '“' | '”' | '„' => "\"",
        '…' => "...",
        '×' => "x",
        '©' => "(c)",
        '®' => "(R)",
        '™' => "(TM)",
        '€' => "EUR",
        _ => "?",
    };
    s.to_string()
}

// ----------------------------------------------------------------- NFO ----

/// The Lime ASCII-art header (CP437 block characters; 76 columns).
pub const LIME_LOGO: &str = r"
              ▄▄▄████▄▄▄
          ▄▄██▀▀  ██  ▀▀██▄▄       ██         ██   ███▄     ▄███   ████████
        ▄█▀ ▀▄    ██    ▄▀ ▀█▄     ██         ██   ██▀██▄ ▄██▀██   ██
       ██     ▀▄  ██  ▄▀     ██    ██         ██   ██  ▀███▀  ██   ██▄▄▄▄
       ██▀▀▀▀▀▀▀████████▀▀▀▀▀██    ██         ██   ██    ▀    ██   ██▀▀▀▀
       ██     ▄▀  ██  ▀▄     ██    ██         ██   ██         ██   ██
        ▀█▄ ▄▀    ██    ▀▄ ▄█▀     ████████   ██   ██         ██   ████████
          ▀▀██▄▄  ██  ▄▄██▀▀
              ▀▀▀████▀▀▀          ░▒▓█  s e c u r e   c d   r i p p e r  █▓▒░
";

/// Built-in `.nfo` template. Placeholders (`%name%`):
///
/// `%logo%`, `%artist%`, `%album%`, `%year%`, `%date%`, `%genre%`,
/// `%label%`, `%catalog%`, `%barcode%`, `%disc%`, `%source%`,
/// `%tracklist%`, `%tracks%`, `%totaltime%`, `%engine%`, `%drive%`,
/// `%offset%`, `%readmode%`, `%accuraterip%`, `%ctdb%`, `%quality%`,
/// `%qualityreasons%`, `%format%`, `%encoder%`, `%replaygain%`,
/// `%preemphasis%`, `%htoa%`, `%size%`, `%ripdate%`, `%discid%`,
/// `%musicbrainz%`, `%notes%`.
///
/// A line whose placeholders all expand to nothing is dropped, so optional
/// fields (label, barcode, …) simply disappear.
pub const DEFAULT_NFO_TEMPLATE: &str = "%logo%
 ══════════════════════════════════════════════════════════════════════════
   %artist% - %album%
 ══════════════════════════════════════════════════════════════════════════

   Artist ..........: %artist%
   Album ...........: %album%
   Year ............: %year%
   Genre ...........: %genre%
   Label ...........: %label%
   Catalog # .......: %catalog%
   Barcode .........: %barcode%
   Disc ............: %disc%
   MusicBrainz .....: %musicbrainz%

 ─── Tracklist ────────────────────────────────────────────────────────────
%tracklist%
 %totaltime%

 ─── Rip ──────────────────────────────────────────────────────────────────
   Ripper ..........: %engine%
   Drive ...........: %drive%
   Read offset .....: %offset%
   Read mode .......: %readmode%
   AccurateRip .....: %accuraterip%
   CTDB ............: %ctdb%
   Quality score ...: %quality%
%qualityreasons%
   Format ..........: %format%
   Encoder .........: %encoder%
   ReplayGain ......: %replaygain%
   Pre-emphasis ....: %preemphasis%
   Hidden track ....: %htoa%
   Total size ......: %size%
   Ripped ..........: %ripdate%
   Disc id .........: %discid%

%notes%
 ═════════════════════════════════ Lime ═══════════════════════════════════
";

/// One tracklist row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NfoTrack {
    pub number: u8,
    /// Per-track artist (compilations); `None` = album artist.
    pub artist: Option<String>,
    pub title: String,
    /// Length in CD frames (1/75 s).
    pub frames: i64,
    /// Short status ("AR 12", "CTDB 31", "suspicious").
    pub status: Option<String>,
}

/// Values for the `.nfo` placeholders (all plain strings; empty = absent).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NfoData {
    pub fields: BTreeMap<String, String>,
    pub tracks: Vec<NfoTrack>,
}

impl NfoData {
    pub fn set(&mut self, key: &str, v: impl Into<String>) {
        self.fields.insert(key.to_string(), v.into());
    }
}

fn mmss(frames: i64) -> String {
    let s = frames.max(0) / 75;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Tracklist block: ` 01. Artist - Title .......... 3:45  [AR 12]`.
pub fn render_tracklist(tracks: &[NfoTrack]) -> String {
    const WIDTH: usize = 64;
    let mut out = String::new();
    for t in tracks {
        let mut name = match &t.artist {
            Some(a) => format!("{a} - {}", t.title),
            None => t.title.clone(),
        };
        let time = mmss(t.frames);
        let room = WIDTH.saturating_sub(time.len() + 8);
        if name.chars().count() > room {
            name = name.chars().take(room.saturating_sub(1)).collect::<String>() + "~";
        }
        let dots = WIDTH.saturating_sub(6 + name.chars().count() + 1 + time.len());
        let line = format!("   {:02}. {} {} {}", t.number, name, ".".repeat(dots.max(1)), time);
        out.push_str(&line);
        if let Some(s) = &t.status {
            out.push_str(&format!("  {s}"));
        }
        out.push('\n');
    }
    out.trim_end_matches('\n').to_string()
}

/// Expand a template. Unknown placeholders are left as they are.
pub fn render_nfo(template: &str, data: &NfoData) -> String {
    let mut values = data.fields.clone();
    values.entry("logo".into()).or_insert_with(|| LIME_LOGO.trim_matches('\n').to_string());
    values.insert("tracklist".into(), render_tracklist(&data.tracks));
    values.entry("tracks".into()).or_insert_with(|| data.tracks.len().to_string());
    let total: i64 = data.tracks.iter().map(|t| t.frames).sum();
    values.entry("totaltime".into()).or_insert_with(|| {
        if data.tracks.is_empty() {
            String::new()
        } else {
            format!("{:>70}", format!("{} tracks, total {}", data.tracks.len(), mmss(total)))
        }
    });
    let mut out = String::new();
    for line in template.replace("\r\n", "\n").split('\n') {
        let mut expanded = String::new();
        let mut had_placeholder = false;
        let mut all_empty = true;
        let mut rest = line;
        while let Some(a) = rest.find('%') {
            let after = &rest[a + 1..];
            match after.find('%') {
                Some(b) if b > 0 && after[..b].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                    let key = &after[..b];
                    expanded.push_str(&rest[..a]);
                    match values.get(&key.to_ascii_lowercase()) {
                        Some(v) => {
                            had_placeholder = true;
                            if !v.trim().is_empty() {
                                all_empty = false;
                            }
                            expanded.push_str(v);
                        }
                        None => {
                            expanded.push('%');
                            expanded.push_str(key);
                            expanded.push('%');
                        }
                    }
                    rest = &after[b + 1..];
                }
                _ => {
                    expanded.push_str(&rest[..a + 1]);
                    rest = after;
                }
            }
        }
        expanded.push_str(rest);
        if had_placeholder && all_empty {
            continue;
        }
        out.push_str(expanded.trim_end());
        out.push('\n');
    }
    out
}

/// Human-readable size ("312.4 MB").
pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.1} kB", b / 1e3)
    } else {
        format!("{bytes} bytes")
    }
}

// ------------------------------------------------------ hash manifests ----

/// CRC-32, MD5 and SHA-256 of a file (one read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashes {
    pub size: u64,
    pub crc32: u32,
    pub md5: String,
    pub sha256: String,
}

pub fn hash_file(path: &Path) -> Result<FileHashes, RipError> {
    let mut f = std::fs::File::open(path)?;
    let mut crc = Crc32::new();
    let mut md5 = Md5::new();
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        crc.update(&buf[..n]);
        md5.update(&buf[..n]);
        sha.update(&buf[..n]);
    }
    Ok(FileHashes { size, crc32: crc.finish(), md5: hex(&md5.finalize()), sha256: hex(&sha.finalize()) })
}

fn rel_name(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).to_string_lossy().replace('/', "\\")
}

/// SFV text (`; comment` header, `name CRC32`, CRLF).
pub fn render_sfv(base: &Path, files: &[(PathBuf, FileHashes)]) -> String {
    let mut s = format!("; Generated by {}: CRC-32 of each file\r\n", crate::ENGINE_VERSION);
    for (p, h) in files {
        s.push_str(&format!("{} {:08X}\r\n", rel_name(base, p), h.crc32));
    }
    s
}

/// `md5sum` / `sha256sum` compatible manifest (`hash *name`).
pub fn render_manifest(base: &Path, files: &[(PathBuf, FileHashes)], sha256: bool) -> String {
    let mut s = String::new();
    for (p, h) in files {
        s.push_str(&format!("{} *{}\r\n", if sha256 { &h.sha256 } else { &h.md5 }, rel_name(base, p)));
    }
    s
}

// --------------------------------------------------------------- verify ---

/// Which check a [`VerifyEntry`] comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CheckKind {
    Sfv,
    Md5,
    Sha256,
    /// Decoded audio vs. the MD5 stored in the FLAC STREAMINFO block.
    FlacMd5,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerifyStatus {
    Ok,
    Mismatch { expected: String, actual: String },
    Missing,
    /// FLAC without a stored MD5 (all zero).
    NoChecksum,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyEntry {
    pub file: PathBuf,
    pub kind: CheckKind,
    /// Manifest the expectation came from (none for FLAC MD5).
    pub manifest: Option<PathBuf>,
    pub status: VerifyStatus,
}

/// Result of [`verify_folder`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub entries: Vec<VerifyEntry>,
}

impl VerifyReport {
    pub fn ok_count(&self) -> usize {
        self.entries.iter().filter(|e| e.status == VerifyStatus::Ok).count()
    }
    pub fn failures(&self) -> impl Iterator<Item = &VerifyEntry> {
        self.entries.iter().filter(|e| !matches!(e.status, VerifyStatus::Ok | VerifyStatus::NoChecksum))
    }
    pub fn all_ok(&self) -> bool {
        !self.entries.is_empty() && self.failures().next().is_none()
    }
    /// One line per entry plus a summary line.
    pub fn render(&self) -> String {
        let mut s = String::new();
        for e in &self.entries {
            let st = match &e.status {
                VerifyStatus::Ok => "OK".to_string(),
                VerifyStatus::Mismatch { expected, actual } => format!("MISMATCH (expected {expected}, got {actual})"),
                VerifyStatus::Missing => "MISSING".into(),
                VerifyStatus::NoChecksum => "no MD5 stored".into(),
                VerifyStatus::Error(x) => format!("ERROR {x}"),
            };
            s.push_str(&format!("{:<8} {}  {st}\n", format!("{:?}", e.kind), e.file.display()));
        }
        let bad = self.failures().count();
        s.push_str(&format!("{} check(s), {} OK, {} failed\n", self.entries.len(), self.ok_count(), bad));
        s
    }
}

/// Progress callback for [`verify_folder`]: (done, total, current file).
pub type VerifyProgress<'a> = &'a mut dyn FnMut(usize, usize, &Path);

/// Check every `.sfv`, `.md5` and `.sha256` manifest in `dir` (not
/// recursive) and the internal MD5 of every `.flac` file in `dir`.
pub fn verify_folder(dir: &Path, progress: VerifyProgress<'_>) -> Result<VerifyReport, RipError> {
    let mut manifests = Vec::new();
    let mut flacs = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        match p.extension().and_then(|x| x.to_str()).map(|x| x.to_ascii_lowercase()).as_deref() {
            Some("sfv") => manifests.push((p, CheckKind::Sfv)),
            Some("md5") => manifests.push((p, CheckKind::Md5)),
            Some("sha256") => manifests.push((p, CheckKind::Sha256)),
            Some("flac") => flacs.push(p),
            _ => {}
        }
    }
    manifests.sort();
    flacs.sort();
    let mut jobs: Vec<(PathBuf, CheckKind, Option<PathBuf>, Option<String>)> = Vec::new();
    for (m, kind) in &manifests {
        let text = String::from_utf8_lossy(&std::fs::read(m)?).into_owned();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(';') && !l.starts_with('#')) {
            let (name, expected) = match kind {
                CheckKind::Sfv => match line.rsplit_once(char::is_whitespace) {
                    Some((n, c)) => (n.trim().to_string(), c.trim().to_ascii_uppercase()),
                    None => continue,
                },
                _ => match line.split_once(char::is_whitespace) {
                    Some((h, n)) => (n.trim().trim_start_matches('*').to_string(), h.trim().to_ascii_lowercase()),
                    None => continue,
                },
            };
            let file = dir.join(name.replace('\\', std::path::MAIN_SEPARATOR_STR));
            jobs.push((file, *kind, Some(m.clone()), Some(expected)));
        }
    }
    for f in &flacs {
        jobs.push((f.clone(), CheckKind::FlacMd5, None, None));
    }
    let total = jobs.len();
    let mut cache: BTreeMap<PathBuf, Result<FileHashes, String>> = BTreeMap::new();
    let mut report = VerifyReport::default();
    for (i, (file, kind, manifest, expected)) in jobs.into_iter().enumerate() {
        progress(i, total, &file);
        let status = if kind == CheckKind::FlacMd5 {
            match flac_md5_check(&file) {
                Ok(None) => VerifyStatus::NoChecksum,
                Ok(Some((stored, actual))) if stored == actual => VerifyStatus::Ok,
                Ok(Some((stored, actual))) => VerifyStatus::Mismatch { expected: stored, actual },
                Err(e) => VerifyStatus::Error(e.to_string()),
            }
        } else if !file.is_file() {
            VerifyStatus::Missing
        } else {
            let h = cache.entry(file.clone()).or_insert_with(|| hash_file(&file).map_err(|e| e.to_string()));
            match h {
                Err(e) => VerifyStatus::Error(e.clone()),
                Ok(h) => {
                    let actual = match kind {
                        CheckKind::Sfv => format!("{:08X}", h.crc32),
                        CheckKind::Md5 => h.md5.clone(),
                        _ => h.sha256.clone(),
                    };
                    let expected = expected.unwrap_or_default();
                    if actual == expected {
                        VerifyStatus::Ok
                    } else {
                        VerifyStatus::Mismatch { expected, actual }
                    }
                }
            }
        };
        report.entries.push(VerifyEntry { file, kind, manifest, status });
    }
    progress(total, total, dir);
    Ok(report)
}

/// MD5 stored in a FLAC STREAMINFO block (`None` if all zero).
pub fn flac_stored_md5(path: &Path) -> Result<Option<String>, RipError> {
    let mut head = [0u8; 42];
    std::fs::File::open(path)?.read_exact(&mut head)?;
    if &head[..4] != b"fLaC" || head[4] & 0x7F != 0 {
        return Err(RipError::Parse("not a FLAC file".into()));
    }
    let md5 = &head[26..42];
    Ok(md5.iter().any(|&b| b != 0).then(|| hex(md5)))
}

/// `(stored, computed)` MD5 of the decoded audio, `None` when no MD5 is stored.
pub fn flac_md5_check(path: &Path) -> Result<Option<(String, String)>, RipError> {
    let Some(stored) = flac_stored_md5(path)? else { return Ok(None) };
    let mut r = claxon::FlacReader::open(path).map_err(|e| RipError::Parse(format!("FLAC: {e}")))?;
    let bytes_per = (r.streaminfo().bits_per_sample as usize).div_ceil(8);
    let mut md5 = Md5::new();
    let mut buf = Vec::with_capacity(1 << 16);
    for s in r.samples() {
        let v = s.map_err(|e| RipError::Parse(format!("FLAC decode: {e}")))?;
        buf.extend_from_slice(&v.to_le_bytes()[..bytes_per]);
        if buf.len() >= 1 << 16 {
            md5.update(&buf);
            buf.clear();
        }
    }
    md5.update(&buf);
    Ok(Some((stored, hex(&md5.finalize()))))
}

/// The `data` chunk of a RIFF/WAVE file.
pub fn wav_data(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut p = 12;
    while p + 8 <= bytes.len() {
        let id = &bytes[p..p + 4];
        let len = u32::from_le_bytes([bytes[p + 4], bytes[p + 5], bytes[p + 6], bytes[p + 7]]) as usize;
        if id == b"data" {
            return bytes.get(p + 8..(p + 8 + len).min(bytes.len()));
        }
        p += 8 + len + (len & 1);
    }
    None
}

/// Image file extension for a MIME type.
pub fn image_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "jpg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp437_roundtrip_and_logo_width() {
        let s = "Café ░▒▓█ ═║╔ Motörhead – “Ace”";
        let b = to_cp437(s);
        assert_eq!(from_cp437(&b), "Café ░▒▓█ ═║╔ Motörhead - \"Ace\"");
        for l in LIME_LOGO.lines() {
            assert!(l.chars().count() <= 80, "{l}");
            assert!(!to_cp437(l).contains(&b'?'), "logo line not CP437: {l}");
        }
        assert!(!to_cp437(DEFAULT_NFO_TEMPLATE).contains(&b'?'));
        assert_eq!(CP437_HIGH.chars().count(), 128);
    }

    #[test]
    fn template_drops_empty_lines() {
        let mut d = NfoData::default();
        d.set("artist", "A");
        d.set("album", "B");
        d.set("label", "");
        d.tracks.push(NfoTrack { number: 1, title: "One".into(), frames: 75 * 61, ..Default::default() });
        d.tracks.push(NfoTrack { number: 2, artist: Some("Guest".into()), title: "Two".into(), frames: 75 * 5, status: Some("AR 3".into()) });
        let out = render_nfo("x %artist% - %album%\nLabel: %label%\n%tracklist%\n100%% %unknown%\n", &d);
        assert!(out.starts_with("x A - B\n"));
        assert!(!out.contains("Label"));
        assert!(out.contains("   01. One ") && out.contains(" 1:01\n"));
        assert!(out.contains("   02. Guest - Two ") && out.contains("0:05  AR 3"));
        assert!(out.contains("100%% %unknown%"));
    }

    #[test]
    fn manifests_and_verify() {
        let dir = std::env::temp_dir().join(format!("lime-rip-extras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("01 - a.wav");
        std::fs::write(&a, b"hello world").unwrap();
        let h = hash_file(&a).unwrap();
        assert_eq!(h.crc32, 0x0D4A_1185);
        assert_eq!(h.md5, "5eb63bbbe01eeed093cb22bb8f5acdc3");
        let files = vec![(a.clone(), h)];
        std::fs::write(dir.join("x.sfv"), render_sfv(&dir, &files)).unwrap();
        std::fs::write(dir.join("x.md5"), render_manifest(&dir, &files, false)).unwrap();
        std::fs::write(dir.join("x.sha256"), render_manifest(&dir, &files, true)).unwrap();
        let rep = verify_folder(&dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(rep.entries.len(), 3);
        assert!(rep.all_ok(), "{}", rep.render());
        std::fs::write(&a, b"hello worle").unwrap();
        let rep = verify_folder(&dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(rep.failures().count(), 3);
        std::fs::remove_file(&a).unwrap();
        let rep = verify_folder(&dir, &mut |_, _, _| {}).unwrap();
        assert!(rep.entries.iter().all(|e| e.status == VerifyStatus::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
