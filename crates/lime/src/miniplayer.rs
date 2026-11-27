//! Mini player: a small compact window (View ▸ Mini Player, Ctrl+M)
//! that replaces the main window while shown.
//!
//! * Own glossy black frame with anti-aliased rounded corners and a soft
//!   shadow (per-pixel-alpha layered window), draggable anywhere on the
//!   chrome, snapping to the work-area edges; optionally always on top.
//! * LCD with a seven-segment time (click: elapsed / remaining), a scrolling
//!   marquee title and kbps / kHz / stereo indicators.
//! * Real-time visualizer from the playback engine's lock-free sample tap:
//!   a 2048-point FFT on the UI thread folded into log-spaced bands drawn as
//!   segmented LCD bars with falling peak caps (click: oscilloscope); the
//!   analysis lives in [`crate::viz`].
//! * Cover thumbnail, transport buttons, seek and volume.
//!
//! Position, always-on-top and visualizer mode persist in
//! `%APPDATA%\Lime\miniplayer.json`.
//!
//! Debug: `LIME_MINI=1` opens the mini player at start-up,
//! `LIME_VIS_SYNTH=1` feeds the visualizer a synthetic test signal.

use crate::app;
use crate::viz::{Analyzer, FFT_N};
use crate::gfx::{argb, ca, ka, wa, Fill, G};
use crate::skin::{self, BtnState, Font, Glyph, Skin};
use crate::win::{self, px, rgb, ui, w};
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, Thumb, ThumbSize};
use lime_audio::SampleTap;
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "LimeMiniPlayer";
const TIMER_FRAME: usize = 1;
const TIMER_OPEN: usize = 2;
const WM_APP_MINI_ART: u32 = 0x8000 + 40;


const ID_M_PLAY: usize = 1;
const ID_M_STOP: usize = 2;
const ID_M_NEXT: usize = 3;
const ID_M_PREV: usize = 4;
const ID_M_TOP: usize = 5;
const ID_M_SPECTRUM: usize = 6;
const ID_M_SCOPE: usize = 7;
const ID_M_MAIN: usize = 8;
const ID_M_EXIT: usize = 9;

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

