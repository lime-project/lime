//! The Soulseek view window: agreement page, sign-in page, and the main
//! screen with Search / Transfers / Uploads tabs. Custom painted with
//! buffered paint (no flicker); the results list is virtual (only the
//! visible rows are drawn, rows are found by binary search on their tops).

use super::draw::{self, Pill};
use super::model::{self, Sort};
use super::{config, conn, with, Page, RowRef, St, Tab};
use crate::gfx::{Fill, G};
use crate::skin::{self, Font};
use crate::win::{self, buffered_paint, px, ui, w};
use lime_slsk::DownloadState;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ID_SEARCH: usize = 901;
const ID_USER: usize = 902;
const ID_PASS: usize = 903;
/// Enter pressed in one of our edits (`wparam` = control id).
const WM_SLSK_ENTER: u32 = WM_USER + 71;

const GROUP_H: f32 = 46.0;
/// Single-line rows: the song list's row height.
const FILE_H: f32 = 19.0;
/// A row of the files view.
const FLAT_H: f32 = 40.0;
const JOB_H: f32 = 58.0;
/// The "Covers" line of an expanded album.
const COVERS_H: f32 = 24.0;
const TFILE_H: f32 = 19.0;
/// Repaints the animating download pills (~30 fps while any is visible).
const DL_TIMER: usize = 7731;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Agree,
    Enable,
    Remember,
    Login,
    Connect,
    Disconnect,
    Prefs,
    Tab(Tab),
    DoSearch,
    History,
    Lossless,
    Bitrate,
    Quality,
    FreeSlot,
    Queue,
    Complete,
    Sort(Sort),
    ClearWanted,
    RowDownload(usize),
    /// Files view: the row's Download button.
    FileDownload(usize),
    DownloadSelected,
    ClearFinished,
    OpenDownloads,
    JobCancel(usize),
    JobRetry(usize),
    JobOpen(usize),
    JobImport(usize),
    BrowseBack,
    BrowseUp,
    BrowseDlSel,
    BrowseDlFolder,
    BrowseRetry,
    /// Albums view "Covers" line: ask the user for the folder listing.
    CoversLoad(usize),
    /// Albums view: tick a cover candidate (album, file index).
    CoverTick(usize, usize),
    /// Albums view: preview a cover candidate (album, file index).
    CoverPreview(usize, usize),
    /// Files view: preview the cover row.
    FlatPreview(usize),
    /// Browse view: preview the picture row.
    BrowsePreview(usize),
    /// Transfers: "Choose…" (the cover picker for the job).
    JobChooseCover(usize),
    PickerClose,
    /// Picker: preview candidate k.
    PickerFocus(usize),
    PickerUse,
    /// Picker: the "hidden for safety" note (hover explains).
    PickerHidden,
    /// Transfers: a rejected file's actions (job, file).
    FileKeep(usize, usize),
    FileDelete(usize, usize),
    FileFindOther(usize, usize),
    FileDetails(usize, usize),
}

// ------------------------------------------------------------- creation --

pub fn register() {
    let n: &'static [u16] = Box::leak(w(super::CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(proc_),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()) },
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: n.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
}

pub fn create_window(main: HWND) -> HWND {
    let c = w(super::CLASS);
    unsafe { CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | WS_VSCROLL | WS_CLIPCHILDREN | WS_TABSTOP, 0, 0, 10, 10, main, 815 as HMENU, null_mut(), null()) }
}

pub fn create_children(h: HWND) {
    let mk = |id: usize, extra: u32| unsafe {
        let c = w("EDIT");
        let e = CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32 | extra, 0, 0, 10, 10, h, id as HMENU, null_mut(), null());
        SendMessageW(e, WM_SETFONT, skin::font(Font::Normal) as WPARAM, 1);
        SetWindowSubclass(e, Some(edit_subclass), id, 0);
        e
    };
    let search = mk(ID_SEARCH, 0);
    let user = mk(ID_USER, 0);
    let pass = mk(ID_PASS, ES_PASSWORD as u32);
    unsafe {
        let cue = w("Search the Soulseek network (artist, album\u{2026})");
        SendMessageW(search, 0x1501, 1, cue.as_ptr() as LPARAM);
        let cue = w("Username");
        SendMessageW(user, 0x1501, 1, cue.as_ptr() as LPARAM);
        let cue = w("Password");
        SendMessageW(pass, 0x1501, 1, cue.as_ptr() as LPARAM);
    }
    let name = with(|s| s.cfg.username.clone()).unwrap_or_default();
    set_text(user, &name);
    with(|s| {
        s.edit_search = search;
        s.edit_user = user;
        s.edit_pass = pass;
    });
}

fn set_text(h: HWND, t: &str) {
    let s = w(t);
    unsafe { SetWindowTextW(h, s.as_ptr()) };
}

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut b = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32);
        String::from_utf16_lossy(&b[..got.max(0) as usize])
    }
}

pub fn set_search_text(q: &str) {
    if let Some(e) = with(|s| s.edit_search) {
        if get_text(e) != q {
            set_text(e, q);
        }
    }
}

pub fn demo_login_form() {
    if let Some((u, p)) = with(|s| (s.edit_user, s.edit_pass)) {
        set_text(u, "lime_tester");
        set_text(p, "mock-password");
    }
    super::refresh();
}

unsafe extern "system" fn edit_subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN if wp == 0x0D => {
            PostMessageW(GetParent(h), WM_SLSK_ENTER, id, 0);
            0
        }
        WM_KEYDOWN if wp == 0x09 && (id == ID_USER || id == ID_PASS) => {
            let other = with(|s| if id == ID_USER { s.edit_pass } else { s.edit_user }).unwrap_or(null_mut());
            SetFocus(other);
            0
        }
        // No beep for Enter / Tab.
        WM_CHAR if wp == 0x0D || wp == 0x09 => 0,
        _ => DefSubclassProc(h, msg, wp, lp),
    }
}

// --------------------------------------------------------------- layout --

pub(super) fn margin() -> i32 {
    px(18.0)
}

/// Fixed header height of the current page/tab (client coordinates).
pub(super) fn head_h(s: &St) -> i32 {
    match s.page() {
        Page::Main => match s.tab {
            Tab::Search => px(150.0) + if s.wanted.is_empty() { 0 } else { px(24.0) },
            Tab::Browse => px(146.0),
            _ => px(116.0),
        },
        _ => 0,
    }
}

/// Search field rectangle (client coordinates).
fn search_field(cw: i32) -> RECT {
    let m = margin();
    let fw = ((cw - 2 * m) as f32 * 0.46).clamp(px(240.0) as f32, px(560.0) as f32) as i32;
    RECT { left: m, top: px(84.0), right: m + fw, bottom: px(84.0) + px(26.0) }
}

fn login_fields() -> (RECT, RECT) {
    let x = margin() + px(96.0);
    let user = RECT { left: x, top: px(168.0), right: x + px(260.0), bottom: px(168.0) + px(26.0) };
    let pass = RECT { left: x, top: px(204.0), right: x + px(260.0), bottom: px(204.0) + px(26.0) };
    (user, pass)
}

