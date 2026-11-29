//! Plain Win32 dialogs built from code (no resource templates): a tiny
//! toolkit for creating controls in 96-dpi units, plus a modal loop.
//!
//! Each dialog module owns a window class with its own window procedure and
//! keeps its state in a thread-local; [`run_modal`] disables the main
//! window and pumps messages (with `IsDialogMessage` for Tab/Enter/Esc)
//! until the dialog window is destroyed.

pub mod eq;
pub mod info;
pub mod prefs;
pub mod prompt;
pub mod review;
pub mod rip;
pub mod smart;
pub mod smart_model;
pub mod sync;

use crate::win::{px, ui, w};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub type Proc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

thread_local! {
    static REGISTERED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn register(class: &str, proc_: Proc) {
    if REGISTERED.with(|r| r.borrow().iter().any(|c| c == class)) {
        return;
    }
    let n: &'static [u16] = Box::leak(w(class).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(proc_),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: unsafe { GetModuleHandleW(null()) },
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_BTNFACE + 1) as usize as HBRUSH,
        lpszMenuName: null(),
        lpszClassName: n.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
    REGISTERED.with(|r| r.borrow_mut().push(class.into()));
}

/// Create a (hidden) dialog window with a client area of `cw`×`ch` (96-dpi
/// units), centred over the main window.
pub fn create(class: &str, title: &str, cw: i32, ch: i32, proc_: Proc) -> HWND {
    register(class, proc_);
    let main = ui(|u| u.main);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: px(cw as f32), bottom: px(ch as f32) };
        AdjustWindowRectEx(&mut r, style, 0, ex);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let mut mr: RECT = zeroed();
        GetWindowRect(main, &mut mr);
        let x = mr.left + ((mr.right - mr.left) - ww) / 2;
        let y = mr.top + ((mr.bottom - mr.top) - wh) / 3;
        let c = w(class);
        let t = w(title);
        let h = CreateWindowExW(ex, c.as_ptr(), t.as_ptr(), style, x.max(0), y.max(0), ww, wh, main, null_mut(), GetModuleHandleW(null()), null());
        // Dark skins: dark background, control colours and themes.
        crate::dark::dialog(h);
        h
    }
}

