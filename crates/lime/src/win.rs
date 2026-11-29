//! Lime main window (native Win32).
//!
//! Layout (own design):
//!   command-bar menu row
//!   toolbar: transport | volume | now-playing display | search
//!   sidebar (library views) | song list
//!   status bar (view totals, scan progress)

use crate::app;
use crate::list::{self, ListKind};
use lime_audio::PlaybackOrder;
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{SHBrowseForFolderW, SHGetPathFromIDListW, BROWSEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ------------------------------------------------------------------ ids ---

const ID_EXIT: usize = 100;
const ID_ADD_FOLDER: usize = 101;
const ID_RESCAN: usize = 102;
const ID_NEW_PL: usize = 103;
const ID_NEW_PL_SEL: usize = 104;
const ID_NEW_SMART: usize = 105;
const ID_NEW_FOLDER: usize = 106;
const ID_IMPORT_LIBRARY_XML: usize = 107;
const ID_SYNC: usize = 108;
const ID_EXPORT_LIBRARY_XML: usize = 109;
const ID_SYNC_IPOD: usize = 110;
const ID_RESTORE_IPOD: usize = 359;
const ID_IMPORT_CD: usize = 111;
const ID_SELECT_ALL: usize = 120;
const ID_GET_INFO: usize = 121;
const ID_PREFS: usize = 122;
const ID_VIEW_SONGS: usize = 130;
const ID_VIEW_GRID: usize = 131;
const ID_VIEW_BROWSER: usize = 132;
const ID_VIEW_COLUMNS: usize = 133;
/// View ▸ Album Flow (toggles the strip above the song list).
pub const ID_VIEW_ALBUMFLOW: usize = 134;
/// View ▸ Show Artwork (sidebar now-playing artwork panel).
pub const ID_VIEW_ART: usize = 135;
/// miniplayer: View ▸ Mini Player (Ctrl+M) toggles main window / mini player.
pub const ID_VIEW_MINI: usize = 136;
const ID_PLAYPAUSE: usize = 200;
const ID_STOP: usize = 203;
const ID_PREV: usize = 204;
const ID_NEXT: usize = 205;
const ID_ORDER0: usize = 210; // ..=214
const ID_SAC: usize = 220;
const ID_UPNEXT: usize = 221;
const ID_UPNEXT_CLEAR: usize = 222;
const ID_EQ: usize = 223;
const ID_DEVICE_DEFAULT: usize = 230;
const ID_DEVICE0: usize = 231; // ..
const ID_DUPES: usize = 350;
const ID_DEAD: usize = 351;
const ID_LOUDNESS: usize = 352;
const ID_ORGANIZE: usize = 353;
const ID_UNDO_ORGANIZE: usize = 354;
const ID_MISSING: usize = 355;
const ID_UNDO_IMPORT: usize = 356;
const ID_REVIEW_IMPORT: usize = 357;
const ID_WATCH_FOLDERS: usize = 358;
const ID_ABOUT: usize = 300;
const ID_UPDATE_CHECK: usize = 310; // update:
const ID_UPDATE_AUTO: usize = 311; // update:
const ID_SEARCH: usize = 400;
const ID_SKIN0: usize = 500; // .. (skin::Kind::ALL order)
const HOTKEY0: i32 = 1; // ..=4 media keys
const TIMER_POLL: usize = 1;
const TIMER_SEARCH: usize = 2;
/// Debug `skin-after:MS:NAME`: a delayed live skin switch (screenshots).
const TIMER_SKIN_DEBUG: usize = 3;

// --------------------------------------------------------------- colors ---

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

// ---------------------------------------------------------------- state ---

pub struct Ui {
    pub main: HWND,
    pub menubar: HWND,
    pub transport: HWND,
    pub volume: HWND,
    pub display: HWND,
    pub search: HWND,
    pub sidebar: HWND,
    pub songs: HWND,
    pub browse: [HWND; 3],
    pub grid: HWND,
    /// Missing-tracks view (shown instead of the song list).
    pub missing: HWND,
    pub status: HWND,
    /// Now-playing artwork panel under the sidebar.
    pub art: HWND,
    pub menus: Vec<HMENU>,
    pub titles: Vec<&'static str>,
    pub order_menu: HMENU,
    pub controls_menu: HMENU,
    pub view_menu: HMENU,
    pub skin_menu: HMENU,
    pub device_menu: HMENU,
    pub font: HFONT,
    pub font_bold: HFONT,
    pub font_small: HFONT,
    pub scale: f32,
}

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
    static MENU_OPEN: Cell<bool> = const { Cell::new(false) };
    /// Menu-bar title under the mouse / whose menu is open.
    static MENU_HOT: Cell<Option<usize>> = const { Cell::new(None) };
    static MENU_SHOWN: Cell<Option<usize>> = const { Cell::new(None) };
    static VOLUME: Cell<f32> = const { Cell::new(1.0) };
    static TRANSPORT_HOT: Cell<Option<usize>> = const { Cell::new(None) };
    static TRANSPORT_DOWN: Cell<Option<usize>> = const { Cell::new(None) };
    static GLASS_THEME: Cell<isize> = const { Cell::new(0) };
    static BROWSER_ON: Cell<bool> = const { Cell::new(false) };
    static GRID_ON: Cell<bool> = const { Cell::new(false) };
    static DEVICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static OPEN_DIALOG: RefCell<Option<String>> = const { RefCell::new(None) };
    static SKIN_DEBUG: Cell<Option<crate::skin::Kind>> = const { Cell::new(None) };
    static ALBUMFLOW_ON: Cell<bool> = const { Cell::new(false) };
    static ALBUMFLOW_HWND: Cell<isize> = const { Cell::new(0) };
    static ALBUMFLOW_RECT: Cell<Option<RECT>> = const { Cell::new(None) };
    /// Album Flow theatre: 0 = normal strip .. 1 = the whole right column.
    static ALBUMFLOW_THEATRE: Cell<f32> = const { Cell::new(0.0) };
    static ART_ON: Cell<bool> = const { Cell::new(true) };
}

// ------------------------------------------------------ album flow slot ---
//
// Layout hook for the Album Flow strip (owned by `albumflow.rs`): a
// toggleable horizontal region at the top of the right-hand column, above
// the column browser and the song list / album grid. The owner creates its
// child window (parent = `ui(|u| u.main)`) and registers it with
// `set_albumflow_hwnd`; the main layout then moves/shows/hides it.

/// Default strip height (96-dpi px); capped at half the body height.
pub const ALBUMFLOW_H: f32 = 300.0;

/// Register (or clear with null) the Album Flow child window.
pub fn set_albumflow_hwnd(h: HWND) {
    ALBUMFLOW_HWND.with(|c| c.set(h as isize));
    relayout_body();
}

pub fn albumflow_hwnd() -> HWND {
    ALBUMFLOW_HWND.with(|c| c.get()) as HWND
}

/// Is the strip switched on (View ▸ Album Flow)?
pub fn albumflow_visible() -> bool {
    ALBUMFLOW_ON.with(|c| c.get())
}

/// Current strip rect in main-window client coordinates (None = hidden or
/// no window registered).
pub fn albumflow_rect() -> Option<RECT> {
    ALBUMFLOW_RECT.with(|c| c.get())
}

pub fn set_albumflow_visible(on: bool) {
    ALBUMFLOW_ON.with(|c| c.set(on));
    app::update_settings(|s| s.coverflow = on);
    if ui_ready() {
        ui(|u| unsafe { CheckMenuItem(u.view_menu, ID_VIEW_ALBUMFLOW as u32, MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }) });
        relayout();
    }
}

/// Grow the strip over the column browser and song list (`t` = 0..1, eased
/// by the caller frame by frame); they slide down out of the way.
pub fn set_albumflow_theatre(t: f32) {
    let t = t.clamp(0.0, 1.0);
    if ALBUMFLOW_THEATRE.with(|c| c.replace(t)) == t || !ui_ready() || !albumflow_visible() {
        return;
    }
    let main = ui(|u| u.main);
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(main, &mut r) };
    let before = albumflow_rect();
    layout(r.right - r.left, r.bottom - r.top);
    // The right column's frame decorations moved with it, and the panes
    // sliding under the strip must not keep stale copied bits (headers).
    if let Some(cf) = before.or(albumflow_rect()) {
        let pad = px(12.0);
        let col = RECT { left: cf.left - pad, top: cf.top - pad, right: cf.right + pad, bottom: crate::skin::frame().bot_top };
        unsafe { InvalidateRect(main, &col, 0) };
    }
    ui(|u| {
        for h in [u.songs, u.grid, u.browse[0], u.browse[1], u.browse[2]] {
            unsafe { RedrawWindow(h, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
        }
    });
}

/// Sidebar artwork panel window when shown.
pub fn art_panel_hwnd() -> Option<HWND> {
    if !ui_ready() || !ART_ON.with(|c| c.get()) {
        return None;
    }
    Some(ui(|u| u.art))
}

pub fn set_art_visible(on: bool) {
    ART_ON.with(|c| c.set(on));
    app::update_settings(|s| s.art_panel = on);
    if ui_ready() {
        ui(|u| unsafe { CheckMenuItem(u.view_menu, ID_VIEW_ART as u32, MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }) });
        relayout();
    }
}

/// Shared Tahoma UI font (same handles as `Ui::font*`); see `skin::font`.
#[allow(dead_code)] // API for the Album Flow / mini player windows
pub fn ui_font(f: crate::skin::Font) -> HFONT {
    crate::skin::font(f)
}

pub fn set_volume_ui(v: f32) {
    VOLUME.with(|c| c.set(v.clamp(0.0, 1.0)));
    if ui_ready() {
        ui(|u| unsafe { InvalidateRect(u.volume, null(), 0) });
    }
}

pub fn browser_visible() -> bool {
    BROWSER_ON.with(|c| c.get())
}

/// The browser panes are only shown for the library.
pub fn browser_shown() -> bool {
    browser_visible() && app::source() == app::Source::Library
}

pub fn grid_shown() -> bool {
    GRID_ON.with(|c| c.get()) && app::source() == app::Source::Library
}

