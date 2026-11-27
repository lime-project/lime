//! ArtworkDB + `.ithmb` thumbnail files (spec 04 §9).
//!
//! The writer regenerates the whole artwork database each time from a list of
//! (track dbid, RGBA image) pairs. Identical images (e.g. every track of an
//! album) share one thumbnail slot per format inside the `.ithmb` files.

use crate::bytes::*;
use crate::sha1::sha1;
use std::collections::HashMap;
use std::path::Path;

/// Thumbnail pixel layouts (spec 04 §9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// `L565`: RGB565, little-endian.
    Rgb565Le,
    /// `B565`: RGB565, big-endian.
    Rgb565Be,
    /// `2vuy`: UYVY 4:2:2, interlaced (even rows then odd rows) — TV out.
    Uyvy,
    /// `y420`: planar YUV 4:2:0 (Y, then U, then V).
    Yuv420,
    /// `BGRA`: 32-bit.
    Bgra,
}

impl PixelFormat {
    pub fn from_fourcc(s: &str) -> Option<Self> {
        Some(match s {
            "L565" => Self::Rgb565Le,
            "B565" => Self::Rgb565Be,
            "2vuy" => Self::Uyvy,
            "y420" => Self::Yuv420,
            "BGRA" => Self::Bgra,
            _ => return None,
        })
    }
    pub fn fourcc(self) -> &'static str {
        match self {
            Self::Rgb565Le => "L565",
            Self::Rgb565Be => "B565",
            Self::Uyvy => "2vuy",
            Self::Yuv420 => "y420",
            Self::Bgra => "BGRA",
        }
    }
}

/// One device thumbnail format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtworkFormat {
    pub id: u32,
    pub width: u16,
    pub height: u16,
    pub pixel: PixelFormat,
    /// Row byte alignment (1 = none).
    pub row_align: u32,
}

impl ArtworkFormat {
    pub fn row_bytes(&self) -> usize {
        let bpp = match self.pixel {
            PixelFormat::Rgb565Le | PixelFormat::Rgb565Be | PixelFormat::Uyvy => 2,
            PixelFormat::Bgra => 4,
            PixelFormat::Yuv420 => 1,
        };
        let raw = self.width as usize * bpp;
        let a = self.row_align.max(1) as usize;
        raw.div_ceil(a) * a
    }

    /// Bytes per encoded image.
    pub fn image_size(&self) -> usize {
        match self.pixel {
            PixelFormat::Yuv420 => {
                let (w, h) = (self.width as usize, self.height as usize);
                w * h + 2 * (w.div_ceil(2) * h.div_ceil(2))
            }
            _ => self.row_bytes() * self.height as usize,
        }
    }

    /// Heuristic: square formats are album-art formats; the others are
    /// photo / TV-out formats. Spec 04 §9.4 does not label them.
    pub fn is_cover_art(&self) -> bool {
        self.width == self.height
    }
}

use PixelFormat::*;
/// Built-in table (spec 04 §9.4): id, u16a (taken as width), u16b (height), pixel, families.
const BUILTIN: &[(u32, u16, u16, PixelFormat, &[u32])] = &[
    (1009, 41, 30, Rgb565Le, &[5]),
    (1013, 176, 220, Rgb565Le, &[5]),
    (1015, 130, 88, Rgb565Le, &[5, 6]),
    (1016, 140, 140, Rgb565Le, &[5]),
    (1017, 56, 56, Rgb565Le, &[5]),
    (1019, 720, 480, Uyvy, &[5, 6]),
    (1020, 176, 220, Rgb565Be, &[5]),
    (1023, 176, 132, Rgb565Be, &[6, 7, 9]),
    (1024, 320, 240, Rgb565Le, &[6, 11, 12, 15]),
    (1027, 100, 100, Rgb565Le, &[6, 7, 9]),
    (1028, 100, 100, Rgb565Le, &[6, 11, 12]),
    (1029, 200, 200, Rgb565Le, &[6, 11, 12]),
    (1031, 42, 42, Rgb565Le, &[6, 7, 9]),
    (1032, 41, 37, Rgb565Le, &[6, 7, 9]),
    (1036, 50, 41, Rgb565Le, &[6]),
    (1055, 128, 128, Rgb565Le, &[11, 12, 15]),
    (1056, 128, 128, Rgb565Le, &[16]),
    (1060, 320, 320, Rgb565Le, &[11, 12]),
    // the reference table says 55 x 55; written as 56 x 56 like the long-deployed
    // open-source writers (an even row stride), see spec 04 §9.4.
    (1061, 56, 56, Rgb565Le, &[11, 12]),
    (1064, 320, 240, Bgra, &[11]),
    (1064, 320, 240, Rgb565Le, &[12]),
    (1065, 160, 160, Rgb565Le, &[12]),
    (1066, 64, 64, Rgb565Le, &[11, 12, 15, 16]),
    (1067, 720, 480, Yuv420, &[11, 12]),
    (1068, 128, 128, Rgb565Le, &[11, 12, 15, 16]),
    (1069, 142, 142, Rgb565Le, &[11]),
    (1071, 240, 240, Rgb565Le, &[15]),
    (1073, 240, 240, Rgb565Le, &[16, 17]),
];

