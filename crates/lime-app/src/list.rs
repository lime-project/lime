//! The custom list used for the song list (with a column header) and the
//! sidebar: virtual rows, selection (click, Cmd/Ctrl-click, Shift-click,
//! keyboard), smooth scrolling (wheel and trackpad), an overlay scroll bar,
//! hover, the sort arrow and rating stars. Painted with the skin's
//! painters, as the Win32 build's list.
//!
//! State lives in a [`ListState`] behind its own `Rc<RefCell>` so the app
//! can update a list (new row count, selection) while that list is handling
//! an event: handlers decide under a short borrow and act after it ends.

use crate::app::{self, CellStyle};
use crate::sidebar;
use crate::skin::{self, Font};
use lime_ui::{dt, px, vk, Button, Canvas, Event, Fill, Mods, Panel, PanelId, Rect, Wheel};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Songs,
    Sidebar,
}

/// A column of the song list.
#[derive(Clone, Debug)]
pub struct ColumnSpec {
    pub title: String,
    /// Width in 96-dpi units.
    pub width: i32,
    pub right: bool,
    /// Share of the free width (0 = fixed).
    pub flex: f32,
}

pub struct ListState {
    pub kind: Kind,
    pub id: Option<PanelId>,
    pub count: usize,
    /// Scroll offset in pixels.
    pub scroll: i32,
    pub sel: Vec<bool>,
    pub anchor: Option<usize>,
    pub focus: Option<usize>,
    pub focused: bool,
    pub hot: Option<usize>,
    pub cols: Vec<ColumnSpec>,
    pub sort: Option<(usize, bool)>,
    pub header_down: Option<usize>,
    /// Scroll bar drag: (pointer y at start, scroll at start).
    pub thumb_drag: Option<(i32, i32)>,
    pub size: (i32, i32),
    /// Songs being dragged (press on a row, then move).
    pub drag: Option<Drag>,
    /// Sidebar: the playlist row songs would drop on.
    pub drop_row: Option<usize>,
    /// Songs: where dragged rows would land (insertion line).
    pub insert_at: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct Drag {
    x0: i32,
    y0: i32,
    row: usize,
    pub active: bool,
    /// Pressed inside a multi-selection: narrow it to `row` on release
    /// unless the press became a drag.
    narrow: bool,
}

pub type Shared = Rc<RefCell<ListState>>;

pub fn new_state(kind: Kind) -> Shared {
    Rc::new(RefCell::new(ListState {
        kind,
        id: None,
        count: 0,
        scroll: 0,
        sel: Vec::new(),
        anchor: None,
        focus: None,
        focused: false,
        hot: None,
        cols: Vec::new(),
        sort: None,
        header_down: None,
        thumb_drag: None,
        size: (0, 0),
        drag: None,
        drop_row: None,
        insert_at: None,
    }))
}

impl ListState {
    pub fn header_h(&self) -> i32 {
        if self.kind == Kind::Songs {
            px(22.0)
        } else {
            0
        }
    }

    fn fixed_h() -> i32 {
        px(19.0)
    }

    pub fn row_h(&self, row: usize) -> i32 {
        match self.kind {
            Kind::Songs => Self::fixed_h(),
            Kind::Sidebar => sidebar::row_height(row),
        }
    }

    /// Top of `row` in content pixels (before scrolling).
    pub fn row_top(&self, row: usize) -> i32 {
        match self.kind {
            Kind::Songs => row as i32 * Self::fixed_h(),
            Kind::Sidebar => (0..row).map(|r| self.row_h(r)).sum(),
        }
    }

    fn content_h(&self) -> i32 {
        self.row_top(self.count)
    }

    fn view_h(&self) -> i32 {
        (self.size.1 - self.header_h()).max(0)
    }

    fn max_scroll(&self) -> i32 {
        (self.content_h() - self.view_h()).max(0)
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0, self.max_scroll());
    }

    /// The row boundary nearest panel y (insertion point, 0..=count).
    pub fn boundary_at(&self, y: i32) -> usize {
        let rh = Self::fixed_h();
        let cy = y - self.header_h() + self.scroll + rh / 2;
        (cy.max(0) / rh).min(self.count as i32) as usize
    }

