//! The main window's chrome: the backdrop (glossy bands and the search
//! pill, one panel under everything), the transport buttons, the volume
//! slider, the search field and the status bar.
//!
//! With GPU compositing the panels on top are transparent and blend over
//! the backdrop, so none of them repaints the background behind itself
//! (the Win32 build's `chrome_behind`).

use crate::app;
use crate::edit::{Outcome, TextEdit};
use crate::skin::{self, BtnState, Font, Glyph};
use crate::ui;
use lime_ui::{argb, ca, dt, px, vk, Button, Canvas, Cursor, Event, Fill, Panel, PanelId, Rect};

/// Chrome text with the skin's emboss under it.
pub fn chrome_text(c: &mut Canvas, s: &str, r: &mut Rect, color: u32, font: lime_ui::FontId, flags: u32) {
    let sk = skin::cur();
    if let Some(e) = sk.chrome_emboss {
        let mut sr = r.offset(0, 1);
        c.text_a(s, &mut sr, e, font, flags);
    }
    c.text(s, r, color, font, flags);
}

// ------------------------------------------------------------- backdrop ---

pub struct Backdrop;

impl Panel for Backdrop {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let (w, h) = (c.width(), c.height());
        sk.backdrop(c, 0, 0, w, h);
        // Search field with a magnifier.
        let p = ui::search_pill(w);
        let (x, y, w_, h_) = (p.left as f32, p.top as f32, p.width() as f32, p.height() as f32);
        sk.search_field(c, x, y, w_, h_);
        let k = px(1.0) as f32;
        let (cx, cy, rad) = (x + 13.0 * k, y + h_ / 2.0 - 1.0 * k, 4.0 * k);
        c.ring(cx - rad, cy - rad, rad * 2.0, rad * 2.0, 1.6 * k, sk.search_icon);
        let d = rad * 0.72;
        c.line(cx + d, cy + d, cx + d + rad * 0.9, cy + d + rad * 0.9, 2.0 * k, sk.search_icon);
    }
}

// ------------------------------------------------------------ transport ---

/// Room around round transport buttons for bezels, shadows and glows.
pub fn glow() -> i32 {
    px(skin::cur().btn_margin)
}

fn btn_gap() -> i32 {
    px(9.0)
}

/// Three round buttons: previous, play/pause (larger), next, with a margin
/// of `glow()` around them.
pub fn transport_width(h: i32) -> i32 {
    let m = glow();
    let big = h - m * 2;
    let small = big * 3 / 4;
    m * 2 + small * 2 + big + btn_gap() * 2
}

fn transport_rects(r: &Rect) -> [Rect; 3] {
    let m = glow();
    let big = r.height() - m * 2;
    let small = big * 3 / 4;
    let gap = btn_gap();
    let (x0, top) = (r.left + m, r.top + m);
    let ys = top + (big - small) / 2;
    [
        Rect::new(x0, ys, x0 + small, ys + small),
        Rect::new(x0 + small + gap, top, x0 + small + gap + big, top + big),
        Rect::new(x0 + small + gap + big + gap, ys, x0 + small * 2 + gap * 2 + big, ys + small),
    ]
}

#[derive(Default)]
pub struct Transport {
    hot: Option<usize>,
    down: Option<usize>,
}

impl Transport {
    fn hit(x: i32, y: i32, cr: &Rect) -> Option<usize> {
        transport_rects(cr).iter().position(|r| {
            let (cx, cy, rad) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2, r.width() / 2);
            (x - cx) * (x - cx) + (y - cy) * (y - cy) <= rad * rad
        })
    }
}

