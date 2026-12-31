//! Drawing helpers for the Soulseek screen (midnight look: glossy pills,
//! toggle chips, checkboxes, a status light, score badges, progress bars).
//! Ported from the Win32 build's `slsk/draw.rs`.

use crate::skin::{self, Font, COLORREF, RECT};
use lime_ui::{dt, px, rgb, wa, Canvas, Fill};

pub fn black() -> COLORREF {
    rgb(0, 0, 0)
}

/// Ink on lime fills.
pub fn on_accent() -> COLORREF {
    rgb(0x0A, 0x12, 0x04)
}

/// Teal secondary accent of the midnight look (derived from the skin).
pub fn teal() -> COLORREF {
    let sk = skin::cur();
    skin::mix(rgb(0x2E, 0xC4, 0xB6), sk.accent, 0.15)
}

pub fn measure(s: &str, font: Font) -> i32 {
    if s.is_empty() {
        return 0;
    }
    lime_ui::measure(s, skin::font(font)).0
}

/// `parts` joined with `sep`, keeping only as many (from the front) as fit
/// in `w` pixels, so a line drops whole facts instead of cutting one; the
/// first part is always kept.
pub fn fit_join(parts: &[String], sep: &str, w: i32, font: Font) -> String {
    let mut s = parts.first().cloned().unwrap_or_default();
    for p in parts.iter().skip(1) {
        let t = format!("{s}{sep}{p}");
        if measure(&t, font) > w {
            break;
        }
        s = t;
    }
    s
}

/// One line of text, vertically centred, cut with an ellipsis.
#[allow(clippy::too_many_arguments)]
pub fn line(c: &mut Canvas, t: &str, l: i32, top: i32, r: i32, bottom: i32, color: COLORREF, font: Font, flags: u32) {
    let mut rr = RECT::new(l, top, r, bottom);
    c.text(t, &mut rr, color, skin::font(font), flags | dt::SINGLELINE | dt::VCENTER | dt::END_ELLIPSIS | dt::NOPREFIX);
}

/// Word-wrapped paragraph at (x, y), `wd` wide; returns its height.
#[allow(clippy::too_many_arguments)]
pub fn para(c: &mut Canvas, t: &str, x: i32, y: i32, wd: i32, color: COLORREF, font: Font) -> i32 {
    let h = text_h(t, wd, font);
    let mut r = RECT::new(x, y, x + wd, y + h);
    c.text(t, &mut r, color, skin::font(font), dt::LEFT | dt::WORDBREAK | dt::NOPREFIX);
    h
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
pub fn pill_w(label: &str) -> i32 {
    measure(label, Font::Normal) + px(22.0)
}

/// Glossy pill button / chip at (x, y); returns its rect.
pub fn pill(c: &mut Canvas, x: i32, y: i32, label: &str, kind: Pill, hot: bool) -> RECT {
    let sk = skin::cur();
    let bw = pill_w(label);
    let bh = px(22.0);
    let (top, bot, ink) = match kind {
        Pill::Disabled => (skin::mix(sk.list_bg, sk.row_text, 0.08), skin::mix(sk.list_bg, sk.row_text, 0.04), sk.dim),
        Pill::Primary | Pill::Toggle(true) => (if hot { sk.accent_hi } else { sk.accent }, sk.accent_lo, on_accent()),
        Pill::Normal | Pill::Toggle(false) => {
            let base = skin::mix(sk.list_bg, sk.row_text, if hot { 0.22 } else { 0.14 });
            (base, skin::mix(sk.list_bg, sk.row_text, 0.06), sk.row_text)
        }
    };
    c.rrect(x as f32, y as f32, bw as f32, bh as f32, px(11.0) as f32, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, black(), 0.5)));
    if !skin::is_flat() {
        c.rrect(x as f32 + 1.0, y as f32 + 1.0, bw as f32 - 2.0, (bh / 2) as f32, px(10.0) as f32, Fill::VA(wa(if kind == Pill::Disabled { 14 } else { 46 }), wa(6)), None);
    }
    let mut r = RECT::new(x, y, x + bw, y + bh);
    c.text(label, &mut r, ink, skin::font(Font::Normal), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
    RECT::new(x, y, x + bw, y + bh)
}