/// Album-art formats among the built-in ones, per family (spec 04 §9.4.1).
/// The remaining built-in formats are photo / TV-out / video formats.
pub fn builtin_cover_art_ids(family_id: u32) -> &'static [u32] {
    match family_id {
        5 => &[1016, 1017],
        6 => &[1028, 1029],
        7 | 9 => &[1027, 1031],
        11 | 12 => &[1055, 1060, 1061],
        15 => &[1055, 1071],
        16 => &[1056, 1073],
        17 => &[1073],
        _ => &[],
    }
}

/// All built-in formats for a device family id (spec 04 §2.3 numbering).
pub fn builtin_formats(family_id: u32) -> Vec<ArtworkFormat> {
    BUILTIN
        .iter()
        .filter(|r| r.4.contains(&family_id))
        .map(|r| ArtworkFormat { id: r.0, width: r.1, height: r.2, pixel: r.3, row_align: 1 })
        .collect()
}

/// An RGBA8 image (row-major, 4 bytes per pixel, no padding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        (pixels.len() == width as usize * height as usize * 4 && width > 0 && height > 0)
            .then_some(Self { width, height, pixels })
    }
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        Self { width, height, pixels: rgba.repeat(width as usize * height as usize) }
    }
}

/// Area-average resample of `src` to exactly `w`×`h`.
pub fn resize(src: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (sw, sh) = (src.width as f64, src.height as f64);
    let mut out = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        let y0 = y as f64 * sh / h as f64;
        let y1 = ((y + 1) as f64 * sh / h as f64).max(y0 + 1e-9);
        for x in 0..w {
            let x0 = x as f64 * sw / w as f64;
            let x1 = ((x + 1) as f64 * sw / w as f64).max(x0 + 1e-9);
            let mut acc = [0f64; 4];
            let mut wsum = 0f64;
            let mut sy = y0.floor() as u32;
            while (sy as f64) < y1 && sy < src.height {
                let wy = (y1.min(sy as f64 + 1.0) - y0.max(sy as f64)).max(0.0);
                let mut sx = x0.floor() as u32;
                while (sx as f64) < x1 && sx < src.width {
                    let wx = (x1.min(sx as f64 + 1.0) - x0.max(sx as f64)).max(0.0);
                    let wgt = wx * wy;
                    let i = (sy as usize * src.width as usize + sx as usize) * 4;
                    for c in 0..4 {
                        acc[c] += src.pixels[i + c] as f64 * wgt;
                    }
                    wsum += wgt;
                    sx += 1;
                }
                sy += 1;
            }
            let o = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 {
                out[o + c] = if wsum > 0.0 { (acc[c] / wsum).round().clamp(0.0, 255.0) as u8 } else { 0 };
            }
        }
    }
    RgbaImage { width: w, height: h, pixels: out }
}

/// Result of fitting an image into a format's render box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedThumb {
    pub data: Vec<u8>,
    /// Scaled image size inside the box (before padding).
    pub width: u16,
    pub height: u16,
    pub hpad: i16,
    pub vpad: i16,
}

