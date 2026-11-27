//! Custom window frame (every skin draws its own caption): the caption bar is part of the client area and
//! painted by the menu-bar window, while the window keeps its standard
//! `WS_OVERLAPPEDWINDOW` style so Windows still provides moving, Aero Snap,
//! Win+arrow, the system menu, min/max animations, the DWM shadow and the
//! invisible resize borders on the left, right and bottom edges.
//!
//! * `WM_NCCALCSIZE` keeps the standard frame on three sides and gives the
//!   caption to the client (plus the off-screen inset when maximised).
//! * `WM_NCHITTEST` adds the top resize edge, caption drag area (empty
//!   caption and toolbar space), the icon (system menu) and the three
//!   caption buttons, reported as `HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE` so
//!   Windows 11 shows its snap-layout flyout over maximise.
//! * The non-client button clicks are handled here (DefWindowProc would draw
//!   classic buttons).

use crate::skin::{self, BtnState, CapBtn};
use crate::win::{px, ui};
use std::cell::Cell;
use std::mem::{size_of, zeroed};
use std::ptr::null;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    static HOT: Cell<Option<usize>> = const { Cell::new(None) };
    static DOWN: Cell<Option<usize>> = const { Cell::new(None) };
    static ACTIVE: Cell<bool> = const { Cell::new(true) };
}

/// Caption button size (96-dpi px).
const BTN_W: f32 = 28.0;
const BTN_H: f32 = 19.0;
const BTN_GAP: f32 = 3.0;
/// Top resize strip inside the client area (restored windows).
const TOP_GRIP: f32 = 5.0;

pub fn active() -> bool {
    ACTIVE.with(|a| a.get())
}

/// Hit columns of the three caption buttons [min, max, close] in main
/// client coordinates: full caption-row height so the screen edge still hits
/// them when maximised.
pub fn button_cells(cw: i32) -> [RECT; 3] {
    let mh = px(skin::cur().menu_h);
    let (w, gap) = (px(BTN_W), px(BTN_GAP));
    let right = cw - px(6.0);
    let mut out = [RECT { left: 0, top: 0, right: 0, bottom: 0 }; 3];
    for (i, o) in out.iter_mut().enumerate() {
        let r = right - (2 - i as i32) * (w + gap);
        *o = RECT { left: r - w - if i == 0 { 0 } else { gap / 2 }, top: 0, right: r + if i == 2 { px(6.0) } else { gap / 2 }, bottom: mh };
    }
    out
}

/// Painted capsule of caption button `i` (inside its cell).
pub fn button_face(cw: i32, i: usize) -> RECT {
    let mh = px(skin::cur().menu_h);
    let (w, h, gap) = (px(BTN_W), px(BTN_H), px(BTN_GAP));
    let right = cw - px(6.0) - (2 - i as i32) * (w + gap);
    let top = (mh - h) / 2;
    RECT { left: right - w, top, right, bottom: top + h }
}

/// App icon in the caption (system-menu hit area).
pub fn icon_rect() -> RECT {
    let mh = px(skin::cur().menu_h);
    let s = px(16.0);
    RECT { left: px(8.0), top: (mh - s) / 2, right: px(8.0) + s, bottom: (mh - s) / 2 + s }
}

/// Left edge for the menu titles (after the icon).
pub fn menu_left() -> i32 {
    icon_rect().right + px(6.0)
}

pub fn button_state(i: usize) -> BtnState {
    let (hot, down) = (HOT.with(|c| c.get()), DOWN.with(|c| c.get()));
    if down == Some(i) && hot == Some(i) {
        BtnState::Down
    } else if hot == Some(i) && down.is_none() {
        BtnState::Hot
    } else {
        BtnState::Normal
    }
}

/// Paint the caption buttons into the menu-bar DC (main client coords).
pub unsafe fn paint_buttons(dc: HDC, cw: i32) {
    let sk = skin::cur();
    let main = ui(|u| u.main);
    let zoomed = IsZoomed(main) != 0;
    let gr = crate::gfx::G::new(dc);
    for i in 0..3 {
        let r = button_face(cw, i);
        let which = match i {
            0 => CapBtn::Min,
            1 if zoomed => CapBtn::Restore,
            1 => CapBtn::Max,
            _ => CapBtn::Close,
        };
        sk.caption_button(&gr, r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, which, button_state(i), active());
    }
}

