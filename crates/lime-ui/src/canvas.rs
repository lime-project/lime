//! The 2D canvas every panel paints with: anti-aliased rounded rectangles,
//! ellipses, polygons and lines with solid, gradient, multi-stop and radial
//! fills, plus rectangles, images, clipping and text ([`crate::text`]).
//!
//! It mirrors the Win32 build's GDI+ layer (`gfx::G`) call for call, with
//! the same geometry rules (shapes inset by half a pixel so 1 px outlines
//! land on pixel centres, gradients padded half a pixel), so painters move
//! over unchanged. Backed by tiny-skia: CPU, deterministic, the same output
//! on every system (which also makes paint code testable as PNG snapshots).
//!
//! Flat skins: a canvas made with `flat = true` flattens its fills
//! ([`flatten`]): gradients become their average colour; glows, halos and
//! fade-to-clear sheens are dropped. Painters that need exact fills either
//! way (album art, the disc) call [`Canvas::exact`].

// The drawing calls mirror the GDI+ layer's signatures (x, y, w, h, radius,
// fill, edge) so painters port unchanged.
#![allow(clippy::too_many_arguments)]

use crate::color::{argb, lerp_argb, sk, ColorRef};
use crate::geom::Rect;
use tiny_skia::{
    FillRule, FilterQuality, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Point, RadialGradient, Shader, SpreadMode,
    Stroke, Transform,
};

/// A fill. `Solid`/`Vertical` take COLORREFs; the `A*` variants take ARGB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fill {
    Solid(ColorRef),
    Vertical(ColorRef, ColorRef),
    A(u32),
    VA(u32, u32),
    /// Vertical multi-stop gradient: (position 0..1, ARGB) pairs.
    Stops([(f32, u32); 4]),
    /// Radial: centre colour to edge colour over the shape.
    Radial(u32, u32),
    /// Radial with a solid core: the centre colour fills `focus` (0..1) of
    /// the radius, then fades to the edge colour (halos, glows).
    Glow(u32, u32, f32),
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

/// A premultiplied RGBA image, ready to draw (album art, icons). Make it
/// once and keep it; drawing does not copy.
pub struct Image {
    pub(crate) px: Pixmap,
}

impl Image {
    /// From straight (non-premultiplied) RGBA rows.
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Option<Image> {
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return None;
        }
        let mut px = Pixmap::new(w, h)?;
        let (dst, _) = px.data_mut().as_chunks_mut::<4>();
        let (src, _) = rgba.as_chunks::<4>();
        for (d, s) in dst.iter_mut().zip(src) {
            let a = s[3] as u32;
            let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
            *d = [pm(s[0]), pm(s[1]), pm(s[2]), s[3]];
        }
        Some(Image { px })
    }

    /// From premultiplied BGRA rows (lime-art thumbnails, DIB-style pixels).
    pub fn from_bgra_premul(w: u32, h: u32, bgra: &[u8]) -> Option<Image> {
        if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
            return None;
        }
        let mut px = Pixmap::new(w, h)?;
        let (dst, _) = px.data_mut().as_chunks_mut::<4>();
        let (src, _) = bgra.as_chunks::<4>();
        for (d, s) in dst.iter_mut().zip(src) {
            *d = [s[2], s[1], s[0], s[3]];
        }
        Some(Image { px })
    }

    pub fn width(&self) -> u32 {
        self.px.width()
    }

    /// The pixels: premultiplied RGBA rows.
    pub fn data(&self) -> &[u8] {
        self.px.data()
    }

    pub fn height(&self) -> u32 {
        self.px.height()
    }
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

pub struct Canvas<'a> {
    pub(crate) pm: PixmapMut<'a>,
    /// Device offset of this canvas's origin (painting a sub-rectangle of a
    /// panel draws into a smaller pixmap shifted by this much).
    pub(crate) origin: (f32, f32),
    /// User translation (see [`Canvas::translate`]).
    pub(crate) shift: (f32, f32),
    pub(crate) clip: Option<Mask>,
    flat: bool,
    /// Panel size (the whole panel, also when only part of it is painted).
    size: (i32, i32),
}