fn rgb_to_yuv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as f32, g as f32, b as f32);
    let y = 16.0 + 0.257 * r + 0.504 * g + 0.098 * b;
    let u = 128.0 - 0.148 * r - 0.291 * g + 0.439 * b;
    let v = 128.0 + 0.439 * r - 0.368 * g - 0.071 * b;
    (y.round().clamp(0.0, 255.0) as u8, u.round().clamp(0.0, 255.0) as u8, v.round().clamp(0.0, 255.0) as u8)
}

/// Pack an RGB pixel as RGB565.
pub fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

/// Scale `img` to fit the format's box (aspect preserved, centred on black;
/// alpha is composited onto black) and encode it.
pub fn encode_thumb(img: &RgbaImage, fmt: &ArtworkFormat) -> EncodedThumb {
    let (bw, bh) = (fmt.width as u32, fmt.height as u32);
    let scale = (bw as f64 / img.width as f64).min(bh as f64 / img.height as f64);
    let sw = ((img.width as f64 * scale).round() as u32).clamp(1, bw);
    let sh = ((img.height as f64 * scale).round() as u32).clamp(1, bh);
    let scaled = resize(img, sw, sh);
    let (ox, oy) = ((bw - sw) / 2, (bh - sh) / 2);
    // Composite into an RGB canvas of the full box.
    let mut canvas = vec![0u8; bw as usize * bh as usize * 3];
    for y in 0..sh {
        for x in 0..sw {
            let s = (y as usize * sw as usize + x as usize) * 4;
            let a = scaled.pixels[s + 3] as u32;
            let d = ((y + oy) as usize * bw as usize + (x + ox) as usize) * 3;
            for c in 0..3 {
                canvas[d + c] = (scaled.pixels[s + c] as u32 * a / 255) as u8;
            }
        }
    }
    let px = |x: u32, y: u32| {
        let i = (y as usize * bw as usize + x as usize) * 3;
        (canvas[i], canvas[i + 1], canvas[i + 2])
    };
    let mut data = vec![0u8; fmt.image_size()];
    let rb = fmt.row_bytes();
    match fmt.pixel {
        Rgb565Le | Rgb565Be => {
            for y in 0..bh {
                for x in 0..bw {
                    let (r, g, b) = px(x, y);
                    let v = rgb565(r, g, b);
                    let bytes = if fmt.pixel == Rgb565Le { v.to_le_bytes() } else { v.to_be_bytes() };
                    let o = y as usize * rb + x as usize * 2;
                    data[o..o + 2].copy_from_slice(&bytes);
                }
            }
        }
        Bgra => {
            for y in 0..bh {
                for x in 0..bw {
                    let (r, g, b) = px(x, y);
                    let o = y as usize * rb + x as usize * 4;
                    data[o..o + 4].copy_from_slice(&[b, g, r, 0xFF]);
                }
            }
        }
        Uyvy => {
            // Interlaced: even source rows fill the first half, odd rows the second.
            let half = bh.div_ceil(2);
            for y in 0..bh {
                let dst_row = if y % 2 == 0 { y / 2 } else { half + y / 2 };
                for x in (0..bw).step_by(2) {
                    let (y0, u0, v0) = { let (r, g, b) = px(x, y); rgb_to_yuv(r, g, b) };
                    let (y1, u1, v1) = if x + 1 < bw { let (r, g, b) = px(x + 1, y); rgb_to_yuv(r, g, b) } else { (y0, u0, v0) };
                    let o = dst_row as usize * rb + x as usize * 2;
                    let u = ((u0 as u16 + u1 as u16) / 2) as u8;
                    let v = ((v0 as u16 + v1 as u16) / 2) as u8;
                    data[o] = u;
                    data[o + 1] = y0;
                    if o + 3 < data.len() && x + 1 < bw {
                        data[o + 2] = v;
                        data[o + 3] = y1;
                    } else if o + 2 < data.len() {
                        data[o + 2] = v;
                    }
                }
            }
        }
        Yuv420 => {
            let (w, h) = (bw as usize, bh as usize);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            for y in 0..h {
                for x in 0..w {
                    let (r, g, b) = px(x as u32, y as u32);
                    data[y * w + x] = rgb_to_yuv(r, g, b).0;
                }
            }
            for cy in 0..ch {
                for cx in 0..cw {
                    let (r, g, b) = px((cx * 2).min(w - 1) as u32, (cy * 2).min(h - 1) as u32);
                    let (_, u, v) = rgb_to_yuv(r, g, b);
                    data[w * h + cy * cw + cx] = u;
                    data[w * h + cw * ch + cy * cw + cx] = v;
                }
            }
        }
    }
    EncodedThumb { data, width: sw as u16, height: sh as u16, hpad: ox as i16, vpad: oy as i16 }
}