/// Show/position the edits for the current page.
pub fn sync_children() {
    let Some((h, es, eu, ep, page, tab)) = with(|s| (s.hwnd, s.edit_search, s.edit_user, s.edit_pass, s.page(), s.tab)) else { return };
    if h.is_null() {
        return;
    }
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    let inset = |r: RECT, left: i32| (r.left + left, r.top + px(5.0), r.right - r.left - left - px(8.0), r.bottom - r.top - px(9.0));
    unsafe {
        let show_search = page == Page::Main && tab == Tab::Search;
        if show_search {
            let (x, y, ww, hh) = inset(search_field(cr.right), px(28.0));
            SetWindowPos(es, null_mut(), x, y, ww, hh, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        ShowWindow(es, if show_search { SW_SHOWNA } else { SW_HIDE });
        let show_login = page == Page::Login;
        if show_login {
            let (ru, rp) = login_fields();
            let (x, y, ww, hh) = inset(ru, px(9.0));
            SetWindowPos(eu, null_mut(), x, y, ww, hh, SWP_NOZORDER | SWP_NOACTIVATE);
            let (x, y, ww, hh) = inset(rp, px(9.0));
            SetWindowPos(ep, null_mut(), x, y, ww, hh, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        for e in [eu, ep] {
            ShowWindow(e, if show_login { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

/// Recompute the results rows (groups + expanded files).
pub fn layout_rows() {
    with(layout_rows_in);
}

pub fn layout_rows_in(s: &mut St) {
    s.rows.clear();
    s.row_y.clear();
    let mut y = 0;
    if !s.albums_mode() {
        for i in 0..s.files.len() {
            s.rows.push(RowRef::Flat(i));
            s.row_y.push(y);
            y += px(FLAT_H);
        }
        s.row_y.push(y);
        return;
    }
    let covers = s.cfg.cover_mode() != config::CoverMode::Never;
    let mut rows = Vec::new();
    for (i, c) in s.cands.iter().enumerate() {
        rows.push((RowRef::Group(i), px(GROUP_H)));
        if s.expanded.contains(&c.key()) {
            // Pictures never show as plain files: safe ones on the
            // "Covers" line, unsafe ones not at all.
            for (k, f) in c.c.files.iter().enumerate() {
                if !is_picture_row(f) {
                    rows.push((RowRef::File(i, k), px(FILE_H)));
                }
            }
            if covers {
                rows.push((RowRef::CoversHead(i), px(COVERS_H)));
                for f in super::choices_in(s, &c.c.user, &c.c.dir).candidates {
                    if let Some(k) = c.c.files.iter().position(|x| x.path == f.path) {
                        rows.push((RowRef::Cover(i, k), px(FILE_H)));
                    }
                }
            }
        }
    }
    for (r, h) in rows {
        s.rows.push(r);
        s.row_y.push(y);
        y += h;
    }
    s.row_y.push(y);
}

/// A picture (safe or not) or a name hiding something: never a plain file
/// row of the albums view.
fn is_picture_row(f: &lime_slsk::FileEntry) -> bool {
    lime_slsk::cover::looks_like_picture(f.file_name()) || f.file_name().chars().any(lime_slsk::cover::is_spoofing_char)
}

fn rows_top(s: &St) -> i32 {
    head_h(s) + px(4.0)
}

/// Key of the group (or file, in the files view) at the top of the
/// visible list, to keep it in place while results stream in.
pub fn top_key(s: &St) -> Option<(String, String)> {
    let r = row_index_at(s, s.scroll[0])?;
    match s.rows[r] {
        RowRef::Group(i) | RowRef::File(i, _) | RowRef::CoversHead(i) | RowRef::Cover(i, _) => s.cands.get(i).map(|c| c.key()),
        RowRef::Flat(i) => s.files.get(i).map(|f| f.key()),
    }
}

pub fn scroll_to_key(s: &mut St, key: &(String, String)) {
    let row = if s.albums_mode() {
        s.cands.iter().position(|c| &c.key() == key).and_then(|ci| s.rows.iter().position(|r| *r == RowRef::Group(ci)))
    } else {
        s.files.iter().position(|f| &f.key() == key).and_then(|i| s.rows.iter().position(|r| *r == RowRef::Flat(i)))
    };
    if let Some(r) = row {
        s.scroll[0] = s.row_y[r];
    }
}

/// Row at content offset `y` (relative to the first row).
fn row_index_at(s: &St, y: i32) -> Option<usize> {
    if s.rows.is_empty() || y < 0 || y >= *s.row_y.last()? {
        return None;
    }
    let i = s.row_y.partition_point(|&t| t <= y);
    Some(i.saturating_sub(1).min(s.rows.len() - 1))
}

// ---------------------------------------------------------------- paint --

unsafe fn para(dc: HDC, t: &str, x: i32, y: i32, wd: i32, color: COLORREF, font: Font) -> i32 {
    let mut m = RECT { left: x, top: y, right: x + wd, bottom: y };
    let tt: Vec<u16> = t.encode_utf16().collect();
    SelectObject(dc, skin::font(font) as HGDIOBJ);
    DrawTextW(dc, tt.as_ptr(), tt.len() as i32, &mut m, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    let mut r = RECT { left: x, top: y, right: x + wd, bottom: m.bottom };
    win::text(dc, t, &mut r, color, skin::font(font), DT_LEFT | DT_WORDBREAK);
    m.bottom - y
}

pub(super) unsafe fn line(dc: HDC, t: &str, l: i32, top: i32, r: i32, bottom: i32, color: COLORREF, font: Font, flags: u32) {
    let mut rr = RECT { left: l, top, right: r, bottom };
    win::text(dc, t, &mut rr, color, skin::font(font), flags | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
}

fn status_color(st: &conn::Status) -> COLORREF {
    let sk = skin::cur();
    match st {
        conn::Status::Connected { .. } => sk.accent,
        conn::Status::Connecting | conn::Status::Waiting { .. } => win::rgb(0xF2, 0xB8, 0x2E),
        conn::Status::Error(_) => win::rgb(0xF0, 0x4A, 0x3A),
        conn::Status::Disconnected => skin::mix(sk.list_bg, sk.row_text, 0.35),
    }
}

/// A result / transfer row's background: the song list's stripes, hover
/// and selection (so Soulseek rows look like every other list in Lime).
unsafe fn row_bg(dc: HDC, r: RECT, odd: bool, sel: bool, hot: bool) {
    skin::cur().row_bg(dc, &r, odd, sel, true, hot);
}

/// Text colours on a row: (primary, secondary) - white on the selection.
fn row_ink(sel: bool) -> (COLORREF, COLORREF) {
    let sk = skin::cur();
    if sel {
        (sk.sel_text, skin::mix(sk.sel_text, draw::black(), 0.2))
    } else {
        (sk.row_text, sk.dim)
    }
}

/// Keep the view's scrollbar in the skin's theme (dark in Midnight).
unsafe fn theme_scrollbar(h: HWND) {
    thread_local! {
        static THEMED: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    }
    let sk = skin::cur();
    let want = sk.scroll_theme();
    if THEMED.with(|t| t.get()) == Some(want) {
        return;
    }
    THEMED.with(|t| t.set(Some(want)));
    crate::dark::allow_dark(h, true);
    let t = w(want);
    windows_sys::Win32::UI::Controls::SetWindowTheme(h, t.as_ptr(), null());
}

/// Rounded input field behind an edit control.
unsafe fn field(g: &G, r: RECT, focused: bool) {
    let sk = skin::cur();
    g.rrect(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, px(6.0) as f32, Fill::Solid(sk.field_bg), Some(if focused { sk.accent } else { skin::mix(sk.list_bg, sk.row_text, 0.28) }));
}

pub(super) struct Ctx {
    hits: Vec<(RECT, Hit, bool)>,
    hover: Option<Hit>,
    scroll: i32,
}

impl Ctx {
    /// A header (fixed) hit.
    pub(super) fn fixed(&mut self, r: RECT, h: Hit) {
        self.hits.push((r, h, true));
    }
    /// A content hit drawn at client `r` (stored in content coordinates).
    pub(super) fn content(&mut self, r: RECT, h: Hit) {
        self.hits.push((RECT { top: r.top + self.scroll, bottom: r.bottom + self.scroll, ..r }, h, false));
    }
    pub(super) fn hot(&self, h: Hit) -> bool {
        self.hover == Some(h)
    }
    /// The last registered hit, unscrolled (to re-register it as fixed).
    pub(super) fn take_last(&mut self) -> Option<(RECT, Hit)> {
        let (r, h, _) = self.hits.pop()?;
        Some((RECT { top: r.top - self.scroll, bottom: r.bottom - self.scroll, ..r }, h))
    }
}

unsafe fn paint(h: HWND) {
    theme_scrollbar(h);
    let sk = skin::cur();
    let focus = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus();
    buffered_paint(h, |dc, cr| {
        win::fill(dc, &cr, sk.list_bg);
        with(|s| {
            let g = G::new(dc);
            let page = s.page();
            let mut cx = Ctx { hits: Vec::new(), hover: s.hover, scroll: s.scroll() };
            s.dl_anim.clear();
            s.dl_tip = None;
            match page {
                Page::Agreement => paint_agreement(dc, &g, &cr, s, &mut cx),
                Page::Login => paint_login(dc, &g, &cr, s, &mut cx, focus),
                Page::Main => {
                    match s.tab {
                        Tab::Search => paint_results(dc, &g, &cr, s, &mut cx),
                        Tab::Transfers => paint_transfers(dc, &g, &cr, s, &mut cx),
                        Tab::Uploads => paint_uploads(dc, &g, &cr, s, &mut cx),
                        Tab::Browse => super::browse::paint_body(dc, &g, &cr, s, &mut cx),
                    }
                    paint_header(dc, &g, &cr, s, &mut cx, focus);
                    paint_picker(dc, &g, &cr, s, cx.hover);
                    // The hovered progress pill's facts.
                    if let Some((at, t)) = s.dl_tip.take().filter(|(_, t)| !t.is_empty()) {
                        draw::tip(dc, &g, &cr, at, &t);
                    }
                    if cx.hover == Some(Hit::PickerHidden) {
                        let at = s.picker_hits.iter().find(|(_, h)| *h == Hit::PickerHidden).map(|(r, _)| *r).or_else(|| {
                            cx.hits.iter().find(|(_, h, fixed)| *h == Hit::PickerHidden && !fixed).map(|(r, _, _)| RECT { top: r.top - cx.scroll, bottom: r.bottom - cx.scroll, ..*r })
                        });
                        if let Some(at) = at {
                            paint_hidden_tip(dc, &g, &cr, at);
                        }
                    }
                }
            }
            drop(g);
            s.hits = cx.hits;
        });
    });
    // Pills that animate (sheen, morph, done pulse): ~30 fps on their own
    // rects only; the timer stops itself once nothing visible animates.
    if with(|s| !s.dl_anim.is_empty()).unwrap_or(false) {
        SetTimer(h, DL_TIMER, 33, None);
    }
    update_scrollbar(h);
}

/// Title, status light, Connect/Disconnect, Preferences, tabs (+ the
/// search row and filter chips on the Search tab).
unsafe fn paint_header(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx, focus: HWND) {
    let sk = skin::cur();
    let m = margin();
    let hh = head_h(s);
    g.rect(0.0, 0.0, cr.right as f32, hh as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.06), sk.list_bg));
    g.rect(0.0, (hh - 1) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.6)));
    // Title + status.
    line(dc, "Soulseek", m, px(8.0), m + px(120.0), px(38.0), sk.accent, Font::Big, DT_LEFT);
    let tw = draw::measure(dc, "Soulseek", Font::Big);
    let st = conn::status();
    let lx = m + tw + px(20.0);
    draw::light(g, lx as f32, px(23.0) as f32, status_color(&st));
    // Buttons right.
    let mut x = cr.right - m;
    let mut right_btn = |label: &str, hit: Hit, kind: Pill, cx: &mut Ctx| {
        let bw = draw::pill_w(dc, label);
        x -= bw;
        let r = draw::pill(dc, g, x, px(12.0), label, kind, cx.hot(hit));
        cx.fixed(r, hit);
        x -= px(6.0);
    };
    right_btn("Preferences\u{2026}", Hit::Prefs, Pill::Normal, cx);
    match st {
        conn::Status::Disconnected | conn::Status::Error(_) => right_btn("Connect", Hit::Connect, Pill::Primary, cx),
        _ => right_btn("Disconnect", Hit::Disconnect, Pill::Normal, cx),
    }
    line(dc, &st.text(), lx + px(12.0), px(12.0), x - px(10.0), px(34.0), skin::mix(sk.row_text, sk.list_bg, 0.15), Font::Normal, DT_LEFT);
    // Tabs.
    let mut tx = m;
    let ty = px(50.0);
    for t in s.tabs() {
        let label = match t {
            Tab::Search => "Search".to_string(),
            Tab::Transfers => {
                let n = s.jobs.iter().filter(|j| !j.finished()).count();
                if n > 0 {
                    format!("Transfers ({n})")
                } else {
                    "Transfers".into()
                }
            }
            Tab::Uploads => {
                let n = s.uploads.iter().filter(|u| !u.state.is_terminal()).count();
                if n > 0 {
                    format!("Uploads ({n})")
                } else {
                    "Uploads".into()
                }
            }
            Tab::Browse => format!("Browse: {}", s.browse.as_ref().map(|b| b.user.as_str()).unwrap_or("")),
        };
        let tw = draw::measure(dc, &label, Font::Bold) + px(20.0);
        let on = s.tab == t;
        let hot = cx.hot(Hit::Tab(t));
        let r = RECT { left: tx, top: ty, right: tx + tw, bottom: ty + px(24.0) };
        if on {
            g.rrect(r.left as f32, r.top as f32, tw as f32, px(24.0) as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.18), skin::mix(sk.list_bg, sk.accent, 0.06)), None);
            g.rect((r.left + px(6.0)) as f32, (r.bottom - px(2.0)) as f32, (tw - px(12.0)) as f32, px(2.0) as f32, Fill::Solid(sk.accent));
        }
        let col = if on { sk.accent_hi } else if hot { sk.row_text } else { sk.dim };
        line(dc, &label, r.left, r.top, r.right, r.bottom - px(2.0), col, Font::Bold, DT_CENTER);
        cx.fixed(r, Hit::Tab(t));
        tx += tw + px(6.0);
    }
    // Note on the right of the tab row.
    let share = if s.cfg.share.enabled { "Sharing on" } else { "Sharing off" };
    let activity = model::activity(&s.jobs);
    let (note, col) = match (&activity, s.note.is_empty()) {
        (_, false) => (s.note.clone(), sk.dim),
        (Some(a), true) => (a.clone(), draw::teal()),
        (None, true) => (share.to_string(), sk.dim),
    };
    line(dc, &note, tx + px(16.0), ty, cr.right - m, ty + px(24.0), col, Font::Normal, DT_RIGHT);

    match s.tab {
        Tab::Search => paint_search_bar(dc, g, cr, s, cx, focus),
        Tab::Transfers => {
            let y = px(84.0);
            let mut x = m;
            for (label, hit) in [("Clear Finished", Hit::ClearFinished), ("Open Downloads Folder", Hit::OpenDownloads)] {
                let r = draw::pill(dc, g, x, y, label, Pill::Normal, cx.hot(hit));
                cx.fixed(r, hit);
                x = r.right + px(6.0);
            }
            let active: Vec<_> = s.jobs.iter().filter(|j| !j.finished()).collect();
            let sp: f64 = active.iter().map(|j| j.speed()).sum();
            let dir = s.cfg.download_dir();
            let t = if active.is_empty() {
                format!("Saving to {}", dir.display())
            } else if sp > 1.0 {
                format!("{} active \u{b7} {} \u{b7} to {}", active.len(), model::fmt_speed(sp as u64), dir.display())
            } else {
                format!("{} active \u{b7} to {}", active.len(), dir.display())
            };
            // Long folders shorten in the middle, keeping the last folder.
            let mut tr = RECT { left: x + px(12.0), top: y, right: cr.right - m, bottom: y + px(22.0) };
            win::text(dc, &t, &mut tr, sk.dim, skin::font(Font::Normal), DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS | DT_NOPREFIX);
        }
        Tab::Uploads => {
            let t = match s.share_counts {
                Some((d, f)) => format!("Sharing {f} files in {d} folders \u{b7} {} upload slots", s.cfg.share.upload_slots),
                None => "Sharing: scanning folders\u{2026}".into(),
            };
            line(dc, &t, m, px(84.0), cr.right - m, px(106.0), sk.dim, Font::Normal, DT_LEFT);
        }
        Tab::Browse => super::browse::paint_head(dc, g, cr, s, cx),
    }
}

unsafe fn paint_search_bar(dc: HDC, g: &G, cr: &RECT, s: &St, cx: &mut Ctx, focus: HWND) {
    let sk = skin::cur();
    let m = margin();
    let f = search_field(cr.right);
    field(g, f, focus == s.edit_search);
    // Magnifier.
    let k = px(1.0) as f32;
    let (mx, my, rad) = (f.left as f32 + 14.0 * k, (f.top + f.bottom) as f32 / 2.0 - 1.0 * k, 4.5 * k);
    g.ring(mx - rad, my - rad, rad * 2.0, rad * 2.0, 1.6 * k, sk.dim);
    g.line(mx + rad * 0.72, my + rad * 0.72, mx + rad * 1.5, my + rad * 1.5, 2.0 * k, sk.dim);
    let by = f.top + px(2.0);
    let r = draw::pill(dc, g, f.right + px(8.0), by, "Search", Pill::Primary, cx.hot(Hit::DoSearch));
    cx.fixed(r, Hit::DoSearch);
    let r2 = draw::pill(dc, g, r.right + px(4.0), by, "\u{25BE}", if s.cfg.history.is_empty() { Pill::Disabled } else { Pill::Normal }, cx.hot(Hit::History));
    cx.fixed(r2, Hit::History);
    // Files view: Download Selected.
    let mut sum_left = r2.right + px(12.0);
    let albums = s.albums_mode();
    if !albums && !s.fsel.is_empty() {
        let label = format!("Download Selected ({})", s.fsel.len());
        let r3 = draw::pill(dc, g, r2.right + px(12.0), by, &label, Pill::Primary, cx.hot(Hit::DownloadSelected));
        cx.fixed(r3, Hit::DownloadSelected);
        sum_left = r3.right + px(12.0);
    }
    // Summary.
    let searching = s.started.is_some_and(|t| t.elapsed().as_secs() < 25);
    let mut t = if s.query.is_empty() {
        String::new()
    } else if albums {
        let users: std::collections::HashSet<&str> = s.cands.iter().map(|c| c.c.user.as_str()).collect();
        format!("{} from {}", plural(s.cands.len(), "album"), plural(users.len(), "user"))
    } else {
        let users: std::collections::HashSet<&str> = s.files.iter().map(|c| c.user.as_str()).collect();
        format!("{} from {}", plural(s.files.len(), "file"), plural(users.len(), "user"))
    };
    if searching {
        t.push_str(if t.is_empty() { "Searching\u{2026}" } else { " \u{b7} searching\u{2026}" });
    }
    line(dc, &t, sum_left, f.top, cr.right - m, f.bottom, if searching { draw::teal() } else { sk.dim }, Font::Normal, DT_RIGHT);
    // Filter chips.
    let y = px(120.0);
    let fp = &s.cfg.filter;
    let mut x = m;
    let mut chip = |label: String, hit: Hit, kind: Pill, cx: &mut Ctx| {
        let r = draw::pill(dc, g, x, y, &label, kind, cx.hot(hit));
        cx.fixed(r, hit);
        x = r.right + px(5.0);
    };
    let q = config::QUALITIES[fp.min_quality.min(3)].0;
    chip("Lossless only".into(), Hit::Lossless, Pill::Toggle(fp.lossless), cx);
    chip(format!("Bitrate \u{2265} {} \u{25BE}", if fp.min_bitrate == 0 { "any".to_string() } else { fp.min_bitrate.to_string() }), Hit::Bitrate, Pill::Toggle(fp.min_bitrate > 0), cx);
    chip(format!("Quality \u{2265} {} \u{25BE}", if fp.min_quality == 0 { "any" } else { q }), Hit::Quality, Pill::Toggle(fp.min_quality > 0), cx);
    chip("Free slot".into(), Hit::FreeSlot, Pill::Toggle(fp.free_slot), cx);
    chip(format!("Queue \u{2264} {} \u{25BE}", if fp.max_queue == 0 { "any".to_string() } else { fp.max_queue.to_string() }), Hit::Queue, Pill::Toggle(fp.max_queue > 0), cx);
    chip("Complete albums".into(), Hit::Complete, Pill::Toggle(albums), cx);
    // Sort, right-aligned.
    let sort = Sort::parse(&s.cfg.sort);
    let sorts = [Sort::Score, Sort::Speed, Sort::Size];
    let widths: Vec<i32> = sorts.iter().map(|o| draw::pill_w(dc, o.label())).collect();
    let mut sx = cr.right - m - widths.iter().sum::<i32>() - px(4.0) * 2;
    if sx > x + px(50.0) {
        line(dc, "Sort", sx - px(40.0), y, sx - px(6.0), y + px(22.0), sk.dim, Font::Normal, DT_RIGHT);
        for (o, wd) in sorts.iter().zip(widths) {
            let r = draw::pill(dc, g, sx, y, o.label(), Pill::Toggle(sort == *o), cx.hot(Hit::Sort(*o)));
            cx.fixed(r, Hit::Sort(*o));
            sx += wd + px(4.0);
        }
    }
    if !s.wanted.is_empty() {
        let wy = px(150.0);
        let t = format!("Ranked against {}", s.wanted_label);
        let tw = draw::measure(dc, &t, Font::Normal);
        line(dc, &t, m, wy, m + tw + px(4.0), wy + px(20.0), draw::teal(), Font::Normal, DT_LEFT);
        let r = RECT { left: m + tw + px(12.0), top: wy + px(2.0), right: m + tw + px(60.0), bottom: wy + px(18.0) };
        line(dc, "Clear", r.left, r.top, r.right, r.bottom, if cx.hot(Hit::ClearWanted) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
        cx.fixed(r, Hit::ClearWanted);
    }
}

/// "1 file", "3 files".
fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Short preview state for a candidate row: (text, colour).
fn preview_mark(s: &St, user: &str, remote: &str) -> Option<(String, COLORREF)> {
    let sk = skin::cur();
    let p = super::preview_in(s, user, remote)?;
    Some(match &p.state {
        super::cover::PState::Fetching { .. } | super::cover::PState::Waiting => ("Downloading\u{2026}".into(), draw::teal()),
        super::cover::PState::Checking => ("Checking\u{2026}".into(), draw::teal()),
        super::cover::PState::Ready { clean, .. } => (format!("\u{2713} {}\u{d7}{}", clean.width, clean.height), sk.accent),
        super::cover::PState::Failed(_) => ("Refused".into(), win::rgb(0xF0, 0x6A, 0x4A)),
    })
}

/// Files view: a cover candidate row (picture icon, "Cover" tag, Preview).
#[allow(clippy::too_many_arguments)]
unsafe fn paint_flat_cover(dc: HDC, g: &G, cr: &RECT, s: &St, cx: &mut Ctx, ri: usize, i: usize, y: i32, c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let h = &s.files[i];
    let hgt = px(FLAT_H);
    let sel = s.fsel.contains(&h.key());
    let hot = s.hover_row == Some(ri);
    let base = skin::mix(sk.list_bg, draw::black(), 0.18);
    if sel {
        g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.30), skin::mix(sk.list_bg, sk.accent, 0.14)));
    } else {
        g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(skin::mix(base, sk.row_text, if hot { 0.06 } else { 0.0 })));
    }
    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.5)));
    draw::picture_icon(g, (m + px(8.0)) as f32, (y + px(11.0)) as f32, px(18.0) as f32, draw::teal());
    let tx = m + px(44.0);
    let tr = c.files.0 - px(8.0);
    let name = h.file.file_name();
    let nw = draw::measure(dc, name, Font::Bold).min(tr - tx - px(60.0));
    line(dc, name, tx, y + px(3.0), tx + nw + px(2.0), y + px(21.0), sk.row_text, Font::Bold, DT_LEFT);
    draw::tag(dc, g, tx + nw + px(8.0), y + px(3.0), px(18.0), "Cover", draw::teal());
    line(dc, &format!("{}   \u{b7}   {}", h.user, h.dir()), tx, y + px(20.0), tr, y + px(37.0), sk.dim, Font::Normal, DT_LEFT);
    let mid = (y, y + hgt);
    line(dc, &model::fmt_size(h.file.size), c.size.0, mid.0, c.size.1, mid.1, sk.row_text, Font::Normal, DT_RIGHT);
    line(dc, &h.file.ext().to_ascii_uppercase(), c.fmt.0, mid.0, c.fmt.1, mid.1, sk.dim, Font::Bold, DT_RIGHT);
    let picked = s.cover_pick.get(&(h.user.clone(), h.dir().to_string())).is_some_and(|(r, _)| *r == h.file.path);
    if picked {
        line(dc, "Chosen", c.slot.0, mid.0, c.slot.1, mid.1, sk.accent, Font::Bold, DT_RIGHT);
    } else if let Some((t, col)) = preview_mark(s, &h.user, &h.file.path) {
        line(dc, &t, c.speed.0 - px(40.0), mid.0, c.slot.1, mid.1, col, Font::Normal, DT_RIGHT);
    }
    if hot || sel {
        let hit = Hit::FlatPreview(i);
        let r = draw::pill(dc, g, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, "Preview", Pill::Normal, cx.hot(hit));
        cx.content(r, hit);
    }
}

