//! The Gatefold's liner notes: an album's tracklist as a real song list
//! (selection, keyboard, hover, rating stars) printed on a page tinted with
//! the cover's colour. The page is drawn with GDI (ClearType on an opaque
//! tint) into a texture; the sleeve shows it on its inside panels.

use crate::gpu::util::Dib;
use crate::win::{self, px, rgb};
use lime_db::{AlbumEntry, TrackRow};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

pub struct Trk {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub no: Option<u16>,
    pub disc: u16,
    pub dur_ms: u64,
    /// 0..5 stars.
    pub stars: u8,
}

impl Trk {
    pub fn from_row(r: &TrackRow) -> Trk {
        Trk {
            id: r.id,
            title: if r.title.is_empty() { "Unknown Title".into() } else { r.title.clone() },
            artist: r.artist.clone(),
            no: r.track_no,
            disc: r.disc_no.unwrap_or(1).max(1),
            dur_ms: r.duration_ms,
            stars: ((r.rating as u32 + 10) / 20).min(5) as u8,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    Disc(u16),
    Track(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    /// Track row; `Some(n)` = over the n-th rating star slot (1..=5, 0 = left of them).
    Row(usize, Option<u8>),
    Play,
    Shuffle,
    Page,
}

/// Page geometry (page pixels; the page is the sleeve's inside, `w`×`h`).
#[derive(Clone)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    pub hdr: i32,
    pub row_h: i32,
    pub cols: usize,
    pub col_w: i32,
    pub per_col: usize,
    /// Items with their rects (unscrolled page coordinates).
    pub items: Vec<(Item, RECT)>,
    pub content_bottom: i32,
    pub play: RECT,
    pub shuffle: RECT,
}

/// Colours of one album's page.
#[derive(Clone, Copy, PartialEq)]
pub struct Pal {
    pub bg: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub faint: COLORREF,
    pub line: COLORREF,
    pub hover: COLORREF,
    pub sel: COLORREF,
    pub sel_text: COLORREF,
    pub sel_dim: COLORREF,
    pub heading: COLORREF,
    pub accent: COLORREF,
}

fn to_c(c: [f32; 3]) -> COLORREF {
    let b = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    rgb(b(c[0]), b(c[1]), b(c[2]))
}

fn from_c(c: COLORREF) -> [f32; 3] {
    [(c & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, ((c >> 16) & 0xFF) as f32 / 255.0]
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// WCAG relative luminance of an sRGB colour.
pub fn lum(c: [f32; 3]) -> f32 {
    let l = |x: f32| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    0.2126 * l(c[0]) + 0.7152 * l(c[1]) + 0.0722 * l(c[2])
}

pub fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y) = (lum(a) + 0.05, lum(b) + 0.05);
    x.max(y) / x.min(y)
}

/// A deep page colour from the cover tint and text colours with enough
/// contrast on it (main text ≥ 7:1, secondary ≥ 4.5:1).
pub fn palette(tint: [f32; 3], accent: [f32; 3]) -> Pal {
    let mx = tint[0].max(tint[1]).max(tint[2]).max(1e-3);
    let mut k = 0.27 / mx;
    let grey = |c: [f32; 3]| {
        let g = c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11;
        [g, g, g]
    };
    let mut bg = [0.0; 3];
    let text = mix([0.97, 0.975, 0.98], tint, 0.07);
    for _ in 0..12 {
        let c = tint.map(|x| x * k);
        bg = mix(c, grey(c), 0.34);
        if contrast(text, bg) >= 9.0 {
            break;
        }
        k *= 0.88;
    }
    let mut dim = mix(text, bg, 0.30);
    while contrast(dim, bg) < 5.0 {
        dim = mix(dim, text, 0.25);
    }
    let faint = mix(text, bg, 0.5);
    let line = mix(bg, text, 0.14);
    let hover = mix(bg, [1.0; 3], 0.07);
    let mut sel = mix(bg, accent, 0.62);
    let dark = bg.map(|x| x * 0.35);
    // Deepen the selection until white (or dark) text reads on it.
    for _ in 0..12 {
        if contrast([1.0; 3], sel) >= 4.8 || contrast(dark, sel) >= 4.8 {
            break;
        }
        sel = mix(sel, [0.0; 3], 0.12);
    }
    let (sel_text, sel_dim) = if contrast([1.0; 3], sel) >= contrast(dark, sel) {
        ([1.0; 3], mix([1.0; 3], sel, 0.25))
    } else {
        (dark, mix(dark, sel, 0.3))
    };
    let mut heading = mix(accent, text, 0.35);
    while contrast(heading, bg) < 4.5 {
        heading = mix(heading, text, 0.3);
    }
    Pal {
        bg: to_c(bg),
        text: to_c(text),
        dim: to_c(dim),
        faint: to_c(faint),
        line: to_c(line),
        hover: to_c(hover),
        sel: to_c(sel),
        sel_text: to_c(sel_text),
        sel_dim: to_c(sel_dim),
        heading: to_c(heading),
        accent: to_c(accent),
    }
}

pub fn pal_bg(p: &Pal) -> [f32; 3] {
    from_c(p.bg)
}

#[derive(Default)]
pub struct Tracks {
    pub list: Vec<Trk>,
    pub multi_disc: bool,
    pub title: String,
    pub artist: String,
    /// Year, genre, songs, time, discs (dropped from the front when narrow).
    pub meta: Vec<String>,
    pub sel: Vec<bool>,
    pub anchor: Option<usize>,
    pub focus: Option<usize>,
    pub hover: Option<Hit>,
    /// Pressed header button (drawn down).
    pub pressed: Option<Hit>,
    pub playing: Option<usize>,
    pub paused: bool,
    /// The tracklist has the keyboard (grid focused, panel zone).
    pub focused: bool,
    /// Page scroll (px) when the tracks do not fit.
    pub scroll: i32,
    pub layout: Option<Layout>,
    /// The page texture must be re-drawn.
    pub dirty: bool,
}

impl Tracks {
    pub fn new(a: &AlbumEntry, list: Vec<Trk>, genre: &str) -> Tracks {
        let discs: std::collections::HashSet<u16> = list.iter().map(|t| t.disc).collect();
        let total: u64 = list.iter().map(|t| t.dur_ms).sum();
        let mut meta = Vec::new();
        if let Some(y) = a.year.filter(|y| *y > 0) {
            meta.push(y.to_string());
        }
        if !genre.is_empty() {
            meta.push(genre.to_string());
        }
        let n = list.len();
        meta.push(format!("{n} {}", if n == 1 { "song" } else { "songs" }));
        let mins = (total + 30_000) / 60_000;
        meta.push(if mins >= 60 { format!("{} hr {} min", mins / 60, mins % 60) } else { format!("{mins} min") });
        if discs.len() > 1 {
            meta.push(format!("{} discs", discs.len()));
        }
        Tracks {
            sel: vec![false; n],
            multi_disc: discs.len() > 1,
            title: if a.album.is_empty() { "Unknown Album".into() } else { a.album.clone() },
            artist: if a.artist.is_empty() { "Unknown Artist".into() } else { a.artist.clone() },
            meta,
            list,
            dirty: true,
            ..Tracks::default()
        }
    }

    pub fn ids(&self) -> Vec<i64> {
        self.list.iter().map(|t| t.id).collect()
    }

    pub fn selected(&self) -> Vec<usize> {
        self.sel.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i).collect()
    }

    pub fn selected_ids(&self) -> Vec<i64> {
        self.selected().into_iter().map(|i| self.list[i].id).collect()
    }

    pub fn nsel(&self) -> usize {
        self.sel.iter().filter(|b| **b).count()
    }

    fn clear(&mut self) {
        self.sel.iter_mut().for_each(|b| *b = false);
    }

    /// Mouse down on row `r`. Returns true when this may start a drag of an
    /// existing multi-selection (plain click resolved on mouse up).
    pub fn click(&mut self, r: usize, ctrl: bool, shift: bool) -> bool {
        self.dirty = true;
        if r >= self.list.len() {
            return false;
        }
        if shift {
            let a = self.anchor.unwrap_or(r);
            if !ctrl {
                self.clear();
            }
            for i in a.min(r)..=a.max(r) {
                self.sel[i] = true;
            }
            self.focus = Some(r);
            false
        } else if ctrl {
            self.sel[r] = !self.sel[r];
            self.focus = Some(r);
            self.anchor = Some(r);
            false
        } else if self.sel[r] && self.nsel() > 1 {
            self.focus = Some(r);
            true
        } else {
            self.clear();
            self.sel[r] = true;
            self.focus = Some(r);
            self.anchor = Some(r);
            false
        }
    }

    /// Plain click on a row of a multi-selection (no drag followed).
    pub fn click_up(&mut self, r: usize) {
        self.clear();
        if let Some(b) = self.sel.get_mut(r) {
            *b = true;
        }
        self.anchor = Some(r);
        self.dirty = true;
    }

    /// Keyboard move (shift extends from the anchor).
    pub fn move_to(&mut self, t: usize, shift: bool) {
        if self.list.is_empty() {
            return;
        }
        let t = t.min(self.list.len() - 1);
        if shift {
            let a = self.anchor.unwrap_or(t);
            self.clear();
            for i in a.min(t)..=a.max(t) {
                self.sel[i] = true;
            }
        } else {
            self.clear();
            self.sel[t] = true;
            self.anchor = Some(t);
        }
        self.focus = Some(t);
        self.dirty = true;
        self.ensure_visible(t);
    }

    pub fn select_all(&mut self) {
        self.sel.iter_mut().for_each(|b| *b = true);
        self.dirty = true;
    }

    /// Scroll the page so track `t` is visible.
    pub fn ensure_visible(&mut self, t: usize) {
        let Some(l) = &self.layout else { return };
        let Some((_, r)) = l.items.iter().find(|(it, _)| *it == Item::Track(t)) else { return };
        let (top, bot) = (l.hdr, l.h - px(8.0));
        if r.top - self.scroll < top {
            self.scroll = r.top - top;
        } else if r.bottom - self.scroll > bot {
            self.scroll = r.bottom - bot;
        }
        self.clamp_scroll();
    }

    pub fn clamp_scroll(&mut self) {
        let max = self.layout.as_ref().map_or(0, |l| (l.content_bottom - (l.h - px(8.0))).max(0));
        self.scroll = self.scroll.clamp(0, max);
    }

    pub fn scroll_by(&mut self, d: i32) -> bool {
        let old = self.scroll;
        self.scroll += d;
        self.clamp_scroll();
        if old != self.scroll {
            self.dirty = true;
        }
        old != self.scroll
    }

    /// Page width wanted for page height `h` with at most `max_w` of room
    /// and at least `min_w` (the sleeve's size).
    pub fn layout(&mut self, h: i32, min_w: i32, max_w: i32) {
        let pad = px(14.0);
        let gap = px(18.0);
        let row_h = px(19.0);
        let hdr = px(78.0);
        let col_pref = px(300.0);
        let col_min = px(236.0);
        let mut items: Vec<Item> = Vec::with_capacity(self.list.len() + 4);
        let mut disc = 0u16;
        for (i, t) in self.list.iter().enumerate() {
            if self.multi_disc && t.disc != disc {
                disc = t.disc;
                items.push(Item::Disc(disc));
            }
            items.push(Item::Track(i));
        }
        let fit = ((h - hdr - px(8.0)) / row_h).max(1) as usize;
        let want_cols = items.len().div_ceil(fit).max(1);
        let room = |cols: usize, cw: i32| cols as i32 * cw + (cols as i32 - 1) * gap + 2 * pad;
        let mut cols = want_cols;
        while cols > 1 && room(cols, col_min) > max_w {
            cols -= 1;
        }
        let avail_cw = ((max_w - 2 * pad - (cols as i32 - 1) * gap) / cols as i32).max(px(120.0));
        let min_cw = ((min_w - 2 * pad - (cols as i32 - 1) * gap) / cols as i32).max(px(120.0));
        let col_w = col_pref.min(avail_cw).max(min_cw);
        let w = room(cols, col_w).max(min_w).min(max_w.max(min_w));
        // Column-major, heading never last in a column.
        let per_col = items.len().div_ceil(cols).max(1);
        let mut placed = Vec::with_capacity(items.len());
        let (mut c, mut r) = (0usize, 0usize);
        for (k, it) in items.iter().enumerate() {
            let last_slot = r + 1 == per_col;
            if matches!(it, Item::Disc(_)) && last_slot && k + 1 < items.len() && c + 1 < cols {
                c += 1;
                r = 0;
            }
            if r >= per_col && c + 1 < cols {
                c += 1;
                r = 0;
            }
            let x = pad + c as i32 * (col_w + gap);
            let y = hdr + r as i32 * row_h;
            placed.push((*it, RECT { left: x, top: y, right: x + col_w, bottom: y + row_h }));
            r += 1;
        }
        let content_bottom = placed.iter().map(|p| p.1.bottom).max().unwrap_or(hdr);
        let bh = px(24.0);
        let by = px(45.0);
        let shuffle = RECT { left: w - pad - px(86.0), top: by, right: w - pad, bottom: by + bh };
        let play = RECT { left: shuffle.left - px(8.0) - px(70.0), top: by, right: shuffle.left - px(8.0), bottom: by + bh };
        self.layout = Some(Layout { w, h, hdr, row_h, cols, col_w, per_col, items: placed, content_bottom, play, shuffle });
        self.clamp_scroll();
        self.dirty = true;
    }

    /// What is at page point (x, y).
    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let l = self.layout.as_ref()?;
        if x < 0 || y < 0 || x >= l.w || y >= l.h {
            return None;
        }
        let inr = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if inr(&l.play) {
            return Some(Hit::Play);
        }
        if inr(&l.shuffle) {
            return Some(Hit::Shuffle);
        }
        if y >= l.hdr && y < l.h - px(4.0) {
            let yy = y + self.scroll;
            for (it, r) in &l.items {
                if let Item::Track(i) = it {
                    if x >= r.left && x < r.right && yy >= r.top && yy < r.bottom {
                        let (s0, _) = stars_x(r);
                        let sw = list_star_w();
                        let star = (x >= s0 - px(4.0) && x < s0 + 5 * sw).then(|| (((x - s0).max(0)) / sw + 1).clamp(1, 5) as u8);
                        return Some(Hit::Row(*i, star));
                    }
                }
            }
        }
        Some(Hit::Page)
    }