/// One image to put in the ArtworkDB.
#[derive(Debug, Clone)]
pub struct ArtworkEntry {
    /// Persistent id of the track (`mhit+0x70`).
    pub track_dbid: u64,
    pub image: RgbaImage,
}

/// What the writer assigned for one entry (feed back into the mhit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtworkRef {
    pub track_dbid: u64,
    /// `mhii` image id (stored in the track's artwork-id field).
    pub image_id: u32,
    /// Source image size used for `mhit+0x80` (bytes of RGBA input).
    pub source_size: u32,
}

/// First image id handed out.
pub const FIRST_IMAGE_ID: u32 = 100;

fn artwork_mhod(kind: u16, child: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    put_bytes(&mut b, 0, b"mhod");
    put_u32(&mut b, 4, 0x18);
    put_u32(&mut b, 8, 0x18 + child.len() as u32);
    put_u16(&mut b, 0x0C, kind);
    b.resize(0x18, 0);
    b.extend_from_slice(child);
    b
}

fn artwork_string_mhod(kind: u16, s: &str) -> Vec<u8> {
    let enc = utf16le(s);
    let pad = (4 - (enc.len() % 4)) % 4;
    let mut b = Vec::new();
    put_bytes(&mut b, 0, b"mhod");
    put_u32(&mut b, 4, 0x18);
    put_u32(&mut b, 8, (0x18 + 12 + enc.len() + pad) as u32);
    put_u16(&mut b, 0x0C, kind);
    put_u8(&mut b, 0x0F, pad as u8);
    put_u32(&mut b, 0x18, enc.len() as u32);
    put_u8(&mut b, 0x1C, 2); // UTF-16 [I]
    put_u32(&mut b, 0x20, 0);
    b.extend_from_slice(&enc);
    b.resize(b.len() + pad, 0);
    b
}

fn list_chunk(magic: &[u8; 4], count: u32) -> Vec<u8> {
    let mut b = Vec::new();
    put_bytes(&mut b, 0, magic);
    put_u32(&mut b, 4, 0x5C);
    put_u32(&mut b, 8, count);
    b.resize(0x5C, 0);
    b
}

fn section(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    put_bytes(&mut b, 0, b"mhsd");
    put_u32(&mut b, 4, 0x60);
    put_u32(&mut b, 8, 0x60 + body.len() as u32);
    put_u32(&mut b, 0x0C, kind);
    b.resize(0x60, 0);
    b.extend_from_slice(body);
    b
}

/// In-memory result of building an artwork database.
pub struct BuiltArtwork {
    pub artwork_db: Vec<u8>,
    /// `(file name, contents)` for each `.ithmb`.
    pub ithmb_files: Vec<(String, Vec<u8>)>,
    pub refs: Vec<ArtworkRef>,
}

