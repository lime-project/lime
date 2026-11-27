//! The Midnight skin's LCD now-playing panel: cached glass background,
//! album-art thumbnail, glowing title with a scrolling marquee when it is
//! too long, artist/album line, seven-segment time (click to toggle
//! elapsed/remaining) and a glowing seek bar (click or drag to seek).

use crate::app;
use crate::skin::{self, Font};
use crate::win::{self, px};
use std::cell::{Cell, RefCell};
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TIMER_MARQUEE: usize = 7;
/// Marquee speed (96-dpi px per second), pause at the start of each lap.
const SPEED: f32 = 32.0;
const PAUSE: f32 = 2.5;

struct Cache {
    key: (i32, i32, i32, i32, i32, u32),
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
    static MARQUEE: Cell<Option<(i64, Instant)>> = const { Cell::new(None) };
    static TIMER_ON: Cell<bool> = const { Cell::new(false) };
    static REMAIN: Cell<bool> = const { Cell::new(false) };
    /// Seek drag preview fraction.
    static DRAG: Cell<Option<f64>> = const { Cell::new(None) };
}

/// Inner LCD glass rect.
fn inner(cr: &RECT) -> RECT {
    let i = skin::cur().lcd_inset().round() as i32;
    RECT { left: i, top: i, right: cr.right - i, bottom: cr.bottom - 1 - i }
}

struct Layout {
    art: RECT,
    text_l: i32,
    text_r: i32,
    title: RECT,
    sub: RECT,
    seek: RECT,
    time_r: i32,
    time_top: i32,
    digit_h: f32,
}

fn layout(cr: &RECT) -> Layout {
    let ir = inner(cr);
    let ih = ir.bottom - ir.top;
    let s = ih - px(12.0);
    let art = RECT { left: ir.left + px(7.0), top: ir.top + (ih - s) / 2, right: ir.left + px(7.0) + s, bottom: ir.top + (ih - s) / 2 + s };
    let digit_h = px(25.0) as f32;
    let time_w = skin::Skin::seven_seg_width("-88:88", digit_h) as i32;
    let time_r = ir.right - px(12.0);
    let text_l = art.right + px(11.0);
    let text_r = time_r - time_w - px(14.0);
    let title = RECT { left: text_l, top: ir.top + px(5.0), right: text_r, bottom: ir.top + px(22.0) };
    let sub = RECT { left: text_l, top: title.bottom, right: text_r, bottom: title.bottom + px(15.0) };
    let sy = ir.bottom - px(12.0);
    let seek = RECT { left: text_l, top: sy, right: text_r, bottom: sy + px(5.0) };
    Layout { art, text_l, text_r, title, sub, seek, time_r, time_top: ir.top + px(7.0), digit_h }
}

/// Paint the background (main-window backdrop + LCD glass) from a cache.
unsafe fn background(hwnd: HWND, dc: HDC, cr: &RECT) {
    let main = win::ui(|u| u.main);
    let mut pt = POINT { x: 0, y: 0 };
    windows_sys::Win32::Graphics::Gdi::MapWindowPoints(hwnd, main, &mut pt, 1);
    let f = skin::frame();
    let key = (cr.right, cr.bottom, pt.x, pt.y, f.w, skin::rev());
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map_or(true, |x| x.key != key) {
            if let Some(old) = c.take() {
                SelectObject(old.dc, old.old);
                DeleteObject(old.bmp as HGDIOBJ);
                DeleteDC(old.dc);
            }
            let mem = CreateCompatibleDC(dc);
            let bmp = CreateCompatibleBitmap(dc, cr.right.max(1), cr.bottom.max(1));
            let old = SelectObject(mem, bmp as HGDIOBJ);
            win::chrome_behind(hwnd, mem, cr);
            let g = crate::gfx::G::new(mem);
            skin::cur().display_panel(&g, cr.right as f32, cr.bottom as f32);
            drop(g);
            *c = Some(Cache { key, dc: mem, bmp, old });
        }
        if let Some(x) = c.as_ref() {
            BitBlt(dc, 0, 0, cr.right, cr.bottom, x.dc, 0, 0, SRCCOPY);
        }
    });
}

/// LCD text with a soft bloom (1 px halo in the glow colour; crisp text
/// only on flat skins).
unsafe fn glow_text(dc: HDC, s: &str, r: &RECT, color: COLORREF, font: HFONT, flags: u32) {
    let sk = skin::cur();
    let glow = sk.lcd_glow;
    for (dx, dy) in if sk.flat { &[][..] } else { &[(-1, 0), (1, 0), (0, -1), (0, 1)][..] } {
        let mut g = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
        win::text(dc, s, &mut g, glow, font, flags);
    }
    let mut m = *r;
    win::text(dc, s, &mut m, color, font, flags);
}

