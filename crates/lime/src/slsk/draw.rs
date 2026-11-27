//! Drawing helpers for the Soulseek screen (midnight look: glossy pills,
//! toggle chips, checkboxes, a status light, score badges, progress bars).

use crate::gfx::{self, Fill, G};
use crate::skin::{self, Font};
use crate::win::{self, px};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

pub fn black() -> COLORREF {
    win::rgb(0, 0, 0)
}

/// Ink on lime fills.
pub fn on_accent() -> COLORREF {
    win::rgb(0x0A, 0x12, 0x04)
}

/// Teal secondary accent of the midnight look (derived from the skin).
pub fn teal() -> COLORREF {
    let sk = skin::cur();
    skin::mix(win::rgb(0x2E, 0xC4, 0xB6), sk.accent, 0.15)
}

pub unsafe fn measure(dc: HDC, s: &str, font: Font) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut m = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    SelectObject(dc, skin::font(font) as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    m.right
}

/// `parts` joined with `sep`, keeping only as many (from the front) as fit
/// in `w` pixels, so a line drops whole facts instead of cutting one; the
/// first part is always kept.
pub unsafe fn fit_join(dc: HDC, parts: &[String], sep: &str, w: i32, font: Font) -> String {
    let mut s = parts.first().cloned().unwrap_or_default();
    for p in parts.iter().skip(1) {
        let t = format!("{s}{sep}{p}");
        if measure(dc, &t, font) > w {
            break;
        }
        s = t;
    }
    s
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    Primary,
    Normal,
    Disabled,
    /// Toggle chip: lit when on.
    Toggle(bool),
}

/// Width a pill with `label` takes.
pub unsafe fn pill_w(dc: HDC, label: &str) -> i32 {
    measure(dc, label, Font::Normal) + px(22.0)
}

/// Glossy pill button / chip at (x, y); returns its rect.
pub unsafe fn pill(dc: HDC, g: &G, x: i32, y: i32, label: &str, kind: Pill, hot: bool) -> RECT {
    let sk = skin::cur();
    let bw = pill_w(dc, label);
    let bh = px(22.0);
    let (top, bot, ink) = match kind {
        Pill::Disabled => (skin::mix(sk.list_bg, sk.row_text, 0.08), skin::mix(sk.list_bg, sk.row_text, 0.04), sk.dim),
        Pill::Primary | Pill::Toggle(true) => (if hot { sk.accent_hi } else { sk.accent }, sk.accent_lo, on_accent()),
        Pill::Normal | Pill::Toggle(false) => {
            let base = skin::mix(sk.list_bg, sk.row_text, if hot { 0.22 } else { 0.14 });
            (base, skin::mix(sk.list_bg, sk.row_text, 0.06), sk.row_text)
        }
    };
    g.rrect(x as f32, y as f32, bw as f32, bh as f32, px(11.0) as f32, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, black(), 0.5)));
    g.rrect(x as f32 + 1.0, y as f32 + 1.0, bw as f32 - 2.0, (bh / 2) as f32, px(10.0) as f32, Fill::VA(gfx::wa(if kind == Pill::Disabled { 14 } else { 46 }), gfx::wa(6)), None);
    let mut r = RECT { left: x, top: y, right: x + bw, bottom: y + bh };
    win::text(dc, label, &mut r, ink, skin::font(Font::Normal), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    RECT { left: x, top: y, right: x + bw, bottom: y + bh }
}

