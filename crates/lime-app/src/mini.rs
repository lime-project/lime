//! Mini player: a small compact window (View > Mini Player, Cmd+M) that
//! replaces the main window while shown.
//!
//! * Its own glossy black frame with rounded corners (a transparent
//!   window; macOS adds the system shadow, elsewhere it is drawn),
//!   draggable anywhere on the chrome; optionally always on top.
//! * LCD with a seven-segment time (click: elapsed / remaining), a scrolling
//!   marquee title and kbps / kHz / stereo indicators.
//! * Real-time visualizer from the playback engine's sample tap: segmented
//!   LCD spectrum bars with falling peak caps (click: oscilloscope); the
//!   analysis lives in [`crate::viz`].
//! * Cover thumbnail, transport buttons, seek and volume.
//!
//! Position, always-on-top and the visualizer mode persist in
//! `miniplayer.json` next to the settings. Ported from the Win32 build's
//! miniplayer.rs.
//!
//! Debug: `--mini` opens the mini player at start-up, `LIME_VIS_SYNTH=1`
//! feeds the visualizer a synthetic test signal.

use crate::app;
use crate::skin::{self, BtnState, Font, Glyph, Skin, COLORREF, RECT};
use crate::ui;
use crate::viz::{Analyzer, FFT_N};
use lime_audio::SampleTap;
use lime_ui::{argb, ca, dt, ka, px, rgb, vk, wa, Button, Canvas, Event, Fill, Mods, Panel, PanelId, WinId, WindowDesc, WindowHandler};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

const TIMER_FRAME: u32 = 1;
/// Frame interval of the visualizer and marquee (ms).
const FRAME_MS: u32 = 33;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Pin,
    Main,
    Close,
    Prev,
    Play,
    Stop,
    Next,
    Seek,
    Volume,
    Vis,
    Time,
}

/// Body size (logical pixels).
const BODY_W: f32 = 400.0;
const BODY_H: f32 = 140.0;

/// Shadow margin around the body (logical): macOS draws the window shadow.
fn margin() -> f32 {
    if cfg!(target_os = "macos") {
        0.0
    } else {
        10.0
    }
}

/// Window layout in device px (window coordinates, shadow margin included).
struct Lay {
    k: f32,
    body: RECT,
    pin: RECT,
    main: RECT,
    close: RECT,
    cover: RECT,
    lcd: RECT,
    time: RECT,
    vis: RECT,
    marquee: RECT,
    info: RECT,
    seek: RECT,
    prev: RECT,
    play: RECT,
    stop: RECT,
    next: RECT,
    spk: RECT,
    vol: RECT,
}

