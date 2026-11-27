//! about: the About Lime box — a custom-drawn black glass popup over the
//! main window.
//!
//! * Top: the Lime disc spinning slowly on a small glowing stage under fixed
//!   lighting (specular cap + a sweeping sheen); faint spectrum bars from
//!   the playback tap pulse behind it while music plays. Five quick clicks
//!   on the disc spin it up with a lime-juice splash.
//! * Name, version badge, build date and build id; an LCD block with GPU,
//!   audio output, Windows version and library size; auto-scrolling
//!   credits (pauses on hover, wheel-scrollable).
//! * Buttons are real owner-drawn BUTTON controls (screen-reader names,
//!   Tab / Enter / Space); Esc, the close box or a click outside closes.
//!
//! Rendering: everything static is painted once into an off-screen layer;
//! each animation frame copies the stage and credits areas from it into the
//! frame buffer and draws only the moving parts (GDI+). The frame timer runs
//! only while the box is visible and the main window is not minimised.
//!
//! Debug: `--open-dialog about` (add `demo` before it and `LIME_VIS_SYNTH=1`
//! or `LIME_NP_DEMO=1` for spectrum bars); `about-splash` fires the easter
//! egg, `about-licenses` opens the Licenses viewer.

pub(crate) mod info;
mod licenses;

pub use info::SysInfo;

use crate::gfx::{self, ca, wa, Fill, G};
use crate::gpu::util::Dib;
use crate::skin::{self, Font};
use crate::viz::Analyzer;
use crate::win::{px, ui, w};
use std::cell::{OnceCell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus as gp;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Embedded at build time by `build.rs` with the same generator lime-pack
/// uses for the shipped files.
pub const LICENSE: &str = include_str!(concat!(env!("OUT_DIR"), "/LICENSE.txt"));
pub const NOTICES: &str = include_str!(concat!(env!("OUT_DIR"), "/THIRD-PARTY-NOTICES.txt"));

const CLASS: &str = "LimeAbout";
const PW: f32 = 520.0;
const PH: f32 = 660.0;
const TIMER: usize = 1;
const FADE_S: f32 = 0.15;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const LIME: COLORREF = rgb(0x9E, 0xF0, 0x1A);
const LIME_HI: COLORREF = rgb(0xCB, 0xFF, 0x6A);
const LIME_LO: COLORREF = rgb(0x4C, 0x86, 0x06);
const TEAL: COLORREF = rgb(0x2C, 0xD4, 0xB8);
const INK: COLORREF = rgb(0x0A, 0x14, 0x04);
const TEXT: COLORREF = rgb(0xE6, 0xEC, 0xE6);
const DIM: COLORREF = rgb(0x8A, 0x96, 0x8E);
const FAINT: COLORREF = rgb(0x5E, 0x6A, 0x63);
const CREDITS_BG: COLORREF = rgb(0x06, 0x08, 0x07);
/// DWM border: a dim lime keyline around the rounded window.
const BORDER: COLORREF = rgb(0x3E, 0x6A, 0x12);

// ------------------------------------------------------------- layout ---
// 96-dpi units.
const DISC_CY: f32 = 94.0;
const DISC_R: f32 = 62.0;
const STAGE_Y: f32 = 168.0;
const STAGE_H: f32 = 200.0;
const TITLE_Y: f32 = 192.0;
const LCD: (f32, f32, f32, f32) = (24.0, 302.0, 472.0, 96.0);
const CREDITS: (f32, f32, f32, f32) = (24.0, 410.0, 472.0, 112.0);
const ROW1_Y: f32 = 536.0;
const ROW2_Y: f32 = 574.0;
const FOOT_Y: f32 = 608.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Close,
    Updates,
    Licenses,
    Copy,
    Website,
    Source,
    Bug,
}

impl Act {
    fn id(self) -> usize {
        100 + self as usize
    }
    fn from_id(id: usize) -> Option<Act> {
        BUTTONS.iter().map(|b| b.0).find(|a| a.id() == id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Glass,
    Link,
    CloseBox,
}

/// (action, label = accessible name, style). Tab order is this order.
const BUTTONS: [(Act, &str, Style); 7] = [
    (Act::Updates, "Check for Updates", Style::Glass),
    (Act::Licenses, "Licenses\u{2026}", Style::Glass),
    (Act::Copy, "Copy details", Style::Glass),
    (Act::Website, "Website", Style::Link),
    (Act::Source, "Source code", Style::Link),
    (Act::Bug, "Report a bug", Style::Link),
    (Act::Close, "Close", Style::CloseBox),
];

/// The URL behind a link button (all from `lime_update::links`).
fn url_for(a: Act) -> Option<String> {
    use lime_update::links;
    match a {
        Act::Website => Some(links::PROJECT_URL.to_string()),
        Act::Source => Some(links::REPO_URL.to_string()),
        Act::Bug => Some(links::NEW_ISSUE_URL.to_string()),
        _ => None,
    }
}

struct Particle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    max: f32,
    size: f32,
    color: COLORREF,
}

struct St {
    hwnd: HWND,
    stat: Option<Dib>,
    frame: Option<Dib>,
    credits: Option<Dib>,
    /// Height of one copy of the credits text (the strip holds it twice).
    credits_h: i32,
    body: Vec<u8>,
    body_bmp: *mut gp::GpBitmap,
    body_px: i32,
    angle: f32,
    spin: f32,
    t: f32,
    last: Instant,
    opened: Instant,
    fade_done: bool,
    an: Analyzer,
    tap: Option<Arc<lime_audio::SampleTap>>,
    synth: bool,
    bars_on: bool,
    clicks: Vec<Instant>,
    parts: Vec<Particle>,
    ring: f32,
    scroll: f32,
    hover_credits: bool,
    wheel_hold: f32,
    buttons: Vec<(HWND, Act, Style)>,
    hot: HWND,
    info: SysInfo,
    copied: Option<Instant>,
    note: Option<(String, Instant)>,
    timer_on: bool,
    /// Debug: fire the splash at this many seconds after opening.
    splash_at: Option<f32>,
    /// Frame period in ms (16 while something moves fast, else 33).
    period: u32,
    drawn_scroll: f32,
    last_focus: HWND,
}

impl Drop for St {
    fn drop(&mut self) {
        if !self.body_bmp.is_null() {
            unsafe { gp::GdipDisposeImage(self.body_bmp as *mut gp::GpImage) };
        }
    }
}

thread_local! {
    static ST: RefCell<Option<Box<St>>> = const { RefCell::new(None) };
    static FONTS: RefCell<Vec<((i32, i32, bool), HFONT)>> = const { RefCell::new(Vec::new()) };
    static GPU: OnceCell<String> = const { OnceCell::new() };
    static OS: OnceCell<String> = const { OnceCell::new() };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(|s| f(s))))
}

fn hwnd() -> Option<HWND> {
    with(|s| s.hwnd).filter(|h| !h.is_null() && unsafe { IsWindow(*h) } != 0)
}

/// Tahoma at `h` (96-dpi px); `aa` = grayscale anti-aliasing (for masks).
fn font(h: f32, weight: i32, aa: bool) -> HFONT {
    let hp = px(h).max(6);
    FONTS.with(|c| {
        if let Some(f) = c.borrow().iter().find(|e| e.0 == (hp, weight, aa)).map(|e| e.1) {
            return f;
        }
        let mut lf: LOGFONTW = unsafe { zeroed() };
        lf.lfHeight = -hp;
        lf.lfWeight = weight;
        lf.lfCharSet = DEFAULT_CHARSET as u8;
        lf.lfQuality = if aa { ANTIALIASED_QUALITY as u8 } else { CLEARTYPE_QUALITY as u8 };
        lf.lfOutPrecision = OUT_TT_PRECIS as u8;
        for (i, ch) in skin::FONT_FACE.encode_utf16().take(31).enumerate() {
            lf.lfFaceName[i] = ch;
        }
        let f = unsafe { CreateFontIndirectW(&lf) };
        c.borrow_mut().push(((hp, weight, aa), f));
        f
    })
}

