//! Lime's popup menus (context menus, the column chooser, the menu row on
//! Linux), drawn inside the window in the skin's dark menu style (the
//! Win32 build's owner-drawn menus, `dark.rs`).
//!
//! One transparent layer panel covers the window while a menu is open: it
//! draws every open level (submenus cascade) and takes all input, so a
//! click anywhere else just closes the menu. Menus stay inside the window
//! (shifted to fit), the same on every system.

use crate::skin::{self, Font};
use lime_ui::{dt, ka, px, vk, Button, Canvas, Event, Fill, Panel, PanelId, Rect};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// A menu item.
#[derive(Clone, Default)]
pub struct Item {
    pub label: String,
    /// Shortcut shown at the right ("⌘C").
    pub accel: String,
    pub enabled: bool,
    pub checked: bool,
    /// Checked items show a dot instead of a tick.
    pub radio: bool,
    pub sep: bool,
    pub sub: Vec<Item>,
    pub action: Option<Rc<dyn Fn()>>,
}

impl Item {
    pub fn new(label: impl Into<String>, action: impl Fn() + 'static) -> Item {
        Item { label: label.into(), enabled: true, action: Some(Rc::new(action)), ..Default::default() }
    }

    pub fn sep() -> Item {
        Item { sep: true, ..Default::default() }
    }

    pub fn sub(label: impl Into<String>, items: Vec<Item>) -> Item {
        let enabled = items.iter().any(|i| !i.sep);
        Item { label: label.into(), enabled, sub: items, ..Default::default() }
    }

    /// A label that does nothing (a heading, a playlist folder).
    pub fn label(label: impl Into<String>) -> Item {
        Item { label: label.into(), enabled: false, ..Default::default() }
    }

    pub fn accel(mut self, a: impl Into<String>) -> Item {
        self.accel = a.into();
        self
    }

    pub fn checked(mut self, on: bool) -> Item {
        self.checked = on;
        self
    }

    pub fn radio(mut self, on: bool) -> Item {
        self.radio = true;
        self.checked = on;
        self
    }

    pub fn enabled(mut self, on: bool) -> Item {
        self.enabled = on;
        self
    }

    fn selectable(&self) -> bool {
        self.enabled && !self.sep
    }
}

/// The platform's way of writing a Cmd/Ctrl shortcut ("⌘C" / "Ctrl+C").
pub fn cmd_key(k: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("\u{2318}{k}")
    } else {
        format!("Ctrl+{k}")
    }
}

struct Level {
    items: Vec<Item>,
    rect: Rect,
    hot: Option<usize>,
}

struct State {
    layer: Option<PanelId>,
    levels: Vec<Level>,
    prev_focus: Option<PanelId>,
    /// An item may run on mouse-up (after the pointer moved or a press in
    /// the menu): the release of the right button that opened a context
    /// menu does not pick its first item.
    armed: bool,
    opened: Instant,
    on_close: Option<Box<dyn FnOnce()>>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State { layer: None, levels: Vec::new(), prev_focus: None, armed: false, opened: Instant::now(), on_close: None });
}

fn item_h(it: &Item) -> i32 {
    if it.sep {
        px(7.0)
    } else {
        px(22.0)
    }
}

fn pad() -> i32 {
    px(4.0)
}

fn level_size(items: &[Item]) -> (i32, i32) {
    let font = skin::font(Font::Normal);
    let mut w = px(150.0);
    for it in items.iter().filter(|i| !i.sep) {
        let lw = lime_ui::measure(&it.label, font).0;
        let aw = if it.accel.is_empty() { 0 } else { lime_ui::measure(&it.accel, font).0 + px(24.0) };
        w = w.max(px(28.0) + lw + aw + px(24.0));
    }
    let h: i32 = items.iter().map(item_h).sum::<i32>() + pad() * 2;
    (w, h)
}

/// Where a level of `size` goes: at (x, y), or flipped / shifted to stay
/// inside the window.
fn place(x: i32, y: i32, (w, h): (i32, i32), win: (i32, i32), flip_x: Option<i32>) -> Rect {
    let (ww, wh) = win;
    let mut left = x;
    if left + w > ww {
        left = flip_x.map_or(ww - w, |fx| fx - w);
    }
    let mut top = y;
    if top + h > wh {
        top = (wh - h).max(0);
    }
    Rect::xywh(left.max(0), top.max(0), w, h)
}

