//! The CD import view window: layout, painting (header, release strip,
//! LCD, finish card, track list / rip monitor, setup card, empty tray,
//! settings drawer), hit testing, in-place editing, keyboard, scrollbars.
//!
//! It is drawn in the app's own vocabulary: the track list uses the song
//! list's header cells, row height, stripes, hover and selection
//! ([`crate::skin::Skin::header_item`], [`crate::skin::Skin::row_bg`]); the
//! LCD is laid out exactly like the main now-playing LCD ([`crate::lcd`]);
//! pills, chips, checkboxes, tags and fields are the Soulseek view's;
//! status dots and colours are [`crate::status`]'s; scrollbars are native,
//! themed like the lists'.

use super::model::{self, InsertAction, Sector};
use super::ui::{self, Pill};
use super::{with, DiscState, Kind, Lookup, St};
use crate::gfx::{self, Fill, G};
use crate::list::ListKind;
use crate::skin::{self, Font};
use crate::win::{self, buffered_paint, px, w};
use lime_rip::verify::accuraterip::{ArLookup, DriveOffsetLookup};
use lime_rip::verify::ctdb::CtdbLookup;
use lime_rip::verify::musicbrainz::MbLookup;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{SetScrollInfo, SetWindowTheme};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeRipView";
pub const TIMER_EJECT: usize = 40;
const TIMER_ANIM: usize = 2;
const TIMER_INSERT: usize = 3;
const ID_EDIT: usize = 931;
const ID_SB_LIST: usize = 932;
const ID_SB_DRAWER: usize = 933;
const WM_EDIT_DONE: u32 = WM_USER + 81;

/// Editable fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Album,
    Artist,
    Year,
    Label,
    Title(usize),
    TArtist(usize),
    Template,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Rip,
    Stop,
    Eject,
    Insert,
    Read,
    Drawer,
    Close,
    MbRetry,
    EnableOnline,
    Release(usize),
    Edit(Field),
    Check(usize),
    CheckHtoa,
    CheckAll,
    OffsetBadge,
    UseOffset(i32),
    Detect,
    SetupDone,
    OpenLog,
    OpenNfo,
    OpenFolder,
    OpenLibrary,
    Rerip,
    CopyCrc(usize),
    OnInsert(InsertAction),
    EjectDone,
    Mode(u8),
    TestCopy,
    Alac,
    Aac,
    Rg,
    Extra(u8),
    Library,
    Online,
    Browse,
    Scroll,
}

/// What a native scrollbar should show: (rect, content, page, pos).
type SbState = Option<([i32; 4], i32, i32, i32)>;

fn sb_rect(r: RECT) -> [i32; 4] {
    [r.left, r.top, r.right, r.bottom]
}

#[derive(Default)]
pub struct ViewSt {
    pub scroll: i32,
    pub drawer_scroll: i32,
    pub hover: Option<Hit>,
    pub hits: Vec<(RECT, Hit)>,
    /// Editable fields: the box an editor opens in.
    pub cells: Vec<(Field, RECT)>,
    pub drawer: bool,
    /// Drawer animation 0..1.
    pub drawer_t: f32,
    pub editing: Option<Field>,
    pub force_setup: bool,
    /// The visible rows area (below the list header).
    pub list: RECT,
    /// Client y of row 0; its offset in the scrolled content; the scrolled
    /// area's height.
    pub rows_y: i32,
    pub rows_off: i32,
    pub vp_h: i32,
    pub drawer_rect: RECT,
    pub drawer_h: i32,
    pub t0: Option<Instant>,
    pub hot_row: Option<usize>,
    /// Keyboard row (visual row: the hidden track first when there is one).
    pub focus_row: Option<usize>,
    /// The user scrolled the list during this rip: stop following.
    pub manual_scroll: bool,
    /// Native scrollbars (list, drawer) and what they show.
    pub sb: [isize; 2],
    pub sb_want: [SbState; 2],
    pub sb_have: [SbState; 2],
    /// Debug: open an editor once the disc shows (album title or a track).
    pub debug_album: Option<bool>,
}

/// Row height: the song list's.
fn rh() -> i32 {
    crate::app::row_height(ListKind::Songs, 0)
}

/// Column header height (the song list's header).
fn header_h() -> i32 {
    px(22.0)
}

/// Keep the row being ripped in view (until the user scrolls).
pub fn follow_current() {
    with(|s| {
        if s.view.manual_scroll {
            return;
        }
        let Some(d) = s.slots.get(s.sel).and_then(|x| x.disc.as_ref()) else { return };
        if !d.ripping() {
            return;
        }
        let Some(cur) = d.rip.as_ref().and_then(|r| r.live.lock().ok().and_then(|l| l.track)) else { return };
        let htoa = (d.htoa_secs > 0) as usize;
        let row = if cur == 0 { 0 } else { d.tracks.iter().position(|t| t.number == cur).map_or(0, |i| i + htoa) };
        reveal(s, row, 2);
    });
}

// ------------------------------------------------------------- creation --

pub fn register() {
    let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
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
    let c = w(CLASS);
    unsafe { CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | WS_CLIPCHILDREN | WS_TABSTOP, 0, 0, 10, 10, main, 816 as HMENU, null_mut(), null()) }
}

pub fn create_edit(h: HWND) -> HWND {
    unsafe {
        let c = w("EDIT");
        let e = CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | ES_AUTOHSCROLL as u32, 0, 0, 10, 10, h, ID_EDIT as HMENU, null_mut(), null());
        SendMessageW(e, WM_SETFONT, skin::font(Font::Normal) as WPARAM, 1);
        SetWindowSubclass(e, Some(edit_subclass), 1, 0);
        // The scrollbars (list, drawer), themed like the lists'.
        let sc = w("SCROLLBAR");
        let theme = w(skin::cur().scroll_theme());
        let mut sbs = [0isize; 2];
        for (k, id) in [ID_SB_LIST, ID_SB_DRAWER].into_iter().enumerate() {
            let sb = CreateWindowExW(0, sc.as_ptr(), null(), WS_CHILD | SBS_VERT as u32, 0, 0, 10, 10, h, id as HMENU, null_mut(), null());
            SetWindowTheme(sb, theme.as_ptr(), null());
            sbs[k] = sb as isize;
        }
        with(|s| s.view.sb = sbs);
        e
    }
}

unsafe extern "system" fn edit_subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _: usize) -> LRESULT {
    match msg {
        WM_KEYDOWN if wp == 0x0D || wp == 0x1B || wp == 0x09 => {
            PostMessageW(GetParent(h), WM_EDIT_DONE, (wp != 0x1B) as usize, 0);
            0
        }
        WM_CHAR if wp == 0x0D || wp == 0x1B || wp == 0x09 => 0,
        WM_KILLFOCUS => {
            PostMessageW(GetParent(h), WM_EDIT_DONE, 1, 0);
            DefSubclassProc(h, msg, wp, lp)
        }
        _ => DefSubclassProc(h, msg, wp, lp),
    }
}

// --------------------------------------------------------------- layout --

struct Lay {
    h: i32,
    m: i32,
    /// Width left of the drawer.
    avail: i32,
    stage: RECT,
    /// Info column (capped width).
    col: RECT,
    cover: i32,
    /// Release cards / hint line.
    strip: RECT,
    /// LCD + buttons.
    lcd: RECT,
    /// Bottom of the header band.
    top_h: i32,
    drawer: RECT,
}

fn drawer_w() -> i32 {
    px(340.0)
}

/// The main now-playing LCD's height.
fn lcd_h() -> i32 {
    let f = skin::frame();
    let h = f.lcd.bottom - f.lcd.top;
    if h >= px(48.0) && h <= px(90.0) {
        h
    } else {
        px(66.0)
    }
}

fn lay(cr: &RECT, drawer_t: f32) -> Lay {
    let (w, h) = (cr.right, cr.bottom);
    let m = px(16.0);
    let dw = (drawer_w() as f32 * drawer_t) as i32;
    let avail = (w - dw).max(px(240.0));
    let gap = px(12.0);
    let cover = ((h as f32 * 0.2) as i32).clamp(px(104.0), px(144.0));
    let strip_h = px(58.0);
    let colh = cover + gap + strip_h + gap + lcd_h();
    // The disc as tall as the column (smaller when the window is narrow).
    let s = colh.min((avail as f32 * 0.3) as i32).max(px(150.0));
    let sy = m + (colh - s).max(0) / 2;
    let stage = RECT { left: m - px(6.0), top: sy, right: m - px(6.0) + s, bottom: sy + s };
    let col_l = stage.right + px(18.0);
    let col_r = (avail - m).min(col_l + px(980.0)).max(col_l + px(220.0));
    let col = RECT { left: col_l, top: m, right: col_r, bottom: m + colh };
    let strip = ui::rc(col_l, m + cover + gap, col_r - col_l, strip_h);
    let lcd = ui::rc(col_l, strip.bottom + gap, col_r - col_l, lcd_h());
    let top_h = col.bottom.max(stage.bottom + px(18.0)) + px(14.0);
    let drawer = RECT { left: w - dw, top: 0, right: w - dw + drawer_w(), bottom: h };
    Lay { h, m, avail, stage, col, cover, strip, lcd, top_h, drawer }
}