impl Panel for Transport {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let playing = app::is_playing();
        let cr = c.bounds();
        for (i, r) in transport_rects(&cr).iter().enumerate() {
            let st = if self.down == Some(i) && self.hot == Some(i) {
                BtnState::Down
            } else if self.hot == Some(i) && self.down.is_none() {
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
            sk.button(c, r.left as f32, r.top as f32, r.width() as f32, glyph, st, i == 1);
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let cr = lime_ui::client_rect(id);
        match *e {
            Event::MouseMove { x, y, .. } => {
                let h = Self::hit(x, y, &cr);
                if h != self.hot {
                    self.hot = h;
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseLeave => {
                self.hot = None;
                lime_ui::invalidate(id);
            }
            Event::MouseDown { button: Button::Left, x, y, .. } => {
                lime_ui::set_capture(id);
                self.down = Self::hit(x, y, &cr);
                lime_ui::invalidate(id);
            }
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                lime_ui::release_capture();
                let down = self.down.take();
                lime_ui::invalidate(id);
                if down.is_some() && down == Self::hit(x, y, &cr) {
                    match down {
                        Some(0) => app::prev(),
                        Some(1) => app::play_pause(),
                        _ => app::next(),
                    }
                    ui::now_playing_changed();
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

// --------------------------------------------------------------- volume ---

const VOL_PAD: f32 = 16.0;

#[derive(Default)]
pub struct Volume {
    dragging: bool,
}

impl Volume {
    fn set_from_x(id: PanelId, x: i32) {
        let r = lime_ui::client_rect(id);
        let (l, rr) = (px(VOL_PAD), r.right - px(VOL_PAD));
        let v = ((x - l) as f32 / (rr - l).max(1) as f32).clamp(0.0, 1.0);
        app::set_volume(v);
        lime_ui::invalidate(id);
    }
}

impl Panel for Volume {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let r = c.bounds();
        let v = app::volume();
        let k = px(1.0) as f32;
        let (l, rr) = (px(VOL_PAD) as f32, (r.right - px(VOL_PAD)) as f32);
        let cy = r.bottom as f32 / 2.0;
        // Speaker marks at both ends (embossed like the chrome text).
        let spk = |c: &mut Canvas, x: f32, s_: f32, col: u32| {
            c.rrect_a(x, cy - 2.0 * k * s_, 3.0 * k * s_, 4.0 * k * s_, 0.5, Fill::A(col), None);
            c.poly_a(&[(x + 2.0 * k * s_, cy - 2.0 * k * s_), (x + 6.0 * k * s_, cy - 5.0 * k * s_), (x + 6.0 * k * s_, cy + 5.0 * k * s_), (x + 2.0 * k * s_, cy + 2.0 * k * s_)], col);
        };
        let ink = argb(sk.chrome_glyph);
        for (x, s_) in [(1.0, 0.8), (r.right as f32 - 9.0 * k, 1.1)] {
            if let Some(e) = sk.chrome_emboss {
                c.translate(0.0, 1.0);
                spk(c, x, s_, e);
                c.translate(0.0, -1.0);
            }
            spk(c, x, s_, ink);
        }
        let th = 5.0 * k;
        sk.track(c, l, cy - th / 2.0, rr - l, th, Some(v), 13.0 * k);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match *e {
            Event::MouseDown { button: Button::Left, x, .. } => {
                self.dragging = true;
                lime_ui::set_capture(id);
                Self::set_from_x(id, x);
            }
            Event::MouseMove { x, .. } if self.dragging => Self::set_from_x(id, x),
            Event::MouseUp { button: Button::Left, .. } => {
                self.dragging = false;
                lime_ui::release_capture();
            }
            Event::CaptureLost => self.dragging = false,
            Event::Wheel { delta, .. } => {
                let v = (app::volume() + delta.lines_y(px(20.0) as f32) * 0.05).clamp(0.0, 1.0);
                app::set_volume(v);
                lime_ui::invalidate(id);
            }
            _ => return false,
        }
        true
    }
}

// --------------------------------------------------------------- search ---

/// The search field's text (inside the pill the backdrop draws).
#[derive(Default)]
pub struct Search {
    pub edit: TextEdit,
    focused: bool,
    dragging: bool,
}

impl Search {
    pub fn changed(&self) {
        app::set_search(self.edit.text.clone());
    }
}

impl Panel for Search {
    fn text_input(&self) -> bool {
        true
    }

    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let font = skin::font(Font::Normal);
        let r = c.bounds();
        if self.edit.text.is_empty() && !self.focused {
            let mut r = r;
            c.text("Search", &mut r, sk.search_icon, font, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
            return;
        }
        self.edit.paint(c, &r, font, sk.search_text, sk.accent_lo, sk.accent, self.focused);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let font = skin::font(Font::Normal);
        let w = lime_ui::client_rect(id).width();
        match e {
            Event::MouseDown { x, clicks, mods, .. } => {
                lime_ui::set_focus(id);
                if *clicks >= 2 {
                    self.edit.select_all();
                } else {
                    self.edit.click(*x, font, w, mods.shift);
                    self.dragging = true;
                    lime_ui::set_capture(id);
                }
                lime_ui::invalidate(id);
            }
            Event::MouseMove { x, .. } => {
                lime_ui::set_cursor(Cursor::Text);
                if self.dragging {
                    self.edit.click(*x, font, w, true);
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseUp { .. } => {
                if self.dragging {
                    self.dragging = false;
                    lime_ui::release_capture();
                }
            }
            Event::CaptureLost => self.dragging = false,
            Event::MouseLeave => lime_ui::set_cursor(Cursor::Default),
            Event::Focus(on) => {
                self.focused = *on;
                lime_ui::invalidate(id);
            }
            Event::KeyDown { vk: vk::DOWN, .. } => ui::focus_songs(),
            _ => match self.edit.handle(e) {
                Outcome::Ignored => return false,
                Outcome::Moved => lime_ui::invalidate(id),
                Outcome::Changed => {
                    lime_ui::invalidate(id);
                    self.changed();
                }
                Outcome::Commit => ui::focus_songs(),
                Outcome::Cancel => {
                    if self.edit.text.is_empty() {
                        ui::focus_songs();
                    } else {
                        self.edit.set_text("");
                        lime_ui::invalidate(id);
                        self.changed();
                    }
                }
            },
        }
        true
    }
}

// --------------------------------------------------------------- status ---

/// The status bar, with the "switch to mini player" button in its right
/// corner.
#[derive(Default)]
pub struct Status {
    hot: bool,
    down: bool,
}

/// The mini player button's rect in the status bar.
fn mini_btn(cr: &Rect) -> Rect {
    let (bw, bh) = (px(26.0), px(20.0).min(cr.height()));
    Rect::xywh(cr.right - bw - px(6.0), (cr.height() - bh) / 2, bw, bh)
}

impl Panel for Status {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let s = app::status_text();
        let cr = c.bounds();
        let mut r = cr.inset(px(10.0), 0);
        chrome_text(c, &s, &mut r, sk.status_text, skin::font(Font::Normal), dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
        // Mini player button: a small player window with a play triangle.
        let b = mini_btn(&cr);
        let k = px(1.0) as f32;
        let (bx, by, bw, bh) = (b.left as f32, b.top as f32, b.width() as f32, b.height() as f32);
        if self.hot || self.down {
            c.rrect_a(bx, by, bw, bh, 4.0 * k, Fill::VA(ca(sk.accent, if self.down { 120 } else { 70 }), ca(sk.accent, 20)), Some(ca(sk.accent, 160)));
        }
        let ink = if self.hot || self.down { argb(sk.accent_hi) } else { argb(sk.status_text) };
        let (gw, gh) = (16.0 * k, 11.0 * k);
        let (x, y) = ((bx + (bw - gw) / 2.0).round(), (by + (bh - gh) / 2.0).round());
        c.rrect_line(x, y, gw, gh, 2.0 * k, ink, 1.0);
        c.rect(x + 1.0, y + 1.0, gw - 2.0, 2.0 * k, Fill::A(ink));
        c.poly_a(&[(x + 3.5 * k, y + 4.5 * k), (x + 3.5 * k, y + 9.0 * k), (x + 7.5 * k, y + 6.75 * k)], ink);
        c.rect(x + 9.0 * k, y + 6.0 * k, 5.0 * k, 1.5 * k, Fill::A(ink));
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let b = mini_btn(&lime_ui::client_rect(id));
        match *e {
            Event::MouseMove { x, y, .. } => {
                let hot = b.contains(x, y);
                if hot != self.hot {
                    self.hot = hot;
                    lime_ui::set_cursor(if hot { lime_ui::Cursor::Pointer } else { lime_ui::Cursor::Default });
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseLeave => {
                if std::mem::take(&mut self.hot) {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseDown { button: Button::Left, x, y, .. } if b.contains(x, y) => {
                self.down = true;
                lime_ui::set_capture(id);
                lime_ui::invalidate(id);
            }
            Event::MouseUp { button: Button::Left, x, y, .. } if self.down => {
                self.down = false;
                lime_ui::release_capture();
                lime_ui::invalidate(id);
                if b.contains(x, y) {
                    crate::mini::toggle();
                }
            }
            Event::CaptureLost => {
                self.down = false;
                lime_ui::invalidate(id);
            }
            _ => return false,
        }
        true
    }
}
