//! Drawing helpers of the CD import view. They follow the rest of the app:
//! the Soulseek view's glossy pills / chips / checkboxes / tags (same sizes
//! and fills), the status colours and dots of [`crate::status`], the song
//! list's header and rows ([`crate::skin::Skin::header_item`] /
//! [`crate::skin::Skin::row_bg`]) and the sidebar's section captions.

use crate::gfx::{self, Fill, G};
use crate::skin::{self, Font};
use crate::status;
use crate::win::{self, px};
use std::cell::RefCell;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

pub fn black() -> COLORREF {
    win::rgb(0, 0, 0)
}

/// Ink on lime fills.
pub fn on_accent() -> COLORREF {
    win::rgb(0x0A, 0x12, 0x04)
}

pub fn teal() -> COLORREF {
    skin::mix(win::rgb(0x2E, 0xC4, 0xB6), skin::cur().accent, 0.15)
}

/// Status amber (as the sidebar dots).
pub fn amber() -> COLORREF {
    status::AMBER
}

/// Status red (as the sidebar dots).
pub fn red() -> COLORREF {
    status::RED
}

/// Text a little dimmer than rows.
pub fn soft() -> COLORREF {
    let sk = skin::cur();
    skin::mix(sk.row_text, sk.list_bg, 0.22)
}

/// Secondary text: the list's dim colour.
pub fn dim() -> COLORREF {
    skin::cur().dim
}

pub fn edge() -> COLORREF {
    let sk = skin::cur();
    skin::mix(sk.list_bg, sk.row_text, 0.14)
}

/// Heading fonts (Tahoma, `h` 96-dpi px, weight), cached. Only two sizes
/// are used besides the skin fonts: the album title and the score.
pub fn big(h: f32, bold: bool) -> HFONT {
    thread_local! {
        static F: RefCell<Vec<(i32, bool, HFONT)>> = const { RefCell::new(Vec::new()) };
    }
    let hp = px(h);
    F.with(|c| {
        if let Some(f) = c.borrow().iter().find(|e| e.0 == hp && e.1 == bold).map(|e| e.2) {
            return f;
        }
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfHeight = -hp;
        lf.lfWeight = if bold { 700 } else { 400 };
        lf.lfCharSet = DEFAULT_CHARSET as u8;
        lf.lfQuality = CLEARTYPE_QUALITY as u8;
        lf.lfOutPrecision = OUT_TT_PRECIS as u8;
        for (i, ch) in skin::FONT_FACE.encode_utf16().take(31).enumerate() {
            lf.lfFaceName[i] = ch;
        }
        let f = unsafe { CreateFontIndirectW(&lf) };
        c.borrow_mut().push((hp, bold, f));
        f
    })
}

/// Album title font.
pub fn title_font() -> HFONT {
    big(20.0, true)
}

pub fn font(f: Font) -> HFONT {
    skin::font(f)
}

pub unsafe fn measure_f(dc: HDC, s: &str, f: HFONT) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut m = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let old = SelectObject(dc, f as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, old);
    m.right
}

pub unsafe fn measure(dc: HDC, s: &str, f: Font) -> i32 {
    measure_f(dc, s, skin::font(f))
}

/// Height of `s` word-wrapped to `w` px.
pub unsafe fn wrap_h(dc: HDC, s: &str, w: i32, f: HFONT) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut m = RECT { left: 0, top: 0, right: w.max(1), bottom: 0 };
    let old = SelectObject(dc, f as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    SelectObject(dc, old);
    m.bottom
}