/// Albums view: the "Covers" line of an expanded album.
#[allow(clippy::too_many_arguments)]
unsafe fn paint_covers_head(dc: HDC, g: &G, cr: &RECT, s: &St, cx: &mut Ctx, i: usize, y: i32, _c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let cd = &s.cands[i];
    let hgt = px(COVERS_H);
    let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
    g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
    g.rect((m + px(56.0)) as f32, y as f32, (cr.right - 2 * m - px(56.0)) as f32, 1.0, Fill::A(crate::gfx::wa(14)));
    let ch = super::choices_in(s, &cd.c.user, &cd.c.dir);
    draw::picture_icon(g, (m + px(44.0)) as f32, (y + px(5.0)) as f32, px(14.0) as f32, draw::teal());
    let key = cd.key();
    let mut t = if ch.candidates.is_empty() { "Covers: no pictures in the results".to_string() } else { format!("Covers ({})", ch.candidates.len()) };
    match s.cover_pick.get(&key) {
        Some((r, _)) => t.push_str(&format!("  \u{b7}  using {}", lime_slsk::model::base_name(r))),
        None if ch.candidates.is_empty() => {}
        None if s.cfg.cover_mode() == config::CoverMode::Auto => t.push_str("  \u{b7}  picked automatically unless you tick one"),
        None => t.push_str("  \u{b7}  tick one to use it, or choose later in Transfers"),
    }
    let tx = m + px(64.0);
    let right = cr.right - m;
    let tw = draw::measure(dc, &t, Font::Bold).min(right - tx);
    line(dc, &t, tx, y, tx + tw + px(2.0), y + hgt, draw::teal(), Font::Bold, DT_LEFT);
    let mut x = tx + tw + px(14.0);
    if ch.hidden > 0 {
        let h = format!("{} file{} hidden for safety", ch.hidden, if ch.hidden == 1 { "" } else { "s" });
        let hw = draw::measure(dc, &h, Font::Normal);
        let r = RECT { left: x, top: y + px(3.0), right: x + hw + px(4.0), bottom: y + hgt - px(3.0) };
        line(dc, &h, r.left, y, r.right, y + hgt, skin::mix(sk.dim, sk.list_bg, 0.3), Font::Normal, DT_LEFT);
        cx.content(r, Hit::PickerHidden);
        x = r.right + px(14.0);
    }
    if !s.browsed.contains_key(&key) {
        let asking = s.browse_req.contains(&key);
        let label = if asking { format!("Asking {} for the folder\u{2026}", cd.c.user) } else { "Look in the folder".to_string() };
        let lw = draw::measure(dc, &label, Font::Bold);
        let r = RECT { left: x, top: y + px(3.0), right: x + lw + px(4.0), bottom: y + hgt - px(3.0) };
        let hit = Hit::CoversLoad(i);
        line(dc, &label, r.left, y, r.right.min(right), y + hgt, if asking { sk.dim } else if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
        if !asking {
            cx.content(r, hit);
        }
    }
}

/// Albums view: one cover candidate (checkbox, icon, tag, Preview).
#[allow(clippy::too_many_arguments)]
unsafe fn paint_cover_row(dc: HDC, g: &G, cr: &RECT, s: &St, cx: &mut Ctx, ri: usize, i: usize, k: usize, y: i32, c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let cd = &s.cands[i];
    let f = &cd.c.files[k];
    let hgt = px(FILE_H);
    let hot = s.hover_row == Some(ri);
    let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
    g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
    if hot {
        g.rect((m + px(56.0)) as f32, y as f32, (cr.right - 2 * m - px(56.0)) as f32, hgt as f32, Fill::Solid(skin::mix(bg, sk.row_text, 0.06)));
    }
    let ticked = s.cover_pick.get(&cd.key()).is_some_and(|(r, _)| *r == f.path);
    let tick = Hit::CoverTick(i, k);
    let r = draw::checkbox(dc, g, m + px(64.0), y + (hgt - px(16.0)) / 2, ticked, cx.hot(tick), "", Font::Normal);
    cx.content(RECT { right: r.left + px(18.0), ..r }, tick);
    draw::picture_icon(g, (m + px(88.0)) as f32, (y + px(3.0)) as f32, px(15.0) as f32, draw::teal());
    let tx = m + px(110.0);
    let tr = c.files.0 - px(8.0);
    let name = f.file_name();
    let nw = draw::measure(dc, name, Font::Normal).min(tr - tx - px(60.0));
    line(dc, name, tx, y, tx + nw + px(2.0), y + hgt, sk.row_text, Font::Normal, DT_LEFT);
    draw::tag(dc, g, tx + nw + px(8.0), y, hgt, "Cover", draw::teal());
    line(dc, &model::fmt_size(f.size), c.size.0, y, c.size.1, y + hgt, sk.dim, Font::Normal, DT_RIGHT);
    line(dc, &f.ext().to_ascii_uppercase(), c.fmt.0, y, c.fmt.1, y + hgt, sk.dim, Font::Normal, DT_RIGHT);
    if let Some((t, col)) = preview_mark(s, &cd.c.user, &f.path) {
        line(dc, &t, c.speed.0, y, c.slot.1, y + hgt, col, Font::Normal, DT_RIGHT);
    }
    let hit = Hit::CoverPreview(i, k);
    let lw = draw::measure(dc, "Preview", Font::Bold);
    let r = RECT { left: c.dl.0 + px(14.0), top: y + px(2.0), right: c.dl.0 + px(18.0) + lw, bottom: y + hgt - px(2.0) };
    line(dc, "Preview", r.left, y, r.right, y + hgt, if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
    cx.content(r, hit);
}

/// Width of the cover picker panel.
const PANEL_W: f32 = 340.0;

pub(super) fn picker_rect(s: &St, cr: &RECT) -> RECT {
    let w = px(PANEL_W).min(cr.right - px(40.0));
    RECT { left: cr.right - w - px(12.0), top: head_h(s) + px(8.0), right: cr.right - px(12.0), bottom: cr.bottom - px(12.0) }
}

const HIDDEN_WHY: &str = "Lime only offers plain JPEG, PNG and WebP pictures directly in the album folder, up to 20 MB. Pictures with disguised or program-like names (\u{201C}cover.jpg.exe\u{201D}, \u{201C}front.exe.jpg\u{201D}), other picture types, device names, empty or oversized files are never shown or downloaded.";

/// The cover picker (side panel over the list): preview of the focused
/// candidate, "Use this cover", the folder's safe pictures.
unsafe fn paint_picker(dc: HDC, g: &G, cr: &RECT, s: &mut St, hover: Option<Hit>) {
    let Some(pk) = s.picker.clone() else {
        s.picker_rect = None;
        s.picker_hits.clear();
        return;
    };
    let sk = skin::cur();
    let r = picker_rect(s, cr);
    let mut hits: Vec<(RECT, Hit)> = Vec::new();
    let hot = |h: Hit| hover == Some(h);
    let (pw, ph) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    g.rrect_a(r.left as f32 - 4.0, r.top as f32 - 1.0, pw + 8.0, ph + 8.0, px(12.0) as f32, Fill::A(crate::gfx::ka(90)), None);
    g.rrect(r.left as f32, r.top as f32, pw, ph, px(10.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.09), skin::mix(sk.list_bg, sk.row_text, 0.04)), Some(skin::mix(sk.list_bg, sk.accent, 0.45)));
    let pad = px(14.0);
    let (l, rt) = (r.left + pad, r.right - pad);
    let mut y = r.top + px(10.0);
    line(dc, "Album cover", l, y, rt - px(30.0), y + px(24.0), sk.accent, Font::Bold, DT_LEFT);
    let close = RECT { left: rt - px(22.0), top: y, right: rt, bottom: y + px(22.0) };
    line(dc, "\u{2715}", close.left, close.top, close.right, close.bottom, if hot(Hit::PickerClose) { sk.accent_hi } else { sk.dim }, Font::Bold, DT_CENTER);
    hits.push((close, Hit::PickerClose));
    y += px(22.0);
    line(dc, &format!("{}  \u{b7}  {}", pk.user, lime_slsk::model::base_name(&pk.dir)), l, y, rt, y + px(18.0), sk.dim, Font::Normal, DT_LEFT);
    y += px(20.0);
    // The job this folder belongs to, if any.
    let k = lime_slsk::client::folder_key(&pk.dir);
    if let Some(j) = s.jobs.iter().rev().find(|j| j.cover.as_ref().is_some_and(|t| t.user == pk.user && lime_slsk::client::folder_key(&t.dir) == k)) {
        let st = if j.finished() { "Downloaded" } else { "Downloading" };
        let ct = j.cover_text().unwrap_or_default();
        line(dc, &format!("{st}  \u{b7}  {ct}"), l, y, rt, y + px(18.0), draw::teal(), Font::Normal, DT_LEFT);
        y += px(20.0);
    }
    // Preview.
    // The preview gives way so the first pictures of the list (and the
    // hidden-files note) always fit below it in short windows.
    let (n_cand, n_hidden) = {
        let ch = super::choices_in(s, &pk.user, &pk.dir);
        (ch.candidates.len(), ch.hidden)
    };
    let list_need = px(26.0) * n_cand.clamp(1, 3) as i32 + if n_cand > 3 { px(20.0) } else { 0 } + if n_hidden > 0 { px(26.0) } else { 0 };
    let below = px(6.0 + 18.0 + 35.0 + 4.0 + 22.0 + 12.0 + 6.0 + 22.0);
    let room = r.bottom - pad - (y + px(4.0)) - below - list_need;
    let side = (rt - l).min(px(220.0)).min(room).max(px(96.0));
    let bx = l + (rt - l - side) / 2;
    let boxr = RECT { left: bx, top: y + px(4.0), right: bx + side, bottom: y + px(4.0) + side };
    g.rrect(boxr.left as f32, boxr.top as f32, side as f32, side as f32, px(6.0) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.45)), Some(skin::mix(sk.list_bg, sk.row_text, 0.2)));
    let focus = pk.focus.as_deref().and_then(|f| super::preview_in(s, &pk.user, f));
    let mut ready = false;
    match focus {
        Some(p) => {
            if let Some(t) = p.thumb() {
                let d = crate::gfx::fit(t.w, t.h, boxr.left + px(4.0), boxr.top + px(4.0), side - px(8.0), side - px(8.0));
                crate::gfx::draw_bgra(dc, d, t.w, t.h, &t.bgra);
            }
            ready = p.clean().is_some();
            if !ready {
                let col = if matches!(p.state, super::cover::PState::Failed(_)) { win::rgb(0xF0, 0x6A, 0x4A) } else { draw::teal() };
                let mut tr = RECT { left: boxr.left + px(10.0), top: boxr.top + side / 2 - px(20.0), right: boxr.right - px(10.0), bottom: boxr.top + side / 2 + px(40.0) };
                win::text(dc, &p.status_text(), &mut tr, col, skin::font(Font::Normal), DT_CENTER | DT_WORDBREAK);
            }
        }
        None => {
            let mut tr = RECT { left: boxr.left + px(10.0), top: boxr.top + side / 2 - px(20.0), right: boxr.right - px(10.0), bottom: boxr.top + side / 2 + px(40.0) };
            win::text(dc, "Pick a picture below to preview it.", &mut tr, sk.dim, skin::font(Font::Normal), DT_CENTER | DT_WORDBREAK);
        }
    }
    y = boxr.bottom + px(6.0);
    if let Some(p) = focus {
        line(dc, lime_slsk::model::base_name(&p.remote), l, y, rt, y + px(18.0), sk.row_text, Font::Bold, DT_CENTER);
        y += px(18.0);
        if ready {
            line(dc, &p.status_text(), l, y, rt, y + px(18.0), sk.row_text, Font::Normal, DT_CENTER);
            y += px(17.0);
            line(dc, "Checked and re-encoded by Lime", l, y, rt, y + px(16.0), sk.dim, Font::Normal, DT_CENTER);
            y += px(18.0);
        }
    }
    y += px(4.0);
    let use_w = draw::pill_w(dc, "Use this cover");
    let close_w = draw::pill_w(dc, "Close");
    let bx = l + (rt - l - use_w - close_w - px(6.0)) / 2;
    let ru = draw::pill(dc, g, bx, y, "Use this cover", if ready { Pill::Primary } else { Pill::Disabled }, hot(Hit::PickerUse));
    if ready {
        hits.push((ru, Hit::PickerUse));
    }
    let rc = draw::pill(dc, g, ru.right + px(6.0), y, "Close", Pill::Normal, hot(Hit::PickerClose));
    hits.push((rc, Hit::PickerClose));
    y = ru.bottom + px(12.0);
    g.rect(l as f32, y as f32, (rt - l) as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.5)));
    y += px(6.0);
    // Candidates.
    let ch = super::choices_in(s, &pk.user, &pk.dir);
    let key = (pk.user.clone(), pk.dir.clone());
    let asking = s.browse_req.contains(&key);
    let head = if ch.candidates.is_empty() {
        if asking { format!("Asking {} for the folder\u{2026}", pk.user) } else { "No pictures Lime can offer in this folder.".to_string() }
    } else {
        format!("Pictures in this folder ({})", ch.candidates.len())
    };
    line(dc, &head, l, y, rt, y + px(20.0), if asking { draw::teal() } else { sk.row_text }, Font::Bold, DT_LEFT);
    y += px(22.0);
    let rh = px(26.0);
    let bottom_reserve = if ch.hidden > 0 { px(26.0) } else { 0 };
    let mut shown = 0;
    for (ki, f) in ch.candidates.iter().enumerate() {
        // Room for this row, the "+ N more" line if any follow, the note.
        let more = if ki + 1 < ch.candidates.len() { px(20.0) } else { 0 };
        if y + rh + more > r.bottom - pad - bottom_reserve {
            break;
        }
        let row = RECT { left: l - px(4.0), top: y, right: rt + px(4.0), bottom: y + rh };
        let hit = Hit::PickerFocus(ki);
        let focused = pk.focus.as_deref() == Some(f.path.as_str());
        if focused {
            g.rrect(row.left as f32, row.top as f32, (row.right - row.left) as f32, rh as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.30), skin::mix(sk.list_bg, sk.accent, 0.14)), None);
        } else if hot(hit) {
            g.rrect(row.left as f32, row.top as f32, (row.right - row.left) as f32, rh as f32, px(5.0) as f32, Fill::Solid(skin::mix(sk.list_bg, sk.row_text, 0.10)), None);
        }
        draw::picture_icon(g, l as f32, (y + px(5.0)) as f32, px(16.0) as f32, draw::teal());
        let size = model::fmt_size(f.size);
        let sw = draw::measure(dc, &size, Font::Normal);
        let mark = super::preview_in(s, &pk.user, &f.path).map(|p| if p.clean().is_some() { "\u{2713}" } else if matches!(p.state, super::cover::PState::Failed(_)) { "\u{2715}" } else { "\u{2026}" });
        line(dc, f.file_name(), l + px(24.0), y, rt - sw - px(26.0), y + rh, sk.row_text, if focused { Font::Bold } else { Font::Normal }, DT_LEFT);
        line(dc, &size, rt - sw - px(20.0), y, rt - px(16.0), y + rh, sk.dim, Font::Normal, DT_RIGHT);
        if let Some(mk) = mark {
            line(dc, mk, rt - px(14.0), y, rt, y + rh, sk.accent, Font::Bold, DT_RIGHT);
        }
        hits.push((row, hit));
        y += rh;
        shown += 1;
    }
    if shown < ch.candidates.len() {
        line(dc, &format!("+ {} more", ch.candidates.len() - shown), l, y, rt, y + px(18.0), sk.dim, Font::Normal, DT_LEFT);
    }
    if ch.hidden > 0 {
        let t = format!("{} file{} hidden for safety  \u{24D8}", ch.hidden, if ch.hidden == 1 { "" } else { "s" });
        let hy = r.bottom - pad - px(18.0);
        let tw = draw::measure(dc, &t, Font::Normal);
        let hr = RECT { left: l, top: hy, right: l + tw + px(4.0), bottom: hy + px(18.0) };
        line(dc, &t, hr.left, hr.top, hr.right, hr.bottom, skin::mix(sk.dim, sk.list_bg, 0.2), Font::Normal, DT_LEFT);
        hits.push((hr, Hit::PickerHidden));
    }
    s.picker_rect = Some(r);
    s.picker_hits = hits;
}

