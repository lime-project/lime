//! Turning an untrusted image (e.g. a cover downloaded from a Soulseek
//! peer) into a clean one.
//!
//! 1. [`sniff`] the magic bytes: only JPEG, PNG and WebP are accepted,
//!    whatever the file name claims ([`sniff_any`] adds GIF and BMP for
//!    [`Limits::extended`], e.g. pictures of a downloaded album folder).
//! 2. Decode with the memory-safe `image` decoders under explicit
//!    [`Limits`] (dimensions, total allocation, input size) on a worker
//!    thread with a timeout; animated PNG/WebP are rejected, a GIF keeps
//!    only its first frame.
//! 3. Re-encode from pixels only (JPEG, or PNG when the image really has
//!    transparency, or with [`Limits::keep_lossless`] when the source was
//!    a lossless format), optionally downscaled. Nothing of the original
//!    container survives: no EXIF/XMP/ICC/comments, no appended data, so
//!    polyglot files (image + ZIP/HTML/script) are neutralised.

use crate::{ArtError, Result};
use image::codecs::bmp::BmpDecoder;
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::codecs::png::{PngDecoder, PngEncoder};
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageEncoder};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Image container recognised by its magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Jpeg,
    Png,
    Webp,
    /// Only with [`Limits::extended`]; first frame only.
    Gif,
    /// Only with [`Limits::extended`].
    Bmp,
}

impl ImageKind {
    /// "JPEG", "PNG", …
    pub fn name(self) -> &'static str {
        match self {
            ImageKind::Jpeg => "JPEG",
            ImageKind::Png => "PNG",
            ImageKind::Webp => "WebP",
            ImageKind::Gif => "GIF",
            ImageKind::Bmp => "BMP",
        }
    }
    /// Lossless container (PNG, GIF, BMP).
    pub fn lossless(self) -> bool {
        matches!(self, ImageKind::Png | ImageKind::Gif | ImageKind::Bmp)
    }
}

/// Recognise JPEG (`FF D8 FF`), PNG (`89 50 4E 47 0D 0A 1A 0A`) and WebP
/// (`RIFF....WEBP`). Anything else (GIF, BMP, SVG, HTML, executables…) is
/// `None`.
pub fn sniff(b: &[u8]) -> Option<ImageKind> {
    if b.len() >= 3 && b[..3] == [0xFF, 0xD8, 0xFF] {
        Some(ImageKind::Jpeg)
    } else if b.len() >= 8 && b[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        Some(ImageKind::Png)
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(ImageKind::Webp)
    } else {
        None
    }
}

/// [`sniff`] plus GIF (`GIF87a`/`GIF89a`) and BMP (`BM` with a known
/// DIB header size). SVG, TIFF, HTML, executables… stay `None`.
pub fn sniff_any(b: &[u8]) -> Option<ImageKind> {
    if let Some(k) = sniff(b) {
        return Some(k);
    }
    if b.len() >= 6 && (&b[..6] == b"GIF87a" || &b[..6] == b"GIF89a") {
        return Some(ImageKind::Gif);
    }
    if b.len() >= 26 && &b[..2] == b"BM" {
        let dib = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
        if matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            return Some(ImageKind::Bmp);
        }
    }
    None
}

/// Bounds for [`sanitize`].
#[derive(Debug, Clone)]
pub struct Limits {
    /// Largest accepted input file.
    pub max_input_bytes: u64,
    /// Largest accepted width / height.
    pub max_dim: u32,
    /// Largest decoder allocation (decoded pixels count towards it).
    pub max_alloc: u64,
    /// Give up decoding after this long.
    pub timeout: Duration,
    /// Downscale so neither side exceeds this (0 = keep the size).
    pub max_out_dim: u32,
    /// JPEG quality of the output.
    pub jpeg_quality: u8,
    /// Also accept GIF (first frame) and BMP ([`sniff_any`]).
    pub extended: bool,
    /// Re-encode lossless sources (PNG, GIF, BMP) as PNG, not JPEG.
    pub keep_lossless: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_input_bytes: 20 * 1024 * 1024, max_dim: 10_000, max_alloc: 256 * 1024 * 1024, timeout: Duration::from_secs(15), max_out_dim: 3000, jpeg_quality: 92, extended: false, keep_lossless: false }
    }
}