fn lay() -> Lay {
    let k = px(1.0) as f32;
    let s = |v: f32| (v * k).round() as i32;
    let m = s(margin());
    let r = |x: f32, y: f32, w_: f32, h_: f32| RECT::new(m + s(x), m + s(y), m + s(x + w_), m + s(y + h_));
    let (bw, bh) = (BODY_W, BODY_H);
    let lcd = r(86.0, 21.0, 305.0, 74.0);
    let l = |x: f32, y: f32, w_: f32, h_: f32| RECT::new(lcd.left + s(x), lcd.top + s(y), lcd.left + s(x + w_), lcd.top + s(y + h_));
    let lw = 305.0;
    Lay {
        k,
        body: r(0.0, 0.0, bw, bh),
        pin: r(bw - 52.0, 3.0, 14.0, 14.0),
        main: r(bw - 36.0, 3.0, 14.0, 14.0),
        close: r(bw - 20.0, 3.0, 14.0, 14.0),
        cover: r(9.0, 22.0, 70.0, 70.0),
        lcd,
        time: l(10.0, 9.0, 92.0, 26.0),
        vis: l(110.0, 9.0, lw - 121.0, 34.0),
        marquee: l(11.0, 45.0, lw - 22.0, 14.0),
        info: l(11.0, 59.0, lw - 22.0, 11.0),
        seek: r(9.0, 102.0, bw - 18.0, 7.0),
        prev: r(9.0, 114.0, 22.0, 22.0),
        play: r(35.0, 112.0, 26.0, 26.0),
        stop: r(65.0, 114.0, 22.0, 22.0),
        next: r(91.0, 114.0, 22.0, 22.0),
        spk: r(bw - 142.0, 118.0, 14.0, 14.0),
        vol: r(bw - 122.0, 122.0, 113.0, 6.0),
    }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn part_at(l: &Lay, x: i32, y: i32) -> Option<Part> {
    let grow = |r: RECT, d: i32| RECT::new(r.left - d, r.top - d, r.right + d, r.bottom + d);
    let d = (4.0 * l.k) as i32;
    [
        (l.pin, Part::Pin),
        (l.main, Part::Main),
        (l.close, Part::Close),
        (l.prev, Part::Prev),
        (l.play, Part::Play),
        (l.stop, Part::Stop),
        (l.next, Part::Next),
        (grow(l.seek, d), Part::Seek),
        (grow(l.vol, d), Part::Volume),
        (l.vis, Part::Vis),
        (l.time, Part::Time),
    ]
    .into_iter()
    .find(|(r, _)| inside(r, x, y))
    .map(|(_, p)| p)
}

// ---------------------------------------------------------------- state ---

#[derive(Default, Clone, Copy, PartialEq)]
struct Prefs {
    /// Window top-left (logical screen pixels).
    pos: Option<(f64, f64)>,
    topmost: bool,
    scope: bool,
}

struct St {
    win: Option<WinId>,
    panel: Option<PanelId>,
    prefs: Prefs,
    hot: Option<Part>,
    down: Option<Part>,
    remaining: bool,
    seek_drag: Option<f32>,
    marquee_x: f32,
    marquee_key: String,
    last_frame: Instant,
    vis: Analyzer,
    tap: Option<Arc<SampleTap>>,
    synth: bool,
    cur_id: Option<i64>,
    info: (Option<u32>, Option<u32>, Option<u8>),
    /// Visualizer colours (cover blended with the skin accent) and the
    /// cover image they were made for.
    viz: VizPal,
    viz_for: Option<(Option<i64>, bool, u32)>,
}

impl Default for St {
    fn default() -> Self {
        St {
            win: None,
            panel: None,
            prefs: Prefs::default(),
            hot: None,
            down: None,
            remaining: false,
            seek_drag: None,
            marquee_x: 0.0,
            marquee_key: String::new(),
            last_frame: Instant::now(),
            vis: Analyzer::new(),
            tap: None,
            synth: std::env::var_os("LIME_VIS_SYNTH").is_some(),
            cur_id: None,
            info: (None, None, None),
            viz: VizPal::new(None),
            viz_for: None,
        }
    }
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

fn prefs_path() -> std::path::PathBuf {
    crate::settings::Settings::dir().join("miniplayer.json")
}

fn load_prefs() -> Prefs {
    let v = std::fs::read_to_string(prefs_path()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let Some(v) = v else { return Prefs::default() };
    let pos = match (v.get("x").and_then(|x| x.as_f64()), v.get("y").and_then(|x| x.as_f64())) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    Prefs { pos, topmost: v.get("topmost").and_then(|b| b.as_bool()).unwrap_or(false), scope: v.get("scope").and_then(|b| b.as_bool()).unwrap_or(false) }
}

fn save_prefs() {
    let Some(p) = with(|s| s.prefs) else { return };
    let mut v = serde_json::json!({ "topmost": p.topmost, "scope": p.scope });
    if let Some((x, y)) = p.pos {
        v["x"] = x.into();
        v["y"] = y.into();
    }
    let _ = std::fs::create_dir_all(crate::settings::Settings::dir());
    let _ = std::fs::write(prefs_path(), v.to_string());
}

// ------------------------------------------------------------ public API ---

/// The mini player is showing (and the main window hidden).
pub fn shown() -> bool {
    with(|s| s.win).flatten().is_some_and(lime_ui::is_window_visible)
}

/// Switch between the main window and the mini player.
pub fn toggle() {
    if shown() {
        show_main();
    } else {
        show_mini();
    }
}

/// Mini player settings for the menu checkmarks: (always on top, scope).
pub fn prefs() -> (bool, bool) {
    with(|s| (s.prefs.topmost, s.prefs.scope)).unwrap_or((false, false))
}

fn create() -> WinId {
    let p = with(|s| {
        s.prefs = load_prefs();
        s.prefs
    })
    .unwrap_or_default();
    let m = margin() as f64;
    let pos = p.pos.or_else(|| ui::win().and_then(lime_ui::window_position).map(|(x, y)| (x + 40.0, y + 40.0)));
    let (w, h) = (BODY_W as f64 + 2.0 * m, BODY_H as f64 + 2.0 * m);
    let win = lime_ui::create_window(WindowDesc {
        title: "Lime".into(),
        width: w,
        height: h,
        min_width: w,
        min_height: h,
        decorations: false,
        resizable: false,
        background: 0,
        custom_frame: false,
        transparent: true,
        always_on_top: p.topmost,
        position: pos,
        hidden: true,
        dialog: false,
    });
    let panel = lime_ui::add_panel(win, Rc::new(RefCell::new(MiniPanel)));
    lime_ui::set_handler(win, Rc::new(RefCell::new(MiniWin { panel })));
    with(|s| {
        s.win = Some(win);
        s.panel = Some(panel);
    });
    win
}

fn show_mini() {
    let win = with(|s| s.win).flatten().unwrap_or_else(create);
    with(|s| s.last_frame = Instant::now());
    lime_ui::set_window_visible(win, true);
    if let Some(p) = with(|s| s.panel).flatten() {
        lime_ui::set_timer(p, TIMER_FRAME, FRAME_MS);
        lime_ui::set_focus(p);
        lime_ui::invalidate(p);
    }
    if let Some(main) = ui::win() {
        lime_ui::set_window_visible(main, false);
    }
    #[cfg(target_os = "macos")]
    crate::menu::refresh_checks();
}

fn show_main() {
    if let Some(main) = ui::win() {
        lime_ui::set_window_visible(main, true);
    }
    let (win, panel) = with(|s| (s.win, s.panel)).unwrap_or((None, None));
    if let Some(w) = win {
        remember_pos(w);
        lime_ui::set_window_visible(w, false);
    }
    if let Some(p) = panel {
        lime_ui::kill_timer(p, TIMER_FRAME);
    }
    save_prefs();
    #[cfg(target_os = "macos")]
    crate::menu::refresh_checks();
}

fn remember_pos(win: WinId) {
    if let Some(p) = lime_ui::window_position(win) {
        with(|s| s.prefs.pos = Some(p));
    }
}

/// Save the position (quitting while the mini player shows).
pub fn shutdown() {
    if let Some(w) = with(|s| s.win).flatten() {
        if lime_ui::is_window_visible(w) {
            remember_pos(w);
        }
        save_prefs();
    }
}

pub fn set_topmost(on: bool) {
    let win = with(|s| {
        s.prefs.topmost = on;
        s.win
    })
    .flatten();
    if let Some(w) = win {
        lime_ui::set_always_on_top(w, on);
    }
    save_prefs();
    #[cfg(target_os = "macos")]
    crate::menu::refresh_checks();
}

pub fn set_scope(on: bool) {
    with(|s| s.prefs.scope = on);
    save_prefs();
    #[cfg(target_os = "macos")]
    crate::menu::refresh_checks();
}

// ----------------------------------------------------------- visualizer ---

type Rgb = (f32, f32, f32);

/// Visualizer colours: a height ramp from the cover colour (deep) through
/// the skin accent to its light end, unlit LCD segments, peak caps.
#[derive(Clone, Copy)]
struct VizPal {
    stops: [(f32, Rgb); 4],
    ghost: Rgb,
    peak: Rgb,
    peak_glow: Rgb,
    axis: Rgb,
}

impl VizPal {
    /// `cover` = the most vivid colour of the cover (0..1 RGB), if any.
    fn new(cover: Option<[f32; 3]>) -> VizPal {
        let sk = skin::cur();
        let c = |c: COLORREF| ((c & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, ((c >> 16) & 0xFF) as f32);
        let mix = |a: Rgb, b: Rgb, t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t);
        let (acc, hi, lo) = (c(sk.accent), c(sk.accent_hi), c(sk.accent_lo));
        let (deep, mid_) = match cover {
            Some(v) => {
                let cv = (v[0] * 255.0, v[1] * 255.0, v[2] * 255.0);
                (mix(lo, (cv.0 * 0.7, cv.1 * 0.7, cv.2 * 0.7), 0.55), mix(acc, cv, 0.35))
            }
            None => (mix(lo, c(sk.tint), 0.35), acc),
        };
        VizPal { stops: [(0.0, deep), (0.55, mid_), (0.85, mix(acc, hi, 0.5)), (1.0, hi)], ghost: c(sk.lcd_ghost), peak: mix(hi, (255.0, 255.0, 255.0), 0.35), peak_glow: acc, axis: c(sk.lcd_glow) }
    }

    /// Colour at height `t` (0 bottom .. 1 top).
    fn ramp(&self, t: f32) -> Rgb {
        let stops = &self.stops;
        for w_ in stops.windows(2) {
            let ((a, ca_), (b, cb)) = (w_[0], w_[1]);
            if t <= b {
                let f = ((t - a) / (b - a)).clamp(0.0, 1.0);
                return (ca_.0 + (cb.0 - ca_.0) * f, ca_.1 + (cb.1 - ca_.1) * f, ca_.2 + (cb.2 - ca_.2) * f);
            }
        }
        stops[3].1
    }
}

/// ARGB of a 0..255 colour with alpha 0..1.
fn col(c: Rgb, a: f32) -> u32 {
    let b = |x: f32| x.round().clamp(0.0, 255.0) as u8;
    ca(rgb(b(c.0), b(c.1), b(c.2)), (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn draw_spectrum(c: &mut Canvas, r: &RECT, v: &Analyzer, k: f32, pal: &VizPal) {
    let (bw, gap) = ((3.0 * k).round().max(2.0) as i32, (1.0 * k).round().max(1.0) as i32);
    let seg = (2.0 * k).round().max(2.0) as i32;
    let sgap = (1.0 * k).round().max(1.0) as i32;
    let h = r.height();
    for (i, (&bar, &(pk, _, _))) in v.bars.iter().zip(v.peaks.iter()).enumerate() {
        let x0 = r.left + i as i32 * (bw + gap);
        if x0 + bw > r.right {
            break;
        }
        let lit = (bar * h as f32).round() as i32;
        let mut y = r.bottom - seg;
        while y >= r.top {
            let from_bottom = r.bottom - y;
            let on = from_bottom <= lit + seg / 2 && lit > 0;
            let t = from_bottom as f32 / h as f32;
            let fill = if on { col(pal.ramp(t), 1.0) } else { col(pal.ghost, 0.55) };
            c.rect(x0 as f32, y as f32, bw as f32, seg as f32, Fill::A(fill));
            y -= seg + sgap;
        }
        // Peak cap.
        if pk > 0.02 {
            let py = ((r.bottom as f32 - pk * h as f32).round() as i32 - 1).clamp(r.top, r.bottom - 1);
            c.rect(x0 as f32, py as f32, bw as f32, 1.0, Fill::A(col(pal.peak, 0.95)));
            if py > r.top {
                c.rect(x0 as f32, (py - 1) as f32, bw as f32, 1.0, Fill::A(col(pal.peak_glow, 0.35)));
            }
        }
    }
}

fn draw_scope(c: &mut Canvas, r: &RECT, v: &Analyzer, k: f32, pal: &VizPal) {
    let (w_, h) = (r.width(), r.height());
    let mid = r.top as f32 + h as f32 / 2.0;
    // Centre line.
    c.rect(r.left as f32, mid.floor(), w_ as f32, 1.0, Fill::A(col(pal.axis, 0.5)));
    if v.samples.len() < FFT_N {
        return;
    }
    // Trigger on a rising zero crossing for a steady trace.
    let span = (FFT_N / 2).min(v.samples.len());
    let start0 = v.samples.len() - span - FFT_N / 4;
    let mut start = start0;
    for i in start0..start0 + FFT_N / 4 {
        if v.samples[i] <= 0.0 && v.samples[i + 1] > 0.0 {
            start = i;
            break;
        }
    }
    // Auto-gain so quiet passages still fill the screen.
    let peak = v.samples.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let gain = (0.9 / peak.max(0.12)).min(6.0);
    let amp = h as f32 * 0.46;
    let yat = |x: i32| {
        let idx = start + (x as usize * span) / w_.max(1) as usize;
        mid - (v.samples[idx.min(v.samples.len() - 1)] * gain).clamp(-1.0, 1.0) * amp
    };
    c.clip_rect(r);
    let mut prev = yat(0);
    let lw = (1.2 * k).max(1.0);
    for x in 1..w_ {
        let y = yat(x);
        let t = 1.0 - ((y - mid).abs() / amp).min(1.0);
        c.line_a((r.left + x - 1) as f32, prev, (r.left + x) as f32, y, lw, col(pal.ramp(0.55 + 0.45 * t), 1.0));
        prev = y;
    }
    c.unclip();
}

// ---------------------------------------------------------------- paint ---

fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 6000 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{:>2}:{:02}", s / 60, s % 60)
    }
}

/// Small round glossy button.
fn round_button(g: &mut Canvas, r: &RECT, st: BtnState, accent: COLORREF, k: f32) {
    let (x, y, d) = (r.left as f32, r.top as f32, r.width() as f32);
    if st != BtnState::Normal {
        let gl = 4.0 * k;
        g.ellipse_a(x - gl, y - gl, d + gl * 2.0, d + gl * 2.0, Fill::Glow(ca(accent, if st == BtnState::Down { 120 } else { 80 }), ca(accent, 0), d / (d + gl * 2.0)), None);
    }
    g.ellipse_a(x, y + 1.0, d, d, Fill::A(wa(20)), None);
    let td = skin::cur().tint_deep;
    let tm = |v: u8, t: f32| argb(skin::mix(rgb(v, v, v), td, t));
    let fill = if st == BtnState::Down {
        Fill::Stops([(0.0, tm(0x06, 0.1)), (0.5, tm(0x10, 0.2)), (0.5, tm(0x15, 0.25)), (1.0, tm(0x25, 0.3))])
    } else {
        Fill::Stops([(0.0, tm(0x4E, 0.08)), (0.5, tm(0x20, 0.15)), (0.5, tm(0x0D, 0.3)), (1.0, tm(0x1E, 0.35))])
    };
    g.ellipse_a(x, y, d, d, fill, Some(ka(255)));
    g.ellipse_a(x + d * 0.18, y + d * 0.06, d * 0.64, d * 0.42, Fill::VA(wa(if st == BtnState::Down { 18 } else { 60 }), wa(0)), None);
}

fn small_button(g: &mut Canvas, r: &RECT, st: BtnState, accent: COLORREF) {
    if st == BtnState::Normal {
        return;
    }
    g.rrect_a(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, 3.0, Fill::VA(ca(accent, if st == BtnState::Down { 140 } else { 90 }), ca(accent, 30)), Some(ca(accent, 180)));
}

/// The frame, the LCD and the cover bezel.
fn draw_chrome(c: &mut Canvas, l: &Lay, sk: &Skin) {
    let tm = |cc: COLORREF, t: f32| argb(skin::mix(cc, sk.tint_deep, t));
    let k = l.k;
    let b = l.body;
    let (bx, by, bw, bh) = (b.left as f32, b.top as f32, b.width() as f32, b.height() as f32);
    let r = 9.0 * k;
    // Soft shadow (where the system draws none).
    let m = b.left as f32;
    if m >= 1.0 {
        for i in (1..=m as i32).rev() {
            let d = i as f32;
            let a = (16.0 * (1.0 - d / (m + 1.0)).powi(2)) as u8;
            c.rrect_a(bx - d, by - d + 2.0 * k, bw + d * 2.0, bh + d * 2.0, r + d, Fill::A(ka(a)), None);
        }
    }
    // Body: glossy black with a horizon line.
    c.rrect_a(
        bx,
        by,
        bw,
        bh,
        r,
        Fill::Stops([(0.0, tm(rgb(0x33, 0x35, 0x36), 0.06)), (0.13, tm(rgb(0x18, 0x1A, 0x1A), 0.12)), (0.6, tm(rgb(0x0B, 0x0C, 0x0C), 0.3)), (1.0, tm(rgb(0x17, 0x19, 0x19), 0.35))]),
        Some(ka(255)),
    );
    c.clip_rrect(bx + 1.0, by + 1.0, bw - 2.0, bh - 2.0, r - 1.0);
    // Glass sheen on the title strip and a glow along the bottom.
    c.rect(bx, by, bw, 18.0 * k, Fill::VA(wa(26), wa(4)));
    c.ellipse_a(bx + bw * 0.15, by + bh - 14.0 * k, bw * 0.7, 30.0 * k, Fill::Radial(ca(sk.tint, 60), ca(sk.tint, 0)), None);
    c.ellipse_a(bx + bw * 0.3, by + bh - 8.0 * k, bw * 0.4, 16.0 * k, Fill::Radial(ca(sk.accent, 22), ca(sk.accent, 0)), None);
    c.unclip();
    c.rrect_line(bx + 1.0, by + 1.0, bw - 2.0, bh - 2.0, r - 1.0, wa(22), 1.0);
    c.line_a(bx + r, by + 18.5 * k, bx + bw - r, by + 18.5 * k, 1.0, ka(200));
    c.line_a(bx + r, by + 19.5 * k, bx + bw - r, by + 19.5 * k, 1.0, wa(14));
    // Title mark: a small glowing orb, and the name.
    let (ox, oy) = (bx + 11.0 * k, by + 9.5 * k);
    c.ellipse_a(ox - 5.0 * k, oy - 5.0 * k, 10.0 * k, 10.0 * k, Fill::Radial(ca(sk.accent, 150), ca(sk.accent, 0)), None);
    c.ellipse_a(ox - 2.5 * k, oy - 2.5 * k, 5.0 * k, 5.0 * k, Fill::Radial(argb(sk.accent_hi), ca(sk.accent, 255)), None);
    let mut tr = RECT::new(b.left + (20.0 * k) as i32, b.top + (2.0 * k) as i32, l.pin.left - (6.0 * k) as i32, b.top + (18.0 * k) as i32);
    c.text("Lime", &mut tr, sk.chrome_glyph, skin::font(Font::Caption), dt::LEFT | dt::VCENTER | dt::SINGLELINE);
    // LCD.
    let lc = l.lcd;
    c.translate(lc.left as f32, lc.top as f32);
    sk.display_panel(c, lc.width() as f32, lc.height() as f32);
    c.translate(-(lc.left as f32), -(lc.top as f32));
    // Cover bezel.
    let cv = l.cover;
    let (cx, cy, cw, ch) = (cv.left as f32, cv.top as f32, cv.width() as f32, cv.height() as f32);
    c.rrect_a(cx - 3.0 * k, cy - 3.0 * k, cw + 6.0 * k, ch + 6.0 * k, 4.0 * k, Fill::VA(argb(rgb(0x02, 0x02, 0x02)), tm(rgb(0x2C, 0x2E, 0x2F), 0.25)), Some(ka(255)));
}

/// The cover (or a note on dark glass) with a glass gloss.
fn draw_cover(c: &mut Canvas, l: &Lay, sk: &Skin, img: Option<&lime_ui::Image>) {
    let cv = l.cover;
    let (cx, cy, cw, ch) = (cv.left as f32, cv.top as f32, cv.width() as f32, cv.height() as f32);
    match img {
        Some(img) => c.image(img, &cv),
        None => {
            c.rect(cx, cy, cw, ch, Fill::Vertical(skin::mix(rgb(0x37, 0x39, 0x3A), sk.tint_deep, 0.2), skin::mix(rgb(0x13, 0x14, 0x14), sk.tint_deep, 0.3)));
            let ink = ca(skin::mix(rgb(0xA6, 0xAA, 0xAC), sk.tint, 0.12), 140);
            let (mx, my, u) = (cx + cw / 2.0, cy + ch / 2.0, cw / 100.0);
            c.ellipse_a(mx - 17.0 * u, my + 6.0 * u, 17.0 * u, 13.0 * u, Fill::A(ink), None);
            c.ellipse_a(mx + 6.0 * u, my + 1.0 * u, 17.0 * u, 13.0 * u, Fill::A(ink), None);
            c.rect(mx - 1.6 * u, my - 24.0 * u, 2.8 * u, 37.0 * u, Fill::A(ink));
            c.rect(mx + 20.4 * u, my - 29.0 * u, 2.8 * u, 37.0 * u, Fill::A(ink));
            c.poly_a(&[(mx - 1.6 * u, my - 24.0 * u), (mx + 23.2 * u, my - 29.0 * u), (mx + 23.2 * u, my - 22.0 * u), (mx - 1.6 * u, my - 17.0 * u)], ink);
        }
    }
    c.clip_rect(&cv);
    c.ellipse_a(cx - cw * 0.4, cy - ch * 0.9, cw * 1.6, ch * 1.35, Fill::VA(wa(8), wa(46)), None);
    c.unclip();
    c.rrect_line(cx, cy, cw, ch, 0.0, wa(30), 1.0);
}

fn paint(s: &mut St, c: &mut Canvas) {
    let l = lay();
    let sk = skin::cur();
    let np = app::now_playing();
    let playing = app::is_playing();
    let cur_id = np.as_ref().map(|n| n.row.id);
    let accent = sk.accent;
    let k = l.k;
    // Track change: indicators.
    if s.cur_id != cur_id {
        s.info = cur_id.and_then(|id| app::with(|a| a.db.track(id).ok().flatten()).flatten()).map(|d| (d.bitrate, d.sample_rate, d.channels)).unwrap_or((None, None, None));
        s.cur_id = cur_id;
        s.marquee_x = 0.0;
    }
    let now = Instant::now();
    let dt = (now - s.last_frame).as_secs_f32().clamp(0.0, 0.1);
    s.last_frame = now;
    // Visualizer analysis.
    let nbars = {
        let (bw, gap) = ((3.0 * k).round().max(2.0) as i32, (1.0 * k).round().max(1.0) as i32);
        ((l.vis.width() + gap) / (bw + gap)).max(1) as usize
    };
    if s.tap.is_none() {
        s.tap = app::with(|a| a.engine.as_ref().map(|e| e.sample_tap())).flatten();
    }
    s.vis.update(s.tap.as_deref(), s.synth, dt, nbars, playing);
    s.marquee_x += dt * 26.0 * k;
    // Chrome and cover.
    draw_chrome(c, &l, &sk);
    let img = np.as_ref().and_then(|n| crate::art::image(&n.row.path, lime_art::ThumbSize::S160));
    draw_cover(c, &l, &sk, img.as_deref());
    // Visualizer (colours follow the cover).
    let vkey = (cur_id, img.is_some(), skin::rev());
    if s.viz_for != Some(vkey) {
        let cover = img.as_ref().map(|i| {
            // vivid() takes BGRA.
            let bgra: Vec<u8> = i.data().as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
            crate::flow::np::vivid(i.width(), i.height(), &bgra)
        });
        s.viz = VizPal::new(cover.filter(|c| c[0] >= 0.0));
        s.viz_for = Some(vkey);
    }
    let pal = s.viz;
    if s.prefs.scope {
        draw_scope(c, &l.vis, &s.vis, k, &pal);
    } else {
        draw_spectrum(c, &l.vis, &s.vis, k, &pal);
    }
    // Time.
    let (pos, len) = np.as_ref().map(|n| (n.position_s, n.length_s)).unwrap_or((0.0, 0.0));
    let seek_frac = s.seek_drag.or_else(|| (len > 0.0).then(|| (pos / len) as f32));
    let shown_pos = match s.seek_drag {
        Some(f) => f as f64 * len,
        None => pos,
    };
    let t = if np.is_none() {
        " -:--".to_string()
    } else if s.remaining && len > 0.0 {
        format!("-{}", fmt_time(len - shown_pos).trim_start())
    } else {
        fmt_time(shown_pos)
    };
    let th = l.time.height() as f32 * 0.86;
    let tw = Skin::seven_seg_width(&t, th);
    sk.seven_seg(c, &t, l.time.right as f32 - tw - 2.0 * k, l.time.top as f32 + 1.0 * k, th);
    // Play state glyphs left of the time.
    let (gx, gy) = (l.time.left as f32 + 3.0 * k, l.time.top as f32 + 4.0 * k);
    let (lit, dim) = (argb(sk.lcd_text), argb(sk.lcd_ghost));
    let paused = np.is_some() && !playing;
    c.poly_a(&[(gx, gy), (gx, gy + 7.0 * k), (gx + 6.0 * k, gy + 3.5 * k)], if playing { lit } else { dim });
    c.rect(gx, gy + 10.0 * k, 2.0 * k, 7.0 * k, Fill::A(if paused { lit } else { dim }));
    c.rect(gx + 3.5 * k, gy + 10.0 * k, 2.0 * k, 7.0 * k, Fill::A(if paused { lit } else { dim }));
    c.rect(gx, gy + 20.0 * k, 6.0 * k, 5.0 * k, Fill::A(if np.is_none() { lit } else { dim }));
    // Seek.
    let sr = l.seek;
    sk.lcd_seek(c, sr.left as f32, sr.top as f32, sr.width() as f32, sr.height() as f32, seek_frac.filter(|_| np.is_some()));
    // Transport.
    let st_of = |p: Part| {
        if s.down == Some(p) && s.hot == Some(p) {
            BtnState::Down
        } else if s.hot == Some(p) {
            BtnState::Hot
        } else {
            BtnState::Normal
        }
    };
    let ink = |p: Part| if st_of(p) == BtnState::Normal { argb(skin::mix(sk.chrome_glyph, rgb(0xFF, 0xFF, 0xFF), 0.2)) } else { argb(sk.accent_hi) };
    for (p, r) in [(Part::Prev, l.prev), (Part::Play, l.play), (Part::Stop, l.stop), (Part::Next, l.next)] {
        round_button(c, &r, st_of(p), accent, k);
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let sc = r.width() as f32 / (24.0 * k) * k * 0.82;
        match p {
            Part::Prev => skin::draw_glyph(c, Glyph::Prev, cx - 1.0 * k, cy, ink(p), sc),
            Part::Next => skin::draw_glyph(c, Glyph::Next, cx + 1.0 * k, cy, ink(p), sc),
            Part::Play => {
                let cc = if playing { ca(accent, 255) } else { ink(p) };
                if playing {
                    skin::draw_glyph(c, Glyph::Pause, cx, cy, cc, sc);
                } else {
                    skin::draw_glyph(c, Glyph::Play, cx + 1.0 * k, cy, cc, sc);
                }
            }
            _ => {
                let q = 4.2 * sc;
                c.rrect_a(cx - q, cy - q - 0.5, q * 2.0, q * 2.0, 1.0, Fill::A(ink(p)), None);
            }
        }
    }
    // Volume.
    let vol = app::volume().clamp(0.0, 1.0);
    let vr = l.vol;
    sk.lcd_seek(c, vr.left as f32, vr.top as f32, vr.width() as f32, vr.height() as f32, Some(vol));
    let sp = l.spk;
    let (sx, sy, su) = (sp.left as f32, (sp.top + sp.bottom) as f32 / 2.0, sp.width() as f32 / 14.0);
    let si = argb(skin::mix(sk.chrome_glyph, rgb(0, 0, 0), 0.15));
    c.poly_a(&[(sx, sy - 2.5 * su), (sx + 3.0 * su, sy - 2.5 * su), (sx + 7.0 * su, sy - 6.0 * su), (sx + 7.0 * su, sy + 6.0 * su), (sx + 3.0 * su, sy + 2.5 * su), (sx, sy + 2.5 * su)], si);
    if vol > 0.01 {
        c.ring_a(sx + 5.5 * su, sy - 4.0 * su, 6.0 * su, 8.0 * su, 1.2 * su, ca(sk.accent, (120.0 + 135.0 * vol) as u8));
    }
    // Title-bar buttons.
    let top = s.prefs.topmost;
    for (p, r) in [(Part::Pin, l.pin), (Part::Main, l.main), (Part::Close, l.close)] {
        small_button(c, &r, st_of(p), accent);
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let cc = if st_of(p) != BtnState::Normal { argb(sk.accent_hi) } else { argb(skin::mix(sk.chrome_glyph, rgb(0, 0, 0), 0.15)) };
        match p {
            Part::Pin => {
                let cc = if top { ca(accent, 255) } else { cc };
                if top {
                    c.ellipse_a(cx - 5.0 * k, cy - 5.0 * k, 10.0 * k, 10.0 * k, Fill::Radial(ca(accent, 120), ca(accent, 0)), None);
                }
                c.ellipse_a(cx - 3.0 * k, cy - 4.0 * k, 6.0 * k, 6.0 * k, Fill::A(cc), None);
                c.line_a(cx, cy + 1.5 * k, cx, cy + 4.5 * k, 1.4 * k, cc);
            }
            Part::Main => {
                c.rrect_line(cx - 4.0 * k, cy - 3.5 * k, 8.0 * k, 7.0 * k, 1.0, cc, 1.0);
                c.rect(cx - 4.0 * k + 0.5, cy - 3.5 * k + 0.5, 8.0 * k - 1.0, 2.0 * k, Fill::A(cc));
            }
            _ => {
                let q = 3.2 * k;
                c.line_a(cx - q, cy - q, cx + q, cy + q, 1.5 * k, cc);
                c.line_a(cx + q, cy - q, cx - q, cy + q, 1.5 * k, cc);
            }
        }
    }
    // LCD text: marquee + indicators.
    let mq = l.marquee;
    let title = match &np {
        Some(n) => {
            let r = &n.row;
            let mut t = String::new();
            if !r.artist.is_empty() {
                t.push_str(&r.artist);
                t.push_str(" - ");
            }
            t.push_str(if r.title.is_empty() { "Untitled" } else { &r.title });
            if !r.album.is_empty() {
                t.push_str("  (");
                t.push_str(&r.album);
                t.push(')');
            }
            t
        }
        None => "Lime \u{b7} nothing playing".to_string(),
    };
    if s.marquee_key != title {
        s.marquee_key = title.clone();
        s.marquee_x = 0.0;
    }
    let font = skin::font(Font::LcdTitle);
    let (tw, _) = lime_ui::measure(&title, font);
    let avail = mq.width();
    let flags = dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::NOCLIP;
    c.clip_rect(&mq);
    if tw <= avail {
        let mut r = mq;
        c.text(&title, &mut r, sk.lcd_text, font, flags);
    } else {
        let sep = (40.0 * k) as i32;
        let period = (tw + sep) as f32;
        // Pause briefly at the start of each pass.
        let hold = 60.0 * k;
        let cyc = s.marquee_x % (period + hold);
        let off = (cyc - hold).max(0.0) as i32;
        for x0 in [mq.left - off, mq.left - off + tw + sep] {
            let mut r = RECT::new(x0, mq.top, x0 + tw + px(4.0), mq.bottom);
            c.text(&title, &mut r, sk.lcd_text, font, flags);
        }
    }
    c.unclip();
    // Indicators.
    let (kbps, hz, chn) = s.info;
    let small = skin::font(Font::Small);
    let ir = l.info;
    let mut x = ir.left;
    let has = np.is_some();
    let iflags = dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX;
    for (label, on) in [
        (format!("{} KBPS", kbps.filter(|_| has).map_or("---".into(), |b| b.to_string())), has && kbps.is_some()),
        (format!("{} KHZ", hz.filter(|_| has).map_or("--".into(), |h| format!("{}", (h as f32 / 1000.0).round() as u32))), has && hz.is_some()),
    ] {
        let mut r = RECT::new(x, ir.top, ir.right, ir.bottom);
        c.text(&label, &mut r, if on { sk.lcd_text } else { sk.lcd_ghost }, small, iflags);
        x += lime_ui::measure(&label, small).0 + (10.0 * k) as i32;
    }
    let stereo = chn.unwrap_or(2) >= 2;
    let mut rr = ir;
    c.text("STEREO", &mut rr, if has && stereo { sk.lcd_text } else { sk.lcd_ghost }, small, dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
    let sw = lime_ui::measure("STEREO", small).0;
    let mut rm = RECT::new(ir.left, ir.top, ir.right - sw - (8.0 * k) as i32, ir.bottom);
    c.text("MONO", &mut rm, if has && !stereo { sk.lcd_text } else { sk.lcd_ghost }, small, dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
}

// ---------------------------------------------------------------- input ---

fn seek_frac(l: &Lay, x: i32) -> f32 {
    ((x - l.seek.left) as f32 / l.seek.width().max(1) as f32).clamp(0.0, 1.0)
}

fn set_vol_at(l: &Lay, x: i32) {
    let v = ((x - l.vol.left) as f32 / l.vol.width().max(1) as f32).clamp(0.0, 1.0);
    ui::nudge_volume(v - app::volume());
}

fn click(p: Part) {
    match p {
        Part::Pin => set_topmost(!prefs().0),
        Part::Main | Part::Close => show_main(),
        Part::Prev => app::prev(),
        Part::Play => app::play_pause(),
        Part::Stop => app::stop(),
        Part::Next => app::next(),
        Part::Vis => set_scope(!prefs().1),
        Part::Time => {
            with(|s| s.remaining = !s.remaining);
        }
        Part::Seek | Part::Volume => {}
    }
    ui::now_playing_changed();
}

/// Right click: the mini player's menu (native on macOS).
fn context_menu(x: i32, y: i32) {
    #[cfg(target_os = "macos")]
    if let Some(win) = with(|s| s.win).flatten() {
        crate::menu::mini_context_menu(win, x, y);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (x, y);
}

struct MiniPanel;

impl Panel for MiniPanel {
    fn paint(&mut self, c: &mut Canvas) {
        with(|s| paint(s, c));
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let l = lay();
        match *e {
            Event::Timer(TIMER_FRAME) => lime_ui::invalidate(id),
            Event::MouseMove { x, y, .. } => {
                match with(|s| s.down).flatten() {
                    Some(Part::Seek) => {
                        with(|s| s.seek_drag = Some(seek_frac(&l, x)));
                    }
                    Some(Part::Volume) => set_vol_at(&l, x),
                    _ => {}
                }
                let hp = part_at(&l, x, y);
                with(|s| s.hot = hp);
                lime_ui::set_cursor(if hp.is_some() { lime_ui::Cursor::Pointer } else { lime_ui::Cursor::Default });
            }
            Event::MouseLeave => {
                with(|s| s.hot = None);
            }
            Event::MouseDown { button: Button::Left, x, y, .. } => {
                let p = part_at(&l, x, y);
                with(|s| s.down = p);
                match p {
                    Some(Part::Seek) => {
                        lime_ui::set_capture(id);
                        with(|s| s.seek_drag = Some(seek_frac(&l, x)));
                    }
                    Some(Part::Volume) => {
                        lime_ui::set_capture(id);
                        set_vol_at(&l, x);
                    }
                    Some(_) => lime_ui::set_capture(id),
                    None if inside(&l.body, x, y) => {
                        // Drag the window by its chrome.
                        if let Some(w) = with(|s| s.win).flatten() {
                            lime_ui::drag_window(w);
                        }
                    }
                    None => {}
                }
            }
            Event::MouseDown { button: Button::Right, x, y, .. } => context_menu(x, y),
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                let (down, drag) = with(|s| (s.down.take(), s.seek_drag.take())).unwrap_or((None, None));
                lime_ui::release_capture();
                match down {
                    Some(Part::Seek) => {
                        if let Some(f) = drag {
                            app::seek_fraction(f as f64);
                        }
                    }
                    Some(Part::Volume) => {}
                    Some(p) if part_at(&l, x, y) == Some(p) => click(p),
                    _ => {}
                }
            }
            Event::CaptureLost => {
                with(|s| {
                    s.down = None;
                    s.seek_drag = None;
                });
            }
            Event::Wheel { delta, .. } => {
                let d = match delta {
                    lime_ui::Wheel::Lines(_, y) => y * 0.05,
                    lime_ui::Wheel::Pixels(_, y) => y / px(40.0) as f32 * 0.05,
                };
                ui::nudge_volume(d);
            }
            Event::KeyDown { vk: k, mods, .. } => return key(k, mods),
            _ => return false,
        }
        lime_ui::invalidate(id);
        true
    }
}

fn key(k: u16, mods: Mods) -> bool {
    match k {
        vk::SPACE => app::play_pause(),
        vk::LEFT if mods.cmd => app::prev(),
        vk::RIGHT if mods.cmd => app::next(),
        k if mods.cmd && k == b'M' as u16 => show_main(),
        vk::ESCAPE => show_main(),
        _ => return false,
    }
    ui::now_playing_changed();
    true
}

struct MiniWin {
    panel: PanelId,
}

impl WindowHandler for MiniWin {
    fn layout(&mut self, _win: WinId, w: i32, h: i32) {
        lime_ui::set_rect(self.panel, RECT::new(0, 0, w, h));
    }

    fn close_requested(&mut self, _win: WinId) -> bool {
        show_main();
        false
    }

    fn key(&mut self, _win: WinId, vk: u16, mods: Mods) -> bool {
        key(vk, mods)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_found_and_the_body_is_draggable() {
        let l = lay();
        let c = |r: &RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let (x, y) = c(&l.play);
        assert_eq!(part_at(&l, x, y), Some(Part::Play));
        let (x, y) = c(&l.close);
        assert_eq!(part_at(&l, x, y), Some(Part::Close));
        // The cover is chrome (drags the window).
        let (x, y) = c(&l.cover);
        assert_eq!(part_at(&l, x, y), None);
        assert!(inside(&l.body, x, y));
    }

    #[test]
    fn times_are_right_aligned() {
        assert_eq!(fmt_time(65.0), " 1:05");
        assert_eq!(fmt_time(6001.0), "100:01");
    }
}
