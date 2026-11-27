//! about: the Licenses viewer — Lime's LICENSE and every third-party
//! notice (the same text lime-pack ships as THIRD-PARTY-NOTICES.txt), with
//! a search-by-name list on the left and the selected text on the right.

use super::{font, k, rgb, BORDER, DIM, LICENSE, LIME, LIME_HI, NOTICES, TEXT};
use crate::gfx::{ca, wa, Fill, G};
use crate::skin::{self, Font};
use crate::win::{px, w};
use lime_update::notices::{self, Notice};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{SetWindowTheme, DRAWITEMSTRUCT, EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "LimeLicenses";
const VW: f32 = 900.0;
const VH: f32 = 560.0;
const HEAD: f32 = 86.0;
const LEFT_W: f32 = 236.0;
const ID_SEARCH: usize = 10;
const ID_LIST: usize = 11;
const ID_TEXT: usize = 12;
const ID_CLOSE: usize = 13;
const FIELD: COLORREF = rgb(0x06, 0x08, 0x07);
const FIELD_TEXT: COLORREF = rgb(0xD8, 0xE0, 0xDA);

/// One row of the list.
pub struct Entry {
    pub label: String,
    pub sub: String,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Lime,
    All,
    Crate(Notice),
}

pub fn entries() -> Vec<Entry> {
    let mut v = vec![
        Entry { label: "Lime".into(), sub: "LICENSE".into(), kind: Kind::Lime },
        Entry { label: "All third-party notices".into(), sub: "THIRD-PARTY-NOTICES.txt".into(), kind: Kind::All },
    ];
    for n in notices::parse(NOTICES) {
        v.push(Entry { label: format!("{} {}", n.name, n.version), sub: n.license.clone(), kind: Kind::Crate(n) });
    }
    v
}

/// Indices of the entries whose name contains every word of `q`
/// (case-insensitive).
pub fn filter(e: &[Entry], q: &str) -> Vec<usize> {
    let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    e.iter()
        .enumerate()
        .filter(|(_, x)| {
            let l = x.label.to_lowercase();
            words.iter().all(|w| l.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The full-text sections ("Applies to: …") that cover `name version`.
fn texts_for(name: &str, version: &str) -> Vec<&'static str> {
    let Some(pos) = NOTICES.find(notices::TEXTS_MARKER) else { return Vec::new() };
    let tail = &NOTICES[pos..];
    let key = format!("{name} {version}");
    let sep = "-------------------------------------------------------------------------------";
    tail.split(sep)
        .filter(|sec| {
            let first = sec.trim_start().lines().next().unwrap_or("");
            first.strip_prefix("Applies to: ").is_some_and(|who| who.split(", ").any(|w| w == key || w.starts_with(&format!("{key} ("))))
        })
        .map(|s| s.trim())
        .collect()
}

pub fn text_of(e: &Entry) -> String {
    let t = match &e.kind {
        Kind::Lime => LICENSE.to_string(),
        Kind::All => NOTICES.to_string(),
        Kind::Crate(n) => {
            let mut s = format!("{} {}\r\nLicense: {}\r\n", n.name, n.version, n.license);
            if !n.repository.is_empty() {
                s.push_str(&format!("Source: {}\r\n", n.repository));
            }
            let texts = texts_for(&n.name, &n.version);
            if texts.is_empty() {
                s.push_str("\r\nSee the crate's repository for the full license text.\r\n");
            }
            for t in texts {
                s.push_str("\r\n");
                s.push_str(&"\u{2500}".repeat(40));
                s.push_str("\r\n");
                s.push_str(t);
                s.push_str("\r\n");
            }
            s
        }
    };
    t.replace("\r\n", "\n").replace('\n', "\r\n")
}

struct St {
    hwnd: HWND,
    about: HWND,
    search: HWND,
    list: HWND,
    text: HWND,
    close: HWND,
    brush: HBRUSH,
    entries: Vec<Entry>,
    shown: Vec<usize>,
    close_hot: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn hwnd() -> Option<HWND> {
    with(|s| s.hwnd).filter(|h| !h.is_null() && unsafe { IsWindow(*h) } != 0)
}

/// Is `h` the viewer?
pub fn is(h: HWND) -> bool {
    hwnd() == Some(h)
}

pub fn close() {
    if let Some(h) = hwnd() {
        unsafe { DestroyWindow(h) };
    }
}

pub fn open(about: Option<HWND>) {
    if let Some(h) = hwnd() {
        unsafe { SetForegroundWindow(h) };
        return;
    }
    let Some(about) = about else { return };
    unsafe { create(about) };
}

/// Debug: type `q` into the search box.
pub fn search(q: &str) {
    if let Some(s) = with(|s| s.search) {
        let t = w(q);
        unsafe { SetWindowTextW(s, t.as_ptr()) };
    }
}

unsafe fn create(about: HWND) {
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
    let mut r: RECT = zeroed();
    GetWindowRect(about, &mut r);
    let (ww, wh) = (px(VW), px(VH));
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let title = w("Licenses");
    let h = CreateWindowExW(0, cls.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, cx - ww / 2, cy - wh / 2, ww, wh, about, null_mut(), hinst, null());
    if h.is_null() {
        return;
    }
    let dwm = windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let round: u32 = 2;
    dwm(h, 33, &round as *const u32 as *const _, 4);
    let border: u32 = BORDER;
    dwm(h, 34, &border as *const u32 as *const _, 4);

    let edit = w("EDIT");
    let lb = w("LISTBOX");
    let btn = w("BUTTON");
    let pad = px(20.0);
    let top = px(HEAD) + px(14.0);
    let lw = px(LEFT_W);
    // Screen readers name an edit after the label just before it in
    // z-order: a zero-size label carries "Search licenses by name".
    let stc = w("STATIC");
    let sname = w("Search licenses by name");
    CreateWindowExW(0, stc.as_ptr(), sname.as_ptr(), WS_CHILD | WS_VISIBLE, pad, top, 0, 0, h, null_mut(), hinst, null());
    let search = CreateWindowExW(0, edit.as_ptr(), null(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32, pad + px(26.0), top + px(5.0), lw - px(34.0), px(16.0), h, ID_SEARCH as HMENU, hinst, null());
    let cue = w("Search by name");
    SendMessageW(search, 0x1501 /* EM_SETCUEBANNER */, 1, cue.as_ptr() as LPARAM);
    let lname = w("Components");
    CreateWindowExW(0, stc.as_ptr(), lname.as_ptr(), WS_CHILD | WS_VISIBLE, pad, top, 0, 0, h, null_mut(), hinst, null());
    let list = CreateWindowExW(
        0,
        lb.as_ptr(),
        null(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
        pad,
        top + px(36.0),
        lw,
        wh - top - px(36.0) - pad,
        h,
        ID_LIST as HMENU,
        hinst,
        null(),
    );
    let tname = w("License text");
    CreateWindowExW(0, stc.as_ptr(), tname.as_ptr(), WS_CHILD | WS_VISIBLE, pad, top, 0, 0, h, null_mut(), hinst, null());
    let text = CreateWindowExW(
        0,
        edit.as_ptr(),
        null(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | WS_HSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32,
        pad + lw + px(18.0),
        top + px(6.0),
        ww - (pad + lw + px(18.0)) - pad - px(6.0),
        wh - top - pad - px(12.0),
        h,
        ID_TEXT as HMENU,
        hinst,
        null(),
    );
    let close_t = w("Close");
    let close = CreateWindowExW(0, btn.as_ptr(), close_t.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32, ww - px(40.0), px(10.0), px(28.0), px(28.0), h, ID_CLOSE as HMENU, hinst, null());
    SendMessageW(text, EM_SETLIMITTEXT, 0, 0);
    SendMessageW(search, WM_SETFONT, skin::font(Font::Normal) as WPARAM, 1);
    SendMessageW(list, WM_SETFONT, skin::font(Font::Normal) as WPARAM, 1);
    SendMessageW(text, WM_SETFONT, mono() as WPARAM, 1);
    SendMessageW(list, LB_SETITEMHEIGHT, 0, px(34.0) as LPARAM);
    let dark = w("DarkMode_Explorer");
    for c in [list, text, search] {
        SetWindowTheme(c, dark.as_ptr(), null());
        SetWindowSubclass(c, Some(child_proc), 2, 0);
    }
    SetWindowSubclass(close, Some(child_proc), 2, 0);
    let entries = entries();
    ST.with(|s| {
        *s.borrow_mut() = Some(St { hwnd: h, about, search, list, text, close, brush: CreateSolidBrush(FIELD), entries, shown: Vec::new(), close_hot: false });
    });
    refill("");
    ShowWindow(h, SW_SHOW);
    SetForegroundWindow(h);
    SetFocus(search);
}

/// Monospace face for license texts.
fn mono() -> HFONT {
    thread_local! { static F: std::cell::Cell<(i32, HFONT)> = const { std::cell::Cell::new((0, null_mut())) }; }
    let hp = px(12.0);
    F.with(|c| {
        if c.get().0 == hp {
            return c.get().1;
        }
        let mut lf: LOGFONTW = unsafe { zeroed() };
        lf.lfHeight = -hp;
        lf.lfWeight = 400;
        lf.lfQuality = CLEARTYPE_QUALITY as u8;
        for (i, ch) in "Consolas".encode_utf16().enumerate() {
            lf.lfFaceName[i] = ch;
        }
        let f = unsafe { CreateFontIndirectW(&lf) };
        c.set((hp, f));
        f
    })
}

/// Rebuild the list for search text `q`, keeping the selection if it
/// survives the filter.
fn refill(q: &str) {
    let Some((list, prev)) = with(|s| {
        let cur = unsafe { SendMessageW(s.list, LB_GETCURSEL, 0, 0) };
        let prev = if cur >= 0 { s.shown.get(cur as usize).copied() } else { None };
        s.shown = filter(&s.entries, q);
        (s.list, prev)
    }) else {
        return;
    };
    unsafe {
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        let labels: Vec<String> = with(|s| s.shown.iter().map(|&i| s.entries[i].label.clone()).collect()).unwrap_or_default();
        for l in &labels {
            let t = w(l);
            SendMessageW(list, LB_ADDSTRING, 0, t.as_ptr() as LPARAM);
        }
        let sel = with(|s| prev.and_then(|p| s.shown.iter().position(|&i| i == p)).unwrap_or(0)).unwrap_or(0);
        if !labels.is_empty() {
            SendMessageW(list, LB_SETCURSEL, sel, 0);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        InvalidateRect(list, null(), 1);
    }
    show_selected();
    if let Some(h) = hwnd() {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

fn show_selected() {
    let Some((text, t)) = with(|s| {
        let cur = unsafe { SendMessageW(s.list, LB_GETCURSEL, 0, 0) };
        let t = if cur >= 0 {
            s.shown.get(cur as usize).map(|&i| text_of(&s.entries[i])).unwrap_or_default()
        } else if s.shown.is_empty() {
            "No component matches the search.".to_string()
        } else {
            String::new()
        };
        (s.text, t)
    }) else {
        return;
    };
    let t = w(&t);
    unsafe {
        SetWindowTextW(text, t.as_ptr());
        SendMessageW(text, EM_SETSEL, 0, 0);
        SendMessageW(text, EM_SCROLLCARET, 0, 0);
    }
}

unsafe fn paint(h: HWND) {
    let (n, close_hot) = with(|s| (s.entries.len().saturating_sub(2), s.close_hot)).unwrap_or((0, false));
    let shown = with(|s| s.shown.len()).unwrap_or(0);
    crate::win::buffered_paint(h, |dc, cr| {
        let g = G::new(dc);
        let k = k();
        let (ww, wh) = (cr.right as f32, cr.bottom as f32);
        g.rect(0.0, 0.0, ww, wh, Fill::Vertical(rgb(0x0F, 0x13, 0x12), rgb(0x06, 0x08, 0x07)));
        g.rect(0.0, 0.0, ww, px(HEAD) as f32, Fill::Stops([(0.0, crate::gfx::argb(rgb(0x26, 0x2C, 0x29))), (0.5, crate::gfx::argb(rgb(0x15, 0x19, 0x17))), (0.51, crate::gfx::argb(rgb(0x0C, 0x0E, 0x0D))), (1.0, crate::gfx::argb(rgb(0x0F, 0x12, 0x11)))]));
        g.ellipse_a(-ww * 0.1, -px(40.0) as f32, ww * 0.7, px(150.0) as f32, Fill::Glow(ca(LIME, 22), ca(LIME, 0), 0.0), None);
        g.line(0.0, px(HEAD) as f32, ww, px(HEAD) as f32, 1.0, rgb(0x26, 0x2C, 0x29));
        // Icon.
        let isz = px(40.0);
        let icon = LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, isz, isz, 0) as HICON;
        // Fields: search box, list well, text well.
        let pad = px(20.0) as f32;
        let top = (px(HEAD) + px(14.0)) as f32;
        let lw = px(LEFT_W) as f32;
        g.rrect(pad, top, lw, px(26.0) as f32, 13.0 * k, Fill::Solid(FIELD), Some(rgb(0x34, 0x3C, 0x38)));
        // Magnifier.
        let (mx, my) = (pad + 13.0 * k, top + 12.0 * k);
        g.ring(mx - 4.5 * k, my - 4.5 * k, 9.0 * k, 9.0 * k, 1.5 * k, DIM);
        g.line(mx + 3.2 * k, my + 3.2 * k, mx + 6.5 * k, my + 6.5 * k, 1.8 * k, DIM);
        let lt = top + px(36.0) as f32;
        g.rrect(pad - 2.0, lt - 2.0, lw + 4.0, wh - lt - pad + 4.0, 6.0 * k, Fill::Solid(FIELD), Some(rgb(0x22, 0x28, 0x25)));
        let tx = pad + lw + px(12.0) as f32;
        g.rrect(tx, top, ww - tx - pad, wh - top - pad, 6.0 * k, Fill::Solid(FIELD), Some(rgb(0x22, 0x28, 0x25)));
        g.rrect_line(0.0, 0.0, ww, wh, 8.0 * k, ca(LIME, 30), 3.0 * k);
        g.rect(px(60.0) as f32, 1.0, ww - px(120.0) as f32, 1.0, Fill::A(ca(LIME_HI, 50)));
        g.rrect_line(1.0, 1.0, ww - 2.0, wh - 2.0, 7.0 * k, wa(14), 1.0);
        // Close box.
        let _ = close_hot;
        drop(g);
        DrawIconEx(dc, px(22.0), px(20.0), icon, isz, isz, 0, null_mut(), DI_NORMAL);
        DestroyIcon(icon);
        let mut t = RECT { left: px(76.0), top: px(16.0), right: cr.right - px(60.0), bottom: px(40.0) };
        crate::win::text(dc, "Licenses", &mut t, rgb(0xFF, 0xFF, 0xFF), font(17.0, 700, false), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        let mut s = RECT { left: px(76.0), top: px(40.0), right: cr.right - px(24.0), bottom: px(56.0) };
        let sub = format!("Lime {} and the {} open-source components it is built with", lime_update::VERSION, n);
        crate::win::text(dc, &sub, &mut s, LIME, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        let mut s2 = RECT { left: px(76.0), top: px(57.0), right: cr.right - px(24.0), bottom: px(73.0) };
        crate::win::text(dc, "iPod is a trademark of Apple Inc. Lime is not affiliated with Apple Inc., Microsoft or the Soulseek project.", &mut s2, DIM, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        if shown == 0 {
            let mut e = RECT { left: pad as i32 + px(10.0), top: lt as i32 + px(12.0), right: (pad + lw) as i32 - px(10.0), bottom: lt as i32 + px(60.0) };
            crate::win::text(dc, "No matches", &mut e, DIM, skin::font(Font::Normal), DT_CENTER | DT_SINGLELINE);
        }
    });
}

unsafe fn draw_item(dis: &DRAWITEMSTRUCT) {
    if dis.CtlID as usize == ID_CLOSE {
        let hot = with(|s| s.close_hot).unwrap_or(false);
        let r = dis.rcItem;
        let (bw, bh) = (r.right - r.left, r.bottom - r.top);
        crate::win::fill(dis.hDC, &r, rgb(0x20, 0x25, 0x23));
        let g = G::new(dis.hDC);
        let k = k();
        let (fw, fh) = (bw as f32, bh as f32);
        // Background matches the header gradient around y≈24.
        g.rect(0.0, 0.0, fw, fh, Fill::Vertical(rgb(0x22, 0x27, 0x25), rgb(0x1B, 0x20, 0x1E)));
        let focus = dis.itemState & ODS_FOCUS != 0;
        let d = fw.min(fh) - 4.0 * k;
        if hot || focus {
            g.ellipse_a((fw - d) / 2.0, (fh - d) / 2.0, d, d, Fill::Vertical(rgb(0x3C, 0x44, 0x40), rgb(0x16, 0x1A, 0x18)), Some(ca(LIME, if focus { 220 } else { 110 })));
        }
        let (mx, my) = (fw / 2.0, fh / 2.0);
        let c = if hot { rgb(0xFF, 0xFF, 0xFF) } else { DIM };
        let e = 4.5 * k;
        g.line(mx - e, my - e, mx + e, my + e, 1.6 * k, c);
        g.line(mx + e, my - e, mx - e, my + e, 1.6 * k, c);
        return;
    }
    if dis.CtlID as usize != ID_LIST || dis.itemID == u32::MAX {
        if dis.CtlID as usize == ID_LIST {
            crate::win::fill(dis.hDC, &dis.rcItem, FIELD);
        }
        return;
    }
    let Some((label, sub)) = with(|s| s.shown.get(dis.itemID as usize).map(|&i| (s.entries[i].label.clone(), s.entries[i].sub.clone()))).flatten() else { return };
    let sel = dis.itemState & ODS_SELECTED != 0;
    let focus = dis.itemState & ODS_FOCUS != 0;
    let r = dis.rcItem;
    crate::win::fill(dis.hDC, &r, FIELD);
    if sel {
        let g = G::new(dis.hDC);
        let k = k();
        let (x, y, fw, fh) = (r.left as f32 + 3.0 * k, r.top as f32 + 1.0 * k, (r.right - r.left) as f32 - 6.0 * k, (r.bottom - r.top) as f32 - 2.0 * k);
        g.rrect(x, y, fw, fh, 4.0 * k, Fill::Stops([(0.0, crate::gfx::argb(rgb(0x2E, 0x4A, 0x10))), (0.5, crate::gfx::argb(rgb(0x22, 0x3A, 0x0A))), (0.5, crate::gfx::argb(rgb(0x1A, 0x30, 0x06))), (1.0, crate::gfx::argb(rgb(0x1E, 0x36, 0x08)))]), Some(if focus { LIME } else { rgb(0x3E, 0x6A, 0x12) }));
        g.rrect_a(x + 1.0, y + 1.0, fw - 2.0, fh * 0.45, 3.0 * k, Fill::VA(wa(30), wa(4)), None);
    }
    let mut a = RECT { left: r.left + px(12.0), top: r.top + px(3.0), right: r.right - px(8.0), bottom: r.top + px(18.0) };
    crate::win::text(dis.hDC, &label, &mut a, if sel { rgb(0xFF, 0xFF, 0xFF) } else { TEXT }, skin::font(Font::Bold), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    let mut b = RECT { left: r.left + px(12.0), top: r.top + px(17.0), right: r.right - px(8.0), bottom: r.bottom - px(2.0) };
    crate::win::text(dis.hDC, &sub, &mut b, if sel { LIME_HI } else { DIM }, skin::font(Font::Normal), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
}

unsafe fn focus_step(from: HWND, back: bool) {
    let Some(order) = with(|s| [s.search, s.list, s.text, s.close]) else { return };
    let i = order.iter().position(|&c| c == from).unwrap_or(0);
    let j = if back { (i + 3) % 4 } else { (i + 1) % 4 };
    SetFocus(order[j]);
}

unsafe extern "system" fn child_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _d: usize) -> LRESULT {
    let id = GetDlgCtrlID(h) as usize;
    match msg {
        WM_GETDLGCODE if id == ID_CLOSE => return (DLGC_WANTALLKEYS | DLGC_BUTTON) as LRESULT,
        WM_KEYDOWN => match wp as u16 {
            VK_ESCAPE => {
                close();
                return 0;
            }
            VK_TAB => {
                focus_step(h, GetKeyState(VK_SHIFT as i32) < 0);
                return 0;
            }
            VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR if id == ID_SEARCH => {
                if let Some(l) = with(|s| s.list) {
                    SendMessageW(l, msg, wp, lp);
                    show_selected();
                }
                return 0;
            }
            VK_RETURN if id == ID_SEARCH => {
                if let Some(l) = with(|s| s.list) {
                    SetFocus(l);
                }
                return 0;
            }
            VK_RETURN if id == ID_CLOSE => {
                close();
                return 0;
            }
            _ => {}
        },
        WM_CHAR if wp == 0x09 || wp == 0x1B || (wp == 0x0D && id != ID_TEXT) => return 0,
        WM_MOUSEMOVE if id == ID_CLOSE => {
            if with(|s| !std::mem::replace(&mut s.close_hot, true)).unwrap_or(false) {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
                InvalidateRect(h, null(), 0);
            }
        }
        0x02A3 /* WM_MOUSELEAVE */ if id == ID_CLOSE => {
            with(|s| s.close_hot = false);
            InvalidateRect(h, null(), 0);
        }
        _ => {}
    }
    DefSubclassProc(h, msg, wp, lp)
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(h);
            0
        }
        WM_DRAWITEM => {
            draw_item(&*(lp as *const DRAWITEMSTRUCT));
            1
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX => {
            SetTextColor(wp as HDC, FIELD_TEXT);
            SetBkColor(wp as HDC, FIELD);
            with(|s| s.brush).unwrap_or(null_mut()) as LRESULT
        }
        WM_COMMAND => {
            let (id, code) = (wp & 0xFFFF, (wp >> 16) & 0xFFFF);
            match (id, code as u32) {
                (ID_SEARCH, EN_CHANGE) => {
                    let s = with(|s| s.search).unwrap_or(null_mut());
                    let mut buf = [0u16; 256];
                    let n = GetWindowTextW(s, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
                    refill(&String::from_utf16_lossy(&buf[..n]));
                }
                (ID_LIST, LBN_SELCHANGE) => show_selected(),
                (ID_CLOSE, BN_CLICKED) => close(),
                _ => {}
            }
            0
        }
        WM_KEYDOWN if wp as u16 == VK_ESCAPE => {
            close();
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            ScreenToClient(h, &mut pt);
            if pt.y < px(HEAD) {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
        WM_ACTIVATE => {
            if (wp & 0xFFFF) as u32 == WA_INACTIVE {
                // Clicked outside both: close the About box too.
                let other = lp as HWND;
                let about = with(|s| s.about).unwrap_or(null_mut());
                if other != about && std::env::var_os("LIME_ABOUT_PIN").is_none() {
                    PostMessageW(h, WM_CLOSE, 0, 0);
                    PostMessageW(about, WM_CLOSE, 0, 0);
                }
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(h);
            0
        }
        WM_DESTROY => {
            ST.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut() {
                    if let Some(st) = s.take() {
                        DeleteObject(st.brush as HGDIOBJ);
                    }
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
    fn search_by_name_and_texts() {
        let e = entries();
        assert!(e.len() > 50);
        assert_eq!(filter(&e, "").len(), e.len());
        let sym = filter(&e, "SYMPHONIA");
        assert!(!sym.is_empty() && sym.iter().all(|&i| e[i].label.to_lowercase().contains("symphonia")));
        assert!(filter(&e, "no-such-crate-xyz").is_empty());
        assert_eq!(filter(&e, "lime").first().copied(), Some(0));
        // A crate's page carries its license id and its full text.
        let i = filter(&e, "rusqlite")[0];
        let t = text_of(&e[i]);
        assert!(t.starts_with("rusqlite ") && t.contains("License: MIT"), "{t}");
        assert!(t.contains("Permission is hereby granted"), "full MIT text for rusqlite");
        assert!(text_of(&e[1]).contains("rusqlite"));
    }
}
