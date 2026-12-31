//! The dialog controls: labels, check boxes, radio buttons, push buttons,
//! combo boxes (with their drop-down list), sliders, text fields, tabs and
//! lists. Each is a method of [`Ui`] that handles the pass's event or
//! paints, and returns whether its value changed (or it was clicked).

use super::{Drop, EditCmd, Pass, St, Ui, R};
use crate::edit::{Outcome, TextEdit};
use crate::skin::{self, Font, Skin};
use lime_ui::{ca, dt, rgb, vk, wa, Button, Canvas, Cursor, Event, Fill, Rect};

/// What a press did.
#[derive(PartialEq, Eq)]
enum Act {
    None,
    Down,
    Click,
}

/// Stacks rows down a column: `let r = col.row(22.0);`.
#[derive(Clone, Copy, Debug)]
pub struct Col {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    /// Space after each row.
    pub gap: f32,
}

impl Col {
    pub fn new(x: f32, y: f32, w: f32) -> Col {
        Col { x, y, w, gap: 6.0 }
    }

    /// The next row, `h` high.
    pub fn row(&mut self, h: f32) -> R {
        let r = (self.x, self.y, self.w, h);
        self.y += h + self.gap;
        r
    }

    /// The next row, indented by `dx`.
    pub fn row_in(&mut self, dx: f32, h: f32) -> R {
        let r = (self.x + dx, self.y, self.w - dx, h);
        self.y += h + self.gap;
        r
    }

    pub fn space(&mut self, h: f32) {
        self.y += h;
    }
}

/// `r` split into a left part `w` wide and the rest (after `gap`).
pub fn split(r: R, w: f32, gap: f32) -> (R, R) {
    ((r.0, r.1, w, r.3), (r.0 + w + gap, r.1, (r.2 - w - gap).max(0.0), r.3))
}

/// `r` with its right part `w` wide taken off: (rest, right).
pub fn split_right(r: R, w: f32, gap: f32) -> (R, R) {
    ((r.0, r.1, (r.2 - w - gap).max(0.0), r.3), (r.0 + r.2 - w, r.1, w, r.3))
}

/// A read-only text view's scroll position and measured height.
#[derive(Clone, Debug, Default)]
pub struct TextView {
    /// Scroll offset in pixels.
    pub top: f32,
    /// Laid-out text height (px) and the text length it was measured for.
    measured: Option<(usize, f32, i32)>,
}

impl TextView {
    /// Back to the top (new text).
    pub fn reset(&mut self) {
        *self = TextView::default();
    }
}

/// A list's selection and scroll position (kept by the dialog).
#[derive(Clone, Debug, Default)]
pub struct ListState {
    pub sel: Option<usize>,
    /// Scroll offset in pixels.
    pub top: f32,
}

/// What a list did this pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListResp {
    /// The selection changed.
    pub changed: bool,
    /// A row was clicked: (row, x within the row in logical units).
    pub clicked: Option<(usize, f32)>,
    /// A row was double-clicked (or Return... see the dialog's default).
    pub activated: Option<usize>,
    /// Right click on a row: (row, window px x, y).
    pub context: Option<(usize, i32, i32)>,
}

fn field_edge(sk: &Skin) -> u32 {
    skin::mix(sk.dialog_bg, sk.dialog_text, 0.22)
}

impl<'a, 'c> Ui<'a, 'c> {
    fn font(&self) -> lime_ui::FontId {
        skin::font(Font::Normal)
    }

    /// Mouse and keyboard for a pressable control.
    fn press(&mut self, id: u32, rr: &Rect, focusable: bool, edit: bool) -> Act {
        if !self.enabled {
            return Act::None;
        }
        if focusable {
            self.st.order.push((id, edit));
        }
        let over = self.over(rr);
        match self.pass {
            Pass::Event(Event::MouseMove { .. }) => {
                if over {
                    self.st.hot = Some(id);
                }
                Act::None
            }
            Pass::Event(Event::MouseDown { button: Button::Left, .. }) if over => {
                self.st.active = Some(id);
                if focusable {
                    self.st.focus = Some(id);
                    self.st.focus_edit = edit;
                }
                self.st.dirty = true;
                Act::Down
            }
            Pass::Event(Event::MouseUp { button: Button::Left, .. }) if self.st.active == Some(id) => {
                if over {
                    Act::Click
                } else {
                    Act::None
                }
            }
            Pass::Event(Event::KeyDown { vk: vk::SPACE, .. }) if self.st.focus == Some(id) && !edit => Act::Click,
            _ => Act::None,
        }
    }

    fn is_hot(&self, id: u32) -> bool {
        self.enabled && self.st.hot == Some(id)
    }

    fn is_down(&self, id: u32, rr: &Rect) -> bool {
        self.st.active == Some(id) && self.over(rr)
    }

    fn is_focus(&self, id: u32) -> bool {
        self.enabled && self.st.focus == Some(id)
    }

    fn focus_ring(&mut self, rr: Rect, radius: f32) {
        let k = self.k;
        let accent = self.sk.accent;
        if let Some(c) = self.c.as_deref_mut() {
            let g = 2.0 * k;
            c.rrect_line(rr.left as f32 - g, rr.top as f32 - g, rr.width() as f32 + 2.0 * g, rr.height() as f32 + 2.0 * g, radius + g, ca(accent, 150), 1.5 * k);
        }
    }

    // ---------------------------------------------------------- text ---

