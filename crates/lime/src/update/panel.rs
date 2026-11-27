//! update: the "Lime X is available" panel — a glossy black popup over the
//! main window (not modal): release notes, download progress, actions.

use super::imp::{self, Phase};
use crate::gfx::{self, Fill, G};
use crate::skin::{self, Font};
use crate::win::{self, buffered_paint, px, ui, w};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "LimeUpdatePanel";
const PW: f32 = 520.0;
const PH: f32 = 410.0;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const PANEL: COLORREF = rgb(0x07, 0x09, 0x08);
const TEXT: COLORREF = rgb(0xE6, 0xEC, 0xE6);
const DIM: COLORREF = rgb(0x8A, 0x96, 0x8E);
const LIME: COLORREF = rgb(0x9E, 0xF0, 0x1A);
const LIME_HI: COLORREF = rgb(0xCB, 0xFF, 0x6A);
const LIME_LO: COLORREF = rgb(0x4C, 0x86, 0x06);
const INK: COLORREF = rgb(0x0A, 0x14, 0x04);
const WARN: COLORREF = rgb(0xFF, 0xB4, 0x4A);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Close,
    Download,
    Later,
    Skip,
    Cancel,
    Restart,
    Page,
    Retry,
    Auto,
}

#[derive(Default)]
struct St {
    hwnd: HWND,
    notes: HWND,
    brush: HBRUSH,
    hits: Vec<(RECT, Act)>,
    hover: Option<Act>,
    down: Option<Act>,
    notes_for: String,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

fn ensure() -> HWND {
    if let Some(h) = with(|s| s.hwnd).filter(|h| !h.is_null() && unsafe { IsWindow(*h) } != 0) {
        return h;
    }
    unsafe {
        let hinst = GetModuleHandleW(null());
        let n = w(CLASS);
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
            lpszClassName: n.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let main = ui(|u| u.main);
        let title = w("Lime Update");
        let h = CreateWindowExW(0, n.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, 0, 0, px(PW), px(PH), main, null_mut(), hinst, null());
        let pref: u32 = 2; // Windows 11 rounded corners
        windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(h, 33, &pref as *const u32 as *const _, 4);
        let edit = w("EDIT");
        let notes = CreateWindowExW(0, edit.as_ptr(), null(), WS_CHILD | WS_VISIBLE | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32, px(30.0), px(122.0), px(PW - 60.0), px(150.0), h, 1 as HMENU, hinst, null());
        SendMessageW(notes, WM_SETFONT, skin::font(Font::Normal) as WPARAM, 1);
        let dark = w("DarkMode_Explorer");
        SetWindowTheme(notes, dark.as_ptr(), null());
        with(|s| {
            s.hwnd = h;
            s.notes = notes;
            s.brush = CreateSolidBrush(PANEL);
            s.notes_for.clear();
        });
        h
    }
}

/// Show (or update) the panel centred over the main window.
pub fn show() {
    let h = ensure();
    unsafe {
        let main = ui(|u| u.main);
        let mut r: RECT = zeroed();
        GetWindowRect(main, &mut r);
        let (ww, wh) = (px(PW), px(PH));
        if IsWindowVisible(h) == 0 {
            SetWindowPos(h, null_mut(), r.left + (r.right - r.left - ww) / 2, r.top + (r.bottom - r.top - wh) / 3, ww, wh, SWP_NOZORDER);
        }
        refresh();
        ShowWindow(h, SW_SHOW);
        SetForegroundWindow(h);
    }
}

pub fn hide() {
    if let Some(h) = with(|s| s.hwnd).filter(|h| !h.is_null()) {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}

pub fn refresh() {
    let Some((h, notes, shown)) = with(|s| (s.hwnd, s.notes, s.notes_for.clone())) else { return };
    if h.is_null() {
        return;
    }
    let m = imp::with(|s| s.manifest.clone());
    let phase = imp::with(|s| s.phase.clone());
    let show_notes = m.is_some() && matches!(phase, Phase::Available { .. } | Phase::Downloading(..) | Phase::Ready(_));
    unsafe {
        ShowWindow(notes, if show_notes { SW_SHOW } else { SW_HIDE });
        if let Some(m) = m.filter(|m| m.version != shown) {
            let t = w(&notes_text(&m.notes));
            SetWindowTextW(notes, t.as_ptr());
            with(|s| s.notes_for = m.version.clone());
        }
        InvalidateRect(h, null(), 0);
    }
}

/// Plain text with light markdown: "- " bullets, "#" headings.
fn notes_text(s: &str) -> String {
    s.lines()
        .map(|l| {
            let t = l.trim_end();
            if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                format!("  \u{2022}  {b}")
            } else {
                t.trim_start_matches('#').trim_start().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

unsafe fn pill(g: &G, dc: HDC, r: RECT, label: &str, primary: bool, hot: bool, down: bool) {
    let (x, y, ww, hh) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let rad = hh / 2.0;
    let k = px(1.0) as f32;
    if primary {
        let (a, b, c, d) = if down { (LIME, rgb(0x86, 0xD0, 0x12), LIME_LO, rgb(0x5C, 0x9C, 0x08)) } else if hot { (rgb(0xE0, 0xFF, 0x9A), LIME_HI, LIME, rgb(0x6C, 0xB4, 0x0C)) } else { (LIME_HI, LIME, rgb(0x78, 0xC4, 0x0E), LIME_LO) };
        g.rrect_a(x - 3.0 * k, y - 2.0 * k, ww + 6.0 * k, hh + 5.0 * k, rad + 3.0 * k, Fill::A(gfx::ca(LIME, if hot { 60 } else { 34 })), None);
        g.rrect(x, y, ww, hh, rad, Fill::Stops([(0.0, gfx::argb(a)), (0.48, gfx::argb(b)), (0.52, gfx::argb(c)), (1.0, gfx::argb(d))]), Some(rgb(0x3A, 0x6A, 0x04)));
        g.rrect_a(x + 2.0 * k, y + k, ww - 4.0 * k, hh * 0.46, rad - 1.0, Fill::VA(gfx::wa(110), gfx::wa(20)), None);
        let mut t = r;
        win::text(dc, label, &mut t, INK, skin::font(Font::Bold), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    } else {
        let (top, bot) = if down { (rgb(0x14, 0x17, 0x16), rgb(0x24, 0x29, 0x27)) } else if hot { (rgb(0x4A, 0x52, 0x4E), rgb(0x1E, 0x22, 0x20)) } else { (rgb(0x3A, 0x41, 0x3D), rgb(0x16, 0x19, 0x18)) };
        g.rrect(x, y, ww, hh, rad, Fill::Vertical(top, bot), Some(if hot { rgb(0x6E, 0x9A, 0x3A) } else { rgb(0x46, 0x4E, 0x4A) }));
        g.rrect_a(x + 2.0 * k, y + k, ww - 4.0 * k, hh * 0.46, rad - 1.0, Fill::VA(gfx::wa(34), gfx::wa(4)), None);
        let mut t = r;
        win::text(dc, label, &mut t, TEXT, skin::font(Font::Bold), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

unsafe fn paint(h: HWND) {
    let phase = imp::with(|s| s.phase.clone());
    let m = imp::with(|s| s.manifest.clone());
    let (hover, down) = with(|s| (s.hover, s.down)).unwrap_or((None, None));
    let auto = imp::auto_on();
    let mut hits: Vec<(RECT, Act)> = Vec::new();
    buffered_paint(h, |dc, cr| {
        let g = G::new(dc);
        let k = px(1.0) as f32;
        let (ww, wh) = (cr.right as f32, cr.bottom as f32);
        // Black glass body with a gloss cap and lime light at the bottom.
        g.rect(0.0, 0.0, ww, wh, Fill::Solid(rgb(0x0E, 0x11, 0x10)));
        g.rect(0.0, 0.0, ww, px(104.0) as f32, Fill::Stops([(0.0, gfx::argb(rgb(0x2C, 0x32, 0x2F))), (0.5, gfx::argb(rgb(0x16, 0x1A, 0x18))), (0.51, gfx::argb(rgb(0x0B, 0x0D, 0x0C))), (1.0, gfx::argb(rgb(0x0E, 0x11, 0x10)))]));
        g.ellipse_a(-ww * 0.2, wh * 0.78, ww * 1.4, wh * 0.5, Fill::Glow(gfx::ca(LIME, 30), gfx::ca(LIME, 0), 0.0), None);
        g.line(0.0, px(104.0) as f32, ww, px(104.0) as f32, 1.0, rgb(0x26, 0x2C, 0x29));
        // Icon with halo.
        let isz = px(48.0);
        let (ix, iy) = (px(26.0), px(30.0));
        g.ellipse_a(ix as f32 - 10.0 * k, iy as f32 - 8.0 * k, isz as f32 + 20.0 * k, isz as f32 + 20.0 * k, Fill::Glow(gfx::ca(LIME, 70), gfx::ca(LIME, 0), 0.2), None);
        let icon = LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, isz, isz, 0) as HICON;
        DrawIconEx(dc, ix, iy, icon, isz, isz, 0, null_mut(), DI_NORMAL);
        DestroyIcon(icon);
        // Close box.
        let close = RECT { left: cr.right - px(34.0), top: px(6.0), right: cr.right - px(8.0), bottom: px(30.0) };
        let cc = if hover == Some(Act::Close) { rgb(0xFF, 0xFF, 0xFF) } else { DIM };
        let (mx, my) = ((close.left + close.right) as f32 / 2.0, (close.top + close.bottom) as f32 / 2.0);
        g.line(mx - 5.0 * k, my - 5.0 * k, mx + 5.0 * k, my + 5.0 * k, 1.4 * k, cc);
        g.line(mx + 5.0 * k, my - 5.0 * k, mx - 5.0 * k, my + 5.0 * k, 1.4 * k, cc);
        hits.push((close, Act::Close));

        let cur = lime_update::VERSION;
        let (title, sub) = match (&phase, &m) {
            (Phase::Checking, _) => ("Checking for updates\u{2026}".to_string(), format!("You have Lime {cur}")),
            (Phase::UpToDate, _) => ("Lime is up to date".to_string(), format!("You have the newest {} version, {cur}", app_channel())),
            (Phase::Error(_), _) => ("Update problem".to_string(), format!("You have Lime {cur}")),
            (Phase::Downloading(..), Some(m)) => (format!("Downloading Lime {}", m.version), format!("You have {cur}  \u{2022}  released {}", m.release_date)),
            (Phase::Ready(_), Some(m)) => (format!("Lime {} is ready", m.version), "Downloaded and verified".to_string()),
            (_, Some(m)) => (format!("Lime {} is available", m.version), format!("You have {cur}  \u{2022}  released {}  \u{2022}  {} channel", m.release_date, m.channel)),
            _ => ("Lime updates".to_string(), String::new()),
        };
        let tx = px(92.0);
        let mut tr = RECT { left: tx, top: px(30.0), right: cr.right - px(40.0), bottom: px(56.0) };
        win::text(dc, &title, &mut tr, rgb(0xFF, 0xFF, 0xFF), skin::font(Font::Big), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        let mut sr = RECT { left: tx, top: px(58.0), right: cr.right - px(20.0), bottom: px(78.0) };
        win::text(dc, &sub, &mut sr, LIME, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

        let body_top = px(118.0);
        let notes_box = matches!(phase, Phase::Available { .. } | Phase::Downloading(..) | Phase::Ready(_)) && m.is_some();
        if notes_box {
            g.rrect(px(22.0) as f32, body_top as f32, (cr.right - px(44.0)) as f32, px(162.0) as f32, 6.0 * k, Fill::Solid(PANEL), Some(rgb(0x34, 0x3C, 0x38)));
        } else {
            let msg = match &phase {
                Phase::Checking => "Contacting the update server. This sends only your Lime version.".to_string(),
                Phase::UpToDate => "There is no newer version right now. Lime checks again automatically once a day while automatic checks are on.".to_string(),
                Phase::Error(e) => e.clone(),
                _ => String::new(),
            };
            let mut br = RECT { left: px(26.0), top: body_top, right: cr.right - px(26.0), bottom: px(280.0) };
            win::text(dc, &msg, &mut br, if matches!(phase, Phase::Error(_)) { WARN } else { rgb(0xD2, 0xDA, 0xD4) }, skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK);
        }

        // Status / progress line.
        let sy = px(292.0);
        match &phase {
            Phase::Downloading(d, t) => {
                let (x, y, bw, bh) = (px(24.0) as f32, sy as f32, (cr.right - px(48.0)) as f32, px(16.0) as f32);
                g.rrect(x, y, bw, bh, bh / 2.0, Fill::Vertical(rgb(0x03, 0x04, 0x04), rgb(0x16, 0x1A, 0x18)), Some(rgb(0x30, 0x36, 0x33)));
                let f = if *t > 0 { (*d as f32 / *t as f32).clamp(0.0, 1.0) } else { 0.0 };
                let fw = (bw - 4.0 * k) * f;
                if fw > bh * 0.5 {
                    g.rrect_a(x, y - 2.0 * k, fw + 4.0 * k, bh + 4.0 * k, bh / 2.0 + 2.0 * k, Fill::A(gfx::ca(LIME, 30)), None);
                    g.rrect(x + 2.0 * k, y + 2.0 * k, fw, bh - 4.0 * k, (bh - 4.0 * k) / 2.0, Fill::Stops([(0.0, gfx::argb(LIME_HI)), (0.48, gfx::argb(LIME)), (0.52, gfx::argb(rgb(0x78, 0xC4, 0x0E))), (1.0, gfx::argb(LIME_LO))]), None);
                    g.rrect_a(x + 4.0 * k, y + 3.0 * k, (fw - 4.0 * k).max(1.0), bh * 0.3, bh * 0.2, Fill::VA(gfx::wa(120), gfx::wa(20)), None);
                }
                let mut lr = RECT { left: px(24.0), top: sy + px(20.0), right: cr.right - px(24.0), bottom: sy + px(38.0) };
                win::text(dc, &format!("{} of {}  \u{b7}  {}%", mb(*d), mb(*t), (f * 100.0).round() as i32), &mut lr, DIM, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
            }
            Phase::Ready(_) => {
                let mut lr = RECT { left: px(24.0), top: sy, right: cr.right - px(24.0), bottom: sy + px(36.0) };
                win::text(dc, "Signature, size and checksum verified. Lime will close, install the update and start again. Your library and settings are kept.", &mut lr, rgb(0xD2, 0xDA, 0xD4), skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK);
            }
            Phase::Available { manual: true } => {
                let mut lr = RECT { left: px(24.0), top: sy, right: cr.right - px(24.0), bottom: sy + px(36.0) };
                let why = if imp::install_info().is_none() { "This is a portable copy of Lime: download the new version from the release page." } else { "This version is too old to update automatically: please download the new setup from the release page." };
                win::text(dc, why, &mut lr, rgb(0xD2, 0xDA, 0xD4), skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK);
            }
            Phase::Available { manual: false } => {
                if let Some(m) = &m {
                    let mut lr = RECT { left: px(24.0), top: sy, right: cr.right - px(24.0), bottom: sy + px(36.0) };
                    win::text(dc, &format!("Download size {}. The update is signed; Lime checks the signature and checksum before installing.", mb(m.setup.size)), &mut lr, DIM, skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK);
                }
            }
            _ => {}
        }

        // Footer: auto-check toggle (left) + buttons (right).
        let fy = cr.bottom - px(58.0);
        g.line(0.0, fy as f32, ww, fy as f32, 1.0, rgb(0x22, 0x28, 0x25));
        let by = fy + px(15.0);
        let bh = px(28.0);
        let cb = RECT { left: px(22.0), top: by + px(5.0), right: px(22.0) + px(17.0), bottom: by + px(22.0) };
        let hot = hover == Some(Act::Auto);
        if auto {
            g.rrect(cb.left as f32, cb.top as f32, 17.0 * k, 17.0 * k, 4.0 * k, Fill::Vertical(LIME_HI, LIME_LO), Some(rgb(0x3A, 0x6A, 0x04)));
            g.line(cb.left as f32 + 4.0 * k, cb.top as f32 + 8.8 * k, cb.left as f32 + 7.4 * k, cb.top as f32 + 12.2 * k, 2.2 * k, INK);
            g.line(cb.left as f32 + 7.4 * k, cb.top as f32 + 12.2 * k, cb.left as f32 + 13.2 * k, cb.top as f32 + 4.8 * k, 2.2 * k, INK);
        } else {
            g.rrect(cb.left as f32, cb.top as f32, 17.0 * k, 17.0 * k, 4.0 * k, Fill::Vertical(rgb(0x0A, 0x0C, 0x0B), rgb(0x1E, 0x22, 0x20)), Some(if hot { LIME } else { rgb(0x5A, 0x64, 0x5E) }));
        }
        let mut cl = RECT { left: cb.right + px(8.0), top: by, right: px(250.0), bottom: by + px(16.0) };
        win::text(dc, "Check for updates automatically", &mut cl, if hot { rgb(0xFF, 0xFF, 0xFF) } else { TEXT }, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        let mut nl = RECT { left: cb.right + px(8.0), top: by + px(16.0), right: px(250.0), bottom: by + px(32.0) };
        win::text(dc, "Sends only your Lime version.", &mut nl, DIM, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        hits.push((RECT { left: cb.left, top: by, right: px(250.0), bottom: by + px(32.0) }, Act::Auto));

        let buttons: Vec<(Act, &str, bool, i32)> = match &phase {
            Phase::Checking => vec![(Act::Later, "Close", false, 90)],
            Phase::UpToDate => vec![(Act::Later, "OK", true, 90)],
            Phase::Error(_) => vec![(Act::Later, "Close", false, 84), (Act::Retry, "Try Again", true, 100)],
            Phase::Available { manual: false } => vec![(Act::Skip, "Skip", false, 64), (Act::Later, "Later", false, 70), (Act::Download, "Download & Install", true, 142)],
            Phase::Available { manual: true } => vec![(Act::Skip, "Skip", false, 64), (Act::Later, "Later", false, 70), (Act::Page, "Open Download Page", true, 150)],
            Phase::Downloading(..) => vec![(Act::Later, "Hide", false, 70), (Act::Cancel, "Cancel", false, 80)],
            Phase::Ready(_) => vec![(Act::Later, "Later", false, 70), (Act::Restart, "Restart to Update", true, 140)],
            Phase::Idle => vec![(Act::Later, "Close", false, 90)],
        };
        let mut x = cr.right - px(22.0);
        for (act, label, primary, bw) in buttons.iter().rev() {
            let r = RECT { left: x - px(*bw as f32), top: by + px(2.0), right: x, bottom: by + px(2.0) + bh };
            pill(&g, dc, r, label, *primary, hover == Some(*act), down == Some(*act));
            hits.push((r, *act));
            x = r.left - px(8.0);
        }
        drop(g);
    });
    with(|s| s.hits = hits);
}

fn app_channel() -> String {
    crate::app::settings().update.channel
}

fn hit(x: i32, y: i32) -> Option<Act> {
    with(|s| s.hits.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|h| h.1)).flatten()
}

fn act(a: Act) {
    match a {
        Act::Close | Act::Later => imp::later(),
        Act::Download => imp::download(),
        Act::Skip => imp::skip(),
        Act::Cancel => imp::cancel_download(),
        Act::Restart => imp::restart(),
        Act::Page => imp::open_page(),
        Act::Retry => imp::check_now(),
        Act::Auto => {
            imp::toggle_auto();
            crate::win::update_menu_checks(); // keep Help ▸ Automatically Check in sync
            refresh();
        }
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let xy = |lp: LPARAM| ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(h);
            0
        }
        WM_NCHITTEST => {
            let (x, y) = xy(lp);
            let mut pt = POINT { x, y };
            ScreenToClient(h, &mut pt);
            if hit(pt.x, pt.y).is_none() && pt.y < px(104.0) {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let a = hit(x, y);
            let changed = with(|s| std::mem::replace(&mut s.hover, a) != a).unwrap_or(false);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            SetCursor(LoadCursorW(null_mut(), if a.is_some() { IDC_HAND } else { IDC_ARROW }));
            if changed {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                s.hover = None;
                s.down = None;
            });
            InvalidateRect(h, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let a = hit(x, y);
            with(|s| s.down = a);
            if a.is_some() {
                SetCapture(h);
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let (x, y) = xy(lp);
            let d = with(|s| s.down.take()).flatten();
            InvalidateRect(h, null(), 0);
            if let Some(d) = d.filter(|d| hit(x, y) == Some(*d)) {
                act(d);
            }
            0
        }
        WM_KEYDOWN if wp == 0x1B => {
            imp::later();
            0
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            SetTextColor(wp as HDC, rgb(0xD8, 0xE0, 0xDA));
            SetBkColor(wp as HDC, PANEL);
            with(|s| s.brush).unwrap_or(null_mut()) as LRESULT
        }
        WM_CLOSE => {
            imp::later();
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