/// Build ArtworkDB + `.ithmb` data. `max_ithmb_size` = 0 means unlimited.
pub fn build_artwork_db(formats: &[ArtworkFormat], entries: &[ArtworkEntry], max_ithmb_size: u64) -> BuiltArtwork {
    // Per format: list of files (each a byte buffer), dedupe map image-hash → (file idx, offset).
    struct FmtState {
        files: Vec<Vec<u8>>,
        slots: HashMap<[u8; 20], (usize, u32, EncodedThumb)>,
    }
    let mut states: Vec<FmtState> = formats.iter().map(|_| FmtState { files: vec![Vec::new()], slots: HashMap::new() }).collect();
    let mut items = Vec::new();
    let mut refs = Vec::new();
    let mut next_id = FIRST_IMAGE_ID;

    for e in entries {
        let mut key_src = Vec::with_capacity(e.image.pixels.len() + 8);
        key_src.extend_from_slice(&e.image.width.to_le_bytes());
        key_src.extend_from_slice(&e.image.height.to_le_bytes());
        key_src.extend_from_slice(&e.image.pixels);
        let key = sha1(&key_src);
        let id = next_id;
        next_id += 1;
        let mut children = Vec::new();
        for (fi, fmt) in formats.iter().enumerate() {
            let st = &mut states[fi];
            let (file_idx, off, th) = match st.slots.get(&key) {
                Some((f, o, t)) => (*f, *o, t.clone()),
                None => {
                    let th = encode_thumb(&e.image, fmt);
                    let mut f = st.files.len() - 1;
                    if max_ithmb_size > 0
                        && !st.files[f].is_empty()
                        && (st.files[f].len() + th.data.len()) as u64 > max_ithmb_size
                    {
                        st.files.push(Vec::new());
                        f += 1;
                    }
                    let off = st.files[f].len() as u32;
                    st.files[f].extend_from_slice(&th.data);
                    st.slots.insert(key, (f, off, th.clone()));
                    (f, off, th)
                }
            };
            let fname = format!(":F{}_{}.ithmb", fmt.id, file_idx + 1);
            let name_mhod = artwork_string_mhod(3, &fname);
            let mut ni = Vec::new();
            put_bytes(&mut ni, 0, b"mhni");
            put_u32(&mut ni, 4, 0x4C);
            put_u32(&mut ni, 8, 0x4C + name_mhod.len() as u32);
            put_u32(&mut ni, 0x0C, 1);
            put_u32(&mut ni, 0x10, fmt.id);
            put_u32(&mut ni, 0x14, off);
            put_u32(&mut ni, 0x18, fmt.image_size() as u32);
            put_u16(&mut ni, 0x1C, th.vpad as u16);
            put_u16(&mut ni, 0x1E, th.hpad as u16);
            put_u16(&mut ni, 0x20, th.height);
            put_u16(&mut ni, 0x22, th.width);
            ni.resize(0x4C, 0);
            ni.extend_from_slice(&name_mhod);
            let kind = if fmt.id >= 900 { 2 } else { 5 };
            children.push(artwork_mhod(kind, &ni));
        }
        let body: Vec<u8> = children.concat();
        let mut ii = Vec::new();
        put_bytes(&mut ii, 0, b"mhii");
        put_u32(&mut ii, 4, 0x98);
        put_u32(&mut ii, 8, 0x98 + body.len() as u32);
        put_u32(&mut ii, 0x0C, formats.len() as u32);
        put_u32(&mut ii, 0x10, id);
        put_u64(&mut ii, 0x14, e.track_dbid);
        ii.resize(0x98, 0);
        ii.extend_from_slice(&body);
        items.push(ii);
        refs.push(ArtworkRef { track_dbid: e.track_dbid, image_id: id, source_size: e.image.pixels.len() as u32 });
    }

    let mut s1 = list_chunk(b"mhli", items.len() as u32);
    for i in &items {
        s1.extend_from_slice(i);
    }
    let s2 = list_chunk(b"mhla", 0);
    let mut s3 = list_chunk(b"mhlf", formats.len() as u32);
    for f in formats {
        let mut b = Vec::new();
        put_bytes(&mut b, 0, b"mhif");
        put_u32(&mut b, 4, 0x7C);
        put_u32(&mut b, 8, 0x7C);
        put_u32(&mut b, 0x10, f.id);
        put_u32(&mut b, 0x14, f.image_size() as u32);
        b.resize(0x7C, 0);
        s3.extend_from_slice(&b);
    }
    let body = [section(1, &s1), section(2, &s2), section(3, &s3)].concat();
    let mut db = Vec::new();
    put_bytes(&mut db, 0, b"mhfd");
    put_u32(&mut db, 4, 0x84);
    put_u32(&mut db, 8, 0x84 + body.len() as u32);
    put_u32(&mut db, 0x0C, 0);
    put_u32(&mut db, 0x10, 3);
    put_u32(&mut db, 0x14, 3);
    put_u32(&mut db, 0x1C, next_id);
    put_u8(&mut db, 0x30, 2);
    db.resize(0x84, 0);
    db.extend_from_slice(&body);

    let mut ithmb_files = Vec::new();
    for (fmt, st) in formats.iter().zip(states) {
        for (i, data) in st.files.into_iter().enumerate() {
            if !data.is_empty() {
                ithmb_files.push((format!("F{}_{}.ithmb", fmt.id, i + 1), data));
            }
        }
    }
    BuiltArtwork { artwork_db: db, ithmb_files, refs }
}