    /// The row at panel y (None: header or below the rows).
    pub fn row_at(&self, y: i32) -> Option<usize> {
        let hh = self.header_h();
        if y < hh {
            return None;
        }
        let cy = y - hh + self.scroll;
        let row = match self.kind {
            Kind::Songs => (cy / Self::fixed_h()) as usize,
            Kind::Sidebar => {
                let mut top = 0;
                let mut found = None;
                for r in 0..self.count {
                    let h = self.row_h(r);
                    if cy >= top && cy < top + h {
                        found = Some(r);
                        break;
                    }
                    top += h;
                }
                found?
            }
        };
        (row < self.count).then_some(row)
    }

    fn page_rows(&self) -> usize {
        (self.view_h() / Self::fixed_h()).max(1) as usize
    }

    pub fn ensure_visible(&mut self, row: usize) {
        let (top, h) = (self.row_top(row), self.row_h(row));
        let vh = self.view_h();
        if top < self.scroll {
            self.scroll = top;
        } else if top + h > self.scroll + vh {
            self.scroll = top + h - vh;
        }
        self.clamp_scroll();
    }

    pub fn selection(&self) -> Vec<usize> {
        self.sel.iter().enumerate().filter(|(_, s)| **s).map(|(i, _)| i).collect()
    }

    pub fn select_only(&mut self, row: Option<usize>) {
        self.sel.iter_mut().for_each(|s| *s = false);
        if let Some(r) = row.filter(|r| *r < self.count) {
            self.sel[r] = true;
            self.anchor = Some(r);
            self.focus = Some(r);
        }
    }

    pub fn set_count(&mut self, n: usize, keep_position: bool) {
        self.count = n;
        if keep_position {
            self.sel.resize(n, false);
        } else {
            self.sel = vec![false; n];
            self.scroll = 0;
            self.anchor = None;
            self.focus = None;
        }
        self.hot = None;
        self.focus = self.focus.filter(|f| *f < n);
        self.clamp_scroll();
    }

    /// Column (left, right) pixel extents, flex columns sharing the rest.
    pub fn col_extents(&self) -> Vec<(i32, i32)> {
        let w = self.size.0;
        if self.cols.is_empty() {
            return vec![(0, w)];
        }
        let fixed: i32 = self.cols.iter().filter(|c| c.flex <= 0.0).map(|c| px(c.width as f32)).sum();
        let weight: f32 = self.cols.iter().map(|c| c.flex.max(0.0)).sum();
        let free = (w - fixed - px(10.0)).max(0);
        let mut x = 0;
        let mut out = Vec::with_capacity(self.cols.len());
        for c in &self.cols {
            let cw = if c.flex > 0.0 && weight > 0.0 { ((free as f32 * c.flex / weight) as i32).max(px(c.width as f32).min(px(60.0))) } else { px(c.width as f32) };
            out.push((x, x + cw));
            x += cw;
        }
        out
    }

    fn header_col_at(&self, x: i32) -> Option<usize> {
        self.col_extents().iter().position(|&(l, r)| x >= l && x < r)
    }

    /// Scroll bar thumb (y, height) in panel pixels, None when everything fits.
    fn thumb(&self) -> Option<(i32, i32)> {
        let (vh, ch) = (self.view_h(), self.content_h());
        if ch <= vh || vh <= 0 {
            return None;
        }
        let th = ((vh as f32 * vh as f32 / ch as f32) as i32).max(px(24.0)).min(vh);
        let ty = self.header_h() + ((vh - th) as f32 * self.scroll as f32 / self.max_scroll().max(1) as f32) as i32;
        Some((ty, th))
    }

    fn in_thumb_column(&self, x: i32) -> bool {
        x >= self.size.0 - px(12.0)
    }
}

/// Things a list event asks the app to do (run after the state borrow).
enum Action {
    None,
    Activate(usize),
    SidebarSelect(usize),
    SidebarClick(usize, i32),
    Sort(usize),
    Rate(usize, u8),
    SelectionChanged,
    /// Context menus, at window coordinates.
    SongMenu(i32, i32),
    SideMenu(i32, i32),
    HeaderMenu(i32, i32),
}