/// Create a child control at (x, y, w, h) in 96-dpi units.
pub fn ctl(parent: HWND, class: &str, text: &str, style: u32, x: i32, y: i32, cw: i32, ch: i32, id: usize) -> HWND {
    let c = w(class);
    let t = w(text);
    let font = ui(|u| u.font);
    // Plain listboxes in dark dialogs are painted from the skin.
    let (style, dark_lb) = if class.eq_ignore_ascii_case("LISTBOX") { crate::dark::listbox_style(parent, style) } else { (style, false) };
    unsafe {
        let h = CreateWindowExW(
            if class == "EDIT" { WS_EX_CLIENTEDGE } else { 0 },
            c.as_ptr(),
            t.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            px(x as f32),
            px(y as f32),
            px(cw as f32),
            px(ch as f32),
            parent,
            id as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        if dark_lb {
            crate::dark::listbox_created(h);
        }
        SendMessageW(h, WM_SETFONT, font as WPARAM, 1);
        h
    }
}

pub fn label(p: HWND, text: &str, x: i32, y: i32, cw: i32, ch: i32) -> HWND {
    ctl(p, "STATIC", text, 0x80u32, x, y, cw, ch, 0)
}

pub fn label_right(p: HWND, text: &str, x: i32, y: i32, cw: i32, ch: i32) -> HWND {
    ctl(p, "STATIC", text, 0x82u32, x, y, cw, ch, 0)
}

pub fn edit(p: HWND, text: &str, x: i32, y: i32, cw: i32, id: usize) -> HWND {
    ctl(p, "EDIT", text, WS_TABSTOP | ES_AUTOHSCROLL as u32, x, y, cw, 22, id)
}

pub fn button(p: HWND, text: &str, x: i32, y: i32, cw: i32, id: usize) -> HWND {
    ctl(p, "BUTTON", text, WS_TABSTOP | BS_PUSHBUTTON as u32, x, y, cw, 26, id)
}

pub fn default_button(p: HWND, text: &str, x: i32, y: i32, cw: i32, id: usize) -> HWND {
    ctl(p, "BUTTON", text, WS_TABSTOP | BS_DEFPUSHBUTTON as u32, x, y, cw, 26, id)
}

pub fn check(p: HWND, text: &str, x: i32, y: i32, cw: i32, id: usize) -> HWND {
    ctl(p, "BUTTON", text, WS_TABSTOP | BS_AUTOCHECKBOX as u32, x, y, cw, 20, id)
}

pub fn combo(p: HWND, items: &[&str], x: i32, y: i32, cw: i32, id: usize) -> HWND {
    let h = ctl(p, "COMBOBOX", "", WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32, x, y, cw, 300, id);
    for it in items {
        combo_add(h, it);
    }
    h
}

pub fn group(p: HWND, text: &str, x: i32, y: i32, cw: i32, ch: i32) -> HWND {
    ctl(p, "BUTTON", text, BS_GROUPBOX as u32, x, y, cw, ch, 0)
}

pub fn combo_add(h: HWND, s: &str) {
    let t = w(s);
    unsafe { SendMessageW(h, CB_ADDSTRING, 0, t.as_ptr() as LPARAM) };
}

#[allow(dead_code)] // LISTBOX toolkit helper (no current user)
pub fn list_add(h: HWND, s: &str) {
    let t = w(s);
    unsafe { SendMessageW(h, LB_ADDSTRING, 0, t.as_ptr() as LPARAM) };
}

#[allow(dead_code)] // LISTBOX toolkit helper (no current user)
pub fn list_clear(h: HWND) {
    unsafe { SendMessageW(h, LB_RESETCONTENT, 0, 0) };
}

/// Selected rows of a multi-select LISTBOX.
#[allow(dead_code)] // LISTBOX toolkit helper (no current user)
pub fn list_selection(h: HWND) -> Vec<usize> {
    unsafe {
        let n = SendMessageW(h, LB_GETSELCOUNT, 0, 0);
        if n <= 0 {
            return Vec::new();
        }
        let mut v = vec![0i32; n as usize];
        let got = SendMessageW(h, LB_GETSELITEMS, n as usize, v.as_mut_ptr() as LPARAM);
        v.truncate(got.max(0) as usize);
        v.into_iter().map(|i| i as usize).collect()
    }
}

#[allow(dead_code)] // LISTBOX toolkit helper (no current user)
pub fn list_select_all(h: HWND, on: bool) {
    unsafe { SendMessageW(h, LB_SETSEL, on as usize, -1isize as LPARAM) };
}

pub fn combo_sel(h: HWND) -> Option<usize> {
    let r = unsafe { SendMessageW(h, CB_GETCURSEL, 0, 0) };
    (r >= 0).then_some(r as usize)
}

pub fn combo_set(h: HWND, i: usize) {
    unsafe { SendMessageW(h, CB_SETCURSEL, i, 0) };
}

pub fn text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

pub fn set_text(h: HWND, s: &str) {
    let t = w(s);
    unsafe { SetWindowTextW(h, t.as_ptr()) };
}

pub fn checked(h: HWND) -> bool {
    unsafe { SendMessageW(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize }
}

pub fn set_checked(h: HWND, on: bool) {
    unsafe { SendMessageW(h, BM_SETCHECK, if on { BST_CHECKED } else { BST_UNCHECKED } as usize, 0) };
}

pub fn enable(h: HWND, on: bool) {
    unsafe { EnableWindow(h, on as i32) };
}

pub fn cue(h: HWND, s: &str) {
    let t = w(s);
    unsafe { SendMessageW(h, 0x1501 /* EM_SETCUEBANNER */, 1, t.as_ptr() as LPARAM) };
}

pub fn trackbar(p: HWND, vertical: bool, x: i32, y: i32, cw: i32, ch: i32, min: i32, max: i32, id: usize) -> HWND {
    let style = WS_TABSTOP | if vertical { TBS_VERT as u32 | TBS_BOTH as u32 } else { TBS_HORZ as u32 | TBS_BOTTOM as u32 } | TBS_NOTICKS as u32;
    let h = ctl(p, "msctls_trackbar32", "", style, x, y, cw, ch, id);
    unsafe {
        SendMessageW(h, TBM_SETRANGEMIN, 0, min as LPARAM);
        SendMessageW(h, TBM_SETRANGEMAX, 1, max as LPARAM);
    }
    h
}

pub fn tb_pos(h: HWND) -> i32 {
    unsafe { SendMessageW(h, WM_USER, 0, 0) as i32 }
}

pub fn tb_set(h: HWND, v: i32) {
    unsafe { SendMessageW(h, TBM_SETPOS, 1, v as LPARAM) };
}

pub fn ctl_id(h: HWND) -> usize {
    unsafe { GetDlgCtrlID(h) as usize }
}

pub fn destroy(h: HWND) {
    unsafe {
        DestroyWindow(h);
    }
}

/// Close a modal dialog: re-enable the owner first (so activation returns
/// to it) and destroy the window.
pub fn close(h: HWND) {
    unsafe {
        EnableWindow(ui(|u| u.main), 1);
        DestroyWindow(h);
    }
}

/// Show `hwnd` modally until it is destroyed.
pub fn run_modal(hwnd: HWND, focus: Option<HWND>) {
    let main = ui(|u| u.main);
    crate::dark::theme_children(hwnd);
    unsafe {
        EnableWindow(main, 0);
        ShowWindow(hwnd, SW_SHOW);
        if let Some(f) = focus {
            SetFocus(f);
        }
        let mut msg: MSG = zeroed();
        while IsWindow(hwnd) != 0 {
            let r = GetMessageW(&mut msg, null_mut(), 0, 0);
            if r <= 0 {
                PostQuitMessage(msg.wParam as i32);
                break;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(main, 1);
        SetForegroundWindow(main);
    }
}


/// Low/high word of a WPARAM.
pub fn loword(v: usize) -> usize {
    v & 0xFFFF
}
pub fn hiword(v: usize) -> usize {
    (v >> 16) & 0xFFFF
}

/// Ask for an image file (Song Info → Add Artwork).
pub fn open_image_file(owner: HWND) -> Option<std::path::PathBuf> {
    open_file(owner, "Images (*.jpg;*.jpeg;*.png;*.gif;*.bmp;*.webp)\0*.jpg;*.jpeg;*.png;*.gif;*.bmp;*.webp\0All files\0*.*\0\0")
}

/// Common file dialog; `filter` uses the NUL-separated Win32 format.
fn file_dialog(owner: HWND, filter: &str, initial: &str, save: bool) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 1024];
    for (i, c) in initial.encode_utf16().take(1000).enumerate() {
        buf[i] = c;
    }
    let filter: Vec<u16> = filter.encode_utf16().collect();
    unsafe {
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        let ok = if save {
            ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            GetSaveFileNameW(&mut ofn)
        } else {
            ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            GetOpenFileNameW(&mut ofn)
        };
        if ok == 0 {
            return None;
        }
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

pub fn open_file(owner: HWND, filter: &str) -> Option<std::path::PathBuf> {
    file_dialog(owner, filter, "", false)
}

pub fn save_file(owner: HWND, filter: &str, initial: &str) -> Option<std::path::PathBuf> {
    file_dialog(owner, filter, initial, true)
}