pub fn set_browser_visible(on: bool) {
    BROWSER_ON.with(|c| c.set(on));
    app::update_settings(|s| s.browser = on);
    if !on {
        crate::browser::reset();
    }
    if ui_ready() {
        ui(|u| unsafe { CheckMenuItem(u.view_menu, ID_VIEW_BROWSER as u32, MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }) });
        relayout();
    }
}

pub fn set_grid_visible(on: bool) {
    GRID_ON.with(|c| c.set(on));
    app::update_settings(|s| s.grid = on);
    if ui_ready() {
        ui(|u| unsafe {
            CheckMenuRadioItem(u.view_menu, ID_VIEW_SONGS as u32, ID_VIEW_GRID as u32, if on { ID_VIEW_GRID } else { ID_VIEW_SONGS } as u32, MF_BYCOMMAND);
        });
        relayout();
    }
}

/// Re-apply body layout (after a source or view change).
pub fn relayout_body() {
    if ui_ready() {
        relayout();
    }
}

pub fn confirm(text: &str) -> bool {
    let t = w(text);
    let c = w("Lime");
    let owner = if ui_ready() { ui(|u| u.main) } else { null_mut() };
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

pub fn info(text: &str) {
    let t = w(text);
    let c = w("Lime");
    let owner = if ui_ready() { ui(|u| u.main) } else { null_mut() };
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

/// A message box owned by `owner` (a dialog), so it is modal to that
/// dialog and closing it does not re-enable the main window under it.
pub fn message_box_for(owner: HWND, text: &str, error: bool) {
    let t = w(text);
    let c = w("Lime");
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_OK | icon) };
}

pub fn ui_ready() -> bool {
    UI.with(|u| u.get().is_some())
}
pub fn ui<R>(f: impl FnOnce(&Ui) -> R) -> R {
    UI.with(|u| f(u.get().expect("ui")))
}

pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn px(v: f32) -> i32 {
    ui(|u| (v * u.scale).round() as i32)
}

/// Post a message to a window from any thread (handle passed as isize).
pub fn post(hwnd: isize, msg: u32) {
    unsafe { PostMessageW(hwnd as HWND, msg, 0, 0) };
}

pub fn message_box(text: &str) {
    let t = w(text);
    let c = w("Lime");
    let owner = if ui_ready() { ui(|u| u.main) } else { null_mut() };
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONERROR) };
}

pub fn refresh_status() {
    if ui_ready() {
        ui(|u| unsafe { InvalidateRect(u.status, null(), 0) });
    }
}

// ----------------------------------------------------------- GDI helpers ---

thread_local! {
    static BRUSHES: RefCell<Vec<(COLORREF, HBRUSH)>> = const { RefCell::new(Vec::new()) };
}
pub fn brush(c: COLORREF) -> HBRUSH {
    BRUSHES.with(|b| {
        let mut b = b.borrow_mut();
        if let Some((_, h)) = b.iter().find(|(k, _)| *k == c) {
            return *h;
        }
        let h = unsafe { CreateSolidBrush(c) };
        b.push((c, h));
        h
    })
}

pub unsafe fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    FillRect(dc, r, brush(c));
}

/// Draw text; empty strings are skipped (DrawTextW dereferences the pointer
/// even for length 0, and an empty Vec's pointer is dangling).
pub unsafe fn text(dc: HDC, s: &str, r: &mut RECT, color: COLORREF, font: HFONT, flags: u32) {
    text_glow(dc, s, r, color, font, flags, 0);
}