fn k() -> f32 {
    px(100.0) as f32 / 100.0
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> RECT {
    RECT { left: px(x), top: px(y), right: px(x + w), bottom: px(y + h) }
}

// --------------------------------------------------------------- open ---

/// Show the About box (or bring it forward).
pub fn open() {
    if let Some(h) = hwnd() {
        unsafe { SetForegroundWindow(h) };
        return;
    }
    unsafe { create() };
}

pub fn close() {
    licenses::close();
    if let Some(h) = hwnd() {
        unsafe { DestroyWindow(h) };
    }
}

/// Debug hooks (`--open-dialog about-…`).
pub fn debug(name: &str) {
    match name {
        "about-splash" => {
            open();
            with(|s| s.splash_at = Some(2.0));
        }
        "about-licenses" => {
            open();
            licenses::open(hwnd());
        }
        n if n.starts_with("about-licenses:") => {
            open();
            licenses::open(hwnd());
            licenses::search(&n[15..]);
        }
        _ => open(),
    }
}

fn gather_info() -> SysInfo {
    let gpu = GPU.with(|c| c.get_or_init(info::probe::gpu).clone());
    let os = OS.with(|c| c.get_or_init(info::probe::os).clone());
    let secrets = info::secrets();
    let (dev, fmt) = crate::app::with(|a| a.engine.as_ref().map(|e| (e.current_device(), e.device_format())))
        .flatten()
        .map(|(d, (rate, ch))| {
            let d = info::scrub(&d.unwrap_or_default(), &secrets);
            let f = if rate > 0 { format!("{} \u{00B7} {} \u{00B7} 32-bit float mix", info::khz(rate), info::channels(ch)) } else { String::new() };
            (d, f)
        })
        .unwrap_or_default();
    let (tot, albums) = crate::app::with(|a| (a.db.totals(None).unwrap_or_default(), a.db.album_count().unwrap_or(0))).unwrap_or_default();
    SysInfo { gpu, audio_device: dev, audio_format: fmt, os, songs: tot.count, albums, bytes: tot.size, duration_ms: tot.duration_ms }
}

unsafe fn create() {
    static REG: std::sync::Once = std::sync::Once::new();
    let hinst = GetModuleHandleW(null());
    let cls = w(CLASS);
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(proc_),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
    });
    let main = ui(|u| u.main);
    let mut r: RECT = zeroed();
    GetWindowRect(main, &mut r);
    let (ww, wh) = (px(PW), px(PH));
    // Centre on the main window, kept on its monitor's work area.
    let mut x = r.left + (r.right - r.left - ww) / 2;
    let mut y = r.top + (r.bottom - r.top - wh) / 2;
    let mon = windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(main, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(mon, &mut mi) != 0 {
        let wa_ = mi.rcWork;
        x = x.clamp(wa_.left, (wa_.right - ww).max(wa_.left));
        y = y.clamp(wa_.top, (wa_.bottom - wh).max(wa_.top));
    }
    let title = w("About Lime");
    let h = CreateWindowExW(WS_EX_LAYERED, cls.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, x, y, ww, wh, main, null_mut(), hinst, null());
    if h.is_null() {
        return;
    }
    SetLayeredWindowAttributes(h, 0, 0, LWA_ALPHA);
    let dwm = windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let round: u32 = 2; // DWMWCP_ROUND
    dwm(h, 33, &round as *const u32 as *const _, 4);
    let border: u32 = BORDER;
    dwm(h, 34, &border as *const u32 as *const _, 4);
    let dark: u32 = 1;
    dwm(h, 20, &dark as *const u32 as *const _, 4);

    let size = px(DISC_R * 2.0);
    let body = premultiplied_bgra(&crate::icon::render_body(size as u32));
    let synth = std::env::var_os("LIME_VIS_SYNTH").is_some() || std::env::var_os("LIME_NP_DEMO").is_some();
    let st = St {
        hwnd: h,
        stat: None,
        frame: None,
        credits: None,
        credits_h: 0,
        body,
        body_bmp: null_mut(),
        body_px: size,
        angle: 0.0,
        spin: 0.0,
        t: 0.0,
        last: Instant::now(),
        opened: Instant::now(),
        fade_done: false,
        an: Analyzer::new(),
        tap: None,
        synth,
        bars_on: false,
        clicks: Vec::new(),
        parts: Vec::new(),
        ring: 0.0,
        scroll: 0.0,
        hover_credits: false,
        wheel_hold: 0.0,
        buttons: Vec::new(),
        hot: null_mut(),
        info: gather_info(),
        copied: None,
        note: None,
        timer_on: false,
        splash_at: None,
        period: 16,
        drawn_scroll: -1.0,
        last_focus: null_mut(),
    };
    ST.with(|s| *s.borrow_mut() = Some(Box::new(st)));
    with(|s| {
        let mut bmp = null_mut();
        gp::GdipCreateBitmapFromScan0(s.body_px, s.body_px, s.body_px * 4, 0xE200B /* 32bppPARGB */, s.body.as_mut_ptr(), &mut bmp);
        s.body_bmp = bmp;
    });

    // Buttons.
    let btn = w("BUTTON");
    let mut list = Vec::new();
    let gw = (LCD.2 - 2.0 * 10.0) / 3.0;
    let lw = 124.0;
    let lx0 = (PW - (3.0 * lw + 2.0 * 6.0)) / 2.0;
    for (i, (act, label, style)) in BUTTONS.iter().enumerate() {
        let r = match style {
            Style::Glass => rect(LCD.0 + i as f32 * (gw + 10.0), ROW1_Y, gw, 30.0),
            Style::Link => rect(lx0 + (i - 3) as f32 * (lw + 6.0), ROW2_Y, lw, 24.0),
            Style::CloseBox => rect(PW - 40.0, 10.0, 28.0, 28.0),
        };
        let t = w(label);
        let b = CreateWindowExW(0, btn.as_ptr(), t.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32, r.left, r.top, r.right - r.left, r.bottom - r.top, h, act.id() as HMENU, hinst, null());
        SetWindowSubclass(b, Some(btn_proc), 1, 0);
        list.push((b, *act, *style));
    }
    with(|s| s.buttons = list);
    rebuild();
    ShowWindow(h, SW_SHOW);
    SetForegroundWindow(h);
    if let Some(b) = with(|s| s.buttons.first().map(|b| b.0)).flatten() {
        SetFocus(b);
    }
}

/// Straight RGBA → premultiplied BGRA.
fn premultiplied_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        let a = p[3] as u32;
        let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        out.extend_from_slice(&[m(p[2]), m(p[1]), m(p[0]), p[3]]);
    }
    out
}

// ------------------------------------------------------------ credits ---

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Heading,
    Name,
    Desc,
    Gap,
}

/// Key open-source projects: (crate in the notices, display name, what it
/// does). Only those actually present in the embedded notices are listed.
const BUILT_WITH: &[(&str, &str, &str)] = &[
    ("", "Rust", "The language and standard library Lime is written in"),
    ("symphonia", "Symphonia", "Pure-Rust audio decoding"),
    ("lofty", "Lofty", "Reading and writing audio metadata"),
    ("libsqlite3-sys", "SQLite", "The embedded database behind the library (via rusqlite)"),
    ("cpal", "cpal", "Low-level audio output"),
    ("rubato", "Rubato", "High-quality sample-rate conversion"),
    ("ebur128", "ebur128", "EBU R 128 loudness measurement for Volume Leveling"),
    ("flacenc", "flacenc", "FLAC encoding for CD imports"),
    ("claxon", "Claxon", "FLAC decoding"),
    ("image", "image", "Album artwork decoding and scaling"),
    ("ureq", "ureq", "A small, safe HTTPS client"),
    ("rustls", "rustls", "Modern TLS written in Rust"),
    ("ring", "ring", "Cryptographic primitives"),
    ("ed25519-dalek", "ed25519-dalek", "Signature checks for updates"),
    ("windows", "windows-rs", "Rust bindings for the Windows API"),
    ("serde", "serde", "Serialization framework"),
    ("notify", "notify", "Watching music folders for changes"),
    ("rayon", "Rayon", "Data parallelism for scans and encodes"),
];