fn item_rects(l: &Level) -> Vec<Rect> {
    let mut y = l.rect.top + pad();
    l.items
        .iter()
        .map(|it| {
            let h = item_h(it);
            let r = Rect::new(l.rect.left, y, l.rect.right, y + h);
            y += h;
            r
        })
        .collect()
}

fn window_size() -> (i32, i32) {
    crate::ui::window_size()
}

/// Register the layer panel (the topmost panel of the main window).
pub fn set_layer(id: PanelId) {
    ST.with(|s| s.borrow_mut().layer = Some(id));
    lime_ui::show(id, false);
}

/// Open a menu at (x, y) in window pixels.
pub fn popup(x: i32, y: i32, items: Vec<Item>) {
    popup_then(x, y, items, None);
}

/// `popup`, running `on_close` when the menu goes away (picked or not).
pub fn popup_then(x: i32, y: i32, items: Vec<Item>, on_close: Option<Box<dyn FnOnce()>>) {
    if items.is_empty() {
        return;
    }
    let win = window_size();
    let rect = place(x, y, level_size(&items), win, None);
    let layer = ST.with(|s| {
        let mut s = s.borrow_mut();
        let prev = lime_ui::focus().filter(|f| Some(*f) != s.layer);
        s.prev_focus = prev;
        s.levels = vec![Level { items, rect, hot: None }];
        s.armed = false;
        s.opened = Instant::now();
        s.on_close = on_close;
        s.layer
    });
    let Some(layer) = layer else { return };
    lime_ui::set_rect(layer, Rect::xywh(0, 0, win.0, win.1));
    lime_ui::show(layer, true);
    lime_ui::set_focus(layer);
    lime_ui::invalidate(layer);
}

/// Debug: hover the first-level item labelled `label` (opens its submenu).
pub fn hover(label: &str) {
    let layer = ST.with(|s| {
        let mut s = s.borrow_mut();
        let i = s.levels.first().and_then(|l| l.items.iter().position(|i| i.label == label));
        if i.is_some() {
            set_hot(&mut s, 0, i);
        }
        s.layer
    });
    if let Some(l) = layer {
        lime_ui::invalidate(l);
    }
}

pub fn is_open() -> bool {
    ST.with(|s| !s.borrow().levels.is_empty())
}

/// Close every level; returns the focus to where it was.
pub fn close() {
    let (layer, prev, cb) = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.levels.clear();
        (s.layer, s.prev_focus.take(), s.on_close.take())
    });
    if let Some(l) = layer {
        lime_ui::show(l, false);
    }
    if let Some(p) = prev {
        lime_ui::set_focus(p);
    }
    if let Some(cb) = cb {
        cb();
    }
}

/// Keep the layer covering the window (on resize while open).
pub fn relayout(w: i32, h: i32) {
    if let Some(l) = ST.with(|s| s.borrow().layer) {
        lime_ui::set_rect(l, Rect::xywh(0, 0, w, h));
    }
}

/// (level, item) under (x, y).
fn hit(s: &State, x: i32, y: i32) -> Option<(usize, Option<usize>)> {
    for (li, l) in s.levels.iter().enumerate().rev() {
        if l.rect.contains(x, y) {
            let i = item_rects(l).iter().position(|r| r.contains(x, y));
            return Some((li, i));
        }
    }
    None
}

/// Make item `i` of level `li` hot, opening its submenu (and closing
/// deeper levels that are not its own).
fn set_hot(s: &mut State, li: usize, i: Option<usize>) {
    s.levels.truncate(li + 1);
    let i = i.filter(|i| s.levels[li].items[*i].selectable());
    s.levels[li].hot = i;
    if let Some(i) = i {
        let l = &s.levels[li];
        if !l.items[i].sub.is_empty() {
            let r = item_rects(l)[i];
            let items = l.items[i].sub.clone();
            let size = level_size(&items);
            let rect = place(l.rect.right - px(4.0), r.top - pad(), size, window_size(), Some(l.rect.left + px(4.0)));
            s.levels.push(Level { items, rect, hot: None });
        }
    }
}

fn step(s: &mut State, d: i32) {
    let Some(li) = s.levels.len().checked_sub(1) else { return };
    let n = s.levels[li].items.len() as i32;
    if n == 0 || !s.levels[li].items.iter().any(Item::selectable) {
        return;
    }
    let mut i = s.levels[li].hot.map_or(if d > 0 { -1 } else { n }, |h| h as i32);
    loop {
        i = (i + d).rem_euclid(n);
        if s.levels[li].items[i as usize].selectable() {
            break;
        }
    }
    s.levels[li].hot = Some(i as usize);
}

pub struct Layer;

