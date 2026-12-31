//! Notifications at the bottom right of the main window (the Win32 build's
//! `toast.rs`, `slsk/notify.rs` and `toastfx.rs` in one panel):
//!
//! * the import toast ("Imported 12 songs (Mezzanine by Massive Attack)")
//!   with Undo, Review… (tag changes waiting) and a close box;
//! * the Soulseek "Downloaded: <album>" notification with the artist on a
//!   second line, "9 files from <user>. Add to your library?", Import
//!   (outside watch folders), Show and a close box.
//!
//! Both can show at once (the download card under the import card). Each
//! slides in, hides itself after a while unless the pointer is over it,
//! and fades out.

use crate::skin::{self, Font, RECT};
use lime_ui::{dt, px, rgb, Button, Canvas, Cursor, Event, Fill, Panel, PanelId};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

const TIMER_FRAME: u32 = 1;
const TIMER_CHECK: u32 = 2;
const IMPORT_SHOW: Duration = Duration::from_secs(14);
const NOTIFY_SHOW: Duration = Duration::from_secs(20);
/// After the pointer leaves a card.
const LINGER: Duration = Duration::from_secs(5);
const SLIDE: f32 = 0.18;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Import,
    Download,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Undo,
    Review,
    Import,
    Show,
    Close,
}

#[derive(Clone)]
struct Card {
    kind: Kind,
    text: String,
    detail: String,
    sub: String,
    batch: Option<i64>,
    review: bool,
    problem: bool,
    import: Option<PathBuf>,
    shown: Instant,
    /// Hide at.
    until: Instant,
    /// Fading out since.
    closing: Option<Instant>,
}

