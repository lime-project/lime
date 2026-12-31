//! Text: fonts, layout (cosmic-text: shaping, fallback for any script,
//! emoji) and drawing onto a [`Canvas`].
//!
//! Fonts are declared once ([`add_font`]) in points, like GDI fonts, and
//! scale with the DPI ([`set_dpi`]): 8 pt at 96 dpi is an 11 px em, as on
//! Windows. [`Canvas::text`] takes the same flags as Win32 `DrawText`
//! ([`dt`]) so paint code ports over unchanged.
//!
//! Layouts are cached by (text, font, width, flags); a list repaint mostly
//! hits the cache and only rasterises glyphs (also cached).

use crate::canvas::Canvas;
use crate::color::{argb, ColorRef};
use crate::geom::Rect;
use cosmic_text::{Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Hinting, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// `DrawText` flags (same values as Win32's `DT_*`).
pub mod dt {
    pub const TOP: u32 = 0x0;
    pub const LEFT: u32 = 0x0;
    pub const CENTER: u32 = 0x1;
    pub const RIGHT: u32 = 0x2;
    pub const VCENTER: u32 = 0x4;
    pub const BOTTOM: u32 = 0x8;
    pub const WORDBREAK: u32 = 0x10;
    pub const SINGLELINE: u32 = 0x20;
    pub const NOCLIP: u32 = 0x100;
    pub const CALCRECT: u32 = 0x400;
    pub const NOPREFIX: u32 = 0x800;
    pub const PATH_ELLIPSIS: u32 = 0x4000;
    pub const END_ELLIPSIS: u32 = 0x8000;
    pub const WORD_ELLIPSIS: u32 = 0x40000;
}

/// A font declared with [`add_font`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontId(pub u16);

/// A font: family (falls back when missing), size in points, weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontDesc {
    pub family: &'static str,
    pub pt: f32,
    pub bold: bool,
}

/// Families tried, in order, when a declared family is not installed.
/// Linux has no Tahoma; Lime bundles a Tahoma-metric font there
/// ([`add_font_data`]), these are the last resort.
const FALLBACKS: &[&str] = &["Tahoma", "Verdana", "DejaVu Sans", "Liberation Sans", "Arial", "Helvetica"];

struct Font {
    desc: FontDesc,
    /// The installed family actually used.
    family: Option<String>,
}

#[derive(Hash, PartialEq, Eq)]
struct Key {
    text: String,
    font: FontId,
    /// Layout width (wrapping / ellipsis), 0 = unbounded.
    width: i32,
    flags: u32,
}

struct Layout {
    buffer: Buffer,
    /// Widest line, in pixels.
    w: f32,
    /// Total height, in pixels.
    h: f32,
}

struct Engine {
    fs: FontSystem,
    swash: SwashCache,
    fonts: Vec<Font>,
    dpi: f32,
    layouts: HashMap<Key, Rc<Layout>>,
}

/// Cached layouts kept before the cache is cleared.
const MAX_LAYOUTS: usize = 4096;

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> R {
    ENGINE.with(|e| {
        let mut e = e.borrow_mut();
        let e = e.get_or_insert_with(|| Engine { fs: FontSystem::new(), swash: SwashCache::new(), fonts: Vec::new(), dpi: 96.0, layouts: HashMap::new() });
        f(e)
    })
}