    pub fn label(&mut self, r: R, s: &str) {
        let (ink, f) = (self.ink(), self.font());
        self.text(r, s, ink, f, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
    }

    pub fn label_right(&mut self, r: R, s: &str) {
        let (ink, f) = (self.ink(), self.font());
        self.text(r, s, ink, f, dt::RIGHT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
    }

    /// Secondary text (hints under a control).
    pub fn hint(&mut self, r: R, s: &str) {
        let (ink, f) = (self.dim(), self.font());
        self.text(r, s, ink, f, dt::WORDBREAK);
    }

    /// Wrapped body text.
    pub fn wrap(&mut self, r: R, s: &str) {
        let (ink, f) = (self.ink(), self.font());
        self.text(r, s, ink, f, dt::WORDBREAK);
    }

    pub fn bold(&mut self, r: R, s: &str) {
        let ink = self.ink();
        self.text(r, s, ink, skin::font(Font::Bold), dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
    }

    /// A large title.
    pub fn title(&mut self, r: R, s: &str) {
        let ink = self.ink();
        self.text(r, s, ink, skin::font(Font::Big), dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
    }

    /// A section heading with a hairline after it.
    pub fn section(&mut self, r: R, s: &str) {
        let ink = self.ink();
        let font = skin::font(Font::Bold);
        self.text(r, s, ink, font, dt::VCENTER | dt::SINGLELINE);
        let rr = self.px(r);
        let line = skin::mix(self.sk.dialog_bg, self.sk.dialog_text, 0.16);
        let k = self.k;
        if let Some(c) = self.c.as_deref_mut() {
            let tw = lime_ui::measure(s, font).0;
            let x0 = rr.left + tw + (8.0 * k) as i32;
            if x0 < rr.right {
                let y = (rr.top + rr.bottom) / 2;
                c.fill(&Rect::new(x0, y, rr.right, y + k.max(1.0) as i32), line);
            }
        }
    }

    /// A hairline across `r` (vertically centred).
    pub fn separator(&mut self, r: R) {
        let rr = self.px(r);
        let line = skin::mix(self.sk.dialog_bg, self.sk.dialog_text, 0.16);
        let k = self.k;
        if let Some(c) = self.c.as_deref_mut() {
            let y = (rr.top + rr.bottom) / 2;
            c.fill(&Rect::new(rr.left, y, rr.right, y + k.max(1.0) as i32), line);
        }
    }

    // ------------------------------------------------------- buttons ---

    fn push(&mut self, r: R, s: &str, default: bool) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let act = self.press(id, &rr, true, false);
        let enter = default && self.enabled && matches!(self.pass, Pass::Enter);
        if self.c.is_some() {
            let (hot, down, focus) = (self.is_hot(id), self.is_down(id, &rr), self.is_focus(id));
            let en = self.enabled;
            let sk = self.sk;
            let ink = if en { rgb(0xF4, 0xF6, 0xF4) } else { skin::mix(sk.dialog_text, sk.dialog_bg, 0.55) };
            let font = if default { skin::font(Font::Bold) } else { self.font() };
            let c = self.c.as_deref_mut().unwrap();
            sk.glass_button(c, rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32, hot, down, default || focus, !en);
            let mut tr = rr;
            if down {
                tr = tr.offset(0, 1);
            }
            c.text(s, &mut tr, ink, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            if focus && !default {
                let k = self.k;
                self.focus_ring(rr, 3.5 * k);
            }
        }
        act == Act::Click || enter
    }

    /// A push button; true when clicked.
    pub fn button(&mut self, r: R, s: &str) -> bool {
        self.push(r, s, false)
    }

    /// The default button (Return presses it).
    pub fn default_button(&mut self, r: R, s: &str) -> bool {
        self.push(r, s, true)
    }

    /// A check box; true when toggled.
    pub fn check(&mut self, r: R, s: &str, on: &mut bool) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let act = self.press(id, &rr, true, false);
        let clicked = act == Act::Click;
        if clicked {
            *on = !*on;
        }
        if self.c.is_some() {
            let k = self.k;
            let b = (14.0 * k).round();
            let x = rr.left as f32;
            let y = ((rr.top + rr.bottom) as f32 - b) / 2.0;
            let (hot, focus, en, val) = (self.is_hot(id), self.is_focus(id), self.enabled, *on);
            let sk = self.sk;
            let ink = self.ink();
            let font = self.font();
            let c = self.c.as_deref_mut().unwrap();
            paint_box(c, &sk, x, y, b, 3.0 * k, val, hot, en);
            if val {
                let w = 1.8 * k;
                let col = if en { rgb(0x10, 0x18, 0x10) } else { skin::mix(sk.dialog_bg, 0, 0.3) };
                c.line(x + b * 0.24, y + b * 0.52, x + b * 0.43, y + b * 0.72, w, col);
                c.line(x + b * 0.43, y + b * 0.72, x + b * 0.78, y + b * 0.3, w, col);
            }
            let mut tr = Rect::new(rr.left + (b + 7.0 * k) as i32, rr.top, rr.right, rr.bottom);
            c.text(s, &mut tr, ink, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            if focus {
                self.focus_ring(Rect::new(x as i32, y as i32, (x + b) as i32, (y + b) as i32), 3.0 * k);
            }
        }
        clicked
    }

    /// A radio button showing `on`; true when clicked.
    pub fn radio(&mut self, r: R, s: &str, on: bool) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let act = self.press(id, &rr, true, false);
        if self.c.is_some() {
            let k = self.k;
            let b = (14.0 * k).round();
            let x = rr.left as f32;
            let y = ((rr.top + rr.bottom) as f32 - b) / 2.0;
            let (hot, focus, en) = (self.is_hot(id), self.is_focus(id), self.enabled);
            let sk = self.sk;
            let ink = self.ink();
            let font = self.font();
            let c = self.c.as_deref_mut().unwrap();
            paint_box(c, &sk, x, y, b, b / 2.0, on, hot, en);
            if on {
                let d = b * 0.4;
                c.ellipse(x + (b - d) / 2.0, y + (b - d) / 2.0, d, d, Fill::Solid(rgb(0x10, 0x18, 0x10)), None);
            }
            let mut tr = Rect::new(rr.left + (b + 7.0 * k) as i32, rr.top, rr.right, rr.bottom);
            c.text(s, &mut tr, ink, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            if focus {
                self.focus_ring(Rect::new(x as i32, y as i32, (x + b) as i32, (y + b) as i32), b / 2.0);
            }
        }
        act == Act::Click && !on
    }

    /// A segmented control (tabs); true when the selection changed.
    pub fn tabs(&mut self, r: R, labels: &[&str], sel: &mut usize) -> bool {
        let n = labels.len().max(1);
        let rr = self.px(r);
        let mut changed = false;
        let seg_w = rr.width() as f32 / n as f32;
        let mut ids = Vec::with_capacity(n);
        for i in 0..n {
            let id = self.id();
            ids.push(id);
            let sr = Rect::new(rr.left + (seg_w * i as f32).round() as i32, rr.top, rr.left + (seg_w * (i + 1) as f32).round() as i32, rr.bottom);
            if self.press(id, &sr, false, false) == Act::Down && *sel != i {
                *sel = i;
                changed = true;
                self.st.focus = None;
                self.st.drop = None;
            }
        }
        if self.c.is_some() {
            let k = self.k;
            let sk = self.sk;
            let en = self.enabled;
            let font = skin::font(Font::Bold);
            let hot: Vec<bool> = ids.iter().map(|id| self.is_hot(*id)).collect();
            let c = self.c.as_deref_mut().unwrap();
            let rad = 5.0 * k;
            let (x, y, w, h) = (rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32);
            c.rrect(x, y, w, h, rad, Fill::Solid(skin::mix(sk.dialog_bg, 0, 0.3)), Some(field_edge(&sk)));
            for (i, l) in labels.iter().enumerate() {
                let sx = x + seg_w * i as f32;
                let selected = *sel == i;
                if selected {
                    c.rrect(sx + 2.0 * k, y + 2.0 * k, seg_w - 4.0 * k, h - 4.0 * k, rad - 1.5 * k, Fill::Solid(skin::mix(sk.dialog_bg, sk.accent, 0.32)), Some(skin::mix(sk.dialog_bg, sk.accent, 0.6)));
                } else if hot[i] {
                    c.rrect(sx + 2.0 * k, y + 2.0 * k, seg_w - 4.0 * k, h - 4.0 * k, rad - 1.5 * k, Fill::Solid(skin::mix(sk.dialog_bg, sk.dialog_text, 0.08)), None);
                }
                let ink = if !en {
                    skin::mix(sk.dialog_text, sk.dialog_bg, 0.55)
                } else if selected {
                    rgb(0xF4, 0xF8, 0xF4)
                } else {
                    skin::mix(sk.dialog_text, sk.dialog_bg, 0.2)
                };
                let mut tr = Rect::new(sx as i32, rr.top, (sx + seg_w) as i32, rr.bottom);
                c.text(l, &mut tr, ink, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            }
        }
        changed
    }

    /// A vertical list of pages (a settings sidebar); true when changed.
    pub fn nav(&mut self, r: R, labels: &[&str], row_h: f32, sel: &mut usize) -> bool {
        let mut changed = false;
        for (i, l) in labels.iter().enumerate() {
            let id = self.id();
            let rr = self.px((r.0, r.1 + row_h * i as f32, r.2, row_h));
            if self.press(id, &rr, false, false) == Act::Down && *sel != i {
                *sel = i;
                changed = true;
                self.st.focus = None;
                self.st.drop = None;
            }
            if self.c.is_some() {
                let k = self.k;
                let sk = self.sk;
                let hot = self.is_hot(id);
                let selected = *sel == i;
                let font = if selected { skin::font(Font::Bold) } else { self.font() };
                let c = self.c.as_deref_mut().unwrap();
                let (x, y, w, h) = (rr.left as f32, rr.top as f32 + k, rr.width() as f32, rr.height() as f32 - 2.0 * k);
                if selected {
                    c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(skin::mix(sk.dialog_bg, sk.accent, 0.3)), Some(skin::mix(sk.dialog_bg, sk.accent, 0.5)));
                } else if hot {
                    c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(skin::mix(sk.dialog_bg, sk.dialog_text, 0.07)), None);
                }
                let ink = if selected { rgb(0xF4, 0xF8, 0xF4) } else { skin::mix(sk.dialog_text, sk.dialog_bg, 0.15) };
                let mut tr = Rect::new(rr.left + (10.0 * k) as i32, rr.top, rr.right - (4.0 * k) as i32, rr.bottom);
                c.text(l, &mut tr, ink, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            }
        }
        changed
    }

    // ---------------------------------------------------------- combo ---

    /// A drop-down list; true when the selection changed.
    pub fn combo<S: AsRef<str>>(&mut self, r: R, items: &[S], sel: &mut usize) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let mut changed = false;
        if let Some((pid, i)) = self.st.pick {
            if pid == id {
                self.st.pick = None;
                if i != *sel && i < items.len() {
                    *sel = i;
                    changed = true;
                }
            }
        }
        let act = self.press(id, &rr, true, false);
        let open = act == Act::Down || (act == Act::Click && self.st.drop.is_none() && matches!(self.pass, Pass::Event(Event::KeyDown { .. })));
        if open && !items.is_empty() {
            self.open_drop(id, rr, items.iter().map(|s| s.as_ref().to_string()).collect(), *sel);
        }
        if self.is_focus(id) {
            if let Pass::Event(Event::KeyDown { vk: k, .. }) = self.pass {
                let n = items.len();
                let to = match *k {
                    vk::UP if *sel > 0 => Some(*sel - 1),
                    vk::DOWN if *sel + 1 < n => Some(*sel + 1),
                    vk::HOME if n > 0 => Some(0),
                    vk::END if n > 0 => Some(n - 1),
                    _ => None,
                };
                if let Some(t) = to {
                    *sel = t;
                    changed = true;
                }
            }
        }
        if self.c.is_some() {
            let k = self.k;
            let sk = self.sk;
            let (hot, focus, en) = (self.is_hot(id), self.is_focus(id), self.enabled);
            let ink = if en { sk.field_text } else { skin::mix(sk.field_text, sk.dialog_bg, 0.55) };
            let font = self.font();
            let text = items.get(*sel).map(|s| s.as_ref().to_string()).unwrap_or_default();
            let c = self.c.as_deref_mut().unwrap();
            let (x, y, w, h) = (rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32);
            let face = if hot { skin::mix(sk.field_bg, sk.dialog_text, 0.06) } else { sk.field_bg };
            c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(if en { face } else { skin::mix(sk.field_bg, sk.dialog_bg, 0.5) }), Some(if hot && en { skin::mix(field_edge(&sk), sk.accent, 0.5) } else { field_edge(&sk) }));
            let aw = 18.0 * k;
            let mut tr = Rect::new(rr.left + (8.0 * k) as i32, rr.top, rr.right - aw as i32, rr.bottom);
            c.text(&text, &mut tr, ink, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            // Chevron.
            let cx = x + w - aw / 2.0 - 2.0 * k;
            let cy = y + h / 2.0;
            let s = 3.5 * k;
            let col = if en { skin::mix(sk.field_text, sk.field_bg, 0.25) } else { skin::mix(sk.field_text, sk.dialog_bg, 0.6) };
            c.line(cx - s, cy - s / 2.0, cx, cy + s / 2.0, 1.4 * k, col);
            c.line(cx, cy + s / 2.0, cx + s, cy - s / 2.0, 1.4 * k, col);
            if focus {
                self.focus_ring(rr, 4.0 * k);
            }
        }
        changed
    }

    fn open_drop(&mut self, id: u32, field: Rect, items: Vec<String>, sel: usize) {
        let k = self.k;
        let row_h = (20.0 * k).round() as i32;
        let font = self.font();
        let widest = items.iter().map(|s| lime_ui::measure(s, font).0).max().unwrap_or(0) + (34.0 * k) as i32;
        let w = field.width().max(widest).min(self.st.size.0 - (8.0 * k) as i32);
        let n = items.len().min(14);
        let h = n as i32 * row_h + 2;
        let (ww, wh) = self.st.size;
        let mut top = field.bottom + (2.0 * k) as i32;
        if top + h > wh - 4 {
            top = (field.top - h - (2.0 * k) as i32).max(self.st.top + 2);
        }
        let h = h.min(wh - top - 4);
        let left = field.left.min(ww - w - 4).max(4);
        let start = sel.saturating_sub(n / 2).min(items.len().saturating_sub(n));
        self.st.drop = Some(Drop { id, r: Rect::xywh(left, top, w, h), items, sel, hover: Some(sel), top: start, row_h });
        self.st.dirty = true;
    }

    // --------------------------------------------------------- slider ---

    fn slider_impl(&mut self, r: R, min: i32, max: i32, v: &mut i32, vertical: bool) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let act = self.press(id, &rr, true, false);
        let k = self.k;
        let knob = 13.0 * k;
        let span = if vertical { rr.height() as f32 - knob } else { rr.width() as f32 - knob }.max(1.0);
        let range = (max - min).max(1);
        let old = *v;
        let at = |p: (i32, i32)| -> i32 {
            let f = if vertical { 1.0 - (p.1 as f32 - rr.top as f32 - knob / 2.0) / span } else { (p.0 as f32 - rr.left as f32 - knob / 2.0) / span };
            min + (f.clamp(0.0, 1.0) * range as f32).round() as i32
        };
        let dragging = self.st.active == Some(id);
        match self.pass {
            Pass::Event(Event::MouseDown { .. }) if act == Act::Down => {
                if let Some(p) = self.st.pointer {
                    *v = at(p);
                }
            }
            Pass::Event(Event::MouseMove { .. }) if dragging => {
                if let Some(p) = self.st.pointer {
                    *v = at(p);
                }
            }
            Pass::Event(Event::KeyDown { vk: key, .. }) if self.is_focus(id) => {
                let step = (range / 20).max(1);
                *v = match *key {
                    vk::LEFT | vk::DOWN => *v - 1,
                    vk::RIGHT | vk::UP => *v + 1,
                    vk::PRIOR => *v + step,
                    vk::NEXT => *v - step,
                    vk::HOME => min,
                    vk::END => max,
                    _ => *v,
                }
                .clamp(min, max);
            }
            Pass::Event(Event::Wheel { delta, .. }) if self.enabled && self.over(&rr) => {
                let d = delta.lines_y(20.0 * k);
                if d.abs() >= 0.5 {
                    *v = (*v + d.signum() as i32).clamp(min, max);
                }
            }
            _ => {}
        }
        if self.c.is_some() {
            let sk = self.sk;
            let (focus, en) = (self.is_focus(id), self.enabled);
            let f = (*v - min) as f32 / range as f32;
            let c = self.c.as_deref_mut().unwrap();
            let th = 5.0 * k;
            if vertical {
                // Bottom-up fill: draw the track, then the lit part.
                let x = (rr.left + rr.right) as f32 / 2.0 - th / 2.0;
                let y0 = rr.top as f32 + knob / 2.0;
                c.rrect(x, y0, th, span, th / 2.0, Fill::Solid(skin::mix(sk.field_bg, 0, 0.2)), Some(field_edge(&sk)));
                let ky = y0 + span * (1.0 - f);
                // The zero line for bipolar ranges.
                if min < 0 && max > 0 {
                    let zy = y0 + span * (max as f32 / range as f32);
                    c.rect(x - 3.0 * k, zy, th + 6.0 * k, k.max(1.0), Fill::Solid(skin::mix(sk.dialog_bg, sk.dialog_text, 0.3)));
                    let (a, b) = if ky < zy { (ky, zy) } else { (zy, ky) };
                    if en {
                        c.rrect(x, a, th, (b - a).max(1.0), th / 2.0, Fill::Solid(sk.accent), None);
                    }
                }
                let kc = if en { rgb(0xEE, 0xF0, 0xEE) } else { skin::mix(sk.dialog_text, sk.dialog_bg, 0.5) };
                c.rrect(x - knob / 2.0 + th / 2.0, ky - knob * 0.3, knob, knob * 0.6, 2.5 * k, Fill::Solid(kc), Some(skin::mix(kc, 0, 0.5)));
            } else {
                let x0 = rr.left as f32 + knob / 2.0;
                let y = (rr.top + rr.bottom) as f32 / 2.0 - th / 2.0;
                if en {
                    sk.track(c, x0, y, span, th, Some(f), knob);
                } else {
                    c.rrect(x0, y, span, th, th / 2.0, Fill::Solid(skin::mix(sk.field_bg, sk.dialog_bg, 0.5)), Some(field_edge(&sk)));
                    let kx = x0 + span * f;
                    c.ellipse(kx - knob / 2.0, y + th / 2.0 - knob / 2.0, knob, knob, Fill::Solid(skin::mix(sk.dialog_text, sk.dialog_bg, 0.55)), None);
                }
            }
            if focus {
                let g = 1.0 * k;
                self.focus_ring(Rect::new(rr.left + g as i32, rr.top + g as i32, rr.right - g as i32, rr.bottom - g as i32), 4.0 * k);
            }
        }
        *v != old
    }

    /// A horizontal slider over `min..=max`; true when moved.
    pub fn slider(&mut self, r: R, min: i32, max: i32, v: &mut i32) -> bool {
        self.slider_impl(r, min, max, v, false)
    }

    /// A vertical slider (EQ bands); top is `max`.
    pub fn vslider(&mut self, r: R, min: i32, max: i32, v: &mut i32) -> bool {
        self.slider_impl(r, min, max, v, true)
    }

    // ----------------------------------------------------------- edit ---

    /// A single-line text field; true when the text changed.
    pub fn edit(&mut self, r: R, te: &mut TextEdit) -> bool {
        self.edit_cue(r, te, "")
    }

    /// A text field showing `cue` (dimmed) while empty.
    pub fn edit_cue(&mut self, r: R, te: &mut TextEdit, cue: &str) -> bool {
        self.edit_field(r, te, cue, false)
    }

    /// A password field: bullets on screen, never copied to the clipboard.
    pub fn edit_password(&mut self, r: R, te: &mut TextEdit, cue: &str) -> bool {
        self.edit_field(r, te, cue, true)
    }

    fn edit_field(&mut self, r: R, te: &mut TextEdit, cue: &str, secret: bool) -> bool {
        let id = self.id();
        let rr = self.px(r);
        let k = self.k;
        let font = self.font();
        let pad = (6.0 * k) as i32;
        let inner = Rect::new(rr.left + pad, rr.top, rr.right - pad, rr.bottom);
        let mut changed = false;
        if self.st.select_all == Some(id) {
            self.st.select_all = None;
            te.select_all();
        }
        if self.enabled {
            self.st.order.push((id, true));
        }
        let focus = self.enabled && self.st.focus == Some(id);
        let over = self.over(&rr);
        if self.enabled {
            match self.pass {
                Pass::Event(Event::MouseMove { .. }) => {
                    if over {
                        self.st.hot = Some(id);
                        lime_ui::set_cursor(Cursor::Text);
                    }
                    if self.st.active == Some(id) {
                        if let Some((x, _)) = self.st.pointer {
                            te.click(x - inner.left, font, inner.width(), true);
                            self.st.dirty = true;
                        }
                    }
                }
                Pass::Event(Event::MouseDown { button: Button::Left, clicks, mods, .. }) if over => {
                    self.st.focus = Some(id);
                    self.st.focus_edit = true;
                    self.st.dirty = true;
                    if *clicks >= 2 || secret {
                        // Bullets don't line up with the text: a click in
                        // a password field selects it all.
                        te.select_all();
                    } else if let Some((x, _)) = self.st.pointer {
                        te.click(x - inner.left, font, inner.width(), mods.shift);
                        self.st.active = Some(id);
                    }
                }
                Pass::Event(e @ (Event::KeyDown { .. } | Event::Char(_))) if focus => {
                    // Clipboard keys (macOS sends them through the Edit menu).
                    let cmd_key = if let Event::KeyDown { vk: key, mods, .. } = e { if mods.cmd { Some(*key) } else { None } } else { None };
                    let cmd = match cmd_key {
                        Some(0x41) => Some(EditCmd::SelectAll),
                        Some(0x43) => Some(EditCmd::Copy),
                        Some(0x56) => Some(EditCmd::Paste),
                        Some(0x58) => Some(EditCmd::Cut),
                        _ => None,
                    };
                    if let Some(c) = cmd {
                        if !(secret && matches!(c, EditCmd::Copy | EditCmd::Cut)) {
                            changed = apply_edit(te, c);
                        }
                        self.st.key_used = true;
                    } else {
                        let out = te.handle(e);
                        match out {
                            Outcome::Changed => changed = true,
                            Outcome::Moved => self.st.dirty = true,
                            _ => {}
                        }
                        self.st.key_used = !matches!(e, Event::KeyDown { .. }) || out != Outcome::Ignored;
                    }
                }
                Pass::Edit(c) if focus && !(secret && matches!(c, EditCmd::Copy | EditCmd::Cut)) => changed = apply_edit(te, c),
                _ => {}
            }
        }
        if changed {
            self.st.dirty = true;
        }
        if self.c.is_some() {
            let sk = self.sk;
            let en = self.enabled;
            let c = self.c.as_deref_mut().unwrap();
            let (x, y, w, h) = (rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32);
            let bg = if en { sk.field_bg } else { skin::mix(sk.field_bg, sk.dialog_bg, 0.5) };
            let edge = if focus { skin::mix(field_edge(&sk), sk.accent, 0.7) } else { field_edge(&sk) };
            c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(bg), Some(edge));
            if te.text.is_empty() && !focus && !cue.is_empty() {
                let mut tr = inner;
                c.text(cue, &mut tr, skin::mix(sk.field_text, sk.field_bg, 0.55), font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            } else {
                let ink = if en { sk.field_text } else { skin::mix(sk.field_text, sk.dialog_bg, 0.5) };
                let shown = if secret { te.masked() } else { te.clone() };
                shown.paint(c, &inner, font, ink, skin::mix(sk.field_bg, sk.accent, 0.45), sk.accent, focus);
            }
        }
        changed
    }

    // ----------------------------------------------------------- list ---

    /// A scrolling list of `n` rows `row_h` high; `row(canvas, rect,
    /// index, selected)` paints one row.
    pub fn list(&mut self, r: R, n: usize, row_h: f32, ls: &mut ListState, mut row: impl FnMut(&mut Canvas, Rect, usize, bool)) -> ListResp {
        let id = self.id();
        let rr = self.px(r);
        let k = self.k;
        let rh = (row_h * k).round().max(1.0);
        let inner_h = (rr.height() - 2) as f32;
        let max_top = (n as f32 * rh - inner_h).max(0.0);
        ls.top = ls.top.clamp(0.0, max_top);
        let mut resp = ListResp::default();
        if self.enabled {
            self.st.order.push((id, false));
        }
        let over = self.over(&rr);
        let row_at = |y: i32, top: f32| -> Option<usize> {
            let i = ((y - rr.top - 1) as f32 + top) / rh;
            (i >= 0.0 && (i as usize) < n).then_some(i as usize)
        };
        if self.enabled {
            match self.pass {
                Pass::Event(Event::MouseMove { .. }) if over => self.st.hot = Some(id),
                Pass::Event(Event::MouseDown { button, clicks, x, y, .. }) if over => {
                    self.st.focus = Some(id);
                    self.st.focus_edit = false;
                    self.st.dirty = true;
                    if let Some(i) = row_at(*y, ls.top) {
                        if ls.sel != Some(i) {
                            ls.sel = Some(i);
                            resp.changed = true;
                        }
                        match button {
                            Button::Left => {
                                resp.clicked = Some((i, (*x - rr.left) as f32 / k));
                                if *clicks >= 2 {
                                    resp.activated = Some(i);
                                }
                            }
                            Button::Right => resp.context = Some((i, *x, *y)),
                            _ => {}
                        }
                    }
                }
                Pass::Event(Event::Wheel { delta, .. }) if over => {
                    let d = match delta {
                        lime_ui::Wheel::Lines(_, y) => -y * rh * 3.0,
                        lime_ui::Wheel::Pixels(_, y) => -y,
                    };
                    ls.top = (ls.top + d).clamp(0.0, max_top);
                    self.st.dirty = true;
                }
                Pass::Event(Event::KeyDown { vk: key, .. }) if self.st.focus == Some(id) && n > 0 => {
                    let page = (inner_h / rh).floor().max(1.0) as usize;
                    let cur = ls.sel;
                    let to = match *key {
                        vk::UP => Some(cur.map_or(0, |c| c.saturating_sub(1))),
                        vk::DOWN => Some(cur.map_or(0, |c| (c + 1).min(n - 1))),
                        vk::PRIOR => Some(cur.map_or(0, |c| c.saturating_sub(page))),
                        vk::NEXT => Some(cur.map_or(0, |c| (c + page).min(n - 1))),
                        vk::HOME => Some(0),
                        vk::END => Some(n - 1),
                        _ => None,
                    };
                    if let Some(t) = to {
                        if Some(t) != ls.sel {
                            ls.sel = Some(t);
                            resp.changed = true;
                        }
                        // Keep it in view.
                        let y0 = t as f32 * rh;
                        if y0 < ls.top {
                            ls.top = y0;
                        } else if y0 + rh > ls.top + inner_h {
                            ls.top = y0 + rh - inner_h;
                        }
                    }
                }
                _ => {}
            }
        }
        if self.c.is_some() {
            let sk = self.sk;
            let focus = self.is_focus(id);
            let c = self.c.as_deref_mut().unwrap();
            let (x, y, w, h) = (rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32);
            c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(sk.field_bg), Some(if focus { skin::mix(field_edge(&sk), sk.accent, 0.6) } else { field_edge(&sk) }));
            let clip = Rect::new(rr.left + 1, rr.top + 1, rr.right - 1, rr.bottom - 1);
            c.clip_rect(&clip);
            let first = (ls.top / rh).floor() as usize;
            let mut i = first;
            while i < n {
                let ry = clip.top as f32 + i as f32 * rh - ls.top;
                if ry > clip.bottom as f32 {
                    break;
                }
                let row_r = Rect::new(clip.left, ry.round() as i32, clip.right, (ry + rh).round() as i32);
                let sel = ls.sel == Some(i);
                if sel {
                    c.fill(&row_r, skin::mix(sk.field_bg, sk.accent, if focus { 0.38 } else { 0.22 }));
                }
                row(c, row_r, i, sel);
                i += 1;
            }
            c.unclip();
            c.clip_rect(&clip);
            if max_top > 0.0 {
                // A thin overlay scroll bar.
                let track = inner_h;
                let th = (track * inner_h / (n as f32 * rh)).max(16.0 * k);
                let ty = clip.top as f32 + (track - th) * (ls.top / max_top);
                c.rrect_a(clip.right as f32 - 6.0 * k, ty, 4.0 * k, th, 2.0 * k, Fill::A(wa(70)), None);
            }
            c.unclip();
        }
        resp
    }

    /// Read-only wrapped text in a field that scrolls with the wheel.
    pub fn text_view(&mut self, r: R, text: &str, tv: &mut TextView) {
        let rr = self.px(r);
        let k = self.k;
        let pad = (8.0 * k) as i32;
        let inner = Rect::new(rr.left + pad, rr.top + pad / 2, rr.right - pad - (6.0 * k) as i32, rr.bottom - pad / 2);
        let font = self.font();
        let view_h = inner.height() as f32;
        let max_top = |tv: &TextView| tv.measured.map_or(0.0, |m| (m.1 - view_h).max(0.0));
        if let Pass::Event(Event::Wheel { delta, .. }) = self.pass {
            if self.over(&rr) {
                let d = match delta {
                    lime_ui::Wheel::Lines(_, y) => -y * lime_ui::line_height(font) as f32 * 3.0,
                    lime_ui::Wheel::Pixels(_, y) => -y,
                };
                tv.top = (tv.top + d).clamp(0.0, max_top(tv));
                self.st.dirty = true;
            }
        }
        if self.c.is_none() {
            return;
        }
        let sk = self.sk;
        let c = self.c.as_deref_mut().unwrap();
        c.rrect(rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32, 4.0 * k, Fill::Solid(sk.field_bg), Some(field_edge(&sk)));
        // Measure once per text (and width).
        if tv.measured.is_none_or(|m| m.0 != text.len() || m.2 != inner.width()) {
            let mut m = Rect::new(0, 0, inner.width(), 0);
            c.text(text, &mut m, sk.field_text, font, dt::WORDBREAK | dt::CALCRECT | dt::NOPREFIX);
            tv.measured = Some((text.len(), m.height() as f32, inner.width()));
        }
        tv.top = tv.top.clamp(0.0, max_top(tv));
        let h = tv.measured.map_or(0.0, |m| m.1);
        c.clip_rect(&inner);
        let mut t = Rect::new(inner.left, inner.top - tv.top as i32, inner.right, inner.top - tv.top as i32 + h as i32 + 4);
        c.text(text, &mut t, sk.field_text, font, dt::WORDBREAK | dt::NOPREFIX);
        c.unclip();
        if h > view_h {
            let th = (view_h * view_h / h).max(16.0 * k);
            let ty = inner.top as f32 + (view_h - th) * (tv.top / (h - view_h));
            c.rrect_a(rr.right as f32 - 7.0 * k, ty, 4.0 * k, th, 2.0 * k, Fill::A(wa(70)), None);
        }
    }

    // -------------------------------------------------------- display ---

    /// A progress bar (`frac` 0..1; None = busy, a moving stripe).
    pub fn progress(&mut self, r: R, frac: Option<f32>) {
        let rr = self.px(r);
        let k = self.k;
        let sk = self.sk;
        if let Some(c) = self.c.as_deref_mut() {
            let (x, y, w, h) = (rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32);
            match frac {
                Some(f) => sk.track(c, x, y, w, h, Some(f), 0.0),
                None => {
                    sk.track(c, x, y, w, h, None, 0.0);
                    let t = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0) % 1600) as f32 / 1600.0;
                    let sw = w * 0.25;
                    let sx = x - sw + (w + sw) * t;
                    c.clip_rrect(x, y, w, h, h / 2.0);
                    c.rrect(sx, y, sw, h, h / 2.0, Fill::Solid(sk.accent), None);
                    c.unclip();
                    let _ = k;
                }
            }
        }
    }

    /// Raw mouse input over `r` for custom controls: (event, x, y in
    /// logical units relative to `r`).
    pub fn mouse(&mut self, r: R) -> Option<(&'a Event, f32, f32)> {
        if !self.enabled {
            return None;
        }
        let rr = self.px(r);
        let Pass::Event(e) = self.pass else { return None };
        let (x, y) = self.st.pointer?;
        let inside = rr.contains(x, y);
        let k = self.k;
        let local = ((x - rr.left) as f32 / k, (y - rr.top) as f32 / k);
        match e {
            Event::MouseDown { .. } | Event::Wheel { .. } if inside => Some((e, local.0, local.1)),
            Event::MouseMove { .. } | Event::MouseUp { .. } => Some((e, local.0, local.1)),
            _ => None,
        }
    }
}