/// `s` word-wrapped into `r` (top-aligned); returns the height used.
pub unsafe fn para(dc: HDC, s: &str, r: RECT, color: COLORREF, f: HFONT) -> i32 {
    let h = wrap_h(dc, s, r.right - r.left, f);
    let mut rr = RECT { bottom: r.top + h, ..r };
    win::text(dc, s, &mut rr, color, f, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
    h
}

/// One line of text in `r` (vertically centred, ellipsis).
pub unsafe fn line(dc: HDC, t: &str, r: RECT, color: COLORREF, f: HFONT, flags: u32) {
    if r.right <= r.left {
        return;
    }
    let mut rr = r;
    win::text(dc, t, &mut rr, color, f, flags | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
}

pub fn rc(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Standard pill height (as the Soulseek view's).
pub fn pill_h() -> i32 {
    px(22.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    Primary,
    Normal,
    Disabled,
    Danger,
    /// Toggle chip: lit when on.
    Toggle(bool),
}

pub unsafe fn pill_w(dc: HDC, label: &str, f: HFONT) -> i32 {
    measure_f(dc, label, f) + px(22.0)
}

/// Glossy pill (height `h`) at (x, y); returns its rect.
#[allow(clippy::too_many_arguments)]
pub unsafe fn pill(dc: HDC, g: &G, x: i32, y: i32, h: i32, label: &str, kind: Pill, hot: bool, f: HFONT) -> RECT {
    pill_lead(dc, g, x, y, h, label, kind, hot, f, 0)
}

/// [`pill`] with `lead` px of room for an icon before the label.
#[allow(clippy::too_many_arguments)]
pub unsafe fn pill_lead(dc: HDC, g: &G, x: i32, y: i32, h: i32, label: &str, kind: Pill, hot: bool, f: HFONT, lead: i32) -> RECT {
    let sk = skin::cur();
    let bw = pill_w(dc, label, f) + lead;
    let (top, bot, ink) = match kind {
        Pill::Disabled => (skin::mix(sk.list_bg, sk.row_text, 0.08), skin::mix(sk.list_bg, sk.row_text, 0.04), sk.dim),
        Pill::Primary | Pill::Toggle(true) => (if hot { sk.accent_hi } else { sk.accent }, sk.accent_lo, on_accent()),
        Pill::Danger => (if hot { skin::mix(red(), win::rgb(255, 255, 255), 0.2) } else { red() }, skin::mix(red(), black(), 0.35), win::rgb(255, 255, 255)),
        Pill::Normal | Pill::Toggle(false) => {
            let base = skin::mix(sk.list_bg, sk.row_text, if hot { 0.22 } else { 0.14 });
            (base, skin::mix(sk.list_bg, sk.row_text, 0.06), sk.row_text)
        }
    };
    let r = h as f32 / 2.0;
    g.rrect(x as f32, y as f32, bw as f32, h as f32, r, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, black(), 0.5)));
    g.rrect(x as f32 + 1.0, y as f32 + 1.0, bw as f32 - 2.0, (h / 2) as f32, r - 1.0, Fill::VA(gfx::wa(if kind == Pill::Disabled { 14 } else { 46 }), gfx::wa(6)), None);
    line(dc, label, rc(x + lead, y, bw - lead, h), ink, f, DT_CENTER);
    rc(x, y, bw, h)
}

/// Small rounded tag ("PRE", "ISRC", "HTOA"), as the Soulseek view's tags;
/// centred on `cy`; returns its width.
pub unsafe fn tag(dc: HDC, g: &G, x: i32, cy: i32, label: &str, c: COLORREF) -> i32 {
    let sk = skin::cur();
    let f = font(Font::Normal);
    let tw = measure_f(dc, label, f) + px(10.0);
    let h = px(15.0);
    let y = cy - h / 2;
    g.rrect(x as f32, y as f32, tw as f32, h as f32, px(4.0) as f32, Fill::Solid(skin::mix(sk.list_bg, c, 0.22)), Some(skin::mix(sk.list_bg, c, 0.6)));
    line(dc, label, rc(x, y, tw, h), c, f, DT_CENTER);
    tw
}

pub unsafe fn tag_w(dc: HDC, label: &str) -> i32 {
    measure(dc, label, Font::Normal) + px(10.0)
}

/// Status dot centred at (cx, cy), drawn like the sidebar's status dots
/// (dark halo + colour): 0 = neutral ring, 1 = good, 2 = warning, 3 = bad
/// (red diamond), 4 = working (spinner).
pub unsafe fn dot(g: &G, cx: f32, cy: f32, state: u8, t: f32) {
    let sk = skin::cur();
    let k = px(1.0) as f32;
    let r = 3.9 * k;
    let halo = status::argb(black(), 0.75);
    match state {
        1 | 2 => {
            let c = if state == 1 { status::GREEN } else { status::AMBER };
            g.ellipse_a(cx - r - k, cy - r - k, 2.0 * (r + k), 2.0 * (r + k), Fill::A(halo), None);
            g.ellipse_a(cx - r, cy - r, 2.0 * r, 2.0 * r, Fill::A(status::argb(c, 1.0)), None);
        }
        3 => {
            let d = r + 0.8 * k;
            let e = d + 1.2 * k;
            g.poly_a(&[(cx, cy - e), (cx + e, cy), (cx, cy + e), (cx - e, cy)], halo);
            g.poly_a(&[(cx, cy - d), (cx + d, cy), (cx, cy + d), (cx - d, cy)], status::argb(status::RED, 1.0));
            g.line_a(cx, cy - 1.9 * k, cx, cy + 0.4 * k, 1.1 * k, 0xFF20_0000);
            g.rect(cx - 0.55 * k, cy + 1.1 * k, 1.1 * k, 1.1 * k, Fill::A(0xFF20_0000));
        }
        4 => {
            // The sidebar's spinner (eight dots, a fading tail).
            let phase = (t * 10.0) as u32;
            for i in 0..8u32 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                let age = (phase.wrapping_sub(i)) % 8;
                let alpha = 1.0 - age as f32 / 8.0 * 0.85;
                let (dx, dy) = (a.cos() * 4.3 * k, a.sin() * 4.3 * k);
                let d = 1.5 * k;
                g.ellipse_a(cx + dx - d, cy + dy - d, 2.0 * d, 2.0 * d, Fill::A(status::argb(sk.accent, alpha)), None);
            }
        }
        _ => {
            g.ellipse_a(cx - r - k, cy - r - k, 2.0 * (r + k), 2.0 * (r + k), Fill::A(halo), None);
            g.ring_a(cx - r + 0.8 * k, cy - r + 0.8 * k, 2.0 * r - 1.6 * k, 2.0 * r - 1.6 * k, 1.6 * k, status::argb(skin::mix(sk.dim, sk.row_text, 0.5), 1.0));
        }
    }
}

pub unsafe fn badge_w(dc: HDC, text: &str) -> i32 {
    measure(dc, text, Font::Normal) + px(30.0)
}

/// Verification chip: a recessed pill (pill height) with a status dot and
/// the text; `state` as [`dot`].
#[allow(clippy::too_many_arguments)]
pub unsafe fn badge(dc: HDC, g: &G, x: i32, y: i32, text: &str, state: u8, hot: bool, t: f32) -> RECT {
    let sk = skin::cur();
    let f = font(Font::Normal);
    let h = pill_h();
    let bw = badge_w(dc, text);
    let edge = if hot { skin::mix(sk.accent, black(), 0.2) } else { skin::mix(sk.list_bg, black(), 0.6) };
    g.rrect(x as f32, y as f32, bw as f32, h as f32, (h / 2) as f32, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.45), skin::mix(sk.list_bg, sk.row_text, if hot { 0.14 } else { 0.08 })), Some(edge));
    dot(g, (x + px(12.0)) as f32, (y + h / 2) as f32, state, t);
    let ink = match state {
        0 => soft(),
        3 => skin::mix(red(), sk.row_text, 0.35),
        2 => skin::mix(amber(), sk.row_text, 0.35),
        _ => sk.row_text,
    };
    line(dc, text, rc(x + px(22.0), y, bw - px(26.0), h), ink, f, DT_LEFT);
    rc(x, y, bw, h)
}

