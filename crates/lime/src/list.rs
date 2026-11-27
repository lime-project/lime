//! Custom virtual list control (own painting, scrolling, selection, keyboard)
//! with an optional system header. Cell content, row heights and actions come
//! from `crate::app`, so the same control serves the song list, the sidebar
//! and the column-browser panes.
//!
//! The song list supports multi-selection (Ctrl/Shift click, Shift+arrows,
//! Ctrl+A) and dragging the selection onto another window (the sidebar).

use crate::app::{self, CellStyle};
use crate::win::{self, brush, buffered_paint, px, text, ui, w};
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeList";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ListKind {
    Songs,
    Sidebar,
    /// Column browser pane 0 = genre, 1 = artist, 2 = album.
    Browser(u8),
}

struct St {
    kind: ListKind,
    header: HWND,
    right_align: Vec<bool>,
    count: usize,
    top: usize,
    /// Selected rows (multi-select lists); single-select lists keep at most one.
    sel: Vec<bool>,
    nsel: usize,
    anchor: Option<usize>,
    header_h: i32,
    focused: bool,
    hot: Option<usize>,
    tracking: bool,
    focus: Option<usize>,
    names: Vec<String>,
    sort: Option<(usize, bool)>,
    flex: Vec<(usize, f32)>,
    /// Pending plain click on an already-selected row (resolved on mouse up
    /// unless a drag starts).
    pending: Option<usize>,
    down_pt: Option<(i32, i32)>,
    dragging: bool,
    /// Drop-target highlight row (sidebar while dragging over it).
    drop_row: Option<usize>,
}

thread_local! {
    static LISTS: RefCell<HashMap<isize, St>> = RefCell::new(HashMap::new());
}

fn with<R>(h: HWND, f: impl FnOnce(&mut St) -> R) -> Option<R> {
    LISTS.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.get_mut(&(h as isize)).map(f)))
}

fn multi(kind: ListKind) -> bool {
    kind == ListKind::Songs
}

pub fn register(hinst: HINSTANCE) {
    let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(list_proc),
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

/// Create the header (if any columns are given) and columns; widths at 96 DPI.
pub fn init(hwnd: HWND, kind: ListKind, cols: &[(&str, i32, bool)]) {
    unsafe {
        let t = w("Explorer");
        SetWindowTheme(hwnd, t.as_ptr(), null());
        let mut header: HWND = null_mut();
        if !cols.is_empty() {
            let cls = w("SysHeader32");
            header = CreateWindowExW(
                0,
                cls.as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE | (HDS_HORZ | HDS_FULLDRAG | HDS_BUTTONS) as u32,
                0,
                0,
                10,
                10,
                hwnd,
                null_mut(),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()),
                null(),
            );
            SendMessageW(header, WM_SETFONT, ui(|u| u.font) as WPARAM, 1);
        }
        LISTS.with(|l| {
            l.borrow_mut().insert(
                hwnd as isize,
                St {
                    kind,
                    header,
                    right_align: Vec::new(),
                    count: 0,
                    top: 0,
                    sel: Vec::new(),
                    nsel: 0,
                    anchor: None,
                    header_h: 0,
                    focused: false,
                    hot: None,
                    tracking: false,
                    focus: None,
                    names: Vec::new(),
                    sort: None,
                    flex: Vec::new(),
                    pending: None,
                    down_pt: None,
                    dragging: false,
                    drop_row: None,
                },
            );
        });
        if !cols.is_empty() {
            set_columns(hwnd, cols);
        }
        relayout(hwnd);
    }
}

/// Replace all header columns: (title, width @96 dpi, right-aligned).
pub fn set_columns(hwnd: HWND, cols: &[(&str, i32, bool)]) {
    let Some(header) = with(hwnd, |s| {
        s.right_align = cols.iter().map(|c| c.2).collect();
        s.names = cols.iter().map(|c| c.0.to_string()).collect();
        s.sort = None;
        s.header
    }) else {
        return;
    };
    if header.is_null() {
        return;
    }
    let scale = ui(|u| u.scale);
    unsafe {
        while SendMessageW(header, HDM_GETITEMCOUNT, 0, 0) > 0 {
            SendMessageW(header, HDM_DELETEITEM, 0, 0);
        }
        for (i, (name, width, right)) in cols.iter().enumerate() {
            let mut t = w(name);
            let mut it: HDITEMW = zeroed();
            it.mask = HDI_TEXT | HDI_WIDTH | HDI_FORMAT;
            it.cxy = (*width as f32 * scale) as i32;
            it.pszText = t.as_mut_ptr();
            it.fmt = (if *right { HDF_RIGHT } else { HDF_LEFT }) | HDF_STRING;
            SendMessageW(header, HDM_INSERTITEMW, i, &it as *const _ as LPARAM);
        }
    }
    apply_flex(hwnd);
    refresh(hwnd);
}