pub struct ListPanel {
    pub st: Shared,
}

impl ListPanel {
    fn after(&self, id: PanelId, a: Action) {
        match a {
            Action::None => {}
            Action::Activate(row) => match self.st.borrow().kind {
                Kind::Songs => app::play_view_from(row),
                Kind::Sidebar => {}
            },
            Action::SidebarSelect(row) => sidebar::on_select(row),
            Action::SidebarClick(row, x) => sidebar::on_click(row, x),
            Action::Sort(col) => app::on_sort(col),
            Action::Rate(row, stars) => {
                if let Some(id) = app::row_id(row) {
                    app::set_rating(&[id], stars);
                }
            }
            Action::SelectionChanged => {}
            Action::SongMenu(x, y) => crate::actions::song_menu(x, y),
            Action::SideMenu(x, y) => sidebar::context_menu(x, y),
            Action::HeaderMenu(x, y) => column_menu(x, y),
        }
        lime_ui::invalidate(id);
        if self.st.borrow().kind == Kind::Songs {
            crate::flow::list_changed();
        }
    }

    fn mouse_down(&self, x: i32, y: i32, clicks: u8, mods: Mods, id: PanelId) -> Action {
        let mut s = self.st.borrow_mut();
        // Scroll bar.
        if let Some((ty, th)) = s.thumb() {
            if s.in_thumb_column(x) && y >= s.header_h() {
                if y >= ty && y < ty + th {
                    s.thumb_drag = Some((y, s.scroll));
                    lime_ui::set_capture(id);
                } else {
                    // Page towards the click.
                    let page = s.view_h();
                    s.scroll += if y < ty { -page } else { page };
                    s.clamp_scroll();
                }
                return Action::None;
            }
        }
        // Header: sort on release.
        if y < s.header_h() {
            s.header_down = s.header_col_at(x);
            lime_ui::set_capture(id);
            return Action::None;
        }
        let Some(row) = s.row_at(y) else {
            if s.kind == Kind::Songs && !mods.cmd && !mods.shift {
                s.select_only(None);
            }
            return Action::SelectionChanged;
        };
        match s.kind {
            Kind::Sidebar => {
                if !sidebar::selectable(row) {
                    return Action::None;
                }
                let changed = !s.sel.get(row).copied().unwrap_or(false);
                s.select_only(Some(row));
                drop(s);
                if clicks == 1 {
                    // A disclosure triangle toggles a folder.
                    return if changed { Action::SidebarSelect(row) } else { Action::SidebarClick(row, x) };
                }
                Action::None
            }
            Kind::Songs => {
                // Rating column: click a star.
                let ext = s.col_extents();
                if let Some(c) = ext.iter().position(|&(l, r)| x >= l && x < r) {
                    if matches!(app::song_cell(row, c).style, CellStyle::Stars(_)) && clicks == 1 && !mods.cmd && !mods.shift {
                        let pad = px(6.0);
                        let rel = x - ext[c].0;
                        let stars = if rel < pad { 0 } else { ((rel - pad) / star_w() + 1).clamp(0, 5) as u8 };
                        let cur = match app::song_cell(row, c).style {
                            CellStyle::Stars(n) => n,
                            _ => 0,
                        };
                        let stars = if stars == cur && rel >= pad { 0 } else { stars };
                        s.select_only(Some(row));
                        return Action::Rate(row, stars);
                    }
                }
                if mods.shift {
                    let a = s.anchor.unwrap_or(row);
                    let (lo, hi) = (a.min(row), a.max(row));
                    if !mods.cmd {
                        s.sel.iter_mut().for_each(|x| *x = false);
                    }
                    s.sel[lo..=hi].iter_mut().for_each(|x| *x = true);
                    s.focus = Some(row);
                } else if mods.cmd {
                    s.sel[row] = !s.sel[row];
                    s.anchor = Some(row);
                    s.focus = Some(row);
                } else if !s.sel[row] {
                    s.select_only(Some(row));
                }
                if clicks == 2 && !mods.cmd && !mods.shift {
                    return Action::Activate(row);
                }
                // A plain press may start dragging the selection.
                if clicks == 1 && !mods.cmd && !mods.shift {
                    let narrow = s.selection().len() > 1;
                    s.focus = Some(row);
                    s.anchor = Some(row);
                    s.drag = Some(Drag { x0: x, y0: y, row, active: false, narrow });
                    lime_ui::set_capture(id);
                }
                Action::SelectionChanged
            }
        }
    }

