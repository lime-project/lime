//! "Missing" view (sidebar ▸ LIBRARY ▸ Missing): albums whose MusicBrainz
//! release has songs the library lacks, with a have/total bar, the missing
//! tracks (expandable), Change Release / Dismiss / Copy, and one button per
//! registered acquire provider (lime_ops::missing::acquire). Optional
//! discography gaps per artist below.
//!
//! The check runs on a worker thread with its own database connection;
//! progress is polled by the UI timer, Cancel stops it after the current
//! album. Network use follows Preferences ▸ Online ▸ Library lookups; when
//! off, only cached MusicBrainz data is used.

//!
//! Ported from the Win32 build's `missing_view.rs` (drawn with lime-ui, an
//! overlay scroll bar).

use crate::app::{self, Source};
use crate::skin::{self, Font, COLORREF, RECT};
use lime_art::ThumbSize;
use lime_db::Db;
use lime_ops::mb::{Fetcher, ReleaseSummary};
use lime_ops::missing::{self, acquire, AlbumReport, ArtistGaps, MissingItem};
use lime_ui::{dt, px, rgb, vk, wa, Button, Canvas, Cursor, Event, Fill, Panel, PanelId, Wheel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Check,
    Cancel,
    Gaps,
    CopyAll,
    Prefs,
    Card(usize),
    Change(usize),
    Dismiss(usize),
    Copy(usize),
    Acquire(usize, usize),
    GapAcquire(usize, usize),
    CopyGaps,
    Restore,
    // wish: a card's "Found on Soulseek" row.
    FoundShow(usize),
    FoundDownload(usize),
    FoundDetails(usize),
}

#[derive(Default)]
struct St {
    id: Option<PanelId>,
    size: (i32, i32),
    thumb_drag: Option<(i32, i32)>,
    /// The pointer in window coordinates (menus open there).
    pointer: (i32, i32),
    /// Shift was down for the last click (Check Library: refresh all).
    shift: bool,
    reports: Vec<AlbumReport>,
    gaps: Vec<ArtistGaps>,
    show_gaps: bool,
    expanded: HashSet<String>,
    paths: HashMap<i64, Option<String>>,
    scroll: i32,
    content_h: i32,
    hits: Vec<(RECT, Hit)>,
    hover: Option<Hit>,
    loaded: bool,
    /// Last check summary / action message.
    note: String,
    dismissed: usize,
    /// wish: cards whose find Details are open (album keys).
    found_open: HashSet<String>,
}

