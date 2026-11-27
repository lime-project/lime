//! Checking downloaded files before they leave staging (worker thread).
//!
//! Every finished download of a job is checked here: songs by their real
//! contents (magic bytes, then Lime's decoders: codec, lossless, sample
//! rate, bit depth, length, a full decode, FLAC's MD5) against the job's
//! search filter and what the peer advertised; text sidecars for being
//! text; folder pictures by their content (a real JPEG/PNG/WebP/GIF/BMP,
//! whatever the name says), decoded under strict limits and re-encoded
//! from pixels into the album folder (`check_image`; the downloaded
//! original never leaves Lime's quarantine). The decisions are
//! `lime_slsk::verify`'s. Files that fail move to
//! a private "Soulseek Rejected" folder (cleaned up after a week) and the
//! job finishes with the rest; only checked files are ever handed to the
//! download / watch folder.

use lime_slsk::cover::{classify, FileClass, MAX_IMAGE_BYTES, MAX_SIDECAR_BYTES};
use lime_slsk::verify::{self, Container, Measured, Problem, Rejection};
use lime_slsk::{FileEntry, Filter};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Duration;

/// Holding area for rejected files, removed after this long.
pub const KEEP_REJECTED: Duration = Duration::from_secs(7 * 24 * 3600);

/// One file to check.
pub struct Task {
    pub job: u64,
    pub file: usize,
    pub path: PathBuf,
    pub adv: FileEntry,
    pub filter: Filter,
    pub check_filter: bool,
    pub md5: bool,
    /// Folder pictures: the album (sub)folder the re-encoded copy goes
    /// into (`path` is the untrusted original in quarantine).
    pub out_dir: Option<PathBuf>,
}

/// A finished check.
pub struct Done {
    pub job: u64,
    pub file: usize,
    pub path: PathBuf,
    pub result: Result<String, Rejection>,
    /// Folder pictures: the saved re-encoded copy.
    pub clean: Option<PathBuf>,
}

static QUEUE: Mutex<Option<Sender<Task>>> = Mutex::new(None);
static RESULTS: Mutex<Vec<Done>> = Mutex::new(Vec::new());

/// Queue a check; the UI is woken (`WM_APP_SLSK`, wparam 2) when it's done.
pub fn submit(t: Task) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.is_none() {
        let (tx, rx) = channel::<Task>();
        // A few checkers so a full decode of one big file never holds up
        // the files behind it (downloads themselves never wait for checks).
        let rx = std::sync::Arc::new(Mutex::new(rx));
        let n = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(1).clamp(1, 3);
        let mut spawned = Err(std::io::Error::other("no checker"));
        for i in 0..n {
            let rx = rx.clone();
            let r = std::thread::Builder::new().name(format!("lime slsk check {i}")).spawn(move || loop {
                let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok(t) = next else { break };
                let (result, clean) = run(&t);
                RESULTS.lock().unwrap_or_else(|e| e.into_inner()).push(Done { job: t.job, file: t.file, path: t.path, result, clean });
                super::conn::post(2);
            });
            if r.is_ok() || spawned.is_err() {
                spawned = r.map(|_| ());
            }
        }
        if spawned.is_err() {
            // No worker: let the file through unchecked rather than hang
            // (never a picture: only re-encoded copies are ever kept).
            let result = if t.out_dir.is_some() { Err(not_checked(&t.adv)) } else { Ok("not checked".into()) };
            RESULTS.lock().unwrap_or_else(|e| e.into_inner()).push(Done { job: t.job, file: t.file, path: t.path, result, clean: None });
            super::conn::post(2);
            return;
        }
        *q = Some(tx);
    }
    if let Some(tx) = q.as_ref() {
        let _ = tx.send(t);
    }
}