/// Square checkbox with a lime tick, label to the right; returns the rect
/// covering both.
#[allow(clippy::too_many_arguments)]
pub fn checkbox(c: &mut Canvas, x: i32, y: i32, on: bool, hot: bool, label: &str, font: Font) -> RECT {
    let sk = skin::cur();
    let d = px(16.0);
    let edge = if hot { sk.accent } else { skin::mix(sk.list_bg, sk.row_text, 0.35) };
    c.rrect(x as f32, y as f32, d as f32, d as f32, px(3.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.55), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(edge));
    if on {
        let k = px(1.0) as f32;
        let (bx, by) = (x as f32, y as f32);
        c.line(bx + 3.5 * k, by + 8.5 * k, bx + 6.8 * k, by + 12.0 * k, 2.4 * k, sk.accent_hi);
        c.line(bx + 6.8 * k, by + 12.0 * k, bx + 13.0 * k, by + 4.0 * k, 2.4 * k, sk.accent_hi);
    }
    let tw = measure(label, font);
    let mut r = RECT::new(x + d + px(8.0), y - px(2.0), x + d + px(8.0) + tw + px(4.0), y + d + px(2.0));
    c.text(label, &mut r, sk.row_text, skin::font(font), dt::LEFT | dt::VCENTER | dt::SINGLELINE);
    RECT::new(x, y - px(2.0), r.right, y + d + px(2.0))
}

/// Status light (glowing dot).
pub fn light(c: &mut Canvas, cx: f32, cy: f32, col: COLORREF) {
    let k = px(1.0) as f32;
    let ca = lime_ui::argb(col);
    c.ellipse_a(cx - 9.0 * k, cy - 9.0 * k, 18.0 * k, 18.0 * k, Fill::Glow((ca & 0x00FF_FFFF) | 0x5500_0000, ca & 0x00FF_FFFF, 0.2), None);
    c.ellipse(cx - 4.5 * k, cy - 4.5 * k, 9.0 * k, 9.0 * k, Fill::Vertical(skin::mix(col, rgb(255, 255, 255), 0.45), col), Some(skin::mix(col, black(), 0.5)));
}

/// Score badge: a rounded box with the number, lime → teal → grey by tier.
pub fn badge(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, pct: u8) {
    let sk = skin::cur();
    let (top, bot, ink) = if pct >= 75 {
        (sk.accent_hi, sk.accent_lo, on_accent())
    } else if pct >= 50 {
        (skin::mix(teal(), rgb(255, 255, 255), 0.2), skin::mix(teal(), black(), 0.35), on_accent())
    } else {
        (skin::mix(sk.list_bg, sk.row_text, 0.3), skin::mix(sk.list_bg, sk.row_text, 0.14), sk.row_text)
    };
    c.rrect(x as f32, y as f32, w as f32, h as f32, px(5.0) as f32, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, black(), 0.5)));
    if !skin::is_flat() {
        c.rrect(x as f32 + 1.0, y as f32 + 1.0, w as f32 - 2.0, (h / 2) as f32, px(4.0) as f32, Fill::VA(wa(60), wa(8)), None);
    }
    let mut r = RECT::new(x, y, x + w, y + h);
    c.text(&pct.to_string(), &mut r, ink, skin::font(Font::Bold), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
}