impl Engine {
    fn resolve(&self, family: &str) -> Option<String> {
        let db = self.fs.db();
        let has = |name: &str| db.faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)));
        std::iter::once(family).chain(FALLBACKS.iter().copied()).find(|n| has(n)).map(str::to_string)
    }

    fn px(&self, id: FontId) -> f32 {
        let pt = self.fonts.get(id.0 as usize).map_or(8.0, |f| f.desc.pt);
        // GDI rounds the em to whole pixels.
        (pt * self.dpi / 72.0).round().max(1.0)
    }

    fn line_height(&self, id: FontId) -> f32 {
        // Tahoma: ascent + descent = 1.207 em, rounded like GDI's tmHeight (13 px at 11 px).
        (self.px(id) * 1.207).round()
    }

    fn layout(&mut self, text: &str, font: FontId, width: i32, flags: u32) -> Rc<Layout> {
        let key = Key { text: text.to_string(), font, width, flags: flags & (dt::WORDBREAK | dt::SINGLELINE | dt::END_ELLIPSIS | dt::PATH_ELLIPSIS | dt::WORD_ELLIPSIS | dt::NOPREFIX) };
        if let Some(l) = self.layouts.get(&key) {
            return l.clone();
        }
        if self.layouts.len() >= MAX_LAYOUTS {
            self.layouts.clear();
        }
        let size = self.px(font);
        let lh = self.line_height(font);
        let shown = if flags & dt::NOPREFIX != 0 { text.to_string() } else { strip_prefix(text) };
        let (family, bold) = match self.fonts.get(font.0 as usize) {
            Some(f) => (f.family.clone(), f.desc.bold),
            None => (None, false),
        };
        let mut attrs = Attrs::new();
        attrs = match &family {
            Some(n) => attrs.family(Family::Name(n)),
            None => attrs.family(Family::SansSerif),
        };
        if bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        let mut buffer = Buffer::new(&mut self.fs, Metrics::new(size, lh));
        let wrap = flags & dt::WORDBREAK != 0 && flags & dt::SINGLELINE == 0;
        let ellipsis = flags & (dt::END_ELLIPSIS | dt::PATH_ELLIPSIS | dt::WORD_ELLIPSIS) != 0;
        {
            let mut b = buffer.borrow_with(&mut self.fs);
            b.set_hinting(Hinting::Enabled);
            b.set_wrap(if wrap { Wrap::WordOrGlyph } else { Wrap::None });
            if ellipsis && width > 0 {
                b.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
            }
            b.set_size(if (wrap || ellipsis) && width > 0 { Some(width as f32) } else { None }, None);
            // Single-line text shows one line: line breaks become spaces.
            let t = if flags & dt::SINGLELINE != 0 { shown.replace(['\r', '\n'], " ") } else { shown };
            b.set_text(&t, &attrs, Shaping::Advanced, None);
            b.shape_until_scroll(true);
        }
        let mut w = 0f32;
        let mut lines = 0;
        for run in buffer.layout_runs() {
            w = w.max(run.line_w);
            lines += 1;
        }
        let l = Rc::new(Layout { buffer, w, h: lines.max(1) as f32 * lh });
        self.layouts.insert(key, l.clone());
        l
    }
}