/// `text` with an optional glow (glass skins). On an alpha surface the text
/// goes through DrawThemeTextEx so it keeps correct alpha; elsewhere it is
/// plain ClearType GDI text.
pub unsafe fn text_glow(dc: HDC, s: &str, r: &mut RECT, color: COLORREF, font: HFONT, flags: u32, glow: i32) {
    if s.is_empty() {
        return;
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    SelectObject(dc, font as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color);
    if crate::gfx::is_surface(dc) {
        let theme = GLASS_THEME.with(|c| {
            if c.get() == 0 {
                let cls = w("CompositedWindow::Window");
                c.set(OpenThemeData(null_mut(), cls.as_ptr()) as isize);
            }
            c.get()
        });
        if theme != 0 {
            let mut o: DTTOPTS = zeroed();
            o.dwSize = size_of::<DTTOPTS>() as u32;
            o.dwFlags = DTT_COMPOSITED | DTT_TEXTCOLOR | if glow > 0 { DTT_GLOWSIZE } else { 0 };
            o.crText = color;
            o.iGlowSize = glow;
            DrawThemeTextEx(theme as HTHEME, dc, 0, 0, t.as_ptr(), t.len() as i32, flags | DT_NOPREFIX, r, &o);
            return;
        }
    }
    DrawTextW(dc, t.as_ptr(), t.len() as i32, r, flags | DT_NOPREFIX);
}

/// Text on skin chrome: embossed (glossy skin) or plain (flat).
pub unsafe fn chrome_text(dc: HDC, s: &str, r: &mut RECT, color: COLORREF, font: HFONT, flags: u32) {
    let sk = crate::skin::cur();
    if let Some(e) = sk.chrome_emboss {
        // Emboss: ARGB → COLORREF (alpha ignored; GDI text is opaque).
        let c = rgb((e >> 16) as u8, (e >> 8) as u8, e as u8);
        let mut sr = RECT { top: r.top + 1, bottom: r.bottom + 1, ..*r };
        text(dc, s, &mut sr, c, font, flags);
    }
    text(dc, s, r, color, font, flags);
}

/// Paint into an off-screen buffer, then blit (no flicker).
pub unsafe fn buffered_paint(hwnd: HWND, paint: impl FnOnce(HDC, RECT)) {
    paint_buffer(hwnd, false, paint)
}

/// Paint a chrome window (buffered; children paint the backdrop behind
/// them with `chrome_behind`).
pub unsafe fn chrome_paint(hwnd: HWND, paint: impl FnOnce(HDC, RECT)) {
    paint_buffer(hwnd, false, paint)
}

unsafe fn paint_buffer(hwnd: HWND, alpha: bool, paint: impl FnOnce(HDC, RECT)) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut r: RECT = zeroed();
    GetClientRect(hwnd, &mut r);
    let params = BP_PAINTPARAMS { cbSize: size_of::<BP_PAINTPARAMS>() as u32, dwFlags: 0, prcExclude: null(), pBlendFunction: null() };
    let mut mem: HDC = null_mut();
    let hbp = BeginBufferedPaint(dc, &r, BPBF_TOPDOWNDIB, &params, &mut mem);
    if hbp == 0 || mem.is_null() {
        // Fallback: plain compatible bitmap.
        let (w_, h_) = (r.right.max(1), r.bottom.max(1));
        let mem = CreateCompatibleDC(dc);
        let bmp = CreateCompatibleBitmap(dc, w_, h_);
        let old = SelectObject(mem, bmp as HGDIOBJ);
        paint(mem, r);
        BitBlt(dc, 0, 0, w_, h_, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
    } else {
        if alpha {
            BufferedPaintClear(hbp, null());
            let mut bits: *mut RGBQUAD = null_mut();
            let mut row = 0;
            if GetBufferedPaintBits(hbp, &mut bits, &mut row) == 0 && !bits.is_null() {
                crate::gfx::set_surface(Some((mem, bits as *mut u8, row, r.bottom.max(1), row * 4)));
            }
        }
        paint(mem, r);
        crate::gfx::set_surface(None);
        EndBufferedPaint(hbp, 1);
    }
    EndPaint(hwnd, &ps);
}

// ----------------------------------------------------------------- entry ---

pub fn run() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES | ICC_LISTVIEW_CLASSES,
        };
        InitCommonControlsEx(&icc);
    }
    crate::gfx::startup();
    unsafe { BufferedPaintInit() };

    let hinst = unsafe { GetModuleHandleW(null()) };
    register_class(hinst, "LimeMain", main_proc);
    register_class(hinst, "LimeStatus", status_proc);
    register_class(hinst, "LimeVolume", volume_proc);
    register_class(hinst, "LimeDisplay", display_proc);
    register_class(hinst, "LimeTransport", transport_proc);
    register_class(hinst, "LimeMenuBar", menubar_proc);
    list::register(hinst);
    crate::grid::register(hinst);
    crate::artpanel::register(hinst);
    crate::missing_view::register(hinst);
    crate::toast::register(hinst);
    let args: Vec<String> = std::env::args().collect();
    // open-with: audio files on the command line; a running Lime takes them.
    let (open_files, enqueue) = crate::openwith::files_from_args(&args);
    if crate::openwith::forward_or_listen(&open_files, enqueue) {
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--open-dialog") {
        OPEN_DIALOG.with(|d| *d.borrow_mut() = args.get(i + 1).cloned());
    }
    let saved = crate::settings::Settings::load();
    // `--skin NAME` previews a skin for this session without saving it.
    let flag_skin = args.iter().position(|a| a == "--skin").and_then(|i| args.get(i + 1)).and_then(|s| crate::skin::Kind::parse(s));
    // Settings saved before `midnight` became the default switch to it once;
    // retired skins (graphite, metal, black, aero) become midnight.
    let saved_skin = if saved.skin_rev < 1 { crate::skin::Kind::DEFAULT } else { crate::skin::Kind::from_setting(&saved.skin) };
    crate::skin::set_cur(flag_skin.unwrap_or(saved_skin));
    ALBUMFLOW_ON.with(|c| c.set(saved.coverflow));
    ART_ON.with(|c| c.set(saved.art_panel));

    let cls = w("LimeMain");
    let title = w(&crate::update::app_title()); // update: "Lime (alpha)"
    let main = unsafe {
        CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            800,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    let dpi = unsafe { GetDpiForWindow(main) };
    let scale = dpi as f32 / 96.0;
    unsafe {
        match saved.window {
            Some([l, t, r, b]) if r - l > 200 && b - t > 200 => {
                let mut wp: WINDOWPLACEMENT = zeroed();
                wp.length = size_of::<WINDOWPLACEMENT>() as u32;
                wp.rcNormalPosition = RECT { left: l, top: t, right: r, bottom: b };
                wp.showCmd = SW_HIDE as u32;
                SetWindowPlacement(main, &wp);
            }
            _ => {
                SetWindowPos(main, null_mut(), 0, 0, (1240.0 * scale) as i32, (780.0 * scale) as i32, SWP_NOMOVE | SWP_NOZORDER);
            }
        }
    }

    // Tahoma everywhere (shared handles, see `skin::font`).
    crate::skin::set_dpi(dpi);
    let (font, font_bold, font_small) = {
        use crate::skin::{font, Font};
        (font(Font::Normal), font(Font::Bold), font(Font::Small))
    };

    let child = |class: &str, style: u32, ex: u32, id: usize| unsafe {
        let c = w(class);
        let h = CreateWindowExW(ex, c.as_ptr(), null(), WS_CHILD | WS_VISIBLE | style, 0, 0, 10, 10, main, id as HMENU, hinst, null());
        SendMessageW(h, WM_SETFONT, font as WPARAM, 1);
        h
    };

    let menubar = child("LimeMenuBar", 0, 0, 800);
    let transport = child("LimeTransport", 0, 0, 801);
    let volume = child("LimeVolume", 0, 0, 802);
    let display = child("LimeDisplay", 0, 0, 803);
    let search = child("EDIT", (ES_AUTOHSCROLL as u32) | WS_TABSTOP, 0, ID_SEARCH);
    let sidebar = child(list::CLASS, WS_VSCROLL, 0, 805);
    let songs = child(list::CLASS, WS_VSCROLL | WS_TABSTOP, 0, 806);
    let status = child("LimeStatus", 0, 0, 807);
    let browse = [child(list::CLASS, WS_VSCROLL, 0, 808), child(list::CLASS, WS_VSCROLL, 0, 809), child(list::CLASS, WS_VSCROLL, 0, 810)];
    let grid = child(crate::grid::CLASS, WS_VSCROLL | WS_TABSTOP, 0, 811);
    let art = child(crate::artpanel::CLASS, 0, 0, 813);
    let missing = child(crate::missing_view::CLASS, WS_VSCROLL | WS_TABSTOP, 0, 814);
    unsafe { ShowWindow(missing, SW_HIDE) };
    unsafe {
        let cue = w("Search Library");
        SendMessageW(search, 0x1501 /* EM_SETCUEBANNER */, 1, cue.as_ptr() as LPARAM);
    }

    let (menus, titles, controls_menu, order_menu, view_menu, device_menu, skin_menu) = build_menus();
    unsafe {
        SendMessageW(main, WM_SETICON, ICON_BIG as usize, make_icon((32.0 * scale) as i32) as LPARAM);
        SendMessageW(main, WM_SETICON, ICON_SMALL as usize, make_icon((16.0 * scale) as i32) as LPARAM);
    }

    UI.with(|u| {
        let _ = u.set(Ui {
            main,
            menubar,
            transport,
            volume,
            display,
            search,
            sidebar,
            songs,
            browse,
            grid,
            missing,
            status,
            art,
            menus,
            titles,
            order_menu,
            controls_menu,
            view_menu,
            skin_menu,
            device_menu,
            font,
            font_bold,
            font_small,
            scale,
        });
    });

    list::init(sidebar, ListKind::Sidebar, &[]);
    list::init(songs, ListKind::Songs, &[("", 22, false)]);
    for (i, (h, name)) in browse.iter().zip(["Genre", "Artist", "Album"]).enumerate() {
        list::init(*h, ListKind::Browser(i as u8), &[(name, 200, false)]);
        list::fit_columns(*h, &[0], &[1.0]);
    }
    crate::grid::init(grid);
    crate::missing_view::init(missing);
    crate::slsk::create(main); // slsk: Soulseek view window (hidden)
    crate::ripview::create(main); // ripview: CD import view (hidden)
    crate::artpanel::init(main);
    crate::albumflow::create(main); // albumflow: strip window (registers itself via set_albumflow_hwnd)
    crate::miniplayer::init(); // miniplayer: window class + prefs
    apply_skin(false);

    unsafe {
        SetTimer(main, TIMER_POLL, 100, None);
        ShowWindow(main, if saved.maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
        UpdateWindow(main);
        // Media keys: global hot keys (WM_APPCOMMAND covers the case where
        // another player already owns them).
        // Not in debug/screenshot runs (`--open-dialog`): they must not
        // grab the media keys from the user's real player.
        let debug_run = OPEN_DIALOG.with(|d| d.borrow().is_some());
        // smtc: media keys reach Lime through the System Media Transport
        // Controls; the hot keys are only the fallback when SMTC fails
        // (registered from smtc::on_app).
        if !debug_run {
            crate::smtc::init(main);
        }
    }
    relayout();
    app::init();
    crate::update::startup(); // update: daily check (worker thread)
    if saved.skin_rev < crate::settings::SKIN_REV || crate::skin::Kind::parse(&saved.skin).is_none() {
        // Migrate: a retired or unknown skin name is stored as midnight.
        app::update_settings(|s| {
            s.skin_rev = crate::settings::SKIN_REV;
            s.skin = saved_skin.name().to_string();
        });
        app::save_settings();
    }
    set_order_from_settings();
    update_order_checks();
    view_checks();
    crate::openwith::open_at_startup(open_files, enqueue); // open-with: play them once ready
    let debug_dialog = OPEN_DIALOG.with(|d| d.borrow().clone());
    if debug_dialog.is_some() {
        unsafe { PostMessageW(main, app::WM_APP_OPEN_DIALOG, 0, 0) };
    } else if !app::has_folders() {
        add_folder_dialog();
    }
    unsafe {
        SetFocus(songs);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_KEYDOWN && GetKeyState_ctrl() && accelerator(msg.wParam as u16, msg.hwnd) {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// open-with: restore and focus the main window, or the mini player when
/// that is showing (files from a second start). The second Lime has
/// already allowed this process to take the foreground.
pub fn bring_to_front() {
    if crate::miniplayer::bring_to_front() {
        return;
    }
    let main = ui(|u| u.main);
    unsafe {
        if IsWindowVisible(main) == 0 {
            ShowWindow(main, SW_SHOW);
        }
        if IsIconic(main) != 0 {
            ShowWindow(main, SW_RESTORE);
        }
        if SetForegroundWindow(main) == 0 {
            BringWindowToTop(main);
        }
    }
}

#[allow(non_snake_case)]
fn GetKeyState_ctrl() -> bool {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0 }
}

fn key_down(vk: i32) -> bool {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk) < 0 }
}

pub fn shift_down() -> bool {
    key_down(0x10)
}

/// Ctrl shortcuts of the main window; true = handled.
fn accelerator(vk: u16, target: HWND) -> bool {
    let (search, main) = ui(|u| (u.search, u.main));
    let (shift, alt) = (key_down(0x10), key_down(0x12));
    let cmd = match vk {
        0x46 => {
            // Ctrl+F: focus search.
            unsafe { SetFocus(search) };
            return true;
        }
        0x4E if shift => ID_NEW_PL_SEL,
        0x4E if alt => ID_NEW_SMART,
        0x4E => ID_NEW_PL,
        0x42 => ID_VIEW_BROWSER,
        0x4D => ID_VIEW_MINI, // miniplayer: Ctrl+M
        0x41 if target != search => ID_SELECT_ALL,
        0x55 if shift => ID_UPNEXT,
        _ => return false,
    };
    unsafe { PostMessageW(main, WM_COMMAND, cmd, 0) };
    true
}

fn set_order_from_settings() {
    let o = app::order_from_index(app::settings().order);
    app::set_order(o);
}

fn register_class(hinst: HINSTANCE, name: &str, proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT) {
    let n: &'static [u16] = Box::leak(w(name).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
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

// ---------------------------------------------------------------- menus ---

fn build_menus() -> (Vec<HMENU>, Vec<&'static str>, HMENU, HMENU, HMENU, HMENU, HMENU) {
    unsafe {
        let item = |m: HMENU, id: usize, text: &str| {
            let t = w(text);
            AppendMenuW(m, MF_STRING, id, t.as_ptr());
        };
        let sep = |m: HMENU| {
            AppendMenuW(m, MF_SEPARATOR, 0, null());
        };
        let sub = |m: HMENU, s: HMENU, text: &str| {
            let t = w(text);
            AppendMenuW(m, MF_POPUP, s as usize, t.as_ptr());
        };
        let file = CreatePopupMenu();
        item(file, ID_NEW_PL, "New &Playlist\tCtrl+N");
        item(file, ID_NEW_PL_SEL, "New Playlist from &Selection\tCtrl+Shift+N");
        item(file, ID_NEW_SMART, "New S&mart Playlist\u{2026}\tCtrl+Alt+N");
        item(file, ID_NEW_FOLDER, "New Playlist &Folder");
        sep(file);
        item(file, ID_ADD_FOLDER, "&Add Folder to Library\u{2026}");
        item(file, ID_RESCAN, "&Update Library");
        sep(file);
        item(file, ID_IMPORT_CD, "&Rip CD\u{2026}");
        item(file, ID_IMPORT_LIBRARY_XML, "&Import Library File (.xml)\u{2026}");
        item(file, ID_EXPORT_LIBRARY_XML, "&Export Library File (.xml)\u{2026}");
        sep(file);
        item(file, ID_SYNC, "S&ync to Folder\u{2026}");
        item(file, ID_SYNC_IPOD, "Sync i&Pod\u{2026}");
        item(file, ID_RESTORE_IPOD, "Restore iPod Database\u{2026}");
        sep(file);
        item(file, ID_EXIT, "E&xit");
        let edit = CreatePopupMenu();
        item(edit, ID_SELECT_ALL, "Select &All\tCtrl+A");
        item(edit, ID_GET_INFO, "Song &Info\u{2026}\tCtrl+I");
        sep(edit);
        item(edit, ID_PREFS, "Playback &Preferences\u{2026}");
        let view = CreatePopupMenu();
        item(view, ID_VIEW_SONGS, "as &Songs");
        item(view, ID_VIEW_GRID, "as &Album Grid");
        sep(view);
        item(view, ID_VIEW_BROWSER, "Column &Browser\tCtrl+B");
        item(view, ID_VIEW_ALBUMFLOW, "Album &Flow");
        item(view, ID_VIEW_ART, "Show A&rtwork");
        item(view, ID_VIEW_MINI, "&Mini Player	Ctrl+M"); // miniplayer:
        sep(view);
        let skins = CreatePopupMenu();
        for k in crate::skin::Kind::ALL {
            item(skins, ID_SKIN0 + k.index(), k.label());
        }
        sub(view, skins, "S&kin");
        sep(view);
        item(view, ID_VIEW_COLUMNS, "Choose &Columns\u{2026}");
        CheckMenuRadioItem(view, ID_VIEW_SONGS as u32, ID_VIEW_GRID as u32, ID_VIEW_SONGS as u32, MF_BYCOMMAND);
        let controls = CreatePopupMenu();
        item(controls, ID_PLAYPAUSE, "&Play / Pause\tSpace");
        item(controls, ID_STOP, "&Stop");
        item(controls, ID_NEXT, "&Next");
        item(controls, ID_PREV, "Pre&vious");
        sep(controls);
        item(controls, ID_UPNEXT, "Show &Queue\tCtrl+Shift+U");
        item(controls, ID_UPNEXT_CLEAR, "&Clear Queue");
        sep(controls);
        let order = CreatePopupMenu();
        for (i, name) in ["&In order", "Repeat &All", "Repeat &One", "&Random", "&Shuffle"].iter().enumerate() {
            item(order, ID_ORDER0 + i, name);
        }
        sub(controls, order, "&Order");
        item(controls, ID_SAC, "Stop &After Current");
        sep(controls);
        item(controls, ID_EQ, "&Equalizer\u{2026}");
        item(controls, ID_PREFS, "Playback P&references\u{2026}");
        let device = CreatePopupMenu();
        item(device, ID_DEVICE_DEFAULT, "System &Default");
        sub(controls, device, "Output &Device");
        let library = CreatePopupMenu();
        item(library, ID_DUPES, "Find &Duplicates");
        item(library, ID_DEAD, "Show Dead &Tracks");
        sep(library);
        item(library, ID_LOUDNESS, "Analyze &Loudness\u{2026}");
        sep(library);
        item(library, ID_ORGANIZE, "&Organize Library\u{2026}");
        item(library, ID_UNDO_ORGANIZE, "&Undo Last Organize\u{2026}");
        sep(library);
        item(library, ID_MISSING, "Find &Missing Tracks");
        sep(library);
        item(library, ID_WATCH_FOLDERS, "&Watch Folders\u{2026}");
        item(library, ID_REVIEW_IMPORT, "&Review Import Tags\u{2026}");
        item(library, ID_UNDO_IMPORT, "Undo Last &Import\u{2026}");
        let help = CreatePopupMenu();
        item(help, ID_UPDATE_CHECK, "Check for &Updates\u{2026}"); // update:
        item(help, ID_UPDATE_AUTO, "&Automatically Check for Updates"); // update:
        CheckMenuItem(help, ID_UPDATE_AUTO as u32, MF_BYCOMMAND | if crate::settings::Settings::load().update.auto_check { MF_CHECKED } else { MF_UNCHECKED }); // update:
        sep(help); // update:
        item(help, ID_ABOUT, "&About Lime");
        (
            vec![file, edit, view, controls, library, help],
            vec!["File", "Edit", "View", "Controls", "Library", "Help"],
            controls,
            order,
            view,
            device,
            skins,
        )
    }
}

/// Fill the Output Device submenu (on open).
fn fill_device_menu(m: HMENU) {
    unsafe {
        while GetMenuItemCount(m) > 1 {
            DeleteMenu(m, 1, MF_BYPOSITION);
        }
        let devs = lime_audio::output_devices();
        let cur = app::current_device();
        if !devs.is_empty() {
            AppendMenuW(m, MF_SEPARATOR, 0, null());
        }
        for (i, d) in devs.iter().enumerate().take(64) {
            let t = w(&d.name);
            let checked = cur.as_deref() == Some(d.name.as_str());
            AppendMenuW(m, MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED }, ID_DEVICE0 + i, t.as_ptr());
        }
        CheckMenuItem(m, ID_DEVICE_DEFAULT as u32, MF_BYCOMMAND | if cur.is_none() { MF_CHECKED } else { MF_UNCHECKED });
        DEVICES.with(|d| *d.borrow_mut() = devs.into_iter().map(|d| d.name).collect());
    }
}

// ------------------------------------------------------------- menu bar ---

/// Title rects of the custom-drawn menu bar (menubar client coordinates).
unsafe fn menu_title_rects(bar: HWND) -> Vec<RECT> {
    let (titles, font) = ui(|u| (u.titles.clone(), u.font));
    let dc = GetDC(bar);
    let old = SelectObject(dc, font as HGDIOBJ);
    let mut x = crate::frame::menu_left();
    let mut out = Vec::new();
    let mh = menu_h();
    let top = (mh - px(20.0)) / 2;
    for t in titles {
        let s: Vec<u16> = t.encode_utf16().collect();
        let mut sz: SIZE = zeroed();
        GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as i32, &mut sz);
        let wd = sz.cx + px(18.0);
        out.push(RECT { left: x, top, right: x + wd, bottom: top + px(20.0) });
        x += wd;
    }
    SelectObject(dc, old);
    ReleaseDC(bar, dc);
    out
}

