//! The caption band: Lime's own title bar. Shows the window title, moves
//! the window when dragged, zooms it on a double click. macOS keeps its
//! traffic lights (drawn by the system over the band's left end) and the
//! menus are in the menu bar; elsewhere Lime draws its minimize / maximize /
//! close buttons as on Windows and the menu row (File, Edit, View,
//! Controls, Help) at the band's left end, opening Lime's popup menus.
//!
//! Debug: `LIME_MENU_ROW=1` shows the menu row on macOS too.

use crate::chrome::chrome_text;
use crate::skin::{self, BtnState, CapBtn, Font};
use crate::ui;
use lime_ui::{dt, px, Button, Canvas, Event, Panel, PanelId, Rect, WinId};

const BTN_W: f32 = 28.0;
const BTN_H: f32 = 19.0;
const BTN_GAP: f32 = 3.0;

/// Room the macOS traffic lights take at the left end of the band.
pub fn traffic_lights_w() -> i32 {
    if cfg!(target_os = "macos") {
        px(78.0)
    } else {
        0
    }
}

/// Whether the band has the menu row (not on macOS).
fn menu_row() -> bool {
    !cfg!(target_os = "macos") || std::env::var_os("LIME_MENU_ROW").is_some()
}

/// The menu row's titles and their cells (panel coordinates).
fn row_cells(mh: i32) -> Vec<(&'static str, Rect)> {
    if !menu_row() {
        return Vec::new();
    }
    let font = skin::font(Font::Normal);
    let mut x = traffic_lights_w() + px(6.0);
    let pad = px(9.0);
    let (top, bottom) = (px(2.0), mh - px(2.0));
    crate::menu::row_titles()
        .into_iter()
        .map(|t| {
            let w = lime_ui::measure(t, font).0 + pad * 2;
            let r = Rect::new(x, top, x + w, bottom);
            x += w;
            (t, r)
        })
        .collect()
}

/// Whether Lime draws the caption buttons (not on macOS).
fn own_buttons() -> bool {
    !cfg!(target_os = "macos")
}

/// Painted face of caption button `i` (0 minimize, 1 maximize, 2 close).
fn button_face(cw: i32, mh: i32, i: usize) -> Rect {
    let (w, h, gap) = (px(BTN_W), px(BTN_H), px(BTN_GAP));
    let right = cw - px(6.0) - (2 - i as i32) * (w + gap);
    let top = (mh - h) / 2;
    Rect::new(right - w, top, right, top + h)
}

/// Clickable cell of caption button `i` (taller than its face).
fn button_cell(cw: i32, mh: i32, i: usize) -> Rect {
    let f = button_face(cw, mh, i);
    let gap = px(BTN_GAP);
    Rect::new(f.left - if i == 0 { 0 } else { gap / 2 }, 0, f.right + if i == 2 { px(6.0) } else { gap / 2 }, mh)
}

