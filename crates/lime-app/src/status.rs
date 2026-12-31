//! Small indicators in the sidebar, ported from the Win32 build's
//! `status.rs`.
//!
//! Each sidebar row may carry an [`Indicator`]: a status dot on the icon
//! (Soulseek connection, imports), a count badge (Queue, Missing, Soulseek
//! downloads) or a spinner with a percentage, and a tooltip with the facts.
//! The dot states differ in shape as well as colour (filled = OK, ring +
//! pulsing core = working, hollow ring = off, diamond = error), so they
//! read without colour too.
//!
//! Cheap and quiet: indicators are recomputed from in-memory state at most
//! once a second (or right away after [`kick`]); the sidebar repaints only
//! when one changed, and the pulse / spinner animate (5 frames a second)
//! only while something is actually working.

use crate::app::Source;
use crate::skin::{self, COLORREF};
use lime_ui::{dt, px, rgb, Canvas, Fill, Rect};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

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
    /// A small spinner right of the label (checking).
    pub spin: bool,
    /// Progress percentage next to the spinner.
    pub pct: Option<u8>,
    /// Short dim note at the right.
    pub note: Option<String>,
    /// Dim the label (nothing there).
    pub dim: bool,
    pub tip: String,
    /// A second, lime count left of the badge (Missing: albums found on
    /// Soulseek).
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
        Source::Missing => crate::missing_view::side_status(),
        Source::Library => library_indicator(crate::importer::activity(), crate::app::is_scanning()),
        _ => None,
    }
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

#[derive(Default)]
struct St {
    /// Indicator per sidebar row.
    rows: Vec<Option<Indicator>>,
    last: Option<Instant>,
    anim_at: Option<Instant>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static PHASE: Cell<u32> = const { Cell::new(0) };
    static KICKED: Cell<bool> = const { Cell::new(false) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

/// Something changed: recompute on the next poll (≤ 100 ms).
pub fn kick() {
    KICKED.with(|k| k.set(true));
}

/// The sidebar rows were rebuilt: recompute everything.
pub fn rebuild() {
    let rows: Vec<Option<Indicator>> = crate::sidebar::sources().iter().map(|s| s.as_ref().and_then(compute)).collect();
    with(|s| {
        s.rows = rows;
        s.last = Some(Instant::now());
    });
}

/// The indicator painted on sidebar row `row`.
pub fn row(row: usize) -> Option<Indicator> {
    with(|s| s.rows.get(row).cloned().flatten()).flatten()
}

/// Main poll (100 ms): recompute once a second (or when kicked), repaint
/// the sidebar when something changed or animates.
pub fn tick() {
    let kicked = KICKED.with(|k| k.replace(false));
    let due = with(|s| s.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))).unwrap_or(false);
    let mut repaint = false;
    if kicked || due {
        let new: Vec<Option<Indicator>> = crate::sidebar::sources().iter().map(|s| s.as_ref().and_then(compute)).collect();
        repaint |= with(|s| {
            let changed = s.rows != new;
            s.rows = new;
            s.last = Some(Instant::now());
            changed
        })
        .unwrap_or(false);
    }
    let animating = with(|s| s.rows.iter().any(|i| i.as_ref().is_some_and(|i| i.animated()))).unwrap_or(false);
    if animating {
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
            repaint = true;
        }
    }
    if repaint {
        crate::ui::sidebar_refresh();
    }
}

// ------------------------------------------------------------ painting --

pub const GREEN: COLORREF = rgb(0x9E, 0xF0, 0x1A);
pub const AMBER: COLORREF = rgb(0xF2, 0xB2, 0x2E);
pub const RED: COLORREF = rgb(0xF0, 0x55, 0x48);

/// Pulse brightness 0.35..1 (2 s period).
fn pulse() -> f32 {
    let p = PHASE.with(|p| p.get()) % 10;
    let t = (p as f32 / 10.0 * std::f32::consts::TAU).cos() * 0.5 + 0.5;
    0.35 + 0.65 * t
}