/// Progress bar (lime fill, gloss).
#[allow(clippy::too_many_arguments)]
pub fn bar(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, frac: f32, fill: COLORREF, fill_lo: COLORREF) {
    let sk = skin::cur();
    c.rrect(x as f32, y as f32, w as f32, h as f32, h as f32 / 2.0, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.6), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, black(), 0.7)));
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.0 {
        return;
    }
    let fw = ((w - 2) as f32 * frac).max(h as f32 - 2.0);
    c.rrect(x as f32 + 1.0, y as f32 + 1.0, fw, (h - 2) as f32, (h - 2) as f32 / 2.0, Fill::Vertical(fill, fill_lo), None);
    // Gloss on the fill (none on flat skins).
    if !skin::is_flat() {
        c.rrect(x as f32 + 2.0, y as f32 + 1.5, (fw - 2.0).max(1.0), (h / 2 - 1).max(1) as f32, (h / 2) as f32, Fill::A(wa(70)), None);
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
pub fn dl_pill(c: &mut Canvas, x: i32, y: i32, w: i32, v: &super::model::DlView, hot: bool, morph: f32, pulse: Option<f32>) -> RECT {
    use super::model::DlKind;
    use crate::status::{argb, AMBER, RED};
    let sk = skin::cur();
    let h = px(22.0);
    let (xf, yf, wf, hf) = (x as f32, y as f32, w as f32, h as f32);
    let rad = hf / 2.0;
    let edge = if hot { skin::mix(sk.accent, black(), 0.2) } else { skin::mix(sk.list_bg, black(), 0.6) };
    // Track.
    c.rrect(xf, yf, wf, hf, rad, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.55), skin::mix(sk.list_bg, sk.row_text, 0.07)), Some(edge));
    let (hi, lo) = match v.kind {
        DlKind::Partial => (skin::mix(AMBER, rgb(255, 255, 255), 0.15), skin::mix(AMBER, black(), 0.3)),
        DlKind::Failed => (skin::mix(RED, rgb(255, 255, 255), 0.1), skin::mix(RED, black(), 0.35)),
        _ => (sk.accent, sk.accent_lo),
    };
    let t = anim_t();
    let sheen = |c: &mut Canvas, alpha: f32| {
        // A soft light band sliding left → right every 1.4 s.
        let p = (t / 1.4).fract() * 1.6 - 0.3;
        let bw = wf * 0.35;
        let bx = xf + p * wf - bw / 2.0;
        c.clip_rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0);
        c.rect(bx, yf, bw * 0.5, hf, Fill::A(argb(rgb(255, 255, 255), alpha * 0.5)));
        c.rect(bx + bw * 0.5, yf, bw * 0.5, hf, Fill::A(argb(rgb(255, 255, 255), alpha)));
        c.unclip();
    };
    let ink = match v.kind {
        DlKind::Waiting => sk.row_text,
        DlKind::Transfer if v.frac < 0.55 => sk.row_text,
        _ => on_accent(),
    };
    match v.kind {
        DlKind::Waiting => {
            // Diagonal stripes, slowly moving, plus the sheen.
            c.clip_rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0);
            let step = 10.0 * px(1.0) as f32;
            let off = (t * 14.0 * px(1.0) as f32) % step;
            let mut sx = xf - hf - step + off;
            while sx < xf + wf {
                c.poly_a(&[(sx, yf + hf), (sx + step * 0.5, yf + hf), (sx + step * 0.5 + hf, yf), (sx + hf, yf)], argb(hi, 0.22));
                sx += step;
            }
            c.unclip();
            sheen(c, 0.10);
        }
        DlKind::Transfer => {
            let fw = ((wf - 2.0) * v.frac.clamp(0.0, 1.0)).max(hf - 2.0);
            c.rrect(xf + 1.0, yf + 1.0, fw, hf - 2.0, rad - 1.0, Fill::Vertical(hi, lo), None);
            if !skin::is_flat() {
                c.rrect(xf + 2.0, yf + 1.5, (fw - 2.0).max(1.0), hf / 2.0 - 1.0, rad - 1.0, Fill::A(wa(60)), None);
            }
        }
        DlKind::Checking => {
            c.rrect_a(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0, Fill::VA(argb(hi, 0.85), argb(lo, 0.85)), None);
            sheen(c, 0.35);
        }
        DlKind::Done | DlKind::Partial | DlKind::Failed => {
            c.rrect(xf + 1.0, yf + 1.0, wf - 2.0, hf - 2.0, rad - 1.0, Fill::Vertical(hi, lo), None);
            if !skin::is_flat() {
                c.rrect(xf + 2.0, yf + 1.5, wf - 4.0, hf / 2.0 - 1.0, rad - 1.0, Fill::A(wa(55)), None);
            }
        }
    }
    if let Some(p) = pulse {
        let e = p * 7.0 * px(1.0) as f32;
        c.rrect_line(xf - e, yf - e, wf + 2.0 * e, hf + 2.0 * e, rad + e, argb(hi, (1.0 - p) * 0.9), 2.0 * px(1.0) as f32);
    }
    if morph < 1.0 {
        // The glossy Download button fading out.
        let a = 1.0 - morph;
        c.rrect_a(xf, yf, wf, hf, rad, Fill::VA(argb(sk.accent, a), argb(sk.accent_lo, a)), None);
    }
    let fmt = dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS;
    let tr = RECT::new(x + px(4.0), y, x + w - px(4.0), y + h);
    if v.kind == DlKind::Transfer && morph >= 1.0 {
        // Dark ink over the filled part, light ink over the track, so the
        // text reads at every percentage.
        let split = x + 1 + ((wf - 2.0) * v.frac.clamp(0.0, 1.0)).max(hf - 2.0) as i32;
        for (l, r_, col) in [(x, split, on_accent()), (split, x + w, sk.row_text)] {
            if r_ > l {
                c.text_clip(&v.text, &tr, &RECT::new(l, y, r_, y + h), col, skin::font(Font::Small), fmt);
            }
        }
    } else {
        let mut r = tr;
        c.text(&v.text, &mut r, ink, skin::font(Font::Small), fmt);
    }
    RECT::new(x, y, x + w, y + h)
}

