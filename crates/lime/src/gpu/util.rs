//! Helpers shared by the GPU views: off-screen GDI layers uploaded as
//! textures, the cover colour, hashing keys.

use super::{Error, Gpu, Tex};
use crate::gfx::G;
use std::hash::{Hash, Hasher};
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

/// A GDI-drawn layer on the GPU, placed at (x, y) in window pixels.
pub struct Overlay {
    pub tex: Tex,
    pub x: i32,
    pub y: i32,
    pub key: u64,
}

/// Off-screen 32-bpp DIB for drawing layers with GDI / GDI+.
pub struct Dib {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub unsafe fn new(w: i32, h: i32) -> Option<Dib> {
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w.max(1);
        bi.bmiHeader.biHeight = -h.max(1);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dc = CreateCompatibleDC(null_mut());
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, bmp as HGDIOBJ);
        Some(Dib { dc, bmp, old, bits: bits as *mut u8, w: w.max(1), h: h.max(1) })
    }

    pub unsafe fn clear(&self) {
        GdiFlush();
        std::ptr::write_bytes(self.bits, 0, (self.w * self.h * 4) as usize);
    }

    pub unsafe fn bytes(&self) -> &[u8] {
        GdiFlush();
        std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize)
    }

    pub unsafe fn bytes_mut(&mut self) -> &mut [u8] {
        GdiFlush();
        std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
    }

    /// Draw with GDI+ keeping real (premultiplied) alpha.
    pub unsafe fn draw_alpha(&self, f: impl FnOnce(&G)) {
        crate::gfx::set_surface(Some((self.dc, self.bits, self.w, self.h, self.w * 4)));
        {
            let g = G::new(self.dc);
            f(&g);
        }
        crate::gfx::set_surface(None);
    }

    /// GDI drawing leaves alpha at 0: make every pixel opaque.
    pub unsafe fn opaque(&mut self) {
        for p in self.bytes_mut().chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp as HGDIOBJ);
            DeleteDC(self.dc);
        }
    }
}

/// Upload a layer into `slot` (reusing the texture when the size matches).
pub fn put_layer(g: &Gpu, slot: &mut Option<Overlay>, dib: &Dib, x: i32, y: i32, key: u64) -> Result<(), Error> {
    let bytes = unsafe { dib.bytes() };
    match slot {
        Some(o) if o.tex.w == dib.w as u32 && o.tex.h == dib.h as u32 => {
            g.update(&o.tex, bytes);
            o.x = x;
            o.y = y;
            o.key = key;
        }
        _ => {
            *slot = Some(Overlay { tex: g.plain(dib.w as u32, dib.h as u32, bytes)?, x, y, key });
        }
    }
    Ok(())
}

pub fn key_of(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// COLORREF → linear-ish float RGBA (as the shaders take colours).
pub fn color(c: COLORREF) -> [f32; 4] {
    [(c & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, ((c >> 16) & 0xFF) as f32 / 255.0, 1.0]
}

/// The cover's most vivid colour (saturation- and brightness-weighted hue
/// histogram), brightened; `[-1; 3]` for black / grey covers (resolve with
/// [`or_accent`] on the UI thread: the skin is per thread).
pub fn vivid(w: u32, h: u32, bgra: &[u8]) -> [f32; 3] {
    let n = (w * h) as usize;
    let step = (n / 1500).max(1);
    let mut bins = [[0f32; 4]; 24];
    let mut seen = 0f32;
    for i in (0..n).step_by(step) {
        let Some(p) = bgra.get(i * 4..i * 4 + 4) else { break };
        let (b, g, r) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
        seen += 1.0;
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        if mx < 0.14 || sat < 0.2 {
            continue;
        }
        let d = (mx - mn).max(1e-4);
        let hue = if mx == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if mx == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        let k = ((hue / 6.0 * 24.0) as usize).min(23);
        let wgt = sat * sat * mx;
        let e = &mut bins[k];
        e[0] += r * wgt;
        e[1] += g * wgt;
        e[2] += b * wgt;
        e[3] += wgt;
    }
    let score = |k: usize| bins[(k + 23) % 24][3] * 0.5 + bins[k][3] + bins[(k + 1) % 24][3] * 0.5;
    let best = (0..24).max_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap_or(0);
    if score(best) < seen * 0.012 {
        return [-1.0; 3];
    }
    let e = bins[best];
    let c = [e[0] / e[3], e[1] / e[3], e[2] / e[3]];
    let mx = c[0].max(c[1]).max(c[2]).max(1e-3);
    c.map(|x| (x / mx).clamp(0.0, 1.0))
}

/// A [`vivid`] colour, or the skin accent where the cover has none.
pub fn or_accent(c: [f32; 3]) -> [f32; 3] {
    if c[0] < 0.0 {
        accent()
    } else {
        c
    }
}

/// A [`vivid`] colour, or the skin's depth tint lifted toward the accent
/// where the cover has none (visualizer light ramps from it to the accent).
pub fn or_depth(c: [f32; 3]) -> [f32; 3] {
    if c[0] < 0.0 {
        let sk = crate::skin::cur();
        rgb3(crate::skin::mix(sk.tint, sk.accent, 0.1))
    } else {
        c
    }
}

/// Skin accent as float RGB.
pub fn accent() -> [f32; 3] {
    rgb3(crate::skin::cur().accent)
}

/// COLORREF as float RGB.
pub fn rgb3(c: COLORREF) -> [f32; 3] {
    let c = color(c);
    [c[0], c[1], c[2]]
}

/// Album Flow backdrop colour multipliers (`g3` of the shader constants);
/// `w` = 1 on flat skins (an even backdrop, no horizon glow).
pub fn flow_bg() -> [f32; 4] {
    let sk = crate::skin::cur();
    let b = sk.flow_bg;
    [b[0], b[1], b[2], if sk.flat { 1.0 } else { 0.0 }]
}

/// Skin colours the visualizer / disc shaders take besides the accent:
/// `d3` = light end (peaks, sparkles, playheads), `d4` = third colour.
pub fn viz_colors() -> [[f32; 4]; 2] {
    let sk = crate::skin::cur();
    let (h, a) = (rgb3(sk.accent_hi), rgb3(sk.viz_alt));
    [[h[0], h[1], h[2], 0.0], [a[0], a[1], a[2], 0.0]]
}