/// Square checkbox with a lime tick (the Soulseek view's), `d` px.
pub unsafe fn check_d(g: &G, x: i32, y: i32, d: i32, on: bool, hot: bool, partial: bool) {
    let sk = skin::cur();
    let edge = if hot { sk.accent } else { skin::mix(sk.list_bg, sk.row_text, 0.35) };
    g.rrect(x as f32, y as f32, d as f32, d as f32, px(3.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.55), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(edge));
    let k = d as f32 / 16.0;
    let (bx, by) = (x as f32, y as f32);
    if partial {
        g.rect(bx + 4.0 * k, by + 7.2 * k, 8.0 * k, 2.0 * k, Fill::Solid(sk.accent_hi));
    } else if on {
        g.line(bx + 3.5 * k, by + 8.5 * k, bx + 6.8 * k, by + 12.0 * k, 2.4 * k, sk.accent_hi);
        g.line(bx + 6.8 * k, by + 12.0 * k, bx + 13.0 * k, by + 4.0 * k, 2.4 * k, sk.accent_hi);
    }
}

/// Checkbox at the standard size (16 px).
pub unsafe fn check(g: &G, x: i32, y: i32, on: bool, hot: bool, partial: bool) {
    check_d(g, x, y, px(16.0), on, hot, partial);
}

