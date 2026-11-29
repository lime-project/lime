//! Dark UI (every skin is dark):
//!
//! * process dark mode through the (undocumented, Windows 10 1903+)
//!   uxtheme ordinals `SetPreferredAppMode` / `AllowDarkModeForWindow` /
//!   `FlushMenuThemes`, which darkens popup-menu frames, scrollbars and some
//!   common controls;
//! * owner-drawn popup menu items (Tahoma, glossy skin highlight, own
//!   check marks and submenu arrows) — every popup tracked by the main
//!   window is converted in `WM_INITMENUPOPUP`;
//! * dark dialogs: a subclass answering `WM_CTLCOLOR*` and erasing with the
//!   skin's dialog colour, dark-mode themes on child controls as they are
//!   created, a dark native title bar and skinned push buttons (glossy
//!   glass or flat, see `Skin::glass_button`).
//!
//! Everything here paints from `skin::cur()` on every paint, so a skin
//! switch shows as soon as `skin::broadcast` repaints the windows.

use crate::gfx::G;
use crate::skin::{self, Font};
use crate::win::{brush, px, w};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ------------------------------------------------------------- uxtheme ---

unsafe fn uxtheme_ord(ord: usize) -> Option<unsafe extern "system" fn() -> isize> {
    let name = w("uxtheme.dll");
    // System32 only (never a uxtheme.dll planted next to Lime.exe).
    let h = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    if h.is_null() {
        return None;
    }
    GetProcAddress(h, ord as *const u8)
}

/// Process-wide dark mode for menus/scrollbars/common controls.
pub fn set_app_dark(on: bool) {
    unsafe {
        if let Some(f) = uxtheme_ord(135) {
            // SetPreferredAppMode: 0 default, 2 force dark.
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if on { 2 } else { 0 });
        }
        if let Some(f) = uxtheme_ord(136) {
            // FlushMenuThemes.
            let f: unsafe extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

/// AllowDarkModeForWindow (needed before dark themes apply to a window).
pub fn allow_dark(hwnd: HWND, on: bool) {
    unsafe {
        if let Some(f) = uxtheme_ord(133) {
            let f: unsafe extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
            f(hwnd, on as i32);
        }
    }
}

/// Dark native title bar for a top-level window (dialogs).
pub fn dark_title(hwnd: HWND, on: bool) {
    use windows_sys::Win32::Graphics::Dwm::*;
    let v: i32 = on as i32;
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &v as *const i32 as *const _, 4) };
}

// ---------------------------------------------------------------- menus ---

/// Marker in `dwItemData` of items we made owner-drawn.
const MAGIC: usize = 0x4D44_0000;

#[derive(Clone, PartialEq)]
struct Item {
    text: String,
    sep: bool,
    sub: bool,
}

thread_local! {
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
}

fn item_id(it: Item) -> usize {
    ITEMS.with(|v| {
        let mut v = v.borrow_mut();
        if let Some(i) = v.iter().position(|x| *x == it) {
            return i;
        }
        v.push(it);
        v.len() - 1
    })
}

fn item(data: usize) -> Option<Item> {
    if data & !0xFFFF != MAGIC {
        return None;
    }
    ITEMS.with(|v| v.borrow().get(data & 0xFFFF).cloned())
}

/// Convert a popup's items to owner-drawn and set the popup background.
/// Call from `WM_INITMENUPOPUP` (after filling it).
pub fn prepare_popup(m: HMENU) {
    let sk = skin::cur();
    unsafe {
        let n = GetMenuItemCount(m);
        for i in 0..n.max(0) as u32 {
            let mut buf = [0u16; 256];
            let mut mii: MENUITEMINFOW = zeroed();
            mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
            mii.fMask = MIIM_FTYPE | MIIM_DATA | MIIM_SUBMENU | MIIM_STRING;
            mii.dwTypeData = buf.as_mut_ptr();
            mii.cch = buf.len() as u32 - 1;
            if GetMenuItemInfoW(m, i, 1, &mut mii) == 0 {
                continue;
            }
            let owner = mii.fType & MFT_OWNERDRAW != 0;
            if !owner {
                let sep = mii.fType & MFT_SEPARATOR != 0;
                let text = if sep { String::new() } else { String::from_utf16_lossy(&buf[..(mii.cch as usize).min(255)]) };
                let id = item_id(Item { text, sep, sub: !mii.hSubMenu.is_null() });
                let mut set: MENUITEMINFOW = zeroed();
                set.cbSize = size_of::<MENUITEMINFOW>() as u32;
                set.fMask = MIIM_FTYPE | MIIM_DATA;
                set.fType = mii.fType | MFT_OWNERDRAW;
                set.dwItemData = MAGIC | id;
                SetMenuItemInfoW(m, i, 1, &set);
            }
        }
        let mut mi: MENUINFO = zeroed();
        mi.cbSize = size_of::<MENUINFO>() as u32;
        mi.fMask = MIM_BACKGROUND;
        mi.hbrBack = brush(sk.popup_bg);
        SetMenuInfo(m, &mi);
    }
}