unsafe extern "system" fn menubar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let hit = |lp: LPARAM| {
        let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
        menu_title_rects(hwnd).iter().position(|r| x >= r.left && x < r.right && y >= 0 && y < menu_h())
    };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let sk = crate::skin::cur();
            let (titles, font) = ui(|u| (u.titles.clone(), u.font));
            let rects = menu_title_rects(hwnd);
            let hot = MENU_HOT.with(|c| c.get());
            let shown = MENU_SHOWN.with(|c| c.get());
            chrome_paint(hwnd, |dc, cr| {
                chrome_behind(hwnd, dc, &cr);
                paint_caption(dc, &cr, rects.last().map_or(0, |r| r.right));
                for (i, (t, r)) in titles.iter().zip(rects.iter()).enumerate() {
                    let lit = hot == Some(i) || shown == Some(i);
                    if lit {
                        let g = crate::gfx::G::new(dc);
                        sk.menu_hot(&g, r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, shown == Some(i));
                    }
                    let mut tr = *r;
                    let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
                    if lit {
                        text(dc, t, &mut tr, sk.menu_hot_text, font, flags);
                    } else {
                        chrome_text(dc, t, &mut tr, sk.menu_text, font, flags);
                    }
                }
            });
            0
        }
        WM_MOUSEMOVE => {
            let h = hit(lp);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if MENU_HOT.with(|c| c.replace(h)) != h {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            MENU_HOT.with(|c| c.set(None));
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            if let Some(i) = hit(lp) {
                open_menu(i);
            }
            0
        }
        WM_NCHITTEST => {
            // Empty menu-row space belongs to the window (drag).
            let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            ScreenToClient(hwnd, &mut pt);
            let over = menu_title_rects(hwnd).iter().any(|r| pt.x >= r.left && pt.x < r.right);
            if crate::frame::menubar_transparent(pt.y, over) {
                HTTRANSPARENT as LRESULT
            } else {
                HTCLIENT as LRESULT
            }
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

thread_local! {
    static CAPTION_ICON: Cell<isize> = const { Cell::new(0) };
}

/// Custom-frame caption: app icon, centred window title and the glossy
/// caption buttons (menu titles are drawn by the caller). `menus_end` is
/// the right edge of the last menu title.
unsafe fn paint_caption(dc: HDC, cr: &RECT, menus_end: i32) {
    let sk = crate::skin::cur();
    let main = ui(|u| u.main);
    let ic = crate::frame::icon_rect();
    let icon = CAPTION_ICON.with(|c| {
        if c.get() == 0 {
            c.set(make_icon(ic.right - ic.left) as isize);
        }
        c.get() as HICON
    });
    // The round lime-disc icon carries its own rim and gloss: no bezel.
    DrawIconEx(dc, ic.left, ic.top, icon, ic.right - ic.left, ic.bottom - ic.top, 0, null_mut(), DI_NORMAL);
    // Title: centred on the window when there is room, else in the gap.
    let mut buf = [0u16; 512];
    let n = GetWindowTextW(main, buf.as_mut_ptr(), buf.len() as i32);
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    let cells = crate::frame::button_cells(cr.right);
    let (gl, gr_) = (menus_end + px(24.0), cells[0].left - px(16.0));
    if gr_ > gl {
        let font = crate::skin::font(crate::skin::Font::Caption);
        let mut sz: SIZE = zeroed();
        let t: Vec<u16> = title.encode_utf16().collect();
        let old = SelectObject(dc, font as HGDIOBJ);
        GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut sz);
        SelectObject(dc, old);
        let mut left = (cr.right - sz.cx) / 2;
        if left < gl || left + sz.cx > gr_ {
            left = gl;
        }
        let mut r = RECT { left, top: 0, right: gr_, bottom: menu_h() };
        let c = if crate::frame::active() { sk.caption_text } else { sk.caption_inactive };
        chrome_text(dc, &title, &mut r, c, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    crate::frame::paint_buttons(dc, cr.right);
}

fn open_menu(i: usize) {
    if MENU_OPEN.with(|m| m.replace(true)) {
        return;
    }
    let (main, bar, menu) = ui(|u| (u.main, u.menubar, u.menus[i]));
    unsafe {
        let r = menu_title_rects(bar)[i];
        let mut pt = POINT { x: r.left, y: r.bottom };
        ClientToScreen(bar, &mut pt);
        MENU_SHOWN.with(|c| c.set(Some(i)));
        InvalidateRect(bar, null(), 0);
        UpdateWindow(bar);
        TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0, main, null());
        MENU_SHOWN.with(|c| c.set(None));
        MENU_HOT.with(|c| c.set(None));
        InvalidateRect(bar, null(), 0);
    }
    MENU_OPEN.with(|m| m.set(false));
}

/// View menu check marks for the toggles kept outside `app`.
fn view_checks() {
    let (cf, art) = (albumflow_visible(), ART_ON.with(|c| c.get()));
    ui(|u| unsafe {
        CheckMenuItem(u.view_menu, ID_VIEW_ALBUMFLOW as u32, MF_BYCOMMAND | if cf { MF_CHECKED } else { MF_UNCHECKED });
        CheckMenuItem(u.view_menu, ID_VIEW_ART as u32, MF_BYCOMMAND | if art { MF_CHECKED } else { MF_UNCHECKED });
    });
}

/// smtc: global media hot keys, when SMTC is unavailable.
pub fn register_media_hotkeys() {
    let main = ui(|u| u.main);
    for (i, vk) in [0xB3u32, 0xB0, 0xB1, 0xB2].iter().enumerate() {
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(main, HOTKEY0 + i as i32, windows_sys::Win32::UI::Input::KeyboardAndMouse::MOD_NOREPEAT, *vk) };
    }
}

pub fn update_order_checks() { // smtc: pub (flyout shuffle / repeat)
    let order = app::order();
    let idx = [
        PlaybackOrder::Default,
        PlaybackOrder::RepeatPlaylist,
        PlaybackOrder::RepeatTrack,
        PlaybackOrder::Random,
        PlaybackOrder::ShuffleTracks,
    ]
    .iter()
    .position(|o| *o == order)
    .unwrap_or(0);
    ui(|u| unsafe {
        CheckMenuRadioItem(u.order_menu, ID_ORDER0 as u32, ID_ORDER0 as u32 + 4, (ID_ORDER0 + idx) as u32, MF_BYCOMMAND);
    });
}

// ----------------------------------------------------------------- skins ---

/// Switch skin live (View > Skin, Preferences > Appearance) and remember
/// it: every Lime window re-skins at once (see `skin::broadcast`).
pub fn set_skin(k: crate::skin::Kind) {
    let changed = crate::skin::cur().kind != k;
    crate::skin::set_cur(k);
    app::update_settings(|s| {
        s.skin = k.name().to_string();
        s.skin_rev = crate::settings::SKIN_REV;
    });
    app::save_settings();
    apply_skin(changed);
}

/// Apply the current skin: menu check, dark menus / scrollbars / frame,
/// layout; with `redraw`, tell every window and repaint everything.
fn apply_skin(redraw: bool) {
    let sk = crate::skin::cur();
    ui(|u| unsafe {
        CheckMenuRadioItem(u.skin_menu, ID_SKIN0 as u32, (ID_SKIN0 + crate::skin::Kind::ALL.len() - 1) as u32, (ID_SKIN0 + sk.kind.index()) as u32, MF_BYCOMMAND);
        crate::dark::set_app_dark(true);
        crate::dark::allow_dark(u.main, true);
        let theme = w(sk.scroll_theme());
        for h in [u.songs, u.sidebar, u.grid, u.missing, u.browse[0], u.browse[1], u.browse[2]] {
            crate::dark::allow_dark(h, true);
            SetWindowTheme(h, theme.as_ptr(), null());
        }
        let cf = albumflow_hwnd();
        if !cf.is_null() {
            crate::dark::allow_dark(cf, true);
            SetWindowTheme(cf, theme.as_ptr(), null());
        }
        crate::frame::apply(u.main);
    });
    apply_dwm();
    if redraw {
        relayout();
        crate::skin::broadcast();
        // Layered popups are pushed, not painted: re-render them.
        crate::toastfx::redraw_all();
    }
}

/// Dark DWM caption / border attributes of the main window.
fn apply_dwm() {
    use windows_sys::Win32::Graphics::Dwm::*;
    let main = ui(|u| u.main);
    unsafe {
        let dark: i32 = 1;
        DwmSetWindowAttribute(main, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const i32 as *const c_void, 4);
    }
}

// --------------------------------------------------------------- layout ---

/// Height of the menu row (the caption row on custom-frame skins).
pub fn menu_h() -> i32 {
    px(crate::skin::cur().menu_h)
}
const SIDEBAR_W: f32 = 190.0;
const SEARCH_W: f32 = 210.0;
const SEARCH_H: f32 = 24.0;
const BROWSER_H: f32 = 150.0;
/// Room around round transport buttons for bezels, shadows and glows.
fn glow() -> i32 {
    px(crate::skin::cur().btn_margin)
}

/// Gap between transport buttons.
fn btn_gap() -> i32 {
    px(9.0)
}

/// The rounded search field (drawn by the main window; the EDIT sits inside).
fn search_pill(cw: i32) -> RECT {
    let sk = crate::skin::cur();
    let top = menu_h() + (px(sk.tool_h) - px(SEARCH_H)) / 2;
    let left = cw - px(SEARCH_W) - px(14.0);
    RECT { left, top, right: left + px(SEARCH_W), bottom: top + px(SEARCH_H) }
}

fn layout(cw: i32, ch: i32) {
    let sk = crate::skin::cur();
    ui(|u| unsafe {
        let mh = menu_h();
        MoveWindow(u.menubar, 0, 0, cw, mh, 1);

        let top = mh;
        let th = px(sk.tool_h);
        let st = px(sk.status_h);
        let bot_top = ch - st;
        let pill = search_pill(cw);
        let eh = px(17.0);
        MoveWindow(u.search, pill.left + px(24.0), (pill.top + pill.bottom - eh) / 2, pill.right - pill.left - px(24.0) - px(10.0), eh, 1);

        let face = px(50.0);
        let bh_ = face + glow() * 2;
        let tw = transport_width(bh_);
        MoveWindow(u.transport, px(14.0) - glow(), top + (th - bh_) / 2, tw, bh_, 1);
        let vx = px(14.0) - glow() + tw + px(10.0);
        let vw = px(112.0);
        MoveWindow(u.volume, vx, top + (th - px(20.0)) / 2, vw, px(20.0), 1);
        let left = vx + vw + px(18.0);
        let right = pill.left - px(18.0);
        let dw = (right - left).clamp(px(240.0), px(640.0));
        let dx = left + ((right - left) - dw) / 2;
        let dy = px(5.0);
        MoveWindow(u.display, dx, top + dy, dw, th - dy * 2, 1);
        let lcd = RECT { left: dx, top: top + dy, right: dx + dw, bottom: top + th - dy };
        MoveWindow(u.status, 0, bot_top, cw, st, 1);

        let body = top + th;
        let gap = px(sk.pane_gap);
        let (x0, y0, x1, y1) = (0, body, cw, bot_top.max(body));
        let bh = y1 - y0;
        let sbw = px(SIDEBAR_W);
        let place = |h: HWND, x: i32, y: i32, wd: i32, ht: i32| {
            MoveWindow(h, x, y, wd, ht, 1);
        };
        // Sidebar, with the artwork panel under it when there is room.
        let art_h = crate::artpanel::height_for(sbw);
        if ART_ON.with(|c| c.get()) && bh - art_h >= px(150.0) {
            place(u.sidebar, x0, y0, sbw, bh - art_h);
            place(u.art, x0, y0 + bh - art_h, sbw, art_h);
            ShowWindow(u.art, SW_SHOW);
        } else {
            place(u.sidebar, x0, y0, sbw, bh);
            ShowWindow(u.art, SW_HIDE);
        }
        let x = x0 + sbw + gap;
        let rw = (x1 - x).max(10);
        let mut y = y0;
        // Album Flow strip (window owned by albumflow.rs) on top.
        let cf = albumflow_hwnd();
        if !cf.is_null() && albumflow_visible() && !crate::ripview::shown() { // ripview: no strip over the import view
            let h0 = px(ALBUMFLOW_H).min(bh / 2);
            let th = ALBUMFLOW_THEATRE.with(|c| c.get());
            let h = h0 + ((bh - h0) as f32 * th).round() as i32;
            place(cf, x, y, rw, h);
            ShowWindow(cf, SW_SHOW);
            ALBUMFLOW_RECT.with(|c| c.set(Some(RECT { left: x, top: y, right: x + rw, bottom: y + h })));
            y += h + gap;
        } else {
            if !cf.is_null() {
                ShowWindow(cf, SW_HIDE);
            }
            ALBUMFLOW_RECT.with(|c| c.set(None));
        }
        if browser_shown() {
            let ph = px(BROWSER_H).min(bh / 2);
            let pw = (rw - gap * 2) / 3;
            for (i, h) in u.browse.iter().enumerate() {
                let px_ = x + (pw + gap) * i as i32;
                let wdt = if i == 2 { x + rw - px_ } else { pw };
                place(*h, px_, y, wdt, ph);
                ShowWindow(*h, SW_SHOW);
            }
            y += ph + gap;
        } else {
            for h in u.browse {
                ShowWindow(h, SW_HIDE);
            }
        }
        let rest = (y1 - y).max(0);
        crate::slsk::layout(x, y, rw, rest); // slsk: shows/hides itself
        crate::ripview::layout(x, y, rw, rest); // ripview: shows/hides itself
        if crate::slsk::shown() || crate::ripview::shown() {
            ShowWindow(u.songs, SW_HIDE);
            ShowWindow(u.grid, SW_HIDE);
            ShowWindow(u.missing, SW_HIDE);
        } else if crate::missing_view::shown() {
            place(u.missing, x, y, rw, rest);
            ShowWindow(u.missing, SW_SHOW);
            ShowWindow(u.songs, SW_HIDE);
            ShowWindow(u.grid, SW_HIDE);
        } else if grid_shown() {
            place(u.grid, x, y, rw, rest);
            ShowWindow(u.grid, SW_SHOW);
            ShowWindow(u.songs, SW_HIDE);
            ShowWindow(u.missing, SW_HIDE);
        } else {
            place(u.songs, x, y, rw, rest);
            ShowWindow(u.songs, SW_SHOW);
            ShowWindow(u.grid, SW_HIDE);
            ShowWindow(u.missing, SW_HIDE);
        }
        crate::skin::set_frame(crate::skin::Frame { w: cw, h: ch, menu_h: mh, tool_bot: body, bot_top, lcd });
    });
}

fn relayout() {
    let main = ui(|u| u.main);
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(main, &mut r) };
    layout(r.right - r.left, r.bottom - r.top);
    unsafe { InvalidateRect(main, null(), 1) };
}