/// The "hidden for safety" explanation next to its note (on hover).
unsafe fn paint_hidden_tip(dc: HDC, g: &G, cr: &RECT, at: RECT) {
    let sk = skin::cur();
    let w = px(300.0).min(cr.right - px(20.0));
    let x = (at.left).min(cr.right - w - px(10.0)).max(px(10.0));
    let mut m = RECT { left: x + px(10.0), top: 0, right: x + w - px(10.0), bottom: 0 };
    let t: Vec<u16> = HIDDEN_WHY.encode_utf16().collect();
    SelectObject(dc, skin::font(Font::Normal) as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut m, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    let h = m.bottom - m.top + px(16.0);
    let y = if at.bottom + h + px(4.0) < cr.bottom { at.bottom + px(4.0) } else { at.top - h - px(4.0) };
    g.rrect(x as f32, y as f32, w as f32, h as f32, px(6.0) as f32, Fill::Solid(skin::mix(sk.list_bg, sk.row_text, 0.16)), Some(skin::mix(sk.list_bg, sk.accent, 0.5)));
    let mut r = RECT { left: x + px(10.0), top: y + px(8.0), right: x + w - px(10.0), bottom: y + h };
    win::text(dc, HIDDEN_WHY, &mut r, sk.row_text, skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK);
}

/// Column layout of a result row (right to left).
struct Cols {
    dl: (i32, i32),
    slot: (i32, i32),
    speed: (i32, i32),
    fmt: (i32, i32),
    size: (i32, i32),
    files: (i32, i32),
}

fn cols(right: i32) -> Cols {
    let mut x = right;
    let mut take = |w: f32| {
        let r = x;
        x -= px(w);
        (x, r - px(8.0))
    };
    let dl = take(104.0);
    let slot = take(84.0);
    let speed = take(78.0);
    let fmt = take(100.0);
    let size = take(72.0);
    let files = take(62.0);
    Cols { dl, slot, speed, fmt, size, files }
}

/// "Download Folder" asked for the listing: a waiting pill until it comes.
fn pending_view(s: &St, key: &(String, String)) -> Option<model::DlView> {
    s.folder_dl.iter().any(|(k, _, _)| k == key).then(|| model::DlView { kind: model::DlKind::Waiting, frac: 0.0, text: "Asking\u{2026}".into(), tip: format!("Asking {} for the full folder listing\u{2026}", key.0), job: usize::MAX, file: None })
}

/// The Download button, or (once clicked) its in-place progress pill:
/// morphs in over 150 ms, pulses when done, tip on hover. Animating pills
/// are remembered for the 30 fps timer.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn dl_button(dc: HDC, g: &G, s: &mut St, cx: &mut Ctx, key: (String, String), v: Option<model::DlView>, x: i32, y: i32, w: i32, hit: Hit, show_button: bool, on_sel: bool) {
    let Some(v) = v else {
        if show_button {
            // A lime button would vanish on the lime selection bar.
            let r = draw::pill(dc, g, x, y, "Download", if on_sel { Pill::Normal } else { Pill::Primary }, cx.hot(hit));
            cx.content(r, hit);
        }
        return;
    };
    let now = std::time::Instant::now();
    let e = s.dl_seen.entry(key).or_insert((now, v.kind, now));
    if e.1 != v.kind {
        e.1 = v.kind;
        e.2 = now;
    }
    let morph = (e.0.elapsed().as_secs_f32() / 0.15).min(1.0);
    let since = e.2.elapsed().as_secs_f32();
    let pulse = (v.kind == model::DlKind::Done && e.2 != e.0 && since < 0.6).then_some(since / 0.6);
    let hot = cx.hot(hit);
    let r = draw::dl_pill(dc, g, x, y, w, &v, hot, morph, pulse);
    cx.content(r, hit);
    if morph < 1.0 || pulse.is_some() || v.animated() {
        let pad = px(9.0);
        s.dl_anim.push(RECT { left: r.left - pad, top: r.top - pad, right: r.right + pad, bottom: r.bottom + pad });
    }
    if hot {
        s.dl_tip = Some((r, v.tip.clone()));
    }
}