/// `WM_MEASUREITEM` for our owner-drawn menu items; true = handled.
pub unsafe fn measure_item(mis: &mut MEASUREITEMSTRUCT) -> bool {
    if mis.CtlType != ODT_MENU {
        return false;
    }
    let Some(it) = item(mis.itemData) else { return false };
    if it.sep {
        mis.itemHeight = px(7.0) as u32;
        mis.itemWidth = px(20.0) as u32;
        return true;
    }
    let (label, accel) = split_accel(&it.text);
    let dc = GetDC(null_mut());
    let old = SelectObject(dc, skin::font(Font::Normal) as HGDIOBJ);
    let ext = |s: &str| {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let t: Vec<u16> = s.encode_utf16().collect();
        if !t.is_empty() {
            DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CALCRECT | DT_SINGLELINE);
        }
        r.right
    };
    let lw = ext(label);
    let aw = if accel.is_empty() { 0 } else { ext(accel) + px(24.0) };
    SelectObject(dc, old);
    ReleaseDC(null_mut(), dc);
    // Room for the check column, the text, accelerator and arrow column.
    mis.itemWidth = (px(28.0) + lw + aw + px(24.0)) as u32;
    mis.itemHeight = px(22.0) as u32;
    true
}

fn split_accel(s: &str) -> (&str, &str) {
    match s.split_once('\t') {
        Some((a, b)) => (a, b),
        None => (s, ""),
    }
}

