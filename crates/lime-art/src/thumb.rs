//! Decoding, high-quality downscaling and encoding of thumbnails.

use crate::{ArtError, ArtId, Result};
use fast_image_resize as fir;
use image::{DynamicImage, ImageReader, Limits};
use std::io::Cursor;

/// The cached thumbnail sizes (bounding square, in px).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ThumbSize {
    S64,
    S160,
    S320,
}

impl ThumbSize {
    pub const ALL: [ThumbSize; 3] = [ThumbSize::S64, ThumbSize::S160, ThumbSize::S320];

    pub fn px(self) -> u32 {
        match self {
            ThumbSize::S64 => 64,
            ThumbSize::S160 => 160,
            ThumbSize::S320 => 320,
        }
    }

    /// The smallest cached size that is at least `px` (S320 if none is).
    /// Use for DPI-scaled cells, e.g. `for_px(cell * dpi / 96)`.
    pub fn for_px(px: u32) -> ThumbSize {
        Self::ALL.into_iter().find(|s| s.px() >= px).unwrap_or(ThumbSize::S320)
    }
}

/// A decoded thumbnail.
///
/// The image fits inside a `size.px()` square with its aspect ratio kept
/// (longest side = `size.px()`, never upscaled), so `width`/`height` may be
/// smaller than the box: callers centre it in their cell, or use
/// [`Thumb::letterboxed`] for an exact square with transparent padding.
///
/// `bgra` is premultiplied BGRA, top-down, stride `width * 4` — directly
/// usable as the bits of a top-down 32-bpp DIB section for `AlphaBlend`.
/// Stored thumbnails are opaque (alpha is flattened onto white when cached).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    pub id: ArtId,
    pub size: ThumbSize,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Thumb {
    /// Approximate heap bytes (used by the memory LRU budget).
    pub fn byte_len(&self) -> usize {
        self.bgra.len() + std::mem::size_of::<Self>()
    }

    /// Premultiplied BGRA of pixel (x, y).
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.bgra[i], self.bgra[i + 1], self.bgra[i + 2], self.bgra[i + 3]]
    }

    /// A `size.px()` square copy with the image centred on fully transparent
    /// (0,0,0,0) padding.
    pub fn letterboxed(&self) -> Thumb {
        let s = self.size.px().max(self.width).max(self.height);
        let mut out = vec![0u8; (s * s * 4) as usize];
        let ox = (s - self.width) / 2;
        let oy = (s - self.height) / 2;
        let row = (self.width * 4) as usize;
        for y in 0..self.height {
            let src = (y * self.width * 4) as usize;
            let dst = (((y + oy) * s + ox) * 4) as usize;
            out[dst..dst + row].copy_from_slice(&self.bgra[src..src + row]);
        }
        Thumb { id: self.id, size: self.size, width: s, height: s, bgra: out }
    }
}

/// Fit `w`×`h` inside a `box_px` square, keeping aspect, never upscaling.
pub(crate) fn fit(w: u32, h: u32, box_px: u32) -> (u32, u32) {
    if w <= box_px && h <= box_px {
        return (w.max(1), h.max(1));
    }
    if w >= h {
        let nh = ((h as u64 * box_px as u64 + w as u64 / 2) / w as u64).max(1) as u32;
        (box_px, nh)
    } else {
        let nw = ((w as u64 * box_px as u64 + h as u64 / 2) / h as u64).max(1) as u32;
        (nw, box_px)
    }
}

/// Largest width/height accepted when decoding artwork.
pub const MAX_DECODE_DIM: u32 = 8_192;
/// Largest decoder allocation accepted when decoding artwork.
pub const MAX_DECODE_ALLOC: u64 = 256 << 20;

