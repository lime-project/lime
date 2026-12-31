//! The Midnight skin's LCD now-playing panel: glass background, glowing
//! title with a scrolling marquee when it is too long, artist/album line,
//! seven-segment time (click to toggle elapsed/remaining) and a glowing
//! seek bar (click or drag to seek). Ported from the Win32 build's lcd.rs;
//! the album-art thumbnail joins with the art cache (Phase 3).

use crate::app;
use crate::skin::{self, Font, COLORREF, RECT};
use lime_ui::{dt, px, Button, Canvas, Event, Fill, FontId, Panel, PanelId};
use std::time::Instant;

/// Marquee speed (96-dpi px per second), pause at the start of each lap.
const SPEED: f32 = 32.0;
const PAUSE: f32 = 2.5;
const TIMER_MARQUEE: u32 = 7;

#[derive(Default)]
pub struct Lcd {
    marquee: Option<(i64, Instant)>,
    timer_on: bool,
    remain: bool,
    /// Seek drag preview fraction.
    drag: Option<f64>,
    id: Option<PanelId>,
}

/// Inner LCD glass rect.
fn inner(cr: &RECT) -> RECT {
    let i = skin::cur().lcd_inset().round() as i32;
    RECT::new(i, i, cr.right - i, cr.bottom - 1 - i)
}

struct Layout {
    art: RECT,
    text_l: i32,
    text_r: i32,
    title: RECT,
    sub: RECT,
    seek: RECT,
    time_r: i32,
    time_top: i32,
    digit_h: f32,
}

fn layout(cr: &RECT) -> Layout {
    let ir = inner(cr);
    let ih = ir.bottom - ir.top;
    let s = ih - px(12.0);
    let art = RECT::new(ir.left + px(7.0), ir.top + (ih - s) / 2, ir.left + px(7.0) + s, ir.top + (ih - s) / 2 + s);
    let digit_h = px(25.0) as f32;
    let time_w = skin::Skin::seven_seg_width("-88:88", digit_h) as i32;
    let time_r = ir.right - px(12.0);
    let text_l = art.right + px(11.0);
    let text_r = time_r - time_w - px(14.0);
    let title = RECT::new(text_l, ir.top + px(5.0), text_r, ir.top + px(22.0));
    let sub = RECT::new(text_l, title.bottom, text_r, title.bottom + px(15.0));
    let sy = ir.bottom - px(12.0);
    let seek = RECT::new(text_l, sy, text_r, sy + px(5.0));
    Layout { art, text_l, text_r, title, sub, seek, time_r, time_top: ir.top + px(7.0), digit_h }
}

/// LCD text with a soft bloom (1 px halo in the glow colour; crisp text
/// only on flat skins).
fn glow_text(c: &mut Canvas, s: &str, r: &RECT, color: COLORREF, font: FontId, flags: u32) {
    let sk = skin::cur();
    let glow = sk.lcd_glow;
    for (dx, dy) in if sk.flat { &[][..] } else { &[(-1, 0), (1, 0), (0, -1), (0, 1)][..] } {
        let mut g = r.offset(*dx, *dy);
        c.text(s, &mut g, glow, font, flags);
    }
    let mut m = *r;
    c.text(s, &mut m, color, font, flags);
}

fn subtitle(np: &app::NowPlaying) -> String {
    match (np.row.artist.is_empty(), np.row.album.is_empty()) {
        (false, false) => format!("{} \u{b7} {}", np.row.artist, np.row.album),
        (false, true) => np.row.artist.clone(),
        (true, false) => np.row.album.clone(),
        _ => String::new(),
    }
}

impl Lcd {
    fn set_timer(&mut self, on: bool) {
        if self.timer_on == on {
            return;
        }
        self.timer_on = on;
        if let Some(id) = self.id {
            if on {
                lime_ui::set_timer(id, TIMER_MARQUEE, 33);
            } else {
                lime_ui::kill_timer(id, TIMER_MARQUEE);
            }
        }
    }

    fn seek_frac(id: PanelId, x: i32) -> f64 {
        let l = layout(&lime_ui::client_rect(id));
        ((x - l.seek.left) as f64 / l.seek.width().max(1) as f64).clamp(0.0, 1.0)
    }
}

impl Panel for Lcd {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let cr = c.bounds();
        sk.display_panel(c, cr.right as f32, cr.bottom as f32);
        let l = layout(&cr);
        let np = app::now_playing();
        // Artwork thumbnail (behind the LCD glass), or an LCD note glyph.
        let (ax, ay, asz) = (l.art.left as f32, l.art.top as f32, l.art.width() as f32);
        c.rect(ax - 1.0, ay - 1.0, asz + 2.0, asz + 2.0, Fill::A(lime_ui::ka(255)));
        let img = np.as_ref().and_then(|n| crate::art::image(&n.row.path, lime_art::ThumbSize::for_px(l.art.width() as u32)));
        match &img {
            Some(img) => {
                c.image(img, &l.art);
                // A cool tint and scanlines over it, like an LCD.
                c.rect(ax, ay, asz, asz, Fill::A(lime_ui::ca(sk.lcd_top, 40)));
                let mut y = ay;
                while y < ay + asz {
                    c.rect(ax, y, asz, 1.0, Fill::A(lime_ui::ka(26)));
                    y += 2.0;
                }
                c.rect(ax, ay, asz, asz * 0.45, Fill::VA(lime_ui::wa(34), lime_ui::wa(0)));
            }
            None => {
                c.rect(ax, ay, asz, asz, Fill::Vertical(sk.lcd_ghost, sk.lcd_bot));
                let (cx, cy, k) = (ax + asz / 2.0, ay + asz / 2.0, asz / 40.0);
                let ink = sk.display_ink;
                c.ellipse(cx - 8.5 * k, cy + 2.0 * k, 8.5 * k, 6.5 * k, Fill::Solid(ink), None);
                c.rrect(cx - 1.6 * k, cy - 11.0 * k, 2.0 * k, 16.0 * k, 0.5, Fill::Solid(ink), None);
                c.poly(&[(cx - 0.2 * k, cy - 11.0 * k), (cx + 7.0 * k, cy - 6.5 * k), (cx + 6.2 * k, cy - 3.2 * k), (cx - 0.2 * k, cy - 7.0 * k)], ink);
            }
        }