/// Height of word-wrapped `text` in `w` pixels.
pub fn text_h(text: &str, w: i32, font: Font) -> i32 {
    if text.is_empty() {
        return 0;
    }
    lime_ui::measure_wrapped(text, skin::font(font), w).1
}

/// A small tooltip box with `text` (multi-line) under / above `at`.
pub fn tip(c: &mut Canvas, cr: &RECT, at: RECT, text: &str) {
    let sk = skin::cur();
    let font = skin::font(Font::Normal);
    let maxw = px(360.0);
    let mut m = RECT::new(0, 0, maxw, 0);
    c.text(text, &mut m, 0, font, dt::CALCRECT | dt::WORDBREAK | dt::NOPREFIX);
    let (w, h) = (m.right + px(16.0), m.bottom + px(10.0));
    let x = (at.right - w).clamp(cr.left + px(4.0), (cr.right - w - px(4.0)).max(cr.left));
    let y = if at.bottom + px(4.0) + h < cr.bottom { at.bottom + px(4.0) } else { at.top - px(4.0) - h };
    c.rrect(x as f32, y as f32, w as f32, h as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.16), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, black(), 0.7)));
    let mut r = RECT::new(x + px(8.0), y + px(5.0), x + w - px(8.0), y + h);
    c.text(text, &mut r, sk.row_text, font, dt::LEFT | dt::WORDBREAK);
}

/// Disclosure triangle.
pub fn disclosure(c: &mut Canvas, cx: f32, cy: f32, open: bool, col: COLORREF) {
    let k = px(1.0) as f32;
    if open {
        c.poly(&[(cx - 4.0 * k, cy - 2.0 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx, cy + 3.0 * k)], col);
    } else {
        c.poly(&[(cx - 2.0 * k, cy - 4.0 * k), (cx - 2.0 * k, cy + 4.0 * k), (cx + 3.0 * k, cy)], col);
    }
}