/// Place the disc window (after size / drawer changes).
pub fn relayout() {
    let Some((h, dh, t)) = with(|s| (s.hwnd, s.disc_hwnd, s.view.drawer_t)) else { return };
    if h.is_null() {
        return;
    }
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    let l = lay(&cr, t);
    unsafe {
        SetWindowPos(dh, null_mut(), l.stage.left, l.stage.top, l.stage.right - l.stage.left, l.stage.bottom - l.stage.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    // An open editor follows its field (see `place_editor`).
    unsafe { InvalidateRect(h, null(), 0) };
}

pub fn set_drawer(on: bool) {
    let h = with(|s| {
        s.view.drawer = on;
        s.hwnd
    })
    .unwrap_or(null_mut());
    unsafe { SetTimer(h, TIMER_ANIM, 15, None) };
}

// ---------------------------------------------------------------- paint --

struct Cx {
    hits: Vec<(RECT, Hit)>,
    cells: Vec<(Field, RECT)>,
    hover: Option<Hit>,
    t: f32,
    focused: bool,
    list: RECT,
    /// Client y of list row 0, its offset in the scrolled content and the
    /// scrolled area's height.
    rows_y: i32,
    rows_off: i32,
    vp_h: i32,
    /// Hits are clipped to this (the scrolled area, the rows).
    clip: Option<RECT>,
    sb: [SbState; 2],
    drawer_h: i32,
}

impl Cx {
    fn hit(&mut self, r: RECT, h: Hit) {
        let r = match self.clip {
            Some(c) => RECT { left: r.left.max(c.left), top: r.top.max(c.top), right: r.right.min(c.right), bottom: r.bottom.min(c.bottom) },
            None => r,
        };
        if r.right > r.left && r.bottom > r.top {
            self.hits.push((r, h));
        }
    }
    fn hot(&self, h: Hit) -> bool {
        self.hover == Some(h)
    }
}

unsafe fn paint(h: HWND) {
    let sk = skin::cur();
    let focused = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == h;
    buffered_paint(h, |dc, cr| {
        win::fill(dc, &cr, sk.list_bg);
        with(|s| {
            let t0 = *s.view.t0.get_or_insert_with(Instant::now);
            let mut cx = Cx { hits: Vec::new(), cells: Vec::new(), hover: s.view.hover, t: t0.elapsed().as_secs_f32(), focused, list: RECT { left: 0, top: 0, right: 0, bottom: 0 }, rows_y: 0, rows_off: 0, vp_h: 1, clip: None, sb: [None, None], drawer_h: 0 };
            let l = lay(&cr, s.view.drawer_t);
            paint_column(dc, s, &l, &mut cx);
            paint_below(dc, s, &l, &mut cx);
            if s.view.drawer_t > 0.0 {
                paint_drawer(dc, s, &l, &mut cx);
            }
            s.view.hits = cx.hits;
            s.view.cells = cx.cells;
            s.view.list = cx.list;
            s.view.rows_y = cx.rows_y;
            s.view.rows_off = cx.rows_off;
            s.view.vp_h = cx.vp_h;
            s.view.drawer_rect = l.drawer;
            s.view.drawer_h = cx.drawer_h;
            s.view.sb_want = cx.sb;
        });
    });
    sync_scrollbars();
    place_editor();
}

/// Keep an open editor on its field (the layout moves when lookups land,
/// cards come and go or the window is resized); close it when the field
/// is gone (a rip started).
fn place_editor() {
    let Some((e, f, cell)) = with(|s| s.view.editing.map(|f| (s.edit, f, s.view.cells.iter().find(|c| c.0 == f).map(|c| c.1)))).flatten() else { return };
    match cell {
        Some(cell) => unsafe {
            let (x, y, w, h) = editor_rect(e, f, cell);
            let mut cur: RECT = std::mem::zeroed();
            GetWindowRect(e, &mut cur);
            let mut pt = POINT { x: cur.left, y: cur.top };
            ScreenToClient(GetParent(e), &mut pt);
            if (pt.x, pt.y, cur.right - cur.left, cur.bottom - cur.top) != (x, y, w, h) {
                SetWindowPos(e, HWND_TOP, x, y, w, h, SWP_NOACTIVATE);
            }
        },
        None => finish_edit(true),
    }
}

/// Where the edit control sits inside a field's box.
unsafe fn editor_rect(e: HWND, f: Field, cell: RECT) -> (i32, i32, i32, i32) {
    let fr = field_rect(cell);
    let fh = font_h(e, edit_font(f)) + px(2.0);
    let width = (fr.right - fr.left - px(10.0)).max(px(60.0));
    (fr.left + px(5.0), fr.top + (fr.bottom - fr.top - fh) / 2, width, fh)
}

/// Show / place / update the native scrollbars as the last paint wants.
fn sync_scrollbars() {
    let Some((sbs, want, have)) = with(|s| (s.view.sb, s.view.sb_want, s.view.sb_have)) else { return };
    for k in 0..2 {
        let sb = sbs[k] as HWND;
        if sb.is_null() || want[k] == have[k] {
            continue;
        }
        unsafe {
            match want[k] {
                Some((r, content, page, pos)) => {
                    let si = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE | SIF_POS, nMin: 0, nMax: content.max(1) - 1, nPage: page.max(1) as u32, nPos: pos, nTrackPos: 0 };
                    SetScrollInfo(sb, SB_CTL, &si, 1);
                    SetWindowPos(sb, HWND_TOP, r[0], r[1], r[2] - r[0], r[3] - r[1], SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                None => {
                    ShowWindow(sb, SW_HIDE);
                }
            }
        }
    }
    with(|s| s.view.sb_have = want);
}

fn sb_w() -> i32 {
    unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXVSCROLL, (px(96.0)).max(96) as u32) }
}

/// The box an editor for `f` opens in, from its cell.
fn field_rect(cell: RECT) -> RECT {
    RECT { left: cell.left - px(5.0), ..cell }
}

/// Editable text: a faint field shows under it when hovered, the real
/// field (an input box like the Soulseek view's) while editing. `r` is the
/// room the text (and the editor) may take.
#[allow(clippy::too_many_arguments)]
unsafe fn editable(dc: HDC, cx: &mut Cx, text: &str, placeholder: &str, r: RECT, f: HFONT, color: COLORREF, field: Field, editing: Option<Field>) -> i32 {
    let sk = skin::cur();
    if r.right - r.left < px(16.0) {
        return 0;
    }
    let shown = if text.is_empty() { placeholder } else { text };
    let tw = ui::measure_f(dc, shown, f).min(r.right - r.left);
    cx.cells.push((field, r));
    if editing == Some(field) {
        let g = G::new(dc);
        ui::field(&g, field_rect(r), true, false);
        return tw;
    }
    let hr = RECT { left: r.left - px(5.0), top: r.top, right: (r.left + tw + px(6.0)).min(r.right + px(1.0)), bottom: r.bottom };
    if cx.hot(Hit::Edit(field)) {
        let g = G::new(dc);
        g.rrect_a(hr.left as f32, hr.top as f32, (hr.right - hr.left) as f32, (hr.bottom - hr.top) as f32, px(5.0) as f32, Fill::A(gfx::ca(sk.row_text, 16)), Some(gfx::ca(sk.accent, 110)));
    }
    ui::line(dc, shown, r, if text.is_empty() { ui::dim() } else { color }, f, DT_LEFT);
    cx.hit(hr, Hit::Edit(field));
    tw
}

/// Header column: cover, names, badges, release strip, LCD + buttons.
unsafe fn paint_column(dc: HDC, s: &St, l: &Lay, cx: &mut Cx) {
    let sk = skin::cur();
    let col = l.col;
    let Some(slot) = s.slots.get(s.sel) else {
        ui::line(dc, "No optical drive", ui::rc(col.left, col.top, col.right - col.left, px(30.0)), sk.row_text, ui::title_font(), DT_LEFT);
        return;
    };
    // Settings (top right, aligned with the list's right edge).
    let f_n = ui::font(Font::Normal);
    let sw = ui::pill_w(dc, "Rip Settings", f_n) + px(16.0);
    let sx = l.avail - l.m - sw;
    {
        let g = G::new(dc);
        let r = ui::pill_lead(dc, &g, sx, l.m, ui::pill_h(), "Rip Settings", Pill::Toggle(s.view.drawer), cx.hot(Hit::Drawer), f_n, px(16.0));
        cx.hit(r, Hit::Drawer);
        cog(&g, r.left + px(15.0), r.top + px(11.0), if s.view.drawer { ui::on_accent() } else { sk.row_text });
    }
    let title_right = col.right.min(sx - px(12.0));
    let Some(d) = &slot.disc else {
        paint_no_disc(dc, s, l, cx, title_right);
        return;
    };
    let editing = s.view.editing;
    let c = l.cover;
    ui::art(dc, col.left, col.top, c, d.art.as_ref(), "");
    let tx = col.left + c + px(18.0);
    let right = col.right.min(sx - px(12.0)).max(tx + px(40.0));
    let mut y = col.top - px(3.0);
    let title = if d.meta.title.is_empty() { "Unknown album".to_string() } else { d.meta.title.clone() };
    let tf = ui::title_font();
    editable(dc, cx, &title, "Album title", ui::rc(tx, y, title_right - tx, px(28.0)), tf, sk.row_text, Field::Album, editing);
    y += px(29.0);
    editable(dc, cx, &d.meta.artist, "Artist", ui::rc(tx, y, right - tx, px(20.0)), ui::big(14.0, false), ui::soft(), Field::Artist, editing);
    y += px(23.0);
    // Year · label · stats.
    let year = d.meta.date.as_deref().and_then(|x| x.get(..4)).unwrap_or("").to_string();
    let small = ui::font(Font::Normal);
    let lh = px(19.0);
    let mut x = tx;
    let yw = editable(dc, cx, &year, "Year", ui::rc(x, y, px(56.0).min(right - x), lh), small, ui::soft(), Field::Year, editing);
    x += yw + px(9.0);
    ui::line(dc, "\u{00b7}", ui::rc(x - px(5.0), y, px(8.0), lh), ui::dim(), small, DT_LEFT);
    let n = d.tracks.len();
    let stats = format!("{n} tracks  \u{00b7}  {}", crate::app::fmt_time(d.total_secs() as u64));
    let stats_w = ui::measure_f(dc, &stats, small) + px(18.0);
    // The stats give way first when the line is short (the LCD has them).
    let show_stats = right - x - px(20.0) - stats_w >= px(70.0);
    let label_room = if show_stats { (right - x - px(20.0) - stats_w).min(px(300.0)) } else { right - x - px(4.0) };
    let lw = editable(dc, cx, &d.label, "Label", ui::rc(x + px(4.0), y, label_room, lh), small, ui::soft(), Field::Label, editing);
    x += lw + px(14.0);
    if show_stats {
        ui::line(dc, &format!("\u{00b7}  {stats}"), ui::rc(x, y, (right - x).max(0), lh), ui::dim(), small, DT_LEFT);
    }
    y += px(26.0);
    // Badges (as many rows as fit beside the cover).
    let rows = (((col.top + c + px(6.0)) - y + px(6.0)) / px(28.0)).max(1);
    paint_badges(dc, d, slot, ui::rc(tx, y, col.right - tx, rows * px(28.0)), cx);
    // Release strip / hint.
    if !d.releases.is_empty() {
        paint_strip(dc, d, l.strip, cx, d.ripping());
    } else {
        let (t, c) = if let Some(note) = d.note.as_ref() {
            (note.clone(), ui::soft())
        } else if d.lookup == Lookup::Running {
            ("Looking the disc up online (MusicBrainz, AccurateRip, CTDB)\u{2026}".to_string(), ui::soft())
        } else if !crate::app::settings().online.enabled {
            ("Online lookups are off: names come from CD-Text. Click any name to edit it, or turn lookups on for titles, cover art and verification.".to_string(), ui::dim())
        } else {
            ("No release found online: names come from CD-Text. Click any name to edit it.".to_string(), ui::dim())
        };
        let f = ui::font(Font::Normal);
        let r = l.strip;
        let th = ui::wrap_h(dc, &t, r.right - r.left, f).min(r.bottom - r.top);
        let mut rr = RECT { top: r.top + (r.bottom - r.top - th) / 2, bottom: r.top + (r.bottom - r.top - th) / 2 + th, ..r };
        win::text(dc, &t, &mut rr, c, f, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS);
    }
    paint_lcd_row(dc, slot, l.lcd, cx);
}

unsafe fn cog(g: &G, cx: i32, cy: i32, c: COLORREF) {
    let k = px(1.0) as f32;
    let (x, y) = (cx as f32, cy as f32);
    for t in 0..8 {
        let a = t as f32 * std::f32::consts::PI / 4.0;
        let (s, co) = a.sin_cos();
        g.ellipse(x + co * 4.6 * k - 1.4 * k, y + s * 4.6 * k - 1.4 * k, 2.8 * k, 2.8 * k, Fill::Solid(c), None);
    }
    g.ring(x - 3.4 * k, y - 3.4 * k, 6.8 * k, 6.8 * k, 2.0 * k, c);
}

/// No disc (empty tray, reading, error): what this is, what to do.
unsafe fn paint_no_disc(dc: HDC, s: &St, l: &Lay, cx: &mut Cx, right: i32) {
    let sk = skin::cur();
    let Some(slot) = s.slots.get(s.sel) else { return };
    let col = l.col;
    let x = col.left;
    let mut y = col.top + px(8.0);
    let (title, sub) = match &slot.state {
        DiscState::Reading => ("Reading the disc\u{2026}".to_string(), "Table of contents, gaps, ISRC codes and CD-Text. This takes a few seconds.".to_string()),
        DiscState::Error(e) => ("Could not read the disc".to_string(), e.clone()),
        DiscState::Unknown => (slot.label(), "Click Read Disc to look at the disc in this drive.".to_string()),
        _ => (
            format!("No disc in {}", if slot.kind == Kind::Sim { "the demo drive".to_string() } else { format!("drive {}", slot.letter()) }),
            "Insert an audio CD: Lime reads it, looks it up and shows it here, ready to rip.".to_string(),
        ),
    };
    ui::line(dc, &title, ui::rc(x, y, right - x, px(28.0)), sk.row_text, ui::title_font(), DT_LEFT);
    y += px(32.0);
    y += ui::para(dc, &sub, ui::rc(x, y, (col.right - x).min(px(560.0)), px(40.0)), ui::soft(), ui::font(Font::Normal)) + px(18.0);
    let rs = super::rip_settings();
    let g = G::new(dc);
    ui::caption(dc, "WHEN A DISC IS INSERTED", x, y, col.right - x);
    y += px(19.0);
    let ins = [InsertAction::Nothing, InsertAction::Show, InsertAction::Rip];
    let on = ins.iter().position(|a| *a == rs.insert).unwrap_or(1);
    let hot = cx.hover.and_then(|h| if let Hit::OnInsert(a) = h { ins.iter().position(|x| *x == a) } else { None });
    let segs = ui::segmented(dc, &g, x, y, &["Do nothing", "Show it", "Show, rip & eject"], on, hot);
    for (k, rr) in segs.into_iter().enumerate() {
        cx.hit(rr, Hit::OnInsert(ins[k]));
    }
    y += ui::pill_h() + px(18.0);
    let f = ui::font(Font::Bold);
    if slot.kind == Kind::Sim && slot.state != DiscState::Reading {
        let r = ui::pill(dc, &g, x, y, px(28.0), "Insert Demo Disc", Pill::Primary, cx.hot(Hit::Insert), f);
        cx.hit(r, Hit::Insert);
    } else if matches!(slot.state, DiscState::Unknown | DiscState::Error(_) | DiscState::Empty) {
        let r = ui::pill(dc, &g, x, y, px(28.0), "Read Disc", Pill::Primary, cx.hot(Hit::Read), f);
        cx.hit(r, Hit::Read);
    }
}

fn tray_cols(room: i32) -> (i32, i32) {
    let gap = px(12.0);
    let n = if room >= px(780.0) { 3 } else if room >= px(500.0) { 2 } else { 1 };
    (n, ((room - gap * (n - 1)) / n).min(px(420.0)))
}

fn tray_card_h() -> i32 {
    px(168.0)
}

/// Height of the empty-tray cards for content width `w`.
fn tray_h(w: i32) -> i32 {
    let (n, _) = tray_cols(w);
    let rows = (3 + n - 1) / n;
    rows * tray_card_h() + (rows - 1) * px(12.0)
}

/// Below the header with no disc: drive card, this session, how it works.
unsafe fn paint_tray_cards(dc: HDC, s: &St, l: &Lay, top: i32, right: i32, cx: &mut Cx) {
    let sk = skin::cur();
    let Some(slot) = s.slots.get(s.sel) else { return };
    let m = l.m;
    let room = right - m;
    let gap = px(12.0);
    let (n_cols, cw) = tray_cols(room);
    let card_h = tray_card_h();
    let pos = |k: i32| -> RECT {
        let (c, r) = (k % n_cols, k / n_cols);
        ui::rc(m + c * (cw + gap), top + r * (card_h + gap), cw, card_h)
    };
    let f = ui::font(Font::Normal);
    let pad = px(14.0);
    // 1: the drive.
    {
        let r = pos(0);
        let g = G::new(dc);
        ui::card(&g, r, None);
        drop(g);
        let (x, wd) = (r.left + pad, r.right - r.left - pad * 2);
        let mut y = r.top + px(10.0);
        ui::caption(dc, "THIS DRIVE", x, y, wd);
        y += px(20.0);
        let model = slot.model.clone().unwrap_or_else(|| "Optical drive".into());
        ui::line(dc, &format!("{}  \u{00b7}  {}", slot.letter(), model), ui::rc(x, y, wd, px(18.0)), sk.row_text, ui::font(Font::Bold), DT_LEFT);
        y += px(22.0);
        if let Some(c) = &slot.caps {
            let g = G::new(dc);
            let mut tx = x;
            for (t, ok) in [("Accurate stream", c.accurate_stream), ("C2", c.c2_pointers), ("ISRC", c.isrc)] {
                let label = format!("{}{t}", if ok { "\u{2713} " } else { "\u{2715} " });
                if tx + ui::tag_w(dc, &label) > x + wd {
                    break;
                }
                tx += ui::tag(dc, &g, tx, y + px(9.0), &label, if ok { sk.accent } else { ui::dim() }) + px(5.0);
            }
            y += px(24.0);
        } else {
            y += ui::para(dc, "Its features are checked when the first disc is read.", ui::rc(x, y, wd, px(32.0)), ui::dim(), f) + px(6.0);
        }
        let cfg = slot.configured_offset();
        let t = match cfg {
            Some(c) => {
                let conf = slot.confirmations(c);
                format!("Read offset {c:+}  \u{00b7}  {}", if conf >= model::CONFIRM_DISCS { "confirmed".to_string() } else { format!("{conf} of {} discs agree", model::CONFIRM_DISCS) })
            }
            None => "Read offset: found with the first disc that is in AccurateRip.".into(),
        };
        y += ui::para(dc, &t, ui::rc(x, y, wd, px(32.0)), ui::soft(), f);
        let _ = y;
        let g = G::new(dc);
        let pr = ui::pill(dc, &g, x, r.bottom - pad - ui::pill_h() + px(4.0), ui::pill_h(), "Rip Settings\u{2026}", Pill::Normal, cx.hot(Hit::Drawer), f);
        cx.hit(pr, Hit::Drawer);
    }
    // 2: this session.
    {
        let r = pos(1);
        let g = G::new(dc);
        ui::card(&g, r, None);
        drop(g);
        let (x, wd) = (r.left + pad, r.right - r.left - pad * 2);
        let mut y = r.top + px(10.0);
        ui::caption(dc, "RIPPED THIS SESSION", x, y, wd);
        y += px(20.0);
        if s.session.is_empty() {
            y += ui::para(dc, "Nothing yet. Each disc you rip shows up here with its verification result.", ui::rc(x, y, wd, px(48.0)), ui::dim(), f) + px(8.0);
            let root = super::output_root(&super::rip_settings());
            ui::line(dc, "Saved to", ui::rc(x, y, wd, px(16.0)), ui::dim(), f, DT_LEFT);
            y += px(16.0);
            ui::line(dc, &root.display().to_string(), ui::rc(x, y, wd, px(16.0)), ui::soft(), f, DT_LEFT | DT_PATH_ELLIPSIS);
        } else {
            let rows = ((r.bottom - pad - y) / px(20.0)).max(1) as usize;
            for d in s.session.iter().rev().take(rows) {
                let g = G::new(dc);
                ui::dot(&g, (x + px(5.0)) as f32, (y + px(10.0)) as f32, if d.failed > 0 { 2 } else { 1 }, cx.t);
                drop(g);
                let st = format!("{}/{} \u{00b7} {}", d.accurate, d.tracks, d.score);
                let sw = ui::measure_f(dc, &st, f);
                ui::line(dc, &d.title, ui::rc(x + px(16.0), y, wd - px(16.0) - sw - px(8.0), px(20.0)), sk.row_text, f, DT_LEFT);
                ui::line(dc, &st, ui::rc(x + wd - sw, y, sw, px(20.0)), ui::dim(), f, DT_RIGHT);
                y += px(20.0);
            }
        }
    }
    // 3: how it works.
    {
        let r = pos(2);
        let g = G::new(dc);
        ui::card(&g, r, None);
        drop(g);
        let (x, wd) = (r.left + pad, r.right - r.left - pad * 2);
        let mut y = r.top + px(10.0);
        ui::caption(dc, "HOW IT WORKS", x, y, wd);
        y += px(22.0);
        let online = crate::app::settings().online.enabled;
        let steps = [
            "Insert an audio CD.".to_string(),
            if online { "Lime reads it and finds the album, the cover and the AccurateRip results.".to_string() } else { "Lime reads it; names come from CD-Text (online lookups are off).".to_string() },
            "Click Rip CD: a secure, verified FLAC rip goes straight into your library.".to_string(),
        ];
        for (k, t) in steps.iter().enumerate() {
            let g = G::new(dc);
            let d = px(16.0) as f32;
            g.ellipse(x as f32, y as f32, d, d, Fill::Vertical(sk.accent, sk.accent_lo), None);
            drop(g);
            ui::line(dc, &(k + 1).to_string(), ui::rc(x, y, px(16.0), px(16.0)), ui::on_accent(), ui::font(Font::Bold), DT_CENTER);
            let h = ui::para(dc, t, ui::rc(x + px(24.0), y + px(1.0), wd - px(24.0), px(48.0)), ui::soft(), f);
            y += h.max(px(16.0)) + px(8.0);
        }
    }
}

/// AccurateRip / CTDB / MusicBrainz / offset badges (status pills).
unsafe fn paint_badges(dc: HDC, d: &super::Disc, slot: &super::Slot, r: RECT, cx: &mut Cx) {
    let g = G::new(dc);
    let pos = std::cell::Cell::new((r.left, r.top));
    let full = std::cell::Cell::new(false);
    let running = d.lookup == Lookup::Running;
    let online = crate::app::settings().online.options();
    let row_h = px(28.0);
    let put = |cx: &mut Cx, text: &str, state: u8, hit: Option<Hit>| -> Option<RECT> {
        if full.get() {
            return None;
        }
        let wdt = ui::badge_w(dc, text);
        let (mut x, mut y) = pos.get();
        if x + wdt > r.right && x > r.left {
            x = r.left;
            y += row_h;
        }
        if y + ui::pill_h() > r.bottom + px(2.0) {
            full.set(true);
            return None;
        }
        let rr = ui::badge(dc, &g, x, y, text, state, hit.is_some_and(|h| cx.hot(h)), cx.t);
        if let Some(h) = hit {
            cx.hit(rr, h);
        }
        pos.set((rr.right + px(6.0), y));
        Some(rr)
    };
    if !online.any() && d.lookup == Lookup::Off {
        put(cx, "Turn on online lookups", 0, Some(Hit::EnableOnline));
    } else {
        let (t, st) = match &d.results.accuraterip {
            _ if running && d.results.accuraterip.is_none() => ("AccurateRip".to_string(), 4),
            Some(ArLookup::Found(c)) => {
                let p = lime_rip::verify::accuraterip::disc_summary(c).pressings;
                (format!("AccurateRip  {p} pressing{}", if p == 1 { "" } else { "s" }), 1)
            }
            Some(ArLookup::NotInDatabase) => ("AccurateRip: not in database".to_string(), 0),
            Some(ArLookup::Failed(_)) => ("AccurateRip: failed".to_string(), 3),
            None => ("AccurateRip".to_string(), 0),
        };
        put(cx, &t, st, None);
        let (t, st) = match &d.results.ctdb {
            _ if running && d.results.ctdb.is_none() => ("CTDB".to_string(), 4),
            Some(CtdbLookup::Found(resp)) => {
                let c: u32 = resp.entries.iter().map(|e| e.confidence).sum();
                (format!("CTDB {c}"), 1)
            }
            Some(CtdbLookup::NotInDatabase) => ("CTDB: none".to_string(), 0),
            Some(CtdbLookup::Failed(_)) => ("CTDB: failed".to_string(), 3),
            None => ("CTDB".to_string(), 0),
        };
        put(cx, &t, st, None);
        let (t, st, retry) = match &d.results.musicbrainz {
            _ if running && d.results.musicbrainz.is_none() => ("MusicBrainz".to_string(), 4, false),
            Some(MbLookup::Found(v)) => (if v.len() > 1 { format!("MusicBrainz  {} releases", v.len()) } else { "MusicBrainz".to_string() }, 1, false),
            Some(MbLookup::NotFound) => ("MusicBrainz: not found".to_string(), 2, true),
            Some(MbLookup::Failed(_)) => ("MusicBrainz: failed".to_string(), 3, true),
            None => ("MusicBrainz".to_string(), 0, online.use_musicbrainz()),
        };
        let rr = put(cx, &t, st, None);
        if let (true, false, Some(rr)) = (retry, running, rr) {
            let f = ui::font(Font::Normal);
            let pw = ui::pill_w(dc, "Retry", f);
            if rr.right + px(6.0) + pw <= r.right {
                let pr = ui::pill(dc, &g, rr.right + px(6.0), rr.top, ui::pill_h(), "Retry", Pill::Normal, cx.hot(Hit::MbRetry), f);
                cx.hit(pr, Hit::MbRetry);
                pos.set((pr.right + px(6.0), pr.top));
            }
        }
    }
    // Offset.
    let cfg = slot.configured_offset();
    let sug = lime_ops::rip::offset_suggestion(&d.results).map(|x| x.0);
    let conf = cfg.map_or(0, |c| slot.confirmations(c));
    let (t, st) = match (cfg, sug) {
        (Some(c), _) if conf >= model::CONFIRM_DISCS => (format!("Offset {c:+}  confirmed"), 1),
        (Some(c), Some(sg)) if sg != c => (format!("Offset {c:+} differs"), 2),
        (Some(c), Some(_)) => (format!("Offset {c:+}  {conf}/{} discs", model::CONFIRM_DISCS), 1),
        (Some(c), None) => (format!("Offset {c:+}  {conf}/{} discs", model::CONFIRM_DISCS), 0),
        (None, Some(sg)) => (format!("Apply offset {sg:+}"), 2),
        (None, None) => ("Offset not set".to_string(), 2),
    };
    put(cx, &t, st, Some(Hit::OffsetBadge));
}

/// Release picker: a strip of release cards.
unsafe fn paint_strip(dc: HDC, d: &super::Disc, r: RECT, cx: &mut Cx, locked: bool) {
    let sk = skin::cur();
    let g = G::new(dc);
    let ch = r.bottom - r.top;
    let cw = px(214.0);
    let gap = px(10.0);
    let mut x = r.left;
    let n = d.releases.len();
    for (i, c) in d.releases.iter().enumerate() {
        let last = i + 1 == n;
        // Leave room for "+N" unless this is the last card.
        let need = cw + if last { 0 } else { px(36.0) };
        if x + need > r.right {
            let more = n - i;
            ui::line(dc, &format!("+{more} more"), ui::rc(x, r.top, (r.right - x).max(0), ch), ui::dim(), ui::font(Font::Normal), DT_LEFT);
            break;
        }
        let rr = ui::rc(x, r.top, cw, ch);
        let on = d.release == Some(i);
        let hot = cx.hot(Hit::Release(i)) && !locked;
        ui::card(&g, rr, if on { Some(sk.accent) } else if hot { Some(skin::mix(sk.accent, sk.row_text, 0.5)) } else { None });
        let th = ch - px(14.0);
        ui::art(dc, rr.left + px(7.0), rr.top + px(7.0), th, d.thumbs.get(&c.release.id), "");
        let tx = rr.left + th + px(16.0);
        let tw = rr.right - tx - px(8.0);
        let rel = &c.release;
        let ed = rel.disambiguation.clone().filter(|x| !x.is_empty()).map(|x| capital(&x)).unwrap_or_else(|| if c.via == "MusicBrainz" { "Original release".into() } else { format!("via {}", c.via) });
        let lh = (ch - px(12.0)) / 3;
        let y0 = rr.top + px(6.0);
        ui::line(dc, &ed, ui::rc(tx, y0, tw, lh), if on { sk.accent_hi } else { sk.row_text }, ui::font(Font::Bold), DT_LEFT);
        let mut l2: Vec<String> = Vec::new();
        if let Some(cn) = &rel.country {
            l2.push(cn.clone());
        }
        if let Some(yr) = rel.year {
            l2.push(yr.to_string());
        }
        if rel.disc_total > 1 {
            l2.push(format!("disc {}/{}", rel.disc_number, rel.disc_total));
        }
        ui::line(dc, &l2.join(" \u{00b7} "), ui::rc(tx, y0 + lh, tw, lh), ui::soft(), ui::font(Font::Normal), DT_LEFT);
        // Label, then the catalog number only if it fits whole.
        let mut l3 = rel.label.clone().unwrap_or_default();
        if let Some(cat) = rel.catalog_number.as_ref() {
            let t = if l3.is_empty() { cat.clone() } else { format!("{l3} \u{00b7} {cat}") };
            if l3.is_empty() || ui::measure_f(dc, &t, ui::font(Font::Normal)) <= tw {
                l3 = t;
            }
        }
        ui::line(dc, &l3, ui::rc(tx, y0 + lh * 2, tw, lh), ui::dim(), ui::font(Font::Normal), DT_LEFT);
        if !locked {
            cx.hit(rr, Hit::Release(i));
        }
        x += cw + gap;
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// LCD readout + Rip / Stop + Eject right after it.
unsafe fn paint_lcd_row(dc: HDC, slot: &super::Slot, r: RECT, cx: &mut Cx) {
    let Some(d) = &slot.disc else { return };
    let ripping = d.ripping();
    let fb = ui::font(Font::Bold);
    let fnn = ui::font(Font::Normal);
    let (label, kind, hit) = if ripping {
        ("Stop", Pill::Danger, Hit::Stop)
    } else {
        let any = d.tracks.iter().any(|t| t.selected) || d.rip_htoa && d.htoa_secs > 0;
        ("Rip CD", if any { Pill::Primary } else { Pill::Disabled }, Hit::Rip)
    };
    let bh = px(28.0);
    let rw = ui::pill_w(dc, label, fb);
    let ew = ui::pill_w(dc, "Eject", fnn);
    let gap = px(12.0);
    let buttons = rw + px(8.0) + ew;
    let lw = (r.right - r.left - buttons - gap).min(px(600.0));
    let show_lcd = lw >= px(240.0);
    let bx = if show_lcd { r.left + lw + gap } else { r.left };
    let g = G::new(dc);
    // The main button is a little taller; both sit on the LCD's centre.
    let cy = r.top + (r.bottom - r.top) / 2;
    let rr = ui::pill(dc, &g, bx, cy - bh / 2, bh, label, kind, cx.hot(hit), fb);
    if kind != Pill::Disabled {
        cx.hit(rr, hit);
    }
    let er = ui::pill(dc, &g, rr.right + px(8.0), cy - ui::pill_h() / 2, ui::pill_h(), "Eject", if ripping { Pill::Disabled } else { Pill::Normal }, cx.hot(Hit::Eject), fnn);
    if !ripping {
        cx.hit(er, Hit::Eject);
    }
    drop(g);
    if show_lcd {
        paint_lcd(dc, slot, ui::rc(r.left, r.top, lw, r.bottom - r.top));
    }
}

/// The LCD, laid out like the main now-playing LCD ([`crate::lcd`]): art
/// thumbnail, glowing title, dim second line, glowing progress bar,
/// seven-segment time with a dim label under it.
unsafe fn paint_lcd(dc: HDC, slot: &super::Slot, r: RECT) {
    let sk = skin::cur();
    let Some(d) = &slot.disc else { return };
    let (lw, lh) = (r.right - r.left, r.bottom - r.top);
    {
        let g = G::new(dc);
        g.translate(r.left as f32, r.top as f32);
        sk.display_panel(&g, lw as f32, lh as f32);
    }
    // Geometry as lcd.rs `layout`.
    let i = sk.lcd_inset().round() as i32;
    let ir = RECT { left: r.left + i, top: r.top + i, right: r.right - i, bottom: r.bottom - 1 - i };
    let ih = ir.bottom - ir.top;
    let s = ih - px(12.0);
    let art = ui::rc(ir.left + px(7.0), ir.top + (ih - s) / 2, s, s);
    let digit_h = px(25.0) as f32;
    let time_w = skin::Skin::seven_seg_width("-88:88", digit_h) as i32;
    let time_r = ir.right - px(12.0);
    let text_l = art.right + px(11.0);
    let text_r = time_r - time_w - px(14.0);
    let title_r = RECT { left: text_l, top: ir.top + px(5.0), right: text_r, bottom: ir.top + px(22.0) };
    let sub_r = RECT { left: text_l, top: title_r.bottom, right: text_r, bottom: title_r.bottom + px(15.0) };
    let sy = ir.bottom - px(12.0);
    let seek = RECT { left: text_l, top: sy, right: text_r, bottom: sy + px(5.0) };
    // Art: the cover behind the LCD glass, or a disc glyph.
    {
        let g = G::new(dc);
        g.rect(art.left as f32 - 1.0, art.top as f32 - 1.0, s as f32 + 2.0, s as f32 + 2.0, Fill::A(gfx::ka(255)));
        match &d.art {
            Some((_, aw, ah, b)) => {
                drop(g);
                gfx::draw_bgra(dc, (art.left, art.top, s, s), *aw, *ah, b);
                let g = G::new(dc);
                g.rect(art.left as f32, art.top as f32, s as f32, s as f32, Fill::A(gfx::ca(sk.lcd_top, 40)));
                let mut y = art.top as f32;
                while y < art.bottom as f32 {
                    g.rect(art.left as f32, y, s as f32, 1.0, Fill::A(gfx::ka(26)));
                    y += 2.0;
                }
                g.rect(art.left as f32, art.top as f32, s as f32, s as f32 * 0.45, Fill::VA(gfx::wa(34), gfx::wa(0)));
            }
            None => {
                g.rect(art.left as f32, art.top as f32, s as f32, s as f32, Fill::Vertical(sk.lcd_ghost, sk.lcd_bot));
                let (cx, cy, rr) = (art.left as f32 + s as f32 / 2.0, art.top as f32 + s as f32 / 2.0, s as f32 * 0.34);
                let k = px(1.0) as f32;
                g.ring(cx - rr, cy - rr, rr * 2.0, rr * 2.0, 1.6 * k, sk.display_ink);
                g.ring(cx - rr * 0.32, cy - rr * 0.32, rr * 0.64, rr * 0.64, 1.4 * k, sk.display_ink);
            }
        }
    }
    let rs = super::rip_settings();
    let mode = match rs.mode.as_str() {
        "burst" => "Burst",
        "paranoid" => "Paranoid",
        _ => "Secure",
    };
    let live = d.rip.as_ref().and_then(|r| r.live.lock().ok().map(|l| l.clone()));
    let ripping = d.ripping();
    let between = ripping && live.as_ref().is_some_and(|l| l.track.is_none());
    let finished = d.rip.as_ref().and_then(|r| r.finish.as_ref());
    // (title, sub, progress, time, label under the time, error level)
    let (title, sub, frac, time, other, err): (String, String, Option<f32>, String, String, Option<f32>) = if between {
        let l = live.as_ref().expect("live");
        let first = l.done_sectors == 0;
        let (t, s2) = if first { ("Spinning up\u{2026}", format!("{mode}  \u{00b7}  checking the drive cache")) } else { ("Finishing\u{2026}", "Verifying  \u{00b7}  writing files".to_string()) };
        (t.into(), s2, Some(l.progress()), format!(" {}", mmss_seg(l.started.elapsed().as_secs())), "elapsed".into(), Some(l.error_level()))
    } else if ripping {
        let l = live.as_ref().expect("live");
        let tn = l.track.unwrap_or(0);
        let name = if tn == 0 { "Hidden track".to_string() } else { d.meta.tracks.get(&tn).map(|t| t.title.clone()).unwrap_or_default() };
        let pass = match l.pass {
            Some(lime_rip::session::Pass::Test) => "test",
            _ => "copy",
        };
        let pi = l.tracks.get(&tn).map_or(1, |t| t.passes_started.max(1));
        let sub = if l.passes > 1 { format!("{mode}  \u{00b7}  {pass} pass {pi} of {}", l.passes) } else { format!("{mode}  \u{00b7}  {pass}") };
        let rem = l.remaining().map(|x| x.as_secs()).unwrap_or(0);
        (format!("{tn:02}  {name}"), sub, Some(l.progress()), format!("-{}", mmss_seg(rem)), format!("{:.1}\u{00d7}  left", l.speed_x), Some(l.error_level()))
    } else if let Some(f) = finished {
        let took = f.took.as_secs();
        let n = live.as_ref().map_or(f.total, |l| l.tracks.len());
        let t = match &f.error {
            Some(e) => error_title(e),
            None => format!("Done  \u{00b7}  {}", f.headline()),
        };
        let sub = if f.error.is_some() { format!("{mode}  \u{00b7}  {n} tracks") } else { format!("{mode}  \u{00b7}  Quality {}/100", f.score) };
        (t, sub, Some(if f.error.is_some() { live.as_ref().map_or(0.0, |l| l.progress()) } else { 1.0 }), format!(" {}", mmss_seg(took)), "took".into(), live.as_ref().map(|l| l.error_level()))
    } else {
        let st = match d.lookup {
            Lookup::Running => "Looking up\u{2026}",
            _ => "Ready",
        };
        let n = d.tracks.iter().filter(|t| t.selected).count();
        let tc = if rs.test_and_copy { "  \u{00b7}  test & copy" } else { "" };
        (st.into(), format!("{n} of {} tracks  \u{00b7}  {mode}{tc}", d.tracks.len()), None, format!(" {}", mmss_seg(d.total_secs() as u64)), "total".into(), None)
    };
    let tf = skin::font(Font::LcdTitle);
    let sf = skin::font(Font::Lcd);
    let flags = DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    glow(dc, &title, title_r, sk.lcd_text, tf, flags);
    // Error meter at the end of the second line while ripping.
    let meter_w = px(58.0);
    let show_meter = err.is_some() && (sub_r.right - sub_r.left) > meter_w + px(90.0);
    let mut sr = RECT { right: if show_meter { sub_r.right - meter_w - px(6.0) } else { sub_r.right }, ..sub_r };
    win::text(dc, &sub, &mut sr, sk.lcd_dim, sf, flags);
    if let (true, Some(e)) = (show_meter, err) {
        let g = G::new(dc);
        let segs = 8;
        let lbl_w = px(22.0);
        let sw = (meter_w - lbl_w) / segs;
        let (mx, my) = (sub_r.right - meter_w + lbl_w, sub_r.top + (sub_r.bottom - sub_r.top) / 2 - px(3.0));
        for k in 0..segs {
            let on = (k as f32) < (e * segs as f32).ceil();
            let c = if k < 3 { sk.accent } else if k < 6 { ui::amber() } else { ui::red() };
            g.rect((mx + k * sw) as f32, my as f32, (sw - px(1.0).max(1)) as f32, px(6.0) as f32, Fill::A(gfx::ca(if on { c } else { sk.lcd_ghost }, if on { 230 } else { 255 })));
        }
        drop(g);
        ui::line(dc, "err", ui::rc(sub_r.right - meter_w, sub_r.top, lbl_w, sub_r.bottom - sub_r.top), sk.lcd_dim, sf, DT_LEFT);
    }
    let g = G::new(dc);
    sk.lcd_seek(&g, seek.left as f32, seek.top as f32, (seek.right - seek.left) as f32, (seek.bottom - seek.top) as f32, frac);
    let tw = skin::Skin::seven_seg_width(&time, digit_h);
    sk.seven_seg(&g, &time, time_r as f32 - tw, (ir.top + px(7.0)) as f32, digit_h);
    drop(g);
    let mut or = RECT { left: text_r, top: seek.top - px(6.0), right: time_r, bottom: seek.bottom + px(6.0) };
    win::text(dc, &other, &mut or, sk.lcd_dim, sf, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
}

fn mmss_seg(s: u64) -> String {
    if s >= 6000 {
        format!("{}:{:02}", s / 3600, s / 60 % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// LCD text with the main LCD's 1 px bloom (crisp on flat skins).
unsafe fn glow(dc: HDC, s: &str, r: RECT, color: COLORREF, f: HFONT, flags: u32) {
    let sk = skin::cur();
    let glow = sk.lcd_glow;
    let halo: &[(i32, i32)] = if sk.flat { &[] } else { &[(-1, 0), (1, 0), (0, -1), (0, 1)] };
    for &(dx, dy) in halo {
        let mut g = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
        win::text(dc, s, &mut g, glow, f, flags);
    }
    let mut m = r;
    win::text(dc, s, &mut m, color, f, flags);
}

// --------------------------------------------------------------- finish --
//
// The finished rip: a flat result panel under the header band. One summary
// line (outcome first, then plain facts), the actions at its right (or on
// their own row when narrow), and, only when something went wrong, a short
// problem list aligned in columns like a log excerpt. The LCD keeps the
// headline, the time and the quality score; the track list keeps the
// per-track results.

/// Problem rows shown before "and N more in the log".
const PROBLEM_ROWS: usize = 5;

/// LCD title of a finished rip that went wrong.
fn error_title(e: &str) -> String {
    if e.starts_with("Rip failed") {
        "Rip failed".into()
    } else {
        e.to_string()
    }
}

/// A failed rip's message without the "Rip failed: rip: " prefixes.
fn error_detail(e: &str) -> Option<String> {
    let d = e.strip_prefix("Rip failed: ")?.trim();
    let d = d.strip_prefix("rip: ").or_else(|| d.strip_prefix("Rip: ")).unwrap_or(d);
    Some(capital(d.trim()))
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The summary line as (text, warning) facts, the outcome first.
fn finish_facts(s: &St, d: &super::Disc, f: &model::Finish) -> Vec<(String, bool)> {
    let took = crate::app::fmt_time(f.took.as_secs());
    if let Some(e) = &f.error {
        let mut v = vec![(format!("{} after {took}", error_title(e)), true)];
        if let Some(dt) = error_detail(e) {
            v.push((dt, false));
        }
        return v;
    }
    let res: Vec<&model::TrackResult> = d.rip.as_ref().map(|r| r.results.values().collect()).unwrap_or_default();
    let n = f.total;
    let mut v = vec![(format!("{} ripped in {took}", count(n, "track", "tracks")), false)];
    let mism = res.iter().filter(|r| matches!(r.ar, model::ArState::Mismatch(_))).count();
    let notdb = res.iter().filter(|r| matches!(r.ar, model::ArState::NotInDb)).count();
    if !f.verified {
        v.push((if notdb > 0 { "not in the AccurateRip database" } else { "not verified online" }.into(), false));
    } else if f.accurate == n {
        let ctdb = res.iter().any(|r| r.ctdb.is_some());
        v.push((format!("all accurate (AccurateRip{})", if ctdb { ", CTDB" } else { "" }), false));
    } else {
        if f.accurate > 0 {
            v.push((format!("{} accurate", f.accurate), false));
        }
        if mism > 0 {
            v.push((format!("{mism} {} from AccurateRip", if mism == 1 { "differs" } else { "differ" }), true));
        }
        if notdb > 0 {
            v.push((format!("{notdb} not in AccurateRip"), false));
        }
    }
    let susp = res.iter().filter(|r| !r.suspicious_at.is_empty()).count();
    if susp > 0 {
        v.push((format!("{} with suspicious positions", count(susp, "track", "tracks")), true));
    }
    let tc = res.iter().filter(|r| r.crc_test.is_some() && r.crc_test != r.crc_copy).count();
    if tc > 0 {
        v.push((format!("test and copy differ on {}", count(tc, "track", "tracks")), true));
    }
    let rr = res.iter().filter(|r| r.rereads > 0 && r.suspicious_at.is_empty()).count();
    if rr > 0 {
        v.push((format!("{} re-read", count(rr, "track", "tracks")), false));
    }
    match f.added {
        Some(0) => v.push(("not added to the library".into(), true)),
        Some(_) => v.push(("added to the library".into(), false)),
        None => {}
    }
    if s.session.len() > 1 {
        let tr: usize = s.session.iter().map(|d| d.tracks).sum();
        v.push((format!("this session: {} discs, {tr} tracks", s.session.len()), false));
    }
    v
}

/// "at 2:14, 2:16" for a track's suspicious positions.
fn problem_where(d: &super::Disc, p: &model::Problem) -> String {
    let Some(t) = p.track else { return String::new() };
    let Some(r) = d.rip.as_ref().and_then(|r| r.results.get(&t)) else { return String::new() };
    if r.suspicious_at.is_empty() || !p.what.to_ascii_lowercase().contains("suspicious") {
        return String::new();
    }
    let mut at: Vec<String> = r.suspicious_at.iter().take(3).map(|s| model::mmss(*s)).collect();
    at.dedup();
    let more = r.suspicious_at.len().saturating_sub(3);
    format!("at {}{}", at.join(", "), if more > 0 { format!(", {more} more") } else { String::new() })
}

/// Lays out (and with `cx`, paints) the result panel in `r` (its bottom is
/// ignored); returns the panel height.
unsafe fn finish_panel(dc: HDC, s: &St, d: &super::Disc, f: &model::Finish, r: RECT, mut cx: Option<&mut Cx>) -> i32 {
    let sk = skin::cur();
    let fnt = ui::font(Font::Normal);
    let fb = ui::font(Font::Bold);
    let icon_d = px(16.0);
    let x0 = r.left + px(12.0) + icon_d + px(8.0);
    let right = r.right - px(12.0);
    let lh = px(18.0);
    let ph = ui::pill_h();
    let warn_ink = skin::mix(ui::amber(), sk.row_text, 0.3);

    // Actions: the re-rip button when needed, then plain links.
    let mut acts: Vec<(String, Hit, i32)> = Vec::new();
    if !f.failed.is_empty() {
        let l = format!("Re-rip {}", count(f.failed.len(), "Track", "Tracks"));
        let w = ui::pill_w(dc, &l, fnt);
        acts.push((l, Hit::Rerip, w));
    }
    if f.error.is_none() {
        for (l, h, on) in [
            ("Open in Library", Hit::OpenLibrary, f.added.is_some_and(|n| n > 0)),
            ("Show Folder", Hit::OpenFolder, f.folder.is_some()),
            ("View Log", Hit::OpenLog, f.log.is_some()),
            ("View .nfo", Hit::OpenNfo, f.nfo.is_some()),
        ] {
            if on {
                acts.push((l.to_string(), h, ui::measure_f(dc, l, fnt)));
            }
        }
    }
    let link_gap = px(19.0);
    let acts_w: i32 = acts.iter().map(|a| a.2).sum::<i32>() + link_gap * (acts.len() as i32 - 1).max(0);

    // Summary facts, wrapped between facts (never mid-fact).
    let facts = finish_facts(s, d, f);
    let sep = "  \u{00b7}  ";
    let sep_w = ui::measure_f(dc, sep, fnt);
    let widths: Vec<i32> = facts.iter().enumerate().map(|(k, (t, _))| ui::measure_f(dc, t, if k == 0 { fb } else { fnt })).collect();
    let one_line: i32 = widths.iter().sum::<i32>() + sep_w * (facts.len() as i32 - 1).max(0);
    let inline = acts.is_empty() || one_line <= right - x0 - acts_w - px(28.0);
    let text_r = if inline && !acts.is_empty() { right - acts_w - px(28.0) } else { right };
    let mut lines: Vec<Vec<(usize, i32)>> = vec![Vec::new()];
    let mut x = x0;
    for (k, w) in widths.iter().enumerate() {
        let lead = if lines.last().is_some_and(|l| !l.is_empty()) { sep_w } else { 0 };
        if lead > 0 && x + lead + w > text_r {
            lines.push(Vec::new());
            x = x0;
        } else {
            x += lead;
        }
        lines.last_mut().expect("line").push((k, x));
        x += w;
    }
    let pad = px(9.0);
    let top = r.top + pad;
    let text_h = lines.len() as i32 * lh;
    let row1 = if inline && !acts.is_empty() { text_h.max(ph) } else { text_h };
    let mut y = top + row1;
    let acts_y = if inline { top + (row1 - ph) / 2 } else { y + px(7.0) };
    if !inline {
        y += px(7.0) + ph;
    }
    // Problem rows.
    let rows: Vec<(String, String, bool, String)> = {
        let mut v: Vec<(String, String, bool, String)> = f
            .problems
            .iter()
            .map(|p| (p.track.map_or("Disc".to_string(), |t| format!("Track {t:02}")), p.what.clone(), p.severe, problem_where(d, p)))
            .collect();
        if v.len() > PROBLEM_ROWS {
            let more = v.len() - (PROBLEM_ROWS - 1);
            v.truncate(PROBLEM_ROWS - 1);
            v.push((String::new(), format!("and {more} more in the log"), false, String::new()));
        }
        v
    };
    let prh = px(17.0);
    let probs_y = y + px(9.0);
    if !rows.is_empty() {
        y = probs_y + px(4.0) + rows.len() as i32 * prh;
    }
    let h = y + pad - r.top;
    let Some(cx) = cx.as_deref_mut() else { return h };

    // Panel: flat, a 1 px frame; the outcome icon before the summary.
    let (pw, phh) = ((r.right - r.left) as f32, h as f32);
    let g = G::new(dc);
    g.rect(r.left as f32, r.top as f32, pw, phh, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.055), skin::mix(sk.list_bg, sk.row_text, 0.03)));
    g.rect(r.left as f32, r.top as f32, pw, 1.0, Fill::Solid(ui::edge()));
    g.rect(r.left as f32, (r.top + h - 1) as f32, pw, 1.0, Fill::Solid(skin::mix(sk.list_bg, ui::black(), 0.45)));
    g.rect(r.left as f32, r.top as f32, 1.0, phh, Fill::Solid(ui::edge()));
    g.rect((r.right - 1) as f32, r.top as f32, 1.0, phh, Fill::Solid(ui::edge()));
    let iy = top + (row1 - text_h) / 2 + (lh - icon_d) / 2;
    ui::result_icon(&g, (r.left + px(12.0)) as f32, iy as f32, icon_d as f32, f.level());
    drop(g);
    // Summary line(s).
    let ty = top + (row1 - text_h) / 2;
    for (i, l) in lines.iter().enumerate() {
        let yy = ty + i as i32 * lh;
        for (n, (k, x)) in l.iter().enumerate() {
            if n > 0 {
                ui::line(dc, sep, ui::rc(*x - sep_w, yy, sep_w, lh), ui::dim(), fnt, DT_LEFT);
            }
            let (t, warn) = &facts[*k];
            let ink = if *k == 0 {
                if f.error.is_some() { skin::mix(ui::red(), sk.row_text, 0.25) } else { sk.row_text }
            } else if *warn {
                warn_ink
            } else {
                ui::soft()
            };
            ui::line(dc, t, ui::rc(*x, yy, widths[*k] + px(2.0), lh), ink, if *k == 0 { fb } else { fnt }, DT_LEFT);
        }
    }

    // Actions.
    let g = G::new(dc);
    let mut ax = if inline { right - acts_w } else { x0 };
    for (n, (l, hit, w)) in acts.iter().enumerate() {
        let hot = cx.hot(*hit);
        if *hit == Hit::Rerip {
            let rr = ui::pill(dc, &g, ax, acts_y, ph, l, Pill::Primary, hot, fnt);
            cx.hit(rr, *hit);
        } else {
            if n > 0 && acts[n - 1].1 != Hit::Rerip {
                let sx = ax - link_gap / 2;
                g.rect(sx as f32, (acts_y + px(6.0)) as f32, 1.0, (ph - px(12.0)) as f32, Fill::Solid(ui::edge()));
            }
            let ink = if hot { sk.accent_hi } else { ui::teal() };
            ui::line(dc, l, ui::rc(ax, acts_y, *w + px(2.0), ph), ink, fnt, DT_LEFT);
            if hot {
                g.rect(ax as f32, (acts_y + ph / 2 + px(7.0)) as f32, *w as f32, 1.0, Fill::Solid(ink));
            }
            cx.hit(ui::rc(ax - px(4.0), acts_y, *w + px(8.0), ph), *hit);
        }
        ax += w + link_gap;
    }
    drop(g);

    // Problems: Track / what / where, in columns.
    if !rows.is_empty() {
        let g = G::new(dc);
        g.rect(x0 as f32, (probs_y - px(5.0)) as f32, (right - x0) as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, sk.row_text, 0.09)));
        drop(g);
        let c1 = ui::measure_f(dc, "Track 00", fnt) + px(18.0);
        let what_w = rows.iter().map(|r| ui::measure_f(dc, &r.1, fnt)).max().unwrap_or(0).min((right - x0 - c1) * 3 / 5);
        let c3 = x0 + c1 + what_w + px(28.0);
        for (i, (who, what, severe, at)) in rows.iter().enumerate() {
            let yy = probs_y + i as i32 * prh;
            ui::line(dc, who, ui::rc(x0, yy, c1, prh), ui::dim(), fnt, DT_LEFT);
            let ink = if *severe { warn_ink } else if who.is_empty() { ui::dim() } else { ui::soft() };
            let wr = if at.is_empty() { right } else { c3 - px(12.0) };
            ui::line(dc, what, ui::rc(x0 + c1, yy, wr - x0 - c1, prh), ink, fnt, DT_LEFT);
            if !at.is_empty() {
                ui::line(dc, at, ui::rc(c3, yy, right - c3, prh), ui::dim(), fnt, DT_LEFT);
            }
        }
    }
    h
}

// ----------------------------------------------------------------- list --

struct Cols {
    check: i32,
    no: i32,
    title: i32,
    artist: Option<i32>,
    len: i32,
    status: i32,
    right: i32,
}

fn cols(l: i32, r: i32, comp: bool) -> Cols {
    let status_w = ((r - l) as f32 * 0.40).clamp(px(220.0) as f32, px(560.0) as f32) as i32;
    let len_w = px(52.0);
    let check = l;
    let no = check + px(28.0);
    let title = no + px(32.0);
    let status = r - status_w;
    let len = status - len_w;
    let artist = comp.then(|| title + (len - title) * 11 / 20);
    Cols { check, no, title, artist, len, status, right: r }
}

fn setup_needed(s: &St) -> bool {
    let Some(slot) = s.slots.get(s.sel) else { return false };
    if slot.disc.is_none() {
        return false;
    }
    if s.view.force_setup {
        return true;
    }
    let model = slot.model.clone().unwrap_or_default();
    let rs = super::rip_settings();
    if rs.setup_done.contains(&model) {
        return false;
    }
    match slot.configured_offset() {
        None => true,
        Some(c) => slot.confirmations(c) < model::CONFIRM_DISCS && slot.disc.as_ref().is_some_and(|d| d.rip.is_none()),
    }
}

/// Blocks under the header band, in content order.
enum Block {
    Setup,
    Finish,
    Tray,
    List,
}

/// Heights of the blocks (gaps included) for content width `w`.
unsafe fn blocks(dc: HDC, s: &St, w: i32) -> Vec<(Block, i32)> {
    let Some(slot) = s.slots.get(s.sel) else { return Vec::new() };
    let gap = px(12.0);
    let Some(d) = slot.disc.as_ref() else {
        return vec![(Block::Tray, tray_h(w) + gap * 2)];
    };
    let mut v = Vec::new();
    if setup_needed(s) {
        v.push((Block::Setup, px(68.0) + gap));
    }
    if let Some(f) = d.rip.as_ref().and_then(|r| r.finish.as_ref()) {
        v.push((Block::Finish, finish_panel(dc, s, d, f, ui::rc(0, 0, w, 0), None) + gap));
    }
    let lead = if v.is_empty() { 0 } else { gap };
    v.push((Block::List, lead + header_h() + rows_h(d)));
    v
}

fn rows_h(d: &super::Disc) -> i32 {
    (d.tracks.len() + (d.htoa_secs > 0) as usize) as i32 * rh()
}

/// Everything under the header band: cards (setup / finish / empty tray)
/// and the track list, one scrolling area with a sticky list header.
unsafe fn paint_below(dc: HDC, s: &St, l: &Lay, cx: &mut Cx) {
    let sk = skin::cur();
    {
        let g = G::new(dc);
        g.rect(0.0, (l.top_h - 1) as f32, l.avail as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, ui::black(), 0.55)));
    }
    let Some(slot) = s.slots.get(s.sel) else { return };
    let (vt, vb) = (l.top_h, l.h);
    let vh = (vb - vt).max(1);
    let m = l.m;
    let mut sbw = 0;
    let mut bl = blocks(dc, s, l.avail - m * 2);
    let mut content: i32 = bl.iter().map(|b| b.1).sum();
    if content > vh {
        sbw = sb_w();
        bl = blocks(dc, s, l.avail - m * 2 - sbw);
        content = bl.iter().map(|b| b.1).sum();
    }
    let max_scroll = (content - vh).max(0);
    let scroll = s.view.scroll.clamp(0, max_scroll);
    let view = RECT { left: 0, top: vt, right: l.avail - sbw, bottom: vb };
    cx.vp_h = vh;
    cx.sb[0] = (max_scroll > 0).then(|| (sb_rect(RECT { left: l.avail - sbw, top: vt, right: l.avail, bottom: vb }), content, vh, scroll));
    let saved = SaveDC(dc);
    IntersectClipRect(dc, view.left, view.top, view.right, view.bottom);
    cx.clip = Some(view);
    let (left, right) = (m, l.avail - m - sbw);
    let mut off = 0;
    for (b, h) in &bl {
        let y = vt - scroll + off;
        match b {
            Block::Tray => paint_tray_cards(dc, s, l, y + px(12.0), right, cx),
            Block::Setup => paint_setup(dc, slot, ui::rc(left, y + px(12.0), right - left, px(68.0)), cx),
            Block::Finish => {
                if let Some(d) = slot.disc.as_ref() {
                    if let Some(f) = d.rip.as_ref().and_then(|r| r.finish.as_ref()) {
                        finish_panel(dc, s, d, f, ui::rc(left, y + px(12.0), right - left, h - px(12.0)), Some(&mut *cx));
                    }
                }
            }
            Block::List => {
                let rows = slot.disc.as_ref().map_or(0, rows_h);
                let hy = y + h - header_h() - rows;
                cx.rows_off = off + (hy - y) + header_h();
                paint_list(dc, s, hy, view, cx);
            }
        }
        off += h;
    }
    cx.clip = None;
    RestoreDC(dc, saved);
}

/// The track list: its header row at `hy` (sticking to the top of `view`
/// when scrolled past), the rows under it.
unsafe fn paint_list(dc: HDC, s: &St, hy: i32, view: RECT, cx: &mut Cx) {
    let sk = skin::cur();
    let Some(slot) = s.slots.get(s.sel) else { return };
    let Some(d) = &slot.disc else { return };
    let rh = rh();
    let hh = header_h();
    let n_rows = d.tracks.len() + if d.htoa_secs > 0 { 1 } else { 0 };
    // Rows from their natural place; the header sticks at the top.
    let rows_y = hy + hh;
    let top_y = hy.max(view.top);
    let top = top_y + hh;
    let bottom = view.bottom;
    // Edge to edge like the song list; the scrollbar on the right.
    let (left, right) = (view.left, view.right);
    let comp = d.compilation();
    let c = cols(left + px(10.0), right - px(10.0), comp);
    let live = d.rip.as_ref().and_then(|r| r.live.lock().ok().map(|x| x.clone()));
    let results = d.rip.as_ref().map(|r| &r.results);
    let ripping = d.ripping();
    // Header: the song list's header cells.
    let hf = ui::font(Font::Normal);
    let cells: Vec<(RECT, &str, bool)> = {
        let st_h = if ripping { "Progress" } else if results.is_some_and(|r| !r.is_empty()) { "Result" } else if d.results.accuraterip.is_some() || d.lookup == Lookup::Running { "AccurateRip" } else { "Status" };
        let mut v = vec![(RECT { left, top: top_y, right: c.no, bottom: top }, "", false), (RECT { left: c.no, top: top_y, right: c.title, bottom: top }, "#", true)];
        match c.artist {
            Some(a) => {
                v.push((RECT { left: c.title, top: top_y, right: a, bottom: top }, "Title", false));
                v.push((RECT { left: a, top: top_y, right: c.len, bottom: top }, "Artist", false));
            }
            None => v.push((RECT { left: c.title, top: top_y, right: c.len, bottom: top }, "Title", false)),
        }
        v.push((RECT { left: c.len, top: top_y, right: c.status, bottom: top }, "Time", true));
        v.push((RECT { left: c.status, top: top_y, right, bottom: top }, st_h, false));
        v
    };
    // Rows (clipped under the header).
    let list = RECT { left, top, right, bottom };
    cx.list = list;
    cx.rows_y = rows_y;
    let saved = SaveDC(dc);
    IntersectClipRect(dc, left, top, right, bottom);
    let outer_clip = cx.clip.replace(list);
    let editing = s.view.editing;
    let cur_track = live.as_ref().and_then(|x| if ripping { x.track } else { None });
    let htoa = (d.htoa_secs > 0) as usize;
    let f_n = ui::font(Font::Normal);
    let f_b = ui::font(Font::Bold);
    let ck = px(13.0);
    // Stripes continue to the bottom, like the song list.
    let first = ((top - rows_y) / rh).max(0) as usize;
    let mut v = first;
    let mut ry = rows_y + first as i32 * rh;
    while ry < bottom {
        let rr = ui::rc(left, ry, right - left, rh);
        let real = v < n_rows;
        let sel = real && s.view.focus_row == Some(v);
        let hot = real && s.view.hot_row == Some(v);
        let track_i = v.checked_sub(htoa);
        let number = if v < htoa { Some(0u8) } else { track_i.and_then(|i| d.tracks.get(i)).map(|t| t.number) };
        let current = real && number.is_some() && cur_track == number;
        sk.row_bg(dc, &rr, v % 2 == 1, sel, cx.focused, hot);
        if !real {
            ry += rh;
            v += 1;
            continue;
        }
        if current && !sel {
            let g = G::new(dc);
            g.rect(rr.left as f32, rr.top as f32, (rr.right - rr.left) as f32, rh as f32, Fill::A(gfx::ca(sk.accent, 22)));
            g.rect(rr.left as f32, rr.top as f32, px(3.0) as f32, rh as f32, Fill::Solid(sk.accent));
        }
        let sel_ink = sel && cx.focused;
        let cy = ry + rh / 2;
        if v < htoa {
            // Hidden track (HTOA) row.
            let on = d.rip_htoa;
            let g = G::new(dc);
            ui::check_d(&g, c.check + px(4.0), ry + (rh - ck) / 2, ck, on, cx.hot(Hit::CheckHtoa), false);
            drop(g);
            if !ripping {
                cx.hit(ui::rc(c.check, ry, px(22.0), rh), Hit::CheckHtoa);
            }
            let ink = if sel_ink { sk.sel_text } else if current { sk.playing } else { ui::soft() };
            ui::line(dc, "00", ui::rc(c.no, ry, c.title - c.no - px(6.0), rh), if sel_ink { sk.sel_text } else { sk.dim }, f_n, DT_RIGHT);
            let tw = ui::measure_f(dc, "Hidden track", f_n);
            ui::line(dc, "Hidden track", ui::rc(c.title + px(6.0), ry, c.len - c.title, rh), ink, if current { f_b } else { f_n }, DT_LEFT);
            let g = G::new(dc);
            ui::tag(dc, &g, c.title + px(12.0) + tw, cy, "HTOA", ui::teal());
            drop(g);
            ui::line(dc, &crate::app::fmt_time(d.htoa_secs as u64), ui::rc(c.len, ry, c.status - c.len - px(6.0), rh), if sel_ink { sk.sel_text } else { sk.dim }, f_n, DT_RIGHT);
            status_cell(dc, d, 0, live.as_ref(), results, ripping, ui::rc(c.status + px(6.0), ry, c.right - c.status - px(6.0), rh), sel_ink, cx);
            ry += rh;
            v += 1;
            continue;
        }
        let i = track_i.unwrap_or(0);
        let t = &d.tracks[i];
        let g = G::new(dc);
        ui::check_d(&g, c.check + px(4.0), ry + (rh - ck) / 2, ck, t.selected, cx.hot(Hit::Check(i)), false);
        drop(g);
        if !ripping {
            cx.hit(ui::rc(c.check, ry, px(22.0), rh), Hit::Check(i));
        }
        let ink = if sel_ink { sk.sel_text } else if current { sk.playing } else if t.selected { sk.row_text } else { sk.dim };
        let dim_ink = if sel_ink { sk.sel_text } else { sk.dim };
        ui::line(dc, &format!("{:02}", t.number), ui::rc(c.no, ry, c.title - c.no - px(6.0), rh), if current && !sel_ink { sk.playing } else { dim_ink }, f_n, DT_RIGHT);
        let meta = d.meta.tracks.get(&t.number);
        let title = meta.map(|m| m.title.clone()).unwrap_or_default();
        let tend = c.artist.unwrap_or(c.len) - px(6.0);
        let tags_w = (if t.pre_emphasis { ui::tag_w(dc, "PRE") + px(5.0) } else { 0 }) + (if t.isrc.is_some() { ui::tag_w(dc, "ISRC") + px(5.0) } else { 0 });
        let tf = if current { f_b } else { f_n };
        let room = (tend - c.title - px(6.0) - tags_w - px(6.0)).max(px(30.0));
        let cell = ui::rc(c.title + px(6.0), ry + 1, room, rh - 2);
        let used = if ripping {
            ui::line(dc, &title, cell, ink, tf, DT_LEFT);
            ui::measure_f(dc, &title, tf).min(room)
        } else {
            editable(dc, cx, &title, "Title", cell, tf, ink, Field::Title(i), editing)
        };
        if editing != Some(Field::Title(i)) {
            let mut tx = c.title + px(12.0) + used;
            let g = G::new(dc);
            if t.pre_emphasis {
                tx += ui::tag(dc, &g, tx, cy, "PRE", ui::amber()) + px(5.0);
            }
            if t.isrc.is_some() {
                ui::tag(dc, &g, tx, cy, "ISRC", ui::teal());
            }
        }
        if let Some(a) = c.artist {
            let art = meta.and_then(|m| m.artist.clone()).unwrap_or_else(|| d.meta.artist.clone());
            let cell = ui::rc(a + px(6.0), ry + 1, c.len - a - px(12.0), rh - 2);
            if ripping {
                ui::line(dc, &art, cell, if sel_ink { sk.sel_text } else { ui::soft() }, f_n, DT_LEFT);
            } else {
                editable(dc, cx, &art, "Artist", cell, f_n, if sel_ink { sk.sel_text } else { ui::soft() }, Field::TArtist(i), editing);
            }
        }
        ui::line(dc, &crate::app::fmt_time(t.secs as u64), ui::rc(c.len, ry, c.status - c.len - px(6.0), rh), if sel_ink { sk.sel_text } else { ui::soft() }, f_n, DT_RIGHT);
        status_cell(dc, d, t.number, live.as_ref(), results, ripping, ui::rc(c.status + px(6.0), ry, c.right - c.status - px(6.0), rh), sel_ink, cx);
        ry += rh;
        v += 1;
    }
    RestoreDC(dc, saved);
    cx.clip = outer_clip;
    cx.hit(ui::rc(left, top, right - left, bottom - top), Hit::Scroll);
    // The header last (over rows scrolled under it).
    for (r, name, right_al) in &cells {
        sk.header_item(dc, r, false, false);
        let pad = px(6.0);
        let tr = RECT { left: r.left + pad, top: r.top, right: r.right - pad, bottom: r.bottom - 1 };
        ui::line(dc, name, tr, sk.header_text, hf, if *right_al { DT_RIGHT } else { DT_LEFT });
    }
    {
        let g = G::new(dc);
        let all = d.tracks.iter().all(|t| t.selected);
        let none = d.tracks.iter().all(|t| !t.selected);
        ui::check_d(&g, c.check + px(4.0), top_y + (hh - px(13.0)) / 2, px(13.0), all, cx.hot(Hit::CheckAll), !all && !none);
    }
    if !ripping {
        cx.hit(ui::rc(c.check, top_y, px(22.0), hh), Hit::CheckAll);
    }
}

/// AccurateRip / progress + sector strip / result.
#[allow(clippy::too_many_arguments)]
unsafe fn status_cell(dc: HDC, d: &super::Disc, n: u8, live: Option<&model::Live>, results: Option<&std::collections::BTreeMap<u8, model::TrackResult>>, ripping: bool, r: RECT, sel: bool, cx: &mut Cx) {
    let sk = skin::cur();
    let f = ui::font(Font::Normal);
    let rh = r.bottom - r.top;
    let cy = r.top + rh / 2;
    if let Some(res) = results.and_then(|m| m.get(&n)) {
        let state = if res.failed() { if res.suspicious_at.is_empty() { 2 } else { 3 } } else if res.accurate() { 1 } else { 0 };
        let c = match state {
            1 => sk.accent,
            2 => ui::amber(),
            3 => ui::red(),
            _ => ui::teal(),
        };
        let g = G::new(dc);
        ui::dot(&g, (r.left + px(5.0)) as f32, cy as f32, state, cx.t);
        drop(g);
        let crc = res.crc_text();
        let fb = ui::font(Font::Bold);
        let crc_w = ui::measure_f(dc, &crc, f);
        let avail = r.right - r.left - px(16.0);
        // As many of the badge's facts as fit (never cut mid-word).
        let parts = res.badge_parts();
        let mut b = parts.first().cloned().unwrap_or_default();
        for p in parts.iter().skip(1) {
            let more = format!("{b}, {p}");
            if ui::measure_f(dc, &more, fb) > avail {
                break;
            }
            b = more;
        }
        let show_crc = avail - ui::measure_f(dc, &b, fb) - px(12.0) >= crc_w;
        let bw = if show_crc { avail - crc_w - px(12.0) } else { avail };
        ui::line(dc, &b, ui::rc(r.left + px(16.0), r.top, bw, rh), if sel { sk.sel_text } else { skin::mix(c, sk.row_text, 0.25) }, fb, DT_LEFT);
        if show_crc {
            let cr = ui::rc(r.right - crc_w - px(2.0), r.top, crc_w + px(2.0), rh);
            let hot = cx.hot(Hit::CopyCrc(n as usize));
            ui::line(dc, &crc, cr, if hot { sk.accent_hi } else if sel { sk.sel_text } else { sk.dim }, f, DT_RIGHT);
            cx.hit(cr, Hit::CopyCrc(n as usize));
        }
        return;
    }
    if let Some(l) = live.filter(|_| ripping || d.rip.as_ref().is_some_and(|r| r.finish.is_none())) {
        let Some(p) = l.track_progress(n) else {
            ui::line(dc, "not selected", r, if sel { sk.sel_text } else { sk.dim }, f, DT_LEFT);
            return;
        };
        let t = l.tracks.get(&n);
        let started = t.is_some_and(|t| t.passes_started > 0);
        let bw = px(64.0);
        if !started {
            ui::line(dc, "waiting", ui::rc(r.left, r.top, bw + px(40.0), rh), if sel { sk.sel_text } else { sk.dim }, f, DT_LEFT);
        } else {
            let g = G::new(dc);
            ui::bar(&g, r.left, cy - px(3.0), bw, px(6.0), p, sk.accent, sk.accent_lo);
            // Sector strip.
            let sx = r.left + bw + px(10.0);
            let sw = r.right - sx;
            if sw > px(24.0) {
                let cells = (sw / px(4.0)).clamp(8, 120) as usize;
                let cw = sw as f32 / cells as f32;
                let strip = l.strip(n, cells);
                for (k, c) in strip.iter().enumerate() {
                    let col = match c {
                        None => gfx::ca(sk.row_text, 18),
                        Some(Sector::Clean) => gfx::ca(sk.accent, 200),
                        Some(Sector::ReRead) => gfx::argb(ui::amber()),
                        Some(Sector::Bad) => gfx::argb(ui::red()),
                    };
                    g.rect(sx as f32 + k as f32 * cw, (cy - px(4.0)) as f32, (cw - 1.0).max(1.0), px(8.0) as f32, Fill::A(col));
                }
            }
        }
        return;
    }
    // Before ripping: the AccurateRip database entry.
    let idx = d.tracks.iter().position(|t| t.number == n);
    let txt = match (&d.results.accuraterip, idx) {
        (Some(ArLookup::Found(c)), Some(i)) => {
            let conf: u32 = c.iter().filter_map(|ch| ch.tracks.get(i)).filter(|e| e.crc != 0).map(|e| e.confidence as u32).sum();
            if conf > 0 {
                Some((format!("In database  \u{00b7}  confidence {conf}"), sk.accent))
            } else {
                Some(("Not in database".to_string(), sk.dim))
            }
        }
        (Some(ArLookup::NotInDatabase), _) => Some(("Not in database".to_string(), sk.dim)),
        (None, _) if d.lookup == Lookup::Running => Some(("Looking up\u{2026}".to_string(), sk.dim)),
        _ => None,
    };
    if let Some((t, c)) = txt {
        ui::line(dc, &t, r, if sel { sk.sel_text } else { skin::mix(c, sk.row_text, 0.3) }, f, DT_LEFT);
    } else if n == 0 {
        ui::line(dc, "Pre-gap of track 1", r, if sel { sk.sel_text } else { sk.dim }, f, DT_LEFT);
    }
}

// ---------------------------------------------------------------- setup --

/// One-time drive setup card: read offset (database value, detection,
/// confirmation across discs) and the detected capabilities.
unsafe fn paint_setup(dc: HDC, slot: &super::Slot, r: RECT, cx: &mut Cx) {
    let sk = skin::cur();
    let Some(d) = &slot.disc else { return };
    let g = G::new(dc);
    ui::card(&g, r, Some(ui::teal()));
    let pad = px(14.0);
    let model = slot.model.clone().unwrap_or_else(|| "this drive".into());
    let x = r.left + pad;
    let y = r.top + px(9.0);
    cog(&g, x + px(7.0), y + px(10.0), ui::teal());
    drop(g);
    let f_n = ui::font(Font::Normal);
    let f_b = ui::font(Font::Bold);
    let head = format!("Set up {}  \u{b7}  {}", slot.letter(), model);
    let done_w = ui::pill_w(dc, "Done", f_n);
    let head_room = r.right - pad - done_w - px(12.0) - (x + px(22.0));
    let hw = ui::measure_f(dc, &head, f_b).min(head_room.max(0));
    ui::line(dc, &head, ui::rc(x + px(22.0), y, hw + px(2.0), px(20.0)), sk.row_text, f_b, DT_LEFT);
    // Capabilities.
    let mut caps: Vec<(String, bool)> = Vec::new();
    if let Some(c) = &slot.caps {
        caps.push(("Accurate stream".into(), c.accurate_stream));
        caps.push(("C2 pointers".into(), c.c2_pointers));
        caps.push((format!("Cache {}", c.buffer_kib.map(|k| if k >= 1024 { format!("{} MB", k / 1024) } else { format!("{k} KB") }).unwrap_or_else(|| "?".into())), true));
        caps.push(("CD-Text / ISRC".into(), c.isrc));
    }
    let g = G::new(dc);
    let mut cxp = x + px(22.0) + hw + px(14.0);
    for (t, ok) in &caps {
        let label = format!("{}{}", if *ok { "\u{2713} " } else { "\u{2715} " }, t);
        if cxp + ui::tag_w(dc, &label) > r.right - pad - done_w - px(12.0) {
            break;
        }
        cxp += ui::tag(dc, &g, cxp, y + px(10.0), &label, if *ok { sk.accent } else { ui::dim() }) + px(5.0);
    }
    let dr = ui::pill(dc, &g, r.right - pad - done_w, y, ui::pill_h(), "Done", Pill::Normal, cx.hot(Hit::SetupDone), f_n);
    cx.hit(dr, Hit::SetupDone);
    // Offset row.
    let y2 = y + px(28.0);
    let cfg = slot.configured_offset();
    let sug = lime_ops::rip::offset_suggestion(&d.results);
    let conf = cfg.map_or(0, |c| slot.confirmations(c));
    let txt = match (cfg, &sug) {
        (Some(c), _) => format!("Read offset {c:+}"),
        (None, Some((o, _))) => format!("Read offset: AccurateRip suggests {o:+}"),
        (None, None) => match &d.results.drive_offset {
            Some(DriveOffsetLookup::NotInTable) => "Read offset: drive not in the AccurateRip table".into(),
            _ => "Read offset: unknown".into(),
        },
    };
    let tw = ui::measure_f(dc, &txt, f_n);
    ui::line(dc, &txt, ui::rc(x + px(22.0), y2, tw + px(4.0), ui::pill_h()), sk.row_text, f_n, DT_LEFT);
    let mut bx = x + px(34.0) + tw;
    if cfg.is_some() {
        for k in 0..model::CONFIRM_DISCS {
            let on = k < conf;
            ui::dot(&g, (bx + px(4.0) + k as i32 * px(12.0)) as f32, (y2 + ui::pill_h() / 2) as f32, if on { 1 } else { 0 }, 0.0);
        }
        bx += model::CONFIRM_DISCS as i32 * px(12.0) + px(6.0);
        let t = if conf >= model::CONFIRM_DISCS { "confirmed".to_string() } else { format!("{conf} of {} discs agree", model::CONFIRM_DISCS) };
        let tw2 = ui::measure_f(dc, &t, f_n);
        ui::line(dc, &t, ui::rc(bx, y2, tw2 + px(4.0), ui::pill_h()), ui::soft(), f_n, DT_LEFT);
        bx += tw2 + px(14.0);
    }
    if let Some((o, _)) = &sug {
        if cfg != Some(*o) {
            let label = format!("Use {o:+}");
            if bx + ui::pill_w(dc, &label, f_n) < r.right - pad {
                let rr = ui::pill(dc, &g, bx, y2, ui::pill_h(), &label, Pill::Primary, cx.hot(Hit::UseOffset(*o)), f_n);
                cx.hit(rr, Hit::UseOffset(*o));
                bx = rr.right + px(6.0);
            }
        }
    }
    let can_detect = lime_ops::rip::ar_chunks(&d.results).is_some() && !d.detecting && !d.ripping();
    let label = if d.detecting { "Detecting\u{2026}" } else { "Detect from This Disc" };
    if bx + ui::pill_w(dc, label, f_n) < r.right - pad {
        let rr = ui::pill(dc, &g, bx, y2, ui::pill_h(), label, if can_detect { Pill::Normal } else { Pill::Disabled }, cx.hot(Hit::Detect), f_n);
        if can_detect {
            cx.hit(rr, Hit::Detect);
        }
        bx = rr.right + px(10.0);
    }
    drop(g);
    if let Some(n) = &d.note {
        ui::line(dc, n, ui::rc(bx, y2, r.right - pad - bx, ui::pill_h()), ui::dim(), f_n, DT_LEFT);
    }
}

// --------------------------------------------------------------- drawer --

unsafe fn paint_drawer(dc: HDC, s: &St, l: &Lay, cx: &mut Cx) {
    let sk = skin::cur();
    let r = l.drawer;
    let g = G::new(dc);
    g.rect(r.left as f32 - px(10.0) as f32, 0.0, px(10.0) as f32, l.h as f32, Fill::Stops([(0.0, gfx::ka(0)), (1.0, gfx::ka(90)), (1.0, gfx::ka(90)), (1.0, gfx::ka(90))]));
    g.rect(r.left as f32, 0.0, (r.right - r.left) as f32, l.h as f32, Fill::Solid(sk.sidebar_bg));
    g.rect(r.left as f32, 0.0, 1.0, l.h as f32, Fill::Solid(ui::black()));
    drop(g);
    let pad = px(16.0);
    let sbw = if s.view.drawer_h > l.h { sb_w() } else { 0 };
    let x = r.left + pad;
    let wdt = r.right - r.left - pad * 2 - sbw;
    IntersectClipRect(dc, r.left, 0, r.right - sbw, l.h);
    let mut y = px(14.0) - s.view.drawer_scroll;
    let y_start = y;
    ui::line(dc, "Rip Settings", ui::rc(x, y, wdt, px(24.0)), sk.row_text, ui::font(Font::Big), DT_LEFT);
    let g = G::new(dc);
    let close = "Close";
    let cr = ui::pill(dc, &g, x + wdt - ui::pill_w(dc, close, ui::font(Font::Normal)), y + px(1.0), ui::pill_h(), close, Pill::Normal, cx.hot(Hit::Close), ui::font(Font::Normal));
    cx.hit(cr, Hit::Close);
    y += px(34.0);
    let rs = super::rip_settings();
    let hv = cx.hover;
    let seg_hot = |pred: &dyn Fn(Hit) -> Option<usize>| hv.and_then(pred);
    let fnn = ui::font(Font::Normal);
    let section = |dc: HDC, y: &mut i32, t: &str| {
        let g = G::new(dc);
        g.rect(x as f32, *y as f32, wdt as f32, 1.0, Fill::Solid(skin::mix(sk.sidebar_bg, sk.row_text, 0.1)));
        drop(g);
        *y += px(10.0);
        ui::caption(dc, t, x, *y, wdt);
        *y += px(22.0);
    };
    let hint = |dc: HDC, y: &mut i32, t: &str| {
        *y += ui::para(dc, t, ui::rc(x, *y, wdt, px(60.0)), ui::dim(), fnn) + px(10.0);
    };
    // Insert behaviour.
    section(dc, &mut y, "WHEN A DISC IS INSERTED");
    let ins = [InsertAction::Nothing, InsertAction::Show, InsertAction::Rip];
    let on = ins.iter().position(|a| *a == rs.insert).unwrap_or(1);
    let segs = ui::segmented(dc, &g, x, y, &["Do nothing", "Show it", "Show & rip"], on, seg_hot(&|h| if let Hit::OnInsert(a) = h { ins.iter().position(|x| *x == a) } else { None }));
    for (k, rr) in segs.into_iter().enumerate() {
        cx.hit(rr, Hit::OnInsert(ins[k]));
    }
    y += ui::pill_h() + px(12.0);
    let rr = ui::check_label(dc, &g, x, y, rs.eject_when_done, cx.hot(Hit::EjectDone), "Eject when done (batch ripping)", rs.insert == InsertAction::Rip);
    if rs.insert == InsertAction::Rip {
        cx.hit(rr, Hit::EjectDone);
    }
    y += px(30.0);
    // Format.
    section(dc, &mut y, "FORMAT");
    let mut fx = x;
    let flac = ui::pill(dc, &g, fx, y, ui::pill_h(), "FLAC", Pill::Toggle(true), false, fnn);
    fx = flac.right + px(6.0);
    for (label, on, hit) in [("+ ALAC copy", rs.alac, Hit::Alac), ("+ AAC copy", rs.aac, Hit::Aac)] {
        let rr = ui::pill(dc, &g, fx, y, ui::pill_h(), label, Pill::Toggle(on), cx.hot(hit), fnn);
        cx.hit(rr, hit);
        fx = rr.right + px(6.0);
    }
    y += ui::pill_h() + px(12.0);
    let rr = ui::check_label(dc, &g, x, y, rs.replaygain, cx.hot(Hit::Rg), "ReplayGain tags (track + album)", true);
    cx.hit(rr, Hit::Rg);
    y += px(30.0);
    // Read mode.
    section(dc, &mut y, "READ MODE");
    let modes = ["secure", "burst", "paranoid"];
    let on = modes.iter().position(|m| *m == rs.mode).unwrap_or(0);
    let segs = ui::segmented(dc, &g, x, y, &["Secure (recommended)", "Burst", "Paranoid"], on, seg_hot(&|h| if let Hit::Mode(m) = h { Some(m as usize) } else { None }));
    for (k, rr) in segs.into_iter().enumerate() {
        cx.hit(rr, Hit::Mode(k as u8));
    }
    y += ui::pill_h() + px(8.0);
    let h = match on {
        1 => "Fast single reads; errors are only reported.",
        2 => "Slowest: small units, the cache flushed before every re-read.",
        _ => "Every sector is read twice and compared.",
    };
    hint(dc, &mut y, h);
    let rr = ui::check_label(dc, &g, x, y, rs.test_and_copy, cx.hot(Hit::TestCopy), "Test & copy (compare CRCs)", true);
    cx.hit(rr, Hit::TestCopy);
    y += px(30.0);
    // Folder + naming.
    section(dc, &mut y, "SAVE TO");
    let root = super::output_root(&rs);
    let bw = ui::pill_w(dc, "Browse\u{2026}", fnn);
    let fr = ui::rc(x, y, wdt - bw - px(8.0), px(24.0));
    ui::field(&g, fr, false, false);
    ui::line(dc, &root.display().to_string(), ui::rc(fr.left + px(7.0), fr.top, fr.right - fr.left - px(12.0), px(24.0)), sk.field_text, fnn, DT_LEFT | DT_PATH_ELLIPSIS);
    let br = ui::pill(dc, &g, x + wdt - bw, y + px(1.0), ui::pill_h(), "Browse\u{2026}", Pill::Normal, cx.hot(Hit::Browse), fnn);
    cx.hit(br, Hit::Browse);
    y += px(32.0);
    ui::line(dc, "File names", ui::rc(x, y, wdt, px(16.0)), ui::soft(), fnn, DT_LEFT);
    y += px(18.0);
    let tr = ui::rc(x, y, wdt, px(24.0));
    let editing_t = s.view.editing == Some(Field::Template);
    ui::field(&g, tr, editing_t, cx.hot(Hit::Edit(Field::Template)));
    if !editing_t {
        ui::line(dc, &rs.template, ui::rc(x + px(7.0), y, wdt - px(12.0), px(24.0)), sk.field_text, fnn, DT_LEFT);
    }
    cx.hit(tr, Hit::Edit(Field::Template));
    cx.cells.push((Field::Template, RECT { left: tr.left + px(5.0), ..tr }));
    y += px(28.0);
    let preview = template_preview(s, &rs);
    ui::line(dc, &preview, ui::rc(x, y, wdt, px(16.0)), ui::dim(), fnn, DT_LEFT | DT_PATH_ELLIPSIS);
    y += px(28.0);
    // Extra files.
    section(dc, &mut y, "EXTRA FILES");
    let extras: [(&str, bool); 7] = [(".cue", rs.cue), (".log", rs.log), (".nfo", rs.nfo), (".sfv", rs.sfv), (".md5", rs.md5), (".sha256", rs.sha256), ("cover.jpg", rs.cover_jpg)];
    let colw = wdt / 4;
    for (k, (label, on)) in extras.iter().enumerate() {
        let (ex, ey) = (x + (k as i32 % 4) * colw, y + (k as i32 / 4) * px(26.0));
        // The cue sheet and the log are always written (the log is what
        // re-rips and verification build on).
        let fixed = k < 2;
        let rr = ui::check_label(dc, &g, ex, ey, *on || fixed, cx.hot(Hit::Extra(k as u8)), label, !fixed);
        if !fixed {
            cx.hit(rr, Hit::Extra(k as u8));
        }
    }
    y += px(56.0);
    // Library / online.
    section(dc, &mut y, "AFTER RIPPING");
    let rr = ui::check_label(dc, &g, x, y, rs.into_library, cx.hot(Hit::Library), "Add the files to the library", true);
    cx.hit(rr, Hit::Library);
    y += px(26.0);
    let on = crate::app::settings().online.enabled;
    let rr = ui::check_label(dc, &g, x, y, on, cx.hot(Hit::Online), "Look discs up online", true);
    cx.hit(rr, Hit::Online);
    y += px(22.0);
    let rx = x + px(24.0);
    y += ui::para(dc, "MusicBrainz names and cover art, AccurateRip and CTDB verification.", ui::rc(rx, y, x + wdt - rx, px(40.0)), ui::dim(), fnn) + px(12.0);
    // Drive.
    if let Some(slot) = s.slots.get(s.sel) {
        section(dc, &mut y, "DRIVE");
        let model = slot.model.clone().unwrap_or_else(|| format!("Drive {}", slot.letter()));
        y += ui::para(dc, &format!("{}  \u{00b7}  {}", slot.letter(), model), ui::rc(x, y, wdt, px(32.0)), sk.row_text, ui::font(Font::Bold)) + px(6.0);
        if let Some(c) = &slot.caps {
            let mut tx = x;
            for (t, ok) in [("Accurate stream", c.accurate_stream), ("C2", c.c2_pointers), ("ISRC", c.isrc), ("UPC", c.upc)] {
                let label = format!("{}{t}", if ok { "\u{2713} " } else { "\u{2715} " });
                if tx + ui::tag_w(dc, &label) > x + wdt {
                    break;
                }
                tx += ui::tag(dc, &g, tx, y + px(8.0), &label, if ok { sk.accent } else { ui::dim() }) + px(5.0);
            }
            y += px(24.0);
            // The back end's probe: what it found and what it recommends.
            let (l1, l2) = match &slot.profile {
                Some(p) => (p.summary_line(), format!("Recommended: {}", p.recommendation_text())),
                None => (c.buffer_kib.map(|k| format!("Drive cache {k} KB")).unwrap_or_else(|| "Drive cache: unknown".into()), String::new()),
            };
            for t in [l1, l2].into_iter().filter(|l| !l.is_empty()) {
                y += ui::para(dc, &t, ui::rc(x, y, wdt, px(80.0)), ui::dim(), fnn) + px(4.0);
            }
            y += px(4.0);
        } else {
            hint(dc, &mut y, "Its features are checked when a disc is read.");
        }
        let cfg = slot.configured_offset();
        let conf = cfg.map_or(0, |c| slot.confirmations(c));
        let t = match cfg {
            Some(c) => format!("Read offset {c:+}  \u{00b7}  {}", if conf >= model::CONFIRM_DISCS { "confirmed".to_string() } else { format!("{conf} of {} discs confirmed", model::CONFIRM_DISCS) }),
            None => "Read offset not set".into(),
        };
        ui::line(dc, &t, ui::rc(x, y, wdt, px(18.0)), ui::soft(), fnn, DT_LEFT);
        y += px(26.0);
        let mut bx = x;
        if let Some((o, _)) = slot.disc.as_ref().and_then(|d| lime_ops::rip::offset_suggestion(&d.results)) {
            if cfg != Some(o) {
                let rr = ui::pill(dc, &g, bx, y, ui::pill_h(), &format!("Use {o:+} (AccurateRip)"), Pill::Primary, cx.hot(Hit::UseOffset(o)), fnn);
                cx.hit(rr, Hit::UseOffset(o));
                bx = rr.right + px(6.0);
                if bx + ui::pill_w(dc, "Detect from This Disc", fnn) > x + wdt {
                    bx = x;
                    y += ui::pill_h() + px(8.0);
                }
            }
        }
        let can = slot.disc.as_ref().is_some_and(|d| lime_ops::rip::ar_chunks(&d.results).is_some() && !d.detecting && !d.ripping());
        let rr = ui::pill(dc, &g, bx, y, ui::pill_h(), "Detect from This Disc", if can { Pill::Normal } else { Pill::Disabled }, cx.hot(Hit::Detect), fnn);
        if can {
            cx.hit(rr, Hit::Detect);
        }
        y += ui::pill_h() + px(16.0);
    }
    drop(g);
    SelectClipRgn(dc, null_mut());
    cx.drawer_h = y - y_start + px(14.0);
    cx.sb[1] = (cx.drawer_h > l.h && s.view.drawer_t >= 1.0).then(|| (sb_rect(RECT { left: r.right - sb_w(), top: 0, right: r.right, bottom: l.h }), cx.drawer_h, l.h, s.view.drawer_scroll));
}

fn template_preview(s: &St, rs: &model::RipSettings) -> String {
    // The real names: lime-organize's layout for the disc in the drive.
    if let Some(d) = s.slots.get(s.sel).and_then(|x| x.disc.as_ref()) {
        let template = if rs.template.trim().is_empty() || rs.template.trim() == model::DEFAULT_TEMPLATE { lime_organize::Template::Default } else { lime_organize::Template::Custom(rs.template.trim().to_string()) };
        let lib = lime_ops::rip::pipeline::LibraryTarget { root: super::output_root(rs), template, overwrite: false };
        let first = d.tracks.first().map_or(1, |t| t.number);
        if let Ok((paths, _)) = lime_ops::rip::pipeline::library_paths(&d.info, &d.meta, &lib, "flac") {
            if let Some(p) = paths.get(&first) {
                return format!("{}.flac", p.display().to_string().replace('\\', "/"));
            }
        }
    }
    let meta = {
        let mut m = lime_rip::session::AlbumMetadata { artist: "Artist".into(), title: "Album".into(), ..Default::default() };
        m.tracks.insert(1, lime_rip::session::TrackMetadata { title: "Title".into(), ..Default::default() });
        m
    };
    let (ft, _) = rs.templates();
    let p = lime_rip::session::render_template(&ft, &meta, Some(1));
    format!("{}.flac", p.display().to_string().replace('\\', "/"))
}

// ---------------------------------------------------------------- input --

fn hit_at(x: i32, y: i32) -> Option<Hit> {
    with(|s| {
        let dr = s.view.drawer_rect;
        let open = s.view.drawer_t > 0.0;
        let in_drawer = open && x >= dr.left;
        s.view
            .hits
            .iter()
            .rev()
            .filter(|(r, _)| (open && r.left >= dr.left) == in_drawer)
            .find(|(r, h)| *h != Hit::Scroll && x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            .map(|(_, h)| *h)
    })
    .flatten()
}

/// Visual row under (x, y) in the list.
fn row_at(x: i32, y: i32) -> Option<usize> {
    let (l, scroll, n) = with(|s| {
        let d = s.slots.get(s.sel)?.disc.as_ref()?;
        if s.view.drawer_t > 0.0 && x >= s.view.drawer_rect.left {
            return None;
        }
        Some((s.view.list, s.view.rows_y, d.tracks.len() + (d.htoa_secs > 0) as usize))
    })
    .flatten()?;
    if y < l.top || y >= l.bottom || x < l.left || x >= l.right {
        return None;
    }
    let i = ((y - scroll) / rh()) as usize;
    (i < n).then_some(i)
}

fn with_disc<R>(f: impl FnOnce(&mut super::Disc) -> R) -> Option<R> {
    with(|s| {
        let sel = s.sel;
        s.slots.get_mut(sel).and_then(|x| x.disc.as_mut()).map(f)
    })
    .flatten()
}

fn click(hit: Hit) {
    let sel = with(|s| s.sel).unwrap_or(0);
    match hit {
        Hit::Rip => super::start_rip(sel, false),
        Hit::Stop => super::stop_rip(),
        Hit::Eject => super::eject(sel),
        Hit::Insert => super::sim_insert(),
        Hit::Read => super::read_disc(sel, false),
        Hit::Drawer => {
            let on = with(|s| !s.view.drawer).unwrap_or(false);
            set_drawer(on);
        }
        Hit::Close => set_drawer(false),
        Hit::MbRetry => super::start_lookup(sel, true, false),
        Hit::EnableOnline | Hit::Online => {
            let on = !crate::app::settings().online.enabled || hit == Hit::EnableOnline;
            crate::app::update_settings(|s| {
                s.online.enabled = on;
                s.online_note_shown = true;
            });
            crate::app::save_settings();
            if on && with_disc(|d| d.lookup != Lookup::Running && !d.ripping()).unwrap_or(false) {
                super::start_lookup(sel, false, false);
            }
        }
        Hit::Release(k) => super::select_release(k),
        Hit::Edit(f) => begin_edit(f),
        Hit::Check(i) => {
            with_disc(|d| {
                if let Some(t) = d.tracks.get_mut(i) {
                    t.selected = !t.selected;
                }
            });
        }
        Hit::CheckHtoa => {
            with_disc(|d| d.rip_htoa = !d.rip_htoa);
        }
        Hit::CheckAll => {
            with_disc(|d| {
                let all = d.tracks.iter().all(|t| t.selected);
                for t in d.tracks.iter_mut() {
                    t.selected = !all;
                }
            });
        }
        Hit::OffsetBadge => {
            let sug = with_disc(|d| lime_ops::rip::offset_suggestion(&d.results).map(|x| x.0)).flatten();
            let cfg = with(|s| s.slots.get(s.sel).and_then(|x| x.configured_offset())).flatten();
            match (cfg, sug) {
                (None, Some(o)) => super::set_offset(o),
                _ => set_drawer(true),
            }
        }
        Hit::UseOffset(o) => super::set_offset(o),
        Hit::Detect => super::detect_offset(),
        Hit::SetupDone => {
            let m = with(|s| {
                s.view.force_setup = false;
                s.slots.get(s.sel).and_then(|x| x.model.clone())
            })
            .flatten();
            if let Some(m) = m {
                super::update_rip_settings(|r| {
                    if !r.setup_done.contains(&m) {
                        r.setup_done.push(m);
                    }
                });
            }
        }
        Hit::OpenLog | Hit::OpenNfo | Hit::OpenFolder => {
            let p = with_disc(|d| {
                let f = d.rip.as_ref()?.finish.as_ref()?;
                match hit {
                    Hit::OpenLog => f.log.clone(),
                    Hit::OpenNfo => f.nfo.clone(),
                    _ => f.folder.clone(),
                }
            })
            .flatten();
            if let Some(p) = p {
                crate::dialogs::sync::open_path(&p);
            }
        }
        Hit::OpenLibrary => {
            let album = with_disc(|d| d.meta.title.clone()).unwrap_or_default();
            crate::app::set_source(crate::app::Source::Library);
            if !album.is_empty() {
                // Filter the library to the new album (via the search box).
                let t = w(&album);
                unsafe { SetWindowTextW(crate::win::ui(|u| u.search), t.as_ptr()) };
            }
        }
        Hit::Rerip => super::start_rerip(),
        Hit::CopyCrc(n) => {
            let t = with_disc(|d| d.rip.as_ref().and_then(|r| r.results.get(&(n as u8))).map(|r| r.crc_text())).flatten();
            if let Some(t) = t.filter(|t| !t.is_empty()) {
                crate::missing_view::copy_text(&t);
                crate::toast::show(&format!("Copied {t}"), "", None, false);
            }
        }
        Hit::OnInsert(a) => super::update_rip_settings(|r| r.insert = a),
        Hit::EjectDone => super::update_rip_settings(|r| r.eject_when_done = !r.eject_when_done),
        Hit::Mode(m) => super::update_rip_settings(|r| r.mode = ["secure", "burst", "paranoid"][m as usize % 3].into()),
        Hit::TestCopy => super::update_rip_settings(|r| r.test_and_copy = !r.test_and_copy),
        Hit::Alac => super::update_rip_settings(|r| r.alac = !r.alac),
        Hit::Aac => super::update_rip_settings(|r| r.aac = !r.aac),
        Hit::Rg => super::update_rip_settings(|r| r.replaygain = !r.replaygain),
        Hit::Library => super::update_rip_settings(|r| r.into_library = !r.into_library),
        Hit::Extra(k) => super::update_rip_settings(|r| {
            let f = match k {
                0 => &mut r.cue,
                1 => &mut r.log,
                2 => &mut r.nfo,
                3 => &mut r.sfv,
                4 => &mut r.md5,
                5 => &mut r.sha256,
                _ => &mut r.cover_jpg,
            };
            *f = !*f;
        }),
        Hit::Browse => {
            if let Some(p) = crate::win::pick_folder("Save ripped files to") {
                super::update_rip_settings(|r| r.folder = p);
            }
        }
        Hit::Scroll => {}
    }
    super::refresh();
}

// ---------------------------------------------------------------- debug --

const TIMER_DEBUG: usize = 4;

/// Debug / screenshots: once the disc is up, select a row (keyboard
/// focus) and open the in-place editor on a track title (`album`: on the
/// album title).
pub fn debug_edit(album: bool) {
    with(|s| s.view.debug_album = Some(album));
    let h = with(|s| s.hwnd).unwrap_or(null_mut());
    unsafe { SetTimer(h, TIMER_DEBUG, 4000, None) };
}

fn debug_edit_now() {
    let Some(album) = with(|s| s.view.debug_album.take()).flatten() else { return };
    let h = with(|s| s.hwnd).unwrap_or(null_mut());
    unsafe { SetFocus(h) };
    ensure_visible(4);
    unsafe {
        InvalidateRect(h, null(), 0);
        UpdateWindow(h);
    }
    begin_edit(if album { Field::Album } else { Field::Title(2) });
}

// ------------------------------------------------------------- keyboard --

/// Make visual row `r` the keyboard row and scroll it into view.
fn ensure_visible(r: usize) {
    with(|s| {
        s.view.focus_row = Some(r);
        reveal(s, r, 1);
        s.view.manual_scroll = true;
    });
}

/// Scroll so visual row `r` (and `after` - 1 rows below it) shows under
/// the sticky list header.
fn reveal(s: &mut St, r: usize, after: i32) {
    let rh = rh();
    let hh = header_h();
    let y = s.view.rows_off + r as i32 * rh;
    let vh = s.view.vp_h.max(rh * 2);
    if y - hh < s.view.scroll {
        s.view.scroll = (y - hh).max(0);
    } else if y + rh * after > s.view.scroll + vh {
        s.view.scroll = y + rh * after - vh;
    }
}

/// Arrow keys, Page Up / Down, Home / End, Space (tick), Enter / F2 (edit
/// the title) in the track list.
fn key(vk: u32) -> bool {
    let Some((n, htoa, ripping, cur, page)) = with(|s| {
        let d = s.slots.get(s.sel)?.disc.as_ref()?;
        let n = d.tracks.len() + (d.htoa_secs > 0) as usize;
        let page = ((s.view.list.bottom - s.view.list.top) / rh()).max(1) as usize;
        Some((n, (d.htoa_secs > 0) as usize, d.ripping(), s.view.focus_row, page))
    })
    .flatten() else {
        return false;
    };
    if n == 0 {
        return false;
    }
    let move_to = |r: usize| ensure_visible(r.min(n - 1));
    match vk {
        0x26 => move_to(cur.map_or(0, |c| c.saturating_sub(1))),
        0x28 => move_to(cur.map_or(0, |c| c + 1)),
        0x21 => move_to(cur.map_or(0, |c| c.saturating_sub(page))),
        0x22 => move_to(cur.map_or(0, |c| c + page)),
        0x24 => move_to(0),
        0x23 => move_to(n - 1),
        0x20 if !ripping => {
            if let Some(c) = cur {
                click(if c < htoa { Hit::CheckHtoa } else { Hit::Check(c - htoa) });
            }
        }
        0x0D | 0x71 if !ripping => {
            if let Some(c) = cur.filter(|c| *c >= htoa) {
                begin_edit(Field::Title(c - htoa));
            }
        }
        _ => return false,
    }
    super::refresh();
    true
}

// ------------------------------------------------------------- editing --

fn field_text(f: Field) -> Option<String> {
    if f == Field::Template {
        return Some(super::rip_settings().template);
    }
    with_disc(|d| match f {
        Field::Album => d.meta.title.clone(),
        Field::Artist => d.meta.artist.clone(),
        Field::Year => d.meta.date.as_deref().and_then(|x| x.get(..4)).unwrap_or("").to_string(),
        Field::Label => d.label.clone(),
        Field::Title(i) => d.tracks.get(i).and_then(|t| d.meta.tracks.get(&t.number)).map(|m| m.title.clone()).unwrap_or_default(),
        Field::TArtist(i) => d.tracks.get(i).and_then(|t| d.meta.tracks.get(&t.number)).and_then(|m| m.artist.clone()).unwrap_or_else(|| d.meta.artist.clone()),
        Field::Template => String::new(),
    })
}

fn edit_font(f: Field) -> HFONT {
    match f {
        Field::Album => ui::title_font(),
        Field::Artist => ui::big(14.0, false),
        _ => ui::font(Font::Normal),
    }
}

fn begin_edit(f: Field) {
    let Some(text) = field_text(f) else { return };
    // Rows scrolled out of view are brought in first.
    if let Field::Title(i) | Field::TArtist(i) = f {
        let has = with(|s| s.view.cells.iter().any(|c| c.0 == f)).unwrap_or(false);
        if !has {
            let htoa = with_disc(|d| (d.htoa_secs > 0) as usize).unwrap_or(0);
            ensure_visible(i + htoa);
            let h = with(|s| s.hwnd).unwrap_or(null_mut());
            unsafe {
                InvalidateRect(h, null(), 0);
                UpdateWindow(h);
            }
        }
    }
    let Some((e, cell)) = with(|s| {
        let r = s.view.cells.iter().find(|(c, _)| *c == f).map(|x| x.1)?;
        s.view.editing = Some(f);
        Some((s.edit, r))
    })
    .flatten() else {
        return;
    };
    let font = edit_font(f);
    unsafe {
        SendMessageW(e, WM_SETFONT, font as WPARAM, 0);
        SendMessageW(e, 0x00D3 /* EM_SETMARGINS */, 3 /* left | right */, 0);
        let t = w(&text);
        SetWindowTextW(e, t.as_ptr());
        // The field box is painted by the view; the edit sits inside it.
        let (x, y, w, h) = editor_rect(e, f, cell);
        SetWindowPos(e, HWND_TOP, x, y, w, h, SWP_SHOWWINDOW);
        SendMessageW(e, 0x00B1 /* EM_SETSEL */, 0, -1);
        SetFocus(e);
    }
    super::refresh();
}

unsafe fn font_h(e: HWND, f: HFONT) -> i32 {
    let dc = GetDC(e);
    let old = SelectObject(dc, f as HGDIOBJ);
    let mut tm: TEXTMETRICW = std::mem::zeroed();
    GetTextMetricsW(dc, &mut tm);
    SelectObject(dc, old);
    ReleaseDC(e, dc);
    tm.tmHeight
}

fn finish_edit(commit: bool) {
    let Some((e, f)) = with(|s| s.view.editing.take().map(|f| (s.edit, f))).flatten() else { return };
    let text = unsafe {
        let n = GetWindowTextLengthW(e);
        let mut b = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(e, b.as_mut_ptr(), b.len() as i32);
        String::from_utf16_lossy(&b[..got.max(0) as usize])
    };
    unsafe {
        ShowWindow(e, SW_HIDE);
        let h = GetParent(e);
        SetFocus(h);
    }
    if commit {
        let t = text.trim().to_string();
        if f == Field::Template {
            if !t.is_empty() {
                super::update_rip_settings(|r| r.template = t);
            }
        } else {
            with_disc(|d| match f {
                Field::Album if !t.is_empty() => d.meta.title = t,
                Field::Artist if !t.is_empty() => d.meta.artist = t,
                Field::Year => d.meta.date = (!t.is_empty()).then_some(t),
                Field::Label => d.label = t,
                Field::Title(i) => {
                    if let Some(n) = d.tracks.get(i).map(|x| x.number) {
                        d.meta.tracks.entry(n).or_default().title = t;
                    }
                }
                Field::TArtist(i) => {
                    if let Some(n) = d.tracks.get(i).map(|x| x.number) {
                        let album_artist = d.meta.artist.clone();
                        d.meta.tracks.entry(n).or_default().artist = (!t.is_empty() && t != album_artist).then_some(t);
                    }
                }
                _ => {}
            });
            crate::sidebar::refresh();
        }
    }
    super::refresh();
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

/// Scroll the list (k = 0) or the drawer (k = 1) to `pos`.
fn scroll_to(k: usize, pos: i32) {
    with(|s| {
        if k == 0 {
            let max = s.view.sb_have[0].map_or(0, |(_, c, p, _)| (c - p).max(0));
            s.view.scroll = pos.clamp(0, max);
            s.view.manual_scroll = true;
        } else {
            let max = s.view.sb_have[1].map_or(0, |(_, c, p, _)| (c - p).max(0));
            s.view.drawer_scroll = pos.clamp(0, max);
        }
    });
    if with(|s| s.view.editing.is_some()).unwrap_or(false) {
        finish_edit(true);
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(h);
            0
        }
        WM_SIZE => {
            relayout();
            InvalidateRect(h, null(), 0);
            0
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            InvalidateRect(h, null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let hit = hit_at(x, y);
            let row = row_at(x, y);
            let changed = with(|s| {
                let c = s.view.hover != hit || s.view.hot_row != row;
                s.view.hover = hit;
                s.view.hot_row = row;
                c
            })
            .unwrap_or(false);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if changed {
                InvalidateRect(h, null(), 0);
            }
            SetCursor(LoadCursorW(null_mut(), if matches!(hit, Some(Hit::Edit(_))) { IDC_IBEAM } else if hit.is_some() { IDC_HAND } else { IDC_ARROW }));
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                s.view.hover = None;
                s.view.hot_row = None;
            });
            InvalidateRect(h, null(), 0);
            0
        }
        WM_SETCURSOR if (lp & 0xFFFF) as u32 == HTCLIENT => 1,
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            if with(|s| s.view.editing.is_some()).unwrap_or(false) {
                finish_edit(true);
            }
            SetFocus(h);
            // A click in the list selects the row (keyboard focus).
            if let Some(r) = row_at(x, y) {
                with(|s| s.view.focus_row = Some(r));
            }
            match hit_at(x, y) {
                Some(hit) => click(hit),
                None => super::refresh(),
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            ScreenToClient(h, &mut pt);
            let step = -delta * rh() * 3 / 120;
            let in_drawer = with(|s| s.view.drawer_t > 0.0 && pt.x >= s.view.drawer_rect.left).unwrap_or(false);
            let (k, cur) = with(|s| if in_drawer { (1, s.view.drawer_scroll) } else { (0, s.view.scroll) }).unwrap_or((0, 0));
            scroll_to(k, cur + step);
            InvalidateRect(h, null(), 0);
            0
        }
        WM_VSCROLL => {
            let sb = lp as HWND;
            let Some((k, cur, page)) = with(|s| {
                let k = if sb as isize == s.view.sb[1] { 1 } else { 0 };
                (k, if k == 1 { s.view.drawer_scroll } else { s.view.scroll }, s.view.sb_have[k].map_or(1, |x| x.2))
            }) else {
                return 0;
            };
            let line = rh() * 3;
            let new = match (wp & 0xFFFF) as i32 {
                SB_LINEUP => cur - line,
                SB_LINEDOWN => cur + line,
                SB_PAGEUP => cur - page,
                SB_PAGEDOWN => cur + page,
                SB_TOP => 0,
                SB_BOTTOM => i32::MAX / 2,
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    let mut si: SCROLLINFO = std::mem::zeroed();
                    si.cbSize = size_of::<SCROLLINFO>() as u32;
                    si.fMask = SIF_TRACKPOS;
                    GetScrollInfo(sb, SB_CTL, &mut si);
                    si.nTrackPos
                }
                _ => cur,
            };
            scroll_to(k, new);
            InvalidateRect(h, null(), 0);
            0
        }
        WM_EDIT_DONE => {
            finish_edit(wp != 0);
            0
        }
        WM_CTLCOLOREDIT => {
            let sk = skin::cur();
            SetTextColor(wp as HDC, sk.field_text);
            SetBkColor(wp as HDC, sk.field_bg);
            win::brush(sk.field_bg) as LRESULT
        }
        WM_TIMER => {
            match wp {
                TIMER_ANIM => {
                    let done = with(|s| {
                        let target = if s.view.drawer { 1.0 } else { 0.0 };
                        let d = target - s.view.drawer_t;
                        s.view.drawer_t = if d.abs() < 0.02 { target } else { s.view.drawer_t + d * 0.32 };
                        s.view.drawer_t == target
                    })
                    .unwrap_or(true);
                    if done {
                        KillTimer(h, TIMER_ANIM);
                    }
                    relayout();
                    InvalidateRect(h, null(), 0);
                }
                TIMER_DEBUG => {
                    KillTimer(h, TIMER_DEBUG);
                    debug_edit_now();
                }
                TIMER_INSERT => {
                    KillTimer(h, TIMER_INSERT);
                    super::sim_insert();
                }
                t if (TIMER_EJECT..TIMER_EJECT + 32).contains(&t) => {
                    KillTimer(h, t);
                    let i = t - TIMER_EJECT;
                    let sim = with(|s| s.slots.get(i).is_some_and(|x| x.kind == Kind::Sim)).unwrap_or(false);
                    super::eject(i);
                    // Simulated batch: the next disc goes in by itself.
                    if sim && std::env::var_os("LIME_RIP_SIM_BATCH").is_some() {
                        SetTimer(h, TIMER_INSERT, 2500, None);
                    }
                }
                _ => {}
            }
            0
        }
        WM_GETDLGCODE => (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
        WM_KEYDOWN => {
            if wp == 0x1B {
                set_drawer(false);
                return 0;
            }
            if key(wp as u32) {
                return 0;
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
