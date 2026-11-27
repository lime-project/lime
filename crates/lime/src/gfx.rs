//! Small anti-aliased drawing layer over GDI+ (flat C API): rounded
//! rectangles, ellipses and polygons with solid, gradient, multi-stop and
//! radial fills, all with optional alpha. Text stays on GDI (ClearType);
//! both draw into the same DC.
//!
//! When a paint pass runs on an alpha surface (layered windows, GPU
//! overlays), `G::new` wraps the surface's premultiplied pixels directly so
//! GDI+ writes real alpha.
//!
//! Flat skins: every `G` made while the skin is flat ([`crate::skin::is_flat`])
//! flattens its fills ([`flatten`]): gradients become their average colour,
//! glows, halos and fade-to-clear sheens are dropped. Painters that need
//! exact fills either way (album art, the disc) call [`G::exact`].

use std::cell::Cell;
use windows_sys::Win32::Foundation::COLORREF;
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::*;

pub fn startup() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
    let mut token = 0usize;
    unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
}

/// COLORREF (0x00BBGGRR) → opaque ARGB.
pub const fn argb(c: COLORREF) -> u32 {
    0xFF00_0000 | (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16) & 0xFF
}

/// COLORREF + alpha → ARGB.
pub const fn ca(c: COLORREF, a: u8) -> u32 {
    (argb(c) & 0x00FF_FFFF) | (a as u32) << 24
}

/// White / black with alpha.
pub const fn wa(a: u8) -> u32 {
    (a as u32) << 24 | 0x00FF_FFFF
}
pub const fn ka(a: u8) -> u32 {
    (a as u32) << 24
}

/// A fill. `Solid`/`Vertical` take COLORREFs; the `A*` variants take ARGB.
#[derive(Clone, Copy)]
pub enum Fill {
    Solid(COLORREF),
    Vertical(COLORREF, COLORREF),
    A(u32),
    VA(u32, u32),
    /// Vertical multi-stop gradient: (position 0..1, ARGB) pairs.
    Stops([(f32, u32); 4]),
    /// Radial: centre colour → edge colour over the shape.
    Radial(u32, u32),
    /// Radial with a solid core: the centre colour fills `focus` (0..1) of
    /// the radius, then fades to the edge colour (halos, glows).
    Glow(u32, u32, f32),
}

thread_local! {
    /// Active alpha surface: (dc, bits, width, height, stride in bytes).
    static SURFACE: Cell<Option<(HDC, *mut u8, i32, i32, i32)>> = const { Cell::new(None) };
}

/// Register (or clear) the premultiplied 32-bpp surface behind `dc`.
pub fn set_surface(s: Option<(HDC, *mut u8, i32, i32, i32)>) {
    SURFACE.with(|c| c.set(s));
}

/// True when `dc` is the active alpha surface (text must keep alpha too).
pub fn is_surface(dc: HDC) -> bool {
    SURFACE.with(|c| c.get()).is_some_and(|s| s.0 == dc)
}

pub struct G(*mut GpGraphics, *mut GpBitmap, Cell<bool>);

/// Blend two ARGB colours (straight alpha) `t` of the way from `a` to `b`.
fn lerp_argb(a: u32, b: u32, t: f32) -> u32 {
    let ch = |sh: u32| {
        let (x, y) = (((a >> sh) & 0xFF) as f32, ((b >> sh) & 0xFF) as f32);
        ((x + (y - x) * t).round().clamp(0.0, 255.0) as u32) << sh
    };
    ch(0) | ch(8) | ch(16) | ch(24)
}

/// The flat-skin version of a fill: `None` = draw nothing (glow, halo,
/// white highlight sheen, colour fading to clear); gradients collapse to
/// their average colour; black shadow / scrim fades stay (they keep text
/// over art readable).
pub fn flatten(f: Fill) -> Option<Fill> {
    let alpha = |c: u32| c >> 24;
    let rgb_of = |c: u32| c & 0x00FF_FFFF;
    match f {
        Fill::Solid(_) | Fill::A(_) => Some(f),
        Fill::Vertical(a, z) => Some(Fill::A(lerp_argb(argb(a), argb(z), 0.5))),
        Fill::VA(a, z) => {
            if rgb_of(a) == 0 && rgb_of(z) == 0 {
                Some(f)
            } else if (rgb_of(a) == 0x00FF_FFFF && rgb_of(z) == 0x00FF_FFFF) || alpha(a) == 0 || alpha(z) == 0 {
                None
            } else {
                Some(Fill::A(lerp_argb(a, z, 0.5)))
            }
        }
        Fill::Stops(st) => {
            // Area-weighted average of the piecewise-linear ramp.
            let mut acc = [0f32; 4];
            let mut span = 0f32;
            for w in st.windows(2) {
                let len = (w[1].0 - w[0].0).max(0.0);
                let mid = lerp_argb(w[0].1, w[1].1, 0.5);
                for (i, sh) in [0u32, 8, 16, 24].into_iter().enumerate() {
                    acc[i] += ((mid >> sh) & 0xFF) as f32 * len;
                }
                span += len;
            }
            if span <= 0.0 {
                return Some(Fill::A(st[0].1));
            }
            let c = acc.iter().zip([0u32, 8, 16, 24]).fold(0u32, |c, (v, sh)| c | (((v / span).round().clamp(0.0, 255.0) as u32) << sh));
            Some(Fill::A(c))
        }
        Fill::Radial(c, e) | Fill::Glow(c, e, _) => {
            if alpha(e) == 0 {
                None
            } else {
                Some(Fill::A(lerp_argb(c, e, 0.5)))
            }
        }
    }
}