    fn key(&self, k: u16, mods: Mods) -> Option<Action> {
        let mut s = self.st.borrow_mut();
        if s.count == 0 {
            return None;
        }
        let cur = s.focus.unwrap_or(0);
        let page = s.page_rows();
        let last = s.count - 1;
        if k == 0x41 && mods.cmd && s.kind == Kind::Songs {
            s.sel.iter_mut().for_each(|x| *x = true);
            return Some(Action::SelectionChanged);
        }
        if k == vk::RETURN {
            return s.focus.map(|f| if s.kind == Kind::Songs { Action::Activate(f) } else { Action::SidebarSelect(f) });
        }
        let mut to = match k {
            vk::DOWN => (cur + 1).min(last),
            vk::UP => cur.saturating_sub(1),
            vk::NEXT => (cur + page).min(last),
            vk::PRIOR => cur.saturating_sub(page),
            vk::HOME => 0,
            vk::END => last,
            _ => return None,
        };
        if s.focus.is_none() {
            to = if k == vk::END { last } else { 0 };
        }
        if s.kind == Kind::Sidebar {
            // Skip section headers in the arrow's direction.
            let down = to >= cur;
            while !sidebar::selectable(to) {
                if down && to < last {
                    to += 1;
                } else if !down && to > 0 {
                    to -= 1;
                } else {
                    return None;
                }
            }
            s.select_only(Some(to));
            s.ensure_visible(to);
            return Some(Action::SidebarSelect(to));
        }
        if mods.shift {
            let a = s.anchor.unwrap_or(cur);
            let (lo, hi) = (a.min(to), a.max(to));
            s.sel.iter_mut().for_each(|x| *x = false);
            s.sel[lo..=hi].iter_mut().for_each(|x| *x = true);
            s.focus = Some(to);
        } else {
            s.select_only(Some(to));
        }
        s.ensure_visible(to);
        Some(Action::SelectionChanged)
    }
}

/// Debug: open the column chooser.
pub fn debug_column_menu(x: i32, y: i32) {
    column_menu(x, y);
}

/// The column chooser (the header's context menu).
fn column_menu(x: i32, y: i32) {
    use crate::columns::{Col, CHOOSABLE};
    use crate::popup::Item;
    let items: Vec<Item> = CHOOSABLE.iter().map(|&c: &Col| Item::new(c.title(), move || app::toggle_column(c)).checked(app::has_column(c)).enabled(c != Col::Name)).collect();
    crate::popup::popup(x, y, items);
}

/// Width of one rating star slot.
pub fn star_w() -> i32 {
    px(12.0)
}

fn draw_playing_glyph(c: &mut Canvas, l: i32, r: i32, y: i32, rh: i32, paused: bool, color: u32) {
    let cx = (l + r) / 2;
    let cy = y + rh / 2;
    let h = px(4.5);
    if paused {
        c.fill(&Rect::new(cx - h, cy - h, cx - h + px(3.0), cy + h + 1), color);
        c.fill(&Rect::new(cx + px(1.0), cy - h, cx + px(4.0), cy + h + 1), color);
        return;
    }
    c.poly(&[((cx - h) as f32, (cy - h) as f32), ((cx - h) as f32, (cy + h + 1) as f32), ((cx + h + 1) as f32, cy as f32)], color);
}