/// Checkbox + label (Soulseek layout); returns the rect covering both.
#[allow(clippy::too_many_arguments)]
pub unsafe fn check_label(dc: HDC, g: &G, x: i32, y: i32, on: bool, hot: bool, label: &str, enabled: bool) -> RECT {
    let d = px(16.0);
    check(g, x, y, on, hot && enabled, false);
    let f = font(Font::Normal);
    let tw = measure_f(dc, label, f);
    let r = rc(x + d + px(8.0), y - px(2.0), tw + px(4.0), d + px(4.0));
    line(dc, label, r, if enabled { skin::cur().row_text } else { dim() }, f, DT_LEFT);
    RECT { left: x, top: y - px(2.0), right: r.right, bottom: y + d + px(2.0) }
}

/// Segmented switch (pill height, chips side by side); returns each
/// segment's rect.
pub unsafe fn segmented(dc: HDC, g: &G, x: i32, y: i32, labels: &[&str], on: usize, hot: Option<usize>) -> Vec<RECT> {
    let sk = skin::cur();
    let f = font(Font::Normal);
    let h = pill_h();
    let ws: Vec<i32> = labels.iter().map(|l| measure_f(dc, l, f) + px(20.0)).collect();
    let total: i32 = ws.iter().sum();
    let rad = (h / 2) as f32;
    g.rrect(x as f32, y as f32, total as f32, h as f32, rad, Fill::Vertical(skin::mix(sk.list_bg, black(), 0.45), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, black(), 0.6)));
    let mut out = Vec::new();
    let mut cx = x;
    for (i, l) in labels.iter().enumerate() {
        let r = rc(cx, y, ws[i], h);
        if i == on {
            g.rrect(r.left as f32 + 2.0, r.top as f32 + 2.0, (ws[i] - 4) as f32, (h - 4) as f32, rad - 2.0, Fill::Vertical(sk.accent, sk.accent_lo), None);
            g.rrect(r.left as f32 + 3.0, r.top as f32 + 3.0, (ws[i] - 6) as f32, (h / 2 - 3) as f32, rad - 3.0, Fill::VA(gfx::wa(60), gfx::wa(8)), None);
        } else if hot == Some(i) {
            g.rrect(r.left as f32 + 2.0, r.top as f32 + 2.0, (ws[i] - 4) as f32, (h - 4) as f32, rad - 2.0, Fill::A(gfx::ca(sk.row_text, 22)), None);
        }
        line(dc, l, r, if i == on { on_accent() } else { sk.row_text }, f, DT_CENTER);
        out.push(r);
        cx += ws[i];
    }
    out
}

/// Progress bar with gloss (the Soulseek view's).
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

/// Album art (BGRA) into a square box with a soft shadow and a gloss (as
/// the grid's covers).
pub unsafe fn art(dc: HDC, x: i32, y: i32, size: i32, a: Option<&super::disc::Art>, ph_title: &str) {
    let sk = skin::cur();
    {
        let g = G::new(dc);
        let k = px(1.0) as f32;
        g.rrect_a(x as f32 - 3.0 * k, y as f32 - 1.0 * k, size as f32 + 6.0 * k, size as f32 + 5.0 * k, 4.0 * k, Fill::A(gfx::ka(70)), None);
        g.rect(x as f32 - 1.0, y as f32 - 1.0, size as f32 + 2.0, size as f32 + 2.0, Fill::A(gfx::ka(255)));
    }
    match a {
        Some((_, w, h, b)) => crate::gfx::draw_bgra(dc, (x, y, size, size), *w, *h, b),
        None => {
            let g = G::new(dc);
            g.rect(x as f32, y as f32, size as f32, size as f32, Fill::Vertical(sk.ph_top, sk.ph_bot));
            let (cx, cy, r) = (x as f32 + size as f32 / 2.0, y as f32 + size as f32 / 2.0, size as f32 * 0.3);
            g.ring(cx - r, cy - r, r * 2.0, r * 2.0, (size as f32 * 0.02).max(1.0), sk.ph_ink);
            g.ellipse(cx - r * 0.18, cy - r * 0.18, r * 0.36, r * 0.36, Fill::Solid(sk.ph_ink), None);
            drop(g);
            if !ph_title.is_empty() && size > px(60.0) {
                line(dc, ph_title, rc(x + px(6.0), y + size - px(22.0), size - px(12.0), px(18.0)), dim(), font(Font::Small), DT_CENTER);
            }
        }
    }
    let g = G::new(dc);
    g.rect(x as f32, y as f32, size as f32, size as f32 * 0.42, Fill::VA(gfx::wa(26), gfx::wa(0)));
    g.rrect_line(x as f32, y as f32, size as f32, size as f32, 1.0, gfx::ca(sk.row_text, 40), 1.0);
}