impl Drop for G {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.0);
            if !self.1.is_null() {
                GdipDisposeImage(self.1 as *mut GpImage);
            }
        }
    }
}

impl G {
    pub unsafe fn new(dc: HDC) -> G {
        let mut g = std::ptr::null_mut();
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        match SURFACE.with(|c| c.get()).filter(|s| s.0 == dc) {
            Some((_, bits, w, h, stride)) => {
                windows_sys::Win32::Graphics::Gdi::GdiFlush();
                GdipCreateBitmapFromScan0(w, h, stride, 0xE200B /* PixelFormat32bppPARGB */, bits, &mut bmp);
                GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g);
            }
            None => {
                GdipCreateFromHDC(dc, &mut g);
            }
        }
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        G(g, bmp, Cell::new(crate::skin::is_flat()))
    }

    /// about: draw straight into opaque 32-bpp top-down pixels (a DIB
    /// section's bits) without the per-primitive round trip through an HDC.
    pub unsafe fn on_bits(bits: *mut u8, w: i32, h: i32) -> G {
        let mut g = std::ptr::null_mut();
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        windows_sys::Win32::Graphics::Gdi::GdiFlush();
        GdipCreateBitmapFromScan0(w, h, w * 4, 0x22009 /* PixelFormat32bppRGB */, bits, &mut bmp);
        GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        G(g, bmp, Cell::new(crate::skin::is_flat()))
    }

    /// Draw fills exactly as given, also under a flat skin (art, objects).
    pub fn exact(self) -> G {
        self.2.set(false);
        self
    }

    /// Fill as this painter draws it (`None` = skip).
    fn eff(&self, f: Fill) -> Option<Fill> {
        if self.2.get() {
            flatten(f)
        } else {
            Some(f)
        }
    }

    /// about: the GDI+ graphics for calls this layer does not wrap
    /// (rotation, image drawing).
    pub fn raw(&self) -> *mut GpGraphics {
        self.0
    }

    /// Shift all following drawing by (dx, dy).
    pub unsafe fn translate(&self, dx: f32, dy: f32) {
        GdipTranslateWorldTransform(self.0, dx, dy, MatrixOrderPrepend);
    }

    unsafe fn brush(&self, f: Fill, x: f32, y: f32, w: f32, h: f32, shape: Option<*mut GpPath>) -> *mut GpBrush {
        let line = |a: u32, z: u32| {
            // Pad the rect slightly so the tiling seam never shows.
            let r = RectF { X: x, Y: y - 0.5, Width: w.max(1.0), Height: h.max(1.0) + 1.0 };
            let mut b = std::ptr::null_mut();
            GdipCreateLineBrushFromRect(&r, a, z, LinearGradientModeVertical, WrapModeTileFlipXY, &mut b);
            b
        };
        match f {
            Fill::Solid(c) | Fill::A(c) => {
                let c = if let Fill::Solid(_) = f { argb(c) } else { c };
                let mut b = std::ptr::null_mut();
                GdipCreateSolidFill(c, &mut b);
                b as *mut GpBrush
            }
            Fill::Vertical(a, z) => line(argb(a), argb(z)) as *mut GpBrush,
            Fill::VA(a, z) => line(a, z) as *mut GpBrush,
            Fill::Stops(stops) => {
                let b = line(stops[0].1, stops[3].1);
                let cols: Vec<u32> = stops.iter().map(|s| s.1).collect();
                let pos: Vec<f32> = stops.iter().map(|s| s.0).collect();
                GdipSetLinePresetBlend(b, cols.as_ptr(), pos.as_ptr(), 4);
                b as *mut GpBrush
            }
            Fill::Radial(c, e) | Fill::Glow(c, e, _) => {
                let mut own = std::ptr::null_mut();
                let p = match shape {
                    Some(p) => p,
                    None => {
                        GdipCreatePath(FillModeAlternate, &mut own);
                        GdipAddPathEllipse(own, x, y, w, h);
                        own
                    }
                };
                let mut b = std::ptr::null_mut();
                GdipCreatePathGradientFromPath(p, &mut b);
                GdipSetPathGradientCenterColor(b, c);
                let mut n = 1;
                GdipSetPathGradientSurroundColorsWithCount(b, &e, &mut n);
                if let Fill::Glow(_, _, focus) = f {
                    GdipSetPathGradientFocusScales(b, focus, focus);
                }
                if !own.is_null() {
                    GdipDeletePath(own);
                }
                b as *mut GpBrush
            }
        }
    }

    unsafe fn rrect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        let d = (r * 2.0).min(w).min(h).max(0.01);
        GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(p);
        p
    }

    unsafe fn stroke(&self, p: *mut GpPath, c: u32, width: f32) {
        let mut pen = std::ptr::null_mut();
        GdipCreatePen1(c, width, UnitPixel, &mut pen);
        GdipDrawPath(self.0, pen, p);
        GdipDeletePen(pen);
    }

    /// Filled rounded rectangle with an optional 1px outline (drawn inside).
    pub unsafe fn rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, edge: Option<COLORREF>) {
        self.rrect_a(x, y, w, h, r, fill, edge.map(argb));
    }

    /// `rrect` with an ARGB outline.
    pub unsafe fn rrect_a(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, edge: Option<u32>) {
        let (x, y, w, h) = (x + 0.5, y + 0.5, w - 1.0, h - 1.0);
        let p = Self::rrect_path(x, y, w, h, r);
        if let Some(fill) = self.eff(fill) {
            let b = self.brush(fill, x, y, w, h, Some(p));
            GdipFillPath(self.0, b, p);
            GdipDeleteBrush(b);
        }
        if let Some(c) = edge {
            self.stroke(p, c, 1.0);
        }
        GdipDeletePath(p);
    }

    /// Rounded-rectangle outline only (ARGB, any width).
    pub unsafe fn rrect_line(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, width: f32) {
        let p = Self::rrect_path(x + 0.5, y + 0.5, w - 1.0, h - 1.0, r);
        self.stroke(p, c, width);
        GdipDeletePath(p);
    }

    pub unsafe fn ellipse(&self, x: f32, y: f32, w: f32, h: f32, fill: Fill, edge: Option<COLORREF>) {
        self.ellipse_a(x, y, w, h, fill, edge.map(argb));
    }

    pub unsafe fn ellipse_a(&self, x: f32, y: f32, w: f32, h: f32, fill: Fill, edge: Option<u32>) {
        let (x, y, w, h) = (x + 0.5, y + 0.5, w - 1.0, h - 1.0);
        if let Some(fill) = self.eff(fill) {
            let b = self.brush(fill, x, y, w, h, None);
            GdipFillEllipse(self.0, b, x, y, w, h);
            GdipDeleteBrush(b);
        }
        if let Some(c) = edge {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(c, 1.0, UnitPixel, &mut pen);
            GdipDrawEllipse(self.0, pen, x, y, w, h);
            GdipDeletePen(pen);
        }
    }

    pub unsafe fn ring(&self, x: f32, y: f32, w: f32, h: f32, width: f32, c: COLORREF) {
        self.ring_a(x, y, w, h, width, argb(c));
    }

    pub unsafe fn ring_a(&self, x: f32, y: f32, w: f32, h: f32, width: f32, c: u32) {
        let mut pen = std::ptr::null_mut();
        GdipCreatePen1(c, width, UnitPixel, &mut pen);
        GdipDrawEllipse(self.0, pen, x, y, w, h);
        GdipDeletePen(pen);
    }

    pub unsafe fn poly(&self, pts: &[(f32, f32)], c: COLORREF) {
        self.poly_a(pts, argb(c));
    }

    pub unsafe fn poly_a(&self, pts: &[(f32, f32)], c: u32) {
        let p: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        let b = self.brush(Fill::A(c), 0.0, 0.0, 1.0, 1.0, None);
        GdipFillPolygon(self.0, b, p.as_ptr(), p.len() as i32, FillModeAlternate);
        GdipDeleteBrush(b);
    }

    pub unsafe fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, c: COLORREF) {
        self.line_a(x1, y1, x2, y2, width, argb(c));
    }

    pub unsafe fn line_a(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, c: u32) {
        let mut pen = std::ptr::null_mut();
        GdipCreatePen1(c, width, UnitPixel, &mut pen);
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        GdipAddPathLine(p, x1, y1, x2, y2);
        GdipDrawPath(self.0, pen, p);
        GdipDeletePath(p);
        GdipDeletePen(pen);
    }

    /// Axis-aligned rectangle fill (no anti-aliasing on the edges).
    pub unsafe fn rect(&self, x: f32, y: f32, w: f32, h: f32, fill: Fill) {
        let Some(fill) = self.eff(fill) else { return };
        GdipSetSmoothingMode(self.0, SmoothingModeNone);
        let b = self.brush(fill, x, y, w, h, None);
        GdipFillRectangle(self.0, b, x, y, w, h);
        GdipDeleteBrush(b);
        GdipSetSmoothingMode(self.0, SmoothingModeAntiAlias);
    }

    /// Restrict drawing to an ellipse / rounded rect until `unclip`.
    pub unsafe fn clip_ellipse(&self, x: f32, y: f32, w: f32, h: f32) {
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        GdipAddPathEllipse(p, x, y, w, h);
        GdipSetClipPath(self.0, p, CombineModeReplace);
        GdipDeletePath(p);
    }
    pub unsafe fn clip_rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let p = Self::rrect_path(x, y, w, h, r);
        GdipSetClipPath(self.0, p, CombineModeReplace);
        GdipDeletePath(p);
    }
    pub unsafe fn unclip(&self) {
        GdipResetClip(self.0);
    }
}