impl Panel for ListPanel {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let font = skin::font(Font::Normal);
        let bold = skin::font(Font::Bold);
        let small_caps = skin::font(Font::Small);
        let s = self.st.borrow();
        let cr = c.bounds();
        let songs = s.kind == Kind::Songs;
        c.fill(&cr, if songs { sk.list_bg } else { sk.sidebar_bg });
        let hh = s.header_h();
        let cols = s.col_extents();
        let pad = px(6.0);
        // First visible row.
        let mut row = s.row_at(hh).unwrap_or(s.count);
        let mut y = hh + s.row_top(row) - s.scroll;
        if row >= s.count && songs {
            // Below the last row: keep the stripes going.
            row = s.count;
            y = hh + s.content_h() - s.scroll;
        }
        while y < cr.bottom {
            let real = row < s.count;
            let rh = if real { s.row_h(row) } else { ListState::fixed_h() };
            let rr = Rect::new(0, y, cr.right, y + rh);
            let is_sel = real && s.sel.get(row).copied().unwrap_or(false);
            if songs {
                sk.row_bg(c, &rr, row % 2 == 1, is_sel, s.focused, real && s.hot == Some(row));
            } else if is_sel {
                sk.side_sel(c, &rr, s.focused);
            }
            if real && s.drop_row == Some(row) {
                c.rrect(rr.left as f32 + 2.0, rr.top as f32 + 1.0, rr.width() as f32 - 4.0, rh as f32 - 2.0, 4.0, Fill::Solid(sk.drop_fill), Some(sk.drop_edge));
            }
            if !real {
                if !songs {
                    break;
                }
                y += rh;
                row += 1;
                continue;
            }
            let ink = if is_sel && (s.focused || !songs) {
                sk.sel_text
            } else if is_sel {
                sk.sel_dim_text
            } else {
                sk.row_text
            };
            if songs {
                for (ci, &(l, r)) in cols.iter().enumerate() {
                    let r = r.min(cr.right);
                    if r <= l {
                        continue;
                    }
                    let cell = app::song_cell(row, ci);
                    let mut tr = Rect::new(l + pad, y, r - pad, y + rh);
                    let right = s.cols.get(ci).is_some_and(|c| c.right);
                    let flags = (if right { dt::RIGHT } else { dt::LEFT }) | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX;
                    match cell.style {
                        CellStyle::Normal => {
                            c.text(&cell.text, &mut tr, ink, font, flags);
                        }
                        CellStyle::Playing | CellStyle::Paused => {
                            let col = if is_sel && s.focused { sk.sel_text } else { sk.playing };
                            draw_playing_glyph(c, l, r, y, rh, cell.style == CellStyle::Paused, col);
                        }
                        CellStyle::Stars(n) => {
                            let sw = star_w();
                            for k in 0..5 {
                                let mut sr = Rect::new(l + pad + k * sw, y, l + pad + (k + 1) * sw, y + rh);
                                if sr.right > r {
                                    break;
                                }
                                if (k as u8) < n {
                                    c.text("\u{2605}", &mut sr, ink, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
                                } else if is_sel {
                                    c.text("\u{00B7}", &mut sr, ink, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
                                }
                            }
                        }
                    }
                }
                if s.focused && s.focus == Some(row) && !is_sel {
                    let k = 1.0;
                    c.rect(0.0, y as f32, cr.right as f32, k, Fill::Solid(sk.focus_frame));
                    c.rect(0.0, (y + rh) as f32 - k, cr.right as f32, k, Fill::Solid(sk.focus_frame));
                }
            } else {
                sidebar::paint_row(c, row, &rr, is_sel, ink, font, bold, small_caps);
            }
            y += rh;
            row += 1;
        }
        // Insertion line while rows are dragged within a playlist.
        if let Some(i) = s.insert_at {
            let y = (hh + s.row_top(i) - s.scroll) as f32;
            let k = px(1.0) as f32;
            c.rect(px(10.0) as f32, y - k, cr.right as f32 - px(10.0) as f32, 2.0 * k, Fill::Solid(sk.drop_edge));
            c.ellipse(px(3.0) as f32, y - 4.0 * k, 8.0 * k, 8.0 * k, Fill::Solid(sk.list_bg), Some(sk.drop_edge));
        }
        // Empty library: invite to add a folder.
        if songs && s.count == 0 && app::source() == app::Source::Library && !app::has_folders() {
            let mut r = Rect::new(px(20.0), hh + px(60.0), cr.right - px(20.0), hh + px(84.0));
            c.text("Your library is empty", &mut r, sk.row_text, skin::font(Font::Big), dt::CENTER | dt::SINGLELINE | dt::VCENTER);
            let mut r = Rect::new(px(20.0), hh + px(90.0), cr.right - px(20.0), hh + px(110.0));
            let key = if cfg!(target_os = "macos") { "\u{2318}O" } else { "Ctrl+O" };
            c.text(&format!("Press {key} to add your music folder"), &mut r, sk.dim, font, dt::CENTER | dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
        }
        // Header (drawn last: rows scroll under it).
        if songs {
            let hr = Rect::new(0, 0, cr.right, hh);
            for (i, &(l, r)) in cols.iter().enumerate() {
                let Some(spec) = s.cols.get(i) else { continue };
                let r_ = Rect::new(l, 0, r.min(cr.right), hh);
                if r_.is_empty() {
                    continue;
                }
                let sorted = s.sort.map(|x| x.0) == Some(i);
                sk.header_item(c, &r_, sorted, s.header_down == Some(i));
                let arrow_w = if sorted { px(12.0) } else { 0 };
                let mut tr = Rect::new(l + pad, 0, r - pad - arrow_w, hh - 1);
                let align = if spec.right { dt::RIGHT } else { dt::LEFT };
                c.text(&spec.title, &mut tr, sk.header_text, font, align | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
                if let Some((_, desc)) = s.sort.filter(|_| sorted) {
                    let cx = (r - pad - px(4.0)) as f32;
                    let cy = (hh / 2) as f32;
                    let k = px(1.0) as f32;
                    let col = sk.header_arrow;
                    if desc {
                        c.poly(&[(cx - 4.0 * k, cy - 2.0 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx, cy + 2.5 * k)], col);
                    } else {
                        c.poly(&[(cx - 4.0 * k, cy + 2.0 * k), (cx + 4.0 * k, cy + 2.0 * k), (cx, cy - 2.5 * k)], col);
                    }
                }
            }
            let last = cols.last().map_or(0, |x| x.1);
            if last < cr.right {
                sk.header_blank(c, &Rect::new(last, 0, cr.right, hh));
            }
            let _ = hr;
        }
        // Overlay scroll bar.
        if let Some((ty, th)) = s.thumb() {
            let k = px(1.0) as f32;
            let w = if s.thumb_drag.is_some() { 7.0 * k } else { 5.0 * k };
            c.rrect_a(cr.right as f32 - w - 3.0 * k, ty as f32 + 2.0 * k, w, th as f32 - 4.0 * k, w / 2.0, Fill::A(lime_ui::wa(if s.thumb_drag.is_some() { 110 } else { 70 })), None);
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let action = match *e {
            Event::Size { w, h } => {
                let mut s = self.st.borrow_mut();
                s.size = (w, h);
                s.clamp_scroll();
                Action::None
            }
            Event::Wheel { delta, .. } => {
                let mut s = self.st.borrow_mut();
                let dy = match delta {
                    Wheel::Lines(_, l) => -(l * 3.0 * ListState::fixed_h() as f32) as i32,
                    Wheel::Pixels(_, p) => -p as i32,
                };
                s.scroll += dy;
                s.clamp_scroll();
                Action::None
            }
            Event::MouseMove { x, y, .. } if self.st.borrow().drag.is_some() => {
                let start = {
                    let mut s = self.st.borrow_mut();
                    let d = s.drag.as_mut().unwrap();
                    if !d.active && ((x - d.x0).abs() > px(5.0) || (y - d.y0).abs() > px(5.0)) {
                        d.active = true;
                    }
                    d.active
                };
                if start {
                    let at = lime_ui::rect(id);
                    let target = crate::ui::drag_over(at.left + x, at.top + y);
                    lime_ui::set_cursor(if matches!(target, crate::ui::Drop::None) { lime_ui::Cursor::NotAllowed } else { lime_ui::Cursor::Copy });
                    self.st.borrow_mut().insert_at = match target {
                        crate::ui::Drop::Reorder(i) => Some(i),
                        _ => None,
                    };
                }
                Action::None
            }
            Event::MouseMove { x, y, .. } => {
                let mut s = self.st.borrow_mut();
                if let Some((y0, s0)) = s.thumb_drag {
                    let (vh, ch) = (s.view_h(), s.content_h());
                    let th = s.thumb().map_or(1, |t| t.1);
                    let per_px = (ch - vh) as f32 / (vh - th).max(1) as f32;
                    s.scroll = s0 + ((y - y0) as f32 * per_px) as i32;
                    s.clamp_scroll();
                    Action::None
                } else {
                    let hot = if s.in_thumb_column(x) { None } else { s.row_at(y) };
                    if hot == s.hot {
                        return true;
                    }
                    s.hot = hot;
                    Action::None
                }
            }
            Event::MouseLeave => {
                self.st.borrow_mut().hot = None;
                Action::None
            }
            Event::MouseDown { button: Button::Left, x, y, clicks, mods } => {
                lime_ui::set_focus(id);
                self.mouse_down(x, y, clicks, mods, id)
            }
            Event::MouseDown { button: Button::Right, x, y, .. } => {
                lime_ui::set_focus(id);
                // Select the row under the pointer, then its menu.
                let at = lime_ui::rect(id);
                let (wx, wy) = (at.left + x, at.top + y);
                let mut s = self.st.borrow_mut();
                if s.kind == Kind::Songs && y < s.header_h() {
                    Action::HeaderMenu(wx, wy)
                } else {
                    match s.row_at(y) {
                        Some(row) if s.kind == Kind::Songs || sidebar::selectable(row) => {
                            let changed = !s.sel.get(row).copied().unwrap_or(false);
                            if changed {
                                s.select_only(Some(row));
                            }
                            drop(s);
                            if self.st.borrow().kind == Kind::Songs {
                                Action::SongMenu(wx, wy)
                            } else {
                                if changed {
                                    sidebar::on_select(row);
                                }
                                Action::SideMenu(wx, wy)
                            }
                        }
                        _ if s.kind == Kind::Sidebar => Action::SideMenu(wx, wy),
                        _ => Action::None,
                    }
                }
            }
            Event::MouseUp { button: Button::Left, x, y, .. } if self.st.borrow().drag.is_some() => {
                lime_ui::release_capture();
                let d = self.st.borrow_mut().drag.take().unwrap();
                self.st.borrow_mut().insert_at = None;
                if d.active {
                    lime_ui::set_cursor(lime_ui::Cursor::Default);
                    let at = lime_ui::rect(id);
                    let target = crate::ui::drag_over(at.left + x, at.top + y);
                    crate::ui::drag_end();
                    crate::ui::drop_songs(target);
                } else if d.narrow {
                    self.st.borrow_mut().select_only(Some(d.row));
                }
                Action::None
            }
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                let mut s = self.st.borrow_mut();
                lime_ui::release_capture();
                s.thumb_drag = None;
                match s.header_down.take() {
                    Some(c) if y < s.header_h() && s.header_col_at(x) == Some(c) => Action::Sort(c),
                    _ => Action::None,
                }
            }
            Event::CaptureLost => {
                let mut s = self.st.borrow_mut();
                s.thumb_drag = None;
                s.header_down = None;
                let dragging = s.drag.take().is_some_and(|d| d.active);
                s.insert_at = None;
                drop(s);
                if dragging {
                    lime_ui::set_cursor(lime_ui::Cursor::Default);
                    crate::ui::drag_end();
                }
                Action::None
            }
            Event::Focus(on) => {
                // A menu opened from this list keeps it looking focused.
                if on || !crate::popup::is_open() {
                    self.st.borrow_mut().focused = on;
                }
                Action::None
            }
            Event::KeyDown { vk, mods, .. } if {
                let kind = self.st.borrow().kind;
                match kind {
                    Kind::Songs => crate::actions::on_key(vk, mods),
                    Kind::Sidebar => sidebar::on_key(vk, mods),
                }
            } =>
            {
                Action::None
            }
            Event::KeyDown { vk, mods, .. } => match self.key(vk, mods) {
                Some(a) => a,
                None => return false,
            },
            _ => return false,
        };
        self.after(id, action);
        true
    }
}