/// A freshly encoded image.
#[derive(Debug, Clone)]
pub struct CleanImage {
    pub bytes: Vec<u8>,
    /// `"jpg"` or `"png"`.
    pub ext: &'static str,
    pub width: u32,
    pub height: u32,
}

fn rej(msg: impl Into<String>) -> ArtError {
    ArtError::Decode(msg.into())
}

/// Process-wide cap on the memory reserved by sanitize jobs in flight,
/// including jobs abandoned after their timeout whose worker thread is
/// still running: a stream of slow images can't pile up unbounded memory.
pub const GLOBAL_BUDGET: u64 = 768 * 1024 * 1024;

static POOL: Pool = Pool::new(GLOBAL_BUDGET);

/// A memory budget shared by concurrent jobs.
pub(crate) struct Pool {
    used: AtomicU64,
    cap: u64,
}

impl Pool {
    pub(crate) const fn new(cap: u64) -> Pool {
        Pool { used: AtomicU64::new(0), cap }
    }

    /// Reserve `n` bytes, or fail if that would exceed the cap.
    pub(crate) fn reserve(&self, n: u64) -> Result<Reservation<'_>> {
        let mut cur = self.used.load(Ordering::Acquire);
        loop {
            let next = cur.checked_add(n).filter(|&x| x <= self.cap).ok_or_else(|| rej("too many images being decoded at once"))?;
            match self.used.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Ok(Reservation { pool: self, n }),
                Err(c) => cur = c,
            }
        }
    }

    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }
}

/// Bytes held in a [`Pool`]; released on drop.
pub(crate) struct Reservation<'a> {
    pool: &'a Pool,
    n: u64,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.pool.used.fetch_sub(self.n, Ordering::AcqRel);
    }
}

/// Bytes currently reserved by in-flight (or abandoned, still running)
/// sanitize jobs.
pub fn in_flight_bytes() -> u64 {
    POOL.used()
}

fn limits_for(l: &Limits) -> image::Limits {
    let mut il = image::Limits::default();
    il.max_image_width = Some(l.max_dim);
    il.max_image_height = Some(l.max_dim);
    il.max_alloc = Some(l.max_alloc);
    il
}

/// Everything a job will allocate, worked out from the header before any
/// pixel is decoded. Every step after decoding stays within `peak`, which
/// is at most `Limits::max_alloc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Output size (after the downscale, before orientation).
    pub out_w: u32,
    pub out_h: u32,
    /// Lanczos (needs a `w × out_h` RGBA-f32 intermediate) or the integer
    /// box downscale (no intermediate) when Lanczos would not fit.
    pub lanczos: bool,
    /// Upper bound of the bytes live at once.
    pub peak: u64,
}

/// Fit `w × h` inside `max × max` keeping the aspect.
fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    if max == 0 || (w <= max && h <= max) {
        return (w, h);
    }
    let (w64, h64, m) = (w as u64, h as u64, max as u64);
    if w >= h {
        (max, ((h64 * m + w64 / 2) / w64).max(1) as u32)
    } else {
        (((w64 * m + h64 / 2) / h64).max(1) as u32, max)
    }
}

/// The memory plan for a `w × h` image of `bpp` bytes per pixel.
pub(crate) fn plan(w: u32, h: u32, bpp: u64, l: &Limits) -> Result<Plan> {
    let (w64, h64) = (w as u64, h as u64);
    let decoded = w64.saturating_mul(h64).saturating_mul(bpp);
    let (ow, oh) = fit(w, h, l.max_out_dim);
    let px_out = (ow as u64).saturating_mul(oh as u64);
    let out = px_out.saturating_mul(bpp);
    let resizing = (ow, oh) != (w, h);
    // After the resize: an orientation copy (rotate 90/270), the RGB(A)8
    // conversion (<= 4 B/px) and the encoder's output (<= ~4 B/px).
    let post = out
        .saturating_add(out.max(px_out.saturating_mul(4)))
        .saturating_add(px_out.saturating_mul(4))
        .saturating_add(1 << 20);
    let (lanczos, resize_peak) = if resizing {
        let tmp = w64.saturating_mul(oh as u64).saturating_mul(16);
        let lz = decoded.saturating_add(tmp).saturating_add(out);
        if lz <= l.max_alloc {
            (true, lz)
        } else {
            (false, decoded.saturating_add(out))
        }
    } else {
        (false, 0)
    };
    // Without a resize the decoded buffer is the "out" buffer of `post`.
    let peak = resize_peak.max(post).max(decoded);
    if peak > l.max_alloc {
        return Err(rej(format!("image needs too much memory ({w}\u{d7}{h})")));
    }
    Ok(Plan { out_w: ow, out_h: oh, lanczos, peak })
}