/// Finished checks (UI thread).
pub fn drain() -> Vec<Done> {
    std::mem::take(&mut *RESULTS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn not_checked(adv: &FileEntry) -> Rejection {
    Rejection { problem: Problem::NotImage, reason: "rejected. Lime could not check this picture.".into(), short: "not checked".into(), details: format!("File: {}\nNo checker could be started; unchecked pictures are never kept.", adv.path) }
}

/// Check one file (worker thread): the result and, for a folder picture,
/// its saved re-encoded copy.
pub fn run(t: &Task) -> (Result<String, Rejection>, Option<PathBuf>) {
    match &t.out_dir {
        Some(out) => match check_image(&t.path, &t.adv, out) {
            Ok((summary, clean)) => (Ok(summary), Some(clean)),
            Err(r) => (Err(r), None),
        },
        None => (check(t), None),
    }
}

/// Check one song or sidecar (worker thread).
pub fn check(t: &Task) -> Result<String, Rejection> {
    let size = std::fs::metadata(&t.path).map(|m| m.len()).unwrap_or(0);
    match classify(&t.adv.path, t.adv.size) {
        FileClass::Audio => {
            let (sniffed, mpeg) = verify::sniff_path_detail(&t.path).unwrap_or((Container::Unknown, None));
            let filter = if t.check_filter { t.filter.clone() } else { Filter::default() };
            let mut adv = t.adv.clone();
            if !t.check_filter {
                // Only the safety and integrity checks: nothing advertised.
                adv.attrs.clear();
                adv.size = 0;
            }
            match measure(&t.path, size, t.md5).map(|m| Measured { mpeg, ..m }) {
                Ok(m) => verify::judge_audio(&adv, size, sniffed, Ok(&m), &filter),
                // Undecodable, but the bytes are another format than the
                // name says: report what they are (the frame header facts).
                Err(_) if mpeg.is_some() && !verify::claimed(&adv.ext()).contains(&sniffed) => {
                    let m = Measured { codec: sniffed.name().into(), lossless: Some(!sniffed.always_lossy()), mpeg, ..Default::default() };
                    verify::judge_audio(&adv, size, sniffed, Ok(&m), &filter)
                }
                Err(e) => verify::judge_audio(&adv, size, sniffed, Err(&e), &filter),
            }
        }
        FileClass::Sidecar => {
            let bytes = read_limited(&t.path, MAX_SIDECAR_BYTES + 1).unwrap_or_default();
            verify::check_text(&bytes, MAX_SIDECAR_BYTES).map(|_| "plain text".to_string()).map_err(|(reason, short)| Rejection {
                problem: Problem::NotText,
                reason,
                short,
                details: format!("File: {}\nSize: {size} bytes\nFirst bytes: {}\nText files that come with an album are never opened or run; they must be plain text.", t.adv.path, bytes.iter().take(16).map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")),
            })
        }
        // Pictures only ever through `check_image` (into quarantine).
        FileClass::Image => Err(not_checked(&t.adv)),
        // Nothing else is fetched.
        FileClass::Skip => Ok("not checked".into()),
    }
}

/// Decode limits for folder pictures: large scans are accepted (up to
/// `MAX_IMAGE_BYTES`), decoding stays bounded (10000 px a side, 256 MiB),
/// big ones are downscaled to 4000 px; lossless sources stay PNG.
pub fn folder_image_limits() -> lime_art::sanitize::Limits {
    lime_art::sanitize::Limits { max_input_bytes: MAX_IMAGE_BYTES, max_out_dim: 4000, extended: true, keep_lossless: true, ..Default::default() }
}

/// Check a downloaded folder picture (worker thread): its name, size and
/// content ([`verify::judge_image`]: a picture, whatever the extension
/// says), then decode it under [`folder_image_limits`] and re-encode it
/// from pixels. The clean copy is saved in `out_dir` under the original
/// (sanitized) name with the real type's extension (a PNG named `.jpg`
/// becomes `.png`), never over an existing file; the untrusted original is
/// deleted. Returns the summary and the saved copy.
pub fn check_image(raw: &Path, adv: &FileEntry, out_dir: &Path) -> Result<(String, PathBuf), Rejection> {
    let size = std::fs::metadata(raw).map(|m| m.len()).unwrap_or(0);
    let bytes = read_limited(raw, MAX_IMAGE_BYTES + 1).unwrap_or_default();
    let head = &bytes[..bytes.len().min(64)];
    let kind = verify::judge_image(adv, size.max(bytes.len() as u64), head, MAX_IMAGE_BYTES)?;
    let limits = folder_image_limits();
    let mut tries = 0;
    let clean = loop {
        match lime_art::sanitize::sanitize(bytes.clone(), &limits) {
            // Other pictures are being decoded right now: wait a moment
            // rather than turn a fine picture away.
            Err(e) if e.to_string().contains("too many images") && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
            r => break r,
        }
    };
    let clean = clean.map_err(|e| verify::image_decode_rejection(adv, size, head, kind, &e.to_string()))?;
    drop(bytes);
    let name = lime_slsk::cover::sanitize_component(lime_slsk::model::base_name(&adv.path));
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i + 1..].to_ascii_lowercase()),
        _ => (name.clone(), String::new()),
    };
    // Keep the name's own spelling when it already says the output type.
    let ext = match (clean.ext, ext.as_str()) {
        ("jpg", "jpg" | "jpeg") | ("png", "png") => ext.clone(),
        (out, _) => out.to_string(),
    };
    let saved = save_new(out_dir, &stem, &ext, &clean.bytes).map_err(|e| Rejection {
        problem: Problem::NotImage,
        reason: format!("rejected. The checked picture could not be saved: {e}."),
        short: "could not be saved".into(),
        details: format!("File: {}\nFolder: {}\nError: {e}", adv.path, out_dir.display()),
    })?;
    let _ = std::fs::remove_file(raw);
    let claimed = adv.ext();
    let mut parts = vec![format!("{} \u{d7} {}", clean.width, clean.height)];
    if verify::ImageType::from_ext(&claimed) != Some(kind) {
        parts.insert(0, format!("{} content (named .{claimed})", kind.name()));
    } else {
        parts.insert(0, kind.name().to_string());
    }
    if kind == verify::ImageType::Gif {
        parts.push("first frame".into());
    }
    parts.push("re-encoded".into());
    let saved_name = saved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !saved_name.eq_ignore_ascii_case(lime_slsk::model::base_name(&adv.path)) {
        parts.push(format!("saved as {saved_name}"));
    }
    Ok((parts.join(" \u{b7} "), saved))
}