/// Decode with sane limits (no 100-megapixel bombs from a bad tag): at most
/// [`MAX_DECODE_DIM`]² and [`MAX_DECODE_ALLOC`] bytes of decoder memory.
/// Decoder panics are caught and reported as decode errors.
pub(crate) fn decode_image(bytes: &[u8]) -> Result<DynamicImage> {
    let mut r = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ArtError::Decode(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    r.limits(limits);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.decode())) {
        Ok(res) => res.map_err(|e| ArtError::Decode(e.to_string())),
        Err(_) => Err(ArtError::Decode("image decoder panicked".into())),
    }
}

/// Opaque RGB8 pixels (alpha flattened onto white).
pub(crate) struct Rgb8 {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

pub(crate) fn to_rgb8(img: DynamicImage) -> Rgb8 {
    let (w, h) = (img.width(), img.height());
    let px = if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        for p in rgba.pixels() {
            let a = p[3] as u32;
            for c in 0..3 {
                out.push(((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8);
            }
        }
        out
    } else {
        img.into_rgb8().into_raw()
    };
    Rgb8 { w, h, px }
}

/// High-quality (Lanczos3, SIMD) downscale to fit `box_px`.
pub(crate) fn resize_fit(src: &Rgb8, box_px: u32, resizer: &mut fir::Resizer) -> Result<Rgb8> {
    let (w, h) = fit(src.w, src.h, box_px);
    if (w, h) == (src.w, src.h) {
        return Ok(Rgb8 { w, h, px: src.px.clone() });
    }
    let s = fir::images::ImageRef::new(src.w, src.h, &src.px, fir::PixelType::U8x3)
        .map_err(|e| ArtError::Decode(e.to_string()))?;
    let mut d = fir::images::Image::new(w, h, fir::PixelType::U8x3);
    let opts = fir::ResizeOptions::new().resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Lanczos3));
    resizer.resize(&s, &mut d, &opts).map_err(|e| ArtError::Decode(e.to_string()))?;
    Ok(Rgb8 { w, h, px: d.into_vec() })
}

/// All cached sizes from one decoded image, largest first (each smaller size
/// is resized from the 320 px result — cheap and visually identical).
pub(crate) fn make_all(img: DynamicImage) -> Result<Vec<(ThumbSize, Rgb8)>> {
    let src = to_rgb8(img);
    let mut resizer = fir::Resizer::new();
    let big = resize_fit(&src, ThumbSize::S320.px(), &mut resizer)?;
    drop(src);
    let mid = resize_fit(&big, ThumbSize::S160.px(), &mut resizer)?;
    let small = resize_fit(&big, ThumbSize::S64.px(), &mut resizer)?;
    Ok(vec![(ThumbSize::S320, big), (ThumbSize::S160, mid), (ThumbSize::S64, small)])
}

pub(crate) const JPEG_QUALITY: u8 = 88;

pub(crate) fn encode_jpeg(img: &Rgb8) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity((img.w * img.h / 2) as usize + 1024);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, JPEG_QUALITY)
        .encode(&img.px, img.w, img.h, image::ExtendedColorType::Rgb8)
        .map_err(|e| ArtError::Encode(e.to_string()))?;
    Ok(buf)
}

/// Opaque RGB → BGRA with alpha 255 (trivially premultiplied).
pub(crate) fn rgb_to_bgra(img: &Rgb8) -> Vec<u8> {
    let mut out = Vec::with_capacity(img.px.len() / 3 * 4);
    for p in img.px.as_chunks::<3>().0 {
        out.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    out
}

pub(crate) fn to_thumb(id: ArtId, size: ThumbSize, img: &Rgb8) -> Thumb {
    Thumb { id, size, width: img.w, height: img.h, bgra: rgb_to_bgra(img) }
}

/// Decode a cached thumbnail file.
pub(crate) fn decode_thumb(id: ArtId, size: ThumbSize, bytes: &[u8]) -> Result<Thumb> {
    let img = decode_image(bytes)?;
    Ok(to_thumb(id, size, &to_rgb8(img)))
}