/// Write ArtworkDB and `.ithmb` files into `artwork_dir` (old `F*.ithmb`
/// files are removed first; the DB itself is replaced atomically). The
/// folder must not be a link, and only plain files inside it are touched
/// (see [`lime_safefs::SafeRoot`]).
pub fn write_artwork_db(
    artwork_dir: &Path,
    formats: &[ArtworkFormat],
    entries: &[ArtworkEntry],
    max_ithmb_size: u64,
) -> std::io::Result<Vec<ArtworkRef>> {
    std::fs::create_dir_all(artwork_dir)?;
    if lime_safefs::is_reparse(&std::fs::symlink_metadata(artwork_dir)?) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{} is a link; refusing to write artwork", artwork_dir.display())));
    }
    let root = lime_safefs::SafeRoot::open(artwork_dir)?;
    let built = build_artwork_db(formats, entries, max_ithmb_size);
    if let Ok(rd) = std::fs::read_dir(artwork_dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with('F') && n.to_ascii_lowercase().ends_with(".ithmb") {
                root.remove_file(&artwork_dir.join(&n))?;
            }
        }
    }
    for (name, data) in &built.ithmb_files {
        root.write_atomic(&artwork_dir.join(name), data)?;
    }
    root.write_atomic(&artwork_dir.join("ArtworkDB"), &built.artwork_db)?;
    Ok(built.refs)
}

/// One thumbnail reference read back from an ArtworkDB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbRef {
    pub format_id: u32,
    pub file: String,
    pub offset: u32,
    pub size: u32,
    pub width: u16,
    pub height: u16,
}

/// One `mhii` read back from an ArtworkDB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkImage {
    pub image_id: u32,
    pub track_dbid: u64,
    pub thumbs: Vec<ThumbRef>,
}

/// `(header_len, total_len)` of the record at `off`, validated: header at
/// least 12 bytes, header <= total, and the record ends within `end`. Every
/// loop below advances by a validated total, so it always makes progress.
fn record(b: &[u8], off: usize, end: usize) -> Option<(usize, usize)> {
    let h = u32_at(b, off + 4) as usize;
    let t = u32_at(b, off + 8) as usize;
    (h >= 12 && h <= t && off.checked_add(t)? <= end.min(b.len())).then_some((h, t))
}

/// Header length of a list record (`mhli`, whose third word is a count).
fn list_header(b: &[u8], off: usize, end: usize) -> Option<usize> {
    let h = u32_at(b, off + 4) as usize;
    (h >= 12 && off.checked_add(h)? <= end.min(b.len())).then_some(h)
}