/// A check / radio box face.
#[allow(clippy::too_many_arguments)]
fn paint_box(c: &mut Canvas, sk: &Skin, x: f32, y: f32, b: f32, rad: f32, on: bool, hot: bool, en: bool) {
    if on && en {
        c.rrect(x, y, b, b, rad, Fill::Vertical(skin::mix(sk.accent, sk.accent_hi, 0.4), sk.accent), Some(skin::mix(sk.accent, 0, 0.35)));
    } else {
        let bg = if !en {
            skin::mix(sk.field_bg, sk.dialog_bg, 0.5)
        } else if hot {
            skin::mix(sk.field_bg, sk.dialog_text, 0.08)
        } else {
            sk.field_bg
        };
        let edge = if hot && en { skin::mix(field_edge(sk), sk.accent, 0.6) } else { field_edge(sk) };
        c.rrect(x, y, b, b, rad, Fill::Solid(bg), Some(edge));
    }
}

/// An Edit menu command on a text field; true when the text changed.
pub(crate) fn apply_edit(te: &mut TextEdit, cmd: EditCmd) -> bool {
    match cmd {
        EditCmd::Cut => te.cut().map(|t| lime_ui::sys::set_clipboard_text(&t)).is_some(),
        EditCmd::Copy => {
            let t = te.selected_text().to_string();
            if !t.is_empty() {
                lime_ui::sys::set_clipboard_text(&t);
            }
            false
        }
        EditCmd::Paste => match lime_ui::sys::clipboard_text() {
            Some(t) => {
                te.insert(t.lines().next().unwrap_or_default());
                true
            }
            None => false,
        },
        EditCmd::SelectAll => {
            te.select_all();
            false
        }
    }
}