    /// Rect of track `t` on the page (scrolled), if laid out and visible.
    pub fn row_rect(&self, t: usize) -> Option<RECT> {
        let l = self.layout.as_ref()?;
        let (_, r) = l.items.iter().find(|(it, _)| *it == Item::Track(t))?;
        let r = RECT { top: r.top - self.scroll, bottom: r.bottom - self.scroll, ..*r };
        (r.top >= l.hdr - 2 && r.bottom <= l.h).then_some(r)
    }

    /// Rows (page rects, scrolled) for the cascade: header first, then the
    /// item rows by row index across columns.
    pub fn strips(&self) -> Vec<(f32, RECT)> {
        let Some(l) = &self.layout else { return Vec::new() };
        let mut out = vec![(0.0, RECT { left: 0, top: 0, right: l.w, bottom: l.hdr })];
        for (it, r) in &l.items {
            let top = r.top - self.scroll;
            if top < l.hdr - 1 || top + l.row_h > l.h {
                continue;
            }
            let _ = it;
            let order = ((r.top - l.hdr) / l.row_h) as f32 + (r.left / l.col_w.max(1)) as f32 * 0.35;
            out.push((1.0 + order, RECT { left: r.left - px(4.0), top, right: r.right + px(4.0), bottom: top + l.row_h }));
        }
        out
    }