impl Panel for Layer {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let font = skin::font(Font::Normal);
        let k = px(1.0) as f32;
        ST.with(|s| {
            let s = s.borrow();
            for l in &s.levels {
                let r = l.rect;
                let (x, y, w, h) = (r.left as f32, r.top as f32, r.width() as f32, r.height() as f32);
                if !sk.flat {
                    // Soft drop shadow.
                    c.rrect_a(x - 2.0 * k, y, w + 4.0 * k, h + 5.0 * k, 6.0 * k, Fill::A(ka(70)), None);
                }
                c.rrect(x, y, w, h, 4.0 * k, Fill::Solid(sk.popup_bg), Some(sk.popup_sep));
                for (i, (it, ir)) in l.items.iter().zip(item_rects(l)).enumerate() {
                    if it.sep {
                        let yy = (ir.top + ir.bottom) / 2;
                        c.fill(&Rect::new(ir.left + px(6.0), yy, ir.right - px(6.0), yy + 1), sk.popup_sep);
                        continue;
                    }
                    let hot = l.hot == Some(i) && it.enabled;
                    if hot {
                        sk.menu_hot(c, (ir.left + px(3.0)) as f32, ir.top as f32 + 1.0, (ir.width() - px(6.0)) as f32, ir.height() as f32 - 2.0, false);
                    }
                    let ink = if !it.enabled {
                        sk.popup_dim
                    } else if hot {
                        sk.menu_hot_text
                    } else {
                        sk.popup_text
                    };
                    if it.checked {
                        let (cx, cy) = ((ir.left + px(14.0)) as f32, ((ir.top + ir.bottom) / 2) as f32);
                        let col = if hot { lime_ui::argb(sk.menu_hot_text) } else { lime_ui::argb(sk.accent) };
                        if it.radio {
                            if !sk.flat {
                                c.ellipse_a(cx - 6.0 * k, cy - 6.0 * k, 12.0 * k, 12.0 * k, Fill::Radial(lime_ui::ca(sk.accent, 90), lime_ui::ca(sk.accent, 0)), None);
                            }
                            c.ellipse_a(cx - 3.0 * k, cy - 3.0 * k, 6.0 * k, 6.0 * k, Fill::A(col), None);
                        } else {
                            c.line_a(cx - 4.0 * k, cy, cx - 1.2 * k, cy + 3.0 * k, 1.8 * k, col);
                            c.line_a(cx - 1.2 * k, cy + 3.0 * k, cx + 4.5 * k, cy - 3.5 * k, 1.8 * k, col);
                        }
                    }
                    let flags = dt::LEFT | dt::SINGLELINE | dt::VCENTER | dt::END_ELLIPSIS | dt::NOPREFIX;
                    if hot && !sk.flat {
                        let mut sr = Rect::new(ir.left + px(28.0), ir.top + 1, ir.right - px(20.0), ir.bottom + 1);
                        c.text(&it.label, &mut sr, sk.sel_shadow, font, flags);
                    }
                    let mut tr = Rect::new(ir.left + px(28.0), ir.top, ir.right - px(20.0), ir.bottom);
                    c.text(&it.label, &mut tr, ink, font, flags);
                    if !it.accel.is_empty() {
                        let mut ar = Rect::new(ir.left, ir.top, ir.right - px(18.0), ir.bottom);
                        c.text(&it.accel, &mut ar, if hot { ink } else { sk.popup_dim }, font, dt::RIGHT | dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
                    }
                    if !it.sub.is_empty() {
                        let (cx, cy) = ((ir.right - px(11.0)) as f32, ((ir.top + ir.bottom) / 2) as f32);
                        c.poly(&[(cx - 2.0 * k, cy - 4.0 * k), (cx + 2.5 * k, cy), (cx - 2.0 * k, cy + 4.0 * k)], ink);
                    }
                }
            }
        });
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        // Decide under the borrow, act after it.
        enum Do {
            Nothing,
            Close,
            Run(Rc<dyn Fn()>),
        }
        let act = ST.with(|s| {
            let mut s = s.borrow_mut();
            if s.levels.is_empty() {
                return Do::Nothing;
            }
            let pick = |s: &State| -> Do {
                let l = s.levels.last().unwrap();
                match l.hot.map(|h| &l.items[h]) {
                    Some(it) if it.selectable() && it.sub.is_empty() => it.action.clone().map_or(Do::Close, Do::Run),
                    _ => Do::Nothing,
                }
            };
            match *e {
                Event::MouseMove { x, y, .. } => {
                    match hit(&s, x, y) {
                        Some((li, Some(i))) => {
                            s.armed = true;
                            if s.levels[li].hot != Some(i) {
                                set_hot(&mut s, li, Some(i));
                            } else {
                                // Back on the open item: keep only its own submenu.
                                let keep = li + 1 + usize::from(!s.levels[li].items[i].sub.is_empty());
                                s.levels.truncate(keep);
                            }
                        }
                        Some((li, None)) if li + 1 == s.levels.len() => s.levels[li].hot = None,
                        Some(_) => {}
                        None => {
                            if let Some(l) = s.levels.last_mut() {
                                l.hot = None;
                            }
                        }
                    }
                    Do::Nothing
                }
                Event::MouseDown { x, y, .. } => match hit(&s, x, y) {
                    None => Do::Close,
                    Some((li, i)) => {
                        s.armed = true;
                        set_hot(&mut s, li, i);
                        Do::Nothing
                    }
                },
                Event::MouseUp { button, x, y, .. } => {
                    // The press that opened a context menu releases here too.
                    let early = s.opened.elapsed() < Duration::from_millis(250) && button == Button::Right;
                    match hit(&s, x, y) {
                        Some((li, Some(i))) if s.armed && !early => {
                            set_hot(&mut s, li, Some(i));
                            pick(&s)
                        }
                        _ => Do::Nothing,
                    }
                }
                Event::KeyDown { vk: k, .. } => match k {
                    vk::DOWN => {
                        step(&mut s, 1);
                        Do::Nothing
                    }
                    vk::UP => {
                        step(&mut s, -1);
                        Do::Nothing
                    }
                    vk::RIGHT => {
                        let li = s.levels.len() - 1;
                        let hot = s.levels[li].hot;
                        if hot.is_some_and(|h| !s.levels[li].items[h].sub.is_empty()) {
                            set_hot(&mut s, li, hot);
                            step(&mut s, 1);
                        }
                        Do::Nothing
                    }
                    vk::LEFT => {
                        if s.levels.len() > 1 {
                            s.levels.pop();
                        }
                        Do::Nothing
                    }
                    vk::RETURN | vk::SPACE => {
                        let li = s.levels.len() - 1;
                        match s.levels[li].hot {
                            Some(h) if !s.levels[li].items[h].sub.is_empty() => {
                                set_hot(&mut s, li, Some(h));
                                step(&mut s, 1);
                                Do::Nothing
                            }
                            _ => pick(&s),
                        }
                    }
                    vk::ESCAPE => {
                        if s.levels.len() > 1 {
                            s.levels.pop();
                            Do::Nothing
                        } else {
                            Do::Close
                        }
                    }
                    _ => Do::Nothing,
                },
                Event::Activate(false) => Do::Close,
                _ => Do::Nothing,
            }
        });
        match act {
            Do::Nothing => lime_ui::invalidate(id),
            Do::Close => close(),
            Do::Run(f) => {
                close();
                f();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_stay_inside_the_window() {
        // Fits: where asked.
        assert_eq!(place(10, 20, (100, 50), (800, 600), None), Rect::xywh(10, 20, 100, 50));
        // Too far right: shifted in (context menu) or flipped left of the parent (submenu).
        assert_eq!(place(760, 20, (100, 50), (800, 600), None).left, 700);
        assert_eq!(place(760, 20, (100, 50), (800, 600), Some(600)).left, 500);
        // Too low: moved up.
        assert_eq!(place(10, 580, (100, 50), (800, 600), None).top, 550);
        // Bigger than the window: pinned at the top-left.
        assert_eq!(place(10, 10, (1000, 900), (800, 600), None), Rect::xywh(0, 0, 1000, 900));
    }

    #[test]
    fn keyboard_skips_separators_and_disabled_items() {
        let mut s = State { layer: None, levels: Vec::new(), prev_focus: None, armed: false, opened: Instant::now(), on_close: None };
        let items = vec![Item::new("A", || {}), Item::sep(), Item::label("heading"), Item::new("B", || {})];
        s.levels.push(Level { items, rect: Rect::xywh(0, 0, 100, 100), hot: None });
        step(&mut s, 1);
        assert_eq!(s.levels[0].hot, Some(0));
        step(&mut s, 1);
        assert_eq!(s.levels[0].hot, Some(3), "separator and label skipped");
        step(&mut s, 1);
        assert_eq!(s.levels[0].hot, Some(0), "wraps around");
        step(&mut s, -1);
        assert_eq!(s.levels[0].hot, Some(3));
    }
}