/// Worker progress shared with the UI timer.
#[derive(Default, Clone)]
struct Progress {
    running: bool,
    done: usize,
    total: usize,
    album: String,
    what: &'static str,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
type Done = Box<dyn FnOnce() + Send>;
static DONE: Mutex<Vec<Done>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

/// Make the (hidden) view; called once by `ui::build`.
pub fn create(win: lime_ui::WinId) -> PanelId {
    let id = lime_ui::add_panel(win, Rc::new(RefCell::new(MissingPanel)));
    lime_ui::show(id, false);
    with(|s| s.id = Some(id));
    id
}

pub fn shown() -> bool {
    app::source() == Source::Missing
}

pub fn refresh() {
    if let Some(id) = with(|s| s.id).flatten() {
        lime_ui::invalidate(id);
    }
}

/// Lookups allowed by the user (Preferences ▸ Online ▸ Library lookups).
pub fn lookups_on() -> bool {
    app::settings().online.library
}

/// Called when the view is selected: show the stored results.
pub fn on_show() {
    let first = with(|s| !s.loaded).unwrap_or(false);
    if first {
        load_stored();
    }
    refresh();
}

fn load_stored() {
    let (reports, dismissed) = app::with(|a| {
        let r = missing::stored_incomplete(&a.db).unwrap_or_default();
        let d = a.db.album_mb_all().map(|v| v.iter().filter(|m| m.dismissed).count()).unwrap_or(0);
        (r, d)
    })
    .unwrap_or_default();
    with(|s| {
        s.reports = reports;
        s.dismissed = dismissed;
        s.loaded = true;
        if s.note.is_empty() && !s.reports.is_empty() {
            s.note = format!("{} albums with missing songs (from the last check)", s.reports.len());
        }
    });
    sidebar_label();
}

fn sidebar_label() {
    crate::status::kick();
    crate::ui::sidebar_refresh();
}

/// Sidebar text (the count shows as a badge, see [`side_status`]).
pub fn label() -> String {
    "Missing".into()
}

/// status: sidebar badge (albums with gaps, once known) and a spinner
/// with progress while the check runs.
pub fn side_status() -> Option<crate::status::Indicator> {
    let prog = PROGRESS.lock().ok().and_then(|p| p.as_ref().filter(|p| p.running).map(|p| (p.done, p.total)));
    let known = with(|s| s.loaded.then_some(s.reports.len())).flatten();
    // wish: plus the albums found on Soulseek.
    crate::slsk::wish::with_found(indicator(known, prog), if known.is_some() { crate::slsk::wish::found_count() } else { 0 })
}

/// wish: a one-line message in the header (e.g. what the wishlist found).
pub fn set_note(msg: &str) {
    with(|s| s.note = msg.to_string());
    refresh();
}

/// wish: debug/screenshots: open the find Details of an album.
pub fn demo_found_details(key: &str) {
    with(|s| s.found_open.insert(key.to_string()));
    refresh();
}

/// The Missing row's indicator from (albums with gaps, check progress).
pub fn indicator(known: Option<usize>, prog: Option<(usize, usize)>) -> Option<crate::status::Indicator> {
    let badge = known.and_then(crate::status::count_badge);
    let mut tip = match known {
        Some(0) => "No albums with missing songs (last check)".to_string(),
        Some(n) => format!("{n} album{} with missing songs", if n == 1 { "" } else { "s" }),
        None => String::new(),
    };
    let (spin, pct) = match prog {
        Some((d, t)) => {
            if !tip.is_empty() {
                tip.push('\n');
            }
            tip.push_str(&if t > 0 { format!("Checking your albums\u{2026} {d} of {t}") } else { "Checking your albums\u{2026}".into() });
            (true, (t > 0).then(|| (d * 100 / t).min(100) as u8))
        }
        None => (false, None),
    };
    if badge.is_none() && !spin && tip.is_empty() {
        return None;
    }
    Some(crate::status::Indicator { badge, spin, pct, tip, ..Default::default() })
}

// ---------------------------------------------------------------- worker --

fn running() -> bool {
    PROGRESS.lock().unwrap().as_ref().is_some_and(|p| p.running)
}

/// Run `work` with its own DB connection and (when allowed) network on a
/// worker thread; the closure it returns runs on the UI thread.
fn spawn(what: &'static str, work: impl FnOnce(&Db, &Fetcher) -> Done + Send + 'static) {
    if running() {
        return;
    }
    CANCEL.store(false, Ordering::SeqCst);
    *PROGRESS.lock().unwrap() = Some(Progress { running: true, what, ..Default::default() });
    let proxy = lime_ui::proxy();
    let online = lookups_on();
    let path = app::db_path();
    refresh();
    std::thread::Builder::new()
        .name("lime missing".into())
        .spawn(move || {
            let client = lime_rip::online::HttpClient::new(std::time::Duration::from_secs(20));
            let get = |u: &str| client.get(u);
            let f = if online { Fetcher::online(&get, false) } else { Fetcher::offline() };
            let done: Done = match Db::open(&path) {
                Ok(db) => work(&db, &f),
                Err(e) => {
                    let m = format!("Could not open the library database:\n{e}");
                    Box::new(move || crate::ui::message(&m))
                }
            };
            if let Some(p) = PROGRESS.lock().unwrap().as_mut() {
                p.running = false;
            }
            DONE.lock().unwrap().push(done);
            if let Some(p) = &proxy {
                p.post(Box::new(crate::ui::Msg::Missing));
            }
        })
        .expect("spawn missing worker");
}

fn set_progress(done: usize, total: usize, album: &str) {
    if let Some(p) = PROGRESS.lock().unwrap().as_mut() {
        p.done = done;
        p.total = total;
        p.album = album.to_string();
    }
}

/// UI thread: run finished work.
pub fn on_worker() {
    let jobs: Vec<Done> = std::mem::take(&mut *DONE.lock().unwrap());
    for j in jobs {
        j();
    }
    refresh();
}

/// UI timer: repaint while a check runs.
pub fn poll() {
    if shown() && PROGRESS.lock().unwrap().is_some() {
        refresh();
    }
}

/// Library ▸ Find Missing Tracks / the Check button.
pub fn check(refresh_all: bool) {
    if running() {
        return;
    }
    if !lookups_on() && !refresh_all {
        // Offline: still useful with cached data; say so.
        with(|s| s.note = "Library lookups are off. Using MusicBrainz data cached earlier only.".into());
    }
    spawn("Checking albums", move |db, f| {
        let opts = missing::ScanOptions { refresh: refresh_all, min_tracks: 3, ..Default::default() };
        let res = missing::scan(db, f, &opts, &CANCEL, |p| set_progress(p.done, p.total, &p.album));
        Box::new(move || {
            match res {
                Ok(sum) => {
                    let mut note = format!("{} albums with missing songs, {} complete", sum.incomplete.len(), sum.complete);
                    if sum.no_match > 0 {
                        note.push_str(&format!(", {} not found on MusicBrainz", sum.no_match));
                    }
                    if sum.offline > 0 {
                        note.push_str(&format!(", {} not checked (library lookups are off)", sum.offline));
                    }
                    if !sum.errors.is_empty() {
                        note.push_str(&format!(", {} failed ({})", sum.errors.len(), sum.errors[0].1));
                    }
                    if sum.cancelled {
                        note.push_str(" (stopped)");
                    }
                    let mut reps = sum.incomplete;
                    reps.sort_by(|a, b| (a.artist.to_lowercase(), a.album.to_lowercase()).cmp(&(b.artist.to_lowercase(), b.album.to_lowercase())));
                    with(|s| {
                        s.reports = reps;
                        s.note = note;
                        s.loaded = true;
                        s.dismissed = sum.dismissed;
                        s.scroll = s.scroll.min(s.content_h);
                    });
                }
                Err(e) => with(|s| s.note = format!("The check failed: {e}")).unwrap_or(()),
            }
            *PROGRESS.lock().unwrap() = None;
            sidebar_label();
            crate::grid::tracks_changed();
            crate::slsk::wish::reports_changed(); // wish: re-plan, drop completed
        })
    });
}

fn load_gaps() {
    spawn("Looking up discographies", |db, f| {
        let res = missing::discography_gaps(db, f, None, &CANCEL, |i, n, a| set_progress(i, n, a));
        Box::new(move || {
            *PROGRESS.lock().unwrap() = None;
            match res {
                Ok(g) => with(|s| {
                    s.note = format!("{} artists have albums or EPs you have none of", g.len());
                    s.gaps = g;
                    s.show_gaps = true;
                }),
                Err(e) => with(|s| s.note = format!("Discography lookup failed: {e}")),
            };
        })
    });
}

fn change_release(i: usize) {
    let Some(rep) = with(|s| s.reports.get(i).cloned()).flatten() else { return };
    spawn("Loading editions", move |db, f| {
        let alts = missing::alternatives(db, f, &rep);
        Box::new(move || {
            *PROGRESS.lock().unwrap() = None;
            match alts {
                Ok(v) if !v.is_empty() => pick_release(rep, v),
                Ok(_) => crate::ui::message("MusicBrainz lists no other editions of this album."),
                Err(e) => crate::ui::message(&format!("Could not load the editions:\n{e}\n\nTurn on Preferences \u{25B8} Online \u{25B8} Library lookups to fetch them.")),
            }
        })
    });
}

fn pick_release(rep: AlbumReport, alts: Vec<ReleaseSummary>) {
    let items: Vec<String> = alts
        .iter()
        .map(|a| {
            let cur = if a.id == rep.release.id { "\u{2713} " } else { "" };
            format!("{cur}{}: {}", a.title, a.describe())
        })
        .collect();
    // A menu of the editions at the pointer.
    let (x, y) = with(|s| s.pointer).unwrap_or((0, 0));
    let menu: Vec<crate::popup::Item> = items
        .iter()
        .enumerate()
        .map(|(k, t)| {
            let (rep, alts) = (rep.clone(), alts.clone());
            crate::popup::Item::new(t.clone(), move || use_release(&rep, &alts[k].id))
        })
        .collect();
    crate::popup::popup(x, y, menu);
}

fn use_release(rep: &AlbumReport, id: &str) {
    let id = id.to_string();
    if id == rep.release.id {
        return;
    }
    let key = rep.album_key.clone();
    spawn("Matching edition", move |db, f| {
        let res = missing::change_release(db, f, &key, &id);
        Box::new(move || {
            *PROGRESS.lock().unwrap() = None;
            match res {
                Ok(Ok(r)) => with(|s| {
                    s.note = format!("{} is now matched to {} ({} of {})", r.album, r.release.describe(), r.have, r.total);
                    match s.reports.iter().position(|x| x.album_key == r.album_key) {
                        Some(p) if r.is_incomplete() => s.reports[p] = r,
                        Some(p) => {
                            s.reports.remove(p);
                        }
                        None if r.is_incomplete() => s.reports.push(r),
                        None => {}
                    }
                })
                .unwrap_or(()),
                Ok(Err(e)) => crate::ui::message(&format!("Could not load that release:\n{e}")),
                Err(e) => crate::ui::message(&format!("Could not change the release:\n{e}")),
            }
            sidebar_label();
            crate::grid::tracks_changed();
            crate::slsk::wish::reports_changed(); // wish
        })
    });
}

fn dismiss(i: usize) {
    let Some(key) = with(|s| s.reports.get(i).map(|r| r.album_key.clone())).flatten() else { return };
    app::with(|a| a.db.album_mb_dismiss(&key, true));
    with(|s| {
        if i < s.reports.len() {
            let r = s.reports.remove(i);
            s.note = format!("Dismissed {} - {}. Use \u{201C}Show dismissed\u{201D} to bring it back.", r.artist, r.album);
            s.dismissed += 1;
        }
    });
    sidebar_label();
    crate::slsk::wish::reports_changed(); // wish: a dismissed album leaves the wishlist
}

fn restore_dismissed() {
    app::with(|a| {
        for m in a.db.album_mb_all().unwrap_or_default().into_iter().filter(|m| m.dismissed) {
            let _ = a.db.album_mb_dismiss(&m.album_key, false);
        }
    });
    with(|s| s.dismissed = 0);
    load_stored();
    crate::slsk::wish::reports_changed(); // wish
}

// -------------------------------------------------------------- clipboard --

pub fn copy_text(s: &str) {
    lime_ui::sys::set_clipboard_text(s);
}

fn acquire(provider: usize, items: Vec<MissingItem>) {
    let Some(p) = acquire::providers().get(provider).cloned() else { return };
    let msg = match p.acquire(items) {
        Ok(m) => m,
        Err(e) => format!("{}: {e}", p.label()),
    };
    with(|s| s.note = msg);
    refresh();
}

// ----------------------------------------------------------------- paint --

const HEAD_H: f32 = 74.0;
const CARD_H: f32 = 88.0;
const ROW_H: f32 = 20.0;
/// wish: the "Found on Soulseek" row of a card.
const FOUND_H: f32 = 30.0;

struct Btn {
    label: String,
    hit: Hit,
    enabled: bool,
    primary: bool,
}

/// Glossy pill button; returns its width.
fn button(g: &mut Canvas, x: i32, y: i32, b: &Btn, hot: bool, hits: &mut Vec<(RECT, Hit)>, scroll: i32) -> i32 {
    let sk = skin::cur();
    let font = skin::font(Font::Normal);
    let (bw, bh) = (lime_ui::measure(&b.label, font).0 + px(22.0), px(22.0));
    let (top, bot, ink) = if !b.enabled {
        (skin::mix(sk.list_bg, sk.row_text, 0.08), skin::mix(sk.list_bg, sk.row_text, 0.04), sk.dim)
    } else if b.primary {
        (if hot { sk.accent_hi } else { sk.accent }, sk.accent_lo, rgb(0x0A, 0x12, 0x04))
    } else {
        let base = skin::mix(sk.list_bg, sk.row_text, if hot { 0.22 } else { 0.14 });
        (base, skin::mix(sk.list_bg, sk.row_text, 0.06), sk.row_text)
    };
    g.rrect(x as f32, y as f32, bw as f32, bh as f32, px(11.0) as f32, Fill::Vertical(top, bot), Some(skin::mix(sk.list_bg, gfx_black(), 0.5)));
    // Gloss on the upper half.
    if !skin::is_flat() {
        g.rrect(x as f32 + 1.0, y as f32 + 1.0, bw as f32 - 2.0, (bh / 2) as f32, px(10.0) as f32, Fill::VA(wa(if b.enabled { 46 } else { 14 }), wa(6)), None);
    }
    let mut r = RECT { left: x, top: y, right: x + bw, bottom: y + bh };
    g.text(&b.label, &mut r, ink, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
    if b.enabled {
        hits.push((RECT { left: x, top: y + scroll, right: x + bw, bottom: y + bh + scroll }, b.hit));
    }
    bw
}

fn gfx_black() -> COLORREF {
    rgb(0, 0, 0)
}

/// Right-aligned row of buttons ending at `right`; returns the left edge.
fn buttons_right(g: &mut Canvas, right: i32, y: i32, bs: &[Btn], hover: Option<Hit>, hits: &mut Vec<(RECT, Hit)>, scroll: i32) -> i32 {
    // Measure first (draw left to right).
    let font = skin::font(Font::Normal);
    let widths: Vec<i32> = bs.iter().map(|b| lime_ui::measure(&b.label, font).0 + px(22.0)).collect();
    let gap = px(6.0);
    let total: i32 = widths.iter().sum::<i32>() + gap * (bs.len() as i32 - 1).max(0);
    let mut x = right - total;
    let left = x;
    for b in bs {
        x += button(g, x, y, b, hover == Some(b.hit), hits, scroll) + gap;
    }
    left
}

fn paint(g: &mut Canvas) {
    let sk = skin::cur();
    let prog = PROGRESS.lock().unwrap().clone();
    let providers = acquire::providers();
    let lookups = lookups_on();
    // wish: finds and the wishlist line (before borrowing our state).
    let found = crate::slsk::wish::found_views();
    let wish_line = crate::slsk::wish::status_line();
    let cr = g.bounds();
    g.fill(&cr, sk.list_bg);
    {
        let Some(()) = with(|s| {
            s.size = (cr.width(), cr.height());
            s.hits.clear();
            let mut hits = std::mem::take(&mut s.hits);
            let scroll = s.scroll;
            let m = px(16.0);
            let (w_, h_) = (cr.right, cr.bottom);
            let mut y = px(HEAD_H) - scroll;

            // ---- cards
            let cover = px(64.0);
            for (i, r) in s.reports.iter().enumerate() {
                let open = s.expanded.contains(&r.album_key);
                let rows = if open { r.missing.len() as i32 + i32::from(!r.extras.is_empty()) } else { 0 };
                // wish: the find row (and its Details).
                let fv = found.get(&r.album_key);
                let fopen = fv.is_some() && s.found_open.contains(&r.album_key);
                let fh = fv.map(|f| px(FOUND_H) + if fopen { f.details.len() as i32 * px(ROW_H) + px(4.0) } else { 0 }).unwrap_or(0);
                let ch = px(CARD_H) + fh + if open { rows * px(ROW_H) + px(10.0) } else { 0 };
                if y + ch >= 0 && y < h_ {
                    let card = RECT { left: m - px(6.0), top: y, right: w_ - m + px(6.0), bottom: y + ch - px(6.0) };
                    let hot = matches!(s.hover, Some(Hit::Card(k)) if k == i);
                    let base = if i % 2 == 0 { sk.stripe } else { sk.list_bg };
                    g.rrect(card.left as f32, card.top as f32, (card.right - card.left) as f32, (card.bottom - card.top) as f32, px(8.0) as f32, Fill::Vertical(skin::mix(base, sk.row_text, if hot { 0.07 } else { 0.035 }), base), Some(skin::mix(sk.list_bg, gfx_black(), 0.45)));
                    hits.push((RECT { left: card.left, top: card.top + scroll, right: card.right, bottom: y + px(CARD_H) - px(6.0) + scroll }, Hit::Card(i)));
                    // Cover.
                    let (cx, cy) = (m + px(14.0), y + px(8.0));
                    let path = path_of_cached(&s.paths, r.first_track);
                    let thumb = path.as_deref().and_then(|p| crate::art::image(p, ThumbSize::for_px(cover as u32)));
                    g.rrect(cx as f32 - 1.0, cy as f32 - 1.0, (cover + 2) as f32, (cover + 2) as f32, 3.0, Fill::Solid(gfx_black()), None);
                    match &thumb {
                        Some(t) => {
                            let (dx, dy, dw, dh) = lime_ui::fit(t.width(), t.height(), cx, cy, cover, cover);
                            g.image(t, &RECT::xywh(dx, dy, dw, dh));
                        }
                        None => {
                            g.rrect(cx as f32, cy as f32, cover as f32, cover as f32, 2.0, Fill::Vertical(skin::mix(sk.list_bg, sk.tint, 0.5), sk.tint_deep), None);
                            let k = px(1.0) as f32;
                            let (nx, ny) = ((cx + cover / 2) as f32, (cy + cover / 2) as f32);
                            g.ellipse(nx - 9.0 * k, ny + 2.0 * k, 9.0 * k, 7.0 * k, Fill::A(wa(90)), None);
                            g.rrect(nx - 1.5 * k, ny - 12.0 * k, 2.4 * k, 16.0 * k, 0.5, Fill::A(wa(90)), None);
                        }
                    }
                    // Disclosure.
                    let k = px(1.0) as f32;
                    let (dx, dy) = ((cx + cover + px(14.0)) as f32, (cy + px(9.0)) as f32);
                    if open {
                        g.poly(&[(dx - 4.0 * k, dy - 2.0 * k), (dx + 4.0 * k, dy - 2.0 * k), (dx, dy + 3.0 * k)], sk.dim);
                    } else {
                        g.poly(&[(dx - 2.0 * k, dy - 4.0 * k), (dx - 2.0 * k, dy + 4.0 * k), (dx + 3.0 * k, dy)], sk.dim);
                    }
                    // Text.
                    let tx = cx + cover + px(24.0);
                    let btn_y = cy + px(2.0);
                    let mut bs = vec![
                        Btn { label: "Change Release".into(), hit: Hit::Change(i), enabled: true, primary: false },
                        Btn { label: "Dismiss".into(), hit: Hit::Dismiss(i), enabled: true, primary: false },
                        Btn { label: "Copy".into(), hit: Hit::Copy(i), enabled: true, primary: false },
                    ];
                    for (pi, p) in providers.iter().enumerate() {
                        bs.push(Btn { label: p.label(), hit: Hit::Acquire(i, pi), enabled: p.available(), primary: true });
                    }
                    let bl = buttons_right(g, w_ - m - px(8.0), btn_y, &bs, s.hover, &mut hits, scroll);
                    let tr_right = (bl - px(12.0)).max(tx + px(120.0));
                    let mut tr = RECT { left: tx, top: cy - px(1.0), right: tr_right, bottom: cy + px(18.0) };
                    g.text(if r.album.is_empty() { "Unknown Album" } else { &r.album }, &mut tr, sk.row_text, skin::font(Font::Bold), dt::LEFT | dt::SINGLELINE | dt::END_ELLIPSIS);
                    let mut ar = RECT { left: tx, top: cy + px(17.0), right: tr_right, bottom: cy + px(34.0) };
                    g.text(&r.artist, &mut ar, skin::mix(sk.row_text, sk.list_bg, 0.2), skin::font(Font::Normal), dt::LEFT | dt::SINGLELINE | dt::END_ELLIPSIS);
                    let mut rel = format!("MusicBrainz: {}", r.release.describe());
                    if r.source == missing::Source::Pinned {
                        rel.push_str("  (your choice)");
                    }
                    let mut rr = RECT { left: tx, top: cy + px(33.0), right: tr_right, bottom: cy + px(48.0) };
                    g.text(&rel, &mut rr, sk.dim, skin::font(Font::Normal), dt::LEFT | dt::SINGLELINE | dt::END_ELLIPSIS);
                    // have/total bar.
                    let (bx, by, bw, bh) = (tx, cy + px(52.0), px(180.0), px(9.0));
                    g.rrect(bx as f32, by as f32, bw as f32, bh as f32, bh as f32 / 2.0, Fill::Vertical(skin::mix(sk.list_bg, gfx_black(), 0.6), skin::mix(sk.list_bg, sk.row_text, 0.08)), Some(skin::mix(sk.list_bg, gfx_black(), 0.7)));
                    let frac = if r.total > 0 { r.have as f32 / r.total as f32 } else { 0.0 };
                    let fw = ((bw - 2) as f32 * frac).max(bh as f32 - 2.0);
                    g.rrect(bx as f32 + 1.0, by as f32 + 1.0, fw, (bh - 2) as f32, (bh - 2) as f32 / 2.0, Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
                    // Gloss on the fill (none on flat skins).
                    if !crate::skin::is_flat() {
                        g.rrect(bx as f32 + 2.0, by as f32 + 1.5, (fw - 2.0).max(1.0), (bh / 2 - 1) as f32, (bh / 2) as f32, Fill::A(wa(70)), None);
                    }
                    let mut lr = RECT { left: bx + bw + px(10.0), top: by - px(5.0), right: tr_right.max(bx + bw + px(200.0)), bottom: by + bh + px(5.0) };
                    let mut lab = format!("{} of {} songs", r.have, r.total);
                    if !r.extras.is_empty() {
                        lab.push_str(&format!("  \u{b7}  +{} not on this release", r.extras.len()));
                    }
                    g.text(&lab, &mut lr, sk.accent, skin::font(Font::Bold), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                    // wish: "Found on Soulseek" row.
                    if let Some(f) = fv {
                        let fy = y + px(CARD_H) - px(10.0);
                        let queued = f.state.is_some();
                        let bs = [
                            Btn { label: "Show results".into(), hit: Hit::FoundShow(i), enabled: true, primary: false },
                            Btn { label: "Download best".into(), hit: Hit::FoundDownload(i), enabled: !queued, primary: true },
                            Btn { label: if fopen { "Details \u{25BE}".into() } else { "Details \u{25B8}".into() }, hit: Hit::FoundDetails(i), enabled: true, primary: false },
                        ];
                        let fl = buttons_right(g, w_ - m - px(8.0), fy, &bs, s.hover, &mut hits, scroll);
                        // Status chip (its own box, the Soulseek pill look) left of the buttons.
                        let ph = px(22.0);
                        let mut room = fl - px(10.0) - tx;
                        let chip = f.state.as_ref().map(|st| {
                            let cw = (crate::slsk::draw::measure(&st.text, Font::Small) + px(24.0)).max(px(96.0));
                            room -= cw + px(8.0);
                            (st, cw)
                        });
                        // The pill: one fact only (the longest headline that fits). Secondary
                        // facts (format) get their own small chips while they fit.
                        let pad = px(30.0);
                        let fact_w = |t: &str| crate::slsk::draw::measure(t, Font::Small) + px(20.0);
                        let fits = |t: &str| crate::slsk::draw::measure(t, Font::Bold) + pad <= room;
                        let text = f.badge.iter().find(|t| fits(t)).or(f.badge.last()).cloned().unwrap_or_default();
                        let used = crate::slsk::draw::measure(&text, Font::Bold) + pad;
                        let mut left = room - used;
                        let facts: Vec<(String, i32)> = f
                            .facts
                            .iter()
                            .map(|t| (t.clone(), fact_w(t)))
                            .take_while(|(_, w)| {
                                let ok = *w + px(8.0) <= left;
                                if ok {
                                    left -= *w + px(8.0);
                                }
                                ok
                            })
                            .collect();
                        let px0 = tx;
                        let pw = (crate::slsk::draw::measure(&text, Font::Bold) + pad).min(room.max(px(60.0)));
                        g.rrect(px0 as f32, fy as f32, pw as f32, ph as f32, px(11.0) as f32, Fill::Vertical(sk.accent_hi, sk.accent_lo), Some(skin::mix(sk.accent_lo, gfx_black(), 0.4)));
                        g.rrect(px0 as f32 + 1.0, fy as f32 + 1.0, pw as f32 - 2.0, (ph / 2) as f32, px(10.0) as f32, Fill::VA(wa(60), wa(8)), None);
                        // A small dot at the left.
                        let k = px(1.0) as f32;
                        g.ellipse((px0 + px(11.0)) as f32 - 3.0 * k, (fy + ph / 2) as f32 - 3.0 * k, 6.0 * k, 6.0 * k, Fill::Solid(rgb(0x0A, 0x12, 0x04)), None);
                        let mut br = RECT { left: px0 + px(20.0), top: fy, right: px0 + pw - px(8.0), bottom: fy + ph };
                        g.text(&text, &mut br, rgb(0x0A, 0x12, 0x04), skin::font(Font::Bold), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                        // Fact chips: dark glass with lime text, after the pill.
                        let mut cx = px0 + pw + px(8.0);
                        for (t, w) in &facts {
                            g.rrect(cx as f32, fy as f32, *w as f32, ph as f32, px(11.0) as f32, Fill::Solid(skin::mix(sk.accent_lo, sk.list_bg, 0.75)), Some(skin::mix(sk.accent_lo, sk.list_bg, 0.35)));
                            let mut cr = RECT { left: cx, top: fy, right: cx + w, bottom: fy + ph };
                            g.text(t, &mut cr, sk.accent, skin::font(Font::Small), dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX);
                            cx += w + px(8.0);
                        }
                        if let Some((st, cw)) = chip {
                            crate::slsk::draw::dl_pill(g, cx, fy, cw, st, false, 1.0, None);
                        }
                        if fopen {
                            let mut dy = fy + ph + px(4.0);
                            for line in &f.details {
                                let mut dr = RECT { left: tx + px(8.0), top: dy, right: w_ - m - px(20.0), bottom: dy + px(ROW_H) };
                                g.text(line, &mut dr, sk.dim, skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
                                dy += px(ROW_H);
                            }
                        }
                    }
                    // Missing tracks.
                    if open {
                        let mut ry = y + px(CARD_H) - px(4.0) + fh;
                        let nx = tx;
                        for t in &r.missing {
                            let num = if r.multi_disc { format!("{}-{:02}", t.disc, t.position) } else { format!("{:02}", t.position) };
                            let mut a = RECT { left: nx, top: ry, right: nx + px(44.0), bottom: ry + px(ROW_H) };
                            g.text(&num, &mut a, sk.dim, skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE);
                            let len = t.length_ms.map(missing::fmt_len).unwrap_or_default();
                            let right = (w_ - m - px(20.0)).min(nx + px(620.0));
                            let mut b = RECT { left: nx + px(46.0), top: ry, right: right - px(56.0), bottom: ry + px(ROW_H) };
                            let title = if t.artist.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.artist) };
                            g.text(&title, &mut b, sk.row_text, skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                            let mut c = RECT { left: right - px(56.0), top: ry, right, bottom: ry + px(ROW_H) };
                            g.text(&len, &mut c, sk.dim, skin::font(Font::Normal), dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
                            g.rect(nx as f32, (ry + px(ROW_H) - 1) as f32, (right - nx) as f32, 1.0, Fill::A(wa(10)));
                            ry += px(ROW_H);
                        }
                        if !r.extras.is_empty() {
                            let mut e = RECT { left: nx, top: ry, right: w_ - m - px(20.0), bottom: ry + px(ROW_H) };
                            let t = format!("Not on this release (another edition?): {}", r.extras.join(", "));
                            g.text(&t, &mut e, sk.dim, skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                        }
                    }
                }
                y += ch;
            }

            // ---- empty states
            if s.reports.is_empty() {
                let mut r = RECT { left: m, top: y + px(30.0), right: w_ - m, bottom: y + px(120.0) };
                let msg = if prog.as_ref().is_some_and(|p| p.running) {
                    "Checking your albums\u{2026}"
                } else if !s.loaded {
                    ""
                } else if s.note.is_empty() {
                    "No incomplete albums found yet. Click \u{201C}Check Library\u{201D} to compare your albums with MusicBrainz."
                } else {
                    "No incomplete albums."
                };
                g.text(msg, &mut r, sk.dim, skin::font(Font::Big), dt::CENTER | dt::WORDBREAK);
                y += px(120.0);
            }

            // ---- discography gaps
            if s.show_gaps && !s.gaps.is_empty() {
                y += px(10.0);
                let mut hr = RECT { left: m, top: y, right: w_ - m, bottom: y + px(24.0) };
                g.text("DISCOGRAPHY GAPS: studio albums and EPs you have none of", &mut hr, sk.section_text, skin::font(Font::Small), dt::LEFT | dt::VCENTER | dt::SINGLELINE);
                let bs = [Btn { label: "Copy".into(), hit: Hit::CopyGaps, enabled: true, primary: false }];
                buttons_right(g, w_ - m, y + px(1.0), &bs, s.hover, &mut hits, scroll);
                y += px(28.0);
                for (ai, a) in s.gaps.iter().enumerate() {
                    let mut ar = RECT { left: m, top: y, right: w_ - m - px(200.0), bottom: y + px(22.0) };
                    g.text(&format!("{}  ({} owned, {} missing)", a.artist, a.owned, a.missing.len()), &mut ar, sk.row_text, skin::font(Font::Bold), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                    let bs: Vec<Btn> = providers.iter().enumerate().map(|(pi, p)| Btn { label: p.label(), hit: Hit::GapAcquire(ai, pi), enabled: p.available(), primary: true }).collect();
                    if !bs.is_empty() {
                        buttons_right(g, w_ - m, y, &bs, s.hover, &mut hits, scroll);
                    }
                    y += px(24.0);
                    for rg in &a.missing {
                        let mut r = RECT { left: m + px(18.0), top: y, right: w_ - m, bottom: y + px(ROW_H) };
                        let yr = rg.first_release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or("    ");
                        let t = format!("{yr}   {}   ({})", rg.title, rg.primary_type.as_deref().unwrap_or(""));
                        g.text(&t, &mut r, skin::mix(sk.row_text, sk.list_bg, 0.15), skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
                        y += px(ROW_H);
                    }
                    y += px(6.0);
                }
            }
            if s.dismissed > 0 {
                y += px(8.0);
                let bs = [Btn { label: format!("Show {} dismissed", s.dismissed), hit: Hit::Restore, enabled: true, primary: false }];
                buttons_right(g, w_ - m, y, &bs, s.hover, &mut hits, scroll);
                y += px(30.0);
            }
            s.content_h = y + scroll + px(12.0);

            // ---- header (drawn last, fixed)
            let hh = px(HEAD_H);
            g.rect(0.0, 0.0, w_ as f32, hh as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.06), sk.list_bg));
            g.rect(0.0, (hh - 1) as f32, w_ as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, gfx_black(), 0.6)));
            let mut t = RECT { left: m, top: px(8.0), right: w_ / 2, bottom: px(32.0) };
            g.text("Missing Tracks", &mut t, sk.accent, skin::font(Font::Big), dt::LEFT | dt::VCENTER | dt::SINGLELINE);
            let running = prog.as_ref().is_some_and(|p| p.running);
            let mut bs = Vec::new();
            if running {
                bs.push(Btn { label: "Cancel".into(), hit: Hit::Cancel, enabled: true, primary: false });
            } else {
                bs.push(Btn { label: "Check Library".into(), hit: Hit::Check, enabled: true, primary: true });
                bs.push(Btn { label: if s.show_gaps { "Hide Discography".into() } else { "Discography Gaps".into() }, hit: Hit::Gaps, enabled: true, primary: false });
            }
            bs.push(Btn { label: "Copy List".into(), hit: Hit::CopyAll, enabled: !s.reports.is_empty(), primary: false });
            let bl = buttons_right(g, w_ - m, px(10.0), &bs, s.hover, &mut hits, 0);
            // Header hits are stored unscrolled (see `hit_at`).
            let sub_right = bl - px(10.0);
            let mut sub = RECT { left: m, top: px(36.0), right: sub_right.max(m + px(100.0)), bottom: px(52.0) };
            let line = if running {
                let p = prog.clone().unwrap_or_default();
                format!("{}: {} of {}  {}", p.what, (p.done + 1).min(p.total.max(1)), p.total.max(1), p.album)
            } else if !lookups {
                "Library lookups are off: only MusicBrainz data fetched earlier is used.".to_string()
            } else {
                s.note.clone()
            };
            g.text(&line, &mut sub, sk.dim, skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
            // wish: how the Soulseek wishlist is doing.
            if let (false, Some(wl)) = (running, wish_line.as_ref()) {
                let mut wr = RECT { left: m, top: px(52.0), right: w_ - m, bottom: px(68.0) };
                // Whole facts drop when narrow (never cut mid-word).
                let parts: Vec<String> = wl.split(" \u{b7} ").map(String::from).collect();
                let wl = crate::slsk::draw::fit_join(&parts, " \u{b7} ", w_ - 2 * m, Font::Normal);
                g.text(&wl, &mut wr, skin::mix(sk.accent, sk.row_text, 0.35), skin::font(Font::Normal), dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
            }
            if !lookups && !running {
                let b = Btn { label: "Turn On\u{2026}".into(), hit: Hit::Prefs, enabled: true, primary: false };
                let _ = buttons_right(g, w_ - m, px(42.0), std::slice::from_ref(&b), s.hover, &mut hits, 0);
            }
            // Progress bar.
            if let Some(p) = prog.as_ref().filter(|p| p.running) {
                let (bx, by, bw) = (m, px(58.0), w_ - 2 * m);
                g.rrect(bx as f32, by as f32, bw as f32, px(6.0) as f32, 3.0, Fill::Solid(skin::mix(sk.list_bg, gfx_black(), 0.5)), None);
                let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else { 0.05 };
                g.rrect(bx as f32, by as f32, (bw as f32 * frac).max(6.0), px(6.0) as f32, 3.0, Fill::Vertical(sk.accent_hi, sk.accent_lo), None);
            }
            s.hits = hits;
            paint_scrollbar(g, &cr, s);
        }) else {
            return;
        };
    }
}

/// The overlay scroll bar below the fixed header.
fn scroll_track(s: &St, cr: &RECT) -> Option<(RECT, RECT)> {
    let top = px(HEAD_H);
    let view = cr.bottom - top;
    let content = s.content_h - top;
    if content <= view || view <= px(20.0) {
        return None;
    }
    let track = RECT::new(cr.right - px(10.0), top + px(2.0), cr.right - px(2.0), cr.bottom - px(2.0));
    let th = ((track.height() as f32) * view as f32 / content as f32).max(px(24.0) as f32) as i32;
    let max_scroll = (s.content_h - cr.bottom).max(1);
    let ty = track.top + ((track.height() - th) as f32 * (s.scroll as f32 / max_scroll as f32).clamp(0.0, 1.0)) as i32;
    Some((track, RECT::new(track.left, ty, track.right, ty + th)))
}

fn paint_scrollbar(g: &mut Canvas, cr: &RECT, s: &St) {
    let Some((_, thumb)) = scroll_track(s, cr) else { return };
    let sk = skin::cur();
    let a = if s.thumb_drag.is_some() { 0.55 } else { 0.32 };
    let col = crate::status::argb(skin::mix(sk.row_text, sk.list_bg, 0.2), a);
    let w = thumb.width() as f32 - px(2.0) as f32;
    g.rrect_a(thumb.left as f32 + px(1.0) as f32, thumb.top as f32, w, thumb.height() as f32, w / 2.0, Fill::A(col), None);
}

fn path_of_cached(paths: &HashMap<i64, Option<String>>, id: i64) -> Option<String> {
    paths.get(&id).cloned().flatten()
}

/// Fill the path cache for visible cards before painting (needs app state).
fn prefetch_paths() {
    let ids: Vec<i64> = with(|s| s.reports.iter().map(|r| r.first_track).filter(|id| !s.paths.contains_key(id)).collect()).unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    let found: Vec<(i64, Option<String>)> = ids.iter().map(|id| (*id, app::with(|a| a.db.path_of(*id).ok().flatten()).flatten())).collect();
    with(|s| {
        for (id, p) in found {
            s.paths.insert(id, p);
        }
    });
}

fn scroll_to(y: i32) {
    with(|s| s.scroll = y.clamp(0, (s.content_h - s.size.1).max(0)));
    refresh();
}

fn hit_at(x: i32, y: i32) -> Option<Hit> {
    with(|s| {
        let header = y < px(HEAD_H);
        let yy = if header { y } else { y + s.scroll };
        // Header hits were stored unscrolled; card hits with the scroll added.
        s.hits
            .iter()
            .rev()
            .find(|(r, hit)| {
                let is_head = matches!(hit, Hit::Check | Hit::Cancel | Hit::Gaps | Hit::CopyAll | Hit::Prefs);
                is_head == header && x >= r.left && x < r.right && yy >= r.top && yy < r.bottom
            })
            .map(|(_, h)| *h)
    })
    .flatten()
}

fn click(hit: Hit) {
    match hit {
        Hit::Check => check(with(|s| s.shift).unwrap_or(false)),
        Hit::Cancel => CANCEL.store(true, Ordering::SeqCst),
        Hit::Gaps => {
            let (show, have) = with(|s| (s.show_gaps, !s.gaps.is_empty())).unwrap_or((false, false));
            if show {
                with(|s| s.show_gaps = false);
            } else if have {
                with(|s| s.show_gaps = true);
            } else {
                load_gaps();
            }
        }
        Hit::CopyAll => {
            let t: String = with(|s| s.reports.iter().map(|r| r.to_text()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
            copy_text(&t);
            with(|s| s.note = "Copied the list of missing songs.".into());
        }
        Hit::Prefs => crate::dlg::prefs::open_at(2),
        Hit::Card(i) => with(|s| {
            if let Some(k) = s.reports.get(i).map(|r| r.album_key.clone()) {
                if !s.expanded.remove(&k) {
                    s.expanded.insert(k);
                }
            }
        })
        .unwrap_or(()),
        Hit::Change(i) => change_release(i),
        Hit::Dismiss(i) => dismiss(i),
        Hit::Copy(i) => {
            if let Some(t) = with(|s| s.reports.get(i).map(|r| r.to_text())).flatten() {
                copy_text(&t);
                with(|s| s.note = "Copied.".into());
            }
        }
        Hit::Acquire(i, p) => {
            if let Some(items) = with(|s| s.reports.get(i).map(|r| r.missing_items())).flatten() {
                acquire(p, items);
            }
        }
        Hit::GapAcquire(a, p) => {
            if let Some(items) = with(|s| s.gaps.get(a).map(|g| g.items())).flatten() {
                acquire(p, items);
            }
        }
        Hit::CopyGaps => {
            let t = with(|s| {
                s.gaps
                    .iter()
                    .map(|g| {
                        let mut t = format!("{}\n", g.artist);
                        for rg in &g.missing {
                            t.push_str(&format!("  {}  {}\n", rg.first_release_date.as_deref().unwrap_or(""), rg.title));
                        }
                        t
                    })
                    .collect::<String>()
            })
            .unwrap_or_default();
            copy_text(&t);
        }
        Hit::Restore => restore_dismissed(),
        // wish: the find row.
        Hit::FoundShow(i) => {
            if let Some(k) = with(|s| s.reports.get(i).map(|r| r.album_key.clone())).flatten() {
                crate::slsk::wish::show_results(&k);
            }
        }
        Hit::FoundDownload(i) => {
            if let Some(k) = with(|s| s.reports.get(i).map(|r| r.album_key.clone())).flatten() {
                let m = crate::slsk::wish::download_best(&k);
                with(|s| s.note = m);
            }
        }
        Hit::FoundDetails(i) => with(|s| {
            if let Some(k) = s.reports.get(i).map(|r| r.album_key.clone()) {
                if !s.found_open.remove(&k) {
                    s.found_open.insert(k);
                }
            }
        })
        .unwrap_or(()),
    }
    refresh();
}

/// Debug/screenshots: look up discography gaps.
pub fn demo_gaps() {
    load_gaps();
}

/// Debug/screenshots: a stand-in acquire provider (shows the hook's
/// buttons; it only reports what it was given).
pub fn register_demo_provider() {
    struct Demo;
    impl acquire::AcquireProvider for Demo {
        fn id(&self) -> &str {
            "demo"
        }
        fn label(&self) -> String {
            "Find on Soulseek".into()
        }
        fn acquire(&self, items: Vec<MissingItem>) -> Result<String, String> {
            let first = items.first().map(|i| i.search_query()).unwrap_or_default();
            Ok(format!("(demo provider) would search for {} items, e.g. \u{201C}{first}\u{201D}", items.len()))
        }
    }
    acquire::register(std::sync::Arc::new(Demo));
    refresh();
}

/// Debug/screenshots: expand the first `n` cards.
pub fn demo_expand(n: usize) {
    if with(|s| !s.loaded).unwrap_or(true) {
        load_stored();
    }
    with(|s| {
        let keys: Vec<String> = s.reports.iter().take(n).map(|r| r.album_key.clone()).collect();
        s.expanded.extend(keys);
    });
    refresh();
}

struct MissingPanel;

impl Panel for MissingPanel {
    fn paint(&mut self, c: &mut Canvas) {
        prefetch_paths();
        paint(c);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match e {
            Event::Size { .. } => {
                let r = lime_ui::client_rect(id);
                with(|s| s.size = (r.width(), r.height()));
                scroll_to(with(|s| s.scroll).unwrap_or(0));
            }
            Event::Wheel { delta, .. } => {
                let d = match *delta {
                    Wheel::Lines(_, y) => -(y * 3.0 * px(20.0) as f32),
                    Wheel::Pixels(_, y) => -y,
                } as i32;
                scroll_to(with(|s| s.scroll).unwrap_or(0) + d);
            }
            Event::MouseMove { x, y, .. } => {
                let (x, y) = (*x, *y);
                let r = lime_ui::rect(id);
                with(|s| s.pointer = (r.left + x, r.top + y));
                if let Some((y0, s0)) = with(|s| s.thumb_drag).flatten() {
                    let cr = lime_ui::client_rect(id);
                    if let Some((track, thumb)) = with(|s| scroll_track(s, &cr)).flatten() {
                        let free = (track.height() - thumb.height()).max(1);
                        let max_scroll = with(|s| s.content_h - cr.bottom).unwrap_or(0).max(0);
                        scroll_to(s0 + ((y - y0) as f32 * max_scroll as f32 / free as f32) as i32);
                    }
                    return true;
                }
                let hit = hit_at(x, y);
                let changed = with(|s| std::mem::replace(&mut s.hover, hit) != hit).unwrap_or(false);
                if changed {
                    lime_ui::invalidate(id);
                }
                lime_ui::set_cursor(if matches!(hit, Some(Hit::Card(_)) | None) { Cursor::Default } else { Cursor::Pointer });
            }
            Event::MouseLeave => {
                with(|s| s.hover = None);
                lime_ui::set_cursor(Cursor::Default);
                lime_ui::invalidate(id);
            }
            Event::MouseDown { button: Button::Left, x, y, mods, .. } => {
                lime_ui::set_focus(id);
                let (x, y) = (*x, *y);
                let r = lime_ui::rect(id);
                with(|s| {
                    s.pointer = (r.left + x, r.top + y);
                    s.shift = mods.shift;
                });
                let cr = lime_ui::client_rect(id);
                if let Some((track, thumb)) = with(|s| scroll_track(s, &cr)).flatten() {
                    if x >= track.left - px(4.0) && y >= track.top {
                        let cur = with(|s| s.scroll).unwrap_or(0);
                        if y >= thumb.top && y < thumb.bottom {
                            with(|s| s.thumb_drag = Some((y, cur)));
                            lime_ui::set_capture(id);
                        } else {
                            let page = cr.height() - px(HEAD_H);
                            scroll_to(if y < thumb.top { cur - page } else { cur + page });
                        }
                        return true;
                    }
                }
                if let Some(hit) = hit_at(x, y) {
                    click(hit);
                }
            }
            Event::MouseUp { button: Button::Left, .. } => {
                if with(|s| s.thumb_drag.take()).flatten().is_some() {
                    lime_ui::release_capture();
                    lime_ui::invalidate(id);
                }
            }
            Event::CaptureLost => {
                with(|s| s.thumb_drag = None);
            }
            Event::KeyDown { vk: k, .. } => {
                let cur = with(|s| s.scroll).unwrap_or(0);
                let y = match *k {
                    vk::PRIOR => cur - px(300.0),
                    vk::NEXT => cur + px(300.0),
                    vk::HOME => 0,
                    vk::END => i32::MAX / 2,
                    vk::UP => cur - px(40.0),
                    vk::DOWN => cur + px(40.0),
                    0x74 /* F5 */ => {
                        check(false);
                        cur
                    }
                    _ => return false,
                };
                scroll_to(y);
            }
            _ => return false,
        }
        true
    }
}