#[derive(Default)]
struct St {
    id: Option<PanelId>,
    cards: Vec<Card>,
    hits: Vec<(RECT, usize, Action)>,
    hover: Option<(usize, Action)>,
    inside: Option<usize>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

/// Make the (hidden) panel; called once by `ui::build`.
pub fn create(win: lime_ui::WinId) -> PanelId {
    let id = lime_ui::add_panel(win, Rc::new(RefCell::new(ToastPanel)));
    lime_ui::show(id, false);
    with(|s| s.id = Some(id));
    id
}

fn card_h(c: &Card) -> i32 {
    px(if c.kind == Kind::Download && !c.detail.is_empty() { 80.0 } else { 64.0 })
}

fn card_w() -> i32 {
    px(460.0)
}

/// Main window layout: the stack sits above the status bar, right.
pub fn relayout() {
    let Some((id, h)) = with(|s| (s.id, s.cards.iter().map(|c| card_h(c) + px(8.0)).sum::<i32>())) else { return };
    let Some(id) = id else { return };
    if h == 0 {
        lime_ui::show(id, false);
        return;
    }
    let (cw, _) = crate::ui::window_size();
    let f = skin::frame();
    let w = card_w().min(cw - px(24.0));
    let bottom = f.bot_top - px(10.0);
    lime_ui::set_rect(id, RECT::new(cw - w - px(14.0), bottom - h, cw - px(14.0), bottom));
    lime_ui::show(id, true);
    lime_ui::invalidate(id);
}

fn put(card: Card) {
    let id = with(|s| {
        s.cards.retain(|c| c.kind != card.kind);
        // The import card above the download card.
        s.cards.push(card);
        s.cards.sort_by_key(|c| c.kind == Kind::Download);
        s.hover = None;
        s.id
    })
    .flatten();
    relayout();
    if let Some(id) = id {
        lime_ui::set_timer(id, TIMER_FRAME, 16);
        lime_ui::set_timer(id, TIMER_CHECK, 500);
    }
}

/// Import toast: `text` for import `batch` (Undo), with Review… when
/// `review`.
pub fn show(text: &str, sub: &str, batch: Option<i64>, review: bool) {
    show_icon(text, sub, batch, review, false);
}

/// Something went wrong ("Import failed"): the red cross icon.
pub fn show_problem(text: &str, sub: &str) {
    show_icon(text, sub, None, false, true);
}

fn show_icon(text: &str, sub: &str, batch: Option<i64>, review: bool, problem: bool) {
    let now = Instant::now();
    put(Card { kind: Kind::Import, text: text.into(), detail: String::new(), sub: sub.into(), batch, review, problem, import: None, shown: now, until: now + IMPORT_SHOW, closing: None });
}

/// "Downloaded: <album>": bold `text`, an optional `detail` line (the
/// artist), then `sub` next to the buttons; `import` = folder offered for
/// import.
pub fn notify(text: &str, detail: &str, sub: &str, import: Option<PathBuf>) {
    let now = Instant::now();
    put(Card { kind: Kind::Download, text: text.into(), detail: detail.into(), sub: sub.into(), batch: None, review: false, problem: false, import, shown: now, until: now + NOTIFY_SHOW, closing: None });
}

fn close(kind: Kind) {
    let id = with(|s| {
        for c in s.cards.iter_mut().filter(|c| c.kind == kind && c.closing.is_none()) {
            c.closing = Some(Instant::now());
        }
        s.id
    })
    .flatten();
    if let Some(id) = id {
        lime_ui::set_timer(id, TIMER_FRAME, 16);
    }
}

pub fn hide() {
    close(Kind::Import);
}

pub fn hide_notify() {
    close(Kind::Download);
}

/// Slide-in / fade-out progress of a card: (offset 0..1 from the right,
/// opacity).
fn motion(c: &Card) -> (f32, f32) {
    let t = (c.shown.elapsed().as_secs_f32() / SLIDE).min(1.0);
    let ease = 1.0 - (1.0 - t).powi(3);
    let a = match c.closing {
        Some(at) => 1.0 - (at.elapsed().as_secs_f32() / SLIDE).min(1.0),
        None => 1.0,
    };
    (1.0 - ease, a * ease.max(0.3))
}

fn paint(g: &mut Canvas) {
    let sk = skin::cur();
    let cr = g.bounds();
    let Some(cards) = with(|s| s.cards.clone()) else { return };
    let hover = with(|s| s.hover).flatten();
    let mut hits = Vec::new();
    let mut y = 0;
    for (ci, c) in cards.iter().enumerate() {
        let h = card_h(c);
        let (off, alpha) = motion(c);
        let x0 = (off * cr.width() as f32) as i32;
        let w = cr.width();
        g.faded(alpha, |g| {
            g.translate(x0 as f32, y as f32);
            let k = px(1.0) as f32;
            g.rrect_a(1.0, 2.0, w as f32 - 2.0, h as f32, px(8.0) as f32, Fill::A(lime_ui::ka(110)), None);
            g.rrect(0.0, 0.0, w as f32, h as f32, px(7.0) as f32, Fill::Stops([(0.0, lime_ui::argb(rgb(0x34, 0x3A, 0x38))), (0.48, lime_ui::argb(rgb(0x1C, 0x20, 0x1F))), (0.52, lime_ui::argb(rgb(0x0E, 0x10, 0x10))), (1.0, lime_ui::argb(rgb(0x06, 0x07, 0x07)))]), Some(skin::mix(sk.accent, rgb(0, 0, 0), 0.45)));
            let (bx, by, d) = (px(12.0) as f32, (h as f32 - 26.0 * k) / 2.0, 26.0 * k);
            if c.problem {
                crate::status::icon_failed(g, bx, by, d);
            } else {
                crate::status::icon_check(g, bx, by, d);
            }
            let mut x = w - px(10.0);
            let close = RECT::new(x - px(18.0), px(6.0), x, px(24.0));
            let cc = if hover == Some((ci, Action::Close)) { sk.row_text } else { sk.dim };
            g.line((close.left + px(5.0)) as f32, (close.top + px(5.0)) as f32, (close.right - px(5.0)) as f32, (close.bottom - px(5.0)) as f32, 1.6 * k, cc);
            g.line((close.right - px(5.0)) as f32, (close.top + px(5.0)) as f32, (close.left + px(5.0)) as f32, (close.bottom - px(5.0)) as f32, 1.6 * k, cc);
            hits.push((close.offset(x0, y), ci, Action::Close));
            x -= px(24.0);
            let mut link = |g: &mut Canvas, label: &str, act: Action, primary: bool| {
                let wd = crate::slsk::draw::measure(label, Font::Bold) + px(20.0);
                let r = RECT::new(x - wd, h - px(29.0), x, h - px(8.0));
                let hot = hover == Some((ci, act));
                let (top, bot, ink) = if primary {
                    (if hot { sk.accent_hi } else { skin::mix(sk.accent, rgb(0x10, 0x10, 0x10), 0.2) }, sk.accent_lo, rgb(0x0A, 0x12, 0x04))
                } else {
                    (skin::mix(rgb(0x30, 0x34, 0x33), rgb(255, 255, 255), if hot { 0.18 } else { 0.06 }), rgb(0x1A, 0x1D, 0x1C), rgb(0xE8, 0xEC, 0xE6))
                };
                g.rrect(r.left as f32, r.top as f32, wd as f32, r.height() as f32, px(10.0) as f32, Fill::Vertical(top, bot), None);
                let mut tr = r;
                g.text(label, &mut tr, ink, skin::font(Font::Bold), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
                hits.push((r.offset(x0, y), ci, act));
                x = r.left - px(6.0);
            };
            match c.kind {
                Kind::Import => {
                    if c.batch.is_some() {
                        link(g, "Undo", Action::Undo, true);
                    }
                    if c.review {
                        link(g, "Review\u{2026}", Action::Review, true);
                    }
                }
                Kind::Download => {
                    if c.import.is_some() {
                        link(g, "Import", Action::Import, true);
                    }
                    link(g, "Show", Action::Show, false);
                }
            }
            let tx = px(48.0);
            let flags = dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX;
            let mut t = RECT::new(tx, px(9.0), w - px(34.0), px(29.0));
            g.text(&c.text, &mut t, rgb(0xF2, 0xF6, 0xF0), skin::font(Font::Bold), flags);
            if !c.detail.is_empty() {
                let mut d = RECT::new(tx, px(28.0), w - px(34.0), px(46.0));
                g.text(&c.detail, &mut d, rgb(0xC8, 0xCE, 0xC6), skin::font(Font::Normal), flags);
            }
            let mut s = RECT::new(tx, h - px(32.0), x - px(4.0), h - px(10.0));
            g.text(&c.sub, &mut s, skin::mix(sk.accent, rgb(0xFF, 0xFF, 0xFF), 0.35), skin::font(Font::Normal), flags);
            g.reset_translation();
        });
        y += h + px(8.0);
    }
    with(|s| s.hits = hits);
}

fn hit(x: i32, y: i32) -> Option<(usize, Action)> {
    with(|s| s.hits.iter().find(|(r, _, _)| r.contains(x, y)).map(|h| (h.1, h.2))).flatten()
}

fn card_at(y: i32) -> Option<usize> {
    with(|s| {
        let mut top = 0;
        for (i, c) in s.cards.iter().enumerate() {
            let h = card_h(c);
            if y >= top && y < top + h {
                return Some(i);
            }
            top += h + px(8.0);
        }
        None
    })
    .flatten()
}

fn act(ci: usize, a: Action) {
    let Some(c) = with(|s| s.cards.get(ci).cloned()).flatten() else { return };
    match a {
        Action::Close => close(c.kind),
        Action::Undo => {
            close(c.kind);
            if let Some(b) = c.batch {
                crate::importer::undo(b);
            }
        }
        Action::Review => {
            close(c.kind);
            if let Some(b) = c.batch {
                crate::dlg::review::open(b);
            }
        }
        Action::Import => {
            close(c.kind);
            if let Some(d) = c.import {
                crate::slsk::import_folder(d);
            }
        }
        Action::Show => {
            close(c.kind);
            crate::slsk::show_transfers();
        }
    }
}

struct ToastPanel;

impl Panel for ToastPanel {
    fn paint(&mut self, c: &mut Canvas) {
        paint(c);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match e {
            Event::Timer(TIMER_FRAME) => {
                // Animate while a card slides or fades; drop faded cards.
                let (moving, gone) = with(|s| {
                    let gone = s.cards.iter().any(|c| c.closing.is_some_and(|t| t.elapsed().as_secs_f32() >= SLIDE));
                    s.cards.retain(|c| !c.closing.is_some_and(|t| t.elapsed().as_secs_f32() >= SLIDE));
                    let moving = s.cards.iter().any(|c| c.shown.elapsed().as_secs_f32() < SLIDE || c.closing.is_some());
                    (moving, gone)
                })
                .unwrap_or((false, false));
                if gone {
                    relayout();
                }
                if !moving {
                    lime_ui::kill_timer(id, TIMER_FRAME);
                }
                lime_ui::invalidate(id);
            }
            Event::Timer(TIMER_CHECK) => {
                let now = Instant::now();
                let due: Vec<Kind> = with(|s| s.cards.iter().enumerate().filter(|(i, c)| c.closing.is_none() && now >= c.until && s.inside != Some(*i)).map(|(_, c)| c.kind).collect()).unwrap_or_default();
                for k in due {
                    close(k);
                }
                if with(|s| s.cards.is_empty()).unwrap_or(true) {
                    lime_ui::kill_timer(id, TIMER_CHECK);
                }
            }
            Event::MouseMove { x, y, .. } => {
                let h = hit(*x, *y);
                let inside = card_at(*y);
                let changed = with(|s| {
                    // Leaving a card: it stays a little longer.
                    if s.inside != inside {
                        if let Some(c) = s.inside.and_then(|i| s.cards.get_mut(i)) {
                            c.until = c.until.max(Instant::now() + LINGER);
                        }
                        s.inside = inside;
                    }
                    std::mem::replace(&mut s.hover, h) != h
                })
                .unwrap_or(false);
                lime_ui::set_cursor(if h.is_some() { Cursor::Pointer } else { Cursor::Default });
                if changed {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseLeave => {
                with(|s| {
                    if let Some(c) = s.inside.and_then(|i| s.cards.get_mut(i)) {
                        c.until = c.until.max(Instant::now() + LINGER);
                    }
                    s.inside = None;
                    s.hover = None;
                });
                lime_ui::set_cursor(Cursor::Default);
                lime_ui::invalidate(id);
            }
            Event::MouseDown { button: Button::Left, x, y, .. } => {
                if let Some((ci, a)) = hit(*x, *y) {
                    act(ci, a);
                }
            }
            _ => return false,
        }
        true
    }
}