/// Window layout in device px (window coordinates, shadow margin included).
struct Lay {
    k: f32,
    w: i32,
    h: i32,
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
    let m = s(10.0);
    let r = |x: f32, y: f32, w_: f32, h_: f32| RECT {
        left: m + s(x),
        top: m + s(y),
        right: m + s(x + w_),
        bottom: m + s(y + h_),
    };
    let (bw, bh) = (400.0, 140.0);
    let lcd = r(86.0, 21.0, 305.0, 74.0);
    let l = |x: f32, y: f32, w_: f32, h_: f32| RECT {
        left: lcd.left + s(x),
        top: lcd.top + s(y),
        right: lcd.left + s(x + w_),
        bottom: lcd.top + s(y + h_),
    };
    let lw = 305.0;
    Lay {
        k,
        w: s(bw) + m * 2,
        h: s(bh) + m * 2,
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
    let grow = |r: RECT, d: i32| RECT {
        left: r.left - d,
        top: r.top - d,
        right: r.right + d,
        bottom: r.bottom + d,
    };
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

struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

#[derive(Default, Clone, Copy, PartialEq)]
struct Prefs {
    pos: Option<(i32, i32)>,
    topmost: bool,
    scope: bool,
}

struct St {
    hwnd: HWND,
    prefs: Prefs,
    surf: Option<Surface>,
    /// Static chrome (premultiplied), rebuilt on size / cover change.
    base: Vec<u32>,
    base_key: (i32, i32, Option<i64>, bool, u32),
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
    loader: Option<ArtLoader<i64>>,
    art: Option<Arc<Thumb>>,
    art_for: Option<i64>,
    /// Visualizer colours (cover blended with the skin accent) and the
    /// cover they were made for.
    viz: VizPal,
    viz_for: Option<(Option<i64>, bool)>,
}

impl Default for St {
    fn default() -> Self {
        St {
            hwnd: null_mut(),
            prefs: Prefs::default(),
            surf: None,
            base: Vec::new(),
            base_key: (0, 0, None, false, 0),
            hot: None,
            down: None,
            remaining: false,
            seek_drag: None,
            marquee_x: 0.0,
            marquee_key: String::new(),
            last_frame: Instant::now(),
            vis: Analyzer::new(),
            tap: None,
            synth: false,
            cur_id: None,
            info: (None, None, None),
            loader: None,
            art: None,
            art_for: None,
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
    let v = std::fs::read_to_string(prefs_path())
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let Some(v) = v else { return Prefs::default() };
    let pos = match (
        v.get("x").and_then(|x| x.as_i64()),
        v.get("y").and_then(|x| x.as_i64()),
    ) {
        (Some(x), Some(y)) => Some((x as i32, y as i32)),
        _ => None,
    };
    Prefs {
        pos,
        topmost: v.get("topmost").and_then(|b| b.as_bool()).unwrap_or(false),
        scope: v.get("scope").and_then(|b| b.as_bool()).unwrap_or(false),
    }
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

/// Register the window class (call once at start-up).
pub fn init() {
    unsafe {
        let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(mini_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: n.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
    }
    unsafe { create_button() };
    let synth = std::env::var_os("LIME_VIS_SYNTH").is_some();
    with(|s| {
        s.prefs = load_prefs();
        s.synth = synth;
    });
    if std::env::var_os("LIME_MINI").is_some() {
        // After the main window and library are up.
        unsafe { SetTimer(ui(|u| u.main), 0x4D49, 700, Some(open_later)) };
    }
}

// ------------------------------------------------- main-window button ---

const BTN_CLASS: &str = "LimeMiniBtn";

thread_local! {
    static BTN: std::cell::Cell<(isize, bool, bool)> = const { std::cell::Cell::new((0, false, false)) };
}

/// The "switch to mini player" button: a child of the status bar, in its
/// bottom-right corner. The status bar is
/// subclassed only to keep the button in its corner.
unsafe fn create_button() {
    let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
    let n: &'static [u16] = Box::leak(w(BTN_CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(btn_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: null_mut(),
        hCursor: LoadCursorW(null_mut(), IDC_HAND),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: n.as_ptr(),
        hIconSm: null_mut(),
    };
    RegisterClassExW(&wc);
    let status = ui(|u| u.status);
    // Clip the button out of the status bar's own painting.
    let style = GetWindowLongPtrW(status, GWL_STYLE);
    SetWindowLongPtrW(status, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
    let tip = w("Switch to Mini Player (Ctrl+M)");
    let b = CreateWindowExW(
        0,
        n.as_ptr(),
        tip.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        0,
        0,
        10,
        10,
        status,
        null_mut(),
        hinst,
        null(),
    );
    BTN.with(|c| c.set((b as isize, false, false)));
    windows_sys::Win32::UI::Shell::SetWindowSubclass(status, Some(status_sub), 0x4D49, 0);
    place_button(status);
}

unsafe fn place_button(status: HWND) {
    let b = BTN.with(|c| c.get().0) as HWND;
    if b.is_null() {
        return;
    }
    let mut cr: RECT = zeroed();
    GetClientRect(status, &mut cr);
    let (bw, bh) = (px(26.0), px(20.0).min(cr.bottom));
    SetWindowPos(
        b,
        HWND_TOP,
        cr.right - bw - px(6.0),
        (cr.bottom - bh) / 2,
        bw,
        bh,
        SWP_NOACTIVATE,
    );
}

unsafe extern "system" fn status_sub(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let r = windows_sys::Win32::UI::Shell::DefSubclassProc(h, msg, wp, lp);
    if msg == WM_SIZE {
        place_button(h);
    }
    r
}

unsafe extern "system" fn btn_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (_, hot, down) = BTN.with(|c| c.get());
    let set = |hot: bool, down: bool| {
        BTN.with(|c| c.set((h as isize, hot, down)));
        InvalidateRect(h, null(), 0);
    };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let sk = skin::cur();
            win::chrome_paint(h, |dc, cr| {
                win::chrome_behind(h, dc, &cr);
                let g = G::new(dc);
                let k = px(1.0) as f32;
                let (cw, ch) = (cr.right as f32, cr.bottom as f32);
                if hot || down {
                    g.rrect_a(
                        0.0,
                        0.0,
                        cw,
                        ch,
                        4.0 * k,
                        Fill::VA(
                            ca(sk.accent, if down { 120 } else { 70 }),
                            ca(sk.accent, 20),
                        ),
                        Some(ca(sk.accent, 160)),
                    );
                }
                // Glyph: a small player window with a play triangle and a bar.
                let ink = if hot || down {
                    argb(sk.accent_hi)
                } else {
                    argb(sk.status_text)
                };
                let (gw, gh) = (16.0 * k, 11.0 * k);
                let (x, y) = (((cw - gw) / 2.0).round(), ((ch - gh) / 2.0).round());
                g.rrect_line(x, y, gw, gh, 2.0 * k, ink, 1.0);
                g.rect(x + 1.0, y + 1.0, gw - 2.0, 2.0 * k, Fill::A(ink));
                g.poly_a(
                    &[
                        (x + 3.5 * k, y + 4.5 * k),
                        (x + 3.5 * k, y + 9.0 * k),
                        (x + 7.5 * k, y + 6.75 * k),
                    ],
                    ink,
                );
                g.rect(x + 9.0 * k, y + 6.0 * k, 5.0 * k, 1.5 * k, Fill::A(ink));
            });
            0
        }
        WM_MOUSEMOVE => {
            if !hot {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: h,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tme);
                set(true, down);
            }
            0
        }
        WM_MOUSELEAVE => {
            set(false, false);
            0
        }
        WM_LBUTTONDOWN => {
            SetCapture(h);
            set(hot, true);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let (x, y) = (
                (lp & 0xFFFF) as i16 as i32,
                ((lp >> 16) & 0xFFFF) as i16 as i32,
            );
            let mut cr: RECT = zeroed();
            GetClientRect(h, &mut cr);
            set(false, false);
            if down && inside(&cr, x, y) {
                toggle();
            }
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

unsafe extern "system" fn open_later(h: HWND, _: u32, id: usize, _: u32) {
    KillTimer(h, id);
    if !shown() {
        toggle();
    }
}

/// The mini player is showing (and the main window hidden).
pub fn shown() -> bool {
    let h = with(|s| s.hwnd).unwrap_or(null_mut());
    !h.is_null() && unsafe { IsWindowVisible(h) } != 0
}

/// open-with: bring the mini player forward when it is the window in use.
/// False when it is not showing.
pub fn bring_to_front() -> bool {
    if !shown() {
        return false;
    }
    let h = with(|s| s.hwnd).unwrap_or(null_mut());
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h) == 0 {
            BringWindowToTop(h);
        }
    }
    true
}

/// Switch between the main window and the mini player.
pub fn toggle() {
    if shown() {
        show_main();
    } else {
        show_mini();
    }
}

fn create() -> HWND {
    let l = lay();
    let p = with(|s| s.prefs).unwrap_or_default();
    let main = ui(|u| u.main);
    let (x, y) = match p.pos {
        Some((x, y)) => (x - (l.body.left), y - l.body.top),
        None => unsafe {
            let mut r: RECT = zeroed();
            GetWindowRect(main, &mut r);
            (r.left + px(40.0), r.top + px(40.0))
        },
    };
    let ex = WS_EX_LAYERED | WS_EX_APPWINDOW | if p.topmost { WS_EX_TOPMOST } else { 0 };
    let cls = w(CLASS);
    let title = w("Lime");
    unsafe {
        let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let h = CreateWindowExW(
            ex,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            l.w,
            l.h,
            main,
            null_mut(),
            hinst,
            null(),
        );
        for which in [ICON_BIG, ICON_SMALL] {
            let ic = SendMessageW(main, WM_GETICON, which as usize, 0);
            SendMessageW(h, WM_SETICON, which as usize, ic);
        }
        let target = h as isize;
        let loader = ArtCache::default_dir()
            .and_then(|d| ArtCache::new(d).ok())
            .map(|cache| {
                ArtLoader::new(
                    Arc::new(cache),
                    LoaderConfig {
                        threads: 1,
                        memory_budget: 4 << 20,
                    },
                    move |_k: i64, _r| {
                        PostMessageW(target as HWND, WM_APP_MINI_ART, 0, 0);
                    },
                )
            });
        with(|s| {
            s.hwnd = h;
            s.loader = loader;
        });
        h
    }
}

fn show_mini() {
    let mut h = with(|s| s.hwnd).unwrap_or(null_mut());
    if h.is_null() {
        h = create();
    }
    let main = ui(|u| u.main);
    unsafe {
        // Keep it on a monitor (resolution changes since last time).
        let l = lay();
        let mut r: RECT = zeroed();
        GetWindowRect(h, &mut r);
        let wa_ = work_area(&r);
        let bx = (r.left + l.body.left).clamp(wa_.left, wa_.right - (l.body.right - l.body.left))
            - l.body.left;
        let by = (r.top + l.body.top).clamp(wa_.top, wa_.bottom - (l.body.bottom - l.body.top))
            - l.body.top;
        SetWindowPos(
            h,
            null_mut(),
            bx,
            by,
            l.w,
            l.h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        with(|s| s.last_frame = Instant::now());
        frame(h);
        ShowWindow(h, SW_SHOW);
        SetForegroundWindow(h);
        ShowWindow(main, SW_HIDE);
        SetTimer(h, TIMER_FRAME, 16, None);
    }
}

fn show_main() {
    let (h, main) = (with(|s| s.hwnd).unwrap_or(null_mut()), ui(|u| u.main));
    unsafe {
        ShowWindow(main, SW_SHOW);
        if IsIconic(main) != 0 {
            ShowWindow(main, SW_RESTORE);
        }
        SetForegroundWindow(main);
        if !h.is_null() {
            remember_pos(h);
            KillTimer(h, TIMER_FRAME);
            ShowWindow(h, SW_HIDE);
        }
    }
    save_prefs();
}

fn remember_pos(h: HWND) {
    let l = lay();
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetWindowRect(h, &mut r) };
    with(|s| s.prefs.pos = Some((r.left + l.body.left, r.top + l.body.top)));
}

unsafe fn work_area(r: &RECT) -> RECT {
    let mon = MonitorFromRect(r, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(mon, &mut mi);
    mi.rcWork
}

fn set_topmost(on: bool) {
    let h = with(|s| {
        s.prefs.topmost = on;
        s.hwnd
    })
    .unwrap_or(null_mut());
    unsafe {
        SetWindowPos(
            h,
            if on { HWND_TOPMOST } else { HWND_NOTOPMOST },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    save_prefs();
}

// ----------------------------------------------------------- visualizer ---

fn update_vis(s: &mut St, dt: f32, nbars: usize, playing: bool) {
    if s.tap.is_none() {
        s.tap = app::with(|a| a.engine.as_ref().map(|e| e.sample_tap())).flatten();
    }
    s.vis.update(s.tap.as_deref(), s.synth, dt, nbars, playing);
}

#[inline]
fn blend_px(dst: &mut u32, c: (f32, f32, f32), a: f32) {
    let d = *dst;
    let ia = 1.0 - a;
    let b = ((d & 255) as f32 * ia + c.2 * a) as u32;
    let g = (((d >> 8) & 255) as f32 * ia + c.1 * a) as u32;
    let r = (((d >> 16) & 255) as f32 * ia + c.0 * a) as u32;
    *dst = b.min(255) | g.min(255) << 8 | r.min(255) << 16 | (d & 0xFF00_0000);
}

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
        let sk = mid();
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
        VizPal {
            stops: [(0.0, deep), (0.55, mid_), (0.85, mix(acc, hi, 0.5)), (1.0, hi)],
            ghost: c(sk.lcd_ghost),
            peak: mix(hi, (255.0, 255.0, 255.0), 0.35),
            peak_glow: acc,
            axis: c(sk.lcd_glow),
        }
    }

    /// Colour at height `t` (0 bottom .. 1 top).
    fn ramp(&self, t: f32) -> Rgb {
        let stops = &self.stops;
        for w_ in stops.windows(2) {
            let ((a, ca_), (b, cb)) = (w_[0], w_[1]);
            if t <= b {
                let f = ((t - a) / (b - a)).clamp(0.0, 1.0);
                return (
                    ca_.0 + (cb.0 - ca_.0) * f,
                    ca_.1 + (cb.1 - ca_.1) * f,
                    ca_.2 + (cb.2 - ca_.2) * f,
                );
            }
        }
        stops[3].1
    }
}

fn draw_spectrum(buf: &mut [u32], stride: usize, r: &RECT, v: &Analyzer, k: f32, pal: &VizPal) {
    let (bw, gap) = (
        (3.0 * k).round().max(2.0) as i32,
        (1.0 * k).round().max(1.0) as i32,
    );
    let seg = (2.0 * k).round().max(2.0) as i32;
    let sgap = (1.0 * k).round().max(1.0) as i32;
    let h = r.bottom - r.top;
    let ghost = pal.ghost;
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
            let (c, a) = if on { (pal.ramp(t), 1.0) } else { (ghost, 0.55) };
            for yy in y..y + seg {
                for xx in x0..x0 + bw {
                    blend_px(&mut buf[yy as usize * stride + xx as usize], c, a);
                }
            }
            y -= seg + sgap;
        }
        // Peak cap.
        if pk > 0.02 {
            let py = (r.bottom as f32 - pk * h as f32).round() as i32 - 1;
            let py = py.clamp(r.top, r.bottom - 1);
            for xx in x0..x0 + bw {
                blend_px(
                    &mut buf[py as usize * stride + xx as usize],
                    pal.peak,
                    0.95,
                );
                if py > r.top {
                    blend_px(
                        &mut buf[(py - 1) as usize * stride + xx as usize],
                        pal.peak_glow,
                        0.35,
                    );
                }
            }
        }
    }
}

fn draw_scope(buf: &mut [u32], stride: usize, r: &RECT, v: &Analyzer, k: f32, pal: &VizPal) {
    let (w_, h) = (r.right - r.left, r.bottom - r.top);
    let mid = r.top as f32 + h as f32 / 2.0;
    // Centre line.
    for x in r.left..r.right {
        blend_px(
            &mut buf[mid as usize * stride + x as usize],
            pal.axis,
            0.5,
        );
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
    let mut prev = yat(0);
    let glow = (1.2 * k).max(1.0);
    for x in 0..w_ {
        let y = yat(x);
        let (lo, hi) = (prev.min(y), prev.max(y));
        let y0 = (lo - glow).floor().max(r.top as f32) as i32;
        let y1 = (hi + glow).ceil().min((r.bottom - 1) as f32) as i32;
        for yy in y0..=y1 {
            let yc = yy as f32 + 0.5;
            let d = if yc < lo {
                lo - yc
            } else if yc > hi {
                yc - hi
            } else {
                0.0
            };
            let a = (1.0 - d / (glow + 0.5)).clamp(0.0, 1.0);
            if a > 0.0 {
                let t = 1.0 - ((yc - mid).abs() / amp).min(1.0);
                let c = pal.ramp(0.55 + 0.45 * t);
                blend_px(&mut buf[yy as usize * stride + (r.left + x) as usize], c, a);
            }
        }
        prev = y;
    }
}

// ---------------------------------------------------------------- paint ---

unsafe fn ensure_surface(s: &mut St, w_: i32, h: i32) {
    if s.surf.as_ref().is_some_and(|f| f.w == w_ && f.h == h) {
        return;
    }
    if let Some(f) = s.surf.take() {
        SelectObject(f.dc, f.old);
        DeleteObject(f.bmp as HGDIOBJ);
        DeleteDC(f.dc);
    }
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w_;
    bi.bmiHeader.biHeight = -h;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    let mut bits: *mut core::ffi::c_void = null_mut();
    let mdc = CreateCompatibleDC(null_mut());
    let bmp = CreateDIBSection(mdc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let old = SelectObject(mdc, bmp as HGDIOBJ);
    s.surf = Some(Surface {
        dc: mdc,
        bmp,
        old,
        bits: bits as *mut u32,
        w: w_,
        h,
    });
    s.base_key = (0, 0, None, false, 0);
}

/// The skin the mini player paints with (the current one).
fn mid() -> Skin {
    skin::cur()
}

/// Draw the static chrome into the surface (then copied to `base`).
unsafe fn draw_base(s: &mut St, l: &Lay) {
    let f = s.surf.as_ref().unwrap();
    let (dc, bits, wd, ht) = (f.dc, f.bits, f.w, f.h);
    let buf = std::slice::from_raw_parts_mut(bits, (wd * ht) as usize);
    buf.fill(0);
    crate::gfx::set_surface(Some((dc, bits as *mut u8, wd, ht, wd * 4)));
    let sk = mid();
    let tm = |c: COLORREF, t: f32| argb(skin::mix(c, sk.tint_deep, t));
    let k = l.k;
    {
        let g = G::new(dc);
        let b = l.body;
        let (bx, by, bw, bh) = (
            b.left as f32,
            b.top as f32,
            (b.right - b.left) as f32,
            (b.bottom - b.top) as f32,
        );
        let r = 9.0 * k;
        // Soft shadow.
        let m = b.left as f32;
        let steps = m.max(1.0) as i32;
        for i in (1..=steps).rev() {
            let d = i as f32;
            let a = (16.0 * (1.0 - d / (m + 1.0)).powi(2)) as u8;
            g.rrect_a(
                bx - d,
                by - d + 2.0 * k,
                bw + d * 2.0,
                bh + d * 2.0,
                r + d,
                Fill::A(ka(a)),
                None,
            );
        }
        // Body: glossy black with a horizon line.
        g.rrect_a(
            bx,
            by,
            bw,
            bh,
            r,
            Fill::Stops([
                (0.0, tm(rgb(0x33, 0x35, 0x36), 0.06)),
                (0.13, tm(rgb(0x18, 0x1A, 0x1A), 0.12)),
                (0.6, tm(rgb(0x0B, 0x0C, 0x0C), 0.3)),
                (1.0, tm(rgb(0x17, 0x19, 0x19), 0.35)),
            ]),
            Some(ka(255)),
        );
        g.clip_rrect(bx + 1.0, by + 1.0, bw - 2.0, bh - 2.0, r - 1.0);
        // Glass sheen on the title strip and a glow along the bottom.
        g.rect(bx, by, bw, 18.0 * k, Fill::VA(wa(26), wa(4)));
        g.ellipse_a(
            bx + bw * 0.15,
            by + bh - 14.0 * k,
            bw * 0.7,
            30.0 * k,
            Fill::Radial(ca(sk.tint, 60), ca(sk.tint, 0)),
            None,
        );
        g.ellipse_a(
            bx + bw * 0.3,
            by + bh - 8.0 * k,
            bw * 0.4,
            16.0 * k,
            Fill::Radial(ca(sk.accent, 22), ca(sk.accent, 0)),
            None,
        );
        g.unclip();
        g.rrect_line(bx + 1.0, by + 1.0, bw - 2.0, bh - 2.0, r - 1.0, wa(22), 1.0);
        g.line_a(
            bx + r,
            by + 18.5 * k,
            bx + bw - r,
            by + 18.5 * k,
            1.0,
            ka(200),
        );
        g.line_a(
            bx + r,
            by + 19.5 * k,
            bx + bw - r,
            by + 19.5 * k,
            1.0,
            wa(14),
        );
        // Title mark: a small glowing orb.
        let (ox, oy) = (bx + 11.0 * k, by + 9.5 * k);
        g.ellipse_a(
            ox - 5.0 * k,
            oy - 5.0 * k,
            10.0 * k,
            10.0 * k,
            Fill::Radial(ca(sk.accent, 150), ca(sk.accent, 0)),
            None,
        );
        g.ellipse_a(
            ox - 2.5 * k,
            oy - 2.5 * k,
            5.0 * k,
            5.0 * k,
            Fill::Radial(argb(sk.accent_hi), ca(sk.accent, 255)),
            None,
        );
        // LCD.
        let lc = l.lcd;
        g.translate(lc.left as f32, lc.top as f32);
        sk.display_panel(&g, (lc.right - lc.left) as f32, (lc.bottom - lc.top) as f32);
        g.translate(-(lc.left as f32), -(lc.top as f32));
        // Cover bezel.
        let c = l.cover;
        let (cx, cy, cw, ch) = (
            c.left as f32,
            c.top as f32,
            (c.right - c.left) as f32,
            (c.bottom - c.top) as f32,
        );
        g.rrect_a(
            cx - 3.0 * k,
            cy - 3.0 * k,
            cw + 6.0 * k,
            ch + 6.0 * k,
            4.0 * k,
            Fill::VA(argb(rgb(0x02, 0x02, 0x02)), tm(rgb(0x2C, 0x2E, 0x2F), 0.25)),
            Some(ka(255)),
        );
    }
    // Cover art (software bilinear scale into the bezel).
    let c = l.cover;
    let (cw, ch) = (c.right - c.left, c.bottom - c.top);
    match &s.art {
        Some(t) if t.width > 0 && t.height > 0 => {
            for y in 0..ch {
                for x in 0..cw {
                    let u = ((x as f32 + 0.5) / cw as f32 * t.width as f32 - 0.5)
                        .clamp(0.0, (t.width - 1) as f32);
                    let v = ((y as f32 + 0.5) / ch as f32 * t.height as f32 - 0.5)
                        .clamp(0.0, (t.height - 1) as f32);
                    let (x0, y0) = (u.floor() as u32, v.floor() as u32);
                    let (x1, y1) = ((x0 + 1).min(t.width - 1), (y0 + 1).min(t.height - 1));
                    let (fx, fy) = (u - x0 as f32, v - y0 as f32);
                    let p = |xx: u32, yy: u32| t.pixel(xx, yy);
                    let (a, b, cc, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
                    let mut out = 0xFF00_0000u32;
                    for ch_ in 0..3 {
                        let top = a[ch_] as f32 * (1.0 - fx) + b[ch_] as f32 * fx;
                        let bot = cc[ch_] as f32 * (1.0 - fx) + d[ch_] as f32 * fx;
                        out |= ((top * (1.0 - fy) + bot * fy) as u32).min(255) << (8 * ch_);
                    }
                    buf[((c.top + y) * wd + c.left + x) as usize] = out;
                }
            }
        }
        _ => {
            let g = G::new(dc);
            let (cx, cy, cw, ch) = (c.left as f32, c.top as f32, cw as f32, ch as f32);
            g.rect(
                cx,
                cy,
                cw,
                ch,
                Fill::Vertical(skin::mix(rgb(0x37, 0x39, 0x3A), sk.tint_deep, 0.2), skin::mix(rgb(0x13, 0x14, 0x14), sk.tint_deep, 0.3)),
            );
            let ink = ca(skin::mix(rgb(0xA6, 0xAA, 0xAC), sk.tint, 0.12), 140);
            let (mx, my, u) = (cx + cw / 2.0, cy + ch / 2.0, cw / 100.0);
            g.ellipse_a(
                mx - 17.0 * u,
                my + 6.0 * u,
                17.0 * u,
                13.0 * u,
                Fill::A(ink),
                None,
            );
            g.ellipse_a(
                mx + 6.0 * u,
                my + 1.0 * u,
                17.0 * u,
                13.0 * u,
                Fill::A(ink),
                None,
            );
            g.rect(mx - 1.6 * u, my - 24.0 * u, 2.8 * u, 37.0 * u, Fill::A(ink));
            g.rect(
                mx + 20.4 * u,
                my - 29.0 * u,
                2.8 * u,
                37.0 * u,
                Fill::A(ink),
            );
            g.poly_a(
                &[
                    (mx - 1.6 * u, my - 24.0 * u),
                    (mx + 23.2 * u, my - 29.0 * u),
                    (mx + 23.2 * u, my - 22.0 * u),
                    (mx - 1.6 * u, my - 17.0 * u),
                ],
                ink,
            );
        }
    }
    {
        // Glass gloss over the cover.
        let g = G::new(dc);
        let (cx, cy, cw, ch) = (c.left as f32, c.top as f32, cw as f32, ch as f32);
        g.clip_rrect(cx, cy, cw, ch, 0.0);
        g.ellipse_a(
            cx - cw * 0.4,
            cy - ch * 0.9,
            cw * 1.6,
            ch * 1.35,
            Fill::VA(wa(8), wa(46)),
            None,
        );
        g.unclip();
        g.rrect_line(cx, cy, cw, ch, 0.0, wa(30), 1.0);
    }
    crate::gfx::set_surface(None);
    // Title text (GDI), then restore the shape alpha.
    let alpha: Vec<u32> = buf.iter().map(|p| p & 0xFF00_0000).collect();
    let mut tr = RECT {
        left: l.body.left + (20.0 * k) as i32,
        top: l.body.top + (2.0 * k) as i32,
        right: l.pin.left - (6.0 * k) as i32,
        bottom: l.body.top + (18.0 * k) as i32,
    };
    win::text(
        dc,
        "Lime",
        &mut tr,
        sk.chrome_glyph,
        skin::font(Font::Caption),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    GdiFlush();
    for (p, a) in buf.iter_mut().zip(alpha.iter()) {
        *p = (*p & 0x00FF_FFFF) | a;
    }
    s.base = buf.to_vec();
}

fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 6000 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{:>2}:{:02}", s / 60, s % 60)
    }
}

/// Small round glossy button.
unsafe fn round_button(g: &G, r: &RECT, st: BtnState, accent: COLORREF, k: f32) {
    let (x, y, d) = (r.left as f32, r.top as f32, (r.right - r.left) as f32);
    if st != BtnState::Normal {
        let gl = 4.0 * k;
        g.ellipse_a(
            x - gl,
            y - gl,
            d + gl * 2.0,
            d + gl * 2.0,
            Fill::Glow(
                ca(accent, if st == BtnState::Down { 120 } else { 80 }),
                ca(accent, 0),
                d / (d + gl * 2.0),
            ),
            None,
        );
    }
    g.ellipse_a(x, y + 1.0, d, d, Fill::A(wa(20)), None);
    let td = mid().tint_deep;
    let tm = |v: u8, t: f32| argb(skin::mix(rgb(v, v, v), td, t));
    let fill = if st == BtnState::Down {
        Fill::Stops([(0.0, tm(0x06, 0.1)), (0.5, tm(0x10, 0.2)), (0.5, tm(0x15, 0.25)), (1.0, tm(0x25, 0.3))])
    } else {
        Fill::Stops([(0.0, tm(0x4E, 0.08)), (0.5, tm(0x20, 0.15)), (0.5, tm(0x0D, 0.3)), (1.0, tm(0x1E, 0.35))])
    };
    g.ellipse_a(x, y, d, d, fill, Some(ka(255)));
    g.ellipse_a(
        x + d * 0.18,
        y + d * 0.06,
        d * 0.64,
        d * 0.42,
        Fill::VA(wa(if st == BtnState::Down { 18 } else { 60 }), wa(0)),
        None,
    );
}

unsafe fn small_button(g: &G, r: &RECT, st: BtnState, accent: COLORREF) {
    if st == BtnState::Normal {
        return;
    }
    let (x, y, w_, h) = (
        r.left as f32,
        r.top as f32,
        (r.right - r.left) as f32,
        (r.bottom - r.top) as f32,
    );
    g.rrect_a(
        x,
        y,
        w_,
        h,
        3.0,
        Fill::VA(
            ca(accent, if st == BtnState::Down { 140 } else { 90 }),
            ca(accent, 30),
        ),
        Some(ca(accent, 180)),
    );
}

/// Render one frame into the surface and push it to the layered window.
unsafe fn frame(h: HWND) {
    let l = lay();
    let np = app::now_playing();
    let playing = app::is_playing();
    let cur_id = np.as_ref().map(|n| n.row.id);
    let accent = mid().accent;
    // Track change: indicators + cover.
    if with(|s| s.cur_id != cur_id).unwrap_or(false) {
        let info = cur_id
            .and_then(|id| app::with(|a| a.db.track(id).ok().flatten()).flatten())
            .map(|d| (d.bitrate, d.sample_rate, d.channels))
            .unwrap_or((None, None, None));
        with(|s| {
            s.cur_id = cur_id;
            s.info = info;
            s.art = None;
            s.art_for = None;
            s.marquee_x = 0.0;
        });
    }
    // Cover request (loader answers asynchronously).
    if let Some(id) = cur_id {
        let need = with(|s| s.art_for != Some(id)).unwrap_or(false);
        if need {
            let path = np.as_ref().map(|n| n.row.path.clone()).unwrap_or_default();
            with(|s| {
                if let Some(ld) = &s.loader {
                    match ld.request(id, path, ThumbSize::S160, 1) {
                        RequestStatus::Ready(t) => {
                            s.art = Some(t);
                            s.art_for = Some(id);
                        }
                        RequestStatus::NoArt => s.art_for = Some(id),
                        _ => {}
                    }
                } else {
                    s.art_for = Some(id);
                }
            });
        }
    }
    let mut dc_bits = None;
    with(|s| {
        let now = Instant::now();
        let dt = (now - s.last_frame).as_secs_f32().clamp(0.0, 0.1);
        s.last_frame = now;
        ensure_surface(s, l.w, l.h);
        let key = (
            l.w,
            l.h,
            s.art_for.filter(|_| s.art.is_some()),
            s.art.is_some(),
            skin::rev(),
        );
        if s.base_key != key || s.base.len() != (l.w * l.h) as usize {
            draw_base(s, &l);
            s.base_key = key;
        }
        let nbars = {
            let (bw, gap) = (
                (3.0 * l.k).round().max(2.0) as i32,
                (1.0 * l.k).round().max(1.0) as i32,
            );
            (((l.vis.right - l.vis.left) + gap) / (bw + gap)).max(1) as usize
        };
        update_vis(s, dt, nbars, playing);
        // Marquee.
        s.marquee_x += dt * 26.0 * l.k;
        let f = s.surf.as_ref().unwrap();
        dc_bits = Some((f.dc, f.bits, f.w, f.h));
    });
    let Some((dc, bits, wd, ht)) = dc_bits else {
        return;
    };
    GdiFlush();
    let buf = std::slice::from_raw_parts_mut(bits, (wd * ht) as usize);
    ST.with(|st| {
        let Ok(mut s) = st.try_borrow_mut() else {
            return;
        };
        buf.copy_from_slice(&s.base);
        let k = l.k;
        // Visualizer (colours follow the cover).
        let vkey = (s.art_for, s.art.is_some());
        if s.viz_for != Some(vkey) {
            let cover = s.art.as_ref().map(|t| crate::gpu::util::vivid(t.width, t.height, &t.bgra)).filter(|c| c[0] >= 0.0);
            s.viz = VizPal::new(cover);
            s.viz_for = Some(vkey);
        }
        let pal = s.viz;
        if s.prefs.scope {
            draw_scope(buf, wd as usize, &l.vis, &s.vis, k, &pal);
        } else {
            draw_spectrum(buf, wd as usize, &l.vis, &s.vis, k, &pal);
        }
        crate::gfx::set_surface(Some((dc, bits as *mut u8, wd, ht, wd * 4)));
        let sk = mid();
        {
            let g = G::new(dc);
            // Time.
            let (pos, len) = np
                .as_ref()
                .map(|n| (n.position_s, n.length_s))
                .unwrap_or((0.0, 0.0));
            let seek_frac = s
                .seek_drag
                .or_else(|| (len > 0.0).then(|| (pos / len) as f32));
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
            let th = (l.time.bottom - l.time.top) as f32 * 0.86;
            let tw = Skin::seven_seg_width(&t, th);
            let tx = l.time.right as f32 - tw - 2.0 * k;
            sk.seven_seg(&g, &t, tx, l.time.top as f32 + 1.0 * k, th);
            // Play state glyph left of the time.
            let (gx, gy) = (l.time.left as f32 + 3.0 * k, l.time.top as f32 + 4.0 * k);
            let lit = argb(sk.lcd_text);
            let dim = argb(sk.lcd_ghost);
            let paused = np.is_some() && !playing;
            g.poly_a(
                &[(gx, gy), (gx, gy + 7.0 * k), (gx + 6.0 * k, gy + 3.5 * k)],
                if playing { lit } else { dim },
            );
            g.rect(
                gx,
                gy + 10.0 * k,
                2.0 * k,
                7.0 * k,
                Fill::A(if paused { lit } else { dim }),
            );
            g.rect(
                gx + 3.5 * k,
                gy + 10.0 * k,
                2.0 * k,
                7.0 * k,
                Fill::A(if paused { lit } else { dim }),
            );
            g.rect(
                gx,
                gy + 20.0 * k,
                6.0 * k,
                5.0 * k,
                Fill::A(if np.is_none() { lit } else { dim }),
            );
            // Seek.
            let sr = l.seek;
            sk.lcd_seek(
                &g,
                sr.left as f32,
                sr.top as f32,
                (sr.right - sr.left) as f32,
                (sr.bottom - sr.top) as f32,
                seek_frac.filter(|_| np.is_some()),
            );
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
            let ink = |p: Part| {
                if st_of(p) == BtnState::Normal {
                    argb(skin::mix(sk.chrome_glyph, rgb(0xFF, 0xFF, 0xFF), 0.2))
                } else {
                    argb(sk.accent_hi)
                }
            };
            for (p, r) in [
                (Part::Prev, l.prev),
                (Part::Play, l.play),
                (Part::Stop, l.stop),
                (Part::Next, l.next),
            ] {
                round_button(&g, &r, st_of(p), accent, k);
                let (cx, cy) = (
                    (r.left + r.right) as f32 / 2.0,
                    (r.top + r.bottom) as f32 / 2.0,
                );
                let sc = (r.right - r.left) as f32 / (24.0 * k) * k * 0.82;
                match p {
                    Part::Prev => skin::draw_glyph(&g, Glyph::Prev, cx - 1.0 * k, cy, ink(p), sc),
                    Part::Next => skin::draw_glyph(&g, Glyph::Next, cx + 1.0 * k, cy, ink(p), sc),
                    Part::Play => {
                        let c = if playing { ca(accent, 255) } else { ink(p) };
                        if playing {
                            skin::draw_glyph(&g, Glyph::Pause, cx, cy, c, sc);
                        } else {
                            skin::draw_glyph(&g, Glyph::Play, cx + 1.0 * k, cy, c, sc);
                        }
                    }
                    _ => {
                        let q = 4.2 * sc;
                        g.rrect_a(
                            cx - q,
                            cy - q - 0.5,
                            q * 2.0,
                            q * 2.0,
                            1.0,
                            Fill::A(ink(p)),
                            None,
                        );
                    }
                }
            }
            // Volume.
            let vol = app::with(|a| a.settings.volume)
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            let vr = l.vol;
            sk.lcd_seek(
                &g,
                vr.left as f32,
                vr.top as f32,
                (vr.right - vr.left) as f32,
                (vr.bottom - vr.top) as f32,
                Some(vol),
            );
            let sp = l.spk;
            let (sx, sy, su) = (
                sp.left as f32,
                (sp.top + sp.bottom) as f32 / 2.0,
                (sp.right - sp.left) as f32 / 14.0,
            );
            let si = argb(skin::mix(sk.chrome_glyph, rgb(0, 0, 0), 0.15));
            g.poly_a(
                &[
                    (sx, sy - 2.5 * su),
                    (sx + 3.0 * su, sy - 2.5 * su),
                    (sx + 7.0 * su, sy - 6.0 * su),
                    (sx + 7.0 * su, sy + 6.0 * su),
                    (sx + 3.0 * su, sy + 2.5 * su),
                    (sx, sy + 2.5 * su),
                ],
                si,
            );
            if vol > 0.01 {
                g.ring_a(
                    sx + 5.5 * su,
                    sy - 4.0 * su,
                    6.0 * su,
                    8.0 * su,
                    1.2 * su,
                    ca(sk.accent, (120.0 + 135.0 * vol) as u8),
                );
            }
            // Title-bar buttons.
            let top = s.prefs.topmost;
            for (p, r) in [
                (Part::Pin, l.pin),
                (Part::Main, l.main),
                (Part::Close, l.close),
            ] {
                small_button(&g, &r, st_of(p), accent);
                let (cx, cy) = (
                    (r.left + r.right) as f32 / 2.0,
                    (r.top + r.bottom) as f32 / 2.0,
                );
                let c = if st_of(p) != BtnState::Normal {
                    argb(sk.accent_hi)
                } else {
                    argb(skin::mix(sk.chrome_glyph, rgb(0, 0, 0), 0.15))
                };
                match p {
                    Part::Pin => {
                        let c = if top { ca(accent, 255) } else { c };
                        if top {
                            g.ellipse_a(
                                cx - 5.0 * k,
                                cy - 5.0 * k,
                                10.0 * k,
                                10.0 * k,
                                Fill::Radial(ca(accent, 120), ca(accent, 0)),
                                None,
                            );
                        }
                        g.ellipse_a(
                            cx - 3.0 * k,
                            cy - 4.0 * k,
                            6.0 * k,
                            6.0 * k,
                            Fill::A(c),
                            None,
                        );
                        g.line_a(cx, cy + 1.5 * k, cx, cy + 4.5 * k, 1.4 * k, c);
                    }
                    Part::Main => {
                        g.rrect_line(cx - 4.0 * k, cy - 3.5 * k, 8.0 * k, 7.0 * k, 1.0, c, 1.0);
                        g.rect(
                            cx - 4.0 * k + 0.5,
                            cy - 3.5 * k + 0.5,
                            8.0 * k - 1.0,
                            2.0 * k,
                            Fill::A(c),
                        );
                    }
                    _ => {
                        let q = 3.2 * k;
                        g.line_a(cx - q, cy - q, cx + q, cy + q, 1.5 * k, c);
                        g.line_a(cx + q, cy - q, cx - q, cy + q, 1.5 * k, c);
                    }
                }
            }
        }
        crate::gfx::set_surface(None);
        // LCD text (GDI): marquee + indicators.
        let mq = l.marquee;
        let title = match &np {
            Some(n) => {
                let r = &n.row;
                let mut t = String::new();
                if !r.artist.is_empty() {
                    t.push_str(&r.artist);
                    t.push_str(" - ");
                }
                t.push_str(if r.title.is_empty() {
                    "Untitled"
                } else {
                    &r.title
                });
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
        let old = SelectObject(dc, font as HGDIOBJ);
        let wt: Vec<u16> = title.encode_utf16().collect();
        let mut sz: SIZE = zeroed();
        GetTextExtentPoint32W(dc, wt.as_ptr(), wt.len() as i32, &mut sz);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, sk.lcd_text);
        let avail = mq.right - mq.left;
        IntersectClipRect(dc, mq.left, mq.top, mq.right, mq.bottom);
        let ty = mq.top + ((mq.bottom - mq.top) - sz.cy) / 2;
        if sz.cx <= avail {
            TextOutW(dc, mq.left, ty, wt.as_ptr(), wt.len() as i32);
        } else {
            let sep = (40.0 * k) as i32;
            let period = (sz.cx + sep) as f32;
            // Pause briefly at the start of each pass.
            let hold = 60.0 * k;
            let cyc = s.marquee_x % (period + hold);
            let off = (cyc - hold).max(0.0) as i32;
            TextOutW(dc, mq.left - off, ty, wt.as_ptr(), wt.len() as i32);
            TextOutW(
                dc,
                mq.left - off + sz.cx + sep,
                ty,
                wt.as_ptr(),
                wt.len() as i32,
            );
        }
        SelectClipRgn(dc, null_mut());
        SelectObject(dc, old);
        // Indicators.
        let (kbps, hz, chn) = s.info;
        let small = skin::font(Font::Small);
        let ir = l.info;
        let mut x = ir.left;
        let item = |x: &mut i32, label: &str, on: bool| {
            let mut r = RECT {
                left: *x,
                top: ir.top,
                right: ir.right,
                bottom: ir.bottom,
            };
            let col = if on { sk.lcd_text } else { sk.lcd_ghost };
            win::text(
                dc,
                label,
                &mut r,
                col,
                small,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let t: Vec<u16> = label.encode_utf16().collect();
            let o = SelectObject(dc, small as HGDIOBJ);
            let mut z: SIZE = zeroed();
            GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut z);
            SelectObject(dc, o);
            *x += z.cx + (10.0 * k) as i32;
        };
        let has = np.is_some();
        item(
            &mut x,
            &format!(
                "{} KBPS",
                kbps.filter(|_| has).map_or("---".into(), |b| b.to_string())
            ),
            has && kbps.is_some(),
        );
        item(
            &mut x,
            &format!(
                "{} KHZ",
                hz.filter(|_| has).map_or("--".into(), |h| format!(
                    "{}",
                    (h as f32 / 1000.0).round() as u32
                ))
            ),
            has && hz.is_some(),
        );
        let stereo = chn.unwrap_or(2) >= 2;
        let mut rr = RECT {
            left: ir.left,
            top: ir.top,
            right: ir.right,
            bottom: ir.bottom,
        };
        win::text(
            dc,
            "STEREO",
            &mut rr,
            if has && stereo {
                sk.lcd_text
            } else {
                sk.lcd_ghost
            },
            small,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
        );
        let o = SelectObject(dc, small as HGDIOBJ);
        let st_: Vec<u16> = "STEREO".encode_utf16().collect();
        let mut z: SIZE = zeroed();
        GetTextExtentPoint32W(dc, st_.as_ptr(), st_.len() as i32, &mut z);
        SelectObject(dc, o);
        let mut rm = RECT {
            right: ir.right - z.cx - (8.0 * k) as i32,
            ..rr
        };
        win::text(
            dc,
            "MONO",
            &mut rm,
            if has && !stereo {
                sk.lcd_text
            } else {
                sk.lcd_ghost
            },
            small,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = x;
        GdiFlush();
        // Restore the window shape's alpha (GDI text clears it).
        for (p, b) in buf.iter_mut().zip(s.base.iter()) {
            *p = (*p & 0x00FF_FFFF) | (b & 0xFF00_0000);
        }
    });
    // Present.
    let mut wr: RECT = zeroed();
    GetWindowRect(h, &mut wr);
    let pt_dst = POINT {
        x: wr.left,
        y: wr.top,
    };
    let size = SIZE { cx: wd, cy: ht };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let screen = GetDC(null_mut());
    UpdateLayeredWindow(h, screen, &pt_dst, &size, dc, &pt_src, 0, &blend, ULW_ALPHA);
    ReleaseDC(null_mut(), screen);
}

// ---------------------------------------------------------------- input ---

fn context_menu(h: HWND, x: i32, y: i32) {
    let (top, scope) = with(|s| (s.prefs.topmost, s.prefs.scope)).unwrap_or((false, false));
    unsafe {
        let m = CreatePopupMenu();
        let item = |id: usize, t: &str, flags: u32| {
            let t = w(t);
            AppendMenuW(m, MF_STRING | flags, id, t.as_ptr());
        };
        item(
            ID_M_PLAY,
            if app::is_playing() { "&Pause" } else { "&Play" },
            0,
        );
        item(ID_M_STOP, "&Stop", 0);
        item(ID_M_PREV, "Pre&vious", 0);
        item(ID_M_NEXT, "&Next", 0);
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        item(
            ID_M_SPECTRUM,
            "Spectrum &Analyzer",
            if scope { 0 } else { MF_CHECKED },
        );
        item(
            ID_M_SCOPE,
            "&Oscilloscope",
            if scope { MF_CHECKED } else { 0 },
        );
        item(ID_M_TOP, "Always on &Top", if top { MF_CHECKED } else { 0 });
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        item(ID_M_MAIN, "Show &Main Window\tCtrl+M", 0);
        item(ID_M_EXIT, "E&xit", 0);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, h, null());
        DestroyMenu(m);
        match cmd as usize {
            ID_M_PLAY => app::play_pause(),
            ID_M_STOP => app::stop(),
            ID_M_PREV => app::prev(),
            ID_M_NEXT => app::next(),
            ID_M_SPECTRUM | ID_M_SCOPE => {
                with(|s| s.prefs.scope = cmd as usize == ID_M_SCOPE);
                save_prefs();
            }
            ID_M_TOP => set_topmost(!top),
            ID_M_MAIN => show_main(),
            ID_M_EXIT => {
                show_main();
                PostMessageW(ui(|u| u.main), WM_CLOSE, 0, 0);
            }
            _ => {}
        }
    }
}

fn seek_frac(l: &Lay, x: i32) -> f32 {
    ((x - l.seek.left) as f32 / (l.seek.right - l.seek.left).max(1) as f32).clamp(0.0, 1.0)
}

fn set_vol_at(l: &Lay, x: i32) {
    let v = ((x - l.vol.left) as f32 / (l.vol.right - l.vol.left).max(1) as f32).clamp(0.0, 1.0);
    app::set_volume(v);
    win::set_volume_ui(v);
}

fn click(p: Part) {
    match p {
        Part::Pin => {
            let on = with(|s| s.prefs.topmost).unwrap_or(false);
            set_topmost(!on);
        }
        Part::Main | Part::Close => show_main(),
        Part::Prev => app::prev(),
        Part::Play => app::play_pause(),
        Part::Stop => app::stop(),
        Part::Next => app::next(),
        Part::Vis => {
            with(|s| s.prefs.scope = !s.prefs.scope);
            save_prefs();
        }
        Part::Time => {
            with(|s| s.remaining = !s.remaining);
        }
        Part::Seek | Part::Volume => {}
    }
    if ui(|u| u.transport) != null_mut() {
        unsafe { InvalidateRect(ui(|u| u.transport), null(), 0) };
    }
}

unsafe extern "system" fn mini_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let pt = || {
        (
            (lp & 0xFFFF) as i16 as i32,
            ((lp >> 16) & 0xFFFF) as i16 as i32,
        )
    };
    match msg {
        // Skin switched: rebuild the static chrome and show it now (the
        // layered window is never invalidated, it is pushed each frame).
        m if m == skin::wm_skin() => {
            with(|s| s.base_key = (0, 0, None, false, 0));
            if IsWindowVisible(h) != 0 && IsIconic(h) == 0 {
                frame(h);
            }
            0
        }
        WM_NCHITTEST => {
            let (sx, sy) = pt();
            let mut wr: RECT = zeroed();
            GetWindowRect(h, &mut wr);
            let (x, y) = (sx - wr.left, sy - wr.top);
            let l = lay();
            if part_at(&l, x, y).is_some() {
                HTCLIENT as LRESULT
            } else if inside(&l.body, x, y) {
                HTCAPTION as LRESULT
            } else {
                HTNOWHERE as LRESULT
            }
        }
        WM_NCLBUTTONDBLCLK => 0,
        WM_NCRBUTTONUP => {
            let (x, y) = pt();
            context_menu(h, x, y);
            0
        }
        WM_RBUTTONUP => {
            let mut p = POINT {
                x: pt().0,
                y: pt().1,
            };
            ClientToScreen(h, &mut p);
            context_menu(h, p.x, p.y);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = pt();
            let l = lay();
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: h,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut tme);
            let down = with(|s| s.down).flatten();
            match down {
                Some(Part::Seek) => {
                    with(|s| s.seek_drag = Some(seek_frac(&l, x)));
                }
                Some(Part::Volume) => set_vol_at(&l, x),
                _ => {}
            }
            let hp = part_at(&l, x, y);
            with(|s| s.hot = hp);
            0
        }
        WM_MOUSELEAVE => {
            with(|s| s.hot = None);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = pt();
            let l = lay();
            let p = part_at(&l, x, y);
            with(|s| s.down = p);
            if p.is_some() {
                SetCapture(h);
            }
            match p {
                Some(Part::Seek) => {
                    with(|s| s.seek_drag = Some(seek_frac(&l, x)));
                }
                Some(Part::Volume) => set_vol_at(&l, x),
                _ => {}
            }
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = pt();
            let l = lay();
            let (down, drag) =
                with(|s| (s.down.take(), s.seek_drag.take())).unwrap_or((None, None));
            ReleaseCapture();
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
            0
        }
        WM_CAPTURECHANGED => {
            with(|s| {
                s.down = None;
                s.seek_drag = None;
            });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let v =
                (app::with(|a| a.settings.volume).unwrap_or(1.0) + delta * 0.05).clamp(0.0, 1.0);
            app::set_volume(v);
            win::set_volume_ui(v);
            0
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(0x11) < 0;
            match wp as u16 {
                VK_SPACE => app::play_pause(),
                VK_LEFT if ctrl => app::prev(),
                VK_RIGHT if ctrl => app::next(),
                0x4D if ctrl => show_main(),
                VK_ESCAPE => show_main(),
                _ => return DefWindowProcW(h, msg, wp, lp),
            }
            0
        }
        WM_MOVING => {
            // Snap the body to the work-area edges.
            let r = &mut *(lp as *mut RECT);
            let l = lay();
            let snap = (14.0 * l.k) as i32;
            let body = RECT {
                left: r.left + l.body.left,
                top: r.top + l.body.top,
                right: r.left + l.body.right,
                bottom: r.top + l.body.bottom,
            };
            let wa_ = work_area(&body);
            let mut dx = 0;
            let mut dy = 0;
            if (body.left - wa_.left).abs() < snap {
                dx = wa_.left - body.left;
            } else if (body.right - wa_.right).abs() < snap {
                dx = wa_.right - body.right;
            }
            if (body.top - wa_.top).abs() < snap {
                dy = wa_.top - body.top;
            } else if (body.bottom - wa_.bottom).abs() < snap {
                dy = wa_.bottom - body.bottom;
            }
            r.left += dx;
            r.right += dx;
            r.top += dy;
            r.bottom += dy;
            1
        }
        WM_EXITSIZEMOVE => {
            remember_pos(h);
            save_prefs();
            0
        }
        WM_TIMER if wp == TIMER_FRAME => {
            if IsWindowVisible(h) != 0 && IsIconic(h) == 0 {
                frame(h);
            }
            0
        }
        WM_TIMER if wp == TIMER_OPEN => 0,
        WM_APP_MINI_ART => {
            // A cover finished loading: take it from the memory cache.
            let want = with(|s| s.cur_id.filter(|id| s.art_for != Some(*id))).flatten();
            if let (Some(id), Some(np)) = (want, app::now_playing()) {
                with(|s| {
                    if let Some(ld) = &s.loader {
                        match ld.cached(std::path::Path::new(&np.row.path), ThumbSize::S160) {
                            Some(Some(t)) => {
                                s.art = Some(t);
                                s.art_for = Some(id);
                            }
                            Some(None) => s.art_for = Some(id),
                            None => {}
                        }
                    }
                });
            }
            0
        }
        WM_DPICHANGED => {
            with(|s| s.base_key = (0, 0, None, false, 0));
            let l = lay();
            let r = &*(lp as *const RECT);
            SetWindowPos(
                h,
                null_mut(),
                r.left,
                r.top,
                l.w,
                l.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            0
        }
        WM_CLOSE => {
            show_main();
            0
        }
        WM_DESTROY => {
            remember_pos(h);
            save_prefs();
            let l = with(|s| s.loader.take()).flatten();
            drop(l);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