/// Minimal ArtworkDB reader (image list only). Device-supplied: malformed
/// lengths make it return `None` rather than loop or panic.
pub fn read_artwork_db(b: &[u8]) -> Option<Vec<ArtworkImage>> {
    if &magic_at(b, 0) != b"mhfd" {
        return None;
    }
    let mut out = Vec::new();
    let nsec = u32_at(b, 0x14);
    let mut off = u32_at(b, 4) as usize;
    if off < 12 || off > b.len() {
        return None;
    }
    for _ in 0..nsec {
        if &magic_at(b, off) != b"mhsd" {
            return None;
        }
        let (sh, total) = record(b, off, b.len())?;
        let sec_end = off + total;
        if u32_at(b, off + 0x0C) & 0xFFFF == 1 {
            let lo = off + sh;
            let lh = list_header(b, lo, sec_end)?;
            let n = u32_at(b, lo + 8);
            let mut p = lo + lh;
            for _ in 0..n {
                if &magic_at(b, p) != b"mhii" {
                    return None;
                }
                let (ih, it) = record(b, p, sec_end)?;
                let img_end = p + it;
                let mut img = ArtworkImage { image_id: u32_at(b, p + 0x10), track_dbid: u64_at(b, p + 0x14), thumbs: vec![] };
                let nchild = u32_at(b, p + 0x0C);
                let mut q = p + ih;
                for _ in 0..nchild {
                    if q >= img_end {
                        break;
                    }
                    let (ch, ct) = record(b, q, img_end)?;
                    let ni = q + ch;
                    if &magic_at(b, ni) == b"mhni" {
                        let (nh, _) = record(b, ni, q + ct)?;
                        let sm = ni + nh;
                        let slen = u32_at(b, sm + 0x18) as usize;
                        let s = sm.checked_add(0x24).and_then(|a| Some((a, a.checked_add(slen)?))).filter(|&(_, z)| z <= q + ct).and_then(|(a, z)| b.get(a..z)).map(from_utf16le).unwrap_or_default();
                        img.thumbs.push(ThumbRef {
                            format_id: u32_at(b, ni + 0x10),
                            file: s,
                            offset: u32_at(b, ni + 0x14),
                            size: u32_at(b, ni + 0x18),
                            height: u16_at(b, ni + 0x20),
                            width: u16_at(b, ni + 0x22),
                        });
                    }
                    q += ct;
                }
                out.push(img);
                p = img_end;
            }
        }
        off = sec_end;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb565_packing() {
        assert_eq!(rgb565(255, 0, 0), 0xF800);
        assert_eq!(rgb565(0, 255, 0), 0x07E0);
        assert_eq!(rgb565(0, 0, 255), 0x001F);
    }

    #[test]
    fn classic_formats() {
        let f = builtin_formats(11);
        assert!(f.iter().any(|x| x.id == 1055 && x.width == 128));
        assert!(f.iter().any(|x| x.id == 1064 && x.pixel == PixelFormat::Bgra));
        assert!(!f.iter().any(|x| x.id == 1056));
    }

    #[test]
    fn encode_l565_and_b565() {
        let img = RgbaImage::solid(10, 10, [255, 0, 0, 255]);
        let le = ArtworkFormat { id: 1055, width: 4, height: 4, pixel: Rgb565Le, row_align: 1 };
        let t = encode_thumb(&img, &le);
        assert_eq!(t.data.len(), 32);
        assert_eq!(&t.data[0..2], &[0x00, 0xF8]);
        let be = ArtworkFormat { pixel: Rgb565Be, ..le };
        assert_eq!(&encode_thumb(&img, &be).data[0..2], &[0xF8, 0x00]);
    }

    #[test]
    fn letterbox_padding() {
        let img = RgbaImage::solid(20, 10, [0, 0, 255, 255]);
        let f = ArtworkFormat { id: 1, width: 8, height: 8, pixel: Rgb565Le, row_align: 1 };
        let t = encode_thumb(&img, &f);
        assert_eq!((t.width, t.height, t.hpad, t.vpad), (8, 4, 0, 2));
        // top row is black padding, row 2 is blue
        assert_eq!(&t.data[0..2], &[0, 0]);
        assert_eq!(u16::from_le_bytes([t.data[2 * 16], t.data[2 * 16 + 1]]), 0x001F);
    }

    #[test]
    fn artwork_db_structure() {
        let fmts = vec![
            ArtworkFormat { id: 1055, width: 8, height: 8, pixel: Rgb565Le, row_align: 1 },
            ArtworkFormat { id: 1061, width: 4, height: 4, pixel: Rgb565Le, row_align: 1 },
        ];
        let red = RgbaImage::solid(16, 16, [255, 0, 0, 255]);
        let green = RgbaImage::solid(16, 16, [0, 255, 0, 255]);
        let entries = vec![
            ArtworkEntry { track_dbid: 1, image: red.clone() },
            ArtworkEntry { track_dbid: 2, image: red },
            ArtworkEntry { track_dbid: 3, image: green },
        ];
        let b = build_artwork_db(&fmts, &entries, 0);
        let db = &b.artwork_db;
        assert_eq!(&db[0..4], b"mhfd");
        assert_eq!(u32_at(db, 4), 0x84);
        assert_eq!(u32_at(db, 8) as usize, db.len());
        assert_eq!(u32_at(db, 0x14), 3);
        assert_eq!(u32_at(db, 0x1C), FIRST_IMAGE_ID + 3);
        // dedupe: two unique images per format
        let f1055 = b.ithmb_files.iter().find(|f| f.0 == "F1055_1.ithmb").unwrap();
        assert_eq!(f1055.1.len(), 2 * 128);
        let imgs = read_artwork_db(db).unwrap();
        assert_eq!(imgs.len(), 3);
        assert_eq!(imgs[1].track_dbid, 2);
        assert_eq!(imgs[0].thumbs[0].offset, imgs[1].thumbs[0].offset);
        assert_eq!(imgs[2].thumbs[0].offset, 128);
        assert_eq!(imgs[2].thumbs[1].file, ":F1061_1.ithmb");
        assert_eq!(b.refs[2].image_id, FIRST_IMAGE_ID + 2);
    }

    #[test]
    fn ithmb_rollover() {
        let fmts = vec![ArtworkFormat { id: 1055, width: 4, height: 4, pixel: Rgb565Le, row_align: 1 }];
        let entries: Vec<_> = (0..3u8)
            .map(|i| ArtworkEntry { track_dbid: i as u64, image: RgbaImage::solid(4, 4, [i * 50, 0, 0, 255]) })
            .collect();
        let b = build_artwork_db(&fmts, &entries, 64);
        assert_eq!(b.ithmb_files.len(), 2);
        assert_eq!(b.ithmb_files[0].1.len(), 64);
    }
}

#[cfg(test)]
mod read_robustness_tests {
    use super::*;

    fn seed() -> Vec<u8> {
        let fmts = builtin_formats(11);
        let img = RgbaImage::new(8, 8, vec![200u8; 256]).unwrap();
        let entries = vec![ArtworkEntry { track_dbid: 1, image: img.clone() }, ArtworkEntry { track_dbid: 2, image: img }];
        build_artwork_db(&fmts, &entries, 0).artwork_db
    }

    /// Audit F12: zero / short record lengths must not loop (or grow the
    /// output) forever; overruns are rejected.
    #[test]
    fn zero_lengths_terminate() {
        let good = seed();
        assert_eq!(read_artwork_db(&good).unwrap().len(), 2);
        // mhsd total = 0 with a huge section count.
        let mut b = good.clone();
        b[0x14..0x18].copy_from_slice(&u32::MAX.to_le_bytes());
        let off = b.windows(4).position(|w| w == b"mhsd").unwrap();
        b[off + 8..off + 12].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(read_artwork_db(&b), None);
        // mhii total = 0 with a huge image count.
        let mut b = good.clone();
        let li = b.windows(4).position(|w| w == b"mhli").unwrap();
        b[li + 8..li + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        let ii = b.windows(4).position(|w| w == b"mhii").unwrap();
        b[ii + 8..ii + 12].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(read_artwork_db(&b), None);
        // mhii with a huge child count and a zero-length child.
        let mut b = good.clone();
        let ii = b.windows(4).position(|w| w == b"mhii").unwrap();
        b[ii + 0x0C..ii + 0x10].copy_from_slice(&u32::MAX.to_le_bytes());
        let h = u32::from_le_bytes(b[ii + 4..ii + 8].try_into().unwrap()) as usize;
        b[ii + h + 8..ii + h + 12].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(read_artwork_db(&b), None);
        // Section running past the end of the file.
        let mut b = good;
        let off = b.windows(4).position(|w| w == b"mhsd").unwrap();
        b[off + 8..off + 12].copy_from_slice(&0x7fff_fff0u32.to_le_bytes());
        assert_eq!(read_artwork_db(&b), None);
    }

    /// Deterministic mutation fuzz (smaller than the audit's 300k): no panic,
    /// no hang.
    #[test]
    fn mutated_artwork_db_never_panics() {
        let seed = seed();
        let mut x = 0x2545_F491_4F6C_DD1Du64;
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
            let r = std::panic::catch_unwind(|| read_artwork_db(&b).map(|v| v.len()));
            assert!(r.is_ok());
        }
    }
}