    /// Draw the page into `d` (opaque, `layout.w`×`layout.h`).
    pub unsafe fn paint(&self, d: &mut Dib, p: &Pal) {
        let Some(l) = &self.layout else { return };
        let dc = d.dc;
        let full = RECT { left: 0, top: 0, right: d.w, bottom: d.h };
        win::fill(dc, &full, p.bg);
        // A faint paper grain: horizontal light falloff from the top.
        let g = crate::gfx::G::new(dc);
        g.rect(0.0, 0.0, d.w as f32, px(70.0) as f32, crate::gfx::Fill::VA(crate::gfx::wa(10), crate::gfx::wa(0)));
        drop(g);
        let pad = px(14.0);
        let big = crate::skin::font(crate::skin::Font::Big);
        let bold = crate::skin::font(crate::skin::Font::Bold);
        let norm = crate::skin::font(crate::skin::Font::Normal);
        let small = crate::skin::font(crate::skin::Font::Small);
        let one = DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX | DT_VCENTER;
        let mut r = RECT { left: pad, top: px(10.0), right: l.w - pad, bottom: px(30.0) };
        win::text(dc, &self.title, &mut r, p.text, big, DT_LEFT | one);
        let right_room = l.play.left - px(10.0);
        let mut r = RECT { left: pad, top: px(31.0), right: l.w - pad, bottom: px(47.0) };
        win::text(dc, &self.artist, &mut r, p.dim, bold, DT_LEFT | one);
        // Meta: as much as fits left of the buttons (genre goes first).
        let room = right_room - pad;
        let mut parts = self.meta.clone();
        let mut meta = parts.join("  \u{00B7}  ");
        while text_w(dc, &meta, norm) > room && parts.len() > 2 {
            parts.remove(if parts.len() > 3 { 1 } else { 0 });
            meta = parts.join("  \u{00B7}  ");
        }
        let mut r = RECT { left: pad, top: px(49.0), right: right_room, bottom: px(64.0) };
        win::text(dc, &meta, &mut r, p.faint, norm, DT_LEFT | one);
        self.paint_button(dc, &l.play, "Play", true, p);
        self.paint_button(dc, &l.shuffle, "Shuffle", false, p);
        let line = RECT { left: pad, top: l.hdr - px(5.0), right: l.w - pad, bottom: l.hdr - px(4.0) };
        win::fill(dc, &line, p.line);
        // Rows (clipped below the header).
        let clip = CreateRectRgn(0, l.hdr - px(2.0), l.w, l.h);
        SelectClipRgn(dc, clip);
        let sw = list_star_w();
        for (it, rr) in &l.items {
            let r0 = RECT { top: rr.top - self.scroll, bottom: rr.bottom - self.scroll, ..*rr };
            if r0.bottom < l.hdr - px(2.0) || r0.top > l.h {
                continue;
            }
            match *it {
                Item::Disc(n) => {
                    let mut t = RECT { left: r0.left + px(2.0), top: r0.top + px(3.0), ..r0 };
                    win::text(dc, &format!("DISC {n}"), &mut t, p.heading, small, DT_LEFT | one);
                    let tw = text_w(dc, &format!("DISC {n}"), small);
                    let ly = r0.top + (l.row_h + px(3.0)) / 2;
                    win::fill(dc, &RECT { left: r0.left + px(10.0) + tw, top: ly, right: r0.right - px(2.0), bottom: ly + 1 }, p.line);
                }
                Item::Track(i) => {
                    let t = &self.list[i];
                    let sel = self.sel.get(i).copied().unwrap_or(false);
                    let hot = matches!(self.hover, Some(Hit::Row(h, _)) if h == i);
                    let back = RECT { left: r0.left - px(4.0), right: r0.right + px(4.0), ..r0 };
                    if sel {
                        let g = crate::gfx::G::new(dc);
                        let c = if self.focused { p.sel } else { mixc(p.sel, p.bg, 0.45) };
                        g.rrect(back.left as f32, back.top as f32 + 0.5, (back.right - back.left) as f32, (back.bottom - back.top) as f32 - 1.0, 4.0, crate::gfx::Fill::Solid(c), None);
                    } else if hot {
                        let g = crate::gfx::G::new(dc);
                        g.rrect(back.left as f32, back.top as f32 + 0.5, (back.right - back.left) as f32, (back.bottom - back.top) as f32 - 1.0, 4.0, crate::gfx::Fill::Solid(p.hover), None);
                    }
                    if self.focused && self.focus == Some(i) && !sel {
                        let g = crate::gfx::G::new(dc);
                        g.rrect_line(back.left as f32 + 0.5, back.top as f32 + 1.0, (back.right - back.left) as f32 - 1.0, (back.bottom - back.top) as f32 - 2.0, 4.0, crate::gfx::argb(p.faint), 1.0);
                    }
                    let (ink, dim) = if sel && self.focused { (p.sel_text, p.sel_dim) } else { (p.text, p.dim) };
                    // Number (the playing row gets the live marker instead).
                    if self.playing != Some(i) {
                        let n = t.no.map(|n| n.to_string()).unwrap_or_else(|| (i + 1).to_string());
                        let mut nr = RECT { left: r0.left, top: r0.top, right: r0.left + px(22.0), bottom: r0.bottom };
                        win::text(dc, &n, &mut nr, dim, norm, DT_RIGHT | one);
                    }
                    let (s0, time_l) = stars_x(&r0);
                    let show_stars = sel || hot || t.stars > 0;
                    let title_r = if show_stars { s0 - px(6.0) } else { time_l - px(6.0) };
                    let mut tr = RECT { left: r0.left + px(30.0), top: r0.top, right: title_r, bottom: r0.bottom };
                    let playing = self.playing == Some(i);
                    win::text(dc, &t.title, &mut tr, if playing && !(sel && self.focused) { p.heading } else { ink }, if playing { bold } else { norm }, DT_LEFT | one);
                    if !t.artist.is_empty() && !t.artist.eq_ignore_ascii_case(&self.artist) {
                        let used = text_w(dc, &t.title, if playing { bold } else { norm });
                        let mut ar = RECT { left: (tr.left + used + px(8.0)).min(title_r), ..tr };
                        win::text(dc, &t.artist, &mut ar, dim, norm, DT_LEFT | one);
                    }
                    if show_stars {
                        let hover_n = match self.hover {
                            Some(Hit::Row(h, Some(n))) if h == i => Some(n),
                            _ => None,
                        };
                        for k in 0..5u8 {
                            let mut sr = RECT { left: s0 + k as i32 * sw, top: r0.top, right: s0 + (k as i32 + 1) * sw, bottom: r0.bottom };
                            let (glyph, c) = match hover_n {
                                Some(n) if k < n => ("\u{2605}", if sel && self.focused { p.sel_text } else { p.heading }),
                                Some(_) => ("\u{2605}", mixc(dim, p.bg, 0.55)),
                                None if k < t.stars => ("\u{2605}", ink),
                                None if sel || hot => ("\u{00B7}", dim),
                                None => ("", ink),
                            };
                            if !glyph.is_empty() {
                                win::text(dc, glyph, &mut sr, c, norm, DT_CENTER | one);
                            }
                        }
                    }
                    let secs = t.dur_ms / 1000;
                    let mut tm = RECT { left: time_l, top: r0.top, right: r0.right, bottom: r0.bottom };
                    win::text(dc, &crate::app::fmt_time(secs), &mut tm, dim, norm, DT_RIGHT | one);
                }
            }
        }
        SelectClipRgn(dc, std::ptr::null_mut());
        DeleteObject(clip as HGDIOBJ);
        // Scroll hint: fade + thin bar when the list does not fit.
        let max = l.content_bottom - (l.h - px(8.0));
        if max > 0 {
            let g = crate::gfx::G::new(dc);
            let fh = px(22.0) as f32;
            if self.scroll < max {
                g.rect(0.0, l.h as f32 - fh, l.w as f32, fh, crate::gfx::Fill::VA(crate::gfx::ca(p.bg, 0), crate::gfx::ca(p.bg, 255)));
            }
            if self.scroll > 0 {
                g.rect(0.0, l.hdr as f32 - px(2.0) as f32, l.w as f32, fh * 0.6, crate::gfx::Fill::VA(crate::gfx::ca(p.bg, 255), crate::gfx::ca(p.bg, 0)));
            }
            drop(g);
            let track_h = (l.h - l.hdr - px(10.0)) as f32;
            let vis = track_h / (track_h + max as f32);
            let th = (track_h * vis).max(px(18.0) as f32);
            let y = l.hdr as f32 + (track_h - th) * (self.scroll as f32 / max as f32);
            let g = crate::gfx::G::new(dc);
            g.rrect((l.w - px(6.0)) as f32, y, px(3.0) as f32, th, 1.5, crate::gfx::Fill::Solid(p.faint), None);
        }
        d.opaque();
    }