/// Write `bytes` as `<stem>.<ext>` in `dir` (created when needed), or
/// `<stem> (2).<ext>`… if taken: never over an existing file.
fn save_new(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    for i in 1..1000 {
        let name = match (i, ext.is_empty()) {
            (1, true) => stem.to_string(),
            (1, false) => format!("{stem}.{ext}"),
            (_, true) => format!("{stem} ({i})"),
            (_, false) => format!("{stem} ({i}).{ext}"),
        };
        let p = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(bytes).and_then(|_| f.flush()) {
                    drop(f);
                    let _ = std::fs::remove_file(&p);
                    return Err(e);
                }
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free file name"))
}

fn read_limited(p: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut v = Vec::new();
    std::fs::File::open(p)?.take(max).read_to_end(&mut v)?;
    Ok(v)
}

/// "flac" → "FLAC", "pcm_s16le" → "PCM".
pub fn codec_name(short: &str) -> String {
    match short {
        "flac" => "FLAC".into(),
        "mp3" | "mp2" | "mp1" => short.to_ascii_uppercase(),
        "aac" => "AAC".into(),
        "alac" => "ALAC".into(),
        "vorbis" => "Vorbis".into(),
        "opus" => "Opus".into(),
        "wavpack" => "WavPack".into(),
        s if s.starts_with("pcm_") => "PCM".into(),
        s => s.to_ascii_uppercase(),
    }
}

/// The stream as Lime's decoders see it; formats symphonia can't decode
/// (Opus, APE, WMA, …) fall back to the tag reader's properties.
fn measure(path: &Path, size: u64, md5: bool) -> Result<Measured, String> {
    let bitrate = |secs: f64| (secs > 0.5).then(|| (size as f64 * 8.0 / secs / 1000.0).round() as u32);
    match lime_audio::check::check_stream(path, md5, 4.0 * 3600.0) {
        Ok(c) => {
            let secs = if c.decoded_secs > 0.0 { c.decoded_secs } else { c.expected_secs.unwrap_or(0.0) };
            Ok(Measured {
                codec: codec_name(&c.codec),
                lossless: Some(c.lossless),
                sample_rate: c.sample_rate,
                bit_depth: c.bit_depth.filter(|_| c.lossless),
                channels: c.channels,
                expected_secs: c.expected_secs,
                decoded_secs: Some(c.decoded_secs),
                decode_errors: c.decode_errors,
                first_error_at: c.first_error_at,
                broken_at: c.broken_at,
                bitrate_kbps: bitrate(secs),
                md5_ok: c.md5_ok,
                mpeg: None,
            })
        }
        Err(decode_err) => match lime_tags::read(path) {
            Ok(m) if m.duration_ms > 0 => {
                let lossless = matches!(m.codec.to_ascii_lowercase().as_str(), "flac" | "alac" | "ape" | "wavpack" | "wav" | "aiff" | "pcm" | "tta" | "dsd");
                let secs = m.duration_ms as f64 / 1000.0;
                Ok(Measured {
                    codec: m.codec.clone(),
                    lossless: Some(lossless),
                    sample_rate: m.sample_rate,
                    bit_depth: m.bit_depth.map(u32::from).filter(|_| lossless),
                    channels: m.channels.map(u32::from),
                    expected_secs: Some(secs),
                    decoded_secs: None,
                    bitrate_kbps: m.bitrate_kbps.or(bitrate(secs)),
                    ..Default::default()
                })
            }
            Ok(_) => Err(decode_err),
            Err(e) => Err(format!("{decode_err}; tags: {e}")),
        },
    }
}

/// Lime's private holding area for rejected files.
pub fn rejected_dir() -> PathBuf {
    lime_db::paths::local_dir().unwrap_or_else(std::env::temp_dir).join("Soulseek Rejected")
}

/// Move a rejected file out of staging into `dir` (never overwriting).
/// Returns where it went; on failure the file is deleted so it can't
/// reach the library.
pub fn hold(path: &Path, dir: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_os_string();
    let _ = std::fs::create_dir_all(dir);
    let mut to = dir.join(&name);
    let mut i = 2;
    while to.exists() && i < 100 {
        to = dir.join(format!("{} ({i})", name.to_string_lossy()));
        i += 1;
    }
    if std::fs::rename(path, &to).is_ok() {
        return Some(to);
    }
    if std::fs::copy(path, &to).is_ok() {
        let _ = std::fs::remove_file(path);
        return Some(to);
    }
    let _ = std::fs::remove_file(path);
    None
}

/// "Keep anyway": move a held file to `dir` (created when needed) under
/// its own name, never overwriting.
pub fn release(held: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = lime_slsk::cover::sanitize_component(name);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    let mut to = dir.join(&name);
    let mut i = 2;
    while to.exists() {
        to = dir.join(format!("{stem} ({i}){ext}"));
        i += 1;
    }
    if std::fs::rename(held, &to).is_err() {
        std::fs::copy(held, &to)?;
        let _ = std::fs::remove_file(held);
    }
    Ok(to)
}

/// Startup: remove held files older than a week (other runs' folders).
pub fn sweep() {
    std::thread::spawn(|| {
        let Ok(rd) = std::fs::read_dir(rejected_dir()) else { return };
        let me = format!("{}-", std::process::id());
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= KEEP_REJECTED);
            if old && !e.file_name().to_string_lossy().starts_with(&me) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use lime_rip::encode::{EncoderFactory, FlacFormat, TrackTags};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-verify-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pcm(secs: f32) -> Vec<u8> {
        let n = (44_100.0 * secs) as usize;
        let mut v = Vec::with_capacity(n * 4);
        for i in 0..n {
            let s = ((i as f32 * 0.05).sin() * 3000.0) as i16;
            v.extend_from_slice(&s.to_le_bytes());
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    fn flac(path: &Path, secs: f32) {
        let mut e = FlacFormat::default().create(path).unwrap();
        e.write_pcm(&pcm(secs)).unwrap();
        e.finish(&TrackTags::default()).unwrap();
    }

    fn task(path: &Path, name: &str, filter: Filter) -> Task {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Task { job: 1, file: 0, path: path.to_path_buf(), adv: FileEntry { path: format!("Music\\Album\\{name}"), size, extension: String::new(), attrs: vec![] }, filter, check_filter: true, md5: true, out_dir: None }
    }

    /// Real files through the real decoders: a good FLAC passes with its
    /// checksum, a truncated one and one with a wrong MD5 are damaged, an
    /// MP3-looking file named .flac is not lossless, a binary .txt fails.
    #[test]
    fn real_files() {
        let d = tmp("real");
        let good = d.join("01 - Good.flac");
        flac(&good, 3.0);
        let ok = check(&task(&good, "01 - Good.flac", Filter { lossless_only: true, ..Default::default() })).unwrap();
        assert!(ok.contains("FLAC") && ok.contains("MD5 OK"), "{ok}");

        let bytes = std::fs::read(&good).unwrap();
        let cut = d.join("02 - Cut.flac");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        let r = check(&task(&cut, "02 - Cut.flac", Filter::default())).unwrap_err();
        assert_eq!(r.problem, Problem::Damaged, "{r:?}");
        assert!(r.reason.contains("truncated") || r.reason.contains("decoding fails"), "{}", r.reason);

        // STREAMINFO MD5 lives at bytes 26..42.
        let mut bad = bytes.clone();
        bad[30] ^= 0x55;
        let badp = d.join("03 - Bad.flac");
        std::fs::write(&badp, &bad).unwrap();
        let r = check(&task(&badp, "03 - Bad.flac", Filter::default())).unwrap_err();
        assert!(r.reason.starts_with("FLAC checksum mismatch."), "{}", r.reason);
        // With "Verify FLAC checksums" off it passes.
        let mut t = task(&badp, "03 - Bad.flac", Filter::default());
        t.md5 = false;
        assert!(check(&t).is_ok());

        let fake = d.join("04 - Fake.flac");
        let mut mp3 = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        for _ in 0..50 {
            mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x40]);
            mp3.extend_from_slice(&[0x11; 413]);
        }
        std::fs::write(&fake, &mp3).unwrap();
        let r = check(&task(&fake, "04 - Fake.flac", Filter::default())).unwrap_err();
        assert!(r.reason.starts_with("rejected. The content is MP3 (MPEG-1 Layer III, 128 kbps CBR, 44.1 kHz, joint stereo)."), "{}", r.reason);

        let txt = d.join("notes.txt");
        std::fs::write(&txt, b"MZ\x90\0\x03\0\0\0\x04\0").unwrap();
        let r = check(&task(&txt, "notes.txt", Filter::default())).unwrap_err();
        assert_eq!(r.problem, Problem::NotText);
        let cue = d.join("album.cue");
        std::fs::write(&cue, b"FILE \"01 - Good.flac\" WAVE\r\n").unwrap();
        assert!(check(&task(&cue, "album.cue", Filter::default())).is_ok());

        // Holding and releasing never overwrite.
        let held = hold(&fake, &d.join("held")).unwrap();
        assert!(!fake.exists() && held.exists());
        let back = release(&held, &d, "04 - Fake.flac").unwrap();
        assert_eq!(back, fake);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn codec_names() {
        assert_eq!(codec_name("flac"), "FLAC");
        assert_eq!(codec_name("pcm_s24le"), "PCM");
        assert_eq!(codec_name("mp3"), "MP3");
    }

    // ------------------------------------------------------- folder pictures --

    fn jpeg_of(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 5) as u8, (y * 7) as u8, 90]));
        let mut v = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut v, 90).encode_image(&img).unwrap();
        v
    }

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        use image::ImageEncoder;
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 200]));
        let mut v = Vec::new();
        image::codecs::png::PngEncoder::new(&mut v).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8).unwrap();
        v
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }

    /// A PNG whose header claims 100000 × 100000 RGBA (a decompression
    /// bomb: tiny file, 40 GB of pixels).
    fn bomb_png() -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut chunk = |ty: &[u8; 4], data: &[u8]| {
            v.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = ty.to_vec();
            body.extend_from_slice(data);
            v.extend_from_slice(&body);
            v.extend_from_slice(&crc32(&body).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &[0x78, 0x9C, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01]);
        chunk(b"IEND", &[]);
        v
    }

    /// A JPEG with EXIF (GPS-like payload) and a ZIP appended after EOI.
    fn polyglot_jpeg() -> Vec<u8> {
        let mut j = jpeg_of(32, 24);
        let exif = b"Exif\0\0MM\0*\0\0\0\x08SECRET-GPS";
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(exif);
        j.splice(2..2, app1);
        j.extend_from_slice(b"PK\x03\x04\x14\0\0\0evil.js;alert(1)PK\x05\x06\0\0\0\0");
        j
    }

    const ZIP: &[u8] = b"PK\x03\x04\x14\0\0\0\x08\0payload.exe MZ\x90\0";
    const EXE: &[u8] = b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xFF\xFF\0\0 pretend program";

    /// The test folder: (path below the album, bytes).
    fn folder_pictures() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("front.jpg", jpeg_of(64, 64)),
            ("back.png", png_of(40, 30)),
            ("Scans/inlay.jpg", jpeg_of(50, 20)),
            ("Scans/disc.png", png_of(16, 16)),
            ("fake.jpg", png_of(20, 20)),
            ("cover.jpg", EXE.to_vec()),
            ("art.jpg", ZIP.to_vec()),
            ("bomb.png", bomb_png()),
            ("appended.jpg", polyglot_jpeg()),
        ]
    }

    /// Every file below `d` as "sub/name".
    fn tree(d: &Path) -> Vec<String> {
        fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else {
                    out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut v = Vec::new();
        walk(d, d, &mut v);
        v.sort();
        v
    }

    /// Asserts on the album folder after the pictures' checks: only clean
    /// re-encodes, under their names (a PNG named .jpg as .png), nothing of
    /// the appended ZIP / EXIF, nothing executable.
    fn assert_clean_album(album: &Path, results: &[(String, Result<String, Rejection>)]) {
        let r = |n: &str| results.iter().find(|(x, _)| x == n).map(|(_, r)| r.clone()).unwrap();
        for ok in ["front.jpg", "back.png", "Scans/inlay.jpg", "Scans/disc.png", "fake.jpg", "appended.jpg"] {
            assert!(r(ok).is_ok(), "{ok}: {:?}", r(ok));
        }
        let fake = r("fake.jpg").unwrap();
        assert!(fake.starts_with("PNG content (named .jpg)") && fake.ends_with("saved as fake.png"), "{fake}");
        assert!(r("front.jpg").unwrap().starts_with("JPEG \u{b7} 64 \u{d7} 64"), "{}", r("front.jpg").unwrap());
        let exe = r("cover.jpg").unwrap_err();
        assert_eq!(exe.problem, Problem::NotImage);
        assert!(exe.reason.starts_with("rejected. The content is a Windows program (MZ header) with a .jpg name"), "{}", exe.reason);
        assert!(exe.details.contains("First bytes: 4D 5A 90 00"), "{}", exe.details);
        let zip = r("art.jpg").unwrap_err();
        assert!(zip.reason.starts_with("rejected. The content is a ZIP archive"), "{}", zip.reason);
        let bomb = r("bomb.png").unwrap_err();
        assert_eq!(bomb.short, "PNG too large to decode", "{}", bomb.reason);
        assert_eq!(tree(album).into_iter().filter(|n| !n.ends_with(".flac") && !n.ends_with(".cue")).collect::<Vec<_>>(), ["Scans/disc.png", "Scans/inlay.jpg", "appended.jpg", "back.png", "fake.png", "front.jpg"]);
        for n in tree(album) {
            if n.ends_with(".flac") || n.ends_with(".cue") {
                continue;
            }
            let b = std::fs::read(album.join(&n)).unwrap();
            assert!(lime_art::sanitize::sniff(&b).is_some(), "{n} is a JPEG/PNG");
            assert!(!b.starts_with(b"MZ") && !b.windows(4).any(|w| w == b"PK\x03\x04"), "{n}");
            assert!(!b.windows(4).any(|w| w == b"Exif") && !b.windows(6).any(|w| w == b"SECRET"), "{n}: metadata survived");
            assert!(image::load_from_memory(&b).is_ok(), "{n} decodes");
        }
        // The polyglot ends right at the JPEG end-of-image marker.
        let a = std::fs::read(album.join("appended.jpg")).unwrap();
        assert_eq!(&a[a.len() - 2..], &[0xFF, 0xD9]);
        assert_eq!(&std::fs::read(album.join("fake.png")).unwrap()[..4], b"\x89PNG");
    }

    /// Folder pictures through the real check: content sniff, strict
    /// decode, re-encode from pixels into the album folder; originals stay
    /// in quarantine only until checked.
    #[test]
    fn folder_pictures_are_checked_and_reencoded() {
        let d = tmp("pics");
        let (q, album) = (d.join("q"), d.join("Album"));
        let mut results = Vec::new();
        for (rel, bytes) in folder_pictures() {
            let raw = q.join(rel);
            std::fs::create_dir_all(raw.parent().unwrap()).unwrap();
            std::fs::write(&raw, &bytes).unwrap();
            let sub = Path::new(rel).parent().unwrap_or(Path::new(""));
            let adv = FileEntry { path: format!("@@u\\Music\\Album\\{}", rel.replace('/', "\\")), size: bytes.len() as u64, extension: String::new(), attrs: vec![] };
            let t = Task { job: 1, file: 0, path: raw.clone(), adv, filter: Filter::default(), check_filter: true, md5: true, out_dir: Some(album.join(sub)) };
            let started = std::time::Instant::now();
            let (r, clean) = run(&t);
            assert!(started.elapsed() < Duration::from_secs(10), "{rel} took {:?}", started.elapsed());
            assert_eq!(r.is_ok(), clean.is_some());
            // Checked originals are gone; rejected ones wait to be held.
            assert_eq!(raw.exists(), r.is_err(), "{rel}");
            results.push((rel.to_string(), r));
        }
        assert_clean_album(&album, &results);
        // Never over an existing file: a second front.jpg gets a new name.
        let raw = q.join("front.jpg");
        std::fs::write(&raw, jpeg_of(8, 8)).unwrap();
        let adv = FileEntry { path: "@@u\\Music\\Album\\front.jpg".into(), size: 100, extension: String::new(), attrs: vec![] };
        let (s, clean) = check_image(&raw, &adv, &album).unwrap();
        assert_eq!(clean, album.join("front (2).jpg"));
        assert!(s.ends_with("saved as front (2).jpg"), "{s}");
        assert_eq!(image::load_from_memory(&std::fs::read(album.join("front.jpg")).unwrap()).unwrap().width(), 64, "first one untouched");
        // A picture task never passes unchecked through the song path.
        let t = Task { job: 1, file: 0, path: raw, adv: FileEntry { path: "M\\A\\x.jpg".into(), size: 5, extension: String::new(), attrs: vec![] }, filter: Filter::default(), check_filter: true, md5: true, out_dir: None };
        assert_eq!(check(&t).unwrap_err().problem, Problem::NotImage);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// End to end over the loopback mock: a peer shares an album with
    /// pictures (good, disguised, bombs, polyglots) in the folder and in a
    /// "Scans" subfolder, plus a second disc with its own scans. The whole
    /// folder download fetches the songs, the sidecar and every picture
    /// (into quarantine), never the program or the other disc; only clean
    /// re-encoded pictures reach the album, and the front picture becomes
    /// cover.jpg (the folder's own "cover.jpg" was a program).
    #[test]
    fn e2e_mock_whole_folder_keeps_only_clean_pictures() {
        use super::super::cover::{self, CoverTask, Source};
        use super::super::mock::MockServer;
        use lime_slsk::cover::{artwork_images, plan_download, FileClass};
        use lime_slsk::{Client, ClientConfig, DownloadState, Event, Password, ShareConfig, SharedFolder};
        use std::net::{IpAddr, Ipv4Addr};
        use std::time::Instant;

        let root = tmp("e2e-pics");
        let album = root.join("share").join("Artist").join("Album (2020)");
        std::fs::create_dir_all(album.join("Scans")).unwrap();
        std::fs::create_dir_all(album.join("CD2").join("Scans")).unwrap();
        let song = |seed: u8| (0..60_000).map(|i| ((i * 31 + seed as usize) % 251) as u8).collect::<Vec<u8>>();
        std::fs::write(album.join("01 - One.flac"), song(1)).unwrap();
        std::fs::write(album.join("02 - Two.flac"), song(2)).unwrap();
        std::fs::write(album.join("album.cue"), b"FILE \"01 - One.flac\" WAVE\r\n").unwrap();
        std::fs::write(album.join("cover.jpg.exe"), EXE).unwrap();
        std::fs::write(album.join("CD2").join("01 - Three.flac"), song(3)).unwrap();
        std::fs::write(album.join("CD2").join("Scans").join("cd2.jpg"), jpeg_of(8, 8)).unwrap();
        for (rel, bytes) in folder_pictures() {
            std::fs::write(album.join(rel), bytes).unwrap();
        }

        let server = MockServer::start().unwrap();
        let cfg = |user: &str| {
            let mut c = ClientConfig::new(user, Password::new(format!("pw-{user}")));
            c.server = server.addr.to_string();
            c.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
            c.listen_port = 0;
            c.upnp = false;
            c.download_dir = root.join(user).join("complete");
            c.incomplete_dir = root.join(user).join("incomplete");
            c.retry_base = Duration::from_millis(300);
            c.connect_timeout = Duration::from_secs(2);
            c.indirect_timeout = Duration::from_secs(4);
            c
        };
        let mut pc = cfg("peer");
        pc.share = ShareConfig { enabled: true, folders: vec![SharedFolder { path: root.join("share"), virtual_name: Some("@@peer".into()) }], ..Default::default() };
        let peer = Client::connect(pc).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "share scan");
            if let Some(Event::ShareRescanned { .. }) = peer.next_event(Duration::from_millis(50)) {
                break;
            }
        }
        let me = Client::connect(cfg("me")).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !(server.wait_port("peer").is_some_and(|p| p != 0) && server.wait_port("me").is_some_and(|p| p != 0)) {
            assert!(Instant::now() < end, "login");
            std::thread::sleep(Duration::from_millis(20));
        }

        // The folder listing (with its subfolders), as "Download" asks for it.
        let dir = "@@peer\\Artist\\Album (2020)";
        let token = me.browse_folder("peer", dir);
        let end = Instant::now() + Duration::from_secs(20);
        let folders = loop {
            assert!(Instant::now() < end, "folder listing");
            match me.next_event(Duration::from_millis(50)) {
                Some(Event::FolderContents { token: t, folders, .. }) if t == token => break folders,
                Some(Event::BrowseFailed { token: t, error, .. }) if t == token => panic!("{error}"),
                _ => {}
            }
        };
        let f = folders.iter().find(|f| lime_slsk::client::folder_key(&f.path) == lime_slsk::client::folder_key(dir)).expect("album folder");
        let listing: Vec<FileEntry> = f.files.iter().map(|x| FileEntry { path: f.file_path(x), ..x.clone() }).collect();
        let art = artwork_images(dir, &folders);
        let plan = plan_download(&listing, dir, &art);
        let names: Vec<String> = plan.iter().map(|p| format!("{}{}", p.sub.iter().map(|s| format!("{s}/")).collect::<String>(), lime_slsk::model::base_name(&p.file.path))).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(sorted, ["01 - One.flac", "02 - Two.flac", "Scans/disc.png", "Scans/inlay.jpg", "album.cue", "appended.jpg", "art.jpg", "back.png", "bomb.png", "cover.jpg", "fake.jpg", "front.jpg"]);
        assert!(names[..2].iter().all(|n| n.ends_with(".flac")) && names[2] == "album.cue", "songs first, pictures last: {names:?}");

        // Songs and sidecars into staging, pictures into quarantine.
        let (staging, q) = (root.join("staging"), root.join("quarantine"));
        let jobs: Vec<(u64, &lime_slsk::cover::Planned, PathBuf)> = plan
            .iter()
            .map(|p| {
                let sub: PathBuf = p.sub.iter().collect();
                let to = if p.class == FileClass::Image { q.join(&sub) } else { staging.clone() };
                (me.download("peer", &p.file.path, Some(p.file.size), Some(to)), p, sub)
            })
            .collect();
        let end = Instant::now() + Duration::from_secs(60);
        let done = loop {
            assert!(Instant::now() < end, "downloads: {:?}", me.downloads());
            while me.next_event(Duration::from_millis(20)).is_some() {}
            let dls = me.downloads();
            if jobs.iter().all(|(id, _, _)| dls.iter().any(|d| d.id == *id && d.state.is_terminal())) {
                break dls;
            }
        };
        let asked: Vec<&str> = done.iter().map(|d| d.remote_path.as_str()).collect();
        assert!(asked.iter().all(|p| !p.ends_with(".exe") && !p.contains("CD2")), "{asked:?}");
        let mut results = Vec::new();
        for (id, p, sub) in &jobs {
            let d = done.iter().find(|d| d.id == *id).unwrap();
            assert_eq!(d.state, DownloadState::Completed, "{}", p.file.path);
            let local = d.local_path.clone().unwrap();
            if p.class != FileClass::Image {
                assert!(local.starts_with(&staging));
                continue;
            }
            assert!(local.starts_with(&q), "pictures download into quarantine: {}", local.display());
            let t = Task { job: 1, file: 0, path: local, adv: p.file.clone(), filter: Filter::default(), check_filter: true, md5: true, out_dir: Some(staging.join(sub)) };
            let rel = format!("{}{}", sub.iter().map(|s| format!("{}/", s.to_string_lossy())).collect::<String>(), lime_slsk::model::base_name(&p.file.path));
            results.push((rel, run(&t).0));
        }
        assert_clean_album(&staging, &results);
        assert_eq!(tree(&staging).iter().filter(|n| n.ends_with(".flac") || n.ends_with(".cue")).count(), 3);

        // The cover: the job's copy of front.jpg, nothing more requested.
        let images: Vec<FileEntry> = plan.iter().filter(|p| p.class == FileClass::Image && p.sub.is_empty()).map(|p| p.file.clone()).collect();
        let before = me.downloads().len();
        let t = CoverTask::new("peer", dir, cover::hints_for("Album (2020)"), staging.clone(), root.join("cq"), false);
        let mut t = cover::plan_with_images(&me, super::super::config::CoverMode::Auto, None, t, &images).unwrap();
        assert_eq!(t.job_image(), Some(format!("{dir}\\front.jpg").as_str()));
        let audio = vec![staging.join("01 - One.flac")];
        t.job_image_done(Some(staging.join("front.jpg")), &audio);
        let end = Instant::now() + Duration::from_secs(10);
        while !t.settled() {
            assert!(Instant::now() < end);
            t.tick(&me, true, &audio);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(t.source(), Some(Source::Folder));
        assert_eq!(std::fs::read(staging.join("cover.jpg")).unwrap(), std::fs::read(staging.join("front.jpg")).unwrap());
        assert_eq!(me.downloads().len(), before, "the cover requested nothing");
        drop(me);
        drop(peer);
        let _ = std::fs::remove_dir_all(&root);
    }
}