unsafe fn paint_results(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let top = rows_top(s);
    let scroll = s.scroll[0];
    let total = *s.row_y.last().unwrap_or(&0);
    let c = cols(cr.right - m);
    let hdr_y = top;
    // Visible range.
    let first = row_index_at(s, scroll).unwrap_or(0);
    let selected = s.sel.clone();
    for ri in first..s.rows.len() {
        let y = top + s.row_y[ri] - scroll;
        if y > cr.bottom {
            break;
        }
        match s.rows[ri] {
            RowRef::Group(i) => {
                let cd = &s.cands[i];
                let hgt = px(GROUP_H);
                let is_sel = selected.as_ref() == Some(&cd.key()) && s.sel_files.is_empty();
                let hot = s.hover_row == Some(ri);
                row_bg(dc, RECT { left: 0, top: y, right: cr.right, bottom: y + hgt }, i % 2 == 1, is_sel, hot);
                if !is_sel {
                    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::A(crate::gfx::ka(70)));
                }
                let (ink, ink2) = row_ink(is_sel);
                let open = s.expanded.contains(&cd.key());
                draw::disclosure(g, (m + px(4.0)) as f32, (y + hgt / 2) as f32, open, ink2);
                draw::badge(dc, g, m + px(16.0), y + px(12.0), px(34.0), px(22.0), cd.pct);
                let tx = m + px(60.0);
                let tr = c.files.0 - px(8.0);
                line(dc, cd.c.folder_name(), tx, y + px(5.0), tr, y + px(23.0), ink, Font::Bold, DT_LEFT);
                let parent = cd.c.dir.rsplit_once(['\\', '/']).map(|p| p.0).unwrap_or("");
                let mut sub = format!("{}   \u{b7}   {}", cd.c.user, parent);
                if let Some(tl) = &cd.tl {
                    sub = format!("{} of {} wanted   \u{b7}   {sub}", tl.matched.len(), tl.matched.len() + tl.missing.len());
                }
                line(dc, &sub, tx, y + px(23.0), tr, y + px(40.0), if is_sel { ink2 } else if cd.tl.as_ref().is_some_and(|t| t.is_complete()) { draw::teal() } else { sk.dim }, Font::Normal, DT_LEFT);
                let mid = (y, y + hgt);
                line(dc, &plural(cd.c.track_count(), "file"), c.files.0, mid.0, c.files.1, mid.1, ink, Font::Normal, DT_RIGHT);
                line(dc, &model::fmt_size(cd.c.total_size()), c.size.0, mid.0, c.size.1, mid.1, ink, Font::Normal, DT_RIGHT);
                line(dc, &cd.format, c.fmt.0, mid.0, c.fmt.1, mid.1, if is_sel { ink } else if cd.c.is_lossless() { draw::teal() } else { sk.row_text }, Font::Bold, DT_RIGHT);
                line(dc, &model::fmt_speed(cd.c.avg_speed as u64), c.speed.0, mid.0, c.speed.1, mid.1, ink, Font::Normal, DT_RIGHT);
                let (slot, col) = if cd.c.free_slot { ("Free slot".to_string(), sk.accent) } else { (format!("Queue {}", cd.c.queue_length), skin::mix(sk.row_text, sk.list_bg, 0.3)) };
                line(dc, &slot, c.slot.0, mid.0, c.slot.1, mid.1, if is_sel { ink } else { col }, Font::Bold, DT_RIGHT);
                let show = hot || is_sel || selected.as_ref() == Some(&cd.key());
                let key = cd.key();
                let v = model::folder_view(&s.jobs, &key.0, &key.1).or_else(|| pending_view(s, &key));
                dl_button(dc, g, s, cx, key, v, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, c.dl.1 - c.dl.0 - px(6.0), Hit::RowDownload(i), show, is_sel);
            }
            RowRef::Flat(i) if s.files[i].cover => paint_flat_cover(dc, g, cr, s, cx, ri, i, y, &c),
            RowRef::CoversHead(i) => paint_covers_head(dc, g, cr, s, cx, i, y, &c),
            RowRef::Cover(i, k) => paint_cover_row(dc, g, cr, s, cx, ri, i, k, y, &c),
            RowRef::Flat(i) => {
                let h = &s.files[i];
                let hgt = px(FLAT_H);
                let key = h.key();
                let sel = s.fsel.contains(&key);
                let hot = s.hover_row == Some(ri);
                row_bg(dc, RECT { left: 0, top: y, right: cr.right, bottom: y + hgt }, i % 2 == 1, sel, hot);
                if !sel {
                    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::A(crate::gfx::ka(70)));
                }
                let (ink, ink2) = row_ink(sel);
                draw::badge(dc, g, m, y + px(9.0), px(34.0), px(22.0), h.pct);
                let tx = m + px(44.0);
                let tr = c.files.0 - px(8.0);
                if h.wanted {
                    g.ellipse((tx) as f32, (y + px(11.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(if sel { ink } else { sk.accent }), None);
                }
                let title_x = if h.wanted { tx + px(10.0) } else { tx };
                line(dc, &model::file_title(&h.file), title_x, y + px(3.0), tr, y + px(21.0), ink, Font::Bold, DT_LEFT);
                let sub = format!("{}   \u{b7}   {}", h.user, h.dir());
                line(dc, &sub, tx, y + px(20.0), tr, y + px(37.0), if sel { ink2 } else if h.wanted { draw::teal() } else { sk.dim }, Font::Normal, DT_LEFT);
                let mid = (y, y + hgt);
                if let Some(d) = h.file.duration() {
                    line(dc, &model::fmt_len(d), c.files.0, mid.0, c.files.1, mid.1, ink, Font::Normal, DT_RIGHT);
                }
                line(dc, &model::fmt_size(h.file.size), c.size.0, mid.0, c.size.1, mid.1, ink, Font::Normal, DT_RIGHT);
                let lossless = lime_slsk::search::is_lossless_ext(&h.file.ext());
                line(dc, &h.format(), c.fmt.0, mid.0, c.fmt.1, mid.1, if sel { ink } else if lossless { draw::teal() } else { sk.row_text }, Font::Bold, DT_RIGHT);
                line(dc, &model::fmt_speed(h.avg_speed as u64), c.speed.0, mid.0, c.speed.1, mid.1, ink, Font::Normal, DT_RIGHT);
                let (slot, col) = if h.free_slot { ("Free slot".to_string(), sk.accent) } else { (format!("Queue {}", h.queue_length), skin::mix(sk.row_text, sk.list_bg, 0.3)) };
                line(dc, &slot, c.slot.0, mid.0, c.slot.1, mid.1, if sel { ink } else { col }, Font::Bold, DT_RIGHT);
                let show = hot || sel;
                let v = model::file_view(&s.jobs, &key.0, &key.1);
                dl_button(dc, g, s, cx, key, v, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, c.dl.1 - c.dl.0 - px(6.0), Hit::FileDownload(i), show, sel);
            }
            RowRef::File(i, k) => {
                let cd = &s.cands[i];
                let f = &cd.c.files[k];
                let hgt = px(FILE_H);
                let sel = selected.as_ref() == Some(&cd.key()) && s.sel_files.contains(&f.path);
                let hot = s.hover_row == Some(ri);
                let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
                g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
                if sel || hot {
                    row_bg(dc, RECT { left: m + px(56.0), top: y, right: cr.right - m, bottom: y + hgt }, false, sel, hot);
                }
                let (sink, sink2) = row_ink(sel);
                let audio = lime_slsk::search::is_audio_ext(&f.ext());
                let matched = cd.tl.as_ref().is_some_and(|t| t.matched.iter().any(|(_, fi)| *fi == k));
                if matched {
                    g.ellipse((m + px(46.0)) as f32, (y + hgt / 2 - px(3.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(sk.accent), None);
                }
                let ink = if audio { sink } else { sink2 };
                let tx = m + px(64.0);
                line(dc, &model::file_title(f), tx, y, c.files.0 - px(8.0), y + hgt, ink, Font::Normal, DT_LEFT);
                if let Some(d) = f.duration() {
                    line(dc, &model::fmt_len(d), c.files.0, y, c.files.1, y + hgt, sink2, Font::Normal, DT_RIGHT);
                }
                line(dc, &model::fmt_size(f.size), c.size.0, y, c.size.1, y + hgt, sink2, Font::Normal, DT_RIGHT);
                let q = match (f.bitrate(), f.bit_depth(), f.sample_rate()) {
                    (_, Some(b), Some(r)) => format!("{} {b}/{}", f.ext().to_ascii_uppercase(), model::fmt_rate(r)),
                    (Some(br), _, _) => format!("{} {br} kbps", f.ext().to_ascii_uppercase()),
                    _ => f.ext().to_ascii_uppercase(),
                };
                line(dc, &q, c.fmt.0, y, c.fmt.1, y + hgt, sink2, Font::Normal, DT_RIGHT);
                if matched {
                    line(dc, "wanted", c.slot.0, y, c.slot.1, y + hgt, if sel { sink } else { sk.accent }, Font::Normal, DT_RIGHT);
                }
            }
        }
    }
    // Empty states.
    let albums = s.albums_mode();
    let empty = if albums { s.cands.is_empty() } else { s.files.is_empty() };
    let msg = if s.query.is_empty() {
        Some(if albums {
            "Search the Soulseek network for an artist or album. Complete albums are shown by folder; double-click one to download it. Type -live to leave out live recordings."
        } else {
            "Search the Soulseek network for an artist, album or song. Double-click a file to download it; turn on \u{201C}Complete albums\u{201D} to see whole album folders. Type -live to leave out live recordings, or bitrate>=320 to see only high bitrates."
        }
        .to_string())
    } else if empty {
        Some(if s.started.is_some_and(|t| t.elapsed().as_secs() < 25) {
            "Searching the Soulseek network\u{2026}".into()
        } else if s.token.is_none() && conn::client().is_none() {
            "Not connected.".into()
        } else {
            (if albums { "No complete albums match. Try fewer words, loosen the filters or turn off \u{201C}Complete albums\u{201D}." } else { "No files match. Try fewer words or loosen the filters." }).into()
        })
    } else {
        None
    };
    if let Some(msg) = msg {
        let mut r = RECT { left: m, top: hdr_y + px(40.0), right: cr.right - m, bottom: hdr_y + px(140.0) };
        win::text(dc, &msg, &mut r, sk.dim, skin::font(Font::Big), DT_CENTER | DT_WORDBREAK);
    }
    s.content_h = top + total + px(24.0) + if empty { px(140.0) } else { 0 };
}

unsafe fn paint_transfers(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let scroll = s.scroll[1];
    let mut y = head_h(s) + px(8.0) - scroll;
    let mut trows = Vec::new();
    if s.jobs.is_empty() {
        let mut r = RECT { left: m, top: y + px(40.0), right: cr.right - m, bottom: y + px(140.0) };
        win::text(dc, "No downloads yet. Find an album on the Search tab and double-click it.", &mut r, sk.dim, skin::font(Font::Big), DT_CENTER | DT_WORDBREAK);
    }
    for (i, j) in s.jobs.iter().enumerate().rev() {
        let jh = px(JOB_H);
        let card = RECT { left: m - px(6.0), top: y, right: cr.right - m + px(6.0), bottom: y + jh - px(6.0) };
        if card.bottom >= 0 && card.top < cr.bottom {
            g.rrect(card.left as f32, card.top as f32, (card.right - card.left) as f32, (card.bottom - card.top) as f32, px(8.0) as f32, Fill::Vertical(skin::mix(sk.stripe, sk.row_text, 0.05), sk.stripe), Some(skin::mix(sk.list_bg, draw::black(), 0.45)));
            draw::disclosure(g, (m + px(6.0)) as f32, (y + px(16.0)) as f32, j.open, sk.dim);
            // Buttons.
            let fin = j.finished();
            let mut bs: Vec<(&str, Hit, Pill)> = Vec::new();
            if fin && j.ok_count() > 0 && !j.watch && (j.delivered || j.deliver_to.is_none()) {
                bs.push(("Import", Hit::JobImport(i), Pill::Primary));
            }
            if j.failed_count() > 0 {
                bs.push(("Retry", Hit::JobRetry(i), Pill::Normal));
            }
            if !fin {
                bs.push(("Cancel", Hit::JobCancel(i), Pill::Normal));
            }
            bs.push(("Open Folder", Hit::JobOpen(i), Pill::Normal));
            let total_w: i32 = bs.iter().map(|b| draw::pill_w(dc, b.0) + px(6.0)).sum();
            let mut bx = cr.right - m - total_w;
            let left_of_btns = bx;
            for (label, hit, kind) in bs {
                let r = draw::pill(dc, g, bx, y + px(6.0), label, kind, cx.hot(hit));
                cx.content(r, hit);
                bx = r.right + px(6.0);
            }
            let tx = m + px(18.0);
            line(dc, &j.name, tx, y + px(4.0), left_of_btns - px(10.0), y + px(22.0), sk.row_text, Font::Bold, DT_LEFT);
            let total = j.total().max(1);
            let frac = j.done_bytes() as f32 / total as f32;
            let bw = (left_of_btns - px(20.0) - tx).clamp(px(120.0), px(420.0));
            let (fill, lo) = if fin && (j.failed_count() > 0 || j.rejected_count() > 0) { (win::rgb(0xF0, 0x8A, 0x3A), win::rgb(0x9A, 0x40, 0x10)) } else { (sk.accent_hi, sk.accent_lo) };
            draw::bar(g, tx, y + px(28.0), bw, px(9.0), frac, fill, lo);
            line(dc, &format!("{:.0}%", frac * 100.0), tx + bw + px(8.0), y + px(22.0), tx + bw + px(50.0), y + px(43.0), sk.accent, Font::Bold, DT_LEFT);
            // Facts, most important first; whole facts drop when narrow.
            let mut parts = vec![j.state_text(), format!("from {}", j.user), model::fmt_size(j.total())];
            let cover_link = j.cover_link();
            let choose = cover_link.is_some();
            // Small cover indicator: where the album cover came from, or
            // "No cover chosen · Choose…" / "cover: from folder · Change…"
            // (opens the picker).
            if !choose {
                if let Some(ct) = j.cover_text() {
                    parts.push(ct);
                }
            }
            let sx = tx + bw + px(52.0);
            let link = cover_link.unwrap_or("Choose\u{2026}");
            let lw = if choose { draw::measure(dc, link, Font::Bold) + px(6.0) } else { 0 };
            let end = cr.right - m - px(4.0);
            if !choose {
                let sub = draw::fit_join(dc, &parts, "  \u{b7}  ", end - sx, Font::Normal);
                line(dc, &sub, sx, y + px(22.0), end, y + px(43.0), sk.dim, Font::Normal, DT_LEFT);
            } else {
                // "… · No cover chosen · Choose…": the note and the link
                // are never cut; only the facts before them shorten.
                let note = if j.cover_choice_open() { "  \u{b7}  No cover chosen  \u{b7}".to_string() } else { format!("  \u{b7}  {}  \u{b7}", j.cover_text().unwrap_or_default()) };
                let note = note.as_str();
                let nw = draw::measure(dc, note, Font::Normal);
                let sub = draw::fit_join(dc, &parts, "  \u{b7}  ", end - lw - nw - px(5.0) - sx, Font::Normal);
                let sw = draw::measure(dc, &sub, Font::Normal);
                let note_x = (sx + sw).min(end - lw - nw - px(5.0)).max(sx);
                line(dc, &sub, sx, y + px(22.0), note_x, y + px(43.0), sk.dim, Font::Normal, DT_LEFT);
                line(dc, note, note_x, y + px(22.0), note_x + nw + px(2.0), y + px(43.0), sk.dim, Font::Normal, DT_LEFT);
                let lx = note_x + nw + px(5.0);
                let hit = Hit::JobChooseCover(i);
                let r = RECT { left: lx, top: y + px(24.0), right: lx + lw, bottom: y + px(41.0) };
                line(dc, link, r.left, y + px(22.0), r.right, y + px(43.0), if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
                cx.content(r, hit);
            }
        }
        trows.push((y + scroll, y + jh + scroll, i, None));
        y += jh;
        if j.open {
            // A waiting state ("Requested", "Queued") is written once for
            // a run of rows in the same state; the rings say the rest.
            let mut prev_wait: Option<String> = None;
            for (k, f) in j.files.iter().enumerate() {
                if let model::Check::Rejected { reason, problem, .. } = &f.check {
                    // A sidecar that isn't text (e.g. a program named .txt)
                    // or a picture that isn't one / won't decode can't be kept.
                    let keepable = !matches!(*problem, lime_slsk::verify::Problem::NotText | lime_slsk::verify::Problem::NotImage);
                    // Rejected: the facts on a second line, actions at the right,
                    // Details (raw data) expanded below on request.
                    let tx0 = m + px(42.0);
                    let det = if f.show_details { super::details_text(j, f) } else { None };
                    let dw = cr.right - m - px(8.0) - tx0 - px(16.0);
                    let dh = det.as_ref().map(|t| draw::text_h(dc, t, dw, Font::Normal) + px(16.0)).unwrap_or(0);
                    let fh = px(TFILE_H + 22.0) + dh;
                    if y + fh >= 0 && y < cr.bottom {
                        let warn = win::rgb(0xF0, 0x6A, 0x4A);
                        let tx = m + px(30.0);
                        g.rect(tx as f32, y as f32, (cr.right - m - tx) as f32, fh as f32, Fill::A(crate::gfx::argb(skin::mix(warn, sk.list_bg, 0.9))));
                        // Actions (right to left).
                        let mut ax = cr.right - m - px(4.0);
                        let acts = [(if f.show_details { "Hide Details" } else { "Details" }, Hit::FileDetails(i, k)), ("Find another copy", Hit::FileFindOther(i, k)), ("Delete", Hit::FileDelete(i, k)), ("Keep anyway", Hit::FileKeep(i, k))];
                        let acts = &acts[..if keepable { 4 } else { 3 }];
                        // A rejected folder picture: no other copy to look for.
                        let acts: Vec<(&str, Hit)> = acts.iter().copied().filter(|(_, h)| !(f.is_image() && matches!(h, Hit::FileFindOther(..)))).collect();
                        for (n, &(label, hit)) in acts.iter().enumerate() {
                            let lw = draw::measure(dc, label, Font::Bold);
                            // The Details toggle keeps the width of its longer
                            // label: nothing left of it moves when it flips.
                            let slot = if n == 0 { draw::measure(dc, "Hide Details", Font::Bold) } else { lw };
                            let r = RECT { left: ax - lw, top: y + px(1.0), right: ax, bottom: y + px(TFILE_H) - px(1.0) };
                            line(dc, label, r.left, y, r.right + px(2.0), y + px(TFILE_H), if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
                            cx.content(r, hit);
                            ax -= slot + px(14.0);
                        }
                        // "Rejected" in the state column of the other rows.
                        let bx = tx + px(310.0).max((cr.right - tx - m) / 3 + px(10.0));
                        let d = px(13.0);
                        crate::status::icon_failed(g, tx as f32, (y + (px(TFILE_H) - d) / 2) as f32, d as f32);
                        line(dc, f.name(), tx + px(20.0), y, bx - px(10.0), y + px(TFILE_H), sk.row_text, Font::Normal, DT_LEFT);
                        line(dc, "Rejected", bx, y, ax, y + px(TFILE_H), warn, Font::Bold, DT_LEFT);
                        line(dc, &format!("{}: {reason}", f.name()), tx + px(12.0), y + px(TFILE_H), cr.right - m, y + px(TFILE_H + 20.0), skin::mix(warn, sk.row_text, 0.35), Font::Normal, DT_LEFT);
                        if let Some(t) = &det {
                            let by = y + px(TFILE_H + 22.0);
                            g.rrect(tx0 as f32, by as f32, (dw + px(16.0)) as f32, (dh - px(6.0)) as f32, px(4.0) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.45)), Some(skin::mix(sk.list_bg, warn, 0.35)));
                            let mut r = RECT { left: tx0 + px(8.0), top: by + px(5.0), right: tx0 + px(8.0) + dw, bottom: by + dh };
                            win::text(dc, t, &mut r, skin::mix(sk.row_text, sk.list_bg, 0.2), skin::font(Font::Normal), DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL);
                        }
                        g.rect(tx as f32, (y + fh - 1) as f32, (cr.right - m - tx) as f32, 1.0, Fill::A(crate::gfx::wa(10)));
                    }
                    trows.push((y + scroll, y + fh + scroll, i, Some(k)));
                    y += fh;
                    prev_wait = None;
                    continue;
                }
                let fh = px(TFILE_H);
                if y + fh >= 0 && y < cr.bottom {
                    let tx = m + px(30.0);
                    if k % 2 == 1 {
                        row_bg(dc, RECT { left: tx - px(6.0), top: y, right: cr.right - m, bottom: y + fh }, true, false, false);
                    }
                    // Like the song list: a status icon, the name, then
                    // plain columns (format, length) and the size. Normal
                    // text for files that are fine; only problems take a
                    // colour.
                    let d = px(13.0);
                    let (ix, iy) = (tx as f32, (y + (fh - d) / 2) as f32);
                    line(dc, f.name(), tx + px(20.0), y, tx + px(300.0).max((cr.right - tx - m) / 3), y + fh, sk.row_text, Font::Normal, DT_LEFT);
                    let bx = tx + px(310.0).max((cr.right - tx - m) / 3 + px(10.0));
                    let total = f.info.as_ref().and_then(|i| i.size).unwrap_or(f.size).max(1);
                    let end = cr.right - m - px(80.0);
                    let warn = win::rgb(0xF2, 0xB2, 0x2E);
                    let bad = win::rgb(0xF0, 0x6A, 0x4A);
                    let mut wait = None;
                    match (f.state(), &f.check) {
                        (Some(DownloadState::Completed), model::Check::Passed(sum)) => {
                            crate::status::icon_check(g, ix, iy, d as f32);
                            let (fmt, len, notes) = model::check_columns(sum);
                            line(dc, &fmt, bx, y, bx + px(104.0), y + fh, sk.row_text, Font::Normal, DT_LEFT);
                            line(dc, &len, bx + px(104.0), y, bx + px(140.0), y + fh, sk.row_text, Font::Normal, DT_RIGHT);
                            line(dc, &notes, bx + px(150.0), y, end, y + fh, sk.dim, Font::Normal, DT_LEFT);
                        }
                        (Some(DownloadState::Completed), model::Check::Kept) => {
                            crate::status::icon_warn(g, ix, iy, d as f32);
                            line(dc, "Kept anyway", bx, y, end, y + fh, warn, Font::Normal, DT_LEFT);
                        }
                        (Some(DownloadState::Completed), model::Check::Deleted) => {
                            crate::status::icon_failed(g, ix, iy, d as f32);
                            line(dc, "Rejected and deleted", bx, y, end, y + fh, bad, Font::Normal, DT_LEFT);
                        }
                        // Being checked: the icon says it; the folder line
                        // counts them ("checking 4 files…").
                        (Some(DownloadState::Completed), _) => crate::status::icon_busy(g, ix, iy, d as f32),
                        (Some(DownloadState::Failed { reason }), _) => {
                            crate::status::icon_failed(g, ix, iy, d as f32);
                            line(dc, &format!("Failed: {reason}"), bx, y, end, y + fh, bad, Font::Normal, DT_LEFT);
                        }
                        (Some(DownloadState::Cancelled), _) => {
                            crate::status::icon_wait(g, ix, iy, d as f32);
                            line(dc, "Cancelled", bx, y, end, y + fh, sk.dim, Font::Normal, DT_LEFT);
                        }
                        (Some(DownloadState::Transferring), _) => {
                            crate::status::icon_download(g, ix, iy, d as f32);
                            let frac = f.done() as f32 / total as f32;
                            draw::bar(g, bx, y + (fh - px(8.0)) / 2, px(140.0), px(8.0), frac, skin::mix(draw::teal(), win::rgb(255, 255, 255), 0.25), skin::mix(draw::teal(), draw::black(), 0.3));
                            line(dc, &f.state_text(), bx + px(150.0), y, end, y + fh, sk.row_text, Font::Normal, DT_LEFT);
                        }
                        // Waiting (queued, connecting, retrying): dim.
                        _ => {
                            crate::status::icon_wait(g, ix, iy, d as f32);
                            let st = f.state_text();
                            if prev_wait.as_deref() != Some(st.as_str()) {
                                line(dc, &st, bx, y, end, y + fh, sk.dim, Font::Normal, DT_LEFT);
                            }
                            wait = Some(st);
                        }
                    }
                    prev_wait = wait;
                    line(dc, &model::fmt_size(total), cr.right - m - px(76.0), y, cr.right - m, y + fh, sk.dim, Font::Normal, DT_RIGHT);
                }
                trows.push((y + scroll, y + fh + scroll, i, Some(k)));
                y += fh;
            }
            y += px(8.0);
        }
    }
    s.trows = trows;
    s.content_h = y + scroll + px(20.0);
}

unsafe fn paint_uploads(dc: HDC, g: &G, cr: &RECT, s: &mut St, _cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let scroll = s.scroll[2];
    let mut y = head_h(s) + px(8.0) - scroll;
    if s.uploads.is_empty() {
        let mut r = RECT { left: m, top: y + px(40.0), right: cr.right - m, bottom: y + px(140.0) };
        win::text(dc, "Nobody is downloading from you right now.", &mut r, sk.dim, skin::font(Font::Big), DT_CENTER | DT_WORDBREAK);
    }
    for u in s.uploads.iter().rev() {
        let fh = px(TFILE_H);
        line(dc, &u.user, m, y, m + px(140.0), y + fh, sk.row_text, Font::Bold, DT_LEFT);
        let name = lime_slsk::model::base_name(&u.remote_path);
        line(dc, name, m + px(150.0), y, cr.right - m - px(360.0), y + fh, sk.row_text, Font::Normal, DT_LEFT);
        let frac = u.bytes_done as f32 / u.size.max(1) as f32;
        draw::bar(g, cr.right - m - px(350.0), y + px(8.0), px(140.0), px(8.0), frac, sk.accent_hi, sk.accent_lo);
        let st = match &u.state {
            lime_slsk::UploadState::Queued => "Queued".to_string(),
            lime_slsk::UploadState::Requested => "Requested".into(),
            lime_slsk::UploadState::Transferring => "Uploading".into(),
            lime_slsk::UploadState::Completed => "Completed".into(),
            lime_slsk::UploadState::Failed { reason } => format!("Failed: {reason}"),
            lime_slsk::UploadState::Cancelled => "Cancelled".into(),
        };
        line(dc, &st, cr.right - m - px(200.0), y, cr.right - m, y + fh, sk.dim, Font::Normal, DT_LEFT);
        y += fh;
    }
    s.content_h = y + scroll + px(20.0);
}

const AGREEMENT: &[&str] = &[
    "Soulseek is a third-party peer-to-peer network with its own rules and community guidelines. Lime is not affiliated with it; Lime only connects you to it.",
    "Searches and downloads happen directly between you and other users. Lime\u{2019}s authors do not host, provide, index or check any content on the network and are not responsible for how you use it.",
    "You are responsible for complying with copyright law and the other laws of your country for everything you download or share.",
    "Sharing is off unless you turn it on in Preferences \u{25B8} Soulseek \u{25B8} Sharing. While you are connected, other users can see your username and IP address.",
];

unsafe fn paint_agreement(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let scroll = s.scroll[0];
    let cw = (cr.right - 2 * px(40.0)).min(px(640.0));
    let x = (cr.right - cw) / 2;
    let mut y = px(36.0) - scroll;
    // Emblem: lock in a glossy disc.
    let d = px(58.0);
    g.ellipse(x as f32, y as f32, d as f32, d as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.35), skin::mix(sk.list_bg, draw::black(), 0.4)), Some(skin::mix(sk.accent, draw::black(), 0.3)));
    g.ellipse(x as f32 + 4.0, y as f32 + 3.0, d as f32 - 8.0, (d / 2) as f32, Fill::VA(crate::gfx::wa(60), crate::gfx::wa(4)), None);
    draw::padlock(g, (x + d / 2) as f32, (y + d / 2 + px(3.0)) as f32, 2.0, sk.accent_hi);
    let tx = x + d + px(18.0);
    line(dc, "Soulseek", tx, y + px(4.0), x + cw, y + px(30.0), sk.accent, Font::Big, DT_LEFT);
    line(dc, "Search the Soulseek network and download music shared by other users.", tx, y + px(30.0), x + cw, y + px(50.0), sk.dim, Font::Normal, DT_LEFT);
    y += d + px(24.0);
    line(dc, "Before you enable Soulseek", x, y, x + cw, y + px(20.0), sk.row_text, Font::Bold, DT_LEFT);
    y += px(28.0);
    for p in AGREEMENT {
        g.ellipse(x as f32 + 2.0, (y + px(5.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(draw::teal()), None);
        y += para(dc, p, x + px(18.0), y, cw - px(18.0), sk.row_text, Font::Normal) + px(12.0);
    }
    y += px(6.0);
    let r = draw::checkbox(dc, g, x, y, s.agree, cx.hot(Hit::Agree), "I understand and agree", Font::Bold);
    cx.content(r, Hit::Agree);
    y += px(34.0);
    let r = draw::pill(dc, g, x, y, "Enable Soulseek", if s.agree { Pill::Primary } else { Pill::Disabled }, cx.hot(Hit::Enable));
    if s.agree {
        cx.content(r, Hit::Enable);
    }
    y += px(34.0);
    let note = format!("Agreement version {}. You can turn Soulseek off again at any time in Preferences \u{25B8} Soulseek.", config::TERMS_VERSION);
    y += para(dc, &note, x, y, cw, sk.dim, Font::Normal);
    s.content_h = y + scroll + px(30.0);
}

unsafe fn paint_login(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx, focus: HWND) {
    let sk = skin::cur();
    let m = margin();
    line(dc, "Soulseek", m, px(8.0), m + px(160.0), px(38.0), sk.accent, Font::Big, DT_LEFT);
    let tw = draw::measure(dc, "Soulseek", Font::Big);
    let st = conn::status();
    let lx = m + tw + px(20.0);
    draw::light(g, lx as f32, px(23.0) as f32, status_color(&st));
    line(dc, &st.text(), lx + px(12.0), px(12.0), cr.right - m, px(34.0), skin::mix(sk.row_text, sk.list_bg, 0.15), Font::Normal, DT_LEFT);
    g.rect(0.0, px(48.0) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.6)));
    let cw = (cr.right - 2 * m).min(px(560.0));
    let mut y = px(66.0);
    line(dc, "Sign in to Soulseek", m, y, m + cw, y + px(20.0), sk.row_text, Font::Bold, DT_LEFT);
    y += px(24.0);
    para(dc, "Use your Soulseek username and password. The Soulseek server registers a new username the first time it is used. With \u{201C}Remember me\u{201D} your password is encrypted for your Windows account (never stored as plain text).", m, y, cw, sk.dim, Font::Normal);
    let (ru, rp) = login_fields();
    line(dc, "Username", m, ru.top, ru.left - px(10.0), ru.bottom, sk.row_text, Font::Normal, DT_LEFT);
    line(dc, "Password", m, rp.top, rp.left - px(10.0), rp.bottom, sk.row_text, Font::Normal, DT_LEFT);
    field(g, ru, focus == s.edit_user);
    field(g, rp, focus == s.edit_pass);
    let mut y = rp.bottom + px(14.0);
    let r = draw::checkbox(dc, g, ru.left, y, s.remember_ui, cx.hot(Hit::Remember), "Remember me on this computer", Font::Normal);
    cx.fixed(r, Hit::Remember);
    y += px(32.0);
    let busy = matches!(st, conn::Status::Connecting);
    let r = draw::pill(dc, g, ru.left, y, if busy { "Connecting\u{2026}" } else { "Connect" }, if busy { Pill::Disabled } else { Pill::Primary }, cx.hot(Hit::Login));
    if !busy {
        cx.fixed(r, Hit::Login);
    }
    let r2 = draw::pill(dc, g, r.right + px(6.0), y, "Preferences\u{2026}", Pill::Normal, cx.hot(Hit::Prefs));
    cx.fixed(r2, Hit::Prefs);
    y += px(36.0);
    if let conn::Status::Error(e) = &st {
        para(dc, e, ru.left, y, cw - (ru.left - m), win::rgb(0xF0, 0x6A, 0x4A), Font::Normal);
        y += px(24.0);
    }
    if !s.note.is_empty() {
        para(dc, &s.note, ru.left, y, cw - (ru.left - m), sk.dim, Font::Normal);
        y += px(24.0);
    }
    if super::mock::enabled() {
        para(dc, "Test mode (LIME_SLSK_MOCK=1): connects to a local mock server on 127.0.0.1 only.", ru.left, y, cw - (ru.left - m), draw::teal(), Font::Normal);
    }
    s.content_h = 0;
}