/// Rip outcome icon geometry for the Direct3D disc badge: the same strokes
/// as [`crate::status::icon_check`] / `icon_warn` / `icon_failed` (the
/// notification icons), in their 26-unit box: (x0, y0, x1, y1). The warning
/// dot is a round point (x0 == x1, y0 == y1).
pub fn result_strokes(level: u8) -> &'static [(f32, f32, f32, f32)] {
    match level {
        0 => &[(7.0, 13.5, 11.5, 18.0), (11.5, 18.0, 19.5, 8.5)],
        1 => &[(13.0, 6.5, 13.0, 14.5), (13.0, 18.5, 13.0, 18.5)],
        _ => &[(8.5, 8.5, 17.5, 17.5), (17.5, 8.5, 8.5, 17.5)],
    }
}

/// Stroke width of [`result_strokes`] (26-unit box).
pub const RESULT_STROKE: f32 = 2.6;

/// Badge fill (top, bottom) and ink for `level`, as status.rs draws them.
pub fn result_colors(level: u8) -> (COLORREF, COLORREF, COLORREF) {
    let sk = skin::cur();
    let disc = |c: COLORREF| (skin::mix(c, win::rgb(255, 255, 255), 0.28), skin::mix(c, black(), 0.3));
    let ink = win::rgb(0x0A, 0x14, 0x04);
    match level {
        0 => (sk.accent_hi, sk.accent_lo, ink),
        1 => {
            let (t, b) = disc(amber());
            (t, b, ink)
        }
        _ => {
            let (t, b) = disc(red());
            (t, b, win::rgb(0x24, 0x06, 0x04))
        }
    }
}

/// The outcome icon (the notification icons of [`crate::status`]), `d`
/// px across, at (x, y).
pub unsafe fn result_icon(g: &G, x: f32, y: f32, d: f32, level: u8) {
    match level {
        0 => status::icon_check(g, x, y, d),
        1 => status::icon_warn(g, x, y, d),
        _ => status::icon_failed(g, x, y, d),
    }
}
/// A card background.
pub unsafe fn card(g: &G, r: RECT, accent: Option<COLORREF>) {
    let sk = skin::cur();
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    g.rrect(x, y, w, h, px(6.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.07), skin::mix(sk.list_bg, sk.row_text, 0.035)), Some(accent.map_or(edge(), |c| skin::mix(sk.list_bg, c, 0.6))));
    g.rrect(x + 1.0, y + 1.0, w - 2.0, (h * 0.4).min(px(24.0) as f32), px(5.0) as f32, Fill::VA(gfx::wa(14), gfx::wa(0)), None);
}

/// Section caption, as the sidebar's section headers (small bold,
/// section colour, embossed when the skin does that).
pub unsafe fn caption(dc: HDC, t: &str, x: i32, y: i32, w: i32) {
    let sk = skin::cur();
    let f = font(Font::Small);
    if let Some(sh) = sk.section_shadow {
        line(dc, t, rc(x, y + 1, w, px(16.0)), sh, f, DT_LEFT);
    }
    line(dc, t, rc(x, y, w, px(16.0)), sk.section_text, f, DT_LEFT);
}

/// A rounded input field (the Soulseek view's), behind an edit control.
pub unsafe fn field(g: &G, r: RECT, focused: bool, hot: bool) {
    let sk = skin::cur();
    let edge = if focused { sk.accent } else if hot { skin::mix(sk.accent, sk.list_bg, 0.35) } else { skin::mix(sk.list_bg, sk.row_text, 0.28) };
    g.rrect(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, px(6.0) as f32, Fill::Solid(sk.field_bg), Some(edge));
}