/// Square checkbox with a lime tick, label to the right; returns the rect
/// covering both.
pub unsafe fn checkbox(dc: HDC, g: &G, x: i32, y: i32, on: bool, hot: bool, label: &str, font: Font) -> RECT {
    let sk = skin::cur();
    let d = px(16.0);
    let edge = if hot { sk.accent } else { skin::mix(sk.list_bg, sk.row_text, 0.35) };
    g.rrect(x as f32, y as f32, d as f32, d as f32, px(3.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.55), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(edge));
    if on {
        let k = px(1.0) as f32;
        let (bx, by) = (x as f32, y as f32);
        g.line(bx + 3.5 * k, by + 8.5 * k, bx + 6.8 * k, by + 12.0 * k, 2.4 * k, sk.accent_hi);
        g.line(bx + 6.8 * k, by + 12.0 * k, bx + 13.0 * k, by + 4.0 * k, 2.4 * k, sk.accent_hi);
    }
    let tw = measure(dc, label, font);
    let mut r = RECT { left: x + d + px(8.0), top: y - px(2.0), right: x + d + px(8.0) + tw + px(4.0), bottom: y + d + px(2.0) };
    win::text(dc, label, &mut r, sk.row_text, skin::font(font), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    RECT { left: x, top: y - px(2.0), right: r.right, bottom: y + d + px(2.0) }
}

/// Status light (glowing dot).
pub unsafe fn light(g: &G, cx: f32, cy: f32, c: COLORREF) {
    let k = px(1.0) as f32;
    let ca = gfx::argb(c);
    g.ellipse_a(cx - 9.0 * k, cy - 9.0 * k, 18.0 * k, 18.0 * k, Fill::Glow((ca & 0x00FF_FFFF) | 0x5500_0000, ca & 0x00FF_FFFF, 0.2), None);
    g.ellipse(cx - 4.5 * k, cy - 4.5 * k, 9.0 * k, 9.0 * k, Fill::Vertical(skin::mix(c, win::rgb(255, 255, 255), 0.45), c), Some(skin::mix(c, black(), 0.5)));
}

/// Score badge: a rounded box with the number, lime → teal → grey by tier.
pub unsafe fn badge(dc: HDC, g: &G, x: i32, y: i32, w: i32, h: i32, pct: u8) {
    let sk = skin::cur();
    let (top, bot, ink) = if pct >= 75 {
        (sk.accent_hi, sk.accent_lo, on_accent())
    } else if pct >= 50 {
        (skin::mix(teal(), win::rgb(255, 255, 255), 0.2), skin::mix(teal(), black(), 0.35), on_accent())
    } else {
        (skin::mix(sk.list_bg, sk.row_text, 0.3), skin::mix(sk.list_bg, sk.row_text, 0.14), sk.row_text)
    };
    g.rrect(x as f32, y as f32, w as f32, h as f32, px(5.0) as f32, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, black(), 0.5)));
    g.rrect(x as f32 + 1.0, y as f32 + 1.0, w as f32 - 2.0, (h / 2) as f32, px(4.0) as f32, Fill::VA(gfx::wa(60), gfx::wa(8)), None);
    let mut r = RECT { left: x, top: y, right: x + w, bottom: y + h };
    win::text(dc, &pct.to_string(), &mut r, ink, skin::font(Font::Bold), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

/// Progress bar (lime fill, gloss).
pub unsafe fn bar(g: &G, x: i32, y: i32, w: i32, h: i32, frac: f32, fill: COLORREF, fill_lo: COLORREF) {
    let sk = skin::cur();
    g.rrect(x as f32, y as f32, w as f32, h as f32, h as f32 / 2.0, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.6), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, black(), 0.7)));
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.0 {
        return;
    }
    let fw = ((w - 2) as f32 * frac).max(h as f32 - 2.0);
    g.rrect(x as f32 + 1.0, y as f32 + 1.0, fw, (h - 2) as f32, (h - 2) as f32 / 2.0, Fill::Vertical(fill, fill_lo), None);
    // Gloss on the fill (none on flat skins).
    if !crate::skin::is_flat() {
        g.rrect(x as f32 + 2.0, y as f32 + 1.5, (fw - 2.0).max(1.0), (h / 2 - 1).max(1) as f32, (h / 2) as f32, Fill::A(gfx::wa(70)), None);
    }
}