        let title_font = skin::font(Font::LcdTitle);
        let small = skin::font(Font::Lcd);
        let flags = dt::LEFT | dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX;
        let Some(np) = np else {
            self.set_timer(false);
            self.marquee = None;
            glow_text(c, "Lime", &l.title, sk.lcd_text, title_font, flags);
            let mut s = l.sub;
            let hint = if app::has_audio() { "Double-click a song to play" } else { "No audio output found" };
            c.text(hint, &mut s, sk.lcd_dim, small, flags | dt::END_ELLIPSIS);
            sk.lcd_seek(c, l.seek.left as f32, l.seek.top as f32, l.seek.width() as f32, l.seek.height() as f32, None);
            let w8 = skin::Skin::seven_seg_width("-88:88", l.digit_h);
            sk.seven_seg(c, " --:--", l.time_r as f32 - w8, l.time_top as f32, l.digit_h);
            return;
        };
        // Title (marquee when it does not fit).
        let avail = l.text_r - l.text_l;
        let tw = lime_ui::measure(&np.row.title, title_font).0;
        if tw > avail {
            let start = match self.marquee {
                Some((id, t)) if id == np.row.id => t,
                _ => {
                    let t = Instant::now();
                    self.marquee = Some((np.row.id, t));
                    t
                }
            };
            let gap = px(48.0);
            let lap = (tw + gap) as f32;
            let speed = SPEED * px(1.0) as f32;
            let cycle = PAUSE + lap / speed;
            let phase = start.elapsed().as_secs_f32() % cycle;
            let off = ((phase - PAUSE).max(0.0) * speed) as i32;
            c.clip_rect(&RECT::new(l.title.left, l.title.top - 2, l.title.right, l.title.bottom + 2));
            for x0 in [l.title.left - off, l.title.left - off + tw + gap] {
                let r = RECT::new(x0, l.title.top, x0 + tw + px(4.0), l.title.bottom);
                glow_text(c, &np.row.title, &r, sk.lcd_text, title_font, flags | dt::NOCLIP);
            }
            c.unclip();
            self.set_timer(true);
        } else {
            self.set_timer(false);
            glow_text(c, &np.row.title, &l.title, sk.lcd_text, title_font, flags | dt::END_ELLIPSIS);
        }
        let mut s = l.sub;
        c.text(&subtitle(&np), &mut s, sk.lcd_dim, small, flags | dt::END_ELLIPSIS);
        // Seek bar and seven-segment time.
        let frac = self.drag.map(|f| f as f32).or_else(|| (np.length_s > 0.0).then(|| (np.position_s / np.length_s) as f32));
        let pos = frac.map_or(np.position_s, |f| f as f64 * np.length_s);
        sk.lcd_seek(c, l.seek.left as f32, l.seek.top as f32, l.seek.width() as f32, l.seek.height() as f32, frac);
        let t = if self.remain { format!("-{}", app::fmt_time((np.length_s - pos).max(0.0) as u64)) } else { format!(" {}", app::fmt_time(pos as u64)) };
        let tw = skin::Skin::seven_seg_width(&t, l.digit_h);
        sk.seven_seg(c, &t, l.time_r as f32 - tw, l.time_top as f32, l.digit_h);
        let other = if self.remain { app::fmt_time(pos as u64) } else { format!("of {}", app::fmt_time(np.length_s.max(0.0) as u64)) };
        let mut or = RECT::new(l.text_r, l.seek.top - px(6.0), l.time_r, l.seek.bottom + px(6.0));
        c.text(&other, &mut or, sk.lcd_dim, small, dt::RIGHT | dt::SINGLELINE | dt::VCENTER);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        self.id = Some(id);
        match *e {
            Event::Timer(TIMER_MARQUEE) => lime_ui::invalidate(id),
            Event::MouseDown { button: Button::Left, x, y, .. } => {
                let l = layout(&lime_ui::client_rect(id));
                if app::now_playing().is_none() {
                    return true;
                }
                if y >= l.seek.top - px(7.0) && y <= l.seek.bottom + px(7.0) && x >= l.seek.left - px(3.0) && x <= l.seek.right + px(3.0) {
                    lime_ui::set_capture(id);
                    self.drag = Some(Self::seek_frac(id, x));
                } else if x >= l.text_r {
                    self.remain = !self.remain;
                }
                lime_ui::invalidate(id);
            }
            Event::MouseMove { x, .. } if self.drag.is_some() => {
                self.drag = Some(Self::seek_frac(id, x));
                lime_ui::invalidate(id);
            }
            Event::MouseUp { button: Button::Left, x, .. } => {
                if self.drag.take().is_some() {
                    lime_ui::release_capture();
                    app::seek_fraction(Self::seek_frac(id, x));
                    lime_ui::invalidate(id);
                }
            }
            Event::CaptureLost => {
                if let Some(f) = self.drag.take() {
                    app::seek_fraction(f);
                    lime_ui::invalidate(id);
                }
            }
            _ => return false,
        }
        true
    }
}