/// `&File` → `File`; `&&` → `&` (menu mnemonics; the underline is not drawn).
fn strip_prefix(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '&' {
            if it.peek() == Some(&'&') {
                out.push('&');
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Declare a font; returns its id. Cheap: nothing is loaded until drawn.
pub fn add_font(desc: FontDesc) -> FontId {
    with(|e| {
        let family = e.resolve(desc.family);
        e.fonts.push(Font { desc, family });
        FontId((e.fonts.len() - 1) as u16)
    })
}

/// Add a font file (TrueType / OpenType bytes), e.g. one bundled with Lime.
/// Fonts declared afterwards can use its family.
pub fn add_font_data(data: Vec<u8>) {
    with(|e| {
        e.fs.db_mut().load_font_data(data);
        // Earlier declarations may now find their family.
        for i in 0..e.fonts.len() {
            let f = e.resolve(e.fonts[i].desc.family);
            e.fonts[i].family = f;
        }
        e.layouts.clear();
    })
}

/// The family a font actually uses (after fallback).
pub fn resolved_family(id: FontId) -> Option<String> {
    with(|e| e.fonts.get(id.0 as usize).and_then(|f| f.family.clone()))
}

/// Set the dots per inch (96 × the window's scale factor). Clears layouts.
pub fn set_dpi(dpi: f32) {
    with(|e| {
        if (e.dpi - dpi).abs() > f32::EPSILON {
            e.dpi = dpi;
            e.layouts.clear();
        }
    })
}

/// Em size of a font, in pixels at the current DPI.
pub fn font_px(id: FontId) -> f32 {
    with(|e| e.px(id))
}

/// Line height of a font, in pixels.
pub fn line_height(id: FontId) -> i32 {
    with(|e| e.line_height(id) as i32)
}

/// Size of one line of text (Win32 `GetTextExtentPoint32`).
pub fn measure(s: &str, font: FontId) -> (i32, i32) {
    with(|e| {
        let l = e.layout(s, font, 0, dt::SINGLELINE | dt::NOPREFIX);
        (l.w.ceil() as i32, l.h as i32)
    })
}

/// Size of `s` word-wrapped to `width` pixels (`DT_CALCRECT |
/// DT_WORDBREAK`).
pub fn measure_wrapped(s: &str, font: FontId, width: i32) -> (i32, i32) {
    with(|e| {
        let l = e.layout(s, font, width.max(1), dt::WORDBREAK | dt::NOPREFIX);
        (l.w.ceil() as i32, l.h as i32)
    })
}

impl Canvas<'_> {
    /// Draw text in `r` with `DrawText` flags ([`dt`]); with
    /// [`dt::CALCRECT`], only measure: `r` gets the text's size (right and
    /// bottom move) and nothing is drawn. Returns the text height.
    pub fn text(&mut self, s: &str, r: &mut Rect, color: ColorRef, font: FontId, flags: u32) -> i32 {
        self.text_a(s, r, argb(color), font, flags)
    }

    /// `text`, laid out in `r` but only drawn inside `clip` (two inks on
    /// one line, as `IntersectClipRect` + `DrawText`).
    pub fn text_clip(&mut self, s: &str, r: &Rect, clip: &Rect, color: ColorRef, font: FontId, flags: u32) {
        let Some(cl) = clip.intersect(r) else { return };
        if s.is_empty() || flags & dt::CALCRECT != 0 {
            return;
        }
        let ellipsis = flags & (dt::END_ELLIPSIS | dt::PATH_ELLIPSIS | dt::WORD_ELLIPSIS) != 0;
        let wraps = flags & dt::WORDBREAK != 0 && flags & dt::SINGLELINE == 0;
        let width = if wraps || ellipsis { r.width().max(1) } else { 0 };
        with(|e| {
            let l = e.layout(s, font, width, flags);
            let y0 = if flags & dt::SINGLELINE != 0 && flags & dt::VCENTER != 0 {
                r.top as f32 + ((r.height() as f32 - l.h) / 2.0).floor()
            } else if flags & dt::SINGLELINE != 0 && flags & dt::BOTTOM != 0 {
                r.bottom as f32 - l.h
            } else {
                r.top as f32
            };
            draw_layout(e, self, &l, r, y0, flags, argb(color), Some(cl));
        });
    }

    /// `text` with an ARGB colour (alpha blends).
    pub fn text_a(&mut self, s: &str, r: &mut Rect, color: u32, font: FontId, flags: u32) -> i32 {
        let wraps = flags & dt::WORDBREAK != 0 && flags & dt::SINGLELINE == 0;
        let ellipsis = flags & (dt::END_ELLIPSIS | dt::PATH_ELLIPSIS | dt::WORD_ELLIPSIS) != 0;
        let width = if wraps || ellipsis { r.width().max(1) } else { 0 };
        if flags & dt::CALCRECT != 0 {
            let (w, h) = with(|e| {
                let l = e.layout(s, font, if wraps { r.width().max(1) } else { 0 }, flags & !dt::END_ELLIPSIS);
                (l.w.ceil() as i32, l.h as i32)
            });
            r.right = r.left + w;
            r.bottom = r.top + h;
            return h;
        }
        if s.is_empty() || r.is_empty() {
            return 0;
        }
        with(|e| {
            let l = e.layout(s, font, width, flags);
            // Vertical placement (single line: VCENTER / BOTTOM).
            let y0 = if flags & dt::SINGLELINE != 0 && flags & dt::VCENTER != 0 {
                r.top as f32 + ((r.height() as f32 - l.h) / 2.0).floor()
            } else if flags & dt::SINGLELINE != 0 && flags & dt::BOTTOM != 0 {
                r.bottom as f32 - l.h
            } else {
                r.top as f32
            };
            let clip = if flags & dt::NOCLIP != 0 { None } else { Some(*r) };
            draw_layout(e, self, &l, r, y0, flags, color, clip);
            l.h as i32
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_layout(e: &mut Engine, c: &mut Canvas, l: &Layout, r: &Rect, y0: f32, flags: u32, color: u32, clip: Option<Rect>) {
    let (ox, oy) = c.device_origin();
    let (pw, ph) = (c.pm.width() as i32, c.pm.height() as i32);
    // Clip in device pixels: the rect (unless NOCLIP) and the pixmap.
    let mut cl = Rect::new(0, 0, pw, ph);
    if let Some(r) = clip {
        let d = Rect::new((r.left as f32 + ox).floor() as i32, (r.top as f32 + oy).floor() as i32, (r.right as f32 + ox).ceil() as i32, (r.bottom as f32 + oy).ceil() as i32);
        match cl.intersect(&d) {
            Some(x) => cl = x,
            None => return,
        }
    }
    let (sa, sr, sg, sb) = ((color >> 24) & 0xFF, (color >> 16) & 0xFF, (color >> 8) & 0xFF, color & 0xFF);
    if sa == 0 {
        return;
    }
    let mask = c.clip.as_ref().map(|m| (m.data().to_vec(), m.width() as i32));
    let data = c.pm.data_mut();
    for run in l.buffer.layout_runs() {
        // Horizontal alignment per line.
        let free = r.width() as f32 - run.line_w;
        let x = r.left as f32
            + if flags & dt::CENTER != 0 {
                (free / 2.0).floor()
            } else if flags & dt::RIGHT != 0 {
                free
            } else {
                0.0
            };
        for g in run.glyphs {
            let pg = g.physical((x + ox, y0 + oy + run.line_y), 1.0);
            let Some(img) = e.swash.get_image(&mut e.fs, pg.cache_key) else { continue };
            let gx = pg.x + img.placement.left;
            let gy = pg.y - img.placement.top;
            let (gw, gh) = (img.placement.width as i32, img.placement.height as i32);
            for yy in 0..gh {
                let dy = gy + yy;
                if dy < cl.top || dy >= cl.bottom {
                    continue;
                }
                for xx in 0..gw {
                    let dx = gx + xx;
                    if dx < cl.left || dx >= cl.right {
                        continue;
                    }
                    let si = (yy * gw + xx) as usize;
                    let (mut cov, pr, pg_, pb) = match img.content {
                        SwashContent::Mask => {
                            let a = img.data[si] as u32;
                            (a * sa / 255, sr, sg, sb)
                        }
                        SwashContent::SubpixelMask => {
                            // Not requested; use the average as coverage.
                            let p = &img.data[si * 4..si * 4 + 4];
                            let a = (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3;
                            (a * sa / 255, sr, sg, sb)
                        }
                        SwashContent::Color => {
                            // Emoji: the glyph's own colours.
                            let p = &img.data[si * 4..si * 4 + 4];
                            (p[3] as u32 * sa / 255, p[0] as u32, p[1] as u32, p[2] as u32)
                        }
                    };
                    if let Some((m, mw)) = &mask {
                        cov = cov * m[(dy * mw + dx) as usize] as u32 / 255;
                    }
                    if cov == 0 {
                        continue;
                    }
                    let di = ((dy * pw + dx) * 4) as usize;
                    let d = &mut data[di..di + 4];
                    let inv = 255 - cov;
                    d[0] = ((pr * cov + d[0] as u32 * inv + 127) / 255) as u8;
                    d[1] = ((pg_ * cov + d[1] as u32 * inv + 127) / 255) as u8;
                    d[2] = ((pb * cov + d[2] as u32 * inv + 127) / 255) as u8;
                    d[3] = ((255 * cov + d[3] as u32 * inv + 127) / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::rgb;
    use tiny_skia::Pixmap;

    #[test]
    fn prefix_stripping() {
        assert_eq!(strip_prefix("&File"), "File");
        assert_eq!(strip_prefix("Rock && Roll"), "Rock & Roll");
        assert_eq!(strip_prefix("Save &As..."), "Save As...");
    }

    fn ink(p: &Pixmap, r: Rect) -> u32 {
        let mut n = 0;
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                if p.pixel(x as u32, y as u32).unwrap().alpha() > 0 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn text_draws_measures_aligns_and_clips() {
        set_dpi(96.0);
        let f = add_font(FontDesc { family: "Tahoma", pt: 8.0, bold: false });
        assert_eq!(font_px(f), 11.0);
        let (w, h) = measure("Lime", f);
        assert!(w > 10 && w < 40 && h == 13, "{w}x{h}");
        assert!(measure("Lime Lime", f).0 > w);

        let mut p = Pixmap::new(200, 40).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (200, 40), false);
            let mut r = Rect::xywh(0, 0, 200, 40);
            c.text("Lime", &mut r, rgb(255, 255, 255), f, dt::SINGLELINE | dt::VCENTER | dt::RIGHT);
        }
        // Right-aligned: ink on the right, none on the left.
        assert!(ink(&p, Rect::new(150, 0, 200, 40)) > 20);
        assert_eq!(ink(&p, Rect::new(0, 0, 150, 40)), 0);
        // Vertically centred: nothing in the top rows.
        assert_eq!(ink(&p, Rect::new(0, 0, 200, 10)), 0);

        // Clipped to its rect.
        let mut p = Pixmap::new(200, 40).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (200, 40), false);
            let mut r = Rect::xywh(0, 0, 12, 40);
            c.text("Lime is a music player", &mut r, rgb(255, 255, 255), f, dt::SINGLELINE);
        }
        assert_eq!(ink(&p, Rect::new(12, 0, 200, 40)), 0);

        // Ellipsis: a long title shrinks into its width.
        let mut p = Pixmap::new(200, 40).unwrap();
        {
            let mut c = Canvas::new(p.as_mut(), (0, 0), (200, 40), false);
            let mut r = Rect::xywh(0, 0, 60, 20);
            c.text("A very long album title that cannot fit", &mut r, rgb(255, 255, 255), f, dt::SINGLELINE | dt::END_ELLIPSIS);
        }
        assert!(ink(&p, Rect::new(0, 0, 60, 20)) > 20);

        // CALCRECT with word wrap: grows downwards.
        let mut r = Rect::xywh(0, 0, 60, 0);
        let mut p = Pixmap::new(1, 1).unwrap();
        let mut c = Canvas::new(p.as_mut(), (0, 0), (1, 1), false);
        c.text("one two three four five six", &mut r, 0, f, dt::WORDBREAK | dt::CALCRECT);
        assert!(r.height() >= 28 && r.width() <= 60, "{r:?}");
    }
}
