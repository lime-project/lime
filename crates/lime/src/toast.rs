//! Import notification: a small glossy popup at the bottom right of the main
//! window ("Imported 12 songs (Mezzanine by Massive Attack)") with Undo,
//! Review… (when tag changes wait for review) and a close box. Hides itself
//! after a while unless the mouse is over it. Placement, stacking and the
//! show / hide animation come from [`crate::toastfx`].

use crate::gfx::{self, Fill, G};
use crate::skin::{self, Font};
use crate::win::{self, px, ui, w};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeToast";
const TIMER_HIDE: usize = 1;
const SHOW_MS: u32 = 14_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Undo,
    Review,
    Close,
}

#[derive(Default)]
struct St {
    hwnd: HWND,
    text: String,
    sub: String,
    batch: Option<i64>,
    review: bool,
    undo: bool,
    /// Red cross instead of the check mark ("Import failed").
    problem: bool,
    hits: Vec<(RECT, Action)>,
    hover: Option<Action>,
    inside: bool,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

pub fn register(hinst: HINSTANCE) {
    let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(proc_),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: n.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
}

fn size() -> (i32, i32) {
    (px(460.0), px(64.0))
}

/// Show `text` for import `batch` (Undo), with Review… when `review`.
pub fn show(text: &str, sub: &str, batch: Option<i64>, review: bool) {
    show_icon(text, sub, batch, review, false);
}

/// Something went wrong ("Import failed"): the red cross icon.
pub fn show_problem(text: &str, sub: &str) {
    show_icon(text, sub, None, false, true);
}

fn show_icon(text: &str, sub: &str, batch: Option<i64>, review: bool, problem: bool) {
    let main = ui(|u| u.main);
    let h = with(|s| {
        if s.hwnd.is_null() {
            let c = w(CLASS);
            s.hwnd = unsafe { CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, c.as_ptr(), null(), WS_POPUP, 0, 0, 10, 10, main, null_mut(), null_mut(), null()) };
        }
        s.text = text.to_string();
        s.sub = sub.to_string();
        s.batch = batch;
        s.review = review;
        s.undo = batch.is_some();
        s.problem = problem;
        s.hover = None;
        s.hwnd
    });
    let Some(h) = h else { return };
    let (tw, th) = size();
    crate::toastfx::show(h, paint, tw, th);
    unsafe { SetTimer(h, TIMER_HIDE, SHOW_MS, None) };
}

pub fn hide() {
    if let Some(h) = with(|s| s.hwnd).filter(|h| !h.is_null()) {
        unsafe {
            KillTimer(h, TIMER_HIDE);
        }
        crate::toastfx::hide(h);
    }
}