/// Tab / Shift+Tab: the next control in order takes the focus.
pub(crate) fn tab(st: &mut St, back: bool) {
    st.dirty = true;
    let n = st.order.len();
    if n == 0 {
        return;
    }
    let cur = st.focus.and_then(|f| st.order.iter().position(|o| o.0 == f));
    let i = match (cur, back) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(c), false) => (c + 1) % n,
        (Some(c), true) => (c + n - 1) % n,
    };
    let (id, edit) = st.order[i];
    st.focus = Some(id);
    st.focus_edit = edit;
    if edit {
        st.select_all = Some(id);
    }
}

/// Input while a drop-down list is open (it takes all of it): None when no
/// list is open, Some(true) when an item was picked.
pub(crate) fn drop_event(st: &mut St, e: &Event) -> Option<bool> {
    let d = st.drop.as_mut()?;
    let mut pick = None;
    let mut close = false;
    match e {
        Event::MouseMove { x, y, .. } => {
            let h = d.row_at(*x, *y);
            if h.is_some() && h != d.hover {
                d.hover = h;
                st.dirty = true;
            }
        }
        Event::MouseDown { x, y, .. } => {
            match d.row_at(*x, *y) {
                Some(i) => pick = Some(i),
                None => close = true,
            }
            st.active = None;
        }
        Event::MouseUp { .. } => {
            st.active = None;
            lime_ui::release_capture();
        }
        Event::Wheel { delta, .. } => {
            let rows = delta.lines_y(d.row_h as f32);
            let vis = d.visible_rows();
            let max_top = d.items.len().saturating_sub(vis);
            let t = (d.top as f32 - rows.round()).clamp(0.0, max_top as f32);
            d.top = t as usize;
            st.dirty = true;
        }
        Event::KeyDown { vk: k, .. } => match *k {
            vk::UP | vk::DOWN => {
                let n = d.items.len();
                let h = d.hover.unwrap_or(d.sel);
                let h = if *k == vk::UP { h.saturating_sub(1) } else { (h + 1).min(n.saturating_sub(1)) };
                d.hover = Some(h);
                let vis = d.visible_rows();
                if h < d.top {
                    d.top = h;
                } else if h >= d.top + vis {
                    d.top = h + 1 - vis;
                }
                st.dirty = true;
            }
            vk::RETURN | vk::SPACE => pick = d.hover,
            vk::ESCAPE | vk::TAB => close = true,
            _ => {}
        },
        Event::CaptureLost => st.active = None,
        _ => {}
    }
    if let Some(i) = pick {
        st.pick = Some((d.id, i));
        close = true;
    }
    if close {
        st.drop = None;
        st.dirty = true;
    }
    Some(pick.is_some())
}