/// Seconds since the first call (animation clock).
pub fn anim_t() -> f32 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32()
}

/// The Download button turned progress pill (same place, same height):
/// `morph` 0 → 1 fades the glossy button into the pill (first ~150 ms),
/// `pulse` 0 → 1 is the done check-mark ring. Colours as the sidebar
/// status dots (`crate::status`).
#[allow(clippy::too_many_arguments)]
pub unsafe fn dl_pill(dc: HDC, g: &G, x: i32, y: i32, w: i32, v: &super::model::DlView, hot: bool, morph: f32, pulse: Option<f32>) -> RECT {
    use super::model::DlKind;
    use crate::status::{argb, AMBER, RED};
    let sk = skin::cur();
    let h = px(22.0);
    let (xf, yf, wf, hf) = (x as f32, y as f32, w as f32, h as f32);
    let rad = hf / 2.0;
    let edge = if hot { skin::mix(sk.accent, black(), 0.2) } else { skin::mix(sk.list_bg, black(), 0.6) };
    // Track.
    g.rrect(xf, yf, wf, hf, rad, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.55), skin::mix(sk.list_bg, sk.row_text, 0.07)), Some(edge));
    let (hi, lo) = match v.kind {
        DlKind::Partial => (skin::mix(AMBER, win::rgb(255, 255, 255), 0.15), skin::mix(AMBER, black(), 0.3)),
        DlKind::Failed => (skin::mix(RED, win::rgb(255, 255, 255), 0.1), skin::mix(RED, black(), 0.35)),
        _ => (sk.accent, sk.accent_lo),
    };
    let t = anim_t();
    let sheen = |alpha: f32| {
        // A soft light band sliding left → right every 1.4 s.
        let p = (t / 1.4).fract() * 1.6 - 0.3;
        let bw = wf * 0.35;
        let bx = xf + p * wf - bw / 2.0;
        g.clip_rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0);
        g.rect(bx, yf, bw * 0.5, hf, Fill::A(argb(win::rgb(255, 255, 255), alpha * 0.5)));
        g.rect(bx + bw * 0.5, yf, bw * 0.5, hf, Fill::A(argb(win::rgb(255, 255, 255), alpha)));
        g.unclip();
    };
    let ink = match v.kind {
        DlKind::Waiting => sk.row_text,
        DlKind::Transfer if v.frac < 0.55 => sk.row_text,
        _ => on_accent(),
    };
    match v.kind {
        DlKind::Waiting => {
            // Diagonal stripes, slowly moving, plus the sheen.
            g.clip_rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0);
            let step = 10.0 * px(1.0) as f32;
            let off = (t * 14.0 * px(1.0) as f32) % step;
            let mut sx = xf - hf - step + off;
            while sx < xf + wf {
                g.poly_a(&[(sx, yf + hf), (sx + step * 0.5, yf + hf), (sx + step * 0.5 + hf, yf), (sx + hf, yf)], argb(hi, 0.22));
                sx += step;
            }
            g.unclip();
            sheen(0.10);
        }
        DlKind::Transfer => {
            let fw = ((wf - 2.0) * v.frac.clamp(0.0, 1.0)).max(hf - 2.0);
            g.rrect(xf + 1.0, yf + 1.0, fw, hf - 2.0, rad - 1.0, Fill::Vertical(hi, lo), None);
            // Gloss on the fill (none on flat skins).
            if !crate::skin::is_flat() {
                g.rrect(xf + 2.0, yf + 1.5, (fw - 2.0).max(1.0), hf / 2.0 - 1.0, rad - 1.0, Fill::A(gfx::wa(60)), None);
            }
        }
        DlKind::Checking => {
            g.rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0, Fill::VA(argb(hi, 0.85), argb(lo, 0.85)), None);
            sheen(0.35);
        }
        DlKind::Done | DlKind::Partial | DlKind::Failed => {
            g.rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0, Fill::Vertical(hi, lo), None);
            // Gloss on the fill (none on flat skins).
            if !crate::skin::is_flat() {
                g.rrect(xf + 2.0, yf + 1.5, wf - 4.0, hf / 2.0 - 1.0, rad - 1.0, Fill::A(gfx::wa(55)), None);
            }
        }
    }
    if let Some(p) = pulse {
        let e = p * 7.0 * px(1.0) as f32;
        g.rrect_line(xf - e, yf - e, wf + 2.0 * e, hf + 2.0 * e, rad + e, argb(hi, (1.0 - p) * 0.9), 2.0 * px(1.0) as f32);
    }
    if morph < 1.0 {
        // The glossy Download button fading out.
        let a = 1.0 - morph;
        g.rrect_a(xf, yf, wf, hf, rad, Fill::VA(argb(sk.accent, a), argb(sk.accent_lo, a)), None);
    }
    let fmt = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
    if v.kind == DlKind::Transfer && morph >= 1.0 {
        // Dark ink over the filled part, light ink over the track, so the
        // text reads at every percentage.
        let split = x + 1 + ((wf - 2.0) * v.frac.clamp(0.0, 1.0)).max(hf - 2.0) as i32;
        for (l, r_, c) in [(x, split, on_accent()), (split, x + w, sk.row_text)] {
            if r_ <= l {
                continue;
            }
            let saved = SaveDC(dc);
            IntersectClipRect(dc, l, y, r_, y + h);
            let mut r = RECT { left: x + px(4.0), top: y, right: x + w - px(4.0), bottom: y + h };
            win::text(dc, &v.text, &mut r, c, skin::font(Font::Small), fmt);
            RestoreDC(dc, saved);
        }
    } else {
        let mut r = RECT { left: x + px(4.0), top: y, right: x + w - px(4.0), bottom: y + h };
        win::text(dc, &v.text, &mut r, ink, skin::font(Font::Small), fmt);
    }
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Height of word-wrapped `text` in `w` pixels.
pub unsafe fn text_h(dc: HDC, text: &str, w: i32, font: Font) -> i32 {
    let t: Vec<u16> = text.encode_utf16().collect();
    let mut m = RECT { left: 0, top: 0, right: w.max(1), bottom: 0 };
    SelectObject(dc, skin::font(font) as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    m.bottom
}

/// A small tooltip box with `text` (multi-line) under / above `at`.
pub unsafe fn tip(dc: HDC, g: &G, cr: &RECT, at: RECT, text: &str) {
    let sk = skin::cur();
    let font = skin::font(Font::Normal);
    let t: Vec<u16> = text.encode_utf16().collect();
    let maxw = px(360.0);
    let mut m = RECT { left: 0, top: 0, right: maxw, bottom: 0 };
    SelectObject(dc, font as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    let (w, h) = (m.right + px(16.0), m.bottom + px(10.0));
    let x = (at.right - w).clamp(cr.left + px(4.0), (cr.right - w - px(4.0)).max(cr.left));
    let y = if at.bottom + px(4.0) + h < cr.bottom { at.bottom + px(4.0) } else { at.top - px(4.0) - h };
    g.rrect(x as f32, y as f32, w as f32, h as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.16), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, black(), 0.7)));
    let mut r = RECT { left: x + px(8.0), top: y + px(5.0), right: x + w - px(8.0), bottom: y + h };
    win::text(dc, text, &mut r, sk.row_text, font, DT_LEFT | DT_WORDBREAK);
}