/// The body (drawn by [`crate::toastfx`] into its layered window).
unsafe fn paint(dc: HDC, cr: RECT) {
    let sk = skin::cur();
    {
        let g = G::new(dc);
        g.rect(0.0, 0.0, cr.right as f32, cr.bottom as f32, Fill::Solid(win::rgb(0, 0, 0)));
        g.rrect(0.0, 0.0, cr.right as f32, cr.bottom as f32, px(7.0) as f32, Fill::Stops([(0.0, gfx::argb(win::rgb(0x34, 0x3A, 0x38))), (0.48, gfx::argb(win::rgb(0x1C, 0x20, 0x1F))), (0.52, gfx::argb(win::rgb(0x0E, 0x10, 0x10))), (1.0, gfx::argb(win::rgb(0x06, 0x07, 0x07)))]), Some(skin::mix(sk.accent, win::rgb(0, 0, 0), 0.45)));
        let k = px(1.0) as f32;
        let Some((text, sub, review, undo, hover, problem)) = with(|s| (s.text.clone(), s.sub.clone(), s.review, s.undo, s.hover, s.problem)) else { return };
        // Check mark (or a red cross when something failed).
        let (bx, by, d) = (px(12.0) as f32, (cr.bottom as f32 - 26.0 * k) / 2.0, 26.0 * k);
        if problem {
            crate::status::icon_failed(&g, bx, by, d);
        } else {
            crate::status::icon_check(&g, bx, by, d);
        }
        let tx = px(48.0);
        let mut hits = Vec::new();
        // Links on the right.
        let mut x = cr.right - px(10.0);
        let close = RECT { left: x - px(18.0), top: px(6.0), right: x, bottom: px(24.0) };
        let cc = if hover == Some(Action::Close) { sk.row_text } else { sk.dim };
        g.line((close.left + px(5.0)) as f32, (close.top + px(5.0)) as f32, (close.right - px(5.0)) as f32, (close.bottom - px(5.0)) as f32, 1.6 * k, cc);
        g.line((close.right - px(5.0)) as f32, (close.top + px(5.0)) as f32, (close.left + px(5.0)) as f32, (close.bottom - px(5.0)) as f32, 1.6 * k, cc);
        hits.push((close, Action::Close));
        x -= px(24.0);
        let link = |label: &str, act: Action, x: &mut i32, hits: &mut Vec<(RECT, Action)>| {
            let wd = px(8.0 * label.chars().count() as f32 * 0.82 + 18.0);
            let r = RECT { left: *x - wd, top: cr.bottom - px(28.0), right: *x, bottom: cr.bottom - px(8.0) };
            let hot = hover == Some(act);
            g.rrect(r.left as f32, r.top as f32, wd as f32, (r.bottom - r.top) as f32, px(10.0) as f32, Fill::Vertical(if hot { sk.accent_hi } else { skin::mix(sk.accent, win::rgb(0x10, 0x10, 0x10), 0.25) }, sk.accent_lo), None);
            let mut tr = r;
            win::text(dc, label, &mut tr, win::rgb(0x0A, 0x12, 0x04), skin::font(Font::Bold), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            hits.push((r, act));
            *x = r.left - px(6.0);
        };
        if undo {
            link("Undo", Action::Undo, &mut x, &mut hits);
        }
        if review {
            link("Review\u{2026}", Action::Review, &mut x, &mut hits);
        }
        let mut t = RECT { left: tx, top: px(9.0), right: cr.right - px(34.0), bottom: px(29.0) };
        win::text(dc, &text, &mut t, win::rgb(0xF2, 0xF6, 0xF0), skin::font(Font::Bold), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        let mut s = RECT { left: tx, top: px(31.0), right: x - px(4.0), bottom: px(52.0) };
        win::text(dc, &sub, &mut s, skin::mix(sk.accent, win::rgb(0xFF, 0xFF, 0xFF), 0.35), skin::font(Font::Normal), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        drop(g);
        with(|s| s.hits = hits);
    }
}

fn hit(x: i32, y: i32) -> Option<Action> {
    with(|s| s.hits.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|h| h.1)).flatten()
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // Layered: the picture comes from toastfx, nothing to paint.
            ValidateRect(h, null());
            0
        }
        WM_NCHITTEST => crate::toastfx::hit_test(h, lp),
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_TIMER => {
            if !with(|s| s.inside).unwrap_or(false) {
                hide();
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = crate::toastfx::body_xy(lp);
            let a = hit(x, y);
            let changed = with(|s| {
                s.inside = true;
                std::mem::replace(&mut s.hover, a) != a
            })
            .unwrap_or(false);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            SetCursor(LoadCursorW(null_mut(), if a.is_some() { IDC_HAND } else { IDC_ARROW }));
            if changed {
                crate::toastfx::redraw(h);
            }
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                s.inside = false;
                s.hover = None;
            });
            crate::toastfx::redraw(h);
            SetTimer(h, TIMER_HIDE, 5000, None);
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = crate::toastfx::body_xy(lp);
            let batch = with(|s| s.batch).flatten();
            match hit(x, y) {
                Some(Action::Close) => hide(),
                Some(Action::Undo) => {
                    hide();
                    if let Some(b) = batch {
                        crate::importer::undo(b);
                    }
                }
                Some(Action::Review) => {
                    hide();
                    if let Some(b) = batch {
                        crate::dialogs::review::open(b);
                    }
                }
                None => {}
            }
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