fn update_scrollbar(h: HWND) {
    let Some((content, scroll)) = with(|s| (s.content_h, s.scroll())) else { return };
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    let si = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, nMin: 0, nMax: content.max(1) - 1, nPage: cr.bottom.max(1) as u32, nPos: scroll, nTrackPos: 0 };
    unsafe { windows_sys::Win32::UI::Controls::SetScrollInfo(h, SB_VERT, &si, 1) };
}

fn scroll_to(h: HWND, y: i32) {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    with(|s| {
        let t = s.tab as usize;
        let t = if s.page() == Page::Main { t } else { 0 };
        s.scroll[t] = y.clamp(0, (s.content_h - cr.bottom).max(0));
    });
    unsafe { InvalidateRect(h, null(), 0) };
}

// ---------------------------------------------------------------- input --

fn hit_at(x: i32, y: i32) -> Option<Hit> {
    with(|s| {
        if let Some(r) = s.picker_rect.filter(|r| s.page() == Page::Main && in_rect(r, x, y)) {
            let _ = r;
            return s.picker_hits.iter().rev().find(|(r, _)| in_rect(r, x, y)).map(|(_, h)| *h);
        }
        let header = y < head_h(s) || s.page() == Page::Login;
        let yy = if header { y } else { y + s.scroll() };
        s.hits.iter().rev().find(|(r, _, fixed)| *fixed == header && x >= r.left && x < r.right && yy >= r.top && yy < r.bottom).map(|(_, h, _)| *h)
    })
    .flatten()
}