/// Small picture glyph (a framed landscape with a sun) in a `d`-sized box
/// at (x, y).
pub fn picture_icon(c: &mut Canvas, x: f32, y: f32, d: f32, col: COLORREF) {
    let k = d / 14.0;
    let (w, h) = (14.0 * k, 11.0 * k);
    let top = y + (d - h) / 2.0;
    c.rrect(x, top, w, h, 2.0 * k, Fill::Solid(skin::mix(col, black(), 0.55)), Some(col));
    c.poly(&[(x + 2.0 * k, top + h - 2.0 * k), (x + 6.0 * k, top + 4.5 * k), (x + 9.0 * k, top + h - 2.0 * k)], col);
    c.poly(&[(x + 7.0 * k, top + h - 2.0 * k), (x + 9.5 * k, top + 6.0 * k), (x + 12.0 * k, top + h - 2.0 * k)], skin::mix(col, black(), 0.25));
    c.ellipse(x + 9.0 * k, top + 2.0 * k, 2.6 * k, 2.6 * k, Fill::Solid(col), None);
}

/// Small rounded tag ("Cover") at (x, y), vertically centred on a line of
/// height `lh`; returns its width.
pub fn tag(c: &mut Canvas, x: i32, y: i32, lh: i32, label: &str, col: COLORREF) -> i32 {
    let sk = skin::cur();
    let tw = measure(label, Font::Normal) + px(10.0);
    let th = px(15.0);
    let ty = y + (lh - th) / 2;
    c.rrect(x as f32, ty as f32, tw as f32, th as f32, px(4.0) as f32, Fill::Solid(skin::mix(sk.list_bg, col, 0.22)), Some(skin::mix(sk.list_bg, col, 0.6)));
    let mut r = RECT::new(x, ty, x + tw, ty + th);
    c.text(label, &mut r, col, skin::font(Font::Normal), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
    tw
}

/// Padlock glyph (sidebar badge, agreement page).
pub fn padlock(c: &mut Canvas, cx: f32, cy: f32, scale: f32, col: COLORREF) {
    let k = px(1.0) as f32 * scale;
    c.ring(cx - 3.2 * k, cy - 6.5 * k, 6.4 * k, 7.0 * k, 1.5 * k, col);
    c.rrect(cx - 4.8 * k, cy - 2.5 * k, 9.6 * k, 7.5 * k, 1.2 * k, Fill::Solid(col), None);
}

/// Sidebar icon for the Soulseek entry: two linked nodes (network); with
/// a padlock badge while the agreement has not been accepted.
pub fn side_icon(c: &mut Canvas, cx: f32, cy: f32, col: COLORREF, locked: bool) {
    let k = px(1.0) as f32;
    let solid = Fill::Solid(col);
    c.line(cx - 4.0 * k, cy + 3.0 * k, cx + 3.5 * k, cy - 4.0 * k, 1.6 * k, col);
    c.line(cx - 4.0 * k, cy + 3.0 * k, cx + 4.5 * k, cy + 4.0 * k, 1.6 * k, col);
    c.ellipse(cx - 7.0 * k, cy, 6.0 * k, 6.0 * k, solid, None);
    c.ellipse(cx + 1.0 * k, cy - 7.0 * k, 5.5 * k, 5.5 * k, solid, None);
    c.ellipse(cx + 2.5 * k, cy + 1.5 * k, 5.0 * k, 5.0 * k, solid, None);
    if locked {
        let sk = skin::cur();
        let (bx, by) = (cx + 4.5 * k, cy + 3.5 * k);
        c.ellipse(bx - 5.5 * k, by - 5.5 * k, 11.0 * k, 11.0 * k, Fill::Solid(sk.sidebar_bg), None);
        padlock(c, bx, by + 1.0 * k, 0.75, sk.accent);
    }
}
