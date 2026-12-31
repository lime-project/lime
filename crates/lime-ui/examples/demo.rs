//! lime-ui demo: a Lime-style window built from panels, in the Midnight
//! colours. Exercises gradients, glows, text, hover / press states, a text
//! field, a 10,000-row virtual list (wheel and trackpad scrolling, keyboard,
//! selection, double click), timers and layout on resize.
//!
//! `cargo run -p lime-ui --example demo` opens the window;
//! `cargo run -p lime-ui --example demo -- --png out.png [scale]` renders
//! the same panels to a PNG without a window.

use lime_ui::*;
use std::cell::RefCell;
use std::rc::Rc;

// Midnight colours (crates/lime/src/skin.rs).
const LIME: ColorRef = rgb(0x9E, 0xF0, 0x1A);
const BG: ColorRef = rgb(0x06, 0x09, 0x08);
const LIST_BG: ColorRef = rgb(0x14, 0x17, 0x16);
const STRIPE: ColorRef = rgb(0x1A, 0x1E, 0x1D);
const ROW_TEXT: ColorRef = rgb(0xDE, 0xE3, 0xE0);
const SIDEBAR_BG: ColorRef = rgb(0x1B, 0x20, 0x1F);
const SECTION: ColorRef = rgb(0x7C, 0x9A, 0x90);
const HEADER_TEXT: ColorRef = rgb(0xC8, 0xD0, 0xCC);
const STATUS_TEXT: ColorRef = rgb(0xA6, 0xB4, 0xAE);
const LCD_TOP: ColorRef = rgb(0x13, 0x2E, 0x1B);
const LCD_BOT: ColorRef = rgb(0x04, 0x0F, 0x09);
const LCD_TEXT: ColorRef = rgb(0xD8, 0xFF, 0x9C);
const LCD_DIM: ColorRef = rgb(0x8E, 0xC8, 0x5A);
const LCD_GLOW: ColorRef = rgb(0x36, 0x72, 0x14);
const SEARCH_BG: ColorRef = rgb(0x0B, 0x0E, 0x0D);
const SEARCH_TEXT: ColorRef = rgb(0xE4, 0xEA, 0xE6);
const DIM: ColorRef = rgb(0x84, 0x92, 0x8E);
const ACCENT_LO: ColorRef = rgb(0x46, 0x8E, 0x0C);
const ACCENT_HI: ColorRef = rgb(0xE4, 0xFF, 0xA8);
const TINT_DEEP: ColorRef = rgb(0x0A, 0x2C, 0x28);

struct Fonts {
    normal: FontId,
    bold: FontId,
    small: FontId,
    lcd_title: FontId,
    lcd: FontId,
}

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    static PLAYER: RefCell<Player> = RefCell::new(Player::default());
}

fn fonts() -> Fonts {
    FONTS.with(|f| {
        let f = f.borrow();
        let f = f.as_ref().unwrap();
        Fonts { normal: f.normal, bold: f.bold, small: f.small, lcd_title: f.lcd_title, lcd: f.lcd }
    })
}

fn init_fonts() {
    let mk = |pt, bold| add_font(FontDesc { family: "Tahoma", pt, bold });
    let f = Fonts { normal: mk(8.0, false), bold: mk(8.0, true), small: mk(7.5, true), lcd_title: mk(9.0, true), lcd: mk(8.0, false) };
    FONTS.with(|x| *x.borrow_mut() = Some(f));
}

fn p(v: f32) -> f32 {
    v * scale() as f32
}

// ---------------------------------------------------------------- model ---

#[derive(Default)]
struct Player {
    playing: Option<usize>,
    paused: bool,
    elapsed: u32,
}

const ARTISTS: &[&str] = &["Radiohead", "Björk", "坂本龍一", "Sigur Rós", "Boards of Canada", "Aphex Twin", "Portishead", "Massive Attack", "Daft Punk", "Air"];
const ALBUMS: &[&str] = &["OK Computer", "Homogenic", "async", "Ágætis byrjun", "Music Has the Right to Children", "Selected Ambient Works 85-92", "Dummy", "Mezzanine", "Discovery", "Moon Safari"];

