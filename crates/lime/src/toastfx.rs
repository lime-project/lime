//! toastfx: the host every notification popup lives in (the import toast,
//! the Soulseek "Downloaded" prompt).
//!
//! Placement: bottom-right of the content area, 12 px above the status bar,
//! stacked upwards in the order they appeared; they follow the main window
//! when it moves or resizes and never reach into the status bar (or the
//! transport when the skin puts it at the bottom).
//!
//! Motion: appearing slides up 12 px, fades in and grows from 97 % over
//! 180 ms (ease-out); leaving fades out and drops 8 px over 140 ms; the
//! others glide into place. All of it is off when Windows' "Show animations
//! in Windows" (client-area animations) is off.
//!
//! Drawing: the owner's paint function draws the opaque body into a DIB;
//! this module cuts anti-aliased round corners, adds a soft shadow and
//! hands the result to `UpdateLayeredWindow` (per-pixel alpha, no flicker).
//! A frame timer runs only while something moves; idle costs nothing.

use crate::win::{px, ui};
use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Paints a popup's opaque body into `dc` (client rect `0, 0, w, h`).
pub type Paint = unsafe fn(HDC, RECT);

const IN_MS: f32 = 180.0;
const OUT_MS: f32 = 140.0;
const MOVE_MS: f32 = 200.0;
/// Slide distances (unscaled px).
const RISE: f32 = 12.0;
const DROP: f32 = 8.0;
const SCALE0: f32 = 0.97;
/// Gap between stacked popups and the margin above the status bar.
const GAP: f32 = 8.0;
const MARGIN: f32 = 12.0;
/// Body corner radius (matches the body's own rounded rectangle).
const RADIUS: f32 = 7.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    In,
    Shown,
    Out,
}

/// A 32-bpp top-down DIB selected into a memory DC.
struct Surf {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Surf {
    unsafe fn new(w: i32, h: i32) -> Surf {
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w.max(1);
        bi.bmiHeader.biHeight = -h.max(1);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dc = CreateCompatibleDC(null_mut());
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(dc, bmp as HGDIOBJ);
        Surf { dc, bmp, old, bits: bits as *mut u32, w: w.max(1), h: h.max(1) }
    }

    fn pixels(&mut self) -> &mut [u32] {
        if self.bits.is_null() {
            return &mut [];
        }
        // SAFETY: the DIB section holds w * h pixels for as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Surf {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp as HGDIOBJ);
            DeleteDC(self.dc);
        }
    }
}

struct Entry {
    h: HWND,
    paint: Paint,
    w: i32,
    ht: i32,
    phase: Phase,
    t0: Instant,
    /// The body as painted (opaque BGRX, w * ht).
    body: Vec<u32>,
    /// Body + shadow with per-pixel alpha, (w + 2s) x (ht + 2s).
    layer: Surf,
    /// Scale the layer was composed at.
    layer_scale: f32,
    /// Distance of the popup's bottom above the anchor (stacking), px.
    off: f32,
    glide: Option<(f32, f32, Instant)>,
}

thread_local! {
    static ST: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static TIMER: Cell<usize> = const { Cell::new(0) };
    /// Debug/screenshots: freeze every animation at this progress (0..1).
    static FREEZE: Cell<Option<f32>> = const { Cell::new(None) };
}

/// Windows' "Show animations in Windows" (SPI_GETCLIENTAREAANIMATION).
pub fn animations_on() -> bool {
    if FREEZE.with(|f| f.get()).is_some() {
        return true;
    }
    let mut on: i32 = 1;
    let ok = unsafe { SystemParametersInfoW(0x1042 /* SPI_GETCLIENTAREAANIMATION */, 0, &mut on as *mut i32 as *mut _, 0) };
    ok == 0 || on != 0
}

/// Debug (`toast-freeze:0.4`): hold animations at a fixed progress.
pub fn freeze(p: Option<f32>) {
    FREEZE.with(|f| f.set(p.map(|p| p.clamp(0.0, 1.0))));
    frame();
}

fn shadow() -> i32 {
    px(10.0)
}

fn ease_out(p: f32) -> f32 {
    1.0 - (1.0 - p).powi(3)
}

fn ease_in(p: f32) -> f32 {
    p * p
}