/// Check the header-declared size before any pixel is decoded and reserve
/// the job's whole memory plan in `pool`.
fn check_header<'p, D: ImageDecoder>(d: &D, l: &Limits, pool: &'p Pool) -> Result<(Plan, Reservation<'p>)> {
    let (w, h) = d.dimensions();
    if w == 0 || h == 0 {
        return Err(rej("empty image"));
    }
    if w > l.max_dim || h > l.max_dim {
        return Err(rej(format!("image too large ({w}\u{d7}{h})")));
    }
    if d.total_bytes() > l.max_alloc {
        return Err(rej(format!("image needs too much memory ({w}\u{d7}{h})")));
    }
    let p = plan(w, h, d.color_type().bytes_per_pixel() as u64, l)?;
    let r = pool.reserve(p.peak)?;
    Ok((p, r))
}

/// A decoded image, its plan, orientation and memory reservation.
struct Decoded<'p> {
    img: DynamicImage,
    kind: ImageKind,
    plan: Plan,
    orient: Option<Orientation>,
    _reservation: Reservation<'p>,
}

fn finish<'p, D: ImageDecoder>(mut d: D, kind: ImageKind, l: &Limits, pool: &'p Pool) -> Result<Decoded<'p>> {
    d.set_limits(limits_for(l)).map_err(|e| rej(e.to_string()))?;
    let (plan, reservation) = check_header(&d, l, pool)?;
    let orient = d.orientation().ok();
    let img = DynamicImage::from_decoder(d).map_err(|e| rej(e.to_string()))?;
    Ok(Decoded { img, kind, plan, orient, _reservation: reservation })
}

/// Decode on the current thread (no timeout); see [`sanitize`].
fn decode_limited<'p>(bytes: &[u8], kind: ImageKind, l: &Limits, pool: &'p Pool) -> Result<Decoded<'p>> {
    let c = Cursor::new(bytes);
    match kind {
        ImageKind::Jpeg => finish(JpegDecoder::new(c).map_err(|e| rej(e.to_string()))?, kind, l, pool),
        ImageKind::Png => {
            let d = PngDecoder::with_limits(c, limits_for(l)).map_err(|e| rej(e.to_string()))?;
            if d.is_apng().map_err(|e| rej(e.to_string()))? {
                return Err(rej("animated PNG"));
            }
            finish(d, kind, l, pool)
        }
        ImageKind::Webp => {
            let d = WebPDecoder::new(c).map_err(|e| rej(e.to_string()))?;
            if d.has_animation() {
                return Err(rej("animated WebP"));
            }
            finish(d, kind, l, pool)
        }
        // The GIF decoder yields the first frame only: an animation
        // becomes a still picture.
        ImageKind::Gif => finish(GifDecoder::new(c).map_err(|e| rej(e.to_string()))?, kind, l, pool),
        ImageKind::Bmp => finish(BmpDecoder::new(c).map_err(|e| rej(e.to_string()))?, kind, l, pool),
    }
}

/// Any pixel not fully opaque? Checked in place (no RGBA copy).
fn has_translucency(img: &DynamicImage) -> bool {
    match img {
        DynamicImage::ImageLumaA8(b) => b.pixels().any(|p| p.0[1] != u8::MAX),
        DynamicImage::ImageLumaA16(b) => b.pixels().any(|p| p.0[1] != u16::MAX),
        DynamicImage::ImageRgba8(b) => b.pixels().any(|p| p.0[3] != u8::MAX),
        DynamicImage::ImageRgba16(b) => b.pixels().any(|p| p.0[3] != u16::MAX),
        DynamicImage::ImageRgba32F(b) => b.pixels().any(|p| (p.0[3].clamp(0.0, 1.0) * 255.0).round() < 255.0),
        _ => false,
    }
}

