//! status: small indicators in the sidebar (and the status bar).
//!
//! Each sidebar row may carry an [`Indicator`]: a status dot on the icon
//! (Soulseek connection, imports), a count badge (Queue, Missing, Soulseek
//! downloads), a dimmed "no disc" note or a spinner with a percentage
//! (CD drives), and a tooltip with the facts. The dot states differ in
//! shape as well as colour (filled = OK, ring + pulsing core = working,
//! hollow ring = off, diamond = error), so they read without colour too.
//!
//! Cheap and quiet: indicators are recomputed from in-memory state at most
//! once a second (or right away after [`kick`]), only rows whose indicator
//! changed are repainted, and the pulse / spinner animate only their own
//! rows (5 frames a second) while something is actually working.

use crate::app::Source;
use crate::list;
use crate::sidebar::SideKind;
use crate::win::{self, px, ui, w};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    /// Filled green circle.
    Ok,
    /// Amber ring with a pulsing core.
    Busy,
    /// Hollow grey ring.
    Off,
    /// Red diamond.
    Error,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Indicator {
    pub dot: Option<Dot>,
    /// Count badge ("3").
    pub badge: Option<String>,
    /// The badge shows live activity (accent colour) rather than a count.
    pub badge_active: bool,
    /// A small spinner right of the label (ripping, checking).
    pub spin: bool,
    /// Progress percentage next to the spinner.
    pub pct: Option<u8>,
    /// Short dim note at the right ("no disc").
    pub note: Option<String>,
    /// Dim the label (nothing there).
    pub dim: bool,
    pub tip: String,
    /// wish: a second, lime count left of the badge (Missing: albums
    /// found on Soulseek).
    pub found: Option<String>,
}

impl Indicator {
    pub fn animated(&self) -> bool {
        self.spin || self.dot == Some(Dot::Busy)
    }
    /// Just a tooltip.
    pub fn tip(t: impl Into<String>) -> Indicator {
        Indicator { tip: t.into(), ..Default::default() }
    }
}

/// Badge text for a count (none for 0; "999+" past that).
pub fn count_badge(n: usize) -> Option<String> {
    match n {
        0 => None,
        1..=999 => Some(n.to_string()),
        _ => Some("999+".into()),
    }
}

// ------------------------------------------------------------- sources --

/// The indicator for a sidebar source (reads in-memory state only).
fn compute(src: &Source) -> Option<Indicator> {
    match src {
        Source::Soulseek => crate::slsk::side_status(),
        Source::UpNext => {
            let n = crate::app::with(|a| a.engine.as_ref().map(|e| e.up_next().len())).flatten().unwrap_or(0);
            queue_indicator(n)
        }
        Source::Missing => crate::missing_view::side_status(),
        Source::Device(id) => crate::ripview::device_status(id),
        Source::Library => library_indicator(crate::importer::activity(), crate::app::is_scanning()),
        _ => None,
    }
}

/// Queue: a count badge when songs are waiting.
pub fn queue_indicator(n: usize) -> Option<Indicator> {
    let badge = count_badge(n)?;
    Some(Indicator { badge: Some(badge), tip: format!("{n} song{} in the queue", if n == 1 { "" } else { "s" }), ..Default::default() })
}

/// Music: a pulsing dot while a watch-folder import (or a scan) runs.
pub fn library_indicator(import: Option<(usize, String)>, scanning: bool) -> Option<Indicator> {
    let tip = match (import, scanning) {
        (Some((n, from)), _) => format!("Importing {n} song{} from {from}\u{2026}", if n == 1 { "" } else { "s" }),
        (None, true) => "Scanning your music folders\u{2026}".into(),
        (None, false) => return None,
    };
    Some(Indicator { dot: Some(Dot::Busy), tip, ..Default::default() })
}

// --------------------------------------------------------------- state --

struct St {
    /// Indicator per sidebar row (same order as `App::side`).
    rows: Vec<Option<Indicator>>,
    last: Option<Instant>,
    anim_at: Option<Instant>,
    tip: HWND,
    /// Row the tooltip tool covers.
    tip_row: Option<usize>,
    tip_text: String,
    badge: Option<RECT>,
}