/// Current column widths at 96 dpi.
pub fn column_widths(hwnd: HWND) -> Vec<i32> {
    let Some(header) = with(hwnd, |s| s.header) else { return Vec::new() };
    let scale = ui(|u| u.scale);
    let mut out = Vec::new();
    unsafe {
        let n = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0) as usize;
        for i in 0..n {
            let mut r: RECT = zeroed();
            SendMessageW(header, HDM_GETITEMRECT, i, &mut r as *mut RECT as LPARAM);
            out.push(((r.right - r.left) as f32 / scale).round() as i32);
        }
    }
    out
}

fn row_h() -> i32 {
    px(19.0)
}

unsafe fn relayout(hwnd: HWND) {
    let Some(header) = with(hwnd, |s| s.header) else { return };
    if !header.is_null() {
        let mut cr: RECT = zeroed();
        GetClientRect(hwnd, &mut cr);
        let mut wp: WINDOWPOS = zeroed();
        let mut hl = HDLAYOUT { prc: &mut cr, pwpos: &mut wp };
        SendMessageW(header, HDM_LAYOUT, 0, &mut hl as *mut _ as LPARAM);
        SetWindowPos(header, wp.hwndInsertAfter, wp.x, wp.y, wp.cx, wp.cy, wp.flags | SWP_SHOWWINDOW);
        with(hwnd, |s| s.header_h = wp.cy);
        apply_flex(hwnd);
    }
    update_scroll(hwnd);
}

fn visible_rows(hwnd: HWND) -> usize {
    let mut cr: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut cr) };
    let hh = with(hwnd, |s| s.header_h).unwrap_or(0);
    (((cr.bottom - hh).max(0)) / row_h()).max(1) as usize
}

fn update_scroll(hwnd: HWND) {
    let vis = visible_rows(hwnd);
    let Some((count, top)) = with(hwnd, |s| {
        let max_top = s.count.saturating_sub(vis);
        s.top = s.top.min(max_top);
        (s.count, s.top)
    }) else {
        return;
    };
    let si = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: count.saturating_sub(1) as i32,
        nPage: vis as u32,
        nPos: top as i32,
        nTrackPos: 0,
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, 1);
        InvalidateRect(hwnd, null(), 0);
    }
}

impl St {
    fn clear_sel(&mut self) {
        if self.nsel > 0 {
            self.sel.iter_mut().for_each(|b| *b = false);
        }
        self.nsel = 0;
    }
    fn set(&mut self, r: usize, on: bool) {
        if let Some(b) = self.sel.get_mut(r) {
            if *b != on {
                *b = on;
                if on {
                    self.nsel += 1
                } else {
                    self.nsel -= 1
                }
            }
        }
    }
    fn first_sel(&self) -> Option<usize> {
        if self.nsel == 0 {
            return None;
        }
        self.sel.iter().position(|b| *b)
    }
}

/// Replace the row count. `keep_position` preserves scroll/selection (e.g.
/// a rescan refresh) instead of jumping to the top.
pub fn set_count(hwnd: HWND, n: usize, keep_position: bool) {
    with(hwnd, |s| {
        s.count = n;
        if !keep_position {
            s.top = 0;
            s.clear_sel();
            s.focus = None;
            s.anchor = None;
        }
        s.sel.resize(n, false);
        s.nsel = s.sel.iter().filter(|b| **b).count();
        if s.focus.is_some_and(|x| x >= n) {
            s.focus = None;
        }
        if s.anchor.is_some_and(|x| x >= n) {
            s.anchor = None;
        }
    });
    update_scroll(hwnd);
    crate::albumflow::list_changed(hwnd); // albumflow: view reloaded
}

/// The focused row if selected, else the first selected row.
pub fn selected(hwnd: HWND) -> Option<usize> {
    with(hwnd, |s| match s.focus {
        Some(f) if s.sel.get(f).copied().unwrap_or(false) => Some(f),
        _ => s.first_sel(),
    })
    .flatten()
}

/// All selected rows, ascending.
pub fn selection(hwnd: HWND) -> Vec<usize> {
    with(hwnd, |s| s.sel.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i).collect()).unwrap_or_default()
}

pub fn refresh(hwnd: HWND) {
    unsafe { InvalidateRect(hwnd, null(), 0) };
    crate::albumflow::list_changed(hwnd); // albumflow: selection/view changes
}

/// Select exactly one row (None clears) and notify the app.
pub fn select(hwnd: HWND, row: Option<usize>) {
    let Some(kind) = with(hwnd, |s| s.kind) else { return };
    let row = row.filter(|r| app::selectable(kind, *r));
    let changed = with(hwnd, |s| {
        let row = row.filter(|r| *r < s.count);
        let was = s.nsel == 1 && row.is_some_and(|r| s.sel[r]);
        let changed = !was || s.focus != row;
        s.clear_sel();
        if let Some(r) = row {
            s.set(r, true);
        }
        s.focus = row;
        s.anchor = row;
        changed.then_some(row).flatten()
    })
    .flatten();
    if let Some(r) = changed {
        ensure_visible(hwnd, r);
        app::on_select(kind, r);
    }
    refresh(hwnd);
}