fn row(i: usize) -> (String, &'static str, &'static str, String) {
    let a = i % ARTISTS.len();
    (format!("Track {:02} of the demo library", i % 14 + 1), ARTISTS[a], ALBUMS[a], format!("{}:{:02}", 2 + i % 5, (i * 7) % 60))
}

fn fmt_time(s: u32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

// -------------------------------------------------------------- top bar ---

#[derive(Default)]
struct TopBar {
    hot: Option<usize>,
    down: Option<usize>,
}

impl TopBar {
    /// Round transport buttons: (x, y, diameter).
    fn buttons() -> [(f32, f32, f32); 3] {
        let y = p(18.0);
        [(p(14.0), y + p(6.0), p(32.0)), (p(52.0), y, p(44.0)), (p(102.0), y + p(6.0), p(32.0))]
    }

    fn hit(x: i32, y: i32) -> Option<usize> {
        Self::buttons().iter().position(|&(bx, by, d)| {
            let (cx, cy) = (bx + d / 2.0, by + d / 2.0);
            (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2) <= (d / 2.0).powi(2)
        })
    }
}

impl Panel for TopBar {
    fn paint(&mut self, c: &mut Canvas) {
        let (w, h) = (c.width() as f32, c.height() as f32);
        // Glossy black band: sheen on top, deep tint below.
        c.rect(0.0, 0.0, w, h, Fill::Stops([(0.0, 0xFF2A_302E), (0.48, 0xFF14_1817), (0.52, 0xFF0A_0D0C), (1.0, argb(BG))]));
        c.rect(0.0, h - 1.0, w, 1.0, Fill::A(0xFF00_0000));
        // Transport buttons.
        let f = fonts();
        for (i, &(x, y, d)) in Self::buttons().iter().enumerate() {
            let (hot, down) = (self.hot == Some(i), self.down == Some(i));
            if hot {
                c.ellipse_a(x - p(6.0), y - p(6.0), d + p(12.0), d + p(12.0), Fill::Glow(ca(LIME, 90), ca(LIME, 0), 0.55), None);
            }
            let (top, bot) = if down { (0xFF10_1312, 0xFF3A_403E) } else { (0xFF4A_5250, 0xFF0C_0F0E) };
            c.ellipse_a(x, y, d, d, Fill::VA(top, bot), Some(0xFF00_0000));
            c.ellipse_a(x + d * 0.18, y + p(2.0), d * 0.64, d * 0.42, Fill::VA(wa(90), wa(0)), None);
            // Glyph.
            let (cx, cy, s) = (x + d / 2.0, y + d / 2.0, d * 0.22);
            let ink = if hot { argb(ACCENT_HI) } else { 0xFFD0_DAD6 };
            let playing = PLAYER.with(|pl| pl.borrow().playing.is_some() && !pl.borrow().paused);
            match i {
                0 => {
                    c.poly_a(&[(cx + s * 0.2, cy - s), (cx + s * 0.2, cy + s), (cx - s * 0.9, cy)], ink);
                    c.rect(cx - s * 1.1, cy - s, s * 0.3, s * 2.0, Fill::A(ink));
                }
                1 if playing => {
                    c.rect(cx - s * 0.8, cy - s, s * 0.55, s * 2.0, Fill::A(ink));
                    c.rect(cx + s * 0.25, cy - s, s * 0.55, s * 2.0, Fill::A(ink));
                }
                1 => c.poly_a(&[(cx - s * 0.6, cy - s), (cx - s * 0.6, cy + s), (cx + s, cy)], ink),
                _ => {
                    c.poly_a(&[(cx - s * 0.2, cy - s), (cx - s * 0.2, cy + s), (cx + s * 0.9, cy)], ink);
                    c.rect(cx + s * 0.8, cy - s, s * 0.3, s * 2.0, Fill::A(ink));
                }
            }
        }
        // LCD now-playing panel.
        let lw = (w * 0.42).clamp(p(260.0), p(520.0));
        let (lx, ly, lh) = ((w - lw) / 2.0, p(10.0), h - p(20.0));
        c.rrect(lx, ly, lw, lh, p(6.0), Fill::Vertical(LCD_TOP, LCD_BOT), Some(rgb(0, 0, 0)));
        c.ellipse_a(lx + lw * 0.1, ly - lh * 0.4, lw * 0.8, lh * 1.2, Fill::Glow(ca(LCD_GLOW, 70), ca(LCD_GLOW, 0), 0.3), None);
        c.rrect_line(lx + 1.0, ly + 1.0, lw - 2.0, lh - 2.0, p(5.0), wa(18), 1.0);
        let (title, sub, time) = PLAYER.with(|pl| {
            let pl = pl.borrow();
            match pl.playing {
                Some(i) => {
                    let (t, a, al, len) = row(i);
                    (t, format!("{a} \u{b7} {al}"), format!("{} / {len}", fmt_time(pl.elapsed)))
                }
                None => ("Lime".to_string(), "Double-click a song to play it".to_string(), String::new()),
            }
        });
        let mut r = Rect::xywh((lx + p(12.0)) as i32, (ly + p(8.0)) as i32, (lw - p(24.0)) as i32, (p(18.0)) as i32);
        c.text(&title, &mut r, LCD_TEXT, f.lcd_title, dt::SINGLELINE | dt::CENTER | dt::VCENTER | dt::END_ELLIPSIS | dt::NOPREFIX);
        let mut r = Rect::xywh((lx + p(12.0)) as i32, (ly + p(26.0)) as i32, (lw - p(24.0)) as i32, (p(16.0)) as i32);
        c.text(&sub, &mut r, LCD_DIM, f.lcd, dt::SINGLELINE | dt::CENTER | dt::VCENTER | dt::END_ELLIPSIS | dt::NOPREFIX);
        if !time.is_empty() {
            let mut r = Rect::xywh((lx + p(12.0)) as i32, (ly + lh - p(18.0)) as i32, (lw - p(24.0)) as i32, (p(14.0)) as i32);
            c.text(&time, &mut r, LCD_DIM, f.small, dt::SINGLELINE | dt::RIGHT | dt::VCENTER);
            // Progress.
            let frac = PLAYER.with(|pl| pl.borrow().elapsed as f32 / 200.0).min(1.0);
            let (bx, by, bw) = (lx + p(14.0), ly + lh - p(11.0), lw * 0.55);
            c.rrect(bx, by, bw, p(5.0), p(2.5), Fill::A(0xFF06_1209), Some(rgb(0x1E, 0x40, 0x22)));
            c.rrect(bx, by, (bw * frac).max(p(5.0)), p(5.0), p(2.5), Fill::Vertical(ACCENT_HI, ACCENT_LO), None);
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match *e {
            Event::MouseMove { x, y, .. } => {
                let hot = Self::hit(x, y);
                if hot != self.hot {
                    self.hot = hot;
                    set_cursor(if hot.is_some() { Cursor::Pointer } else { Cursor::Default });
                    invalidate(id);
                }
            }
            Event::MouseLeave => {
                if self.hot.take().is_some() {
                    set_cursor(Cursor::Default);
                    invalidate(id);
                }
            }
            Event::MouseDown { button: Button::Left, x, y, .. } => {
                self.down = Self::hit(x, y);
                if self.down.is_some() {
                    set_capture(id);
                    invalidate(id);
                }
            }
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                if let Some(b) = self.down.take() {
                    release_capture();
                    if Self::hit(x, y) == Some(b) {
                        transport(b);
                    }
                    invalidate(id);
                }
            }
            Event::CaptureLost => {
                self.down = None;
                invalidate(id);
            }
            Event::Timer(1) => {
                let tick = PLAYER.with(|pl| {
                    let mut pl = pl.borrow_mut();
                    if pl.playing.is_some() && !pl.paused {
                        pl.elapsed += 1;
                        true
                    } else {
                        false
                    }
                });
                if tick {
                    invalidate(id);
                }
            }
            _ => return false,
        }
        true
    }
}

fn transport(button: usize) {
    PLAYER.with(|pl| {
        let mut pl = pl.borrow_mut();
        match button {
            1 => match pl.playing {
                Some(_) => pl.paused = !pl.paused,
                None => {
                    pl.playing = Some(0);
                    pl.elapsed = 0;
                }
            },
            0 => {
                pl.playing = Some(pl.playing.unwrap_or(1).saturating_sub(1));
                pl.elapsed = 0;
            }
            _ => {
                pl.playing = Some(pl.playing.map_or(0, |i| (i + 1) % ROWS));
                pl.elapsed = 0;
            }
        }
    });
    UI.with(|u| {
        if let Some(u) = u.borrow().as_ref() {
            invalidate(u.top);
            invalidate(u.list);
        }
    });
}

// --------------------------------------------------------------- search ---

#[derive(Default)]
struct Search {
    text: String,
    focused: bool,
}

impl Panel for Search {
    fn paint(&mut self, c: &mut Canvas) {
        let (w, h) = (c.width() as f32, c.height() as f32);
        c.fill(&c.bounds(), BG);
        let edge = if self.focused { LIME } else { rgb(0x2E, 0x34, 0x32) };
        c.rrect(0.0, 0.0, w, h, h / 2.0, Fill::A(argb(SEARCH_BG)), Some(edge));
        // Magnifier.
        let (mx, my, mr) = (h / 2.0, h / 2.0 - p(1.0), p(4.0));
        c.ring_a(mx - mr, my - mr, mr * 2.0, mr * 2.0, p(1.5), argb(DIM));
        c.line_a(mx + mr * 0.7, my + mr * 0.7, mx + mr * 1.6, my + mr * 1.6, p(1.5), argb(DIM));
        let f = fonts();
        let mut r = Rect::xywh((h * 0.95) as i32, 0, (w - h * 1.3) as i32, h as i32);
        if self.text.is_empty() && !self.focused {
            c.text("Search", &mut r, DIM, f.normal, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
        } else {
            c.text(&self.text, &mut r, SEARCH_TEXT, f.normal, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
            if self.focused {
                let tw = measure(&self.text, f.normal).0 as f32;
                let cx = r.left as f32 + tw + p(1.0);
                c.rect(cx, h * 0.25, p(1.0).max(1.0), h * 0.5, Fill::Solid(LIME));
            }
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match e {
            Event::MouseDown { .. } => set_focus(id),
            Event::MouseMove { .. } => set_cursor(Cursor::Text),
            Event::MouseLeave => set_cursor(Cursor::Default),
            Event::Focus(on) => {
                self.focused = *on;
                invalidate(id);
            }
            Event::Char(t) => {
                self.text.push_str(t);
                invalidate(id);
                filter_changed(&self.text);
            }
            Event::KeyDown { vk: vk::BACK, .. } => {
                self.text.pop();
                invalidate(id);
                filter_changed(&self.text);
            }
            Event::KeyDown { vk: vk::ESCAPE, .. } => {
                self.text.clear();
                invalidate(id);
                filter_changed("");
            }
            _ => return false,
        }
        true
    }
}

fn filter_changed(_t: &str) {
    UI.with(|u| {
        if let Some(u) = u.borrow().as_ref() {
            invalidate(u.status);
        }
    });
}

// -------------------------------------------------------------- sidebar ---

struct Sidebar {
    sel: usize,
}

const SIDE: &[(&str, bool)] = &[("LIBRARY", true), ("Music", false), ("Recently Added", false), ("Up Next", false), ("DEVICES", true), ("iPod classic", false), ("PLAYLISTS", true), ("Road Trip", false), ("Late Night", false), ("Top 25 Most Played", false)];

impl Panel for Sidebar {
    fn paint(&mut self, c: &mut Canvas) {
        let w = c.width();
        c.fill(&c.bounds(), SIDEBAR_BG);
        let f = fonts();
        let rh = px(22.0);
        let mut y = px(6.0);
        for (i, (label, section)) in SIDE.iter().enumerate() {
            let mut r = Rect::xywh(px(14.0), y, w - px(20.0), rh);
            if *section {
                c.text(label, &mut r, SECTION, f.small, dt::SINGLELINE | dt::BOTTOM | dt::NOPREFIX);
            } else {
                if i == self.sel {
                    c.rect(0.0, y as f32, w as f32, rh as f32, Fill::Stops([(0.0, argb(ACCENT_HI)), (0.08, argb(LIME)), (0.92, argb(ACCENT_LO)), (1.0, 0xFF2C_5A08)]));
                }
                let col = if i == self.sel { rgb(0x0C, 0x26, 0x06) } else { ROW_TEXT };
                r.left += px(8.0);
                c.text(label, &mut r, col, if i == self.sel { f.bold } else { f.normal }, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX | dt::END_ELLIPSIS);
            }
            y += rh;
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        if let Event::MouseDown { y, .. } = *e {
            let i = ((y - px(6.0)) / px(22.0)).max(0) as usize;
            if i < SIDE.len() && !SIDE[i].1 {
                self.sel = i;
                invalidate(id);
            }
            return true;
        }
        false
    }
}

// ----------------------------------------------------------------- list ---

const ROWS: usize = 10_000;

struct List {
    /// Scroll offset in pixels.
    top: f32,
    sel: usize,
    hot: Option<usize>,
    focused: bool,
}

impl List {
    fn row_h() -> i32 {
        px(19.0)
    }
    fn header_h() -> i32 {
        px(22.0)
    }
    fn view_rows(h: i32) -> i32 {
        (h - Self::header_h()) / Self::row_h()
    }
    fn max_top(h: i32) -> f32 {
        ((ROWS as i32 * Self::row_h()) - (h - Self::header_h())).max(0) as f32
    }
    fn row_at(&self, y: i32) -> Option<usize> {
        if y < Self::header_h() {
            return None;
        }
        let i = ((y - Self::header_h()) as f32 + self.top) as i32 / Self::row_h();
        (i >= 0 && (i as usize) < ROWS).then_some(i as usize)
    }
    fn ensure_visible(&mut self, h: i32) {
        let rh = Self::row_h() as f32;
        let y = self.sel as f32 * rh;
        let vis = (h - Self::header_h()) as f32;
        if y < self.top {
            self.top = y;
        } else if y + rh > self.top + vis {
            self.top = y + rh - vis;
        }
        self.top = self.top.clamp(0.0, Self::max_top(h));
    }
}

const COLS: &[(&str, f32)] = &[("Name", 0.40), ("Artist", 0.22), ("Album", 0.28), ("Time", 0.10)];

impl Panel for List {
    fn paint(&mut self, c: &mut Canvas) {
        let (w, h) = (c.width(), c.height());
        c.fill(&c.bounds(), LIST_BG);
        let f = fonts();
        let (rh, hh) = (Self::row_h(), Self::header_h());
        let playing = PLAYER.with(|pl| pl.borrow().playing);
        let first = (self.top as i32 / rh) as usize;
        let off = self.top as i32 % rh;
        let mut y = hh - off;
        let mut i = first;
        while y < h && i < ROWS {
            let sel = i == self.sel;
            let r = Rect::xywh(0, y, w, rh);
            if sel {
                let (a, b) = if self.focused { (argb(LIME), argb(ACCENT_LO)) } else { (0xFF4A_5A44, 0xFF2E_3A2A) };
                c.rect(0.0, y as f32, w as f32, rh as f32, Fill::VA(a, b));
            } else if Some(i) == self.hot {
                c.fill(&r, rgb(0x24, 0x2A, 0x28));
            } else if i % 2 == 1 {
                c.fill(&r, STRIPE);
            }
            let (name, artist, album, time) = row(i);
            let text = if sel && self.focused { rgb(0x0C, 0x26, 0x06) } else if playing == Some(i) { LIME } else { ROW_TEXT };
            let mut x = px(8.0);
            for (k, (_, frac)) in COLS.iter().enumerate() {
                let cw = (w as f32 * frac) as i32;
                let s = match k {
                    0 => name.as_str(),
                    1 => artist,
                    2 => album,
                    _ => time.as_str(),
                };
                let mut cr = Rect::xywh(x, y, cw - px(10.0), rh);
                let flags = dt::SINGLELINE | dt::VCENTER | dt::END_ELLIPSIS | dt::NOPREFIX | if k == 3 { dt::RIGHT } else { 0 };
                if k == 0 && playing == Some(i) {
                    c.poly(&[(cr.left as f32 - p(5.0), y as f32 + rh as f32 * 0.3), (cr.left as f32 - p(5.0), y as f32 + rh as f32 * 0.7), (cr.left as f32 - p(1.0), y as f32 + rh as f32 * 0.5)], text);
                    cr.left += px(4.0);
                }
                c.text(s, &mut cr, text, if playing == Some(i) { f.bold } else { f.normal }, flags);
                x += cw;
            }
            y += rh;
            i += 1;
        }
        // Column header (drawn last: rows scroll under it).
        c.rect(0.0, 0.0, w as f32, hh as f32, Fill::Vertical(rgb(0x30, 0x36, 0x34), rgb(0x1A, 0x1E, 0x1D)));
        c.rect(0.0, hh as f32 - 1.0, w as f32, 1.0, Fill::Solid(rgb(0, 0, 0)));
        let mut x = 0;
        for (label, frac) in COLS {
            let cw = (w as f32 * frac) as i32;
            let mut r = Rect::xywh(x + px(8.0), 0, cw - px(12.0), hh);
            c.text(label, &mut r, HEADER_TEXT, f.normal, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX);
            x += cw;
            c.rect(x as f32 - 1.0, p(4.0), 1.0, hh as f32 - p(8.0), Fill::Solid(rgb(0x0A, 0x0C, 0x0B)));
        }
        // Scroll thumb.
        let track = (h - hh) as f32;
        let total = (ROWS as i32 * rh) as f32;
        let th = (track * track / total).max(p(24.0));
        let ty = hh as f32 + (track - th) * (self.top / Self::max_top(h).max(1.0));
        c.rrect_a(w as f32 - p(9.0), ty + p(2.0), p(6.0), th - p(4.0), p(3.0), Fill::A(wa(60)), None);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let h = client_rect(id).height();
        match *e {
            Event::Wheel { delta, .. } => {
                let dy = match delta {
                    Wheel::Lines(_, l) => -l * 3.0 * Self::row_h() as f32,
                    Wheel::Pixels(_, p) => -p,
                };
                self.top = (self.top + dy).clamp(0.0, Self::max_top(h));
                invalidate(id);
            }
            Event::MouseMove { y, .. } => {
                let hot = self.row_at(y);
                if hot != self.hot {
                    self.hot = hot;
                    invalidate(id);
                }
            }
            Event::MouseLeave => {
                self.hot = None;
                invalidate(id);
            }
            Event::MouseDown { y, clicks, .. } => {
                set_focus(id);
                if let Some(i) = self.row_at(y) {
                    self.sel = i;
                    if clicks == 2 {
                        PLAYER.with(|pl| {
                            let mut pl = pl.borrow_mut();
                            pl.playing = Some(i);
                            pl.paused = false;
                            pl.elapsed = 0;
                        });
                        UI.with(|u| {
                            if let Some(u) = u.borrow().as_ref() {
                                invalidate(u.top);
                            }
                        });
                    }
                    invalidate(id);
                }
            }
            Event::KeyDown { vk, .. } => {
                let page = Self::view_rows(h).max(1) as usize;
                self.sel = match vk {
                    vk::DOWN => (self.sel + 1).min(ROWS - 1),
                    vk::UP => self.sel.saturating_sub(1),
                    vk::NEXT => (self.sel + page).min(ROWS - 1),
                    vk::PRIOR => self.sel.saturating_sub(page),
                    vk::HOME => 0,
                    vk::END => ROWS - 1,
                    vk::RETURN => {
                        PLAYER.with(|pl| {
                            let mut pl = pl.borrow_mut();
                            pl.playing = Some(self.sel);
                            pl.elapsed = 0;
                            pl.paused = false;
                        });
                        UI.with(|u| {
                            if let Some(u) = u.borrow().as_ref() {
                                invalidate(u.top);
                            }
                        });
                        self.sel
                    }
                    _ => return false,
                };
                self.ensure_visible(h);
                invalidate(id);
            }
            Event::Focus(on) => {
                self.focused = on;
                invalidate(id);
            }
            _ => return false,
        }
        true
    }
}

// --------------------------------------------------------------- status ---

struct Status;

impl Panel for Status {
    fn event(&mut self, _id: PanelId, e: &Event) -> bool {
        if let Event::Timer(99) = e {
            let (frames, gpu) = stats();
            println!("frames presented: {frames}; adapter: {gpu}; scale: {}", scale());
            quit();
            return true;
        }
        false
    }

    fn paint(&mut self, c: &mut Canvas) {
        let (w, h) = (c.width() as f32, c.height() as f32);
        c.rect(0.0, 0.0, w, h, Fill::Vertical(rgb(0x1E, 0x23, 0x22), BG));
        c.rect(0.0, 0.0, w, 1.0, Fill::Solid(rgb(0, 0, 0)));
        c.ellipse_a(w * 0.3, -h, w * 0.4, h * 2.0, Fill::Glow(ca(TINT_DEEP, 160), ca(TINT_DEEP, 0), 0.2), None);
        let q = UI.with(|u| u.borrow().as_ref().map(|u| u.search.borrow().text.clone())).unwrap_or_default();
        let msg = if q.is_empty() { format!("{ROWS} songs, 27.4 days, 412.6 GB") } else { format!("Searching for \u{201C}{q}\u{201D}") };
        let mut r = Rect::xywh(0, 0, w as i32, h as i32);
        c.text(&msg, &mut r, STATUS_TEXT, fonts().normal, dt::SINGLELINE | dt::CENTER | dt::VCENTER | dt::NOPREFIX);
    }
}

// --------------------------------------------------------------- window ---

struct Ui {
    top: PanelId,
    search_id: PanelId,
    search: Rc<RefCell<Search>>,
    side: PanelId,
    list: PanelId,
    status: PanelId,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

struct Main;

fn layout(w: i32, h: i32) {
    UI.with(|u| {
        let u = u.borrow();
        let u = u.as_ref().unwrap();
        let (top_h, status_h, side_w) = (px(80.0), px(25.0), px(190.0));
        set_rect(u.top, Rect::new(0, 0, w, top_h));
        let sw = px(180.0).min(w / 4);
        set_rect(u.search_id, Rect::xywh(w - sw - px(16.0), (top_h - px(24.0)) / 2, sw, px(24.0)));
        set_rect(u.side, Rect::new(0, top_h, side_w, h - status_h));
        set_rect(u.list, Rect::new(side_w + px(1.0), top_h, w, h - status_h));
        set_rect(u.status, Rect::new(0, h - status_h, w, h));
    });
}

impl WindowHandler for Main {
    fn layout(&mut self, _win: WinId, w: i32, h: i32) {
        layout(w, h);
    }

    fn key(&mut self, _win: WinId, k: u16, mods: Mods) -> bool {
        match k {
            vk::SPACE => transport(1),
            0x46 if mods.cmd => UI.with(|u| set_focus(u.borrow().as_ref().unwrap().search_id)), // Cmd/Ctrl+F
            0x51 if mods.cmd => quit(),                                                        // Cmd/Ctrl+Q
            _ => return false,
        }
        true
    }
}

fn build(win: WinId) {
    let top = add_panel(win, Rc::new(RefCell::new(TopBar::default())));
    let search = Rc::new(RefCell::new(Search::default()));
    let search_id = add_panel(win, search.clone());
    let side = add_panel(win, Rc::new(RefCell::new(Sidebar { sel: 1 })));
    let list = add_panel(win, Rc::new(RefCell::new(List { top: 0.0, sel: 0, hot: None, focused: false })));
    let status = add_panel(win, Rc::new(RefCell::new(Status)));
    UI.with(|u| *u.borrow_mut() = Some(Ui { top, search_id, search, side, list, status }));
    set_handler(win, Rc::new(RefCell::new(Main)));
    set_timer(top, 1, 1000);
    set_focus(list);
    // LIME_DEMO_SECONDS=n: quit after n seconds and print diagnostics.
    if let Some(n) = std::env::var("LIME_DEMO_SECONDS").ok().and_then(|v| v.parse::<u32>().ok()) {
        set_timer(status, 99, n * 1000);
    }
}

/// Render the panels into one PNG, without a window.
fn png(path: &str, scale: f64) {
    set_scale(scale);
    init_fonts();
    let win = create_window(WindowDesc::default());
    build(win);
    PLAYER.with(|pl| {
        let mut pl = pl.borrow_mut();
        pl.playing = Some(3);
        pl.elapsed = 73;
    });
    let (w, h) = (px(960.0), px(600.0));
    layout(w, h);
    let mut out = tiny_skia::Pixmap::new(w as u32, h as u32).unwrap();
    out.fill(tiny_skia::Color::from_rgba8(6, 9, 8, 255));
    let ids = UI.with(|u| {
        let u = u.borrow();
        let u = u.as_ref().unwrap();
        vec![(u.top, 0), (u.search_id, 1), (u.side, 2), (u.list, 3), (u.status, 4)]
    });
    for (id, _) in ids {
        let r = rect(id);
        let mut pm = tiny_skia::Pixmap::new(r.width() as u32, r.height() as u32).unwrap();
        {
            let mut c = Canvas::new(pm.as_mut(), (0, 0), (r.width(), r.height()), false);
            paint_panel(id, &mut c);
        }
        out.draw_pixmap(r.left, r.top, pm.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
    }
    out.save_png(path).unwrap();
    println!("wrote {path} ({w}x{h})");
}

/// Offscreen: paint a panel by id (the demo knows its own panels).
fn paint_panel(id: PanelId, c: &mut Canvas) {
    UI.with(|u| {
        let u = u.borrow();
        let u = u.as_ref().unwrap();
        if id == u.top {
            TopBar::default().paint(c)
        } else if id == u.search_id {
            u.search.borrow_mut().paint(c)
        } else if id == u.side {
            Sidebar { sel: 1 }.paint(c)
        } else if id == u.list {
            List { top: 0.0, sel: 5, hot: Some(8), focused: true }.paint(c)
        } else if id == u.status {
            Status.paint(c)
        }
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--png") {
        let path = args.get(i + 1).cloned().unwrap_or_else(|| "demo.png".into());
        let scale = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(2.0);
        png(&path, scale);
        return;
    }
    let r = run(
        || {
            init_fonts();
            let win = create_window(WindowDesc { title: "Lime (lime-ui demo)".into(), width: 1000.0, height: 640.0, min_width: 640.0, min_height: 360.0, background: BG, ..Default::default() });
            build(win);
        },
        |_ev| {},
    );
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