fn credit_lines() -> Vec<(String, Line)> {
    let present: Vec<String> = lime_update::notices::parse(NOTICES).into_iter().map(|n| n.name).collect();
    let total = present.len();
    let mut v: Vec<(String, Line)> = vec![
        ("The Lime project".into(), Line::Heading),
        ("Designed, written and tested by the Lime contributors.".into(), Line::Desc),
        (String::new(), Line::Gap),
        ("Built with".into(), Line::Heading),
    ];
    let mut shown = 0;
    for (krate, name, what) in BUILT_WITH {
        if !krate.is_empty() && !present.iter().any(|p| p == krate) {
            continue;
        }
        if !krate.is_empty() {
            shown += 1;
        }
        v.push((name.to_string(), Line::Name));
        v.push((what.to_string(), Line::Desc));
    }
    if total > shown {
        v.push((String::new(), Line::Gap));
        v.push((format!("\u{2026}and {} more open-source crates.", total - shown), Line::Desc));
        v.push(("See Licenses for every component.".into(), Line::Desc));
    }
    v.push((String::new(), Line::Gap));
    v.push(("Thank you".into(), Line::Heading));
    v.push(("To everyone who tests alpha builds, reports bugs".into(), Line::Desc));
    v.push(("and keeps open-source software going.".into(), Line::Desc));
    v.push((String::new(), Line::Gap));
    v.push((String::new(), Line::Gap));
    v
}