impl<'a> Canvas<'a> {
    /// A canvas over `pm` showing the panel area that starts at `origin`
    /// (panel coordinates) and is `size` big in total.
    pub fn new(pm: PixmapMut<'a>, origin: (i32, i32), size: (i32, i32), flat: bool) -> Canvas<'a> {
        Canvas { pm, origin: (-origin.0 as f32, -origin.1 as f32), shift: (0.0, 0.0), clip: None, flat, size }
    }

    /// Panel width in pixels.
    pub fn width(&self) -> i32 {
        self.size.0
    }

    /// Panel height in pixels.
    pub fn height(&self) -> i32 {
        self.size.1
    }

    /// The whole panel as a rectangle (like `GetClientRect`).
    pub fn bounds(&self) -> Rect {
        Rect::xywh(0, 0, self.size.0, self.size.1)
    }

    /// Draw fills exactly as given, also under a flat skin (art, objects).
    pub fn exact(&mut self) -> &mut Self {
        self.flat = false;
        self
    }

    /// Whether fills are being flattened.
    pub fn is_flat(&self) -> bool {
        self.flat
    }

    /// Flatten fills from now on (or stop).
    pub fn set_flat(&mut self, flat: bool) {
        self.flat = flat;
    }

    /// Shift all following drawing by (dx, dy).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.shift.0 += dx;
        self.shift.1 += dy;
    }

    /// Current user translation.
    pub fn translation(&self) -> (f32, f32) {
        self.shift
    }

    /// Reset the user translation.
    pub fn reset_translation(&mut self) {
        self.shift = (0.0, 0.0);
    }

    pub(crate) fn tf(&self) -> Transform {
        Transform::from_translate(self.origin.0 + self.shift.0, self.origin.1 + self.shift.1)
    }

    /// Fill as this canvas draws it (`None` = skip).
    fn eff(&self, f: Fill) -> Option<Fill> {
        if self.flat {
            flatten(f)
        } else {
            Some(f)
        }
    }