fn in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Client point over the open cover picker (it swallows clicks).
fn over_picker(x: i32, y: i32) -> bool {
    with(|s| s.page() == Page::Main && s.picker_rect.is_some_and(|r| in_rect(&r, x, y))).unwrap_or(false)
}

/// Results row under client y (search tab).
fn result_row_at(y: i32) -> Option<usize> {
    with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Search || y < head_h(s) {
            return None;
        }
        row_index_at(s, y - rows_top(s) + s.scroll[0])
    })
    .flatten()
}

fn transfer_row_at(y: i32) -> Option<(usize, Option<usize>)> {
    with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Transfers || y < head_h(s) {
            return None;
        }
        let yy = y + s.scroll[1];
        s.trows.iter().find(|(t, b, _, _)| yy >= *t && yy < *b).map(|(_, _, j, f)| (*j, *f))
    })
    .flatten()
}

pub(super) fn popup(items: &[(usize, String, bool, bool)]) -> usize {
    unsafe {
        let m = CreatePopupMenu();
        for (id, t, enabled, checked) in items {
            if *id == 0 {
                AppendMenuW(m, MF_SEPARATOR, 0, null());
                continue;
            }
            let s = w(t);
            let mut f = MF_STRING;
            if !enabled {
                f |= MF_GRAYED;
            }
            if *checked {
                f |= MF_CHECKED;
            }
            AppendMenuW(m, f, *id, s.as_ptr());
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, ui(|u| u.main), null()) as usize;
        DestroyMenu(m);
        cmd
    }
}

fn filter_changed() {
    super::save_cfg();
    super::rebuild();
}

fn click(hit: Hit) {
    match hit {
        Hit::Agree => {
            with(|s| s.agree = !s.agree);
        }
        Hit::Enable => super::accept_terms(),
        Hit::Remember => {
            with(|s| s.remember_ui = !s.remember_ui);
        }
        Hit::Login => submit_login(),
        Hit::Connect => {
            if with(|s| super::have_password(&s.cfg)).unwrap_or(false) {
                super::connect_saved();
            } else {
                super::conn::disconnect();
            }
        }
        Hit::Disconnect => super::disconnect(),
        Hit::Prefs => super::prefs::open(false),
        Hit::Tab(t) => {
            with(|s| s.tab = t);
            sync_children();
        }
        Hit::DoSearch => submit_search(),
        Hit::History => {
            let hist = with(|s| s.cfg.history.clone()).unwrap_or_default();
            let mut items: Vec<(usize, String, bool, bool)> = hist.iter().enumerate().map(|(i, h)| (i + 1, h.clone(), true, false)).collect();
            items.push((0, String::new(), false, false));
            items.push((999, "Clear Search History".into(), true, false));
            match popup(&items) {
                0 => {}
                999 => {
                    with(|s| s.cfg.history.clear());
                    super::save_cfg();
                }
                k => {
                    if let Some(q) = hist.get(k - 1) {
                        with(|s| s.complete_override = None);
                        super::start_search(q, Vec::new(), String::new());
                    }
                }
            }
        }
        Hit::Lossless => {
            with(|s| s.cfg.filter.lossless = !s.cfg.filter.lossless);
            filter_changed();
        }
        Hit::FreeSlot => {
            with(|s| s.cfg.filter.free_slot = !s.cfg.filter.free_slot);
            filter_changed();
        }
        Hit::Complete => {
            // Albums <-> files; the choice is remembered (soulseek.json).
            with(|s| {
                s.cfg.filter.complete = !s.albums_mode();
                s.complete_override = None;
                s.scroll[0] = 0;
                s.hover_row = None;
            });
            filter_changed();
        }
        Hit::Bitrate => {
            let cur = with(|s| s.cfg.filter.min_bitrate).unwrap_or(0);
            let items: Vec<_> = config::BITRATES.iter().enumerate().map(|(i, b)| (i + 1, if *b == 0 { "Any bitrate".to_string() } else { format!("At least {b} kbps (lossy files)") }, true, *b == cur)).collect();
            if let Some(b) = popup(&items).checked_sub(1).and_then(|i| config::BITRATES.get(i)) {
                with(|s| s.cfg.filter.min_bitrate = *b);
                filter_changed();
            }
        }
        Hit::Quality => {
            let cur = with(|s| s.cfg.filter.min_quality).unwrap_or(0);
            let items: Vec<_> = config::QUALITIES.iter().enumerate().map(|(i, q)| (i + 1, if i == 0 { "Any sample rate / bit depth".to_string() } else { format!("At least {} (bits/kHz)", q.0) }, true, i == cur)).collect();
            if let Some(i) = popup(&items).checked_sub(1) {
                with(|s| s.cfg.filter.min_quality = i.min(3));
                filter_changed();
            }
        }
        Hit::Queue => {
            let cur = with(|s| s.cfg.filter.max_queue).unwrap_or(0);
            let items: Vec<_> = config::QUEUES.iter().enumerate().map(|(i, q)| (i + 1, if *q == 0 { "Any queue length".to_string() } else { format!("At most {q} waiting") }, true, *q == cur)).collect();
            if let Some(q) = popup(&items).checked_sub(1).and_then(|i| config::QUEUES.get(i)) {
                with(|s| s.cfg.filter.max_queue = *q);
                filter_changed();
            }
        }
        Hit::Sort(o) => {
            with(|s| {
                s.cfg.sort = o.name().into();
                model::sort_cands(&mut s.cands, o);
                model::sort_files(&mut s.files, o);
                layout_rows_in(s);
            });
            super::save_cfg();
        }
        Hit::ClearWanted => {
            with(|s| {
                s.wanted.clear();
                s.wanted_label.clear();
            });
            sync_children();
            super::rebuild();
        }
        Hit::RowDownload(i) => {
            let v = with(|s| s.cands.get(i).and_then(|c| model::folder_view(&s.jobs, &c.c.user, &c.c.dir))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::download_cand(i),
            }
        }
        Hit::FileDownload(i) => {
            let v = with(|s| s.files.get(i).and_then(|h| model::file_view(&s.jobs, &h.user, &h.file.path))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::download_file_row(i),
            }
        }
        Hit::DownloadSelected => super::download_files_sel(),
        Hit::ClearFinished => super::clear_finished(),
        Hit::OpenDownloads => {
            if let Some(d) = with(|s| s.cfg.download_dir()) {
                super::open_path(&d);
            }
        }
        Hit::JobCancel(i) => super::job_cancel(i),
        Hit::JobRetry(i) => super::job_retry(i),
        Hit::JobOpen(i) => super::job_open_folder(i),
        Hit::BrowseBack => super::browse::back(),
        Hit::BrowseUp => super::browse::up(),
        Hit::BrowseDlSel => super::browse::download_selected(),
        Hit::BrowseDlFolder => {
            let v = with(|s| s.browse.as_ref().and_then(|b| model::folder_view(&s.jobs, &b.user, &b.sel_dir))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::browse::download_folder(),
            }
        }
        Hit::BrowseRetry => super::browse::retry(),
        Hit::CoversLoad(i) => {
            if let Some(c) = super::cand(i) {
                let key = (c.c.user.clone(), c.c.dir.clone());
                if let Some(cl) = conn::client() {
                    cl.browse_folder(&key.0, &key.1);
                    with(|s| s.browse_req.insert(key));
                }
            }
        }
        Hit::CoverTick(i, k) => {
            if let Some(c) = super::cand(i) {
                if let Some(f) = c.c.files.get(k) {
                    super::toggle_pick(&c.c.user, &c.c.dir, &f.path, f.size);
                }
            }
        }
        Hit::CoverPreview(i, k) => {
            if let Some(c) = super::cand(i) {
                if let Some(f) = c.c.files.get(k) {
                    super::open_picker(&c.c.user, &c.c.dir, Some((f.path.clone(), f.size)));
                }
            }
        }
        Hit::FlatPreview(i) => {
            if let Some(h) = with(|s| s.files.get(i).cloned()).flatten() {
                super::open_picker(&h.user, h.dir(), Some((h.file.path.clone(), h.file.size)));
            }
        }
        Hit::BrowsePreview(i) => super::browse::preview(i),
        Hit::JobChooseCover(i) => super::job_choose_cover(i),
        Hit::PickerClose => super::close_picker(),
        Hit::PickerUse => super::picker_use(),
        Hit::PickerHidden => {}
        Hit::PickerFocus(k) => {
            let f = with(|s| s.picker.as_ref().and_then(|p| super::choices_in(s, &p.user, &p.dir).candidates.get(k).cloned())).flatten();
            if let Some(f) = f {
                super::picker_focus(f.path, f.size);
            }
        }
        Hit::JobImport(i) => {
            // The delivered folder (only checked files), else staging.
            if let Some(d) = with(|s| s.jobs.get(i).map(|j| if j.delivered { j.deliver_to.clone().unwrap_or(j.dest.clone()) } else { j.dest.clone() })).flatten() {
                super::import_folder(d);
            }
        }
        Hit::FileKeep(i, k) => super::file_keep(i, k),
        Hit::FileDelete(i, k) => super::file_delete(i, k),
        Hit::FileFindOther(i, k) => super::file_find_other(i, k),
        Hit::FileDetails(i, k) => super::file_details(i, k),
    }
    super::refresh();
}

/// A progress pill was clicked: Cancel / Show in Transfers while it runs;
/// open the folder when done; Details / Retry after a problem.
pub(super) fn dl_click(v: model::DlView) {
    if v.job == usize::MAX {
        return;
    }
    let show = |job: usize| {
        with(|s| {
            s.tab = Tab::Transfers;
            if let Some(j) = s.jobs.get_mut(job) {
                j.open = true;
            }
        });
        sync_children();
    };
    if v.active() {
        match popup(&[(1, "&Cancel Download".into(), true, false), (2, "Show in &Transfers".into(), true, false)]) {
            1 => match v.file {
                Some(k) => super::file_cancel(v.job, k),
                None => super::job_cancel(v.job),
            },
            2 => show(v.job),
            _ => {}
        }
        return;
    }
    match (v.kind, v.file) {
        (model::DlKind::Done, _) => super::job_open_folder(v.job),
        (_, Some(k)) => {
            let rejected = with(|s| s.jobs.get(v.job).and_then(|j| j.files.get(k)).is_some_and(|f| f.check.rejected())).unwrap_or(false);
            if rejected {
                super::file_details(v.job, k);
            } else {
                match popup(&[(1, "&Retry".into(), true, false), (2, "Show in &Transfers".into(), true, false)]) {
                    1 => super::file_retry(v.job, k),
                    2 => show(v.job),
                    _ => {}
                }
            }
        }
        (_, None) => {
            let failed = with(|s| s.jobs.get(v.job).is_some_and(|j| j.failed_count() > 0)).unwrap_or(false);
            let mut items = vec![(2, "Show in &Transfers".to_string(), true, false)];
            if failed {
                items.insert(0, (1, "&Retry Failed Files".to_string(), true, false));
            }
            match popup(&items) {
                1 => super::job_retry(v.job),
                2 => show(v.job),
                _ => {}
            }
        }
    }
}

fn submit_search() {
    let Some(e) = with(|s| s.edit_search) else { return };
    let q = get_text(e);
    // A new query typed by hand drops the missing-tracks ranking.
    let keep = with(|s| s.query == q.trim()).unwrap_or(false);
    let (wanted, label) = if keep { with(|s| (s.wanted.clone(), s.wanted_label.clone())).unwrap_or_default() } else { (Vec::new(), String::new()) };
    if !keep {
        // Back to the user's own albums/files choice.
        with(|s| s.complete_override = None);
    }
    super::start_search(&q, wanted, label);
}

fn submit_login() {
    let Some((eu, ep, remember)) = with(|s| (s.edit_user, s.edit_pass, s.remember_ui)) else { return };
    let user = get_text(eu);
    let pass = get_text(ep);
    set_text(ep, "");
    super::login(user, pass, remember);
}

/// Click on a result row: select (Ctrl toggles files), disclosure toggles.
fn row_click(ri: usize, x: i32, double: bool) {
    let ctrl = unsafe { GetKeyState(0x11) } < 0;
    let m = margin();
    let mut download = None;
    let mut cover_act: Option<(String, String, lime_slsk::FileEntry, bool)> = None;
    with(|s| {
        let Some(r) = s.rows.get(ri).copied() else { return };
        match r {
            RowRef::Flat(i) => {
                let shift = unsafe { GetKeyState(0x10) } < 0;
                let Some(key) = s.files.get(i).map(|f| f.key()) else { return };
                let anchor = s.fanchor.as_ref().and_then(|a| s.files.iter().position(|f| &f.key() == a));
                if shift && anchor.is_some() {
                    let a = anchor.unwrap_or(i);
                    if !ctrl {
                        s.fsel.clear();
                    }
                    for f in &s.files[a.min(i)..=a.max(i)] {
                        s.fsel.insert(f.key());
                    }
                } else if ctrl {
                    if !s.fsel.remove(&key) {
                        s.fsel.insert(key.clone());
                    }
                    s.fanchor = Some(key);
                } else {
                    if !(double && s.fsel.contains(&key)) {
                        s.fsel.clear();
                        s.fsel.insert(key.clone());
                    }
                    s.fanchor = Some(key);
                }
                if double {
                    download = Some(usize::MAX / 2 - 1);
                }
                return;
            }
            RowRef::Group(i) => {
                let key = s.cands[i].key();
                if x < m + px(14.0) {
                    if !s.expanded.remove(&key) {
                        s.expanded.insert(key.clone());
                    }
                } else if double {
                    download = Some(i);
                }
                if s.sel.as_ref() != Some(&key) {
                    s.sel_files.clear();
                }
                s.sel = Some(key);
                s.sel_files.clear();
            }
            RowRef::CoversHead(_) => return,
            RowRef::Cover(i, k) => {
                let c = &s.cands[i];
                let f = c.c.files[k].clone();
                cover_act = Some((c.c.user.clone(), c.c.dir.clone(), f, double));
                return;
            }
            RowRef::File(i, k) => {
                let key = s.cands[i].key();
                let path = s.cands[i].c.files[k].path.clone();
                if s.sel.as_ref() != Some(&key) || !ctrl {
                    s.sel_files.clear();
                }
                s.sel = Some(key);
                if ctrl && s.sel_files.contains(&path) {
                    s.sel_files.remove(&path);
                } else {
                    s.sel_files.insert(path);
                }
                if double {
                    download = Some(usize::MAX - i);
                }
            }
        }
        layout_rows_in(s);
    });
    if let Some((user, dir, f, double)) = cover_act {
        // Click ticks the candidate; double-click previews it.
        if double {
            super::open_picker(&user, &dir, Some((f.path, f.size)));
        } else {
            super::toggle_pick(&user, &dir, &f.path, f.size);
        }
        super::refresh();
        return;
    }
    // Double-click on a files view cover row: preview, not download.
    if download == Some(usize::MAX / 2 - 1) {
        let cover = with(|s| s.fanchor.as_ref().and_then(|k| s.files.iter().find(|f| &f.key() == k).filter(|f| f.cover).cloned())).flatten();
        if let Some(h) = cover {
            super::open_picker(&h.user, h.dir(), Some((h.file.path.clone(), h.file.size)));
            super::refresh();
            return;
        }
    }
    match download {
        Some(i) if i == usize::MAX / 2 - 1 => super::download_files_sel(),
        Some(i) if i > usize::MAX / 2 => super::download_selected(usize::MAX - i),
        Some(i) => super::download_cand(i),
        None => {}
    }
    super::refresh();
}