// ----------------------------------------------------------- main proc ---

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() && msg != WM_DESTROY {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if let Some(r) = frame_and_menu_msg(hwnd, msg, wp, lp) {
        return r;
    }
    match msg {
        WM_SIZE => {
            layout((lp & 0xFFFF) as i32, ((lp >> 16) & 0xFFFF) as i32);
            crate::toastfx::reposition();
            0
        }
        WM_MOVE => {
            crate::toastfx::reposition();
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let sk = crate::skin::cur();
            chrome_paint(hwnd, |dc, r| {
                sk.backdrop(dc, 0, 0, r.right, r.bottom);
                // Search field with a magnifier.
                let p = search_pill(r.right);
                let g = crate::gfx::G::new(dc);
                let (x, y, w_, h_) = (p.left as f32, p.top as f32, (p.right - p.left) as f32, (p.bottom - p.top) as f32);
                sk.search_field(&g, x, y, w_, h_);
                let k = px(1.0) as f32;
                let (cx, cy, rad) = (x + 13.0 * k, y + h_ / 2.0 - 1.0 * k, 4.0 * k);
                g.ring(cx - rad, cy - rad, rad * 2.0, rad * 2.0, 1.6 * k, sk.search_icon);
                let d = rad * 0.72;
                g.line(cx + d, cy + d, cx + d + rad * 0.9, cy + d + rad * 0.9, 2.0 * k, sk.search_icon);
            });
            0
        }
        WM_NCHITTEST => crate::frame::hittest(hwnd, lp, DefWindowProcW(hwnd, msg, wp, lp)),
        0x031E /* WM_DWMCOMPOSITIONCHANGED */ => {
            apply_dwm();
            0
        }
        WM_TIMER => {
            match wp {
                TIMER_POLL => {
                    let changed = app::poll();
                    crate::artpanel::poll();
                    crate::missing_view::poll();
                    crate::slsk::poll(); // slsk:
                    crate::ripview::poll(); // ripview:
                    crate::smtc::tick(); // smtc: now-playing → Windows media flyout
                    crate::status::tick(); // status: sidebar indicators (≤ 1 s recompute, row repaints)
                    ui(|u| {
                        InvalidateRect(u.display, null(), 0);
                        if changed {
                            InvalidateRect(u.transport, null(), 0);
                            refresh_title();
                        }
                    });
                }
                TIMER_SKIN_DEBUG => {
                    KillTimer(hwnd, TIMER_SKIN_DEBUG);
                    if let Some(k) = SKIN_DEBUG.with(|c| c.take()) {
                        set_skin(k);
                    }
                }
                TIMER_SEARCH => {
                    KillTimer(hwnd, TIMER_SEARCH);
                    let search = ui(|u| u.search);
                    let mut buf = [0u16; 256];
                    let n = GetWindowTextW(search, buf.as_mut_ptr(), buf.len() as i32);
                    app::set_search(String::from_utf16_lossy(&buf[..n.max(0) as usize]));
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let id = wp & 0xFFFF;
            let code = (wp >> 16) & 0xFFFF;
            if id == ID_SEARCH {
                if code == EN_CHANGE as usize {
                    SetTimer(hwnd, TIMER_SEARCH, 200, None);
                }
                return 0;
            }
            command(id);
            0
        }
        WM_CTLCOLOREDIT => {
            let sk = crate::skin::cur();
            SetTextColor(wp as HDC, sk.search_text);
            SetBkColor(wp as HDC, sk.search_bg);
            brush(sk.search_bg) as LRESULT
        }
        app::WM_APP_ART => {
            ui(|u| InvalidateRect(u.display, null(), 0));
            crate::artpanel::refresh();
            crate::missing_view::refresh();
            0
        }
        crate::update::WM_APP_UPDATE => {
            crate::update::on_app(); // update: worker results
            0
        }
        crate::slsk::WM_APP_SLSK => {
            crate::slsk::on_app(wp); // slsk: client events
            0
        }
        WM_DEVICECHANGE => {
            crate::ripview::on_device_change(wp, lp); // ripview: disc inserted / removed
            1
        }
        crate::missing_view::WM_APP_MISSING => {
            crate::missing_view::on_worker();
            0
        }
        crate::importer::WM_APP_IMPORT => {
            crate::importer::on_done();
            0
        }
        app::WM_APP_SCAN_DONE => {
            app::on_scan_done();
            0
        }
        app::WM_APP_JOB => {
            crate::tools::on_job(wp);
            0
        }
        app::WM_APP_OPEN_DIALOG => {
            let name = OPEN_DIALOG.with(|d| d.borrow_mut().take()).unwrap_or_default();
            debug_open(&name);
            0
        }
        crate::smtc::WM_APP_SMTC => {
            crate::smtc::on_app(wp, lp); // smtc: flyout / media-key commands
            0
        }
        m if m != 0 && m == crate::taskbar::button_created_msg() => {
            crate::taskbar::on_button_created(hwnd, [ID_PREV, ID_PLAYPAUSE, ID_NEXT]); // smtc: thumbnail toolbar
            0
        }
        WM_HOTKEY => {
            match wp as i32 - HOTKEY0 {
                0 => app::play_pause(),
                1 => app::next(),
                2 => app::prev(),
                3 => app::stop(),
                _ => {}
            }
            ui(|u| InvalidateRect(u.transport, null(), 0));
            0
        }
        WM_APPCOMMAND => {
            let cmd = ((lp >> 16) & 0x0FFF) as u32;
            let handled = match cmd {
                14 | 46 | 47 => {
                    app::play_pause();
                    true
                }
                11 => {
                    app::next();
                    true
                }
                12 => {
                    app::prev();
                    true
                }
                13 => {
                    app::stop();
                    true
                }
                _ => false,
            };
            if handled {
                ui(|u| InvalidateRect(u.transport, null(), 0));
                1
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        WM_INITMENUPOPUP => {
            let m = wp as HMENU;
            if m == ui(|u| u.device_menu) {
                fill_device_menu(m);
            }
            // Our popups only (HIWORD = window menu): owner-drawn when dark.
            if (lp >> 16) & 0xFFFF == 0 {
                crate::dark::prepare_popup(m);
            }
            0
        }
        app::WM_APP_SCAN_PROGRESS => {
            app::on_scan_progress();
            0
        }
        app::WM_APP_RESCAN => {
            app::start_scan();
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lp as *mut MINMAXINFO);
            mmi.ptMinTrackSize = POINT { x: 760, y: 420 };
            0
        }
        WM_DESTROY => {
            let mut wpl: WINDOWPLACEMENT = zeroed();
            wpl.length = size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(hwnd, &mut wpl) != 0 {
                let r = wpl.rcNormalPosition;
                let max = wpl.showCmd == SW_SHOWMAXIMIZED as u32;
                app::update_settings(|s| {
                    s.window = Some([r.left, r.top, r.right, r.bottom]);
                    s.maximized = max;
                });
            }
            for i in 0..4 {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(hwnd, HOTKEY0 + i);
            }
            crate::gpu::shutdown(); // no Direct3D device is made from here on
            crate::smtc::shutdown(); // smtc: remove the media session
            crate::taskbar::shutdown(); // smtc:
            crate::artpanel::shutdown();
            crate::slsk::shutdown(); // slsk: end search, disconnect cleanly
            crate::ripview::shutdown(); // ripview: stop rips
            app::shutdown();
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Custom-frame and owner-drawn-menu messages of the main window.
unsafe fn frame_and_menu_msg(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_NCCALCSIZE => crate::frame::nccalcsize(hwnd, wp, lp),
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP => crate::frame::nc_mouse(hwnd, msg, wp),
        WM_NCACTIVATE => {
            crate::frame::set_active(wp != 0);
            None
        }
        WM_SETTEXT => {
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            ui(|u| InvalidateRect(u.menubar, null(), 0));
            Some(r)
        }
        WM_MEASUREITEM => crate::dark::measure_item(&mut *(lp as *mut MEASUREITEMSTRUCT)).then_some(1),
        WM_DRAWITEM => crate::dark::draw_item(&*(lp as *const DRAWITEMSTRUCT)).then_some(1),
        _ => None,
    }
}

fn command(id: usize) {
    match id {
        ID_EXIT => unsafe {
            DestroyWindow(ui(|u| u.main));
        },
        ID_ADD_FOLDER => add_folder_dialog(),
        ID_RESCAN => app::start_scan(),
        ID_NEW_PL => crate::sidebar::new_playlist(),
        ID_NEW_PL_SEL => crate::sidebar::new_playlist_from_selection(),
        ID_NEW_SMART => crate::sidebar::new_smart_playlist(),
        ID_NEW_FOLDER => crate::sidebar::new_folder(),
        ID_IMPORT_LIBRARY_XML => crate::tools::import_library_xml(),
        ID_SYNC => crate::tools::sync_folder(),
        ID_SYNC_IPOD => crate::tools::sync_ipod(),
        ID_RESTORE_IPOD => crate::tools::restore_ipod(),
        ID_EXPORT_LIBRARY_XML => crate::tools::export_library_xml(),
        ID_IMPORT_CD => crate::ripview::open(), // ripview: the import view replaces the dialog
        ID_SELECT_ALL => {
            let songs = ui(|u| u.songs);
            list::select_all(songs);
            unsafe { SetFocus(songs) };
        }
        ID_GET_INFO => {
            let ids = app::selected_ids();
            if ids.is_empty() {
                message_box("Select one or more songs first.");
            } else {
                crate::dialogs::info::open(&ids);
            }
        }
        ID_PREFS => crate::dialogs::prefs::open(),
        ID_EQ => crate::dialogs::eq::open(),
        ID_VIEW_SONGS => set_grid_visible(false),
        ID_VIEW_GRID => {
            if app::source() != app::Source::Library {
                app::set_source(app::Source::Library);
            }
            set_grid_visible(true);
            crate::grid::reload();
        }
        ID_VIEW_BROWSER => {
            set_browser_visible(!browser_visible());
            crate::browser::reload_panes();
            app::reload_view(false);
            crate::grid::reload();
        }
        ID_VIEW_COLUMNS => crate::actions::column_menu(),
        ID_UPNEXT => app::set_source(app::Source::UpNext),
        ID_UPNEXT_CLEAR => {
            app::up_next_clear();
            crate::sidebar::refresh();
        }
        ID_DEVICE_DEFAULT => app::select_device(None),
        id if (ID_DEVICE0..ID_DEVICE0 + 64).contains(&id) => {
            if let Some(name) = DEVICES.with(|d| d.borrow().get(id - ID_DEVICE0).cloned()) {
                app::select_device(Some(name));
            }
        }
        ID_DUPES => crate::tools::find_duplicates(),
        ID_DEAD => crate::tools::dead_tracks(),
        ID_LOUDNESS => crate::tools::analyze_loudness(),
        ID_ORGANIZE => crate::tools::organize(),
        ID_UNDO_ORGANIZE => crate::tools::undo_organize(),
        ID_MISSING => {
            app::set_source(app::Source::Missing);
            crate::missing_view::check(false);
        }
        ID_WATCH_FOLDERS => crate::dialogs::prefs::open(),
        ID_UNDO_IMPORT => crate::importer::undo_last(),
        ID_REVIEW_IMPORT => {
            let b = app::with(|a| a.db.import_batches(50).unwrap_or_default().into_iter().find(|b| b.review.is_some() && !b.undone)).flatten();
            match b {
                Some(b) => crate::dialogs::review::open(b.id),
                None => info("No imported songs are waiting for a tag review."),
            }
        }
        ID_PLAYPAUSE => app::play_pause(),
        ID_STOP => app::stop(),
        ID_NEXT => app::next(),
        ID_PREV => app::prev(),
        id if (ID_ORDER0..ID_ORDER0 + 5).contains(&id) => {
            let o = [
                PlaybackOrder::Default,
                PlaybackOrder::RepeatPlaylist,
                PlaybackOrder::RepeatTrack,
                PlaybackOrder::Random,
                PlaybackOrder::ShuffleTracks,
            ][id - ID_ORDER0];
            app::set_order(o);
            update_order_checks();
        }
        ID_SAC => {
            let on = app::toggle_stop_after_current();
            ui(|u| unsafe {
                CheckMenuItem(u.controls_menu, ID_SAC as u32, MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED });
            });
        }
        ID_UPDATE_CHECK => crate::update::check_now(), // update:
        ID_UPDATE_AUTO => {
            crate::update::toggle_auto(); // update:
            update_menu_checks();
        }
        ID_ABOUT => crate::about::open(), // about:
        id if (ID_SKIN0..ID_SKIN0 + crate::skin::Kind::ALL.len()).contains(&id) => set_skin(crate::skin::Kind::ALL[id - ID_SKIN0]),
        ID_VIEW_ALBUMFLOW => set_albumflow_visible(!albumflow_visible()),
        ID_VIEW_ART => set_art_visible(!ART_ON.with(|c| c.get())),
        ID_VIEW_MINI => crate::miniplayer::toggle(), // miniplayer:
        _ => {}
    }
    ui(|u| unsafe { InvalidateRect(u.transport, null(), 0) });
}

/// `--open-dialog NAME[,NAME..]` (debug/screenshots): open dialogs or views.
fn debug_open(names: &str) {
    for name in names.split(',') {
        debug_open_one(name.trim());
    }
}

fn debug_open_one(name: &str) {
    let songs = ui(|u| u.songs);
    let n = app::with(|a| a.ids.len()).unwrap_or(0);
    match name {
        "hover" => {
            // Screenshots of hover states without moving the mouse.
            TRANSPORT_HOT.with(|c| c.set(Some(1)));
            MENU_HOT.with(|c| c.set(Some(2)));
            ui(|u| unsafe {
                InvalidateRect(u.transport, null(), 0);
                InvalidateRect(u.menubar, null(), 0);
            });
        }
        "demo" if n > 3 => {
            // A selected row plus a now-playing track (display only, silent).
            list::select_rows(songs, &[3]);
            app::demo_now_playing(1);
            refresh_title();
            unsafe { SetFocus(songs) };
            ui(|u| unsafe { RedrawWindow(u.main, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) });
        }
        "smart" => crate::dialogs::smart::demo(),
        "info" if n > 0 => {
            list::select_rows(songs, &[0]);
            crate::dialogs::info::open(&app::selected_ids());
        }
        "info-batch" if n > 0 => {
            list::select_rows(songs, &(0..n.min(5)).collect::<Vec<_>>());
            crate::dialogs::info::open(&app::selected_ids());
        }
        "eq" => crate::dialogs::eq::open(),
        "prefs" => crate::dialogs::prefs::open(),
        "mini" => crate::miniplayer::toggle(),
        // "skin:NAME" switches the skin live; "skin-after:MS:NAME" does it
        // MS ms later (put it before a modal dialog such as "prefs").
        n if n.starts_with("skin:") => {
            if let Some(k) = crate::skin::Kind::parse(&n[5..]) {
                set_skin(k);
            }
        }
        n if n.starts_with("skin-after:") => {
            if let Some((ms, k)) = n[11..].split_once(':').and_then(|(ms, k)| Some((ms.parse::<u32>().ok()?, crate::skin::Kind::parse(k)?))) {
                SKIN_DEBUG.with(|c| c.set(Some(k)));
                unsafe { SetTimer(ui(|u| u.main), TIMER_SKIN_DEBUG, ms, None) };
            }
        }
        "max" => unsafe {
            ShowWindow(ui(|u| u.main), SW_MAXIMIZE);
        },
        "albumflow" | "coverflow" => set_albumflow_visible(true),
        // "width:W" resizes the window to W (96-dpi px) wide.
        n if n.starts_with("width:") => {
            if let Ok(wd) = n[6..].parse::<f32>() {
                let main = ui(|u| u.main);
                let mut r: RECT = unsafe { zeroed() };
                unsafe {
                    GetWindowRect(main, &mut r);
                    SetWindowPos(main, null_mut(), 0, 0, px(wd), r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
                }
            }
        }
        // "playing:N" fakes row N as now playing (display only, silent).
        n if n.starts_with("playing:") => {
            if let Ok(r) = n[8..].parse::<usize>() {
                app::demo_now_playing(r);
                refresh_title();
                ui(|u| unsafe { RedrawWindow(u.main, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) });
            }
        }
        // "menu:N" opens menu-bar menu N (blocks; put it last).
        n if n.starts_with("menu:") => {
            if let Ok(i) = n[5..].parse::<usize>() {
                open_menu(i);
            }
        }
        // "ctx" opens the song context menu (blocks; put it last).
        "ctx" => {
            let mut pt = POINT { x: px(420.0), y: px(260.0) };
            unsafe { ClientToScreen(songs, &mut pt) };
            app::on_context(ListKind::Songs, pt.x, pt.y);
        }
        "browser" => {
            set_grid_visible(false);
            if !browser_visible() {
                command(ID_VIEW_BROWSER);
            }
        }
        "grid" => {
            if browser_visible() {
                command(ID_VIEW_BROWSER);
            }
            command(ID_VIEW_GRID);
        }
        "songs" => {
            if browser_visible() {
                command(ID_VIEW_BROWSER);
            }
            set_grid_visible(false);
        }
        "rip" => crate::ripview::open(), // ripview:
        "rip-dialog" => crate::dialogs::rip::open(), // ripview: the old dialog (until removed)
        n if n.starts_with("ripview") => crate::ripview::debug(n), // ripview:
        "missing" => app::set_source(app::Source::Missing),
        "missing-check" => crate::missing_view::check(false),
        n if n.starts_with("slsk") => crate::slsk::debug(n), // slsk:
        "wish-demo" => crate::slsk::wish::start_demo(), // wish: wishlist demo (mock only)
        n if n.starts_with("update") => crate::update::debug(n), // update: panel states
        n if n.starts_with("about") => crate::about::debug(n), // about:
        n if n.starts_with("missing-expand:") => crate::missing_view::demo_expand(n[15..].parse().unwrap_or(1)),
        "toast" => crate::importer::demo_toast(),
        // toastfx: hold the popup animation at a fixed progress (screenshots).
        n if n.starts_with("toast-freeze:") => crate::toastfx::freeze(n[13..].parse().ok()),
        "toast-hide" => {
            crate::toast::hide();
            crate::slsk::hide_notify();
        }
        "missing-gaps" => crate::missing_view::demo_gaps(),
        "acquire-demo" => crate::missing_view::register_demo_provider(),
        "review" => command(ID_REVIEW_IMPORT),
        // "grid-open:N" opens album N's gatefold in the album grid.
        n if n.starts_with("grid-open:") => unsafe {
            PostMessageW(ui(|u| u.grid), crate::grid::WM_GRID_DEBUG, 1, n[10..].parse().unwrap_or(0));
        },
        n if n.starts_with("rip-dialog:") => {
            // ripview: the old dialog; "rip-dialog:DRIVE" reads DRIVE (or "demo") right
            // away; LIME_RIP_AUTO_IMPORT=DIR also imports into DIR once looked up.
            crate::dialogs::rip::open_auto(Some(&n[11..]), std::env::var("LIME_RIP_AUTO_IMPORT").ok());
        }
        n if n.starts_with("rip:") => crate::ripview::debug(n), // ripview: show DRIVE (or "demo")
        "prompt" => {
            let _ = crate::dialogs::prompt::ask("New Playlist", "Name:", "untitled playlist");
        }
        n if n.starts_with("sync:") => crate::dialogs::sync::open_path(std::path::Path::new(&n[5..])),
        _ => {}
    }
}

/// update: sync Help ▸ Automatically Check for Updates with the setting.
pub fn update_menu_checks() {
    let on = crate::update::auto_on();
    ui(|u| unsafe { CheckMenuItem(u.menus[5], ID_UPDATE_AUTO as u32, MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }) });
}

fn refresh_title() {
    let title = match app::now_playing() {
        // update: "Lime (alpha)" while a pre-release
        Some(np) if !np.row.artist.is_empty() => format!("{} - {} \u{b7} {}", np.row.artist, np.row.title, crate::update::app_title()),
        Some(np) => format!("{} \u{b7} {}", np.row.title, crate::update::app_title()),
        None => crate::update::app_title(),
    };
    let t = w(&title);
    ui(|u| unsafe { SetWindowTextW(u.main, t.as_ptr()) });
}

/// Pick from a short list via a popup menu at the cursor.
pub fn choose(items: &[String]) -> Option<usize> {
    unsafe {
        let m = CreatePopupMenu();
        for (i, s) in items.iter().enumerate() {
            let t = w(s);
            AppendMenuW(m, MF_STRING, i + 1, t.as_ptr());
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD, pt.x, pt.y, 0, ui(|u| u.main), null()) as usize;
        DestroyMenu(m);
        cmd.checked_sub(1)
    }
}

/// Folder picker.
pub fn pick_folder(title: &str) -> Option<String> {
    unsafe {
        let title = w(title);
        let mut bi: BROWSEINFOW = zeroed();
        bi.hwndOwner = ui(|u| u.main);
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = 0x0001 | 0x0040; // BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0;
        windows_sys::Win32::System::Com::CoTaskMemFree(pidl as *const c_void);
        if !ok {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

fn add_folder_dialog() {
    unsafe {
        let title = w("Choose a folder with music to add to your library");
        let mut bi: BROWSEINFOW = zeroed();
        bi.hwndOwner = ui(|u| u.main);
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = 0x0001 | 0x0040; // BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return;
        }
        let mut buf = [0u16; 1024];
        if SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0 {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            app::add_folder(&String::from_utf16_lossy(&buf[..n]));
        }
        windows_sys::Win32::System::Com::CoTaskMemFree(pidl as *const c_void);
    }
}

// ----------------------------------------------------------- transport ---

/// Three round buttons: previous, play/pause (larger), next, with a margin
/// of `glow()` around them for bezels, shadows and glows.
fn transport_width(h: i32) -> i32 {
    let m = glow();
    let big = h - m * 2;
    let small = big * 3 / 4;
    m * 2 + small * 2 + big + btn_gap() * 2
}

fn transport_rects(r: &RECT) -> [RECT; 3] {
    let m = glow();
    let big = r.bottom - r.top - m * 2;
    let small = big * 3 / 4;
    let gap = btn_gap();
    let (x0, top) = (r.left + m, r.top + m);
    let ys = top + (big - small) / 2;
    [
        RECT { left: x0, top: ys, right: x0 + small, bottom: ys + small },
        RECT { left: x0 + small + gap, top, right: x0 + small + gap + big, bottom: top + big },
        RECT { left: x0 + small + gap + big + gap, top: ys, right: x0 + small * 2 + gap * 2 + big, bottom: ys + small },
    ]
}

/// Paint the main window's skin backdrop behind a child so it blends in.
pub(crate) unsafe fn chrome_behind(hwnd: HWND, dc: HDC, cr: &RECT) {
    let main = ui(|u| u.main);
    let mut pt = POINT { x: 0, y: 0 };
    MapWindowPoints(hwnd, main, &mut pt, 1);
    crate::skin::cur().backdrop(dc, pt.x, pt.y, cr.right, cr.bottom);
}

unsafe extern "system" fn transport_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let hit = |lp: LPARAM| {
        let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
        let mut cr: RECT = zeroed();
        GetClientRect(hwnd, &mut cr);
        transport_rects(&cr).iter().position(|r| {
            // Round hit area.
            let (cx, cy, rad) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2, (r.right - r.left) / 2);
            (x - cx) * (x - cx) + (y - cy) * (y - cy) <= rad * rad
        })
    };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            use crate::skin::{BtnState, Glyph};
            let sk = crate::skin::cur();
            let playing = app::is_playing();
            let hot = TRANSPORT_HOT.with(|h| h.get());
            let down = TRANSPORT_DOWN.with(|h| h.get());
            chrome_paint(hwnd, |dc, cr| {
                chrome_behind(hwnd, dc, &cr);
                let g = crate::gfx::G::new(dc);
                for (i, r) in transport_rects(&cr).iter().enumerate() {
                    let st = if down == Some(i) && hot == Some(i) {
                        BtnState::Down
                    } else if hot == Some(i) && down.is_none() {
                        BtnState::Hot
                    } else {
                        BtnState::Normal
                    };
                    let glyph = match i {
                        0 => Glyph::Prev,
                        1 if playing => Glyph::Pause,
                        1 => Glyph::Play,
                        _ => Glyph::Next,
                    };
                    sk.button(&g, r.left as f32, r.top as f32, (r.right - r.left) as f32, glyph, st, i == 1);
                }
            });
            0
        }
        WM_MOUSEMOVE => {
            let h = hit(lp);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if TRANSPORT_HOT.with(|c| c.replace(h)) != h {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            TRANSPORT_HOT.with(|c| c.set(None));
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetCapture(hwnd);
            TRANSPORT_DOWN.with(|c| c.set(hit(lp)));
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let down = TRANSPORT_DOWN.with(|c| c.replace(None));
            if down.is_some() && down == hit(lp) {
                match down {
                    Some(0) => app::prev(),
                    Some(1) => app::play_pause(),
                    _ => app::next(),
                }
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ------------------------------------------------------ now-playing display ---

pub(crate) fn subtitle(np: &app::NowPlaying) -> String {
    match (np.row.artist.is_empty(), np.row.album.is_empty()) {
        (false, false) => format!("{} \u{b7} {}", np.row.artist, np.row.album),
        (false, true) => np.row.artist.clone(),
        (true, false) => np.row.album.clone(),
        _ => String::new(),
    }
}

unsafe extern "system" fn display_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    // The LCD panel (lcd.rs).
    if msg == WM_PAINT {
        buffered_paint(hwnd, |dc, cr| crate::lcd::paint(hwnd, dc, cr));
        return 0;
    }
    if let Some(r) = crate::lcd::handle(hwnd, msg, wp, lp) {
        return r;
    }
    match msg {
        WM_ERASEBKGND => 1,
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------------------------------------------------------- volume ---

const VOL_PAD: f32 = 16.0;

unsafe extern "system" fn volume_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let set_from_x = |x: i32| {
        let mut r: RECT = zeroed();
        GetClientRect(hwnd, &mut r);
        let (l, rr) = (px(VOL_PAD), r.right - px(VOL_PAD));
        let v = ((x - l) as f32 / (rr - l).max(1) as f32).clamp(0.0, 1.0);
        VOLUME.with(|c| c.set(v));
        app::set_volume(v);
        InvalidateRect(hwnd, null(), 0);
    };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let sk = crate::skin::cur();
            let v = VOLUME.with(|c| c.get());
            chrome_paint(hwnd, |dc, r| {
                chrome_behind(hwnd, dc, &r);
                let g = crate::gfx::G::new(dc);
                let k = px(1.0) as f32;
                let (l, rr) = (px(VOL_PAD) as f32, (r.right - px(VOL_PAD)) as f32);
                let cy = r.bottom as f32 / 2.0;
                // Speaker marks at both ends (embossed like the chrome text).
                let spk = |x: f32, s_: f32, c: u32| {
                    g.rrect_a(x, cy - 2.0 * k * s_, 3.0 * k * s_, 4.0 * k * s_, 0.5, crate::gfx::Fill::A(c), None);
                    g.poly_a(&[(x + 2.0 * k * s_, cy - 2.0 * k * s_), (x + 6.0 * k * s_, cy - 5.0 * k * s_), (x + 6.0 * k * s_, cy + 5.0 * k * s_), (x + 2.0 * k * s_, cy + 2.0 * k * s_)], c);
                };
                let ink = crate::gfx::argb(sk.chrome_glyph);
                for (x, s_) in [(1.0, 0.8), (r.right as f32 - 9.0 * k, 1.1)] {
                    if let Some(e) = sk.chrome_emboss {
                        g.translate(0.0, 1.0);
                        spk(x, s_, e);
                        g.translate(0.0, -1.0);
                    }
                    spk(x, s_, ink);
                }
                let th = 5.0 * k;
                sk.track(&g, l, cy - th / 2.0, rr - l, th, Some(v), 13.0 * k);
            });
            0
        }
        WM_LBUTTONDOWN => {
            SetCapture(hwnd);
            set_from_x((lp & 0xFFFF) as i16 as i32);
            0
        }
        WM_MOUSEMOVE if wp & 1 != 0 => {
            set_from_x((lp & 0xFFFF) as i16 as i32);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let mut r: RECT = zeroed();
            GetClientRect(hwnd, &mut r);
            let v = (VOLUME.with(|c| c.get()) + delta * 0.05).clamp(0.0, 1.0);
            let (l, rr) = (px(VOL_PAD), r.right - px(VOL_PAD));
            set_from_x(l + ((rr - l) as f32 * v) as i32);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------------------------------------------------------- status ---

unsafe extern "system" fn status_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let sk = crate::skin::cur();
            let font = ui(|u| u.font);
            let s = app::status_text();
            chrome_paint(hwnd, |dc, cr| {
                chrome_behind(hwnd, dc, &cr);
                // status: "Update available" badge at the right.
                let right = crate::status::paint_status(dc, &cr);
                // Keep the text centred in the window when a badge is shown.
                let inset = (cr.right - right).max(px(10.0));
                let mut r = RECT { left: inset, top: 2, right: cr.right - inset, bottom: cr.bottom };
                chrome_text(dc, &s, &mut r, sk.status_text, font, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            });
            0
        }
        // status: the update badge is clickable.
        WM_LBUTTONUP => {
            crate::status::status_click((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            0
        }
        WM_SETCURSOR => {
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            ScreenToClient(hwnd, &mut pt);
            if crate::status::over_badge(pt.x, pt.y) {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ------------------------------------------------------------------ icon ---

/// Lime app icon (glossy lime slice / disc, see `icon.rs`) at `size` px,
/// from the executable's resources (Windows picks the closest of the
/// stored sizes and scales it).
fn make_icon(size: i32) -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(null());
        LoadImageW(hinst, 1 as windows_sys::core::PCWSTR, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as HICON
    }
}