/// Disclosure triangle.
pub unsafe fn disclosure(g: &G, cx: f32, cy: f32, open: bool, c: COLORREF) {
    let k = px(1.0) as f32;
    if open {
        g.poly(&[(cx - 4.0 * k, cy - 2.0 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx, cy + 3.0 * k)], c);
    } else {
        g.poly(&[(cx - 2.0 * k, cy - 4.0 * k), (cx - 2.0 * k, cy + 4.0 * k), (cx + 3.0 * k, cy)], c);
    }
}

/// Small picture glyph (a framed landscape with a sun) in a `d`-sized box
/// at (x, y).
pub unsafe fn picture_icon(g: &G, x: f32, y: f32, d: f32, c: COLORREF) {
    let k = d / 14.0;
    let (w, h) = (14.0 * k, 11.0 * k);
    let top = y + (d - h) / 2.0;
    g.rrect(x, top, w, h, 2.0 * k, Fill::Solid(skin::mix(c, black(), 0.55)), Some(c));
    g.poly(&[(x + 2.0 * k, top + h - 2.0 * k), (x + 6.0 * k, top + 4.5 * k), (x + 9.0 * k, top + h - 2.0 * k)], c);
    g.poly(&[(x + 7.0 * k, top + h - 2.0 * k), (x + 9.5 * k, top + 6.0 * k), (x + 12.0 * k, top + h - 2.0 * k)], skin::mix(c, black(), 0.25));
    g.ellipse(x + 9.0 * k, top + 2.0 * k, 2.6 * k, 2.6 * k, Fill::Solid(c), None);
}