/// Files view context menu.
fn flat_menu(i: usize) {
    let Some((n, user, dir)) = with(|s| {
        let h = s.files.get(i)?;
        let key = h.key();
        let (user, dir) = (h.user.clone(), h.dir().to_string());
        if !s.fsel.contains(&key) {
            s.fsel.clear();
            s.fsel.insert(key.clone());
            s.fanchor = Some(key);
        }
        Some((s.fsel.len(), user, dir))
    })
    .flatten() else {
        return;
    };
    super::refresh();
    let connected = conn::client().is_some();
    let items = vec![
        (1, if n == 1 { "&Download File".to_string() } else { format!("&Download {n} Files") }, connected, false),
        (2, "Download &Whole Folder".to_string(), connected, false),
        (0, String::new(), false, false),
        (3, "&Browse User\u{2019}s Folder".to_string(), connected, false),
        (4, if n == 1 { "&Copy Path".to_string() } else { "&Copy Paths".to_string() }, true, false),
    ];
    match popup(&items) {
        1 => super::download_files_sel(),
        2 => super::download_whole_folder(&user, &dir),
        3 => super::browse::open(&user, &dir),
        4 => super::copy_file_paths(),
        _ => {}
    }
}

fn row_menu(ri: usize) {
    if let Some(RowRef::Flat(i)) = with(|s| s.rows.get(ri).copied()).flatten() {
        flat_menu(i);
        return;
    }
    if let Some(RowRef::Cover(i, k)) = with(|s| s.rows.get(ri).copied()).flatten() {
        let Some(c) = super::cand(i) else { return };
        let Some(f) = c.c.files.get(k).cloned() else { return };
        let ticked = with(|s| s.cover_pick.get(&c.key()).is_some_and(|(r, _)| *r == f.path)).unwrap_or(false);
        let items = vec![(1, "&Preview".to_string(), conn::client().is_some(), false), (2, if ticked { "&Don\u{2019}t Use as Cover".to_string() } else { "&Use as Cover".to_string() }, true, ticked)];
        match popup(&items) {
            1 => super::open_picker(&c.c.user, &c.c.dir, Some((f.path.clone(), f.size))),
            2 => super::toggle_pick(&c.c.user, &c.c.dir, &f.path, f.size),
            _ => {}
        }
        super::refresh();
        return;
    }
    let Some((ci, nsel, on_file)) = with(|s| {
        let r = s.rows.get(ri).copied()?;
        let (ci, path) = match r {
            RowRef::Group(i) | RowRef::CoversHead(i) | RowRef::Cover(i, _) => (i, None),
            RowRef::File(i, k) => (i, Some(s.cands[i].c.files[k].path.clone())),
            RowRef::Flat(_) => return None,
        };
        let key = s.cands[ci].key();
        if s.sel.as_ref() != Some(&key) {
            s.sel = Some(key);
            s.sel_files.clear();
        }
        if let Some(p) = &path {
            if !s.sel_files.contains(p) {
                s.sel_files.clear();
                s.sel_files.insert(p.clone());
            }
        }
        Some((ci, s.sel_files.len(), path.is_some()))
    })
    .flatten() else {
        return;
    };
    super::refresh();
    let connected = conn::client().is_some();
    let items = vec![
        (1, "&Download Folder".to_string(), connected, false),
        (2, format!("Download &Selected Files ({nsel})"), connected && on_file && nsel > 0, false),
        (0, String::new(), false, false),
        (3, "&Browse User\u{2019}s Folder".to_string(), connected, false),
        (4, "&Copy Path".to_string(), true, false),
    ];
    match popup(&items) {
        1 => super::download_cand(ci),
        2 => super::download_selected(ci),
        3 => super::browse_folder(ci),
        4 => super::copy_path(ci),
        _ => {}
    }
}

fn transfer_menu(j: usize, f: Option<usize>) {
    let has_cover = with(|s| s.jobs.get(j).is_some_and(|x| x.cover.is_some())).unwrap_or(false);
    let items = vec![
        (1, "&Cancel".to_string(), true, false),
        (2, "&Retry".to_string(), true, false),
        (0, String::new(), false, false),
        (4, "Choose &Cover\u{2026}".to_string(), has_cover, false),
        (3, "&Open Folder".to_string(), true, false),
    ];
    match (popup(&items), f) {
        (4, _) => super::job_choose_cover(j),
        (1, Some(k)) => super::file_cancel(j, k),
        (1, None) => super::job_cancel(j),
        (2, Some(k)) => super::file_retry(j, k),
        (2, None) => super::job_retry(j),
        (3, _) => super::job_open_folder(j),
        _ => {}
    }
    super::refresh();
}

fn key_nav(vk: u16) -> bool {
    let mut act = None;
    let handled = with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Search {
            return false;
        }
        if !s.albums_mode() {
            if s.files.is_empty() {
                return false;
            }
            let n = s.files.len();
            let cur = s.fanchor.as_ref().and_then(|k| s.files.iter().position(|f| &f.key() == k));
            match vk {
                0x26 | 0x28 => {
                    let i = match (cur, vk) {
                        (None, _) => 0,
                        (Some(i), 0x26) => i.saturating_sub(1),
                        (Some(i), _) => (i + 1).min(n - 1),
                    };
                    let k = s.files[i].key();
                    s.fsel.clear();
                    s.fsel.insert(k.clone());
                    s.fanchor = Some(k);
                    act = Some(("flat", i));
                }
                0x0D if !s.fsel.is_empty() => act = Some(("flat-download", 0)),
                _ => return false,
            }
            return true;
        }
        if s.cands.is_empty() {
            return false;
        }
        let cur = s.sel.as_ref().and_then(|k| s.cands.iter().position(|c| &c.key() == k));
        match vk {
            0x26 | 0x28 => {
                let n = s.cands.len();
                let i = match (cur, vk) {
                    (None, _) => 0,
                    (Some(i), 0x26) => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(n - 1),
                };
                s.sel = Some(s.cands[i].key());
                s.sel_files.clear();
                act = Some(("show", i));
            }
            0x27 | 0x25 => {
                if let Some(i) = cur {
                    let k = s.cands[i].key();
                    if vk == 0x27 {
                        s.expanded.insert(k);
                    } else {
                        s.expanded.remove(&k);
                    }
                    layout_rows_in(s);
                }
            }
            0x0D => {
                if let Some(i) = cur {
                    act = Some(("download", i));
                }
            }
            _ => return false,
        }
        true
    })
    .unwrap_or(false);
    match act {
        Some(("download", i)) => super::download_cand(i),
        Some(("flat-download", _)) => super::download_files_sel(),
        Some(("flat", i)) => ensure_visible_row(RowRef::Flat(i), px(FLAT_H)),
        Some((_, i)) => ensure_visible(i),
        None => {}
    }
    if handled {
        super::refresh();
    }
    handled
}

fn ensure_visible(ci: usize) {
    ensure_visible_row(RowRef::Group(ci), px(GROUP_H));
}

fn ensure_visible_row(row: RowRef, hgt: i32) {
    let h = with(|s| s.hwnd).unwrap_or(null_mut());
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    with(|s| {
        let Some(r) = s.rows.iter().position(|r| *r == row) else { return };
        let top = s.row_y[r];
        let view = cr.bottom - rows_top(s);
        if top < s.scroll[0] {
            s.scroll[0] = top;
        } else if top + hgt > s.scroll[0] + view {
            s.scroll[0] = top + hgt - view;
        }
    });
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !win::ui_ready() {
        return DefWindowProcW(h, msg, wp, lp);
    }
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(h);
            0
        }
        WM_TIMER if wp == DL_TIMER => {
            let rects = with(|s| std::mem::take(&mut s.dl_anim)).unwrap_or_default();
            if rects.is_empty() || !super::shown() {
                KillTimer(h, DL_TIMER);
            }
            for r in &rects {
                InvalidateRect(h, r, 0);
            }
            0
        }
        WM_SIZE => {
            sync_children();
            let cur = with(|s| s.scroll()).unwrap_or(0);
            scroll_to(h, cur);
            0
        }
        WM_CTLCOLOREDIT => {
            let sk = skin::cur();
            SetTextColor(wp as HDC, sk.field_text);
            SetBkColor(wp as HDC, sk.field_bg);
            win::brush(sk.field_bg) as LRESULT
        }
        WM_COMMAND => {
            // Focus changes repaint the field outlines.
            let code = (wp >> 16) & 0xFFFF;
            if code == EN_SETFOCUS as usize || code == EN_KILLFOCUS as usize {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_SLSK_ENTER => {
            match wp {
                ID_SEARCH => submit_search(),
                ID_USER => {
                    if let Some(p) = with(|s| s.edit_pass) {
                        SetFocus(p);
                    }
                }
                ID_PASS => submit_login(),
                _ => {}
            }
            0
        }
        WM_MOUSEWHEEL => {
            let d = ((wp >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: xy(lp).0, y: xy(lp).1 };
            ScreenToClient(h, &mut pt);
            if with(|s| s.tab == Tab::Browse && s.page() == Page::Main).unwrap_or(false) && super::browse::over_tree(h, pt.x) {
                super::browse::scroll_tree(-d * px(66.0) / 120);
                InvalidateRect(h, null(), 0);
                return 0;
            }
            let cur = with(|s| s.scroll()).unwrap_or(0);
            scroll_to(h, cur - d * px(66.0) / 120);
            0
        }
        WM_VSCROLL => {
            let mut cr: RECT = std::mem::zeroed();
            GetClientRect(h, &mut cr);
            let cur = with(|s| s.scroll()).unwrap_or(0);
            let page = cr.bottom - with(|s| head_h(s)).unwrap_or(0);
            let mut si: SCROLLINFO = std::mem::zeroed();
            si.cbSize = size_of::<SCROLLINFO>() as u32;
            si.fMask = SIF_TRACKPOS;
            GetScrollInfo(h, SB_VERT, &mut si);
            let y = match (wp & 0xFFFF) as i32 {
                0 => cur - px(GROUP_H),
                1 => cur + px(GROUP_H),
                2 => cur - page,
                3 => cur + page,
                5 | 4 => si.nTrackPos,
                6 => 0,
                7 => i32::MAX / 2,
                _ => cur,
            };
            scroll_to(h, y);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let hit = hit_at(x, y);
            let row = if over_picker(x, y) {
                None
            } else if with(|s| s.tab == Tab::Browse && s.page() == Page::Main).unwrap_or(false) {
                super::browse::file_row_at(h, x, y)
            } else {
                result_row_at(y)
            };
            let changed = with(|s| {
                let a = std::mem::replace(&mut s.hover, hit) != hit;
                let b = std::mem::replace(&mut s.hover_row, row) != row;
                a || b
            })
            .unwrap_or(false);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if changed {
                InvalidateRect(h, null(), 0);
            }
            SetCursor(LoadCursorW(null_mut(), if hit.is_some() { IDC_HAND } else { IDC_ARROW }));
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                s.hover = None;
                s.hover_row = None;
            });
            InvalidateRect(h, null(), 0);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            let double = msg == WM_LBUTTONDBLCLK;
            if let Some(hit) = hit_at(x, y) {
                if !double || !matches!(hit, Hit::RowDownload(_) | Hit::FileDownload(_)) {
                    click(hit);
                }
                return 0;
            }
            SetFocus(h);
            if over_picker(x, y) {
                return 0;
            }
            if with(|s| s.tab == Tab::Browse && s.page() == Page::Main).unwrap_or(false) {
                let ctrl = GetKeyState(0x11) < 0;
                let shift = GetKeyState(0x10) < 0;
                super::browse::click(h, x, y, double, ctrl, shift);
            } else if let Some(r) = result_row_at(y) {
                row_click(r, x, double);
            } else if let Some((j, None)) = transfer_row_at(y) {
                with(|s| {
                    if let Some(job) = s.jobs.get_mut(j) {
                        job.open = !job.open;
                    }
                });
                super::refresh();
            } else {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            if over_picker(x, y) {
                return 0;
            }
            if with(|s| s.tab == Tab::Browse && s.page() == Page::Main).unwrap_or(false) {
                super::browse::menu(h, x, y);
            } else if let Some(r) = result_row_at(y) {
                row_menu(r);
            } else if let Some((j, f)) = transfer_row_at(y) {
                transfer_menu(j, f);
            }
            0
        }
        WM_KEYDOWN => {
            if key_nav(wp as u16) {
                return 0;
            }
            let cur = with(|s| s.scroll()).unwrap_or(0);
            let y = match wp as u16 {
                0x21 => cur - px(300.0),
                0x22 => cur + px(300.0),
                0x24 => 0,
                0x23 => i32::MAX / 2,
                _ => return DefWindowProcW(h, msg, wp, lp),
            };
            scroll_to(h, y);
            0
        }
        WM_GETDLGCODE => DLGC_WANTARROWS as LRESULT,
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