pub struct Caption {
    pub win: WinId,
    active: bool,
    hot: Option<usize>,
    down: Option<usize>,
    /// Menu row: the title under the pointer and the open menu.
    menu_hot: Option<usize>,
    menu_open: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl Caption {
    pub fn new(win: WinId) -> Self {
        Caption { win, active: true, hot: None, down: None, menu_hot: None, menu_open: Default::default() }
    }

    fn menu_at(&self, x: i32, y: i32, mh: i32) -> Option<usize> {
        row_cells(mh).iter().position(|(_, r)| r.contains(x, y))
    }

    /// Open menu `i` under its title.
    fn open_menu(&mut self, id: PanelId, i: usize, mh: i32) {
        let cells = row_cells(mh);
        let Some((title, r)) = cells.get(i) else { return };
        self.menu_open.set(Some(i));
        lime_ui::invalidate(id);
        let open = self.menu_open.clone();
        crate::popup::popup_then(r.left, mh, crate::menu::popup_items(title), Some(Box::new(move || {
            open.set(None);
            lime_ui::invalidate(id);
        })));
    }

    fn button_at(&self, x: i32, y: i32, cw: i32, mh: i32) -> Option<usize> {
        if !own_buttons() {
            return None;
        }
        (0..3).find(|&i| button_cell(cw, mh, i).contains(x, y))
    }
}

impl Panel for Caption {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let (cw, mh) = (c.width(), c.height());
        let font = skin::font(Font::Caption);
        let title = "Lime";
        // The menu row.
        let cells = row_cells(mh);
        let open = self.menu_open.get();
        for (i, (t, r)) in cells.iter().enumerate() {
            let lit = open == Some(i) || (open.is_none() && self.menu_hot == Some(i));
            if lit {
                sk.menu_hot(c, r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, open == Some(i));
            }
            let mut tr = *r;
            let col = if lit { sk.menu_hot_text } else { sk.menu_text };
            chrome_text(c, t, &mut tr, col, skin::font(Font::Normal), dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX);
        }
        let row_end = cells.last().map_or(0, |(_, r)| r.right);
        // Centred on the window; never under the traffic lights, menus or buttons.
        let tw = lime_ui::measure(title, font).0;
        let (gl, gr) = ((traffic_lights_w() + px(12.0)).max(row_end + px(16.0)), if own_buttons() { button_face(cw, mh, 0).left - px(16.0) } else { cw - px(12.0) });
        if gr > gl {
            let left = ((cw - tw) / 2).clamp(gl, (gr - tw).max(gl));
            let mut r = Rect::new(left, 0, gr, mh);
            let col = if self.active { sk.caption_text } else { sk.caption_inactive };
            chrome_text(c, title, &mut r, col, font, dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
        }
        if own_buttons() {
            let zoomed = lime_ui::is_maximized(self.win);
            for i in 0..3 {
                let r = button_face(cw, mh, i);
                let which = match i {
                    0 => CapBtn::Min,
                    1 if zoomed => CapBtn::Restore,
                    1 => CapBtn::Max,
                    _ => CapBtn::Close,
                };
                let st = if self.down == Some(i) && self.hot == Some(i) {
                    BtnState::Down
                } else if self.hot == Some(i) {
                    BtnState::Hot
                } else {
                    BtnState::Normal
                };
                sk.caption_button(c, r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, which, st, self.active);
            }
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let r = lime_ui::client_rect(id);
        let (cw, mh) = (r.width(), r.height());
        match *e {
            Event::Activate(on) => {
                self.active = on;
                lime_ui::invalidate(id);
            }
            Event::MouseMove { x, y, .. } => {
                let hot = self.button_at(x, y, cw, mh);
                let mhot = self.menu_at(x, y, mh);
                if hot != self.hot || mhot != self.menu_hot {
                    self.hot = hot;
                    self.menu_hot = mhot;
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseLeave => {
                if self.hot.take().is_some() | self.menu_hot.take().is_some() {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseDown { button: Button::Left, x, y, clicks, .. } => {
                if let Some(i) = self.menu_at(x, y, mh) {
                    self.open_menu(id, i, mh);
                } else if let Some(b) = self.button_at(x, y, cw, mh) {
                    self.down = Some(b);
                    lime_ui::set_capture(id);
                    lime_ui::invalidate(id);
                } else if clicks == 2 {
                    lime_ui::toggle_maximize(self.win);
                } else {
                    lime_ui::drag_window(self.win);
                }
            }
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                if let Some(b) = self.down.take() {
                    lime_ui::release_capture();
                    lime_ui::invalidate(id);
                    if self.button_at(x, y, cw, mh) == Some(b) {
                        match b {
                            0 => lime_ui::minimize(self.win),
                            1 => lime_ui::toggle_maximize(self.win),
                            _ => ui::request_close(),
                        }
                    }
                }
            }
            Event::CaptureLost => {
                self.down = None;
                lime_ui::invalidate(id);
            }
            _ => return false,
        }
        true
    }
}