thread_local! {
    static ST: RefCell<St> = const { RefCell::new(St { rows: Vec::new(), last: None, anim_at: None, tip: std::ptr::null_mut(), tip_row: None, tip_text: String::new(), badge: None }) };
    static PHASE: Cell<u32> = const { Cell::new(0) };
    static KICKED: Cell<bool> = const { Cell::new(false) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

fn sources() -> Vec<Option<Source>> {
    crate::app::with(|a| {
        a.side
            .iter()
            .map(|r| match &r.kind {
                SideKind::Source(s) => Some(s.clone()),
                SideKind::Section => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Something changed: recompute on the next timer tick (≤ 100 ms).
pub fn kick() {
    KICKED.with(|k| k.set(true));
}

/// The sidebar rows were rebuilt: recompute everything (no repaint; the
/// list repaints itself).
pub fn rebuild() {
    let rows: Vec<Option<Indicator>> = sources().iter().map(|s| s.as_ref().and_then(compute)).collect();
    with(|s| {
        s.rows = rows;
        s.last = Some(Instant::now());
    });
    refresh_tip();
}

/// The indicator painted on sidebar row `row`.
pub fn row(row: usize) -> Option<Indicator> {
    with(|s| s.rows.get(row).cloned().flatten()).flatten()
}

fn invalidate_row(r: usize) {
    let side = ui(|u| u.sidebar);
    if let Some(rc) = list::row_rect(side, r) {
        unsafe { InvalidateRect(side, &rc, 0) };
    }
}

/// Main poll timer (100 ms): recompute once a second (or when kicked),
/// repaint changed rows, animate working rows.
pub fn tick() {
    let kicked = KICKED.with(|k| k.replace(false));
    let due = with(|s| s.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))).unwrap_or(false);
    if kicked || due {
        let srcs = sources();
        let new: Vec<Option<Indicator>> = srcs.iter().map(|s| s.as_ref().and_then(compute)).collect();
        let changed: Vec<usize> = with(|s| {
            let ch = if s.rows.len() != new.len() { (0..new.len()).collect() } else { (0..new.len()).filter(|&i| s.rows[i] != new[i]).collect() };
            s.rows = new;
            s.last = Some(Instant::now());
            ch
        })
        .unwrap_or_default();
        for r in &changed {
            invalidate_row(*r);
        }
        if !changed.is_empty() {
            refresh_tip();
        }
        // The status-bar badge follows the update state.
        let had = with(|s| s.badge.is_some()).unwrap_or(false);
        if had != crate::update::available().is_some() {
            win::refresh_status();
        }
    }
    let anim: Vec<usize> = with(|s| s.rows.iter().enumerate().filter(|(_, i)| i.as_ref().is_some_and(|i| i.animated())).map(|(k, _)| k).collect()).unwrap_or_default();
    if !anim.is_empty() {
        let step = with(|s| {
            let go = s.anim_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
            if go {
                s.anim_at = Some(Instant::now());
            }
            go
        })
        .unwrap_or(false);
        if step {
            PHASE.with(|p| p.set(p.get().wrapping_add(1)));
            for r in anim {
                invalidate_row(r);
            }
        }
    }
}

// ------------------------------------------------------------- tooltip --

const TIP_ID: usize = 1;

unsafe fn tip_window(owner: HWND) -> HWND {
    if let Some(h) = with(|s| s.tip).filter(|h| !h.is_null()) {
        return h;
    }
    let cls = w("tooltips_class32");
    let h = CreateWindowExW(WS_EX_TOPMOST, cls.as_ptr(), std::ptr::null(), WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, owner, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
    if !h.is_null() {
        SendMessageW(h, TTM_SETMAXTIPWIDTH, 0, px(360.0) as LPARAM);
        SendMessageW(h, TTM_SETDELAYTIME, TTDT_INITIAL as WPARAM, 400);
        SendMessageW(h, TTM_SETDELAYTIME, TTDT_AUTOPOP as WPARAM, 15_000);
    }
    with(|s| s.tip = h);
    h
}

unsafe fn tool(list: HWND, rect: RECT, text: &mut Vec<u16>) -> TTTOOLINFOW {
    let mut ti: TTTOOLINFOW = std::mem::zeroed();
    ti.cbSize = std::mem::size_of::<TTTOOLINFOW>() as u32;
    ti.uFlags = TTF_SUBCLASS;
    ti.hwnd = list;
    ti.uId = TIP_ID;
    ti.rect = rect;
    ti.lpszText = text.as_mut_ptr();
    ti
}

/// The mouse is over sidebar row `row` (None: left the list).
pub fn hover(list: HWND, row: Option<usize>) {
    let tip_row = row.filter(|r| self::row(*r).is_some_and(|i| !i.tip.is_empty()));
    if with(|s| s.tip_row == tip_row && (tip_row.is_some() || s.tip.is_null())).unwrap_or(true) {
        return;
    }
    unsafe {
        let h = tip_window(list);
        if h.is_null() {
            return;
        }
        let mut empty = vec![0u16];
        let ti = tool(list, RECT { left: 0, top: 0, right: 0, bottom: 0 }, &mut empty);
        SendMessageW(h, TTM_DELTOOLW, 0, &ti as *const _ as LPARAM);
        with(|s| {
            s.tip_row = None;
            s.tip_text.clear();
        });
        let Some(r) = tip_row else { return };
        let (Some(rc), Some(ind)) = (list::row_rect(list, r), self::row(r)) else { return };
        let mut t = w(&ind.tip);
        let ti = tool(list, rc, &mut t);
        SendMessageW(h, TTM_ADDTOOLW, 0, &ti as *const _ as LPARAM);
        with(|s| {
            s.tip_row = Some(r);
            s.tip_text = ind.tip;
        });
    }
}

/// Keep a shown tooltip's text current (countdowns, counts).
fn refresh_tip() {
    let Some((h, r, old)) = with(|s| (s.tip, s.tip_row, s.tip_text.clone())) else { return };
    let (false, Some(r)) = (h.is_null(), r) else { return };
    let new = row(r).map(|i| i.tip).unwrap_or_default();
    if new == old {
        return;
    }
    let list = ui(|u| u.sidebar);
    if new.is_empty() {
        hover(list, None);
        return;
    }
    let Some(rc) = list::row_rect(list, r) else { return };
    unsafe {
        let mut t = w(&new);
        let ti = tool(list, rc, &mut t);
        SendMessageW(h, TTM_UPDATETIPTEXTW, 0, &ti as *const _ as LPARAM);
    }
    with(|s| s.tip_text = new);
}

// ------------------------------------------------------------ painting --

pub const GREEN: COLORREF = win::rgb(0x9E, 0xF0, 0x1A);
pub const AMBER: COLORREF = win::rgb(0xF2, 0xB2, 0x2E);
pub const RED: COLORREF = win::rgb(0xF0, 0x55, 0x48);

/// Pulse brightness 0.35..1 (2 s period).
fn pulse() -> f32 {
    let p = PHASE.with(|p| p.get()) % 10;
    let t = (p as f32 / 10.0 * std::f32::consts::TAU).cos() * 0.5 + 0.5;
    0.35 + 0.65 * t
}

/// COLORREF + alpha (0..1) → GDI+ ARGB.
pub fn argb(c: COLORREF, a: f32) -> u32 {
    let a = (a.clamp(0.0, 1.0) * 255.0) as u32;
    (a << 24) | ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// The status dot on the bottom-right of a sidebar icon centred (cx, cy).
pub unsafe fn paint_dot(g: &crate::gfx::G, ind: &Indicator, cx: f32, cy: f32) {
    use crate::gfx::Fill;
    let Some(dot) = ind.dot else { return };
    let sk = crate::skin::cur();
    let k = px(1.0) as f32;
    let (x, y, r) = (cx + 5.5 * k, cy + 4.5 * k, 3.9 * k);
    let halo = argb(win::rgb(0, 0, 0), 0.75);
    match dot {
        Dot::Ok => {
            g.ellipse_a(x - r - k, y - r - k, 2.0 * (r + k), 2.0 * (r + k), Fill::A(halo), None);
            g.ellipse_a(x - r, y - r, 2.0 * r, 2.0 * r, Fill::A(argb(GREEN, 1.0)), None);
        }
        Dot::Busy => {
            g.ellipse_a(x - r - k, y - r - k, 2.0 * (r + k), 2.0 * (r + k), Fill::A(halo), None);
            g.ring_a(x - r + 0.6 * k, y - r + 0.6 * k, 2.0 * r - 1.2 * k, 2.0 * r - 1.2 * k, 1.3 * k, argb(AMBER, 1.0));
            let c = 1.6 * k;
            g.ellipse_a(x - c, y - c, 2.0 * c, 2.0 * c, Fill::A(argb(AMBER, pulse())), None);
        }
        Dot::Off => {
            g.ellipse_a(x - r - k, y - r - k, 2.0 * (r + k), 2.0 * (r + k), Fill::A(halo), None);
            g.ring_a(x - r + 0.8 * k, y - r + 0.8 * k, 2.0 * r - 1.6 * k, 2.0 * r - 1.6 * k, 1.6 * k, argb(crate::skin::mix(sk.dim, sk.row_text, 0.5), 1.0));
        }
        Dot::Error => {
            let d = r + 0.8 * k;
            let e = d + 1.2 * k;
            g.poly_a(&[(x, y - e), (x + e, y), (x, y + e), (x - e, y)], halo);
            g.poly_a(&[(x, y - d), (x + d, y), (x, y + d), (x - d, y)], argb(RED, 1.0));
            // "!" in the diamond.
            g.line_a(x, y - 1.9 * k, x, y + 0.4 * k, 1.1 * k, 0xFF20_0000);
            g.rect(x - 0.55 * k, y + 1.1 * k, 1.1 * k, 1.1 * k, Fill::A(0xFF20_0000));
        }
    }
}

/// Right-hand parts of a row (badge, spinner + %, note), right-aligned
/// at `right`. Returns the new right edge for the label.
pub unsafe fn paint_right(dc: HDC, ind: &Indicator, right: i32, y: i32, rh: i32, selected: bool) -> i32 {
    use crate::gfx::{Fill, G};
    let sk = crate::skin::cur();
    let small = crate::skin::font(crate::skin::Font::Small);
    let font = crate::skin::font(crate::skin::Font::Normal);
    let mut x = right;
    let cy = y + rh / 2;
    if let Some(b) = &ind.badge {
        let tw = text_w(dc, b, small);
        let h = px(14.0);
        let bw = (tw + px(10.0)).max(h + px(2.0));
        let bx = x - bw;
        let (fill, ink) = if ind.badge_active {
            (crate::skin::mix(sk.accent, sk.accent_lo, 0.35), win::rgb(0x0C, 0x14, 0x04))
        } else if selected {
            (crate::skin::mix(sk.sel_text, sk.list_bg, 0.72), sk.sel_text)
        } else {
            (crate::skin::mix(sk.dim, sk.list_bg, 0.55), sk.row_text)
        };
        {
            let g = G::new(dc);
            g.rrect(bx as f32, (cy - h / 2) as f32, bw as f32, h as f32, h as f32 / 2.0, Fill::Solid(fill), None);
        }
        let mut r = RECT { left: bx, top: cy - h / 2, right: bx + bw, bottom: cy + h / 2 + 1 };
        win::text(dc, b, &mut r, ink, small, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        x = bx - px(5.0);
    }
    // wish: the lime "found" count.
    if let Some(b) = &ind.found {
        let tw = text_w(dc, b, small);
        let h = px(14.0);
        let bw = (tw + px(10.0)).max(h + px(2.0));
        let bx = x - bw;
        {
            let g = G::new(dc);
            g.rrect(bx as f32, (cy - h / 2) as f32, bw as f32, h as f32, h as f32 / 2.0, Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
        }
        let mut r = RECT { left: bx, top: cy - h / 2, right: bx + bw, bottom: cy + h / 2 + 1 };
        win::text(dc, b, &mut r, win::rgb(0x0C, 0x14, 0x04), small, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        x = bx - px(5.0);
    }
    if let Some(p) = ind.pct {
        let s = format!("{p}%");
        let tw = text_w(dc, &s, small);
        let mut r = RECT { left: x - tw, top: y, right: x, bottom: y + rh };
        win::text(dc, &s, &mut r, if selected { sk.sel_text } else { sk.dim }, small, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
        x -= tw + px(4.0);
    }
    if ind.spin {
        let k = px(1.0) as f32;
        let (sx, sy) = ((x - px(6.0)) as f32, cy as f32);
        let phase = PHASE.with(|p| p.get());
        let g = G::new(dc);
        let base = if selected { sk.sel_text } else { sk.accent };
        for i in 0..8u32 {
            let a = i as f32 * std::f32::consts::TAU / 8.0;
            let age = (phase.wrapping_sub(i)) % 8;
            let alpha = 1.0 - age as f32 / 8.0 * 0.85;
            let (dx, dy) = (a.cos() * 4.3 * k, a.sin() * 4.3 * k);
            let d = 1.5 * k;
            g.ellipse_a(sx + dx - d, sy + dy - d, 2.0 * d, 2.0 * d, Fill::A(argb(base, alpha)), None);
        }
        x -= px(16.0);
    }
    if let Some(n) = &ind.note {
        let tw = text_w(dc, n, font);
        let mut r = RECT { left: x - tw, top: y, right: x, bottom: y + rh };
        win::text(dc, n, &mut r, if selected { sk.sel_text } else { sk.dim }, font, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
        x -= tw + px(6.0);
    }
    x
}

unsafe fn text_w(dc: HDC, s: &str, font: HFONT) -> i32 {
    let old = SelectObject(dc, font as HGDIOBJ);
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE { cx: 0, cy: 0 };
    GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut sz);
    SelectObject(dc, old);
    sz.cx
}

// ---------------------------------------------------------- status bar --

const BADGE_TEXT: &str = "Update available";

/// Status bar: the "Update available" badge at the right of `cr`.
/// Returns the right edge left for the status text.
pub unsafe fn paint_status(dc: HDC, cr: &RECT) -> i32 {
    use crate::gfx::{Fill, G};
    let Some(ver) = crate::update::available() else {
        with(|s| s.badge = None);
        return cr.right;
    };
    let sk = crate::skin::cur();
    let small = crate::skin::font(crate::skin::Font::Small);
    let label = format!("{BADGE_TEXT} \u{b7} {ver}");
    let h = (cr.bottom - cr.top - px(4.0)).clamp(px(12.0), px(16.0));
    let bw = text_w(dc, &label, small) + px(22.0);
    let bx = cr.right - bw - px(8.0);
    let by = (cr.top + cr.bottom - h) / 2;
    {
        let g = G::new(dc);
        g.rrect(bx as f32, by as f32, bw as f32, h as f32, h as f32 / 2.0, Fill::Solid(crate::skin::mix(sk.accent, sk.accent_lo, 0.3)), None);
        let k = px(1.0) as f32;
        let (dx, dy) = ((bx + px(8.0)) as f32, (by + h / 2) as f32);
        g.ellipse_a(dx - 2.5 * k, dy - 2.5 * k, 5.0 * k, 5.0 * k, Fill::A(0xFF0C_1404), None);
    }
    let mut r = RECT { left: bx + px(14.0), top: by, right: bx + bw - px(4.0), bottom: by + h + 1 };
    win::text(dc, &label, &mut r, win::rgb(0x0C, 0x14, 0x04), small, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let badge = RECT { left: bx, top: by, right: bx + bw, bottom: by + h };
    with(|s| s.badge = Some(badge));
    bx - px(8.0)
}

/// Status bar click: the badge opens the update panel.
pub fn status_click(x: i32, y: i32) -> bool {
    let hit = with(|s| s.badge.is_some_and(|b| x >= b.left && x < b.right && y >= b.top && y < b.bottom)).unwrap_or(false);
    if hit {
        crate::update::show_available();
    }
    hit
}

/// Status bar: over the badge (hand cursor).
pub fn over_badge(x: i32, y: i32) -> bool {
    with(|s| s.badge.is_some_and(|b| x >= b.left && x < b.right && y >= b.top && y < b.bottom)).unwrap_or(false)
}

// ------------------------------------------------------- status icons ---
//
// One family of small round status icons, shared by the notifications
// (26 px), the Soulseek transfer rows (13 px) and Rip CD: a glossy disc
// with a dark glyph. Every icon is drawn in a `d` x `d` box at (x, y) and
// keeps its shape at any size, so state reads without colour too.

/// Ink for the glyph on a bright disc.
const ICON_INK: COLORREF = win::rgb(0x0A, 0x14, 0x04);

unsafe fn icon_disc(g: &crate::gfx::G, x: f32, y: f32, d: f32, c: COLORREF) {
    let hi = crate::skin::mix(c, win::rgb(255, 255, 255), 0.28);
    let lo = crate::skin::mix(c, win::rgb(0, 0, 0), 0.3);
    g.ellipse(x, y, d, d, crate::gfx::Fill::Vertical(hi, lo), None);
}

/// Done / checked: the lime disc with a check mark (the notification's
/// icon). Stable for other views (Rip CD).
pub unsafe fn icon_check(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    let sk = crate::skin::cur();
    g.ellipse(x, y, d, d, crate::gfx::Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 7.0 * u, y + 13.5 * u, x + 11.5 * u, y + 18.0 * u, w, ICON_INK);
    g.line(x + 11.5 * u, y + 18.0 * u, x + 19.5 * u, y + 8.5 * u, w, ICON_INK);
}

/// Downloading / arriving: a teal disc with a down arrow.
pub unsafe fn icon_download(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    let teal = crate::skin::mix(win::rgb(0x2E, 0xC4, 0xB6), crate::skin::cur().accent, 0.15);
    icon_disc(g, x, y, d, teal);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 13.0 * u, y + 6.5 * u, x + 13.0 * u, y + 15.0 * u, w, ICON_INK);
    g.poly(&[(x + 7.5 * u, y + 12.5 * u), (x + 18.5 * u, y + 12.5 * u), (x + 13.0 * u, y + 19.5 * u)], ICON_INK);
}

/// Needs a look: an amber disc with "!" (kept despite a problem).
pub unsafe fn icon_warn(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    icon_disc(g, x, y, d, AMBER);
    let u = d / 26.0;
    let w = (2.8 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 13.0 * u, y + 6.5 * u, x + 13.0 * u, y + 14.5 * u, w, ICON_INK);
    g.ellipse(x + 13.0 * u - w * 0.6, y + 18.5 * u - w * 0.6, w * 1.2, w * 1.2, crate::gfx::Fill::Solid(ICON_INK), None);
}

/// Failed / rejected: a red disc with a cross.
pub unsafe fn icon_failed(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    icon_disc(g, x, y, d, RED);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    let ink = win::rgb(0x24, 0x06, 0x04);
    g.line(x + 8.5 * u, y + 8.5 * u, x + 17.5 * u, y + 17.5 * u, w, ink);
    g.line(x + 17.5 * u, y + 8.5 * u, x + 8.5 * u, y + 17.5 * u, w, ink);
}

/// Waiting / not started: a hollow dim ring.
pub unsafe fn icon_wait(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    let sk = crate::skin::cur();
    let w = (2.2 * d / 26.0).max(1.2 * px(1.0) as f32);
    g.ring(x + w / 2.0 + 0.5, y + w / 2.0 + 0.5, d - w - 1.0, d - w - 1.0, w, crate::skin::mix(sk.dim, sk.row_text, 0.25));
}

/// Busy (checking): a teal ring with a filled core.
pub unsafe fn icon_busy(g: &crate::gfx::G, x: f32, y: f32, d: f32) {
    let teal = crate::skin::mix(win::rgb(0x2E, 0xC4, 0xB6), crate::skin::cur().accent, 0.15);
    let w = (2.2 * d / 26.0).max(1.2 * px(1.0) as f32);
    g.ring(x + w / 2.0 + 0.5, y + w / 2.0 + 0.5, d - w - 1.0, d - w - 1.0, w, teal);
    let c = d * 0.3;
    g.ellipse(x + (d - c) / 2.0, y + (d - c) / 2.0, c, c, crate::gfx::Fill::Solid(teal), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_library_activity() {
        assert_eq!(count_badge(0), None);
        assert_eq!(count_badge(3).as_deref(), Some("3"));
        assert_eq!(count_badge(12_000).as_deref(), Some("999+"));
        assert!(queue_indicator(0).is_none());
        let q = queue_indicator(1).unwrap();
        assert_eq!((q.badge.as_deref(), q.tip.as_str(), q.dot), (Some("1"), "1 song in the queue", None));
        assert!(library_indicator(None, false).is_none());
        let l = library_indicator(Some((12, "Downloads".into())), true).unwrap();
        assert_eq!((l.dot, l.tip.as_str()), (Some(Dot::Busy), "Importing 12 songs from Downloads\u{2026}"));
        assert!(l.animated());
        assert_eq!(library_indicator(None, true).unwrap().tip, "Scanning your music folders\u{2026}");
        assert!(!Indicator::tip("x").animated());
    }

    #[test]
    fn pulse_stays_visible() {
        for p in 0..20 {
            PHASE.with(|c| c.set(p));
            let v = pulse();
            assert!((0.34..=1.0).contains(&v), "{v}");
        }
        assert_eq!(argb(win::rgb(0x11, 0x22, 0x33), 1.0), 0xFF11_2233);
    }
}