fn progress(t0: Instant, now: Instant, ms: f32) -> f32 {
    if let Some(p) = FREEZE.with(|f| f.get()) {
        return p;
    }
    (now.saturating_duration_since(t0).as_secs_f32() * 1000.0 / ms).clamp(0.0, 1.0)
}

/// Show (or refresh) popup `h` with a `w` x `ht` body drawn by `paint`.
pub fn show(h: HWND, paint: Paint, w: i32, ht: i32) {
    let anim = animations_on();
    let now = Instant::now();
    let fresh = ST.with(|v| {
        let mut v = v.borrow_mut();
        let s = shadow();
        match v.iter_mut().find(|e| e.h == h) {
            Some(e) => {
                e.paint = paint;
                if e.w != w || e.ht != ht {
                    e.w = w;
                    e.ht = ht;
                    e.layer = unsafe { Surf::new(w + 2 * s, ht + 2 * s) };
                }
                if e.phase == Phase::Out {
                    // Turn around from where the fade-out is.
                    let a = 1.0 - ease_in(progress(e.t0, now, OUT_MS));
                    e.phase = if anim { Phase::In } else { Phase::Shown };
                    let p = 1.0 - (1.0 - a).max(0.0).cbrt();
                    e.t0 = now - Duration::from_secs_f32(p * IN_MS / 1000.0);
                }
                anim
            }
            None => {
                v.push(Entry {
                    h,
                    paint,
                    w,
                    ht,
                    phase: if anim { Phase::In } else { Phase::Shown },
                    t0: now,
                    body: Vec::new(),
                    layer: unsafe { Surf::new(w + 2 * s, ht + 2 * s) },
                    layer_scale: 0.0,
                    off: -1.0,
                    glide: None,
                });
                true
            }
        }
    });
    restack(anim);
    redraw(h);
    unsafe {
        if IsWindowVisible(h) == 0 {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
    }
    if fresh && anim {
        ensure_timer();
    }
}

/// Fade popup `h` out (or hide it at once without animations).
pub fn hide(h: HWND) {
    let anim = animations_on();
    let now = Instant::now();
    let known = ST.with(|v| {
        let mut v = v.borrow_mut();
        let Some(i) = v.iter().position(|e| e.h == h) else { return false };
        if !anim {
            v.remove(i);
            return true;
        }
        let e = &mut v[i];
        if e.phase != Phase::Out {
            let a = match e.phase {
                Phase::In => ease_out(progress(e.t0, now, IN_MS)),
                _ => 1.0,
            };
            e.phase = Phase::Out;
            // Start the fade from the current opacity.
            let p = (1.0 - a).sqrt();
            e.t0 = now - Duration::from_secs_f32(p * OUT_MS / 1000.0);
        }
        true
    });
    if !anim || !known {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
    restack(anim);
    if anim && known {
        ensure_timer();
    } else {
        frame();
    }
}

/// Repaint popup `h` (hover, new text).
pub fn redraw(h: HWND) {
    ST.with(|v| {
        let mut v = v.borrow_mut();
        let Some(e) = v.iter_mut().find(|e| e.h == h) else { return };
        unsafe {
            let mut tmp = Surf::new(e.w, e.ht);
            (e.paint)(tmp.dc, RECT { left: 0, top: 0, right: e.w, bottom: e.ht });
            GdiFlush();
            e.body = tmp.pixels().to_vec();
        }
        e.layer_scale = 0.0;
    });
    frame();
}

/// Skin switched: re-render every popup's body (and shadow) in the new skin.
pub fn redraw_all() {
    let hs: Vec<HWND> = ST.with(|v| v.borrow().iter().map(|e| e.h).collect());
    for h in hs {
        redraw(h);
    }
}

/// The main window moved or resized: follow it.
pub fn reposition() {
    restack(false);
    frame();
}

/// Mouse position in body coordinates (the window has a shadow margin).
pub fn body_xy(lp: LPARAM) -> (i32, i32) {
    let s = shadow();
    ((lp & 0xFFFF) as i16 as i32 - s, ((lp >> 16) & 0xFFFF) as i16 as i32 - s)
}

/// WM_NCHITTEST: the shadow lets clicks through to the window below.
pub fn hit_test(h: HWND, lp: LPARAM) -> LRESULT {
    let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
    unsafe { ScreenToClient(h, &mut pt) };
    let s = shadow();
    let inside = ST.with(|v| v.borrow().iter().find(|e| e.h == h).is_some_and(|e| pt.x >= s && pt.y >= s && pt.x < s + e.w && pt.y < s + e.ht));
    if inside {
        HTCLIENT as LRESULT
    } else {
        HTTRANSPARENT as LRESULT
    }
}

/// Stack targets: popups that stay, bottom up in the order they came.
fn restack(anim: bool) {
    let gap = px(GAP) as f32;
    let now = Instant::now();
    ST.with(|v| {
        let mut acc = 0.0;
        for e in v.borrow_mut().iter_mut() {
            if e.phase == Phase::Out {
                continue;
            }
            let target = acc;
            acc += e.ht as f32 + gap;
            let cur_target = e.glide.map(|g| g.1).unwrap_or(e.off);
            if e.off < 0.0 || !anim {
                e.off = target;
                e.glide = None;
            } else if (cur_target - target).abs() > 0.5 {
                e.glide = Some((e.off, target, now));
            }
        }
    });
}

fn ensure_timer() {
    if TIMER.with(|t| t.get()) == 0 {
        let id = unsafe { SetTimer(null_mut(), 0, 15, Some(tick)) };
        TIMER.with(|t| t.set(id));
    }
}

fn stop_timer() {
    let id = TIMER.with(|t| t.replace(0));
    if id != 0 {
        unsafe { KillTimer(null_mut(), id) };
    }
}

unsafe extern "system" fn tick(_: HWND, _: u32, _: usize, _: u32) {
    frame();
}

/// The anchor (screen): bottom-right corner the stack grows up from.
fn anchor() -> Option<POINT> {
    let main = ui(|u| u.main);
    unsafe {
        if main.is_null() || IsIconic(main) != 0 {
            return None;
        }
        let f = crate::skin::frame();
        let mut pt = POINT { x: f.w - px(MARGIN), y: f.bot_top - px(MARGIN) };
        ClientToScreen(main, &mut pt);
        Some(pt)
    }
}

/// Advance every popup one frame and push it to the screen.
fn frame() {
    let now = Instant::now();
    let base = anchor();
    let k = px(1.0) as f32;
    let frozen = FREEZE.with(|f| f.get()).is_some();
    let mut busy = false;
    let mut gone = Vec::new();
    ST.with(|v| {
        let mut v = v.borrow_mut();
        for e in v.iter_mut() {
            let (alpha, dy, scale) = match e.phase {
                Phase::In => {
                    let p = progress(e.t0, now, IN_MS);
                    let q = ease_out(p);
                    if p >= 1.0 && !frozen {
                        e.phase = Phase::Shown;
                    } else {
                        busy = true;
                    }
                    (q, RISE * k * (1.0 - q), SCALE0 + (1.0 - SCALE0) * q)
                }
                Phase::Shown => (1.0, 0.0, 1.0),
                Phase::Out => {
                    let p = progress(e.t0, now, OUT_MS);
                    let q = ease_in(p);
                    if p >= 1.0 && !frozen {
                        gone.push(e.h);
                        continue;
                    }
                    busy = true;
                    (1.0 - q, DROP * k * q, 1.0)
                }
            };
            if let Some((from, to, t0)) = e.glide {
                let p = progress(t0, now, MOVE_MS);
                e.off = from + (to - from) * ease_out(p);
                if p >= 1.0 && !frozen {
                    e.off = to;
                    e.glide = None;
                } else {
                    busy = true;
                }
            }
            if (e.layer_scale - scale).abs() > 0.0005 {
                compose(e, scale);
            }
            if let Some(b) = base {
                unsafe { push(e, b, alpha, dy) };
            }
        }
        v.retain(|e| !gone.contains(&e.h));
    });
    for h in gone {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
    if !busy || frozen {
        stop_timer();
    }
}

unsafe fn push(e: &Entry, base: POINT, alpha: f32, dy: f32) {
    let s = shadow();
    let pt = POINT { x: base.x - e.w - s, y: base.y - e.off.round() as i32 - e.ht - s + dy.round() as i32 };
    let size = SIZE { cx: e.layer.w, cy: e.layer.h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
    UpdateLayeredWindow(e.h, null_mut(), &pt, &size, e.layer.dc, &src, 0, &blend, ULW_ALPHA);
}

/// Signed distance from (x, y) to a `w` x `h` rounded rectangle at the
/// origin with corner radius `r` (negative inside).
fn sd_rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let qx = (x - w / 2.0).abs() - (w / 2.0 - r);
    let qy = (y - h / 2.0).abs() - (h / 2.0 - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Body + round corners + shadow into the layer, scaled about the centre.
fn compose(e: &mut Entry, scale: f32) {
    e.layer_scale = scale;
    let s = shadow() as f32;
    let k = px(1.0) as f32;
    let (bw, bh) = (e.w as f32, e.ht as f32);
    let (iw, ih) = (e.w as usize, e.ht as usize);
    let r = RADIUS * k;
    // Flat skins: no drop shadow, just the body.
    let (sdy, blur, max_a) = (2.5 * k, 9.0 * k, if crate::skin::is_flat() { 0.0f32 } else { 0.5 });
    let (lw, lh) = (e.layer.w as usize, e.layer.h as usize);
    let body = std::mem::take(&mut e.body);
    let px_ = e.layer.pixels();
    if px_.len() < lw * lh {
        e.body = body;
        return;
    }
    let sample = |x: f32, y: f32| -> (f32, f32, f32) {
        if body.len() < iw * ih || iw == 0 || ih == 0 {
            return (0.0, 0.0, 0.0);
        }
        let x = x.clamp(0.0, (iw - 1) as f32);
        let y = y.clamp(0.0, (ih - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(iw - 1), (y0 + 1).min(ih - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let ch = |p: u32, sh: u32| ((p >> sh) & 0xFF) as f32;
        let mut out = [0.0f32; 3];
        for (i, sh) in [16u32, 8, 0].iter().enumerate() {
            let a = ch(body[y0 * iw + x0], *sh) * (1.0 - fx) + ch(body[y0 * iw + x1], *sh) * fx;
            let b = ch(body[y1 * iw + x0], *sh) * (1.0 - fx) + ch(body[y1 * iw + x1], *sh) * fx;
            out[i] = a * (1.0 - fy) + b * fy;
        }
        (out[0], out[1], out[2])
    };
    let exact = (scale - 1.0).abs() < 0.0005;
    for y in 0..lh {
        for x in 0..lw {
            // Output pixel centre in body coordinates.
            let qx = (x as f32 + 0.5 - s - bw / 2.0) / scale + bw / 2.0;
            let qy = (y as f32 + 0.5 - s - bh / 2.0) / scale + bh / 2.0;
            let d = sd_rrect(qx, qy, bw, bh, r) * scale;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let ds = sd_rrect(qx, qy - sdy / scale, bw, bh, r) * scale;
            let sa = if ds <= 0.0 {
                max_a
            } else {
                let t = (1.0 - ds / blur).max(0.0);
                max_a * t * t
            };
            let a = cov + (1.0 - cov) * sa;
            let (cr, cg, cb) = if cov <= 0.0 {
                (0.0, 0.0, 0.0)
            } else if exact {
                let (bx, by) = (x as isize - s as isize, y as isize - s as isize);
                if bx >= 0 && by >= 0 && (bx as usize) < iw && (by as usize) < ih && body.len() >= iw * ih {
                    let p = body[by as usize * iw + bx as usize];
                    (((p >> 16) & 0xFF) as f32, ((p >> 8) & 0xFF) as f32, (p & 0xFF) as f32)
                } else {
                    (0.0, 0.0, 0.0)
                }
            } else {
                sample(qx - 0.5, qy - 0.5)
            };
            let a8 = (a * 255.0).round() as u32;
            let pr = (cr * cov).round() as u32;
            let pg = (cg * cov).round() as u32;
            let pb = (cb * cov).round() as u32;
            px_[y * lw + x] = (a8 << 24) | (pr.min(a8) << 16) | (pg.min(a8) << 8) | pb.min(a8);
        }
    }
    e.body = body;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_distance() {
        // Centre is inside, edges are zero, corners are rounded.
        assert!(sd_rrect(50.0, 20.0, 100.0, 40.0, 7.0) < -19.0);
        assert!(sd_rrect(0.0, 20.0, 100.0, 40.0, 7.0).abs() < 0.001);
        assert!(sd_rrect(50.0, 40.0, 100.0, 40.0, 7.0).abs() < 0.001);
        // The very corner lies outside the rounded edge.
        assert!(sd_rrect(0.0, 0.0, 100.0, 40.0, 7.0) > 2.0);
    }

    #[test]
    fn easing_ends() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
        assert_eq!(ease_in(1.0), 1.0);
    }
}