    unsafe fn paint_button(&self, dc: HDC, r: &RECT, label: &str, play: bool, p: &Pal) {
        let hit = if play { Hit::Play } else { Hit::Shuffle };
        let hot = self.hover == Some(hit);
        let down = self.pressed == Some(hit);
        let g = crate::gfx::G::new(dc);
        let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let rad = h / 2.0;
        let acc = p.accent;
        use crate::gfx::{argb, ca, wa, Fill};
        if hot {
            g.rrect_a(x - 3.0, y - 3.0, w + 6.0, h + 6.0, rad + 3.0, Fill::Glow(ca(acc, 110), ca(acc, 0), 0.5), None);
        }
        let base = from_c(p.bg);
        let top = to_c(mix(base, [1.0; 3], if down { 0.10 } else { 0.30 }));
        let mid = to_c(mix(base, [1.0; 3], if down { 0.05 } else { 0.14 }));
        let low = to_c(mix(base, [0.0; 3], 0.35));
        let bot = to_c(mix(base, [1.0; 3], 0.04));
        let edge = if hot || play { ca(acc, if hot { 255 } else { 170 }) } else { argb(to_c(mix(base, [1.0; 3], 0.28))) };
        g.rrect_a(x, y, w, h, rad, Fill::Stops([(0.0, argb(top)), (0.5, argb(mid)), (0.5, argb(low)), (1.0, argb(bot))]), Some(edge));
        g.rrect_a(x + 2.0, y + 1.0, w - 4.0, h * 0.45, rad * 0.8, Fill::VA(wa(if down { 20 } else { 60 }), wa(6)), None);
        // Glyph: triangle (play) or crossed arrows (shuffle).
        let k = px(1.0) as f32;
        let ink = if hot { 0xFFFF_FFFFu32 } else { argb(p.text) };
        let gx = x + 12.0 * k;
        let cy = y + h / 2.0;
        if play {
            g.poly_a(&[(gx - 3.0 * k, cy - 5.0 * k), (gx - 3.0 * k, cy + 5.0 * k), (gx + 5.0 * k, cy)], ink);
        } else {
            let (x0, x1) = (gx - 5.0 * k, gx + 4.0 * k);
            g.line_a(x0, cy - 4.0 * k, x1, cy + 4.0 * k, 1.4 * k, ink);
            g.line_a(x0, cy + 4.0 * k, x1, cy - 4.0 * k, 1.4 * k, ink);
            g.poly_a(&[(x1 + 2.5 * k, cy - 4.0 * k), (x1 - 1.5 * k, cy - 6.5 * k), (x1 - 1.5 * k, cy - 1.5 * k)], ink);
            g.poly_a(&[(x1 + 2.5 * k, cy + 4.0 * k), (x1 - 1.5 * k, cy + 1.5 * k), (x1 - 1.5 * k, cy + 6.5 * k)], ink);
        }
        drop(g);
        let mut tr = RECT { left: r.left + px(22.0), top: r.top, right: r.right - px(6.0), bottom: r.bottom };
        let bold = crate::skin::font(crate::skin::Font::Bold);
        win::text(dc, label, &mut tr, if hot { rgb(255, 255, 255) } else { p.text }, bold, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
}

fn mixc(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    to_c(mix(from_c(a), from_c(b), t))
}

fn list_star_w() -> i32 {
    crate::list::star_w()
}

/// (stars left, time left) within a row rect.
fn stars_x(r: &RECT) -> (i32, i32) {
    let time_l = r.right - px(40.0);
    (time_l - px(6.0) - 5 * list_star_w(), time_l)
}

unsafe fn text_w(dc: HDC, s: &str, font: HFONT) -> i32 {
    let old = SelectObject(dc, font as HGDIOBJ);
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE { cx: 0, cy: 0 };
    GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
    SelectObject(dc, old);
    sz.cx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_is_readable_for_any_tint() {
        let tints = [[1.0, 1.0, 0.0], [0.17, 0.61, 1.0], [1.0, 0.1, 0.1], [0.6, 1.0, 0.2], [1.0, 1.0, 1.0], [0.2, 0.2, 0.25]];
        let accents = [[0.17, 0.61, 1.0], [0.55, 0.85, 0.12]];
        for t in tints {
            for a in accents {
                let p = palette(t, a);
                let c = |x: COLORREF| from_c(x);
                assert!(contrast(c(p.text), c(p.bg)) >= 7.0, "text {t:?}");
                assert!(contrast(c(p.dim), c(p.bg)) >= 4.5, "dim {t:?}");
                assert!(contrast(c(p.sel_text), c(p.sel)) >= 4.5, "sel {t:?} {a:?}");
                assert!(contrast(c(p.heading), c(p.bg)) >= 4.5, "heading {t:?}");
            }
        }
    }

    fn trk(i: usize, disc: u16) -> Trk {
        Trk { id: i as i64, title: format!("T{i}"), artist: String::new(), no: Some(i as u16 + 1), disc, dur_ms: 200_000, stars: 0 }
    }

    #[test]
    fn selection_click_ctrl_shift() {
        let mut t = Tracks { sel: vec![false; 6], list: (0..6).map(|i| trk(i, 1)).collect(), ..Tracks::default() };
        t.click(1, false, false);
        t.click(4, false, true);
        assert_eq!(t.selected(), vec![1, 2, 3, 4]);
        t.click(2, true, false);
        assert_eq!(t.selected(), vec![1, 3, 4]);
        // Plain click on a selected row of a multi-selection: resolved on up.
        assert!(t.click(3, false, false));
        t.click_up(3);
        assert_eq!(t.selected(), vec![3]);
        t.move_to(5, true);
        assert_eq!(t.selected(), vec![3, 4, 5]);
    }
}