/// Select rows `rows` (multi-select lists), focusing the first.
pub fn select_rows(hwnd: HWND, rows: &[usize]) {
    with(hwnd, |s| {
        s.clear_sel();
        for &r in rows {
            s.set(r, true);
        }
        s.focus = rows.first().copied();
        s.anchor = s.focus;
    });
    if let Some(&r) = rows.first() {
        ensure_visible(hwnd, r);
    }
    refresh(hwnd);
}

pub fn select_all(hwnd: HWND) {
    with(hwnd, |s| {
        if multi(s.kind) {
            s.sel.iter_mut().for_each(|b| *b = true);
            s.nsel = s.count;
        }
    });
    refresh(hwnd);
}

pub fn ensure_visible(hwnd: HWND, row: usize) {
    let vis = visible_rows(hwnd);
    with(hwnd, |s| {
        if row < s.top {
            s.top = row;
        } else if row >= s.top + vis {
            s.top = row + 1 - vis;
        }
    });
    update_scroll(hwnd);
}

/// Show the sort arrow on one header column (None clears).
pub fn set_sort_arrow(hwnd: HWND, col: Option<usize>, desc: bool) {
    let Some(header) = with(hwnd, |s| {
        s.sort = col.map(|c| (c, desc));
        s.header
    }) else {
        return;
    };
    unsafe { InvalidateRect(header, null(), 0) };
}

/// Distribute spare width among `flex` columns by `weights`; remembered and
/// re-applied whenever the list is resized (incl. scrollbar show/hide).
pub fn fit_columns(hwnd: HWND, flex: &[usize], weights: &[f32]) {
    with(hwnd, |s| s.flex = flex.iter().copied().zip(weights.iter().copied()).collect());
    apply_flex(hwnd);
}

fn apply_flex(hwnd: HWND) {
    let Some((header, flex)) = with(hwnd, |s| (s.header, s.flex.clone())) else { return };
    if header.is_null() || flex.is_empty() {
        return;
    }
    unsafe {
        let mut cr: RECT = zeroed();
        GetClientRect(hwnd, &mut cr);
        let n = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0) as usize;
        let flex: Vec<_> = flex.into_iter().filter(|f| f.0 < n).collect();
        if flex.is_empty() {
            return;
        }
        let mut fixed = 0;
        for i in (0..n).filter(|i| !flex.iter().any(|f| f.0 == *i)) {
            let mut r: RECT = zeroed();
            SendMessageW(header, HDM_GETITEMRECT, i, &mut r as *mut RECT as LPARAM);
            fixed += r.right - r.left;
        }
        let total_w: f32 = flex.iter().map(|f| f.1).sum::<f32>().max(0.001);
        let spare = (cr.right - fixed).max(px(150.0));
        let mut used = 0;
        for (k, (c, wgt)) in flex.iter().enumerate() {
            let mut it: HDITEMW = zeroed();
            it.mask = HDI_WIDTH;
            // Last flex column takes the rounding remainder.
            it.cxy = if k + 1 == flex.len() { spare - used } else { (spare as f32 * wgt / total_w) as i32 };
            used += it.cxy;
            SendMessageW(header, HDM_SETITEMW, *c, &it as *const _ as LPARAM);
        }
        refresh(hwnd);
    }
}