/// `WM_DRAWITEM` for our owner-drawn menu items; true = handled.
pub unsafe fn draw_item(dis: &DRAWITEMSTRUCT) -> bool {
    if dis.CtlType != ODT_MENU {
        return false;
    }
    let Some(it) = item(dis.itemData) else { return false };
    let sk = skin::cur();
    let dc = dis.hDC;
    let r = dis.rcItem;
    crate::win::fill(dc, &r, sk.popup_bg);
    let k = px(1.0) as f32;
    if it.sep {
        let y = (r.top + r.bottom) / 2;
        crate::win::fill(dc, &RECT { left: r.left + px(6.0), top: y, right: r.right - px(6.0), bottom: y + 1 }, sk.popup_sep);
        if !sk.flat {
            crate::win::fill(dc, &RECT { left: r.left + px(6.0), top: y + 1, right: r.right - px(6.0), bottom: y + 2 }, rgb_shift(sk.popup_bg, -10));
        }
        return true;
    }
    let disabled = dis.itemState & (ODS_GRAYED | ODS_DISABLED) != 0;
    let selected = dis.itemState & ODS_SELECTED != 0;
    let checked = dis.itemState & ODS_CHECKED != 0;
    if selected && !disabled {
        let g = G::new(dc);
        sk.menu_hot(&g, (r.left + px(3.0)) as f32, r.top as f32 + 1.0, (r.right - r.left - px(6.0)) as f32, (r.bottom - r.top) as f32 - 2.0, false);
    }
    let ink = if disabled {
        sk.popup_dim
    } else if selected {
        sk.menu_hot_text
    } else {
        sk.popup_text
    };
    if checked {
        // Radio items get a dot, others a tick.
        let mut mii: MENUITEMINFOW = zeroed();
        mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
        mii.fMask = MIIM_FTYPE;
        let radio = GetMenuItemInfoW(dis.hwndItem as HMENU, dis.itemID, 0, &mut mii) != 0 && mii.fType & MFT_RADIOCHECK != 0;
        let g = G::new(dc);
        let (cx, cy) = ((r.left + px(14.0)) as f32, ((r.top + r.bottom) / 2) as f32);
        let c = if selected { crate::gfx::argb(sk.menu_hot_text) } else { crate::gfx::argb(sk.accent) };
        if radio {
            g.ellipse_a(cx - 6.0 * k, cy - 6.0 * k, 12.0 * k, 12.0 * k, crate::gfx::Fill::Radial(crate::gfx::ca(sk.accent, 90), crate::gfx::ca(sk.accent, 0)), None);
            g.ellipse_a(cx - 3.0 * k, cy - 3.0 * k, 6.0 * k, 6.0 * k, crate::gfx::Fill::A(c), None);
        } else {
            g.line_a(cx - 4.0 * k, cy, cx - 1.2 * k, cy + 3.0 * k, 1.8 * k, c);
            g.line_a(cx - 1.2 * k, cy + 3.0 * k, cx + 4.5 * k, cy - 3.5 * k, 1.8 * k, c);
        }
    }
    let (label, accel) = split_accel(&it.text);
    let hide = if dis.itemState & ODS_NOACCEL != 0 { DT_HIDEPREFIX } else { 0 };
    SelectObject(dc, skin::font(Font::Normal) as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    let draw = |s: &str, rr: &mut RECT, flags: u32, c: COLORREF| {
        let t: Vec<u16> = s.encode_utf16().collect();
        if t.is_empty() {
            return;
        }
        SetTextColor(dc, c);
        DrawTextW(dc, t.as_ptr(), t.len() as i32, rr, flags | DT_SINGLELINE | DT_VCENTER | hide);
    };
    if selected && !disabled && !sk.flat {
        let mut sr = RECT { left: r.left + px(28.0), top: r.top + 1, right: r.right - px(20.0), bottom: r.bottom + 1 };
        draw(label, &mut sr, DT_LEFT, sk.sel_shadow);
    }
    let mut tr = RECT { left: r.left + px(28.0), top: r.top, right: r.right - px(20.0), bottom: r.bottom };
    draw(label, &mut tr, DT_LEFT, ink);
    if !accel.is_empty() {
        let mut ar = RECT { left: r.left, top: r.top, right: r.right - px(18.0), bottom: r.bottom };
        draw(accel, &mut ar, DT_RIGHT | DT_NOPREFIX, if selected && !disabled { ink } else { sk.popup_dim });
    }
    if it.sub {
        let g = G::new(dc);
        let (cx, cy) = ((r.right - px(11.0)) as f32, ((r.top + r.bottom) / 2) as f32);
        g.poly(&[(cx - 2.0 * k, cy - 4.0 * k), (cx + 2.5 * k, cy), (cx - 2.0 * k, cy + 4.0 * k)], ink);
        drop(g);
        // Keep the system from drawing its own (dark-on-dark) arrow.
        ExcludeClipRect(dc, r.left, r.top, r.right, r.bottom);
    }
    true
}

fn rgb_shift(c: COLORREF, d: i32) -> COLORREF {
    let ch = |v: u32| (v as i32 + d).clamp(0, 255) as u8;
    crate::win::rgb(ch(c & 0xFF), ch((c >> 8) & 0xFF), ch((c >> 16) & 0xFF))
}

// -------------------------------------------------------------- dialogs ---

/// Inset "well" colours for dialog-painted boxes (artwork previews):
/// (fill brush, frame brush, dim text colour).
pub fn well_colors() -> (HBRUSH, HBRUSH, COLORREF) {
    let sk = skin::cur();
    (brush(sk.field_bg), brush(crate::skin::mix(sk.popup_sep, sk.popup_text, 0.04)), sk.popup_dim)
}

/// Make a dialog window dark; call right after creating it, before its
/// controls are created.
pub fn dialog(h: HWND) {
    allow_dark(h, true);
    dark_title(h, true);
    unsafe {
        // Group boxes are transparent siblings: with WS_CLIPCHILDREN the
        // controls drawn over them are left unpainted.
        let st = GetWindowLongW(h, GWL_STYLE) as u32;
        SetWindowLongW(h, GWL_STYLE, (st & !WS_CLIPCHILDREN) as i32);
        SetWindowSubclass(h, Some(dialog_subclass), 0x4D44, 0);
    }
}

// ------------------------------------------------------------ listboxes --
//
// A plain LISTBOX paints its selection with system colours, which in a dark
// dialog that is not the active window comes out as a white bar with
// unreadable text. Plain listboxes created by `dialogs::ctl` in a dark
// dialog are made owner-drawn instead and painted here from the skin.

thread_local! {
    /// Set while `dialogs::ctl` creates such a listbox (its WM_MEASUREITEM
    /// arrives during creation, before it can be marked).
    static LB_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
const LB_PROP: &str = "LimeDarkListBox";

/// True for a window with the dark dialog subclass.
pub fn is_dialog(h: HWND) -> bool {
    let mut data = 0usize;
    unsafe { GetWindowSubclass(h, Some(dialog_subclass), 0x4D44, &mut data) != 0 }
}

/// Style for a LISTBOX about to be created in `parent`: owner-drawn (and
/// `true`) when the parent is a dark dialog and the list is a plain one.
pub fn listbox_style(parent: HWND, style: u32) -> (u32, bool) {
    let own = (LBS_OWNERDRAWFIXED | LBS_OWNERDRAWVARIABLE | LBS_NOSEL) as u32;
    if style & own != 0 || !is_dialog(parent) {
        return (style, false);
    }
    LB_PENDING.with(|p| p.set(true));
    (style | (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32, true)
}

/// After creating a listbox styled by [`listbox_style`].
pub fn listbox_created(h: HWND) {
    LB_PENDING.with(|p| p.set(false));
    if !h.is_null() {
        let n = w(LB_PROP);
        unsafe { SetPropW(h, n.as_ptr(), 1 as HANDLE) };
    }
}

unsafe fn is_dark_listbox(h: HWND) -> bool {
    let n = w(LB_PROP);
    !GetPropW(h, n.as_ptr()).is_null()
}

unsafe fn listbox_item_height() -> u32 {
    let font = crate::win::ui(|u| u.font);
    let dc = GetDC(null_mut());
    let old = SelectObject(dc, font as HGDIOBJ);
    let mut tm: TEXTMETRICW = zeroed();
    GetTextMetricsW(dc, &mut tm);
    SelectObject(dc, old);
    ReleaseDC(null_mut(), dc);
    (tm.tmHeight + px(3.0)).max(px(14.0)) as u32
}

unsafe fn draw_listbox_item(dis: &DRAWITEMSTRUCT) {
    let sk = skin::cur();
    let (dc, r) = (dis.hDC, dis.rcItem);
    if dis.itemID == u32::MAX {
        crate::win::fill(dc, &r, sk.field_bg);
        return;
    }
    let sel = dis.itemState & ODS_SELECTED != 0;
    let focused = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == dis.hwndItem;
    let (bg, ink) = match (sel, focused) {
        (true, true) => (skin::mix(sk.field_bg, sk.accent, 0.35), sk.sel_text),
        (true, false) => (skin::mix(sk.field_bg, sk.accent, 0.2), sk.field_text),
        _ => (sk.field_bg, sk.field_text),
    };
    crate::win::fill(dc, &r, bg);
    let len = SendMessageW(dis.hwndItem, LB_GETTEXTLEN, dis.itemID as WPARAM, 0);
    if len > 0 {
        let mut buf = vec![0u16; len as usize + 1];
        let n = SendMessageW(dis.hwndItem, LB_GETTEXT, dis.itemID as WPARAM, buf.as_mut_ptr() as LPARAM).max(0) as usize;
        let font = SendMessageW(dis.hwndItem, WM_GETFONT, 0, 0) as HFONT;
        let old = SelectObject(dc, if font.is_null() { skin::font(Font::Normal) } else { font } as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, ink);
        let mut tr = RECT { left: r.left + px(3.0), right: r.right - px(2.0), ..r };
        DrawTextW(dc, buf.as_ptr(), n as i32, &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_EXPANDTABS | DT_END_ELLIPSIS);
        SelectObject(dc, old);
    }
    if dis.itemState & ODS_FOCUS != 0 && dis.itemState & ODS_NOFOCUSRECT == 0 {
        SetTextColor(dc, sk.field_text);
        SetBkColor(dc, sk.field_bg);
        DrawFocusRect(dc, &r);
    }
}

/// Re-theme every child of a dark dialog (controls created before the
/// subclass was in place, or nested ones).
pub fn theme_children(h: HWND) {
    unsafe extern "system" fn each(c: HWND, _: LPARAM) -> windows_sys::core::BOOL {
        theme_control(c);
        1
    }
    unsafe { EnumChildWindows(h, Some(each), 0) };
}

/// Dark theme for one common control by class.
pub fn theme_control(c: HWND) {
    let sk = skin::cur();
    unsafe {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(c, cls.as_mut_ptr(), cls.len() as i32);
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]).to_ascii_lowercase();
        allow_dark(c, true);
        let set = |name: &str| {
            let t = w(name);
            SetWindowTheme(c, t.as_ptr(), null());
        };
        match class.as_str() {
            "button" => {
                let style = GetWindowLongW(c, GWL_STYLE) as u32 & 0x0F;
                match style {
                    // Check boxes and radios: classic drawing honours the
                    // WM_CTLCOLORSTATIC text colour.
                    2 | 3 | 4 | 5 | 6 | 9 => {
                        let e = [0u16; 1];
                        SetWindowTheme(c, e.as_ptr(), e.as_ptr());
                    }
                    // Group boxes: painted here (frame + caption).
                    7 => {
                        SetWindowSubclass(c, Some(groupbox_subclass), 0x4D45, 0);
                    }
                    _ => set("DarkMode_Explorer"),
                }
            }
            "edit" | "combobox" => set("DarkMode_CFD"),
            "listbox" | "systreeview32" => set("DarkMode_Explorer"),
            "syslistview32" => {
                set("DarkMode_Explorer");
                SendMessageW(c, LVM_SETBKCOLOR, 0, sk.field_bg as LPARAM);
                SendMessageW(c, LVM_SETTEXTBKCOLOR, 0, sk.field_bg as LPARAM);
                SendMessageW(c, LVM_SETTEXTCOLOR, 0, sk.field_text as LPARAM);
                let hdr = SendMessageW(c, LVM_GETHEADER, 0, 0) as HWND;
                if !hdr.is_null() {
                    allow_dark(hdr, true);
                    let t = w("DarkMode_ItemsView");
                    SetWindowTheme(hdr, t.as_ptr(), null());
                }
            }
            "scrollbar" => set("DarkMode_Explorer"),
            _ => {}
        }
    }
}

/// Dark group box: a soft rounded frame with the caption on the dialog
/// colour; the interior is left to the dialog (no erase).
unsafe extern "system" fn groupbox_subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let sk = skin::cur();
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(h, &mut ps);
            let mut r: RECT = zeroed();
            GetClientRect(h, &mut r);
            let font = skin::font(Font::Bold);
            let mut buf = [0u16; 128];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            let old = SelectObject(dc, font as HGDIOBJ);
            let mut sz: SIZE = zeroed();
            GetTextExtentPoint32W(dc, buf.as_ptr(), n as i32, &mut sz);
            let top = sz.cy / 2;
            let g = G::new(dc);
            if !sk.flat {
                g.rrect_line(0.0, top as f32 + 1.0, r.right as f32, (r.bottom - top - 1) as f32, 4.0, crate::gfx::wa(14), 1.0);
            }
            g.rrect_line(0.0, top as f32, r.right as f32, (r.bottom - top - 1) as f32, 4.0, crate::gfx::argb(sk.popup_sep), 1.0);
            drop(g);
            if n > 0 {
                let tr = RECT { left: px(8.0), top: 0, right: px(8.0) + sz.cx + px(8.0), bottom: sz.cy };
                crate::win::fill(dc, &tr, sk.dialog_bg);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, sk.section_text);
                let mut t = RECT { left: tr.left + px(4.0), ..tr };
                DrawTextW(dc, buf.as_ptr(), n as i32, &mut t, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
            }
            SelectObject(dc, old);
            EndPaint(h, &ps);
            0
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(h, Some(groupbox_subclass), 0x4D45);
            DefSubclassProc(h, msg, wp, lp)
        }
        _ => DefSubclassProc(h, msg, wp, lp),
    }
}

