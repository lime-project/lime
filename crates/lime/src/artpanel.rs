//! Now-playing artwork: a shared art loader for the current / selected
//! track (used by the LCD thumbnail and the sidebar panel), and the big
//! square artwork panel with a reflection at the bottom of the sidebar.
//! Shows the playing track's cover, or the selected song's when idle.

use crate::app::{self, WM_APP_ART};
use crate::skin::{self, Font};
use crate::win::{self, buffered_paint, px, ui, w};
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, Thumb, ThumbSize};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeArtPanel";

/// The track whose art is shown: (id, path, is now playing).
#[derive(Clone, PartialEq)]
pub struct Shown {
    pub id: i64,
    pub path: String,
    pub playing: bool,
}

#[derive(Default)]
struct St {
    loader: Option<ArtLoader<u8>>,
    shown: Option<Shown>,
    /// Path cache for the selected song (id → path).
    sel_path: Option<(i64, Option<String>)>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

pub fn register(hinst: HINSTANCE) {
    let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(panel_proc),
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

/// Create the loader; results are announced to `notify` with `WM_APP_ART`.
pub fn init(notify: HWND) {
    let target = notify as isize;
    let loader = ArtCache::default_dir().and_then(|d| ArtCache::new(d).ok()).map(|cache| {
        ArtLoader::new(Arc::new(cache), LoaderConfig { threads: 1, memory_budget: 8 << 20 }, move |_k: u8, _res| unsafe {
            PostMessageW(target as HWND, WM_APP_ART, 0, 0);
        })
    });
    ST.with(|s| s.borrow_mut().loader = loader);
}

pub fn shutdown() {
    let l = ST.with(|s| s.borrow_mut().loader.take());
    drop(l);
}

/// The decoded art of `path` at `size` if ready (queues it otherwise).
pub fn thumb(path: &str, size: ThumbSize) -> Option<Arc<Thumb>> {
    ST.with(|s| {
        let s = s.try_borrow().ok()?;
        match s.loader.as_ref()?.request(0, path, size, 0) {
            RequestStatus::Ready(t) => Some(t),
            _ => None,
        }
    })
}

/// Playing track, else the focused/first selected song.
fn want() -> Option<Shown> {
    if let Some(np) = app::now_playing() {
        return Some(Shown { id: np.row.id, path: np.row.path, playing: true });
    }
    let songs = ui(|u| u.songs);
    let row = crate::list::selected(songs)?;
    let id = app::with(|a| a.ids.get(row).copied()).flatten()?;
    let cached = ST.with(|s| s.borrow().sel_path.clone()).filter(|(i, _)| *i == id);
    let path = match cached {
        Some((_, p)) => p,
        None => {
            let p = app::with(|a| a.db.path_of(id).ok().flatten()).flatten();
            ST.with(|s| s.borrow_mut().sel_path = Some((id, p.clone())));
            p
        }
    };
    Some(Shown { id, path: path?, playing: false })
}

/// Called on the UI poll timer: repaint the panel when its track changed.
pub fn poll() {
    if !win::ui_ready() {
        return;
    }
    let now = want();
    let changed = ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.shown != now {
            s.shown = now;
            true
        } else {
            false
        }
    });
    if changed {
        refresh();
    }
}

pub fn shown() -> Option<Shown> {
    ST.with(|s| s.borrow().shown.clone())
}

pub fn refresh() {
    if let Some(h) = win::art_panel_hwnd() {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

/// Panel geometry for a given width (96-dpi based): label row, square art,
/// reflection.
fn metrics(width: i32) -> (i32, i32, i32, i32) {
    let label = px(22.0);
    let m = px(12.0);
    let art = (width - m * 2).max(px(40.0));
    let refl = art * 22 / 100;
    (label, m, art, refl)
}

/// Height the panel needs at `width`.
pub fn height_for(width: i32) -> i32 {
    let (label, _, art, refl) = metrics(width);
    label + art + refl + px(6.0)
}

unsafe fn paint(h: HWND) {
    let sk = skin::cur();
    let shown = shown();
    buffered_paint(h, |dc, cr| {
        win::fill(dc, &cr, sk.art_bg);
        let (label, m, art, refl) = metrics(cr.right);
        // Header: separator lines and a small-caps label.
        let g = crate::gfx::G::new(dc);
        g.rect(0.0, 0.0, cr.right as f32, 1.0, crate::gfx::Fill::Solid(rgb_dark()));
        if !sk.flat {
            g.rect(0.0, 1.0, cr.right as f32, 1.0, crate::gfx::Fill::A(crate::gfx::wa(16)));
        }
        drop(g);
        let caption = match &shown {
            Some(s) if s.playing => "NOW PLAYING",
            Some(_) => "SELECTED ITEM",
            None => "NOTHING PLAYING",
        };
        let mut lr = RECT { left: m, top: px(2.0), right: cr.right - m, bottom: label };
        if let Some(shadow) = sk.section_shadow {
            let mut s = RECT { top: lr.top + 1, bottom: lr.bottom + 1, ..lr };
            win::text(dc, caption, &mut s, shadow, skin::font(Font::Small), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        }
        win::text(dc, caption, &mut lr, sk.art_label, skin::font(Font::Small), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        let x = (cr.right - art) / 2;
        let y = label;
        let t = shown.as_ref().and_then(|s| thumb(&s.path, ThumbSize::for_px(art as u32)));
        let img = t.as_ref().map(|t| (t.width, t.height, t.bgra.as_slice()));
        sk.art_with_reflection(dc, x, y, art, refl, img);
    });
}

fn rgb_dark() -> COLORREF {
    win::rgb(0x02, 0x02, 0x03)
}

unsafe extern "system" fn panel_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !win::ui_ready() {
        return DefWindowProcW(h, msg, wp, lp);
    }
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