/// Draw a top-down 32-bpp BGRA image (opaque or premultiplied on white)
/// scaled into `dst` (x, y, w, h) with halftone filtering.
pub unsafe fn draw_bgra(dc: HDC, dst: (i32, i32, i32, i32), src_w: u32, src_h: u32, bgra: &[u8]) {
    use windows_sys::Win32::Graphics::Gdi::*;
    if src_w == 0 || src_h == 0 || bgra.len() < (src_w * src_h * 4) as usize {
        return;
    }
    let mut bi: BITMAPINFO = std::mem::zeroed();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = src_w as i32;
    bi.bmiHeader.biHeight = -(src_h as i32);
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;
    SetStretchBltMode(dc, HALFTONE);
    SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
    StretchDIBits(dc, dst.0, dst.1, dst.2, dst.3, 0, 0, src_w as i32, src_h as i32, bgra.as_ptr() as *const _, &bi, DIB_RGB_COLORS, SRCCOPY);
}

/// Draw the bottom `frac` (0..1) of a top-down BGRA image mirrored
/// vertically into `dst` (reflections under album art).
pub unsafe fn draw_bgra_flipped(dc: HDC, dst: (i32, i32, i32, i32), src_w: u32, src_h: u32, bgra: &[u8], frac: f32) {
    if src_w == 0 || src_h == 0 || bgra.len() < (src_w * src_h * 4) as usize {
        return;
    }
    let rows = ((src_h as f32 * frac.clamp(0.0, 1.0)).ceil() as u32).clamp(1, src_h);
    let stride = src_w as usize * 4;
    let mut out = Vec::with_capacity(stride * rows as usize);
    for r in 0..rows {
        let sy = (src_h - 1 - r) as usize;
        out.extend_from_slice(&bgra[sy * stride..(sy + 1) * stride]);
    }
    draw_bgra(dc, dst, src_w, rows, &out);
}