    fn shader(&self, f: Fill, x: f32, y: f32, w: f32, h: f32) -> Shader<'static> {
        let solid = |c: u32| Shader::SolidColor(sk(c));
        let vertical = |stops: Vec<GradientStop>| {
            // Pad slightly so the seam never shows (as the GDI+ brush did).
            LinearGradient::new(Point::from_xy(x, y - 0.5), Point::from_xy(x, y + h.max(1.0) + 0.5), stops, SpreadMode::Reflect, Transform::identity())
                .unwrap_or(Shader::SolidColor(tiny_skia::Color::TRANSPARENT))
        };
        match f {
            Fill::Solid(c) => solid(argb(c)),
            Fill::A(c) => solid(c),
            Fill::Vertical(a, z) => vertical(vec![GradientStop::new(0.0, sk(argb(a))), GradientStop::new(1.0, sk(argb(z)))]),
            Fill::VA(a, z) => vertical(vec![GradientStop::new(0.0, sk(a)), GradientStop::new(1.0, sk(z))]),
            Fill::Stops(st) => vertical(st.iter().map(|&(p, c)| GradientStop::new(p.clamp(0.0, 1.0), sk(c))).collect()),
            Fill::Radial(c, e) | Fill::Glow(c, e, _) => {
                // A GDI+ path gradient over an ellipse (or rounded rect):
                // centre colour at the middle, edge colour on the outline.
                // An elliptical radial gradient: unit circle scaled to the
                // shape's half sizes.
                let focus = if let Fill::Glow(_, _, f) = f { f.clamp(0.0, 0.999) } else { 0.0 };
                let mut stops = vec![GradientStop::new(0.0, sk(c))];
                if focus > 0.0 {
                    stops.push(GradientStop::new(focus, sk(c)));
                }
                stops.push(GradientStop::new(1.0, sk(e)));
                let (rx, ry) = ((w / 2.0).max(0.01), (h / 2.0).max(0.01));
                let t = Transform::from_row(rx, 0.0, 0.0, ry, x + w / 2.0, y + h / 2.0);
                RadialGradient::new(Point::zero(), 0.0, Point::zero(), 1.0, stops, SpreadMode::Pad, t).unwrap_or_else(|| solid(c))
            }
        }
    }

    fn paint(&self, f: Fill, x: f32, y: f32, w: f32, h: f32) -> Paint<'static> {
        Paint { shader: self.shader(f, x, y, w, h), anti_alias: true, ..Default::default() }
    }

    fn solid_paint(c: u32) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color(sk(c));
        p.anti_alias = true;
        p
    }

    fn fill_path(&mut self, path: &Path, paint: &Paint) {
        let tf = self.tf();
        self.pm.fill_path(path, paint, FillRule::Winding, tf, self.clip.as_ref());
    }

    fn stroke_path(&mut self, path: &Path, c: u32, width: f32) {
        let tf = self.tf();
        let stroke = Stroke { width, ..Default::default() };
        self.pm.stroke_path(path, &Self::solid_paint(c), &stroke, tf, self.clip.as_ref());
    }

    fn rrect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        if r < 0.01 {
            return Some(PathBuilder::from_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?));
        }
        // Quarter circles as cubic Béziers (kappa).
        let k = r * 0.552_284_8;
        let mut pb = PathBuilder::new();
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.close();
        pb.finish()
    }

    fn oval_path(x: f32, y: f32, w: f32, h: f32) -> Option<Path> {
        PathBuilder::from_oval(tiny_skia::Rect::from_xywh(x, y, w, h)?)
    }

    /// Filled rounded rectangle with an optional 1 px outline (drawn inside).
    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, edge: Option<ColorRef>) {
        self.rrect_a(x, y, w, h, r, fill, edge.map(argb));
    }

    /// `rrect` with an ARGB outline.
    pub fn rrect_a(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, edge: Option<u32>) {
        let (x, y, w, h) = (x + 0.5, y + 0.5, w - 1.0, h - 1.0);
        let Some(p) = Self::rrect_path(x, y, w, h, r) else { return };
        if let Some(fill) = self.eff(fill) {
            let paint = self.paint(fill, x, y, w, h);
            self.fill_path(&p, &paint);
        }
        if let Some(c) = edge {
            self.stroke_path(&p, c, 1.0);
        }
    }

    /// Rounded-rectangle outline only (ARGB, any width).
    pub fn rrect_line(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, width: f32) {
        if let Some(p) = Self::rrect_path(x + 0.5, y + 0.5, w - 1.0, h - 1.0, r) {
            self.stroke_path(&p, c, width);
        }
    }

    pub fn ellipse(&mut self, x: f32, y: f32, w: f32, h: f32, fill: Fill, edge: Option<ColorRef>) {
        self.ellipse_a(x, y, w, h, fill, edge.map(argb));
    }

    pub fn ellipse_a(&mut self, x: f32, y: f32, w: f32, h: f32, fill: Fill, edge: Option<u32>) {
        let (x, y, w, h) = (x + 0.5, y + 0.5, w - 1.0, h - 1.0);
        let Some(p) = Self::oval_path(x, y, w, h) else { return };
        if let Some(fill) = self.eff(fill) {
            let paint = self.paint(fill, x, y, w, h);
            self.fill_path(&p, &paint);
        }
        if let Some(c) = edge {
            self.stroke_path(&p, c, 1.0);
        }
    }

    pub fn ring(&mut self, x: f32, y: f32, w: f32, h: f32, width: f32, c: ColorRef) {
        self.ring_a(x, y, w, h, width, argb(c));
    }

    pub fn ring_a(&mut self, x: f32, y: f32, w: f32, h: f32, width: f32, c: u32) {
        if let Some(p) = Self::oval_path(x, y, w, h) {
            self.stroke_path(&p, c, width);
        }
    }

    pub fn poly(&mut self, pts: &[(f32, f32)], c: ColorRef) {
        self.poly_a(pts, argb(c));
    }

    pub fn poly_a(&mut self, pts: &[(f32, f32)], c: u32) {
        let mut pb = PathBuilder::new();
        let mut it = pts.iter();
        let Some(&(x0, y0)) = it.next() else { return };
        pb.move_to(x0, y0);
        for &(x, y) in it {
            pb.line_to(x, y);
        }
        pb.close();
        if let Some(p) = pb.finish() {
            let tf = self.tf();
            self.pm.fill_path(&p, &Self::solid_paint(c), FillRule::EvenOdd, tf, self.clip.as_ref());
        }
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, c: ColorRef) {
        self.line_a(x1, y1, x2, y2, width, argb(c));
    }

    pub fn line_a(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, c: u32) {
        let mut pb = PathBuilder::new();
        pb.move_to(x1, y1);
        pb.line_to(x2, y2);
        if let Some(p) = pb.finish() {
            self.stroke_path(&p, c, width);
        }
    }

    /// Axis-aligned rectangle fill (no anti-aliasing on the edges).
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, fill: Fill) {
        let Some(fill) = self.eff(fill) else { return };
        let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) else { return };
        let mut paint = self.paint(fill, x, y, w, h);
        paint.anti_alias = false;
        let tf = self.tf();
        self.pm.fill_rect(r, &paint, tf, self.clip.as_ref());
    }

    /// Solid opaque rectangle (Win32 `FillRect` with a solid brush).
    pub fn fill(&mut self, r: &Rect, c: ColorRef) {
        self.rect(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, Fill::Solid(c));
    }

    /// Solid rectangle in ARGB (blended).
    pub fn fill_a(&mut self, r: &Rect, c: u32) {
        self.rect(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, Fill::A(c));
    }

    fn set_clip(&mut self, p: Option<Path>) {
        let Some(p) = p else { return };
        let Some(mut m) = Mask::new(self.pm.width(), self.pm.height()) else { return };
        m.fill_path(&p, FillRule::Winding, true, self.tf());
        self.clip = Some(m);
    }

    /// Restrict drawing to an ellipse / rounded rect / rectangle until
    /// [`Canvas::unclip`].
    pub fn clip_ellipse(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.set_clip(Self::oval_path(x, y, w, h));
    }

    pub fn clip_rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        self.set_clip(Self::rrect_path(x, y, w, h, r));
    }

    pub fn clip_rect(&mut self, r: &Rect) {
        let p = tiny_skia::Rect::from_xywh(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32).map(PathBuilder::from_rect);
        self.set_clip(p);
    }

    pub fn unclip(&mut self) {
        self.clip = None;
    }

    /// Draw `img` scaled into `dst` (high-quality filtering when scaled).
    pub fn image(&mut self, img: &Image, dst: &Rect) {
        self.image_alpha(img, dst, 1.0);
    }

    /// `image` with an overall opacity (0..1).
    pub fn image_alpha(&mut self, img: &Image, dst: &Rect, opacity: f32) {
        if dst.is_empty() {
            return;
        }
        let (sx, sy) = (dst.width() as f32 / img.width() as f32, dst.height() as f32 / img.height() as f32);
        let quality = if (sx - 1.0).abs() < 1e-6 && (sy - 1.0).abs() < 1e-6 { FilterQuality::Nearest } else { FilterQuality::Bicubic };
        let paint = PixmapPaint { opacity: opacity.clamp(0.0, 1.0), quality, ..Default::default() };
        let tf = self.tf().pre_translate(dst.left as f32, dst.top as f32).pre_scale(sx, sy);
        self.pm.draw_pixmap(0, 0, img.px.as_ref(), &paint, tf, self.clip.as_ref());
    }

    /// The bottom `frac` (0..1) of `img`, mirrored vertically, into `dst`
    /// (reflections under album art).
    pub fn image_flipped(&mut self, img: &Image, dst: &Rect, frac: f32, opacity: f32) {
        if dst.is_empty() {
            return;
        }
        let rows = (img.height() as f32 * frac.clamp(0.0, 1.0)).ceil().max(1.0);
        let (sx, sy) = (dst.width() as f32 / img.width() as f32, dst.height() as f32 / rows);
        let paint = PixmapPaint { opacity: opacity.clamp(0.0, 1.0), quality: FilterQuality::Bicubic, ..Default::default() };
        // Flip around the image's bottom edge, then scale into dst.
        let tf = self.tf().pre_translate(dst.left as f32, dst.top as f32).pre_scale(sx, sy).pre_translate(0.0, img.height() as f32).pre_scale(1.0, -1.0);
        let clip_before = self.clip.take();
        let mut m = Mask::new(self.pm.width(), self.pm.height());
        if let (Some(m), Some(r)) = (m.as_mut(), tiny_skia::Rect::from_xywh(dst.left as f32, dst.top as f32, dst.width() as f32, dst.height() as f32)) {
            m.fill_path(&PathBuilder::from_rect(r), FillRule::Winding, false, self.tf());
            if let Some(c) = &clip_before {
                for (a, b) in m.data_mut().iter_mut().zip(c.data()) {
                    *a = ((*a as u16 * *b as u16) / 255) as u8;
                }
            }
        }
        self.pm.draw_pixmap(0, 0, img.px.as_ref(), &paint, tf, m.as_ref());
        self.clip = clip_before;
    }

    /// Draw with `f` as one group at `opacity` (0..1): fading text, shapes
    /// and images together, without the overlaps showing.
    pub fn faded(&mut self, opacity: f32, f: impl FnOnce(&mut Canvas)) {
        let o = opacity.clamp(0.0, 1.0);
        if o <= 0.0 {
            return;
        }
        if o >= 1.0 {
            f(self);
            return;
        }
        let Some(mut layer) = Pixmap::new(self.pm.width(), self.pm.height()) else { return };
        {
            let mut c = Canvas { pm: layer.as_mut(), origin: self.origin, shift: self.shift, clip: None, flat: self.flat, size: self.size };
            f(&mut c);
        }
        let paint = PixmapPaint { opacity: o, quality: FilterQuality::Nearest, ..Default::default() };
        self.pm.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), self.clip.as_ref());
    }

    /// Pixel offset of panel coordinate (0, 0) in the backing pixmap.
    pub(crate) fn device_origin(&self) -> (f32, f32) {
        (self.origin.0 + self.shift.0, self.origin.1 + self.shift.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{ka, wa};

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

    fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let c = p.pixel(x, y).unwrap();
        [c.red(), c.green(), c.blue(), c.alpha()]
    }

    #[test]
    fn shapes_land_where_gdi_plus_put_them() {
        let mut p = Pixmap::new(40, 40).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (40, 40), false);
            c.fill(&Rect::xywh(0, 0, 40, 40), crate::color::rgb(0, 0, 0));
            c.rect(2.0, 2.0, 10.0, 10.0, Fill::Solid(crate::color::rgb(255, 0, 0)));
            c.ellipse(20.0, 20.0, 16.0, 16.0, Fill::A(0xFF00_FF00), None);
        }
        // Hard-edged rect: exact pixels.
        assert_eq!(px(&p, 2, 2), [255, 0, 0, 255]);
        assert_eq!(px(&p, 11, 11), [255, 0, 0, 255]);
        assert_eq!(px(&p, 12, 12), [0, 0, 0, 255]);
        // Ellipse centre is solid, corner of its box is not touched.
        assert_eq!(px(&p, 28, 28), [0, 255, 0, 255]);
        assert_eq!(px(&p, 20, 20), [0, 0, 0, 255]);
    }

    #[test]
    fn vertical_gradient_and_flat() {
        let mut p = Pixmap::new(4, 100).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (4, 100), false);
            c.rect(0.0, 0.0, 4.0, 100.0, Fill::Vertical(crate::color::rgb(0, 0, 0), crate::color::rgb(255, 255, 255)));
        }
        let top = px(&p, 0, 0)[0];
        let mid = px(&p, 0, 50)[0];
        let bot = px(&p, 0, 99)[0];
        assert!(top < 10 && bot > 245 && (115..140).contains(&mid), "{top} {mid} {bot}");
        // Flat: one colour.
        let mut p = Pixmap::new(4, 100).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (4, 100), true);
            c.rect(0.0, 0.0, 4.0, 100.0, Fill::Vertical(crate::color::rgb(0, 0, 0), crate::color::rgb(254, 254, 254)));
        }
        assert_eq!(px(&p, 0, 0), px(&p, 0, 99));
    }

    #[test]
    fn sub_rect_painting_matches_full_painting() {
        // Painting only part of a panel (origin offset) gives the same pixels.
        let draw = |c: &mut Canvas| {
            c.fill(&c.bounds(), crate::color::rgb(10, 20, 30));
            c.rrect(3.0, 4.0, 30.0, 20.0, 6.0, Fill::Vertical(crate::color::rgb(200, 0, 0), crate::color::rgb(0, 0, 200)), Some(crate::color::rgb(255, 255, 255)));
        };
        let mut full = Pixmap::new(40, 30).unwrap();
        draw(&mut Canvas::new(full.as_mut(), (0, 0), (40, 30), false));
        let mut part = Pixmap::new(20, 10).unwrap();
        draw(&mut Canvas::new(part.as_mut(), (10, 12), (40, 30), false));
        for y in 0..10 {
            for x in 0..20 {
                assert_eq!(px(&part, x, y), px(&full, x + 10, y + 12), "({x},{y})");
            }
        }
    }

    #[test]
    fn clip_limits_drawing() {
        let mut p = Pixmap::new(20, 20).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (20, 20), false);
            c.clip_rect(&Rect::xywh(0, 0, 10, 20));
            c.fill(&Rect::xywh(0, 0, 20, 20), crate::color::rgb(255, 255, 255));
            c.unclip();
        }
        assert_eq!(px(&p, 5, 5)[3], 255);
        assert_eq!(px(&p, 15, 5)[3], 0);
    }

    #[test]
    fn fit_keeps_aspect() {
        assert_eq!(fit(200, 100, 0, 0, 100, 100), (0, 25, 100, 50));
        assert_eq!(fit(0, 100, 5, 5, 10, 10), (5, 5, 0, 0));
    }
}