/// Re-encode pixels: PNG if any pixel is not opaque, JPEG otherwise. Every
/// step stays within the job's [`Plan`].
fn encode(d: Decoded<'_>, l: &Limits) -> Result<CleanImage> {
    let Decoded { img, kind, plan, orient, _reservation } = d;
    let mut img = if (plan.out_w, plan.out_h) != (img.width(), img.height()) {
        if plan.lanczos {
            img.resize_exact(plan.out_w, plan.out_h, image::imageops::FilterType::Lanczos3)
        } else {
            img.thumbnail_exact(plan.out_w, plan.out_h)
        }
    } else {
        img
    };
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    let (width, height) = (img.width(), img.height());
    let enc_err = |e: image::ImageError| ArtError::Encode(e.to_string());
    let mut out = Vec::new();
    let translucent = has_translucency(&img);
    if translucent {
        let rgba = img.into_rgba8();
        PngEncoder::new(&mut out).write_image(rgba.as_raw(), width, height, image::ExtendedColorType::Rgba8).map_err(enc_err)?;
        Ok(CleanImage { bytes: out, ext: "png", width, height })
    } else if l.keep_lossless && kind.lossless() {
        let rgb = img.into_rgb8();
        PngEncoder::new(&mut out).write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8).map_err(enc_err)?;
        Ok(CleanImage { bytes: out, ext: "png", width, height })
    } else {
        let rgb = img.into_rgb8();
        JpegEncoder::new_with_quality(&mut out, l.jpeg_quality.clamp(1, 100)).write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8).map_err(enc_err)?;
        Ok(CleanImage { bytes: out, ext: "jpg", width, height })
    }
}

/// Validate and re-encode untrusted image bytes. The type comes from the
/// magic bytes only; decoding runs on a worker thread and is abandoned
/// after `l.timeout`. The job's whole memory plan (decode, downscale,
/// conversion, encode; at most `l.max_alloc`) is reserved from a
/// process-wide budget ([`GLOBAL_BUDGET`]) before any pixel is decoded and
/// released only when the worker thread ends, so abandoned workers stay
/// bounded too.
pub fn sanitize(bytes: Vec<u8>, l: &Limits) -> Result<CleanImage> {
    sanitize_in(bytes, l, &POOL)
}

fn sanitize_in(bytes: Vec<u8>, l: &Limits, pool: &'static Pool) -> Result<CleanImage> {
    if bytes.len() as u64 > l.max_input_bytes {
        return Err(rej("file too large"));
    }
    let kind = if l.extended { sniff_any(&bytes).ok_or_else(|| rej("not a JPEG, PNG, WebP, GIF or BMP image"))? } else { sniff(&bytes).ok_or_else(|| rej("not a JPEG, PNG or WebP image"))? };
    let (tx, rx) = mpsc::channel();
    let lw = l.clone();
    std::thread::Builder::new()
        .name("lime image sanitize".into())
        .spawn(move || {
            let r = decode_limited(&bytes, kind, &lw, pool).and_then(|d| encode(d, &lw));
            drop(bytes);
            let _ = tx.send(r);
        })
        .map_err(|e| ArtError::Io(e.to_string()))?;
    match rx.recv_timeout(l.timeout) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(rej("decoding took too long")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(rej("decoder failed")),
    }
}