unsafe fn build_credits(cw: i32, view_h: i32) -> (Option<Dib>, i32) {
    let lines = credit_lines();
    let lh = |l: Line| match l {
        Line::Heading => px(22.0),
        Line::Name => px(15.0),
        Line::Desc => px(17.0),
        Line::Gap => px(12.0),
    };
    let content: i32 = px(14.0) + lines.iter().map(|l| lh(l.1)).sum::<i32>();
    let Some(d) = Dib::new(cw, content * 2 + view_h) else { return (None, 0) };
    let full = RECT { left: 0, top: 0, right: cw, bottom: d.h };
    crate::win::fill(d.dc, &full, CREDITS_BG);
    for copy in 0..3 {
        let mut y = px(14.0) + copy * content;
        if y > d.h {
            break;
        }
        for (t, l) in &lines {
            let h = lh(*l);
            let mut r = RECT { left: px(8.0), top: y, right: cw - px(8.0), bottom: y + h };
            let (c, f) = match l {
                Line::Heading => (LIME, font(13.0, 700, false)),
                Line::Name => (TEXT, font(11.5, 700, false)),
                Line::Desc => (DIM, font(11.0, 400, false)),
                Line::Gap => (DIM, font(11.0, 400, false)),
            };
            crate::win::text(d.dc, t, &mut r, c, f, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            y += h;
        }
    }
    (Some(d), content)
}

// -------------------------------------------------------- static layer ---

/// Re-render the static layer, the credits strip and the frame.
unsafe fn rebuild() {
    let Some(h) = hwnd() else { return };
    let mut cr: RECT = zeroed();
    GetClientRect(h, &mut cr);
    let (cw, ch) = (cr.right.max(1), cr.bottom.max(1));
    let need = with(|s| s.stat.as_ref().is_none_or(|d| d.w != cw || d.h != ch)).unwrap_or(true);
    if need {
        let (Some(a), Some(b)) = (Dib::new(cw, ch), Dib::new(cw, ch)) else { return };
        let cr_ = rect(CREDITS.0, CREDITS.1, CREDITS.2, CREDITS.3);
        let (cd, chh) = build_credits(cr_.right - cr_.left - 2, cr_.bottom - cr_.top - 2);
        with(|s| {
            s.stat = Some(a);
            s.frame = Some(b);
            s.credits = cd;
            s.credits_h = chh;
        });
    }
    let Some(ok) = with(|s| {
        let Some(d) = s.stat.as_mut() else { return false };
        paint_static(d, &s.info, s.note.as_ref().map(|n| n.0.as_str()));
        true
    }) else {
        return;
    };
    if ok {
        with(|s| {
            if let (Some(st), Some(fr)) = (s.stat.as_ref(), s.frame.as_ref()) {
                BitBlt(fr.dc, 0, 0, st.w, st.h, st.dc, 0, 0, SRCCOPY);
            }
            draw_dynamic(s, true);
        });
        InvalidateRect(h, null(), 0);
        for b in with(|s| s.buttons.iter().map(|b| b.0).collect::<Vec<_>>()).unwrap_or_default() {
            InvalidateRect(b, null(), 0);
        }
    }
}

/// Text drawn through a grayscale mask with a soft glow and a vertical
/// gradient fill, composited straight into `d`'s pixels.
#[allow(clippy::too_many_arguments)]
unsafe fn glow_text(d: &mut Dib, s: &str, f: HFONT, r: RECT, top: COLORREF, bot: COLORREF, glow: COLORREF, glow_a: f32, blur: i32) {
    let pad = blur * 2;
    let (mw, mh) = (r.right - r.left + pad * 2, r.bottom - r.top + pad * 2);
    let Some(m) = Dib::new(mw, mh) else { return };
    m.clear();
    let mut tr = RECT { left: pad, top: pad, right: mw - pad, bottom: mh - pad };
    crate::win::text(m.dc, s, &mut tr, rgb(255, 255, 255), f, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
    let cov: Vec<f32> = m.bytes().chunks_exact(4).map(|p| p[1] as f32 / 255.0).collect();
    // Glow: three box-blur passes.
    let mut g = cov.clone();
    let (uw, uh) = (mw as usize, mh as usize);
    for _ in 0..3 {
        g = box_blur(&g, uw, uh, blur.max(1) as usize);
    }
    // Glyph extent for the gradient.
    let rows: Vec<usize> = (0..uh).filter(|&y| cov[y * uw..(y + 1) * uw].iter().any(|&c| c > 0.3)).collect();
    let (y0, y1) = (rows.first().copied().unwrap_or(0) as f32, rows.last().copied().unwrap_or(uh) as f32);
    let (ox, oy) = (r.left - pad, r.top - pad);
    let (dw, dh) = (d.w, d.h);
    let px_ = d.bytes_mut();
    let c3 = |c: COLORREF| [(c >> 16 & 0xFF) as f32, (c >> 8 & 0xFF) as f32, (c & 0xFF) as f32];
    let (gt, gb, gg) = (c3(top), c3(bot), c3(glow));
    for y in 0..uh {
        let dy = oy + y as i32;
        if dy < 0 || dy >= dh {
            continue;
        }
        let t = ((y as f32 - y0) / (y1 - y0).max(1.0)).clamp(0.0, 1.0);
        let fill = [gt[0] + (gb[0] - gt[0]) * t, gt[1] + (gb[1] - gt[1]) * t, gt[2] + (gb[2] - gt[2]) * t];
        for x in 0..uw {
            let dx = ox + x as i32;
            if dx < 0 || dx >= dw {
                continue;
            }
            let i = (dy * dw + dx) as usize * 4;
            let j = y * uw + x;
            let ga = (g[j] * glow_a).min(1.0);
            let a = cov[j];
            if ga <= 0.002 && a <= 0.002 {
                continue;
            }
            for c in 0..3 {
                let mut v = px_[i + c] as f32;
                v += (gg[c] - v) * ga;
                v += (fill[c] - v) * a;
                px_[i + c] = v.clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn box_blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let n = (2 * r + 1) as f32;
    let mut tmp = vec![0.0; src.len()];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let mut acc: f32 = (0..=r).map(|i| row[i.min(w - 1)]).sum::<f32>() + row[0] * r as f32;
        for x in 0..w {
            tmp[y * w + x] = acc / n;
            let add = row[(x + r + 1).min(w - 1)];
            let sub = row[x.saturating_sub(r)];
            acc += add - sub;
        }
    }
    let mut out = vec![0.0; src.len()];
    for x in 0..w {
        let col = |y: usize| tmp[y.min(h - 1) * w + x];
        let mut acc: f32 = (0..=r).map(col).sum::<f32>() + col(0) * r as f32;
        for y in 0..h {
            out[y * w + x] = acc / n;
            acc += col(y + r + 1) - col(y.saturating_sub(r));
        }
    }
    out
}

unsafe fn paint_static(d: &mut Dib, inf: &SysInfo, note: Option<&str>) {
    let (ww, wh) = (d.w as f32, d.h as f32);
    let k = k();
    let sk = skin::cur();
    {
        let g = G::new(d.dc);
        // Black glass body: lifted gloss over the stage, deep black below.
        g.rect(0.0, 0.0, ww, wh, Fill::Vertical(rgb(0x0F, 0x13, 0x12), rgb(0x06, 0x08, 0x07)));
        g.rect(0.0, 0.0, ww, px(STAGE_H) as f32, Fill::Stops([(0.0, gfx::argb(rgb(0x22, 0x28, 0x25))), (0.55, gfx::argb(rgb(0x12, 0x16, 0x14))), (0.85, gfx::argb(rgb(0x0E, 0x12, 0x11))), (1.0, gfx::argb(rgb(0x0E, 0x12, 0x11)))]));
        // Ambient lime and teal light pooling around the stage.
        let cx = ww / 2.0;
        g.ellipse_a(cx - 230.0 * k, (STAGE_Y - 120.0) * k, 460.0 * k, 240.0 * k, Fill::Glow(ca(LIME, 26), ca(LIME, 0), 0.0), None);
        g.ellipse_a(cx - 120.0 * k, (STAGE_Y - 40.0) * k, 240.0 * k, 110.0 * k, Fill::Glow(ca(TEAL, 22), ca(TEAL, 0), 0.0), None);
        // Gloss cap across the top third (glass reflection).
        g.rrect_a(1.0, 1.0, ww - 2.0, 74.0 * k, 8.0 * k, Fill::VA(wa(20), wa(3)), None);
        // The stage: a dark glass puck lit from below with a lime rim.
        let (sw, sh) = (236.0 * k, 34.0 * k);
        let sy = STAGE_Y * k - sh / 2.0;
        g.ellipse_a(cx - sw / 2.0 - 20.0 * k, sy - 10.0 * k, sw + 40.0 * k, sh + 26.0 * k, Fill::Glow(ca(LIME, 46), ca(LIME, 0), 0.25), None);
        g.ellipse_a(cx - sw / 2.0, sy, sw, sh, Fill::Vertical(rgb(0x1A, 0x22, 0x1C), rgb(0x05, 0x07, 0x06)), Some(ca(LIME, 110)));
        g.ellipse_a(cx - sw / 2.0 + 2.0 * k, sy + 2.0 * k, sw - 4.0 * k, sh * 0.55, Fill::VA(wa(22), wa(0)), None);
        g.ellipse_a(cx - sw * 0.36, sy + sh * 0.62, sw * 0.72, sh * 0.5, Fill::Radial(ca(LIME_HI, 70), ca(LIME, 0)), None);
        // Contact shadow under the disc.
        g.ellipse_a(cx - 54.0 * k, sy + 2.0 * k, 108.0 * k, 14.0 * k, Fill::Glow(gfx::ka(200), gfx::ka(0), 0.3), None);
        // Divider under the header block.
        g.line(px(24.0) as f32, px(292.0) as f32, ww - px(24.0) as f32, px(292.0) as f32, 1.0, rgb(0x1E, 0x24, 0x21));

        // Version badge row.
        let ver = lime_update::VERSION;
        let stage = lime_update::stage().to_uppercase();
        let vf = font(12.0, 700, false);
        let bf = font(9.5, 700, false);
        let tw = text_w(d.dc, ver, vf);
        let bw = if stage.is_empty() { 0 } else { text_w(d.dc, &stage, bf) + px(14.0) };
        let gap = if bw > 0 { px(10.0) } else { 0 };
        let total = tw + gap + bw;
        let x0 = (d.w - total) / 2;
        let ry = px(248.0);
        let mut vr = RECT { left: x0, top: ry, right: x0 + tw, bottom: ry + px(18.0) };
        crate::win::text(d.dc, ver, &mut vr, TEXT, vf, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        if bw > 0 {
            let bx = (x0 + tw + gap) as f32;
            let (by, bh) = (ry as f32 + 1.0 * k, 16.0 * k);
            g.rrect_a(bx - 2.0 * k, by - 2.0 * k, bw as f32 + 4.0 * k, bh + 4.0 * k, bh / 2.0 + 2.0 * k, Fill::A(ca(LIME, 40)), None);
            g.rrect(bx, by, bw as f32, bh, bh / 2.0, Fill::Stops([(0.0, gfx::argb(LIME_HI)), (0.48, gfx::argb(LIME)), (0.52, gfx::argb(rgb(0x78, 0xC4, 0x0E))), (1.0, gfx::argb(LIME_LO))]), Some(rgb(0x3A, 0x6A, 0x04)));
            g.rrect_a(bx + 2.0 * k, by + 1.0 * k, bw as f32 - 4.0 * k, bh * 0.45, bh * 0.25, Fill::VA(wa(120), wa(20)), None);
            let mut br = RECT { left: bx as i32, top: by as i32, right: bx as i32 + bw, bottom: (by + bh) as i32 };
            crate::win::text(d.dc, &stage, &mut br, INK, bf, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
        }
        // Build date + id.
        let mut br = rect(0.0, 270.0, PW, 16.0);
        br.right = d.w;
        let bl = format!("Built {}  \u{00B7}  build {}", lime_update::BUILD_DATE, info::build_id());
        crate::win::text(d.dc, &bl, &mut br, DIM, font(11.0, 400, false), DT_CENTER | DT_SINGLELINE | DT_VCENTER);

        // LCD block with the system details.
        let lr = rect(LCD.0, LCD.1, LCD.2, LCD.3);
        g.translate(lr.left as f32, lr.top as f32);
        sk.display_panel(&g, (lr.right - lr.left) as f32, (lr.bottom - lr.top) as f32);
        g.translate(-lr.left as f32, -lr.top as f32);
        let rows = [("GPU", inf.gpu.clone()), ("AUDIO", info::audio_line(inf)), ("SYSTEM", inf.os.clone()), ("LIBRARY", info::library_line(inf))];
        let (lx, vx) = (lr.left + px(16.0), lr.left + px(84.0));
        for (i, (label, value)) in rows.iter().enumerate() {
            let y = lr.top + px(11.0) + px(18.5 * i as f32);
            let mut a = RECT { left: lx, top: y, right: vx - px(4.0), bottom: y + px(18.0) };
            crate::win::text(d.dc, label, &mut a, sk.display_dim, font(9.5, 700, false), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
            let mut b = RECT { left: vx, top: y, right: lr.right - px(14.0), bottom: y + px(18.0) };
            crate::win::text(d.dc, value, &mut b, sk.display_text, skin::font(Font::Lcd), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }

        // Credits well.
        let c = rect(CREDITS.0, CREDITS.1, CREDITS.2, CREDITS.3);
        g.rrect_a(c.left as f32, c.top as f32 + 1.0, (c.right - c.left) as f32, (c.bottom - c.top) as f32, 7.0 * k, Fill::A(wa(14)), None);
        g.rrect(c.left as f32, c.top as f32, (c.right - c.left) as f32, (c.bottom - c.top) as f32, 7.0 * k, Fill::Solid(CREDITS_BG), Some(rgb(0x02, 0x03, 0x03)));

        // Footer.
        g.line(0.0, px(FOOT_Y) as f32, ww, px(FOOT_Y) as f32, 1.0, rgb(0x1C, 0x21, 0x1F));
        g.rect(0.0, px(FOOT_Y) as f32 + 1.0, ww, wh, Fill::Vertical(rgb(0x08, 0x0A, 0x09), rgb(0x05, 0x06, 0x06)));
        let mut f1 = rect(0.0, FOOT_Y + 10.0, PW, 16.0);
        let mut f2 = rect(0.0, FOOT_Y + 27.0, PW, 16.0);
        f1.right = d.w;
        f2.right = d.w;
        let year = lime_update::BUILD_DATE.get(..4).unwrap_or("2026");
        match note {
            Some(n) => crate::win::text(d.dc, n, &mut f1, LIME, font(10.5, 700, false), DT_CENTER | DT_SINGLELINE | DT_VCENTER),
            None => crate::win::text(d.dc, &format!("\u{00A9} {year} The Lime project"), &mut f1, DIM, font(10.5, 400, false), DT_CENTER | DT_SINGLELINE | DT_VCENTER),
        }
        crate::win::text(d.dc, "Not affiliated with Apple Inc., Microsoft or the Soulseek project.", &mut f2, FAINT, font(10.0, 400, false), DT_CENTER | DT_SINGLELINE | DT_VCENTER);

        // Rim: lime light along the top edge and a faint inner keyline.
        g.rrect_line(0.0, 0.0, ww, wh, 8.0 * k, ca(LIME, 34), 3.0 * k);
        g.rrect_line(1.0, 1.0, ww - 2.0, wh - 2.0, 7.0 * k, wa(16), 1.0);
        g.rect(px(60.0) as f32, 1.0, ww - px(120.0) as f32, 1.0, Fill::A(ca(LIME_HI, 60)));
    }
    // Title with glow (after GDI+ is done with the DC).
    let tr = rect(0.0, TITLE_Y, PW, 54.0);
    let tr = RECT { right: d.w, ..tr };
    glow_text(d, "Lime", font(46.0, 700, true), tr, rgb(0xFF, 0xFF, 0xFF), rgb(0xC8, 0xF4, 0x80), LIME, 0.9, px(7.0));
}

unsafe fn text_w(dc: HDC, s: &str, f: HFONT) -> i32 {
    let t: Vec<u16> = s.encode_utf16().collect();
    SelectObject(dc, f as HGDIOBJ);
    let mut sz: SIZE = zeroed();
    GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut sz);
    sz.cx
}

// ------------------------------------------------------------ dynamic ---

fn stage_rect() -> RECT {
    RECT { left: 0, top: px(10.0), right: px(PW), bottom: px(TITLE_Y + 4.0) }
}

fn credits_inner() -> RECT {
    let c = rect(CREDITS.0, CREDITS.1, CREDITS.2, CREDITS.3);
    RECT { left: c.left + 1, top: c.top + 1, right: c.right - 1, bottom: c.bottom - 1 }
}

/// Copy the moving areas from the static layer into the frame and draw the
/// animated parts.
unsafe fn draw_dynamic(s: &mut St, credits: bool) {
    let (Some(st), Some(fr)) = (s.stat.as_ref(), s.frame.as_mut()) else { return };
    let sr = stage_rect();
    BitBlt(fr.dc, sr.left, sr.top, sr.right - sr.left, sr.bottom - sr.top, st.dc, sr.left, sr.top, SRCCOPY);
    let k = k();
    let cx = fr.w as f32 / 2.0;
    let cy = DISC_CY * k;
    let r = s.body_px as f32 / 2.0;
    {
        let (fw, fh) = (fr.w, fr.h);
        let g = G::on_bits(fr.bytes_mut().as_mut_ptr(), fw, fh);
        let raw = g.raw();
        gp::GdipSetClipRectI(raw, sr.left, sr.top, sr.right - sr.left, sr.bottom - sr.top, gp::CombineModeReplace);
        // Spectrum bars behind the disc (mirrored around the centre).
        let floor = STAGE_Y * k - 4.0 * k;
        if s.bars_on {
            let n = s.an.bars.len();
            let span = 196.0 * k;
            let bw = span / n as f32;
            for (i, &b) in s.an.bars.iter().enumerate() {
                let hgt = b * 112.0 * k;
                let pk = s.an.peaks.get(i).map_or(0.0, |p| p.0) * 112.0 * k;
                for side in [-1.0f32, 1.0] {
                    let x = if side < 0.0 { cx - (i as f32 + 1.0) * bw } else { cx + i as f32 * bw };
                    let edge = 1.0 - (i as f32 / n as f32) * 0.6;
                    // LCD segments, brightest at the stage, fading upward.
                    let seg = 4.0 * k;
                    let mut y = 0.0;
                    while y + seg * 0.5 < hgt {
                        let f = 1.0 - y / (112.0 * k);
                        let a = ((20.0 + 70.0 * edge) * f.max(0.15)) as u8;
                        g.rect(x + 1.0 * k, floor - y - seg + 1.0 * k, bw - 2.0 * k, seg - 1.0 * k, Fill::A(ca(LIME, a)));
                        y += seg;
                    }
                    if pk > 2.0 {
                        g.rect(x + 1.0 * k, floor - pk - 2.0 * k, bw - 2.0 * k, 1.5 * k, Fill::A(ca(LIME_HI, (60.0 * edge) as u8)));
                    }
                }
            }
        }
        // Beat bloom on the stage.
        let pulse = (s.an.beat * 0.8 + s.an.level * 0.6).min(1.0);
        if pulse > 0.02 {
            g.ellipse_a(cx - 150.0 * k, STAGE_Y * k - 30.0 * k, 300.0 * k, 60.0 * k, Fill::Glow(ca(LIME, (70.0 * pulse) as u8), ca(LIME, 0), 0.2), None);
        }
        // Shock ring of the splash.
        if s.ring > 0.0 {
            let rr = r * (1.0 + (1.0 - s.ring) * 1.4);
            g.ring_a(cx - rr, cy - rr, rr * 2.0, rr * 2.0, 3.0 * k * s.ring, ca(LIME_HI, (200.0 * s.ring) as u8));
        }
        // The disc, rotated.
        if !s.body_bmp.is_null() {
            gp::GdipSetInterpolationMode(raw, gp::InterpolationModeHighQualityBilinear);
            gp::GdipTranslateWorldTransform(raw, cx, cy, gp::MatrixOrderPrepend);
            gp::GdipRotateWorldTransform(raw, s.angle, gp::MatrixOrderPrepend);
            gp::GdipDrawImageRect(raw, s.body_bmp as *mut gp::GpImage, -r, -r, r * 2.0, r * 2.0);
            gp::GdipResetWorldTransform(raw);
        }
        // Fixed lighting: specular dome, sweeping sheen, hub glint.
        let rr = r * 0.955;
        g.clip_ellipse(cx - rr, cy - rr, rr * 2.0, rr * 2.0);
        gp::GdipSetClipRectI(raw, sr.left, sr.top, sr.right - sr.left, sr.bottom - sr.top, gp::CombineModeIntersect);
        g.ellipse_a(cx - 0.8 * r, cy - 0.94 * r, 1.6 * r, 1.04 * r, Fill::VA(wa(165), wa(6)), None);
        let ph = (s.t % 4.6) / 1.5;
        if ph < 1.0 {
            let pos = -1.6 * r + ph * 3.2 * r;
            gp::GdipTranslateWorldTransform(raw, cx, cy, gp::MatrixOrderPrepend);
            gp::GdipRotateWorldTransform(raw, -32.0, gp::MatrixOrderPrepend);
            let bw = 0.42 * r;
            let a = (ph * std::f32::consts::PI).sin();
            let peak = (120.0 * a) as u8;
            // A vertical gradient turned 90° into a band sweeping across.
            gp::GdipRotateWorldTransform(raw, 90.0, gp::MatrixOrderPrepend);
            g.rect(-1.5 * r, -pos - bw / 2.0, 3.0 * r, bw, Fill::Stops([(0.0, wa(0)), (0.45, wa(peak)), (0.55, wa(peak)), (1.0, wa(0))]));
            gp::GdipResetWorldTransform(raw);
        }
        // Iridescent glint on the lower right, fixed to the light.
        g.ellipse_a(cx + 0.18 * r, cy + 0.2 * r, 0.5 * r, 0.42 * r, Fill::Radial(ca(rgb(0x7A, 0xE8, 0xFF), 46), ca(rgb(0xFF, 0x7A, 0xE8), 0)), None);
        g.unclip();
        gp::GdipSetClipRectI(raw, sr.left, sr.top, sr.right - sr.left, sr.bottom - sr.top, gp::CombineModeReplace);
        g.ellipse_a(cx - 0.17 * r, cy - 0.2 * r, 0.2 * r, 0.09 * r, Fill::A(wa(150)), None);
        // Juice droplets.
        for p in &s.parts {
            let a = (p.life / p.max).clamp(0.0, 1.0);
            let sp = (p.vx * p.vx + p.vy * p.vy).sqrt().max(1.0);
            let stretch = 1.0 + (sp / 500.0).min(1.6);
            gp::GdipTranslateWorldTransform(raw, p.x, p.y, gp::MatrixOrderPrepend);
            gp::GdipRotateWorldTransform(raw, p.vy.atan2(p.vx).to_degrees(), gp::MatrixOrderPrepend);
            let (pw, ph_) = (p.size * stretch, p.size);
            g.ellipse_a(-pw / 2.0, -ph_ / 2.0, pw, ph_, Fill::A(ca(p.color, (230.0 * a) as u8)), None);
            g.ellipse_a(-pw * 0.25, -ph_ * 0.35, pw * 0.3, ph_ * 0.3, Fill::A(wa((180.0 * a) as u8)), None);
            gp::GdipResetWorldTransform(raw);
        }
    }
    // Credits: sub-pixel scroll by blending two rows, edges faded.
    if let Some(cd) = s.credits.as_ref().filter(|_| credits) {
        let ci = credits_inner();
        let (vw, vh) = ((ci.right - ci.left).min(cd.w), ci.bottom - ci.top);
        let y0 = s.scroll.floor() as i32;
        let f = s.scroll - y0 as f32;
        let src = cd.bytes();
        let (fw, fh) = (fr.w, fr.h);
        let bg = [(CREDITS_BG >> 16 & 0xFF) as f32, (CREDITS_BG >> 8 & 0xFF) as f32, (CREDITS_BG & 0xFF) as f32];
        let fade = px(22.0) as f32;
        let dst = fr.bytes_mut();
        for row in 0..vh {
            let dy = ci.top + row;
            if dy < 0 || dy >= fh {
                continue;
            }
            let sa = ((y0 + row).clamp(0, cd.h - 1) * cd.w) as usize * 4;
            let sb = ((y0 + row + 1).clamp(0, cd.h - 1) * cd.w) as usize * 4;
            let e = (row as f32 / fade).min((vh - 1 - row) as f32 / fade).clamp(0.0, 1.0);
            let e = e * e * (3.0 - 2.0 * e);
            for x in 0..vw {
                let di = ((dy * fw) + ci.left + x) as usize * 4;
                let o = x as usize * 4;
                for c in 0..3 {
                    let v = src[sa + o + c] as f32 * (1.0 - f) + src[sb + o + c] as f32 * f;
                    let v = bg[2 - c] + (v - bg[2 - c]) * e;
                    dst[di + c] = v as u8;
                }
                dst[di + 3] = 255;
            }
        }
    }
}

// --------------------------------------------------------------- tick ---

unsafe fn tick() {
    let Some(h) = hwnd() else { return };
    let main = ui(|u| u.main);
    if IsWindowVisible(h) == 0 || IsIconic(main) != 0 {
        return;
    }
    let playing = crate::app::is_playing();
    let fade = with(|s| {
        let now = Instant::now();
        let dt = now.duration_since(s.last).as_secs_f32().min(0.1);
        s.last = now;
        s.t += dt;
        // Spin: a slow idle turn plus whatever the easter egg added.
        s.spin *= (-dt / 1.1).exp();
        s.angle = (s.angle + (22.0 + s.spin) * dt) % 360.0;
        s.ring = (s.ring - dt * 1.6).max(0.0);
        let fire = s.splash_at.is_some_and(|at| s.t >= at);
        if fire {
            s.splash_at = None;
        }
        // Particles.
        let g = 620.0 * k();
        s.parts.retain_mut(|p| {
            p.vy += g * dt;
            p.vx *= (-dt * 0.6).exp();
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            p.life -= dt;
            p.life > 0.0
        });
        // Spectrum.
        if s.tap.is_none() {
            s.tap = crate::app::with(|a| a.engine.as_ref().map(|e| e.sample_tap())).flatten();
        }
        s.an.update(s.tap.as_deref(), s.synth && playing, dt, 18, playing);
        s.bars_on = s.an.bars.iter().any(|&b| b > 0.01) || s.an.peaks.iter().any(|p| p.0 > 0.01);
        // Credits.
        s.wheel_hold = (s.wheel_hold - dt).max(0.0);
        if !s.hover_credits && s.wheel_hold <= 0.0 {
            s.scroll += 15.0 * k() * dt;
        }
        if s.credits_h > 0 {
            s.scroll = s.scroll.rem_euclid(s.credits_h as f32);
        }
        // Timed labels.
        let mut relabel = false;
        if s.copied.is_some_and(|c| c.elapsed().as_secs_f32() > 1.6) {
            s.copied = None;
            relabel = true;
        }
        let mut renote = false;
        if s.note.as_ref().is_some_and(|n| n.1.elapsed().as_secs_f32() > 3.5) {
            s.note = None;
            renote = true;
        }
        let moved = s.scroll != s.drawn_scroll;
        s.drawn_scroll = s.scroll;
        draw_dynamic(s, moved);
        let f = if s.fade_done { None } else { Some((s.opened.elapsed().as_secs_f32() / FADE_S).min(1.0)) };
        if let Some(f) = f {
            if f >= 1.0 {
                s.fade_done = true;
            }
        }
        // 60 fps while something moves fast, 30 fps for the slow idle spin.
        let fast = !s.fade_done || s.spin > 30.0 || !s.parts.is_empty() || s.ring > 0.0 || s.bars_on || s.wheel_hold > 2.0;
        let want = if fast { 16 } else { 33 };
        let retime = s.timer_on && want != s.period;
        s.period = want;
        (f, relabel, renote, fire, retime.then_some(want), moved)
    });
    let Some((fade, relabel, renote, fire, retime, moved)) = fade else { return };
    if let Some(ms) = retime {
        SetTimer(h, TIMER, ms, None);
    }
    if fire {
        splash();
    }
    if let Some(f) = fade {
        let a = (f * (2.0 - f) * 255.0) as u8;
        SetLayeredWindowAttributes(h, 0, a, LWA_ALPHA);
        if f >= 1.0 {
            // Fully in: drop the layered style (DWM rounding and shadow apply
            // to the plain window).
            SetWindowLongPtrW(h, GWL_EXSTYLE, GetWindowLongPtrW(h, GWL_EXSTYLE) & !(WS_EX_LAYERED as isize));
            RedrawWindow(h, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
        }
    }
    if relabel {
        if let Some(b) = button(Act::Copy) {
            InvalidateRect(b, null(), 0);
        }
    }
    if renote {
        rebuild();
    }
    let sr = stage_rect();
    InvalidateRect(h, &sr, 0);
    if moved {
        let ci = credits_inner();
        InvalidateRect(h, &ci, 0);
    }
}

fn button(a: Act) -> Option<HWND> {
    with(|s| s.buttons.iter().find(|b| b.1 == a).map(|b| b.0)).flatten()
}

/// Easter egg: spin up and splash lime juice off the rim.
fn splash() {
    with(|s| {
        let k = k();
        let cx = px(PW) as f32 / 2.0;
        let cy = DISC_CY * k;
        let r = s.body_px as f32 / 2.0;
        s.spin += 1500.0;
        s.ring = 1.0;
        let mut seed = (s.t * 1000.0) as u32 | 0x9E37;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        let cols = [LIME, LIME_HI, rgb(0xD8, 0xFF, 0x7A), rgb(0x7C, 0xD6, 0x10), rgb(0xF2, 0xFF, 0xC8)];
        for _ in 0..130 {
            let a = rnd() * std::f32::consts::TAU;
            // Tangential + outward: juice flung off a clockwise spin.
            let sp = (240.0 + rnd() * 460.0) * k;
            let (ox, oy) = (a.cos(), a.sin());
            let (tx, ty) = (-oy, ox);
            let mix = 0.55 + rnd() * 0.3;
            s.parts.push(Particle {
                x: cx + ox * r * 0.92,
                y: cy + oy * r * 0.92,
                vx: (ox * mix + tx * (1.0 - mix)) * sp,
                vy: (oy * mix + ty * (1.0 - mix)) * sp - 120.0 * k,
                life: 0.7 + rnd() * 0.7,
                max: 1.4,
                size: (3.0 + rnd() * 6.0) * k,
                color: cols[(rnd() * cols.len() as f32) as usize % cols.len()],
            });
        }
    });
}

fn on_disc_click() {
    let fire = with(|s| {
        let now = Instant::now();
        s.clicks.retain(|c| now.duration_since(*c).as_secs_f32() < 1.6);
        s.clicks.push(now);
        s.spin += 40.0;
        if s.clicks.len() >= 5 {
            s.clicks.clear();
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if fire {
        splash();
    }
}

// ------------------------------------------------------------ actions ---

fn update_line() -> String {
    let s = crate::app::settings().update;
    format!("{} channel, automatic checks {}", s.channel, if s.auto_check { "on" } else { "off" })
}

pub fn details() -> String {
    let inf = with(|s| s.info.clone()).unwrap_or_else(gather_info);
    info::details_text(&inf, &update_line(), &info::secrets())
}

fn set_note(t: &str) {
    with(|s| s.note = Some((t.to_string(), Instant::now())));
    unsafe { rebuild() };
}

/// Open an https URL in the browser (nothing else is ever handed over).
fn open_url(u: &str) -> bool {
    if !lime_update::links::is_safe_https(u) {
        return false;
    }
    let op = w("open");
    let t = w(u);
    let r = unsafe { windows_sys::Win32::UI::Shell::ShellExecuteW(ui(|u| u.main), op.as_ptr(), t.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    r as isize > 32
}

/// Percent-encode for a URL query value.
pub(crate) fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// The bug-report URL: the issue form with the details prefilled.
pub fn bug_url(details: &str) -> String {
    let body = format!("**What happened?**\n\n\n**Steps to reproduce**\n\n1. \n\n**System**\n```\n{}```\n", details.replace("\r\n", "\n"));
    format!("{}?body={}", lime_update::links::NEW_ISSUE_URL, url_encode(&body))
}

fn act(a: Act) {
    match a {
        Act::Close => close(),
        Act::Updates => {
            close();
            crate::update::check_now();
        }
        Act::Licenses => licenses::open(hwnd()),
        Act::Copy => {
            let ok = copy_text(&details());
            with(|s| s.copied = ok.then(Instant::now));
            if let Some(b) = button(Act::Copy) {
                unsafe { InvalidateRect(b, null(), 0) };
            }
        }
        Act::Website | Act::Source | Act::Bug => {
            if lime_update::links::is_placeholder() {
                set_note("Project links will be set before the public release.");
                return;
            }
            let u = if a == Act::Bug {
                let d = details();
                copy_text(&d);
                bug_url(&d)
            } else {
                url_for(a).unwrap_or_default()
            };
            if !open_url(&u) {
                set_note("Could not open the browser.");
            }
        }
    }
}

/// Put `s` on the clipboard as Unicode text.
pub fn copy_text(s: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::*;
    let t: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let owner = hwnd().unwrap_or(ui(|u| u.main));
        if OpenClipboard(owner) == 0 {
            return false;
        }
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, t.len() * 2);
        let mut ok = false;
        if !mem.is_null() {
            let p = GlobalLock(mem) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
                GlobalUnlock(mem);
                ok = !SetClipboardData(13 /* CF_UNICODETEXT */, mem as HANDLE).is_null();
            }
            if !ok {
                GlobalFree(mem);
            }
        }
        CloseClipboard();
        ok
    }
}

// ------------------------------------------------------------ buttons ---

unsafe fn draw_button(dis: &DRAWITEMSTRUCT) {
    let Some((a, style)) = with(|s| s.buttons.iter().find(|b| b.0 == dis.hwndItem).map(|b| (b.1, b.2))).flatten() else { return };
    let hot = with(|s| s.hot == dis.hwndItem).unwrap_or(false);
    let down = dis.itemState & ODS_SELECTED != 0;
    let focus = dis.itemState & ODS_FOCUS != 0;
    let r = dis.rcItem;
    let (bw, bh) = (r.right - r.left, r.bottom - r.top);
    let Some(tmp) = Dib::new(bw, bh) else { return };
    // Background from the static layer behind the button.
    let mut pt = POINT { x: 0, y: 0 };
    MapWindowPoints(dis.hwndItem, GetParent(dis.hwndItem), &mut pt, 1);
    with(|s| {
        if let Some(st) = s.stat.as_ref() {
            BitBlt(tmp.dc, 0, 0, bw, bh, st.dc, pt.x, pt.y, SRCCOPY);
        }
    });
    let k = k();
    let sk = skin::cur();
    let copied = a == Act::Copy && with(|s| s.copied.is_some()).unwrap_or(false);
    {
        let g = G::new(tmp.dc);
        let (fw, fh) = (bw as f32, bh as f32);
        match style {
            Style::Glass => {
                sk.glass_button(&g, 0.0, 0.0, fw, fh, hot, down, focus, false);
                drop(g);
                let mut tr = RECT { left: 0, top: if down { 1 } else { 0 }, right: bw, bottom: bh + if down { 1 } else { 0 } };
                let label = if copied { "Copied to clipboard" } else { BUTTONS.iter().find(|b| b.0 == a).map_or("", |b| b.1) };
                crate::win::text(tmp.dc, label, &mut tr, if copied { LIME_HI } else if hot { rgb(0xFF, 0xFF, 0xFF) } else { TEXT }, skin::font(Font::Bold), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            Style::Link => {
                if hot || down {
                    g.rrect_a(0.0, 0.0, fw, fh, fh / 2.0, Fill::VA(ca(LIME, if down { 30 } else { 22 }), ca(LIME, 6)), Some(ca(LIME, 80)));
                }
                if focus {
                    g.rrect_line(0.0, 0.0, fw, fh, fh / 2.0, ca(LIME, 200), 1.0);
                }
                let label = BUTTONS.iter().find(|b| b.0 == a).map_or("", |b| b.1);
                let f = font(11.0, 700, false);
                let tw = text_w(tmp.dc, label, f);
                let icon = 11.0 * k;
                let total = tw as f32 + 6.0 * k + icon;
                let x0 = (fw - total) / 2.0;
                // "Opens outside" glyph: a box with an arrow leaving it.
                let (ix, iy) = (x0 + tw as f32 + 6.0 * k, fh / 2.0 - icon / 2.0);
                let c = if hot { LIME_HI } else { LIME };
                let lw = 1.3 * k;
                g.line(ix, iy + 3.0 * k, ix, iy + icon, lw, c);
                g.line(ix, iy + icon, ix + icon - 3.0 * k, iy + icon, lw, c);
                g.line(ix + icon - 3.0 * k, iy + icon, ix + icon - 3.0 * k, iy + 6.0 * k, lw, c);
                g.line(ix, iy + 3.0 * k, ix + 3.0 * k, iy + 3.0 * k, lw, c);
                g.line(ix + 4.5 * k, iy + icon - 4.5 * k, ix + icon, iy, lw, c);
                g.line(ix + icon - 4.0 * k, iy, ix + icon, iy, lw, c);
                g.line(ix + icon, iy, ix + icon, iy + 4.0 * k, lw, c);
                drop(g);
                let mut tr = RECT { left: x0 as i32, top: 0, right: x0 as i32 + tw + 2, bottom: bh };
                crate::win::text(tmp.dc, label, &mut tr, if hot { LIME_HI } else { LIME }, f, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
            Style::CloseBox => {
                let d = fw.min(fh) - 4.0 * k;
                let (x, y) = ((fw - d) / 2.0, (fh - d) / 2.0);
                if hot || down || focus {
                    g.ellipse_a(x, y, d, d, if down { Fill::Vertical(rgb(0x10, 0x14, 0x12), rgb(0x22, 0x28, 0x25)) } else { Fill::Vertical(rgb(0x3C, 0x44, 0x40), rgb(0x16, 0x1A, 0x18)) }, Some(ca(LIME, if focus { 220 } else { 110 })));
                }
                let (mx, my) = (fw / 2.0, fh / 2.0);
                let c = if hot { rgb(0xFF, 0xFF, 0xFF) } else { DIM };
                let e = 4.5 * k;
                g.line(mx - e, my - e, mx + e, my + e, 1.6 * k, c);
                g.line(mx + e, my - e, mx - e, my + e, 1.6 * k, c);
            }
        }
    }
    BitBlt(dis.hDC, r.left, r.top, bw, bh, tmp.dc, 0, 0, SRCCOPY);
}

unsafe fn focus_step(from: HWND, back: bool) {
    let list = with(|s| s.buttons.iter().map(|b| b.0).collect::<Vec<_>>()).unwrap_or_default();
    if list.is_empty() {
        return;
    }
    let i = list.iter().position(|&b| b == from).unwrap_or(0);
    let n = list.len();
    let j = if back { (i + n - 1) % n } else { (i + 1) % n };
    SetFocus(list[j]);
}

unsafe extern "system" fn btn_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let prev = with(|s| std::mem::replace(&mut s.hot, h)).unwrap_or(null_mut());
            if prev != h {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
                InvalidateRect(h, null(), 0);
                if !prev.is_null() {
                    InvalidateRect(prev, null(), 0);
                }
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            }
        }
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            return 1;
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                if s.hot == h {
                    s.hot = null_mut();
                }
            });
            InvalidateRect(h, null(), 0);
        }
        WM_GETDLGCODE => return (DLGC_WANTALLKEYS | DLGC_BUTTON) as LRESULT,
        WM_SETFOCUS => {
            with(|s| s.last_focus = h);
        }
        WM_KEYDOWN => match wp as u16 {
            VK_TAB => {
                focus_step(h, GetKeyState(VK_SHIFT as i32) < 0);
                return 0;
            }
            VK_RIGHT | VK_DOWN => {
                focus_step(h, false);
                return 0;
            }
            VK_LEFT | VK_UP => {
                focus_step(h, true);
                return 0;
            }
            VK_ESCAPE => {
                close();
                return 0;
            }
            VK_RETURN => {
                if let Some(a) = Act::from_id(GetDlgCtrlID(h) as usize) {
                    act(a);
                }
                return 0;
            }
            _ => {}
        },
        WM_CHAR if wp == 0x09 || wp == 0x0D || wp == 0x1B => return 0,
        WM_MOUSEWHEEL => {
            let parent = GetParent(h);
            return SendMessageW(parent, msg, wp, lp);
        }
        _ => {}
    }
    DefSubclassProc(h, msg, wp, lp)
}

// --------------------------------------------------------------- proc ---

fn disc_hit(x: i32, y: i32) -> bool {
    let k = k();
    let (cx, cy) = (px(PW) as f32 / 2.0, DISC_CY * k);
    let r = DISC_R * k;
    let (dx, dy) = (x as f32 - cx, y as f32 - cy);
    dx * dx + dy * dy <= r * r
}

fn in_credits(x: i32, y: i32) -> bool {
    let c = credits_inner();
    x >= c.left && x < c.right && y >= c.top && y < c.bottom
}

unsafe fn set_timer(h: HWND, on: bool) {
    let was = with(|s| std::mem::replace(&mut s.timer_on, on)).unwrap_or(false);
    if on && !was {
        with(|s| s.last = Instant::now());
        let ms = with(|s| s.period).unwrap_or(16);
        SetTimer(h, TIMER, ms, None);
    } else if !on && was {
        KillTimer(h, TIMER);
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let xy = |lp: LPARAM| ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        // Skin switched: repaint the static layer in the new skin.
        m if m == skin::wm_skin() => {
            rebuild();
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(h, &mut ps);
            let r = ps.rcPaint;
            let drawn = with(|s| {
                if let Some(fr) = s.frame.as_ref() {
                    BitBlt(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, fr.dc, r.left, r.top, SRCCOPY);
                    true
                } else {
                    false
                }
            });
            if drawn != Some(true) {
                crate::win::fill(dc, &r, rgb(0x08, 0x0A, 0x09));
            }
            EndPaint(h, &ps);
            0
        }
        WM_SHOWWINDOW => {
            set_timer(h, wp != 0);
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_TIMER if wp == TIMER => {
            tick();
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            if disc_hit(x, y) {
                on_disc_click();
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            if disc_hit(x, y) {
                on_disc_click();
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let inside = in_credits(x, y);
            with(|s| s.hover_credits = inside);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| s.hover_credits = false);
            0
        }
        WM_MOUSEWHEEL => {
            let d = ((wp >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            with(|s| {
                s.scroll -= d * 40.0 * k();
                if s.credits_h > 0 {
                    s.scroll = s.scroll.rem_euclid(s.credits_h as f32);
                }
                s.wheel_hold = 2.5;
            });
            0
        }
        WM_KEYDOWN => {
            match wp as u16 {
                VK_ESCAPE => close(),
                VK_TAB => {
                    if let Some(b) = with(|s| s.buttons.first().map(|b| b.0)).flatten() {
                        SetFocus(b);
                    }
                }
                _ => {}
            }
            0
        }
        WM_ACTIVATE => {
            if (wp & 0xFFFF) as u32 != WA_INACTIVE {
                // Back from the Licenses viewer etc.: focus the last button.
                let f = with(|s| if s.last_focus.is_null() { s.buttons.first().map_or(null_mut(), |b| b.0) } else { s.last_focus }).unwrap_or(null_mut());
                if !f.is_null() {
                    SetFocus(f);
                }
            }
            if (wp & 0xFFFF) as u32 == WA_INACTIVE {
                // Clicked outside: close, unless focus went to our own
                // Licenses viewer (or anything else we own).
                let other = lp as HWND;
                let ours = !other.is_null() && (GetWindow(other, GW_OWNER) == h || licenses::is(other));
                if !ours && std::env::var_os("LIME_ABOUT_PIN").is_none() {
                    PostMessageW(h, WM_CLOSE, 0, 0);
                }
            }
            0
        }
        WM_DRAWITEM => {
            draw_button(&*(lp as *const DRAWITEMSTRUCT));
            1
        }
        WM_COMMAND => {
            if (wp >> 16) & 0xFFFF == BN_CLICKED as usize {
                if let Some(a) = Act::from_id(wp & 0xFFFF) {
                    act(a);
                }
            }
            0
        }
        WM_CLOSE => {
            close();
            0
        }
        WM_DESTROY => {
            KillTimer(h, TIMER);
            ST.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut() {
                    *s = None;
                }
            });
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_buttons_use_the_links_module() {
        use lime_update::links;
        assert_eq!(url_for(Act::Website).as_deref(), Some(links::PROJECT_URL));
        assert_eq!(url_for(Act::Source).as_deref(), Some(links::REPO_URL));
        assert_eq!(url_for(Act::Bug).as_deref(), Some(links::NEW_ISSUE_URL));
        assert_eq!(url_for(Act::Copy), None);
        for a in [Act::Website, Act::Source, Act::Bug] {
            assert!(links::is_safe_https(&url_for(a).unwrap()));
        }
        // The prefilled bug report stays on the issue form and is encoded.
        let u = bug_url("Lime 1.0\r\nOS: Windows 11 & more\r\n");
        assert!(u.starts_with(links::NEW_ISSUE_URL) && links::is_safe_https(&u));
        assert!(u.contains("Windows%2011%20%26%20more"));
        // No URL literal anywhere else in this module.
        let src = include_str!("about.rs");
        let lits = src.matches(&format!("{}https:{}", '"', "//")).count();
        assert_eq!(lits, 0, "URLs belong in lime_update::links");
    }

    #[test]
    fn credits_and_notices() {
        let n = lime_update::notices::parse(NOTICES);
        assert!(n.len() > 50, "embedded notices: {}", n.len());
        assert!(LICENSE.contains("Lime is free software") && LICENSE.contains("GPL-3.0-only"));
        assert!(LICENSE.contains("GNU GENERAL PUBLIC LICENSE"));
        let lines = credit_lines();
        let text: String = lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n").to_lowercase();
        for banned in ["itunes", "foobar", "cover flow", "sound check", "up next", "get info"] {
            assert!(!text.contains(banned), "{banned}");
        }
        assert!(text.contains("symphonia") && text.contains("sqlite"));
        assert!(Act::from_id(Act::Copy.id()) == Some(Act::Copy));
    }
}