/// A themed push button (custom draw goes to its parent).
unsafe fn is_push_button(c: HWND) -> bool {
    let mut cls = [0u16; 16];
    let n = GetClassNameW(c, cls.as_mut_ptr(), cls.len() as i32).max(0) as usize;
    if !String::from_utf16_lossy(&cls[..n]).eq_ignore_ascii_case("button") {
        return false;
    }
    let style = GetWindowLongW(c, GWL_STYLE) as u32;
    matches!(style & 0x0F, 0 | 1) && style & (BS_BITMAP | BS_ICON) as u32 == 0
}

/// Skinned push button (see `Skin::glass_button`) with its caption.
unsafe fn draw_push_button(cd: &NMCUSTOMDRAW) {
    let sk = skin::cur();
    let (dc, r, st) = (cd.hdc, cd.rc, cd.uItemState);
    let c = cd.hdr.hwndFrom;
    crate::win::fill(dc, &r, sk.dialog_bg);
    let disabled = st & CDIS_DISABLED != 0;
    let down = st & CDIS_SELECTED != 0;
    let hot = st & CDIS_HOT != 0;
    let style = GetWindowLongW(c, GWL_STYLE) as u32;
    let rim = !disabled && (st & CDIS_FOCUS != 0 || style & 0x0F == 1 || st & CDIS_DEFAULT != 0);
    {
        let g = G::new(dc);
        let (x, y, w_, h_) = (r.left as f32 + 1.0, r.top as f32 + 1.0, (r.right - r.left) as f32 - 2.0, (r.bottom - r.top) as f32 - 3.0);
        sk.glass_button(&g, x, y, w_, h_, hot, down, rim, disabled);
    }
    let mut buf = [0u16; 128];
    let n = GetWindowTextW(c, buf.as_mut_ptr(), buf.len() as i32).max(0);
    let font = SendMessageW(c, WM_GETFONT, 0, 0) as HFONT;
    let old = SelectObject(dc, if font.is_null() { skin::font(Font::Normal) } else { font } as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    let hide = if SendMessageW(c, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL != 0 { DT_HIDEPREFIX } else { 0 };
    let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | hide;
    let d = if down { 1 } else { 0 };
    let mut sr = RECT { left: r.left, top: r.top + d - 1, right: r.right, bottom: r.bottom + d - 1 };
    if !sk.flat {
        SetTextColor(dc, rgb_shift(sk.dialog_bg, -20));
        DrawTextW(dc, buf.as_ptr(), n, &mut sr, flags);
    }
    let mut tr = RECT { left: r.left, top: r.top + d, right: r.right, bottom: r.bottom + d };
    SetTextColor(dc, if disabled { sk.popup_dim } else if hot { crate::win::rgb(0xFF, 0xFF, 0xFF) } else { sk.dialog_text });
    DrawTextW(dc, buf.as_ptr(), n, &mut tr, flags);
    SelectObject(dc, old);
}

unsafe extern "system" fn dialog_subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let sk = skin::cur();
    match msg {
        WM_ERASEBKGND => {
            let mut r: RECT = zeroed();
            GetClientRect(h, &mut r);
            crate::win::fill(wp as HDC, &r, sk.dialog_bg);
            1
        }
        WM_CTLCOLORDLG => brush(sk.dialog_bg) as LRESULT,
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let dc = wp as HDC;
            SetTextColor(dc, sk.dialog_text);
            SetBkColor(dc, sk.dialog_bg);
            brush(sk.dialog_bg) as LRESULT
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = wp as HDC;
            SetTextColor(dc, sk.field_text);
            SetBkColor(dc, sk.field_bg);
            brush(sk.field_bg) as LRESULT
        }
        WM_MEASUREITEM => {
            let mis = &mut *(lp as *mut MEASUREITEMSTRUCT);
            if mis.CtlType == ODT_LISTBOX && LB_PENDING.with(|p| p.get()) {
                mis.itemHeight = listbox_item_height();
                return 1;
            }
            DefSubclassProc(h, msg, wp, lp)
        }
        WM_DRAWITEM => {
            let dis = &*(lp as *const DRAWITEMSTRUCT);
            if dis.CtlType == ODT_LISTBOX && is_dark_listbox(dis.hwndItem) {
                draw_listbox_item(dis);
                return 1;
            }
            DefSubclassProc(h, msg, wp, lp)
        }
        WM_PARENTNOTIFY => {
            if (wp & 0xFFFF) as u32 == WM_CREATE {
                theme_control(lp as HWND);
            }
            DefSubclassProc(h, msg, wp, lp)
        }
        WM_NOTIFY => {
            let cd = &*(lp as *const NMCUSTOMDRAW);
            if cd.hdr.code == NM_CUSTOMDRAW && is_push_button(cd.hdr.hwndFrom) {
                if cd.dwDrawStage == CDDS_PREPAINT {
                    draw_push_button(cd);
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
                return CDRF_DODEFAULT as LRESULT;
            }
            DefSubclassProc(h, msg, wp, lp)
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(h, Some(dialog_subclass), 0x4D44);
            DefSubclassProc(h, msg, wp, lp)
        }
        _ => DefSubclassProc(h, msg, wp, lp),
    }
}