/// Draw the open drop-down list over everything.
pub(crate) fn paint_drop(c: &mut Canvas, st: &St, sk: &Skin) {
    let Some(d) = &st.drop else { return };
    let k = lime_ui::px(1.0).max(1) as f32;
    let r = d.r;
    let (x, y, w, h) = (r.left as f32, r.top as f32, r.width() as f32, r.height() as f32);
    c.rrect_a(x - 2.0 * k, y + 1.0 * k, w + 4.0 * k, h + 4.0 * k, 6.0 * k, Fill::A(lime_ui::ka(70)), None);
    c.rrect(x, y, w, h, 5.0 * k, Fill::Solid(sk.popup_bg), Some(skin::mix(sk.popup_bg, sk.popup_text, 0.2)));
    let font = skin::font(Font::Normal);
    c.clip_rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, 4.0 * k);
    let vis = d.visible_rows();
    for (row, i) in (d.top..d.items.len()).take(vis + 1).enumerate() {
        let ry = r.top + 1 + row as i32 * d.row_h;
        let rr = Rect::new(r.left + 1, ry, r.right - 1, ry + d.row_h);
        let hot = d.hover == Some(i);
        if hot {
            c.rrect(rr.left as f32 + 3.0 * k, rr.top as f32 + k, rr.width() as f32 - 6.0 * k, rr.height() as f32 - 2.0 * k, 3.0 * k, Fill::Solid(skin::mix(sk.popup_bg, sk.accent, 0.45)), None);
        }
        if i == d.sel {
            // A tick before the current item.
            let cx = rr.left as f32 + 11.0 * k;
            let cy = (rr.top + rr.bottom) as f32 / 2.0;
            let col = if hot { rgb(0xFF, 0xFF, 0xFF) } else { sk.accent };
            c.line(cx - 3.5 * k, cy, cx - 1.0 * k, cy + 2.5 * k, 1.5 * k, col);
            c.line(cx - 1.0 * k, cy + 2.5 * k, cx + 4.0 * k, cy - 3.0 * k, 1.5 * k, col);
        }
        let mut tr = Rect::new(rr.left + (22.0 * k) as i32, rr.top, rr.right - (6.0 * k) as i32, rr.bottom);
        let ink = if hot { rgb(0xFF, 0xFF, 0xFF) } else { sk.popup_text };
        c.text(&d.items[i], &mut tr, ink, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
    }
    c.unclip();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_and_splits() {
        let mut c = Col::new(10.0, 20.0, 300.0);
        assert_eq!(c.row(22.0), (10.0, 20.0, 300.0, 22.0));
        assert_eq!(c.row(10.0).1, 48.0);
        let (a, b) = split((0.0, 0.0, 100.0, 20.0), 30.0, 10.0);
        assert_eq!((a.2, b.0, b.2), (30.0, 40.0, 60.0));
        let (a, b) = split_right((0.0, 0.0, 100.0, 20.0), 30.0, 10.0);
        assert_eq!((a.2, b.0, b.2), (60.0, 70.0, 30.0));
    }

    #[test]
    fn tab_cycles_and_selects_fields() {
        let mut st = St { order: vec![(1, false), (2, true), (3, false)], ..Default::default() };
        tab(&mut st, false);
        assert_eq!(st.focus, Some(1));
        tab(&mut st, false);
        assert_eq!((st.focus, st.focus_edit, st.select_all), (Some(2), true, Some(2)));
        tab(&mut st, false);
        tab(&mut st, false);
        assert_eq!(st.focus, Some(1), "wraps");
        tab(&mut st, true);
        assert_eq!(st.focus, Some(3), "back wraps");
    }

    #[test]
    fn drop_list_picks_and_closes() {
        let items: Vec<String> = (0..30).map(|i| format!("item {i}")).collect();
        let mut st = St { drop: Some(Drop { id: 7, r: Rect::xywh(0, 0, 100, 202), items, sel: 3, hover: Some(3), top: 0, row_h: 20 }), ..Default::default() };
        // Down twice, Return picks item 5.
        for _ in 0..2 {
            assert_eq!(drop_event(&mut st, &Event::KeyDown { vk: vk::DOWN, mods: Default::default(), repeat: false }), Some(false));
        }
        assert_eq!(drop_event(&mut st, &Event::KeyDown { vk: vk::RETURN, mods: Default::default(), repeat: false }), Some(true));
        assert_eq!(st.pick, Some((7, 5)));
        assert!(st.drop.is_none());
        assert_eq!(drop_event(&mut st, &Event::MouseLeave), None, "closed: not consumed");
        // A click outside closes without a pick.
        st.pick = None;
        st.drop = Some(Drop { id: 7, r: Rect::xywh(0, 0, 100, 42), items: vec!["a".into(), "b".into()], sel: 0, hover: None, top: 0, row_h: 20 });
        assert_eq!(drop_event(&mut st, &Event::MouseDown { button: Button::Left, x: 300, y: 5, clicks: 1, mods: Default::default() }), Some(false));
        assert!(st.drop.is_none() && st.pick.is_none());
        // A click on the second row picks it.
        st.drop = Some(Drop { id: 9, r: Rect::xywh(0, 0, 100, 42), items: vec!["a".into(), "b".into()], sel: 0, hover: None, top: 0, row_h: 20 });
        assert_eq!(drop_event(&mut st, &Event::MouseDown { button: Button::Left, x: 10, y: 30, clicks: 1, mods: Default::default() }), Some(true));
        assert_eq!(st.pick, Some((9, 1)));
    }
}