/// Small rounded tag ("Cover") at (x, y), vertically centred on a line of
/// height `lh`; returns its width.
pub unsafe fn tag(dc: HDC, g: &G, x: i32, y: i32, lh: i32, label: &str, c: COLORREF) -> i32 {
    let sk = skin::cur();
    let tw = measure(dc, label, Font::Normal) + px(10.0);
    let th = px(15.0);
    let ty = y + (lh - th) / 2;
    g.rrect(x as f32, ty as f32, tw as f32, th as f32, px(4.0) as f32, Fill::Solid(skin::mix(sk.list_bg, c, 0.22)), Some(skin::mix(sk.list_bg, c, 0.6)));
    let mut r = RECT { left: x, top: ty, right: x + tw, bottom: ty + th };
    win::text(dc, label, &mut r, c, skin::font(Font::Normal), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    tw
}

/// Padlock glyph (sidebar badge, agreement page).
pub unsafe fn padlock(g: &G, cx: f32, cy: f32, scale: f32, c: COLORREF) {
    let k = px(1.0) as f32 * scale;
    g.ring(cx - 3.2 * k, cy - 6.5 * k, 6.4 * k, 7.0 * k, 1.5 * k, c);
    g.rrect(cx - 4.8 * k, cy - 2.5 * k, 9.6 * k, 7.5 * k, 1.2 * k, Fill::Solid(c), None);
}

/// Sidebar icon for the Soulseek entry: two linked nodes (network); with
/// a padlock badge while the agreement has not been accepted.
pub unsafe fn side_icon(g: &G, cx: f32, cy: f32, c: COLORREF, locked: bool) {
    let k = px(1.0) as f32;
    let solid = Fill::Solid(c);
    g.line(cx - 4.0 * k, cy + 3.0 * k, cx + 3.5 * k, cy - 4.0 * k, 1.6 * k, c);
    g.line(cx - 4.0 * k, cy + 3.0 * k, cx + 4.5 * k, cy + 4.0 * k, 1.6 * k, c);
    g.ellipse(cx - 7.0 * k, cy, 6.0 * k, 6.0 * k, solid, None);
    g.ellipse(cx + 1.0 * k, cy - 7.0 * k, 5.5 * k, 5.5 * k, solid, None);
    g.ellipse(cx + 2.5 * k, cy + 1.5 * k, 5.0 * k, 5.0 * k, solid, None);
    if locked {
        let sk = skin::cur();
        let (bx, by) = (cx + 4.5 * k, cy + 3.5 * k);
        g.ellipse(bx - 5.5 * k, by - 5.5 * k, 11.0 * k, 11.0 * k, Fill::Solid(sk.sidebar_bg), None);
        padlock(g, bx, by + 1.0 * k, 0.75, sk.accent);
    }
}