/// Straight RGBA → BGRA flattened onto white (for `draw_bgra`).
pub fn rgba_to_bgra_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        out.extend_from_slice(&[mix(p[2]), mix(p[1]), mix(p[0]), 255]);
    }
    out
}

/// Fit (w, h) into a box, keeping aspect: (x, y, w, h) centred.
pub fn fit(src_w: u32, src_h: u32, bx: i32, by: i32, bw: i32, bh: i32) -> (i32, i32, i32, i32) {
    if src_w == 0 || src_h == 0 {
        return (bx, by, 0, 0);
    }
    let s = (bw as f32 / src_w as f32).min(bh as f32 / src_h as f32);
    let (w, h) = ((src_w as f32 * s).round() as i32, (src_h as f32 * s).round() as i32);
    (bx + (bw - w) / 2, by + (bh - h) / 2, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_rules() {
        // Glows and white sheens vanish, black fades stay, gradients average.
        assert!(flatten(Fill::Glow(0x80FF_0000, 0x00FF_0000, 0.5)).is_none());
        assert!(flatten(Fill::Radial(0x80FF_FFFF, 0)).is_none());
        assert!(flatten(Fill::VA(wa(120), wa(0))).is_none());
        assert!(flatten(Fill::VA(wa(90), wa(10))).is_none());
        assert!(matches!(flatten(Fill::VA(ka(150), ka(0))), Some(Fill::VA(..))));
        match flatten(Fill::Vertical(0x000000, 0xFEFEFE)) {
            Some(Fill::A(c)) => assert_eq!(c, 0xFF7F_7F7F),
            _ => panic!("vertical"),
        }
        match flatten(Fill::Stops([(0.0, 0xFF00_0000), (0.5, 0xFF00_0000), (0.5, 0xFFFF_FFFF), (1.0, 0xFFFF_FFFF)])) {
            Some(Fill::A(c)) => assert_eq!(c & 0xFF, 0x80),
            _ => panic!("stops"),
        }
    }
}