unsafe fn text_width(dc: HDC, s: &str, font: HFONT) -> i32 {
    let t: Vec<u16> = s.encode_utf16().collect();
    if t.is_empty() {
        return 0;
    }
    let old = SelectObject(dc, font as HGDIOBJ);
    let mut sz: SIZE = zeroed();
    GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut sz);
    SelectObject(dc, old);
    sz.cx
}

fn set_timer(hwnd: HWND, on: bool) {
    if TIMER_ON.with(|t| t.replace(on)) != on {
        unsafe {
            if on {
                SetTimer(hwnd, TIMER_MARQUEE, 33, None);
            } else {
                KillTimer(hwnd, TIMER_MARQUEE);
            }
        }
    }
}

/// Paint the whole panel into `dc` (client rect `cr`).
pub unsafe fn paint(hwnd: HWND, dc: HDC, cr: RECT) {
    let sk = skin::cur();
    background(hwnd, dc, &cr);
    let l = layout(&cr);
    let np = app::now_playing();
    let g = crate::gfx::G::new(dc);
    // Artwork thumbnail (or an LCD note glyph).
    let (ax, ay, asz) = (l.art.left, l.art.top, l.art.right - l.art.left);
    let thumb = np.as_ref().and_then(|n| crate::artpanel::thumb(&n.row.path, lime_art::ThumbSize::for_px(asz as u32)));
    g.rect(ax as f32 - 1.0, ay as f32 - 1.0, asz as f32 + 2.0, asz as f32 + 2.0, crate::gfx::Fill::A(crate::gfx::ka(255)));
    match &thumb {
        Some(t) => {
            drop(g);
            crate::gfx::draw_bgra(dc, (ax, ay, asz, asz), t.width, t.height, &t.bgra);
            let g = crate::gfx::G::new(dc);
            // Behind the LCD glass: a cool tint and the scanlines over it.
            g.rect(ax as f32, ay as f32, asz as f32, asz as f32, crate::gfx::Fill::A(crate::gfx::ca(sk.lcd_top, 40)));
            let mut y = ay as f32;
            while y < (ay + asz) as f32 {
                g.rect(ax as f32, y, asz as f32, 1.0, crate::gfx::Fill::A(crate::gfx::ka(26)));
                y += 2.0;
            }
            g.rect(ax as f32, ay as f32, asz as f32, asz as f32 * 0.45, crate::gfx::Fill::VA(crate::gfx::wa(34), crate::gfx::wa(0)));
        }
        None => {
            g.rect(ax as f32, ay as f32, asz as f32, asz as f32, crate::gfx::Fill::Vertical(sk.lcd_ghost, sk.lcd_bot));
            let (cx, cy, k) = (ax as f32 + asz as f32 / 2.0, ay as f32 + asz as f32 / 2.0, asz as f32 / 40.0);
            let ink = sk.display_ink;
            g.ellipse(cx - 8.5 * k, cy + 2.0 * k, 8.5 * k, 6.5 * k, crate::gfx::Fill::Solid(ink), None);
            g.rrect(cx - 1.6 * k, cy - 11.0 * k, 2.0 * k, 16.0 * k, 0.5, crate::gfx::Fill::Solid(ink), None);
            g.poly(&[(cx - 0.2 * k, cy - 11.0 * k), (cx + 7.0 * k, cy - 6.5 * k), (cx + 6.2 * k, cy - 3.2 * k), (cx - 0.2 * k, cy - 7.0 * k)], ink);
            drop(g);
        }
    }
    let title_font = skin::font(Font::LcdTitle);
    let small = skin::font(Font::Lcd);
    let flags = DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    let Some(np) = np else {
        set_timer(hwnd, false);
        MARQUEE.with(|m| m.set(None));
        glow_text(dc, "Lime", &l.title, sk.lcd_text, title_font, flags);
        let mut s = l.sub;
        win::text(dc, "Double-click a song to play", &mut s, sk.lcd_dim, small, flags | DT_END_ELLIPSIS);
        let g = crate::gfx::G::new(dc);
        sk.lcd_seek(&g, l.seek.left as f32, l.seek.top as f32, (l.seek.right - l.seek.left) as f32, (l.seek.bottom - l.seek.top) as f32, None);
        let w8 = skin::Skin::seven_seg_width("-88:88", l.digit_h);
        sk.seven_seg(&g, " --:--", l.time_r as f32 - w8, l.time_top as f32, l.digit_h);
        return;
    };
    // Title (marquee when it does not fit).
    let avail = l.text_r - l.text_l;
    let tw = text_width(dc, &np.row.title, title_font);
    if tw > avail {
        let start = MARQUEE.with(|m| match m.get() {
            Some((id, t)) if id == np.row.id => t,
            _ => {
                let t = Instant::now();
                m.set(Some((np.row.id, t)));
                t
            }
        });
        let gap = px(48.0);
        let lap = (tw + gap) as f32;
        let speed = SPEED * px(1.0) as f32;
        let cycle = PAUSE + lap / speed;
        let phase = start.elapsed().as_secs_f32() % cycle;
        let off = ((phase - PAUSE).max(0.0) * speed) as i32;
        IntersectClipRect(dc, l.title.left, l.title.top - 2, l.title.right, l.title.bottom + 2);
        for x0 in [l.title.left - off, l.title.left - off + tw + gap] {
            let r = RECT { left: x0, top: l.title.top, right: x0 + tw + px(4.0), bottom: l.title.bottom };
            glow_text(dc, &np.row.title, &r, sk.lcd_text, title_font, flags);
        }
        SelectClipRgn(dc, null_mut());
        set_timer(hwnd, true);
    } else {
        set_timer(hwnd, false);
        glow_text(dc, &np.row.title, &l.title, sk.lcd_text, title_font, flags | DT_END_ELLIPSIS);
    }
    let mut s = l.sub;
    win::text(dc, &win::subtitle(&np), &mut s, sk.lcd_dim, small, flags | DT_END_ELLIPSIS);
    // Seek bar and seven-segment time.
    let frac = DRAG.with(|d| d.get()).map(|f| f as f32).or_else(|| (np.length_s > 0.0).then(|| (np.position_s / np.length_s) as f32));
    let pos = frac.map_or(np.position_s, |f| f as f64 * np.length_s);
    let g = crate::gfx::G::new(dc);
    sk.lcd_seek(&g, l.seek.left as f32, l.seek.top as f32, (l.seek.right - l.seek.left) as f32, (l.seek.bottom - l.seek.top) as f32, frac);
    let remain = REMAIN.with(|r| r.get());
    let t = if remain { format!("-{}", app::fmt_time((np.length_s - pos).max(0.0) as u64)) } else { format!(" {}", app::fmt_time(pos as u64)) };
    let tw = skin::Skin::seven_seg_width(&t, l.digit_h);
    sk.seven_seg(&g, &t, l.time_r as f32 - tw, l.time_top as f32, l.digit_h);
    drop(g);
    let other = if remain { app::fmt_time(pos as u64) } else { format!("of {}", app::fmt_time(np.length_s.max(0.0) as u64)) };
    let mut or = RECT { left: l.text_r, top: l.seek.top - px(6.0), right: l.time_r, bottom: l.seek.bottom + px(6.0) };
    win::text(dc, &other, &mut or, sk.lcd_dim, small, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

unsafe fn seek_frac(hwnd: HWND, x: i32) -> f64 {
    let mut cr: RECT = zeroed();
    GetClientRect(hwnd, &mut cr);
    let l = layout(&cr);
    ((x - l.seek.left) as f64 / (l.seek.right - l.seek.left).max(1) as f64).clamp(0.0, 1.0)
}

/// Mouse / timer messages of the display window; Some = handled.
pub unsafe fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_TIMER if wp == TIMER_MARQUEE => {
            InvalidateRect(hwnd, null(), 0);
            Some(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            let mut cr: RECT = zeroed();
            GetClientRect(hwnd, &mut cr);
            let l = layout(&cr);
            if app::now_playing().is_none() {
                return Some(0);
            }
            if y >= l.seek.top - px(7.0) && y <= l.seek.bottom + px(7.0) && x >= l.seek.left - px(3.0) && x <= l.seek.right + px(3.0) {
                SetCapture(hwnd);
                DRAG.with(|d| d.set(Some(seek_frac(hwnd, x))));
                InvalidateRect(hwnd, null(), 0);
            } else if x >= l.text_r {
                REMAIN.with(|r| r.set(!r.get()));
                InvalidateRect(hwnd, null(), 0);
            }
            Some(0)
        }
        WM_MOUSEMOVE if DRAG.with(|d| d.get()).is_some() => {
            DRAG.with(|d| d.set(Some(seek_frac(hwnd, xy(lp).0))));
            InvalidateRect(hwnd, null(), 0);
            Some(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            if let Some(f) = DRAG.with(|d| d.replace(None)) {
                let f = if msg == WM_LBUTTONUP { seek_frac(hwnd, xy(lp).0) } else { f };
                app::seek_fraction(f);
                if msg == WM_LBUTTONUP {
                    ReleaseCapture();
                }
                InvalidateRect(hwnd, null(), 0);
            }
            Some(0)
        }
        _ => None,
    }
}