/// Era-style header: light gradient, tinted sorted column, own arrow.
unsafe fn header_custom_draw(list: HWND, cd: &NMCUSTOMDRAW) -> LRESULT {
    let sk = crate::skin::cur();
    match cd.dwDrawStage {
        CDDS_PREPAINT => (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
        CDDS_ITEMPREPAINT => {
            let i = cd.dwItemSpec;
            let Some((name, sort, right)) = with(list, |s| (s.names.get(i).cloned().unwrap_or_default(), s.sort, s.right_align.get(i).copied().unwrap_or(false))) else {
                return CDRF_DODEFAULT as LRESULT;
            };
            let r = cd.rc;
            let sorted = sort.map(|s| s.0) == Some(i);
            let pressed = cd.uItemState & CDIS_SELECTED != 0;
            sk.header_item(cd.hdc, &r, sorted, pressed);
            let pad = px(6.0);
            let arrow_w = if sorted { px(12.0) } else { 0 };
            let mut tr = RECT { left: r.left + pad, top: r.top, right: r.right - pad - arrow_w, bottom: r.bottom - 1 };
            let align = if right { DT_RIGHT } else { DT_LEFT };
            let font = ui(|u| u.font);
            text(cd.hdc, &name, &mut tr, sk.header_text, font, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            if let Some((_, desc)) = sort.filter(|_| sorted) {
                let g = crate::gfx::G::new(cd.hdc);
                let cx = (r.right - pad - px(4.0)) as f32;
                let cy = ((r.top + r.bottom) / 2) as f32;
                let k = px(1.0) as f32;
                let c = sk.header_arrow;
                if desc {
                    g.poly(&[(cx - 4.0 * k, cy - 2.0 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx, cy + 2.5 * k)], c);
                } else {
                    g.poly(&[(cx - 4.0 * k, cy + 2.0 * k), (cx + 4.0 * k, cy + 2.0 * k), (cx, cy - 2.5 * k)], c);
                }
            }
            CDRF_SKIPDEFAULT as LRESULT
        }
        CDDS_POSTPAINT => {
            // Blank area right of the last column.
            let h = cd.hdr.hwndFrom;
            let n = SendMessageW(h, HDM_GETITEMCOUNT, 0, 0) as usize;
            let mut last: RECT = zeroed();
            if n > 0 {
                SendMessageW(h, HDM_GETITEMRECT, n - 1, &mut last as *mut RECT as LPARAM);
            }
            let mut cr: RECT = zeroed();
            GetClientRect(h, &mut cr);
            if last.right < cr.right {
                let r = RECT { left: last.right, ..cr };
                sk.header_blank(cd.hdc, &r);
            }
            CDRF_DODEFAULT as LRESULT
        }
        _ => CDRF_DODEFAULT as LRESULT,
    }
}

fn columns(hwnd: HWND, header: HWND) -> Vec<(i32, i32)> {
    let mut cols = Vec::new();
    unsafe {
        if header.is_null() {
            let mut cr: RECT = zeroed();
            GetClientRect(hwnd, &mut cr);
            cols.push((0, cr.right.max(1)));
        } else {
            let ncols = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0) as usize;
            for i in 0..ncols {
                let mut r: RECT = zeroed();
                SendMessageW(header, HDM_GETITEMRECT, i, &mut r as *mut RECT as LPARAM);
                cols.push((r.left, r.right));
            }
        }
    }
    cols
}

/// Width of one rating star slot.
pub fn star_w() -> i32 {
    px(12.0)
}

unsafe fn paint(hwnd: HWND) {
    let sk = crate::skin::cur();
    let (font, bold, small_caps) = ui(|u| (u.font, u.font_bold, u.font_small));
    let Some((kind, header, right, count, top, sel, hh, focused, focus, drop_row, hot)) =
        with(hwnd, |s| (s.kind, s.header, s.right_align.clone(), s.count, s.top, s.sel.clone(), s.header_h, s.focused, s.focus, s.drop_row, s.hot))
    else {
        return;
    };
    let cols = columns(hwnd, header);
    let pad = px(6.0);
    let bg = app::list_bg(kind);
    let songs = kind != ListKind::Sidebar;
    buffered_paint(hwnd, |dc, cr| {
        win::fill(dc, &cr, bg);
        let mut y = hh;
        let mut row = top;
        // Rows, then (songs) stripes continued to the bottom like the era lists.
        while y < cr.bottom {
            let real = row < count;
            let rh = if real { app::row_height(kind, row) } else { app::row_height(kind, usize::MAX) };
            let rr = RECT { left: 0, top: y, right: cr.right, bottom: y + rh };
            let is_sel = real && sel.get(row).copied().unwrap_or(false);
            if songs {
                sk.row_bg(dc, &rr, row % 2 == 1, is_sel, focused, real && hot == Some(row));
            } else if is_sel {
                sk.side_sel(dc, &rr, focused);
            }
            if real && drop_row == Some(row) {
                let g = crate::gfx::G::new(dc);
                g.rrect(rr.left as f32 + 2.0, rr.top as f32 + 1.0, (rr.right - rr.left) as f32 - 4.0, rh as f32 - 2.0, 4.0, crate::gfx::Fill::Solid(sk.drop_fill), Some(sk.drop_edge));
            }
            if !real {
                if !songs {
                    break;
                }
                y += rh;
                row += 1;
                continue;
            }
            let ink = if is_sel && (focused || !songs) {
                sk.sel_text
            } else if is_sel {
                sk.sel_dim_text
            } else {
                sk.row_text
            };
            for (c, &(l, r)) in cols.iter().enumerate() {
                let r = r.min(cr.right);
                if r <= l {
                    continue;
                }
                let cell = app::cell(kind, row, c);
                let indent = cell.indent as i32 * px(14.0);
                let mut tr = RECT { left: l + pad + indent, top: y, right: r - pad, bottom: y + rh };
                let align = if right.get(c).copied().unwrap_or(false) { DT_RIGHT } else { DT_LEFT };
                let flags = align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
                match cell.style {
                    CellStyle::Normal => text(dc, &cell.text, &mut tr, ink, font, flags),
                    CellStyle::Dim => text(dc, &cell.text, &mut tr, if is_sel && focused { ink } else { sk.dim }, font, flags),
                    CellStyle::Strong => text(dc, &cell.text, &mut tr, ink, bold, flags),
                    CellStyle::Section => {
                        let mut sr = RECT { left: l + px(10.0), top: y + rh / 3, ..tr };
                        if let Some(sh) = sk.section_shadow {
                            let mut shadow = RECT { top: sr.top + 1, bottom: sr.bottom + 1, ..sr };
                            text(dc, &cell.text, &mut shadow, sh, small_caps, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                        }
                        text(dc, &cell.text, &mut sr, sk.section_text, small_caps, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    }
                    CellStyle::Icon(icon) => {
                        let g = crate::gfx::G::new(dc);
                        let icon_c = if is_sel { sk.sel_text } else { sk.side_icon };
                        let x0 = l + indent;
                        if let Some(open) = cell.disclosure {
                            let (cx, cy, k) = ((x0 + px(9.0)) as f32, (y + rh / 2) as f32, px(1.0) as f32);
                            if open {
                                g.poly(&[(cx - 3.5 * k, cy - 2.0 * k), (cx + 3.5 * k, cy - 2.0 * k), (cx, cy + 2.5 * k)], icon_c);
                            } else {
                                g.poly(&[(cx - 2.0 * k, cy - 3.5 * k), (cx - 2.0 * k, cy + 3.5 * k), (cx + 2.5 * k, cy)], icon_c);
                            }
                        }
                        draw_side_icon(&g, icon, (x0 + px(24.0)) as f32, (y + rh / 2) as f32, icon_c);
                        // status: dot on the icon, badge / spinner / note at the right.
                        let ind = if kind == ListKind::Sidebar { crate::status::row(row) } else { None };
                        if let Some(ind) = &ind {
                            crate::status::paint_dot(&g, ind, (x0 + px(24.0)) as f32, (y + rh / 2) as f32);
                        }
                        drop(g);
                        let mut ir = RECT { left: x0 + px(36.0), ..tr };
                        let mut ink = ink;
                        if let Some(ind) = &ind {
                            ir.right = crate::status::paint_right(dc, ind, tr.right, y, rh, is_sel).max(ir.left);
                            if ind.dim && !is_sel {
                                ink = sk.dim;
                            }
                        }
                        text(dc, &cell.text, &mut ir, ink, if is_sel { bold } else { font }, flags);
                    }
                    CellStyle::Playing | CellStyle::Paused => {
                        let c = if is_sel && focused { sk.sel_text } else { sk.playing };
                        draw_playing_glyph(dc, l, r, y, rh, cell.style == CellStyle::Paused, c);
                    }
                    CellStyle::Stars(n) => {
                        // Stars for the rating; dots for empty slots on the selected row.
                        let sw = star_w();
                        for k in 0..5 {
                            let mut sr = RECT { left: l + pad + k * sw, top: y, right: l + pad + (k + 1) * sw, bottom: y + rh };
                            if sr.right > r {
                                break;
                            }
                            if (k as u8) < n {
                                text(dc, "\u{2605}", &mut sr, ink, font, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                            } else if is_sel {
                                text(dc, "\u{00B7}", &mut sr, ink, font, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                            }
                        }
                    }
                }
            }
            if songs && focused && focus == Some(row) && !is_sel {
                FrameRect(dc, &rr, brush(sk.focus_frame));
            }
            y += rh;
            row += 1;
        }
    });
}

/// Small source-list icons: note (library), cog (smart playlist), lines
/// (playlist), folder, queue, magnifier (temporary list).
unsafe fn draw_side_icon(g: &crate::gfx::G, icon: u8, cx: f32, cy: f32, c: COLORREF) {
    let k = px(1.0) as f32;
    let solid = crate::gfx::Fill::Solid(c);
    match icon {
        0 => {
            g.ellipse(cx - 6.0 * k, cy + 1.0 * k, 6.0 * k, 4.8 * k, solid, None);
            g.rrect(cx - 1.4 * k, cy - 7.0 * k, 1.6 * k, 10.5 * k, 0.3, solid, None);
            g.poly(&[(cx - 0.2 * k, cy - 7.0 * k), (cx + 4.6 * k, cy - 4.2 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx - 0.2 * k, cy - 4.4 * k)], c);
        }
        1 => {
            // Cog: eight teeth around a ring.
            for t in 0..8 {
                let a = t as f32 * std::f32::consts::PI / 4.0;
                let (s_, c_) = a.sin_cos();
                let (x, y) = (cx + c_ * 5.0 * k, cy + s_ * 5.0 * k);
                g.ellipse(x - 1.6 * k, y - 1.6 * k, 3.2 * k, 3.2 * k, solid, None);
            }
            g.ring(cx - 3.6 * k, cy - 3.6 * k, 7.2 * k, 7.2 * k, 2.4 * k, c);
        }
        2 | 4 => {
            // Lines (playlist); queue adds a small play triangle.
            for i in 0..3 {
                let y = cy - 4.5 * k + i as f32 * 4.0 * k;
                g.rrect(cx - 6.0 * k, y, 12.0 * k, 2.0 * k, 0.5, solid, None);
            }
            if icon == 4 {
                g.poly(&[(cx + 2.0 * k, cy + 2.0 * k), (cx + 2.0 * k, cy + 8.0 * k), (cx + 7.0 * k, cy + 5.0 * k)], c);
            }
        }
        3 => {
            g.rrect(cx - 7.0 * k, cy - 5.0 * k, 6.0 * k, 3.0 * k, 1.0, solid, None);
            g.rrect(cx - 7.0 * k, cy - 3.5 * k, 14.0 * k, 9.5 * k, 1.5, solid, None);
        }
        7 | 8 => crate::slsk::draw_side_icon(g, icon, cx, cy, c), // slsk: network (8 = locked)
        10 | 11 => crate::ripview::draw_side_icon(g, icon, cx, cy, c), // ripview: drive (11 = ripping)
        9 => {
            // Recent: a clock face with two hands.
            g.ring(cx - 6.0 * k, cy - 6.0 * k, 12.0 * k, 12.0 * k, 1.8 * k, c);
            g.line(cx, cy, cx, cy - 3.8 * k, 1.6 * k, c);
            g.line(cx, cy, cx + 3.0 * k, cy + 1.2 * k, 1.6 * k, c);
        }
        6 => {
            // Missing tracks: a tracklist with a hollow (absent) middle row.
            g.rrect(cx - 6.0 * k, cy - 4.5 * k, 12.0 * k, 2.0 * k, 0.5, solid, None);
            g.rrect_line(cx - 6.0 * k, cy - 1.5 * k, 12.0 * k, 3.0 * k, 0.8 * k, crate::gfx::argb(c), 1.0 * k);
            g.rrect(cx - 6.0 * k, cy + 3.5 * k, 12.0 * k, 2.0 * k, 0.5, solid, None);
        }
        _ => {
            g.ring(cx - 5.0 * k, cy - 5.0 * k, 7.5 * k, 7.5 * k, 1.8 * k, c);
            g.line(cx + 1.5 * k, cy + 1.5 * k, cx + 5.5 * k, cy + 5.5 * k, 2.2 * k, c);
        }
    }
}

fn scroll_to(hwnd: HWND, top: isize) {
    let vis = visible_rows(hwnd);
    with(hwnd, |s| {
        let max_top = s.count.saturating_sub(vis) as isize;
        s.top = top.clamp(0, max_top.max(0)) as usize;
    });
    update_scroll(hwnd);
}

fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

/// Column index and x offset within it.
fn col_at(hwnd: HWND, x: i32) -> Option<(usize, i32)> {
    let header = with(hwnd, |s| s.header)?;
    columns(hwnd, header).iter().position(|&(l, r)| x >= l && x < r).map(|i| (i, x - columns(hwnd, header)[i].0))
}

/// Where the mouse went down in a multi-select list.
fn click_multi(hwnd: HWND, r: usize, ctrl: bool, shift: bool) {
    with(hwnd, |s| {
        if shift {
            let a = s.anchor.unwrap_or(r);
            if !ctrl {
                s.clear_sel();
            }
            for i in a.min(r)..=a.max(r) {
                s.set(i, true);
            }
            s.focus = Some(r);
        } else if ctrl {
            let on = !s.sel.get(r).copied().unwrap_or(false);
            s.set(r, on);
            s.focus = Some(r);
            s.anchor = Some(r);
        } else if s.sel.get(r).copied().unwrap_or(false) && s.nsel > 1 {
            // Might be the start of a drag of the whole selection.
            s.pending = Some(r);
            s.focus = Some(r);
        } else {
            s.clear_sel();
            s.set(r, true);
            s.focus = Some(r);
            s.anchor = Some(r);
        }
    });
    refresh(hwnd);
}

/// Keyboard move in a multi-select list (shift extends from the anchor).
fn move_multi(hwnd: HWND, target: usize, shift: bool) {
    with(hwnd, |s| {
        if shift {
            let a = s.anchor.unwrap_or(target);
            s.clear_sel();
            for i in a.min(target)..=a.max(target) {
                s.set(i, true);
            }
        } else {
            s.clear_sel();
            s.set(target, true);
            s.anchor = Some(target);
        }
        s.focus = Some(target);
    });
    ensure_visible(hwnd, target);
    refresh(hwnd);
}

/// Row under a screen point in a list window (for drop targets).
pub fn row_at_screen(hwnd: HWND, x: i32, y: i32) -> Option<usize> {
    let mut pt = POINT { x, y };
    unsafe { ScreenToClient(hwnd, &mut pt) };
    let mut cr: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut cr) };
    if pt.x < 0 || pt.x >= cr.right {
        return None;
    }
    row_at(hwnd, pt.y)
}

pub fn set_drop_row(hwnd: HWND, row: Option<usize>) {
    if with(hwnd, |s| std::mem::replace(&mut s.drop_row, row) != row) == Some(true) {
        refresh(hwnd);
    }
}

unsafe extern "system" fn list_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !win::ui_ready() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_SIZE => {
            relayout(hwnd);
            0
        }
        WM_NOTIFY => {
            let h = &*(lp as *const NMHDR);
            let Some((header, kind)) = with(hwnd, |s| (s.header, s.kind)) else { return 0 };
            if h.hwndFrom == header {
                match h.code {
                    NM_CUSTOMDRAW => {
                        return header_custom_draw(hwnd, &*(lp as *const NMCUSTOMDRAW));
                    }
                    HDN_ITEMCLICKW => {
                        let nm = &*(lp as *const NMHEADERW);
                        app::on_sort(kind, nm.iItem as usize);
                    }
                    NM_RCLICK => {
                        app::on_header_context(kind);
                        return 1;
                    }
                    HDN_ENDTRACKW => {
                        app::on_columns_resized(kind);
                    }
                    _ => {}
                }
                refresh(hwnd);
            }
            0
        }
        WM_VSCROLL => {
            let top = with(hwnd, |s| s.top).unwrap_or(0) as isize;
            let vis = visible_rows(hwnd) as isize;
            let new = match (wp & 0xFFFF) as i32 {
                SB_LINEUP => top - 1,
                SB_LINEDOWN => top + 1,
                SB_PAGEUP => top - vis,
                SB_PAGEDOWN => top + vis,
                SB_TOP => 0,
                SB_BOTTOM => isize::MAX / 2,
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    let mut si: SCROLLINFO = zeroed();
                    si.cbSize = size_of::<SCROLLINFO>() as u32;
                    si.fMask = SIF_TRACKPOS;
                    GetScrollInfo(hwnd, SB_VERT, &mut si);
                    si.nTrackPos as isize
                }
                _ => top,
            };
            scroll_to(hwnd, new);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as isize;
            let top = with(hwnd, |s| s.top).unwrap_or(0) as isize;
            scroll_to(hwnd, top - delta / 120 * 3);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            SetFocus(hwnd);
            let (x, y) = xy(lp);
            let kind = with(hwnd, |s| s.kind).unwrap_or(ListKind::Songs);
            let Some(r) = row_at(hwnd, y) else {
                if msg == WM_LBUTTONDOWN && multi(kind) {
                    with(hwnd, |s| s.clear_sel());
                    refresh(hwnd);
                }
                return 0;
            };
            let (ctrl, shift) = (key_down(VK_CONTROL), key_down(VK_SHIFT));
            if multi(kind) {
                if msg == WM_RBUTTONDOWN {
                    if !with(hwnd, |s| s.sel.get(r).copied().unwrap_or(false)).unwrap_or(false) {
                        click_multi(hwnd, r, false, false);
                    }
                    return 0;
                }
                if msg == WM_LBUTTONDOWN {
                    click_multi(hwnd, r, ctrl, shift);
                    if !ctrl && !shift {
                        if let Some((c, cx)) = col_at(hwnd, x) {
                            if app::on_click(kind, r, c, cx) {
                                return 0;
                            }
                        }
                        with(hwnd, |s| s.down_pt = Some((x, y)));
                        SetCapture(hwnd);
                    }
                }
            } else {
                if msg == WM_LBUTTONDOWN {
                    if let Some((c, cx)) = col_at(hwnd, x) {
                        if app::on_click(kind, r, c, cx) {
                            return 0;
                        }
                    }
                }
                select(hwnd, Some(r));
            }
            if msg == WM_LBUTTONDBLCLK && app::selectable(kind, r) {
                app::on_activate(kind, r);
            }
            0
        }
        WM_LBUTTONUP => {
            let (dragging, pending) = with(hwnd, |s| {
                s.down_pt = None;
                (std::mem::replace(&mut s.dragging, false), s.pending.take())
            })
            .unwrap_or((false, None));
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            if dragging {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                app::on_drag_end(hwnd, pt.x, pt.y, true);
            } else if let Some(r) = pending {
                with(hwnd, |s| {
                    s.clear_sel();
                    s.set(r, true);
                    s.anchor = Some(r);
                });
                refresh(hwnd);
            }
            0
        }
        WM_CAPTURECHANGED => {
            if with(hwnd, |s| {
                s.down_pt = None;
                std::mem::replace(&mut s.dragging, false)
            }) == Some(true)
            {
                app::on_drag_end(hwnd, 0, 0, false);
            }
            0
        }
        WM_CONTEXTMENU => {
            let kind = with(hwnd, |s| s.kind).unwrap_or(ListKind::Songs);
            let (mut x, mut y) = xy(lp);
            if x == -1 && y == -1 {
                let mut pt = POINT { x: px(40.0), y: px(40.0) };
                ClientToScreen(hwnd, &mut pt);
                x = pt.x;
                y = pt.y;
            }
            app::on_context(kind, x, y);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            // Drag start (multi-select lists, button held, moved a few px).
            let start_drag = with(hwnd, |s| match s.down_pt {
                Some((dx, dy)) if !s.dragging && wp & 1 != 0 && ((x - dx).abs() > 5 || (y - dy).abs() > 5) && s.nsel > 0 => {
                    s.dragging = true;
                    s.pending = None;
                    true
                }
                _ => false,
            })
            .unwrap_or(false);
            if start_drag || with(hwnd, |s| s.dragging) == Some(true) {
                let mut pt = POINT { x, y };
                ClientToScreen(hwnd, &mut pt);
                app::on_drag_move(hwnd, pt.x, pt.y);
                return 0;
            }
            let row = row_at(hwnd, y);
            let (changed, start_tracking) = with(hwnd, |s| {
                let changed = s.hot != row;
                s.hot = row;
                let start = !s.tracking;
                s.tracking = true;
                (changed, start)
            })
            .unwrap_or((false, false));
            if start_tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            if changed {
                refresh(hwnd);
                if with(hwnd, |s| s.kind) == Some(ListKind::Sidebar) {
                    crate::status::hover(hwnd, row); // status: row tooltip
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            with(hwnd, |s| {
                s.hot = None;
                s.tracking = false;
            });
            if with(hwnd, |s| s.kind) == Some(ListKind::Sidebar) {
                crate::status::hover(hwnd, None); // status:
            }
            refresh(hwnd);
            0
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            with(hwnd, |s| s.focused = msg == WM_SETFOCUS);
            refresh(hwnd);
            0
        }
        WM_GETDLGCODE => (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
        WM_KEYDOWN => {
            let vis = visible_rows(hwnd);
            let Some((focus, count, kind)) = with(hwnd, |s| (s.focus.or(s.first_sel()), s.count, s.kind)) else { return 0 };
            let vk = wp as u16;
            if vk == VK_SPACE {
                app::play_pause();
                return 0;
            }
            let (ctrl, shift) = (key_down(VK_CONTROL), key_down(VK_SHIFT));
            if ctrl && vk == b'A' as u16 && multi(kind) {
                select_all(hwnd);
                return 0;
            }
            if app::on_key(kind, vk, ctrl, shift) {
                return 0;
            }
            if count == 0 {
                return 0;
            }
            let cur = focus.unwrap_or(0);
            let step = |from: usize, down: bool| {
                // Skip unselectable rows (sidebar sections).
                let mut r = from;
                loop {
                    let next = if down { r + 1 } else { r.checked_sub(1)? };
                    if next >= count {
                        return None;
                    }
                    r = next;
                    if app::selectable(kind, r) {
                        return Some(r);
                    }
                }
            };
            let target = match vk {
                VK_UP if focus.is_none() => Some(0),
                VK_UP => step(cur, false),
                VK_DOWN if focus.is_none() => Some(0),
                VK_DOWN => step(cur, true),
                VK_PRIOR => Some(cur.saturating_sub(vis)),
                VK_NEXT => Some((cur + vis).min(count - 1)),
                VK_HOME => Some(0),
                VK_END => Some(count - 1),
                VK_RETURN => {
                    if let Some(s) = focus {
                        app::on_activate(kind, s);
                    }
                    None
                }
                _ => None,
            };
            if let Some(t) = target {
                if multi(kind) {
                    move_multi(hwnd, t, shift);
                } else {
                    select(hwnd, Some(t));
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// status: client rectangle of a visible row (None when scrolled away).
pub fn row_rect(hwnd: HWND, row: usize) -> Option<RECT> {
    let (hh, top, count, kind) = with(hwnd, |s| (s.header_h, s.top, s.count, s.kind))?;
    if row < top || row >= count {
        return None;
    }
    let mut cr: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut cr) };
    let mut y = hh;
    for r in top..row {
        y += app::row_height(kind, r);
        if y >= cr.bottom {
            return None;
        }
    }
    Some(RECT { left: 0, top: y, right: cr.right, bottom: y + app::row_height(kind, row) })
}

/// Row under client y (variable row heights aware).
fn row_at(hwnd: HWND, y: i32) -> Option<usize> {
    let (hh, top, count, kind) = with(hwnd, |s| (s.header_h, s.top, s.count, s.kind))?;
    if y < hh {
        return None;
    }
    let (mut yy, mut r) = (hh, top);
    while r < count {
        let h = app::row_height(kind, r);
        if y < yy + h {
            return Some(r);
        }
        yy += h;
        r += 1;
    }
    None
}

/// Solid triangle (playing) or two bars (paused), centred in the column.
unsafe fn draw_playing_glyph(dc: HDC, l: i32, r: i32, y: i32, rh: i32, paused: bool, color: COLORREF) {
    let cx = (l + r) / 2;
    let cy = y + rh / 2;
    let h = px(4.5);
    if paused {
        let b1 = RECT { left: cx - h, top: cy - h, right: cx - h + px(3.0), bottom: cy + h + 1 };
        let b2 = RECT { left: cx + px(1.0), top: cy - h, right: cx + px(4.0), bottom: cy + h + 1 };
        win::fill(dc, &b1, color);
        win::fill(dc, &b2, color);
        return;
    }
    let old_b = SelectObject(dc, brush(color) as HGDIOBJ);
    let old_p = SelectObject(dc, GetStockObject(NULL_PEN));
    let pts = [POINT { x: cx - h, y: cy - h }, POINT { x: cx - h, y: cy + h + 1 }, POINT { x: cx + h + 1, y: cy }];
    Polygon(dc, pts.as_ptr(), 3);
    SelectObject(dc, old_b);
    SelectObject(dc, old_p);
}