/// [`sanitize`] a file, reading at most `l.max_input_bytes` (+1 to detect
/// larger files). The file is only read, never opened by the shell.
pub fn sanitize_file(path: &Path, l: &Limits) -> Result<CleanImage> {
    let f = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    f.take(l.max_input_bytes + 1).read_to_end(&mut buf)?;
    sanitize(buf, l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn photo(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, ((x + y) * 3) as u8])))
    }

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::new();
        JpegEncoder::new_with_quality(&mut v, 90).encode_image(&photo(w, h)).unwrap();
        v
    }

    fn png_rgba(w: u32, h: u32, alpha: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, _| image::Rgba([x as u8, 10, 20, alpha]));
        let mut v = Vec::new();
        PngEncoder::new(&mut v).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8).unwrap();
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

    fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = ty.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }

    /// A PNG whose header claims `w`×`h` RGBA with a tiny IDAT.
    fn bomb_png(w: u32, h: u32) -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut v, b"IHDR", &ihdr);
        // A zlib stream of a few zero bytes (deflates to "lots of zeros"
        // in a real bomb; here the header alone must be enough to refuse).
        chunk(&mut v, b"IDAT", &[0x78, 0x9C, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01]);
        chunk(&mut v, b"IEND", &[]);
        v
    }

    #[test]
    fn magic_sniffing() {
        assert_eq!(sniff(&jpeg(4, 4)), Some(ImageKind::Jpeg));
        assert_eq!(sniff(&png_rgba(2, 2, 255)), Some(ImageKind::Png));
        assert_eq!(sniff(b"RIFF\x10\0\0\0WEBPVP8 "), Some(ImageKind::Webp));
        assert_eq!(sniff(b"RIFF\x10\0\0\0WAVEfmt "), None);
        assert_eq!(sniff(b"GIF89a......"), None);
        assert_eq!(sniff(b"BM........"), None);
        assert_eq!(sniff(b"MZ\x90\0\x03\0\0\0"), None);
        assert_eq!(sniff(b"<svg xmlns="), None);
        assert_eq!(sniff(b"PK\x03\x04"), None);
        assert_eq!(sniff(&[0xFF, 0xD8]), None);
        assert_eq!(sniff(&[]), None);
        // An executable named cover.jpg is refused regardless of its name.
        let mut exe = b"MZ".to_vec();
        exe.extend_from_slice(&jpeg(4, 4));
        assert!(sanitize(exe, &Limits::default()).is_err());
    }

    #[test]
    fn decompression_bomb_header_is_refused_quickly() {
        let t = Instant::now();
        let e = sanitize(bomb_png(100_000, 100_000), &Limits::default()).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        let msg = e.to_string();
        assert!(msg.contains("large") || msg.contains("limit") || msg.contains("Limit"), "{msg}");
        // Within the side limit but over the allocation budget
        // (9000×9000 RGBA = 324 MB > 256 MB).
        let t = Instant::now();
        assert!(sanitize(bomb_png(9000, 9000), &Limits::default()).is_err());
        assert!(t.elapsed() < Duration::from_secs(2));
        // Too big a file is refused before decoding.
        let l = Limits { max_input_bytes: 100, ..Limits::default() };
        assert!(sanitize(jpeg(64, 64), &l).is_err());
        // Truncated / corrupt data fails cleanly.
        let mut j = jpeg(64, 64);
        j.truncate(40);
        assert!(sanitize(j, &Limits::default()).is_err());
    }

    #[test]
    fn polyglot_loses_appended_data_and_metadata() {
        let mut j = jpeg(120, 80);
        // EXIF APP1 right after SOI, with a recognisable payload.
        let exif_body = b"Exif\0\0MM\0*\0\0\0\x08SECRET-GPS-PAYLOAD";
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&((exif_body.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(exif_body);
        j.splice(2..2, app1);
        // A ZIP appended after EOI.
        let zip = b"PK\x03\x04\x14\0\0\0\0\0evil.js;alert(1)PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        j.extend_from_slice(zip);
        let c = sanitize(j, &Limits::default()).expect("valid jpeg");
        assert_eq!((c.ext, c.width, c.height), ("jpg", 120, 80));
        let has = |needle: &[u8]| c.bytes.windows(needle.len()).any(|w| w == needle);
        assert!(!has(b"PK\x03\x04") && !has(b"evil.js") && !has(b"alert"));
        assert!(!has(b"Exif") && !has(b"SECRET-GPS"));
        // Ends right at the JPEG end-of-image marker.
        assert_eq!(&c.bytes[c.bytes.len() - 2..], &[0xFF, 0xD9]);
        // The output decodes.
        let back = image::load_from_memory(&c.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (120, 80));
    }

    #[test]
    fn reencode_outputs_decode() {
        // Opaque RGBA → JPEG; translucent → PNG.
        let c = sanitize(png_rgba(40, 30, 255), &Limits::default()).unwrap();
        assert_eq!(c.ext, "jpg");
        assert_eq!(sniff(&c.bytes), Some(ImageKind::Jpeg));
        let c = sanitize(png_rgba(40, 30, 128), &Limits::default()).unwrap();
        assert_eq!(c.ext, "png");
        let back = image::load_from_memory(&c.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (40, 30));
        // Downscaled to the output bound, aspect kept.
        let l = Limits { max_out_dim: 100, ..Limits::default() };
        let c = sanitize(jpeg(400, 200), &l).unwrap();
        assert_eq!((c.width, c.height), (100, 50));
        let back = image::load_from_memory(&c.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (100, 50));
    }

    #[test]
    fn webp_and_animation() {
        // A lossless WebP made by the image crate decodes and re-encodes.
        let mut v = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut v).encode(photo(16, 8).to_rgb8().as_raw(), 16, 8, image::ExtendedColorType::Rgb8).unwrap();
        let c = sanitize(v, &Limits::default()).unwrap();
        assert_eq!((c.ext, c.width, c.height), ("jpg", 16, 8));
        // An APNG (acTL chunk) is refused.
        let p = png_rgba(4, 4, 255);
        let mut apng = p[..33].to_vec(); // signature + IHDR
        let mut actl = Vec::new();
        actl.extend_from_slice(&1u32.to_be_bytes());
        actl.extend_from_slice(&0u32.to_be_bytes());
        chunk(&mut apng, b"acTL", &actl);
        apng.extend_from_slice(&p[33..]);
        let e = sanitize(apng, &Limits::default()).unwrap_err();
        assert!(e.to_string().contains("animated"), "{e}");
    }

    /// Finding N-10: the post-decode steps (downscale, alpha check, RGB(A)
    /// conversion, encode) are planned from the header and must fit the
    /// budget; a huge-but-decodable image switches to the box downscale or
    /// is refused before any pixel is decoded.
    #[test]
    fn memory_plan_respects_budget() {
        let l = Limits::default();
        // 3000x3000 RGB: no resize, fits easily.
        let p = plan(3000, 3000, 3, &l).unwrap();
        assert_eq!((p.out_w, p.out_h, p.lanczos), (3000, 3000, false));
        assert!(p.peak <= l.max_alloc);
        // 5000x5000 RGB: Lanczos intermediate (5000*3000*16 = 240 MB) plus
        // the decoded 75 MB would exceed 256 MiB -> integer downscale.
        let p = plan(5000, 5000, 3, &l).unwrap();
        assert_eq!((p.out_w, p.out_h), (3000, 3000));
        assert!(!p.lanczos && p.peak <= l.max_alloc, "{p:?}");
        // Small downscale: Lanczos fits.
        let p = plan(3200, 1600, 3, &l).unwrap();
        assert!(p.lanczos && p.peak <= l.max_alloc && (p.out_w, p.out_h) == (3000, 1500), "{p:?}");
        // Without a downscale, 16-bit RGBA 7000x7000 (392 MB decoded) or a
        // 6000x6000 RGBA16 whose conversion would not fit are refused.
        let keep = Limits { max_out_dim: 0, ..Limits::default() };
        assert!(plan(7000, 7000, 8, &keep).is_err());
        assert!(plan(5000, 5000, 8, &keep).is_err());
        // Every accepted plan is within budget.
        for (w, h, b) in [(1, 1, 1), (9999, 10, 4), (10, 9999, 8), (5000, 5000, 4), (8000, 8000, 3)] {
            if let Ok(p) = plan(w, h, b, &l) {
                assert!(p.peak <= l.max_alloc, "{w}x{h}x{b}: {p:?}");
            }
        }
        // A real image that takes the box-downscale path still works.
        let tight = Limits { max_alloc: 6 * 1024 * 1024, max_out_dim: 300, ..Limits::default() };
        let p = plan(1200, 900, 3, &tight).unwrap();
        assert!(!p.lanczos, "{p:?}");
        let c = sanitize(jpeg(1200, 900), &tight).unwrap();
        assert_eq!((c.width, c.height), (300, 225));
        // Header-only refusal: the 9000x9000 RGBA bomb is refused before
        // decoding (it would need 324 MB) and reserves nothing.
        let pool: &'static Pool = Box::leak(Box::new(Pool::new(GLOBAL_BUDGET)));
        assert!(sanitize_in(bomb_png(9000, 9000), &Limits::default(), pool).is_err());
        assert_eq!(pool.used(), 0);
    }

    /// Finding N-10: jobs reserve their plan from a shared budget; a job
    /// abandoned after its timeout keeps its reservation until its worker
    /// ends, and new jobs are refused while the budget is exhausted.
    #[test]
    fn abandoned_jobs_stay_within_global_budget() {
        let pool = Pool::new(100);
        let a = pool.reserve(60).unwrap();
        assert!(pool.reserve(50).is_err());
        let b = pool.reserve(40).unwrap();
        assert_eq!(pool.used(), 100);
        drop(a);
        assert_eq!(pool.used(), 40);
        drop(b);
        assert_eq!(pool.used(), 0);
        assert!(pool.reserve(u64::MAX).is_err());

        // A job that times out: the caller gets an error at once, the
        // reservation is held until the worker finishes, then released.
        let pool: &'static Pool = Box::leak(Box::new(Pool::new(GLOBAL_BUDGET)));
        let l = Limits { timeout: Duration::from_millis(0), ..Limits::default() };
        let r = sanitize_in(jpeg(2000, 2000), &l, pool);
        assert!(r.is_err());
        let t = Instant::now();
        while pool.used() != 0 && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pool.used(), 0, "abandoned worker released its budget");
        // With the budget exhausted, a new image is refused (not queued).
        let tiny: &'static Pool = Box::leak(Box::new(Pool::new(1024)));
        let e = sanitize_in(jpeg(64, 64), &Limits::default(), tiny).unwrap_err();
        assert!(e.to_string().contains("too many images"), "{e}");
    }

    /// Folder pictures: GIF (first frame) and BMP only with `extended`;
    /// lossless sources stay PNG with `keep_lossless`.
    #[test]
    fn extended_types_and_lossless_output() {
        let mut gif = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
            let frame = |v: u8| image::Frame::new(image::RgbaImage::from_pixel(8, 6, image::Rgba([v, 20, 30, 255])));
            enc.encode_frames([frame(10), frame(200)]).unwrap();
        }
        let mut bmp = Vec::new();
        image::codecs::bmp::BmpEncoder::new(&mut bmp).encode(photo(10, 7).to_rgb8().as_raw(), 10, 7, image::ExtendedColorType::Rgb8).unwrap();
        assert_eq!((sniff(&gif), sniff_any(&gif)), (None, Some(ImageKind::Gif)));
        assert_eq!((sniff(&bmp), sniff_any(&bmp)), (None, Some(ImageKind::Bmp)));
        assert_eq!(sniff_any(b"BM\0\0\0\0\0\0\0\0\0\0\0\0\x99\0\0\0............"), None);
        assert_eq!(sniff_any(b"MZ\x90\0"), None);
        assert!(sanitize(gif.clone(), &Limits::default()).is_err(), "GIF needs `extended`");
        let ext = Limits { extended: true, keep_lossless: true, ..Limits::default() };
        // An animated GIF becomes its first frame, as a PNG.
        let c = sanitize(gif, &ext).unwrap();
        assert_eq!((c.ext, c.width, c.height), ("png", 8, 6));
        let back = image::load_from_memory(&c.bytes).unwrap().to_rgb8();
        assert!(back.get_pixel(0, 0).0[0] < 60, "first frame (dark), not the second (bright)");
        let c = sanitize(bmp, &ext).unwrap();
        assert_eq!((c.ext, c.width, c.height), ("png", 10, 7));
        // An opaque PNG stays PNG (RGB), a JPEG stays JPEG.
        let c = sanitize(png_rgba(40, 30, 255), &ext).unwrap();
        assert_eq!(c.ext, "png");
        assert_eq!(image::load_from_memory(&c.bytes).unwrap().color(), image::ColorType::Rgb8);
        assert_eq!(sanitize(jpeg(20, 20), &ext).unwrap().ext, "jpg");
    }

    /// The opacity check works in place for every alpha layout.
    #[test]
    fn translucency_without_copy() {
        let opaque = DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(3, 3, image::Rgba([1u16, 2, 3, u16::MAX])));
        assert!(!has_translucency(&opaque));
        let la = DynamicImage::ImageLumaA8(image::ImageBuffer::from_pixel(3, 3, image::LumaA([9u8, 128])));
        assert!(has_translucency(&la));
        assert!(!has_translucency(&photo(4, 4)));
    }
}