fn resize_border(hwnd: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// `WM_NCCALCSIZE`: Some(result) when the custom frame handled it.
pub unsafe fn nccalcsize(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if wp == 0 {
        return None;
    }
    let p = &mut *(lp as *mut NCCALCSIZE_PARAMS);
    let top = p.rgrc[0].top;
    let r = DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
    p.rgrc[0].top = top;
    if IsZoomed(hwnd) != 0 {
        // A maximised window hangs its frame off-screen on every side.
        p.rgrc[0].top += resize_border(hwnd);
    }
    Some(r)
}

/// `WM_NCHITTEST` refinement; `def` is DefWindowProc's answer.
pub unsafe fn hittest(hwnd: HWND, lp: LPARAM, def: LRESULT) -> LRESULT {
    if def != HTCLIENT as LRESULT {
        return def;
    }
    let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
    ScreenToClient(hwnd, &mut pt);
    let mut cr: RECT = zeroed();
    GetClientRect(hwnd, &mut cr);
    let zoomed = IsZoomed(hwnd) != 0;
    let grip = px(TOP_GRIP);
    if !zoomed && pt.y < grip {
        let corner = resize_border(hwnd) * 2;
        return if pt.x < corner {
            HTTOPLEFT
        } else if pt.x >= cr.right - corner {
            HTTOPRIGHT
        } else {
            HTTOP
        } as LRESULT;
    }
    let f = skin::frame();
    if pt.y < f.menu_h {
        for (i, c) in button_cells(cr.right).iter().enumerate() {
            if pt.x >= c.left && pt.x < c.right {
                return [HTMINBUTTON, HTMAXBUTTON, HTCLOSE][i] as LRESULT;
            }
        }
        let ic = icon_rect();
        if pt.x < ic.right + px(3.0) {
            return HTSYSMENU as LRESULT;
        }
        return HTCAPTION as LRESULT;
    }
    if pt.y < f.tool_bot {
        return HTCAPTION as LRESULT;
    }
    HTCLIENT as LRESULT
}

/// Should the menu-bar child let this point fall through to the main
/// window's hit test? (client coords of the menu bar = main client coords)
pub fn menubar_transparent(y: i32, over_title: bool) -> bool {
    let main = ui(|u| u.main);
    let zoomed = unsafe { IsZoomed(main) != 0 };
    if !zoomed && y < px(TOP_GRIP) {
        return true;
    }
    !over_title
}

fn btn_of(ht: WPARAM) -> Option<usize> {
    match ht as u32 {
        HTMINBUTTON => Some(0),
        HTMAXBUTTON => Some(1),
        HTCLOSE => Some(2),
        _ => None,
    }
}

fn repaint_caption() {
    if crate::win::ui_ready() {
        ui(|u| unsafe { InvalidateRect(u.menubar, null(), 0) });
    }
}

/// Non-client mouse messages over the caption buttons; Some = handled.
pub unsafe fn nc_mouse(hwnd: HWND, msg: u32, wp: WPARAM) -> Option<LRESULT> {
    match msg {
        WM_NCMOUSEMOVE => {
            let b = btn_of(wp);
            if HOT.with(|c| c.replace(b)) != b {
                repaint_caption();
            }
            if b.is_some() {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            None
        }
        WM_NCMOUSELEAVE => {
            HOT.with(|c| c.set(None));
            DOWN.with(|c| c.set(None));
            repaint_caption();
            None
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
            let b = btn_of(wp)?;
            DOWN.with(|c| c.set(Some(b)));
            HOT.with(|c| c.set(Some(b)));
            repaint_caption();
            Some(0)
        }
        WM_NCLBUTTONUP => {
            let b = btn_of(wp);
            let down = DOWN.with(|c| c.replace(None));
            repaint_caption();
            let b = b?;
            if down == Some(b) {
                let cmd = match b {
                    0 => SC_MINIMIZE,
                    1 if IsZoomed(hwnd) != 0 => SC_RESTORE,
                    1 => SC_MAXIMIZE,
                    _ => SC_CLOSE,
                };
                HOT.with(|c| c.set(None));
                PostMessageW(hwnd, WM_SYSCOMMAND, cmd as WPARAM, 0);
            }
            Some(0)
        }
        WM_NCRBUTTONDOWN | WM_NCRBUTTONUP if btn_of(wp).is_some() => Some(0),
        _ => None,
    }
}

/// `WM_ACTIVATE` / `WM_NCACTIVATE`: remember for the caption text colour.
pub fn set_active(on: bool) {
    if ACTIVE.with(|a| a.replace(on)) != on {
        repaint_caption();
    }
}

/// Apply the custom frame (skin switch / startup) and the DWM border
/// colour.
pub fn apply(hwnd: HWND) {
    use windows_sys::Win32::Graphics::Dwm::*;
    let sk = skin::cur();
    unsafe {
        // DWMWA_BORDER_COLOR: our near-black edge.
        let c: u32 = sk.frame_border;
        DwmSetWindowAttribute(hwnd, 34, &c as *const u32 as *const _, 4);
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}