/// COLORREF + alpha (0..1) → ARGB.
pub fn argb(c: COLORREF, a: f32) -> u32 {
    let a = (a.clamp(0.0, 1.0) * 255.0) as u32;
    (a << 24) | ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// The status dot on the bottom-right of a sidebar icon centred (cx, cy).
pub fn paint_dot(g: &mut Canvas, ind: &Indicator, cx: f32, cy: f32) {
    let Some(dot) = ind.dot else { return };
    let sk = skin::cur();
    let k = px(1.0) as f32;
    let (x, y, r) = (cx + 5.5 * k, cy + 4.5 * k, 3.9 * k);
    let halo = argb(rgb(0, 0, 0), 0.75);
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
            g.ring_a(x - r + 0.8 * k, y - r + 0.8 * k, 2.0 * r - 1.6 * k, 2.0 * r - 1.6 * k, 1.6 * k, argb(skin::mix(sk.dim, sk.row_text, 0.5), 1.0));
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

/// Right-hand parts of a row (badge, spinner + %, note), right-aligned at
/// `right`. Returns the new right edge for the label.
pub fn paint_right(c: &mut Canvas, ind: &Indicator, right: i32, y: i32, rh: i32, selected: bool) -> i32 {
    let sk = skin::cur();
    let small = skin::font(skin::Font::Small);
    let font = skin::font(skin::Font::Normal);
    let mut x = right;
    let cy = y + rh / 2;
    let dark = rgb(0x0C, 0x14, 0x04);
    if let Some(b) = &ind.badge {
        let tw = lime_ui::measure(b, small).0;
        let h = px(14.0);
        let bw = (tw + px(10.0)).max(h + px(2.0));
        let bx = x - bw;
        let (fill, ink) = if ind.badge_active {
            (skin::mix(sk.accent, sk.accent_lo, 0.35), dark)
        } else if selected {
            (skin::mix(sk.sel_text, sk.list_bg, 0.72), sk.sel_text)
        } else {
            (skin::mix(sk.dim, sk.list_bg, 0.55), sk.row_text)
        };
        c.rrect(bx as f32, (cy - h / 2) as f32, bw as f32, h as f32, h as f32 / 2.0, Fill::Solid(fill), None);
        let mut r = Rect::new(bx, cy - h / 2, bx + bw, cy + h / 2 + 1);
        c.text(b, &mut r, ink, small, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        x = bx - px(5.0);
    }
    // The lime "found" count.
    if let Some(b) = &ind.found {
        let tw = lime_ui::measure(b, small).0;
        let h = px(14.0);
        let bw = (tw + px(10.0)).max(h + px(2.0));
        let bx = x - bw;
        c.rrect(bx as f32, (cy - h / 2) as f32, bw as f32, h as f32, h as f32 / 2.0, Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
        let mut r = Rect::new(bx, cy - h / 2, bx + bw, cy + h / 2 + 1);
        c.text(b, &mut r, dark, small, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        x = bx - px(5.0);
    }
    if let Some(p) = ind.pct {
        let s = format!("{p}%");
        let tw = lime_ui::measure(&s, small).0;
        let mut r = Rect::new(x - tw, y, x, y + rh);
        c.text(&s, &mut r, if selected { sk.sel_text } else { sk.dim }, small, dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
        x -= tw + px(4.0);
    }
    if ind.spin {
        let k = px(1.0) as f32;
        let (sx, sy) = ((x - px(6.0)) as f32, cy as f32);
        let phase = PHASE.with(|p| p.get());
        let base = if selected { sk.sel_text } else { sk.accent };
        for i in 0..8u32 {
            let a = i as f32 * std::f32::consts::TAU / 8.0;
            let age = (phase.wrapping_sub(i)) % 8;
            let alpha = 1.0 - age as f32 / 8.0 * 0.85;
            let (dx, dy) = (a.cos() * 4.3 * k, a.sin() * 4.3 * k);
            let d = 1.5 * k;
            c.ellipse_a(sx + dx - d, sy + dy - d, 2.0 * d, 2.0 * d, Fill::A(argb(base, alpha)), None);
        }
        x -= px(16.0);
    }
    if let Some(n) = &ind.note {
        let tw = lime_ui::measure(n, font).0;
        let mut r = Rect::new(x - tw, y, x, y + rh);
        c.text(n, &mut r, if selected { sk.sel_text } else { sk.dim }, font, dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
        x -= tw + px(6.0);
    }
    x
}

// --------------------------------------------------------------- icons --

/// Ink for the glyph on a bright disc.
const ICON_INK: COLORREF = rgb(0x0A, 0x14, 0x04);

fn icon_disc(g: &mut Canvas, x: f32, y: f32, d: f32, c: COLORREF) {
    let hi = skin::mix(c, rgb(255, 255, 255), 0.28);
    let lo = skin::mix(c, rgb(0, 0, 0), 0.3);
    g.ellipse(x, y, d, d, Fill::Vertical(hi, lo), None);
}

/// Done / checked: the lime disc with a check mark.
pub fn icon_check(g: &mut Canvas, x: f32, y: f32, d: f32) {
    let sk = skin::cur();
    g.ellipse(x, y, d, d, Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 7.0 * u, y + 13.5 * u, x + 11.5 * u, y + 18.0 * u, w, ICON_INK);
    g.line(x + 11.5 * u, y + 18.0 * u, x + 19.5 * u, y + 8.5 * u, w, ICON_INK);
}

/// Downloading / arriving: a teal disc with a down arrow.
pub fn icon_download(g: &mut Canvas, x: f32, y: f32, d: f32) {
    let teal = skin::mix(rgb(0x2E, 0xC4, 0xB6), skin::cur().accent, 0.15);
    icon_disc(g, x, y, d, teal);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 13.0 * u, y + 6.5 * u, x + 13.0 * u, y + 15.0 * u, w, ICON_INK);
    g.poly(&[(x + 7.5 * u, y + 12.5 * u), (x + 18.5 * u, y + 12.5 * u), (x + 13.0 * u, y + 19.5 * u)], ICON_INK);
}

/// Needs a look: an amber disc with "!" (kept despite a problem).
pub fn icon_warn(g: &mut Canvas, x: f32, y: f32, d: f32) {
    icon_disc(g, x, y, d, AMBER);
    let u = d / 26.0;
    let w = (2.8 * u).max(1.4 * px(1.0) as f32);
    g.line(x + 13.0 * u, y + 6.5 * u, x + 13.0 * u, y + 14.5 * u, w, ICON_INK);
    g.ellipse(x + 13.0 * u - w * 0.6, y + 18.5 * u - w * 0.6, w * 1.2, w * 1.2, Fill::Solid(ICON_INK), None);
}

/// Failed / rejected: a red disc with a cross.
pub fn icon_failed(g: &mut Canvas, x: f32, y: f32, d: f32) {
    icon_disc(g, x, y, d, RED);
    let u = d / 26.0;
    let w = (2.6 * u).max(1.4 * px(1.0) as f32);
    let ink = rgb(0x24, 0x06, 0x04);
    g.line(x + 8.5 * u, y + 8.5 * u, x + 17.5 * u, y + 17.5 * u, w, ink);
    g.line(x + 17.5 * u, y + 8.5 * u, x + 8.5 * u, y + 17.5 * u, w, ink);
}

/// Waiting / not started: a hollow dim ring.
pub fn icon_wait(g: &mut Canvas, x: f32, y: f32, d: f32) {
    let sk = skin::cur();
    let w = (2.2 * d / 26.0).max(1.2 * px(1.0) as f32);
    g.ring(x + w / 2.0 + 0.5, y + w / 2.0 + 0.5, d - w - 1.0, d - w - 1.0, w, skin::mix(sk.dim, sk.row_text, 0.25));
}

/// Busy (checking): a teal ring with a filled core.
pub fn icon_busy(g: &mut Canvas, x: f32, y: f32, d: f32) {
    let teal = skin::mix(rgb(0x2E, 0xC4, 0xB6), skin::cur().accent, 0.15);
    let w = (2.2 * d / 26.0).max(1.2 * px(1.0) as f32);
    g.ring(x + w / 2.0 + 0.5, y + w / 2.0 + 0.5, d - w - 1.0, d - w - 1.0, w, teal);
    let c = d * 0.3;
    g.ellipse(x + (d - c) / 2.0, y + (d - c) / 2.0, c, c, Fill::Solid(teal), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badges_and_library_dot() {
        assert_eq!(count_badge(0), None);
        assert_eq!(count_badge(7).as_deref(), Some("7"));
        assert_eq!(count_badge(1200).as_deref(), Some("999+"));
        assert!(library_indicator(None, false).is_none());
        let i = library_indicator(Some((3, "Downloads".into())), false).unwrap();
        assert_eq!((i.dot, i.tip.as_str()), (Some(Dot::Busy), "Importing 3 songs from Downloads\u{2026}"));
        assert!(i.animated());
    }
}
