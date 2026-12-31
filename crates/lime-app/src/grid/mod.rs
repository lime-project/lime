//! Album grid: a virtualised grid of the library's albums (respecting the
//! search), drawn on the GPU with Album Flow's renderer ([`crate::flow::gpu`])
//! and only while something moves.
//!
//! **Gatefold.** Hovering a cover lifts it with a soft shadow and a glint
//! sweep, and a round glass play button fades in (click: play the album).
//! Clicking a cover slides the rows below apart to open a full-width panel
//! with a notch pointing at it; the cover flies from its cell into the
//! panel and opens like a gatefold sleeve: the front swings open on a 3-D
//! hinge, more inside panels flip out concertina-style, and the inside shows
//! the liner notes, a real tracklist (selection, keyboard, drag to
//! playlists, the song context menu, rating stars) on a page tinted with the
//! cover's colour, next to the disc in its tray. While the album plays the
//! disc lifts out and spins (pausing only slows it) with its progress ring,
//! and the playing track pulses. Clicking another album folds the sleeve
//! shut and opens the next in one motion; Left/Right steps through albums in
//! place; Esc or clicking the album's cell closes.
//!
//! Ported from the Win32 build's grid.rs. Text (captions, the page, the
//! play button) is drawn on a canvas into textures. Debug:
//! `LIME_GRID_SLOW=k` (animations k times slower).

mod tracks;

use crate::app::{self, Source};
use crate::flow::gpu::{self, Cmd, Consts, Pass, Renderer, Tex, Vtx};
use crate::flow::np::{accent, rgb3, vivid};
use crate::skin::{self, RECT};
use crate::ui;
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, Thumb, ThumbSize};
use lime_db::{AlbumEntry, AlbumSort, BrowseFilter};
use lime_ui::{argb, ca, px, vk, wa, wgpu, Button, Canvas, Event, Fill, Mods, Panel, PanelId, Render, Wheel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;
use tracks::{Hit, Pal, Tracks, Trk};

const TIMER_TICK: u32 = 1;

// -------------------------------------------------------------- timeline ---

/// Cover flies from its cell to the panel.
const FLY: (f32, f32) = (0.0, 0.36);
/// The front swings open.
const FLAP: (f32, f32) = (0.24, 0.66);
/// Inside panels flip out: first start, stagger, duration.
const PANEL0: f32 = 0.54;
const PANEL_STEP: f32 = 0.11;
const PANEL_DUR: f32 = 0.32;
/// Track rows cascade in: start, stagger, fade.
const ROWS0: f32 = 0.56;
const ROW_STEP: f32 = 0.016;
const ROW_DUR: f32 = 0.2;
/// Folding shut runs this much faster.
const CLOSE_SPEED: f32 = 2.1;
/// Rows slide apart / together.
const GAP_DUR: f32 = 0.28;
/// A switch: the next sleeve waits for the old one to fold this long.
const SWITCH_DELAY: f32 = 0.22;

/// Disc spin (rev/s) playing / paused.
const SPIN_PLAY: f32 = 0.42;
const SPIN_PAUSE: f32 = 0.07;

const THUMB: f32 = 160.0;
const MAX_TEX: usize = 320;
const MAX_CAPS: usize = 400;
const CAPS_PER_FRAME: usize = 12;
const LOOKUPS: usize = 48;

fn cell_w() -> i32 {
    px(THUMB + 24.0)
}
fn cell_h() -> i32 {
    px(THUMB + 58.0)
}

// --------------------------------------------------------------- easing ---

fn phase(t: f32, (a, b): (f32, f32)) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}
fn in_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
    }
}
fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A value easing from `a` to `b` over `d` seconds.
#[derive(Clone, Copy)]
struct Tw {
    a: f32,
    b: f32,
    t0: Instant,
    d: f32,
}

impl Tw {
    fn new(a: f32, b: f32, d: f32) -> Tw {
        Tw { a, b, t0: Instant::now(), d: d.max(1e-3) }
    }
    fn fixed(v: f32) -> Tw {
        Tw { a: v, b: v, t0: Instant::now(), d: 1e-3 }
    }
    fn x(&self, now: Instant, slow: f32) -> f32 {
        ((now.saturating_duration_since(self.t0)).as_secs_f32() / (self.d * slow)).clamp(0.0, 1.0)
    }
    fn at(&self, now: Instant, slow: f32) -> f32 {
        lerp(self.a, self.b, in_out(self.x(now, slow)))
    }
    fn done(&self, now: Instant, slow: f32) -> bool {
        self.x(now, slow) >= 1.0
    }
    /// Retarget from the current value.
    fn to(&self, b: f32, d: f32, now: Instant, slow: f32) -> Tw {
        Tw::new(self.at(now, slow), b, d)
    }
}

// ---------------------------------------------------------------- state ---

/// Rows sliding apart under album `album`'s row for a panel.
struct Gap {
    album: usize,
    h: Tw,
    /// Notch: from album `notch_from`'s cell to `album`'s.
    notch_from: usize,
    notch: Tw,
    /// Close once the sleeve has folded (Esc / click).
    closing: bool,
}

struct Sleeve {
    album: usize,
    key: i64,
    /// Timeline (s); negative = waiting for the previous sleeve to fold.
    t: f32,
    opening: bool,
    t_end: f32,
    tracks: Tracks,
    tint: [f32; 3],
    pal: Pal,
    page: Option<Arc<Tex>>,
    page_mips: Option<Arc<Tex>>,
    mips_stale: bool,
}

impl Sleeve {
    fn open(&self) -> bool {
        self.opening && self.t >= self.t_end
    }
}

#[derive(Default)]
struct Disc {
    spin: f32,
    v: f32,
    lift: f32,
    /// Album whose disc is out (lift target).
    album: Option<usize>,
}

/// Track drag from the tracklist.
#[derive(Default)]
struct Drag {
    down: Option<(i32, i32)>,
    pending: Option<usize>,
    dragging: bool,
}

/// Worker -> UI: art results.
enum Got {
    Tex(Arc<Tex>, [f32; 3]),
    NoArt,
}

/// Art key: (first track, big).
type AKey = (i64, bool);

static INBOX: Mutex<Vec<(AKey, Got)>> = Mutex::new(Vec::new());
static POSTED: AtomicBool = AtomicBool::new(false);
type Handles = (wgpu::Device, wgpu::Queue);
static DEVICE: Mutex<Option<Handles>> = Mutex::new(None);
type UploadQueue = mpsc::Sender<(AKey, Arc<Thumb>)>;
static UPQ: Mutex<Option<UploadQueue>> = Mutex::new(None);
static PROXY: Mutex<Option<lime_ui::Proxy>> = Mutex::new(None);

fn deliver(k: AKey, got: Got) {
    INBOX.lock().unwrap_or_else(|e| e.into_inner()).push((k, got));
    if !POSTED.swap(true, Ordering::AcqRel) {
        if let Some(p) = PROXY.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            p.post(Box::new(ui::Msg::Grid));
        }
    }
}

fn upload(k: AKey, t: Arc<Thumb>) {
    let q = UPQ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = q.as_ref() {
        let _ = tx.send((k, t));
    }
}

fn upload_workers() {
    let (tx, rx) = mpsc::channel::<(AKey, Arc<Thumb>)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let rx = rx.clone();
        let _ = std::thread::Builder::new().name(format!("lime-grid-upload-{i}")).spawn(move || loop {
            let Ok((k, t)) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
            let dev = DEVICE.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match dev {
                Some((d, q)) => {
                    let tex = gpu::cover(&d, &q, t.width, t.height, &t.bgra, true);
                    deliver(k, Got::Tex(Arc::new(tex), vivid(t.width, t.height, &t.bgra)));
                }
                None => deliver(k, Got::NoArt),
            }
        });
    }
    *UPQ.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

struct St {
    id: Option<PanelId>,
    size: (i32, i32),
    focused: bool,
    albums: Vec<AlbumEntry>,
    /// What the albums were loaded for (reload when it changes).
    fp: u64,
    /// Scroll (content px) and the wheel's target.
    top: f32,
    target: f32,
    /// Keep album `.0`'s row at screen y `.1` while gaps move.
    anchor: Option<(usize, Tw)>,
    sel: Option<usize>,
    hover: Option<usize>,
    hover_play: bool,
    lift: HashMap<usize, (f32, Instant)>,
    gaps: Vec<Gap>,
    sleeves: Vec<Sleeve>,
    disc: Disc,
    slow: f32,
    drag: Drag,
    /// Scroll bar drag: (pointer y at start, scroll at start).
    bar_drag: Option<(i32, f32)>,
    waiting: Option<Pending>,
    // GPU
    renderer: Option<Renderer>,
    tex: HashMap<AKey, (Arc<Tex>, u64, [f32; 3])>,
    noart: HashSet<AKey>,
    requested: HashSet<AKey>,
    paths: HashMap<i64, Option<String>>,
    loader: Option<ArtLoader<AKey>>,
    gen: u64,
    req_key: (usize, usize),
    placeholder: Option<(Arc<Tex>, u32)>,
    play_btn: Option<([Arc<Tex>; 2], u64)>,
    caps: HashMap<usize, (Arc<Tex>, u64)>,
    caps_key: u64,
    /// `skin::rev` the skin-dependent textures were made for.
    skin_rev: u32,
    stamp: u64,
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
    last: Option<Instant>,
    more: bool,
    t0: Instant,
    seen_playing: Option<i64>,
    /// Scroll bar last painted: (top, content height).
    bar_shown: (i32, i32),
}

impl Default for St {
    fn default() -> Self {
        St {
            id: None,
            size: (1, 1),
            focused: false,
            albums: Vec::new(),
            fp: 0,
            top: 0.0,
            target: 0.0,
            anchor: None,
            sel: None,
            hover: None,
            hover_play: false,
            lift: HashMap::new(),
            gaps: Vec::new(),
            sleeves: Vec::new(),
            disc: Disc::default(),
            slow: std::env::var("LIME_GRID_SLOW").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0f32).max(0.05),
            drag: Drag::default(),
            bar_drag: None,
            waiting: None,
            renderer: None,
            tex: HashMap::new(),
            noart: HashSet::new(),
            requested: HashSet::new(),
            paths: HashMap::new(),
            loader: None,
            gen: 1,
            req_key: (usize::MAX, 0),
            placeholder: None,
            play_btn: None,
            caps: HashMap::new(),
            caps_key: 0,
            skin_rev: skin::rev(),
            stamp: 0,
            verts: Vec::new(),
            cmds: Vec::new(),
            last: None,
            more: false,
            t0: Instant::now(),
            seen_playing: None,
            bar_shown: (i32::MIN, 0),
        }
    }
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

// ------------------------------------------------------------ public API ---

/// Start the art loader and texture workers (inside `lime_ui::run`).
pub fn init(id: PanelId) {
    *PROXY.lock().unwrap_or_else(|e| e.into_inner()) = lime_ui::proxy();
    upload_workers();
    let loader = ArtCache::default_dir().and_then(|d| ArtCache::new(d).ok()).map(|cache| {
        let cfg = LoaderConfig { memory_budget: 24 << 20, ..LoaderConfig::default() };
        ArtLoader::new(Arc::new(cache), cfg, move |k: AKey, res| match res {
            Ok(t) => upload(k, t),
            Err(_) => deliver(k, Got::NoArt),
        })
    });
    with(|s| {
        s.id = Some(id);
        s.loader = loader;
    });
    lime_ui::set_timer(id, TIMER_TICK, 200);
}

/// Stop the workers and drop the GPU objects (before quitting).
pub fn shutdown() {
    let l = with(|s| {
        s.tex.clear();
        s.sleeves.clear();
        s.caps.clear();
        s.play_btn = None;
        s.placeholder = None;
        s.renderer = None;
        s.loader.take()
    })
    .flatten();
    drop(l);
    *UPQ.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *PROXY.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn id() -> Option<PanelId> {
    with(|s| s.id).flatten()
}

/// Is the grid on screen?
pub fn shown() -> bool {
    id().is_some_and(lime_ui::is_visible)
}

/// The grid takes the song list's place (View > as Album Grid, library).
pub fn wanted() -> bool {
    app::settings().grid && app::source() == Source::Library
}

/// Art arrived (`Msg::Grid`).
pub fn on_mail() {
    POSTED.store(false, Ordering::Release);
    kick();
}

/// The grid was hidden: give the textures back.
pub fn hidden() {
    with(|s| {
        s.tex.clear();
        s.caps.clear();
        s.requested.clear();
        s.req_key = (usize::MAX, 0);
    });
}

/// Fingerprint of what the albums depend on (the library view, search).
fn fingerprint() -> u64 {
    app::with(|a| {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ a.ids.len() as u64;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100_0000_01b3);
        };
        if let (Some(f), Some(l)) = (a.ids.first(), a.ids.last()) {
            mix(*f as u64);
            mix(*l as u64);
        }
        for b in a.search.bytes() {
            mix(b as u64);
        }
        h
    })
    .unwrap_or(0)
}

/// The song list changed: re-query the albums if what they show changed.
pub fn list_changed() {
    if !shown() {
        return;
    }
    let fp = fingerprint();
    if with(|s| s.fp != fp).unwrap_or(false) {
        reload();
    }
}

/// Re-query albums (when visible).
pub fn reload() {
    if !shown() {
        return;
    }
    let fp = fingerprint();
    let albums = app::with(|a| {
        let search = (!a.search.trim().is_empty()).then(|| a.search.clone());
        let f = BrowseFilter { search, ..BrowseFilter::default() };
        a.db.browse_albums(&f, AlbumSort::Artist).unwrap_or_default()
    })
    .unwrap_or_default();
    // Keep the open album (by key) open, without animation.
    let keep = with(|s| s.sleeves.iter().find(|x| x.opening).and_then(|x| s.albums.get(x.album).map(|a| a.key.clone()))).flatten();
    with(|s| {
        s.albums = albums;
        s.fp = fp;
        s.sel = None;
        s.hover = None;
        s.lift.clear();
        s.gaps.clear();
        s.sleeves.clear();
        s.anchor = None;
        s.caps.clear();
        s.drag = Drag::default();
    });
    if let Some(k) = keep {
        if let Some(i) = with(|s| s.albums.iter().position(|a| a.key == k)).flatten() {
            open_album(i, Open::Instant);
        }
    }
    kick();
}

/// Ratings etc. of the open album's tracks changed.
pub fn tracks_changed() {
    let any = with(|s| {
        let i = s.sleeves.iter().position(|x| x.opening)?;
        let fresh = load_tracks(s, s.sleeves[i].album);
        let sl = &mut s.sleeves[i];
        for t in sl.tracks.list.iter_mut() {
            if let Some(f) = fresh.iter().find(|f| f.id == t.id) {
                t.stars = f.stars;
                t.title = f.title.clone();
            }
        }
        sl.tracks.dirty = true;
        Some(())
    })
    .flatten();
    if any.is_some() {
        kick();
    }
}

/// Something changed: draw (and keep drawing while it moves).
fn kick() {
    if let Some(id) = id() {
        lime_ui::invalidate(id);
        lime_ui::animate(id, true);
    }
}

// ----------------------------------------------------------------- layout ---

#[derive(Clone, Copy)]
struct Lay {
    w: i32,
    h: i32,
    cols: usize,
    cw: i32,
    ch: i32,
    pad: i32,
    /// Left edge of the first column (the grid is centred).
    x0: i32,
    thumb: i32,
    /// Sleeve size, panel height, sleeve top inside the panel.
    s: i32,
    panel: i32,
    inset: i32,
}

fn lay_of(w: i32, h: i32) -> Lay {
    let pad = px(12.0);
    let cw = cell_w();
    let cols = ((w - pad) / cw).max(1) as usize;
    let margin = px(28.0);
    let s = (px(300.0) as f32).min((w - 2 * margin) as f32 * 0.42).max(px(120.0) as f32).round() as i32;
    let x0 = ((w - cols as i32 * cw) / 2).max(pad / 2);
    Lay { w, h, cols, cw, ch: cell_h(), pad, x0, thumb: px(THUMB), s, panel: s + px(52.0), inset: px(28.0) }
}

impl St {
    fn lay(&self) -> Lay {
        lay_of(self.size.0.max(1), self.size.1.max(1))
    }

    /// (row, height) of the panels, by row.
    fn gap_rows(&self, l: &Lay, now: Instant) -> Vec<(usize, f32)> {
        let mut v: Vec<(usize, f32)> = Vec::with_capacity(self.gaps.len());
        for g in &self.gaps {
            let r = g.album / l.cols;
            let h = g.h.at(now, self.slow).max(0.0);
            match v.iter_mut().find(|e| e.0 == r) {
                Some(e) => e.1 = e.1.max(h),
                None => v.push((r, h)),
            }
        }
        v.sort_by_key(|e| e.0);
        v
    }

    fn rows(&self, l: &Lay) -> usize {
        self.albums.len().div_ceil(l.cols)
    }
}

/// Layout of one frame: rows with their panels.
struct Geo {
    gaps: Vec<(usize, f32)>,
    l: Lay,
    top: f32,
}

impl Geo {
    /// Content y of row `r`'s top.
    fn row_y(&self, r: usize) -> f32 {
        let above: f32 = self.gaps.iter().filter(|g| g.0 < r).map(|g| g.1).sum();
        self.l.pad as f32 + r as f32 * self.l.ch as f32 + above
    }
    fn gap(&self, r: usize) -> f32 {
        self.gaps.iter().find(|g| g.0 == r).map_or(0.0, |g| g.1)
    }
    fn content_h(&self, rows: usize) -> f32 {
        self.row_y(rows) + self.l.pad as f32
    }
    /// Screen rect (x, y, size) of album `i`'s cover.
    fn cover(&self, i: usize) -> (f32, f32, f32) {
        let (r, c) = (i / self.l.cols, i % self.l.cols);
        let x = self.l.x0 + c as i32 * self.l.cw + (self.l.cw - self.l.thumb) / 2;
        let y = self.row_y(r) - self.top + px(4.0) as f32;
        (x as f32, y, self.l.thumb as f32)
    }
    /// Screen y of the panel under row `r`.
    fn panel_top(&self, r: usize) -> f32 {
        self.row_y(r) + self.l.ch as f32 - self.top
    }
    /// First visible row.
    fn first_row(&self) -> usize {
        let total: f32 = self.gaps.iter().map(|g| g.1).sum();
        let mut r = (((self.top - self.l.pad as f32 - total) / self.l.ch as f32).floor().max(0.0)) as usize;
        while self.row_y(r + 1) + self.gap(r) < self.top && r < 1_000_000 {
            r += 1;
        }
        r
    }
}

fn geo(s: &St, l: Lay, now: Instant) -> Geo {
    Geo { gaps: s.gap_rows(&l, now), l, top: s.top.round() }
}

/// Where a sleeve sits (screen px).
struct SGeo {
    /// Hinge x (tray's left edge), sleeve top, size.
    hx: f32,
    y0: f32,
    s: f32,
    /// Page width and the inside panels' lengths (panel 0 = the front).
    wl: f32,
    lens: Vec<f32>,
    cam: Cam,
}

#[derive(Clone, Copy)]
struct Cam {
    cx: f32,
    cy: f32,
    f: f32,
}

impl Cam {
    /// Screen point and perspective divisor of world (x, y, z) (px; z toward
    /// the viewer; z = 0 is the screen plane, drawn 1:1).
    fn p(&self, x: f32, y: f32, z: f32) -> (f32, f32, f32) {
        let d = ((self.f - z) / self.f).max(0.05);
        (self.cx + (x - self.cx) / d, self.cy + (y - self.cy) / d, d)
    }
}

fn sgeo(g: &Geo, sl: &Sleeve) -> SGeo {
    let l = &g.l;
    let s = l.s as f32;
    let wl = sl.tracks.layout.as_ref().map_or(s, |p| p.w as f32).max(s);
    let group = wl + s;
    // Room on the right for the disc sliding out while it plays.
    let left = ((l.w as f32 - group - s * 0.16) / 2.0).round().max(l.inset as f32 * 0.5);
    let hx = left + wl;
    let y0 = (g.panel_top(sl.album / l.cols) + px(30.0) as f32).round();
    let mut lens = vec![s];
    let rest = wl - s;
    if rest > 1.0 {
        let k = (rest / s).ceil().max(1.0) as usize;
        let pw = rest / k as f32;
        lens.extend(std::iter::repeat_n(pw, k));
    }
    // Camera over the tray: the front swings open toward it, seen from the right.
    SGeo { hx, y0, s, wl, lens, cam: Cam { cx: hx + s * 0.35, cy: y0 + s / 2.0, f: s * 2.6 } }
}

fn t_end(n_panels: usize, n_strips: usize) -> f32 {
    let panels = PANEL0 + (n_panels.saturating_sub(2)) as f32 * PANEL_STEP + PANEL_DUR;
    let rows = ROWS0 + n_strips as f32 * ROW_STEP * 0.6 + ROW_DUR;
    FLAP.1.max(panels).max(rows)
}

// --------------------------------------------------------- albums/tracks ---

fn load_tracks(s: &St, album: usize) -> Vec<Trk> {
    let Some(a) = s.albums.get(album) else { return Vec::new() };
    app::with(|x| {
        let ids = x.db.album_tracks(&a.key).unwrap_or_default();
        let rows = app::rows_chunked(&x.db, &ids);
        let by: HashMap<i64, &lime_db::TrackRow> = rows.iter().map(|r| (r.id, r)).collect();
        ids.iter().filter_map(|id| by.get(id).map(|r| Trk::from_row(r))).collect()
    })
    .unwrap_or_default()
}

fn album_genre(list: &[Trk]) -> String {
    let Some(t) = list.first() else { return String::new() };
    app::with(|x| x.db.rows(&[t.id]).ok().and_then(|r| r.first().map(|r| r.genre.clone()))).flatten().unwrap_or_default()
}

fn tint_of(s: &St, key: i64) -> [f32; 3] {
    let c = s.tex.get(&(key, true)).or_else(|| s.tex.get(&(key, false))).map(|e| e.2).unwrap_or([-1.0; 3]);
    if c[0] < 0.0 {
        accent()
    } else {
        c
    }
}

fn new_sleeve(s: &St, album: usize) -> Sleeve {
    let list = load_tracks(s, album);
    let genre = album_genre(&list);
    let a = &s.albums[album];
    let mut tracks = Tracks::new(a, list, &genre);
    // Missing-tracks finder result, small: "9 of 12 songs".
    if let Some(Some((have, total))) = app::with(|x| x.db.album_completeness(&a.key).ok().flatten()) {
        if have < total {
            if let Some(m) = tracks.meta.iter_mut().find(|m| m.ends_with(" songs") || m.ends_with(" song")) {
                *m = format!("{have} of {total} songs");
            }
        }
    }
    let tint = tint_of(s, a.first_track);
    Sleeve { album, key: a.first_track, t: 0.0, opening: true, t_end: 1.0, tracks, tint, pal: tracks::palette(tint, accent()), page: None, page_mips: None, mips_stale: true }
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    /// Click: the clicked row stays put, scroll just enough to show the panel.
    Click,
    /// Keyboard step: the panel stays where it is on screen.
    InPlace,
    /// Already open (reload): no animation.
    Instant,
}

/// Open album `i`'s sleeve (switching from an open one if any).
fn open_album(i: usize, how: Open) {
    with(|s| open_in(s, i, how, None));
    kick();
}

/// An open waiting for the previous sleeve (in another row) to fold.
#[derive(Clone, Copy)]
struct Pending {
    album: usize,
    how: Open,
    /// Screen y of the previous panel's row (in-place steps).
    y_prev: Option<f32>,
}

fn open_in(s: &mut St, i: usize, how: Open, y_prev: Option<f32>) {
    if i >= s.albums.len() {
        return;
    }
    let l = s.lay();
    let now = Instant::now();
    let slow = s.slow;
    let g0 = geo(s, l, now);
    let row = i / l.cols;
    s.sel = Some(i);
    if s.sleeves.iter().any(|x| x.album == i && x.opening) {
        s.waiting = None;
        return;
    }
    let prev = s.sleeves.iter().position(|x| x.opening);
    let prev_album = prev.map(|p| s.sleeves[p].album);
    let y_prev = y_prev.or_else(|| prev_album.map(|a| g0.row_y(a / l.cols) - g0.top));
    // The old sleeve folds.
    let mut delay = 0.0;
    if let Some(p) = prev {
        let sl = &mut s.sleeves[p];
        sl.opening = false;
        sl.t = sl.t.min(sl.t_end);
        if how != Open::Instant && sl.album / l.cols != row && sl.t > FLY.1 * 0.9 {
            // Another row: fold and fly back first (the panel stays put), then
            // the rows move and the new one opens.
            let a = sl.album;
            for g in s.gaps.iter_mut() {
                if g.album == a {
                    g.closing = true;
                }
            }
            s.anchor = Some((a, Tw::fixed(g0.row_y(a / l.cols) - g0.top)));
            s.waiting = Some(Pending { album: i, how, y_prev });
            return;
        }
        delay = if sl.album / l.cols == row && sl.t > FLY.1 { SWITCH_DELAY } else { 0.0 };
    }
    s.waiting = None;
    // A sleeve of this album still folding: take it over.
    if let Some(q) = s.sleeves.iter().position(|x| x.album == i) {
        let mut sl = s.sleeves.remove(q);
        sl.opening = true;
        s.sleeves.push(sl);
    } else {
        let mut sl = new_sleeve(s, i);
        sl.t = if how == Open::Instant { 100.0 } else { -delay };
        s.sleeves.push(sl);
    }
    // Panels: reuse this row's, close the others (after their sleeves fold).
    let same_row = s.gaps.iter().position(|g| g.album / l.cols == row);
    let target = l.panel as f32;
    match same_row {
        Some(k) => {
            let g = &mut s.gaps[k];
            if g.album != i {
                g.notch_from = g.album;
                g.notch = Tw::new(0.0, 1.0, GAP_DUR + 0.06);
            }
            g.album = i;
            g.h = g.h.to(target, GAP_DUR, now, slow);
            g.closing = false;
        }
        None => {
            let h0 = if how == Open::Instant { target } else { 0.0 };
            s.gaps.push(Gap { album: i, h: Tw::new(h0, target, GAP_DUR), notch_from: i, notch: Tw::fixed(1.0), closing: false });
        }
    }
    for g in s.gaps.iter_mut() {
        if g.album / l.cols != row && g.h.b > 0.0 {
            g.closing = true;
        }
    }
    if how == Open::Instant {
        if let Some(g) = s.gaps.iter_mut().find(|g| g.album == i) {
            g.h = Tw::fixed(target);
        }
        return;
    }
    // Scroll: keep the row where it is (or, stepping, where the old panel's
    // row was), then just enough to show the panel.
    let y_now = g0.row_y(row) - g0.top;
    let mut y = match (how, y_prev) {
        (Open::InPlace, Some(p)) => p,
        _ => y_now,
    };
    let need = (l.ch + l.panel) as f32;
    let bottom = l.h as f32 - px(6.0) as f32;
    if y + need > bottom {
        y = bottom - need;
    }
    y = y.max(-(px(4.0) as f32).max(bottom - need).min(0.0));
    if need > bottom {
        // Row and panel do not both fit: show the panel (and the notch).
        y = (bottom - need).max(-(l.ch as f32) + px(10.0) as f32);
    }
    let start = match &s.anchor {
        Some((a, tw)) if *a == i => tw.at(now, slow),
        _ => y_now,
    };
    s.anchor = Some((i, Tw::new(start, y, GAP_DUR)));
}

/// Fold the open sleeve and close its panel.
fn close_album() {
    with(|s| {
        s.waiting = None;
        let i = s.sleeves.iter().position(|x| x.opening)?;
        let a = s.sleeves[i].album;
        s.sleeves[i].opening = false;
        s.sleeves[i].t = s.sleeves[i].t.min(s.sleeves[i].t_end);
        for g in s.gaps.iter_mut() {
            g.closing = true;
        }
        // Keep the album's row where it is while the rows close up.
        let l = s.lay();
        let g0 = geo(s, l, Instant::now());
        let y = g0.row_y(a / l.cols) - g0.top;
        s.anchor = Some((a, Tw::fixed(y)));
        Some(())
    });
    kick();
}

/// The open album (or the one about to open).
fn open_index() -> Option<usize> {
    with(|s| s.waiting.map(|p| p.album).or_else(|| s.sleeves.iter().find(|x| x.opening).map(|x| x.album))).flatten()
}

// --------------------------------------------------------------- playback ---

fn album_ids(s: &St, album: usize) -> Vec<i64> {
    if let Some(sl) = s.sleeves.iter().find(|x| x.album == album) {
        return sl.tracks.ids();
    }
    load_tracks(s, album).iter().map(|t| t.id).collect()
}

/// Play album `a` from track `from` (`shuffle`: in random order).
fn play_album(a: usize, from: usize, shuffle: bool) {
    let Some(mut ids) = with(|s| album_ids(s, a)) else { return };
    if ids.is_empty() {
        return;
    }
    let mut start = from.min(ids.len() - 1);
    if shuffle {
        let mut seed = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)) ^ 0x9E37_79B9_7F4A_7C15 ^ ((std::process::id() as u64) << 17);
        for k in (1..ids.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ids.swap(k, (seed % (k as u64 + 1)) as usize);
        }
        start = 0;
    }
    app::play_ids(&ids, start);
    ui::now_playing_changed();
    kick();
}

fn play_pause() {
    app::play_pause();
    ui::now_playing_changed();
    kick();
}

/// (track id, paused, position s, length s) of what plays.
fn playing() -> Option<(i64, bool, f64, f64)> {
    app::with(|a| a.cur_id.map(|id| (id, a.paused, a.position_s, a.length_s))).flatten()
}

// ------------------------------------------------------------------ step ---

/// Advance every animation to `now`; returns whether anything still moves.
fn step(s: &mut St, l: &Lay, now: Instant) -> bool {
    let dt_real = s.last.map_or(1.0 / 60.0, |t| (now - t).as_secs_f32()).clamp(0.0, 0.1);
    s.last = Some(now);
    let dt = dt_real / s.slow;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut moving = false;
    // Sleeves.
    for sl in s.sleeves.iter_mut() {
        if sl.opening {
            if sl.t < sl.t_end {
                sl.t = (sl.t + dt).min(sl.t_end);
                moving = true;
                if sl.t >= sl.t_end {
                    sl.tracks.dirty = true;
                }
            }
        } else {
            sl.t -= dt * CLOSE_SPEED;
            moving = true;
        }
    }
    s.sleeves.retain(|x| x.opening || x.t > 0.0);
    // Panels: close once their sleeve is (nearly) back in its cell.
    let slow = s.slow;
    for g in s.gaps.iter_mut() {
        if g.closing && g.h.b > 0.0 {
            let t = s.sleeves.iter().find(|x| x.album == g.album).map_or(0.0, |x| x.t);
            if t <= FLY.1 * 0.9 {
                g.h = g.h.to(0.0, GAP_DUR, now, slow);
            }
        }
        if !g.h.done(now, slow) || !g.notch.done(now, slow) {
            moving = true;
        }
    }
    if let Some(p) = s.waiting {
        if s.sleeves.iter().all(|x| x.opening || x.t <= FLY.1 * 0.9) {
            open_in(s, p.album, p.how, p.y_prev);
        }
        moving = true;
    }
    s.gaps.retain(|g| !(g.h.b <= 0.0 && g.h.done(now, slow)));
    // Scroll: the anchor (panels moving) or the wheel's target.
    let g = geo(s, *l, now);
    let max = (g.content_h(s.rows(l)) - l.h as f32).max(0.0);
    if let Some((a, tw)) = s.anchor {
        let y = g.row_y(a / l.cols);
        s.top = y - tw.at(now, slow);
        s.target = s.top;
        let busy = !tw.done(now, slow) || s.gaps.iter().any(|g| !g.h.done(now, slow)) || s.sleeves.iter().any(|x| !x.opening);
        if !busy {
            s.anchor = None;
        }
        moving = true;
    } else if (s.target - s.top).abs() > 0.5 {
        s.top += (s.target - s.top) * (1.0 - (-dt_real / 0.07).exp());
        moving = true;
    } else {
        s.top = s.target;
    }
    s.top = s.top.clamp(0.0, max);
    s.target = s.target.clamp(0.0, max);
    // Hover lifts and glints.
    let hover = s.hover;
    for (i, e) in s.lift.iter_mut() {
        let want = if Some(*i) == hover { 1.0 } else { 0.0 };
        e.0 += (want - e.0) * k(0.07);
        if (want - e.0).abs() < 0.004 {
            e.0 = want;
        } else {
            moving = true;
        }
        if e.1.elapsed().as_secs_f32() / slow < 0.7 && want > 0.0 {
            moving = true;
        }
    }
    s.lift.retain(|i, e| e.0 > 0.0 || Some(*i) == hover);
    // The disc: out and spinning while its album plays.
    let open = s.sleeves.iter().find(|x| x.opening);
    let play = playing();
    let loaded = match (open, play) {
        (Some(sl), Some((id, paused, _, _))) => sl.tracks.list.iter().any(|t| t.id == id).then_some((sl.album, paused)),
        _ => None,
    };
    let want_v = match loaded {
        Some((_, false)) => SPIN_PLAY,
        Some((_, true)) => SPIN_PAUSE,
        None => 0.0,
    } * std::f32::consts::TAU;
    s.disc.v += (want_v - s.disc.v) * (1.0 - (-dt_real / if loaded.is_some() { 0.7 } else { 0.5 }).exp());
    if loaded.is_none() && s.disc.v.abs() < 0.02 {
        s.disc.v = 0.0;
    }
    s.disc.spin = (s.disc.spin + s.disc.v * dt_real) % (std::f32::consts::TAU * 64.0);
    s.disc.album = loaded.map(|l| l.0);
    let want_lift = if loaded.is_some() && open.is_some_and(|o| o.open()) { 1.0 } else { 0.0 };
    s.disc.lift += (want_lift - s.disc.lift) * k(0.16);
    if (want_lift - s.disc.lift).abs() < 0.002 {
        s.disc.lift = want_lift;
    } else {
        moving = true;
    }
    if s.disc.v != 0.0 {
        moving = true;
    }
    // Playing mark on the open page.
    let pid = play.map(|p| p.0);
    let paused = play.is_some_and(|p| p.1);
    for sl in s.sleeves.iter_mut() {
        let p = pid.and_then(|id| sl.tracks.list.iter().position(|t| t.id == id));
        if p != sl.tracks.playing || paused != sl.tracks.paused {
            sl.tracks.playing = p;
            sl.tracks.paused = paused;
            sl.tracks.dirty = true;
        }
        if p.is_some() && sl.open() {
            moving = true;
        }
    }
    moving
}

// -------------------------------------------------------------- textures ---

/// Skin switched: drop the skin-dependent textures (placeholder art, play
/// button, sleeve pages); they are re-made on demand.
fn reskin(s: &mut St) {
    let rev = skin::rev();
    if s.skin_rev == rev {
        return;
    }
    s.skin_rev = rev;
    s.play_btn = None;
    s.caps.clear();
    for sl in s.sleeves.iter_mut() {
        sl.pal = tracks::palette(sl.tint, accent());
        sl.page = None;
        sl.page_mips = None;
        sl.mips_stale = true;
        sl.tracks.dirty = true;
    }
}

/// Draw `f` on a transparent `w` x `h` canvas; the premultiplied RGBA.
fn draw_px(w: i32, h: i32, f: impl FnOnce(&mut Canvas)) -> Option<lime_ui::tiny_skia::Pixmap> {
    let mut pm = lime_ui::tiny_skia::Pixmap::new(w.max(1) as u32, h.max(1) as u32)?;
    {
        let mut c = Canvas::new(pm.as_mut(), (0, 0), (w.max(1), h.max(1)), skin::is_flat());
        f(&mut c);
    }
    Some(pm)
}

/// Take finished art, request what is in view (and the open sleeves' big
/// art), evict old textures.
fn update_art(s: &mut St, g: &Geo) {
    let got = std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()));
    let mut tint_changed = false;
    for (key, got) in got {
        s.requested.remove(&key);
        match got {
            Got::Tex(t, col) => {
                s.tex.insert(key, (t, s.stamp, col));
                tint_changed = true;
            }
            Got::NoArt => {
                s.noart.insert(key);
            }
        }
    }
    s.more = false;
    if tint_changed {
        // A sleeve opened before its art came: take the cover's colour.
        let fresh: Vec<(usize, [f32; 3])> = s.sleeves.iter().map(|x| (x.album, tint_of(s, x.key))).collect();
        for (a, t) in fresh {
            if let Some(sl) = s.sleeves.iter_mut().find(|x| x.album == a) {
                if sl.tint != t {
                    sl.tint = t;
                    sl.pal = tracks::palette(t, accent());
                    sl.tracks.dirty = true;
                    sl.mips_stale = true;
                }
            }
        }
    }
    // What is wanted: visible rows +- one, the sleeves' big art first.
    let l = &g.l;
    let n = s.albums.len();
    let r0 = g.first_row().saturating_sub(1);
    let mut want: Vec<AKey> = s.sleeves.iter().map(|x| (x.key, true)).collect();
    let mut idx: Vec<usize> = Vec::new();
    let mut r = r0;
    while r < s.rows(l) && g.row_y(r) - g.top < l.h as f32 + l.ch as f32 {
        for c in 0..l.cols {
            let i = r * l.cols + c;
            if i < n {
                idx.push(i);
            }
        }
        r += 1;
    }
    let big_cells = l.thumb > 170;
    want.extend(idx.iter().map(|&i| (s.albums[i].first_track, big_cells)));
    // New generation when the visible window moves: queued work for rows
    // scrolled past is dropped.
    let key = (idx.first().copied().unwrap_or(0), idx.len());
    if key != s.req_key {
        s.req_key = key;
        s.gen += 1;
        if let Some(lo) = &s.loader {
            lo.set_generation(s.gen);
        }
        s.requested.clear();
    }
    s.stamp += 1;
    let stamp = s.stamp;
    let mut lookups = 0;
    let wanted: HashSet<AKey> = want.iter().copied().collect();
    for k in want {
        if let Some(e) = s.tex.get_mut(&k) {
            e.1 = stamp;
            continue;
        }
        if s.noart.contains(&k) || s.requested.contains(&k) {
            continue;
        }
        let path = match s.paths.get(&k.0) {
            Some(p) => p.clone(),
            None => {
                if lookups >= LOOKUPS {
                    s.more = true;
                    continue;
                }
                lookups += 1;
                let p = app::with(|a| a.db.path_of(k.0).ok().flatten()).flatten();
                s.paths.insert(k.0, p.clone());
                p
            }
        };
        let size = if k.1 { ThumbSize::S320 } else { ThumbSize::for_px(l.thumb as u32) };
        match (path, &s.loader) {
            (Some(p), Some(lo)) => match lo.request(k, p, size, s.gen) {
                RequestStatus::Ready(t) => {
                    upload(k, t);
                    s.requested.insert(k);
                }
                RequestStatus::NoArt => {
                    s.noart.insert(k);
                }
                RequestStatus::Queued => {
                    s.requested.insert(k);
                }
                RequestStatus::Stale => {}
            },
            _ => {
                s.noart.insert(k);
            }
        }
    }
    let cap = MAX_TEX.max(wanted.len() + 32);
    if s.tex.len() > cap {
        let mut old: Vec<(u64, AKey)> = s.tex.iter().filter(|(k, _)| !wanted.contains(k)).map(|(k, e)| (e.1, *k)).collect();
        old.sort_unstable();
        let extra = s.tex.len() - cap;
        for (_, k) in old.into_iter().take(extra) {
            s.tex.remove(&k);
        }
    }
}

/// The art of `key` (big preferred / small), or the placeholder.
fn art(s: &St, key: i64, big: bool) -> Option<Arc<Tex>> {
    let a = if big { s.tex.get(&(key, true)).or_else(|| s.tex.get(&(key, false))) } else { s.tex.get(&(key, false)).or_else(|| s.tex.get(&(key, true))) };
    a.map(|e| e.0.clone()).or_else(|| s.placeholder.as_ref().map(|p| p.0.clone()))
}

/// Square crop of a texture (u0, v0, u1, v1).
fn crop(t: &Tex) -> [f32; 4] {
    let (w, h) = (t.w as f32, t.h as f32);
    if w > h {
        let d = (1.0 - h / w) / 2.0;
        [d, 0.0, 1.0 - d, 1.0]
    } else {
        let d = (1.0 - w / h) / 2.0;
        [0.0, d, 1.0, 1.0 - d]
    }
}

/// Round glass play buttons (normal, hot) for hovered covers.
fn play_buttons(s: &mut St, r: &Render) {
    let d = px(44.0);
    let sk = skin::cur();
    let accent_c = sk.accent;
    let key = (d as u64) << 32 ^ accent_c as u64 ^ (s.skin_rev as u64) << 40;
    if s.play_btn.as_ref().is_some_and(|b| b.1 == key) {
        return;
    }
    let mk = |hot: bool| {
        draw_px(d, d, |gr| {
            let f = d as f32;
            let k = px(1.0) as f32;
            let rr = f / 2.0 - 3.0 * k;
            let (cx, cy) = (f / 2.0, f / 2.0);
            let tm = |v: u8, a: u8| ca(skin::mix(lime_ui::rgb(v, v, v), sk.tint_deep, 0.2), a);
            gr.ellipse_a(cx - rr - 2.5 * k, cy - rr - 2.5 * k, 2.0 * rr + 5.0 * k, 2.0 * rr + 5.0 * k, Fill::Glow(ca(accent_c, if hot { 150 } else { 60 }), ca(accent_c, 0), 0.6), None);
            gr.ellipse_a(
                cx - rr,
                cy - rr,
                2.0 * rr,
                2.0 * rr,
                Fill::Stops([(0.0, tm(0x3E, 200)), (0.5, tm(0x1C, 200)), (0.5, tm(0x09, 216)), (1.0, tm(0x16, 208))]),
                Some(if hot { ca(accent_c, 255) } else { argb(skin::mix(lime_ui::rgb(0x92, 0x96, 0x98), sk.tint, 0.1)) }),
            );
            gr.ellipse_a(cx - rr * 0.72, cy - rr * 0.92, rr * 1.44, rr * 0.9, Fill::VA(wa(if hot { 90 } else { 64 }), wa(4)), None);
            let t = rr * 0.42;
            let ink = if hot { argb(skin::mix(sk.accent_hi, lime_ui::rgb(0xFF, 0xFF, 0xFF), 0.4)) } else { ca(lime_ui::rgb(0xEA, 0xEE, 0xEC), 240) };
            gr.poly_a(&[(cx - t * 0.62, cy - t), (cx - t * 0.62, cy + t), (cx + t, cy)], ink);
        })
    };
    if let (Some(a), Some(b)) = (mk(false), mk(true)) {
        let ta = Arc::new(gpu::plain(r.device, r.queue, d as u32, d as u32, a.data()));
        let tb = Arc::new(gpu::plain(r.device, r.queue, d as u32, d as u32, b.data()));
        s.play_btn = Some(([ta, tb], key));
    }
}

/// Caption texture of album `i` (white text, two lines).
fn caption(s: &mut St, i: usize, l: &Lay, budget: &mut usize, r: &Render) -> bool {
    let ck = (l.cw as u64) << 32 ^ lime_ui::font_px(skin::font(skin::Font::Bold)).to_bits() as u64;
    if ck != s.caps_key {
        s.caps.clear();
        s.caps_key = ck;
    }
    if let Some(e) = s.caps.get_mut(&i) {
        e.1 = s.stamp;
        return true;
    }
    if *budget == 0 {
        s.more = true;
        return false;
    }
    *budget -= 1;
    let (cw, ch) = (l.cw - px(8.0), px(34.0));
    let a = &s.albums[i];
    let white = lime_ui::rgb(255, 255, 255);
    let flags = lime_ui::dt::CENTER | lime_ui::dt::SINGLELINE | lime_ui::dt::END_ELLIPSIS | lime_ui::dt::NOPREFIX | lime_ui::dt::VCENTER;
    let album = if a.album.is_empty() { "Unknown Album" } else { a.album.as_str() };
    let Some(pm) = draw_px(cw, ch, |c| {
        let mut r1 = RECT::new(px(2.0), 0, cw - px(2.0), px(17.0));
        c.text(album, &mut r1, white, skin::font(skin::Font::Bold), flags);
        let mut r2 = RECT::new(px(2.0), px(17.0), cw - px(2.0), px(33.0));
        c.text(&a.artist, &mut r2, white, skin::font(skin::Font::Normal), flags);
    }) else {
        return false;
    };
    let t = Arc::new(gpu::plain(r.device, r.queue, cw as u32, ch as u32, pm.data()));
    s.caps.insert(i, (t, s.stamp));
    if s.caps.len() > MAX_CAPS {
        let mut old: Vec<(u64, usize)> = s.caps.iter().map(|(k, e)| (e.1, *k)).collect();
        old.sort_unstable();
        for (_, k) in old.into_iter().take(s.caps.len() - MAX_CAPS) {
            s.caps.remove(&k);
        }
    }
    true
}

/// Lay out and (re)draw the sleeves' pages when needed.
fn pages(s: &mut St, g: &Geo, r: &Render) {
    let l = g.l;
    let max_w = l.w - 2 * l.inset - l.s - l.s * 16 / 100;
    let focused = s.focused;
    for i in 0..s.sleeves.len() {
        s.sleeves[i].tracks.focused = focused;
        let relayout = {
            let t = &s.sleeves[i].tracks;
            t.layout.as_ref().is_none_or(|p| p.h != l.s || (p.w > max_w.max(l.s)) || (p.w < max_w && t.layout.as_ref().is_some_and(|p| p.cols > 1 && p.w < max_w.min(p.cols as i32 * px(300.0)))))
        };
        if relayout && s.sleeves[i].opening {
            s.sleeves[i].tracks.layout(l.s, (l.s + px(64.0)).min(max_w).max(l.s), max_w.max(l.s));
            s.sleeves[i].mips_stale = true;
            let n_panels = sgeo(g, &s.sleeves[i]).lens.len();
            let n_strips = s.sleeves[i].tracks.strips().len();
            s.sleeves[i].t_end = t_end(n_panels, n_strips);
            if s.sleeves[i].t > 50.0 {
                s.sleeves[i].t = s.sleeves[i].t_end;
            }
        }
        let sl = &s.sleeves[i];
        let Some(pl) = sl.tracks.layout.as_ref() else { continue };
        let (pw, ph) = (pl.w, pl.h);
        let need_plain = sl.tracks.dirty || sl.page.as_ref().is_none_or(|t| t.w != pw as u32 || t.h != ph as u32);
        let need_mips = !sl.open() && (sl.mips_stale || sl.page_mips.is_none());
        if !need_plain && !need_mips {
            continue;
        }
        let sl = &mut s.sleeves[i];
        let Some(pm) = draw_px(pw, ph, |c| sl.tracks.paint(c, &sl.pal)) else { continue };
        sl.tracks.dirty = false;
        let bytes = pm.data();
        match &sl.page {
            Some(t) if t.w == pw as u32 && t.h == ph as u32 => t.update(r.queue, bytes),
            _ => sl.page = Some(Arc::new(gpu::plain(r.device, r.queue, pw as u32, ph as u32, bytes))),
        }
        if need_mips || (!sl.open() && need_plain) {
            sl.page_mips = Some(Arc::new(gpu::cover(r.device, r.queue, pw as u32, ph as u32, bytes, false)));
            sl.mips_stale = false;
        } else if need_plain {
            sl.mips_stale = true;
        }
    }
}

// -------------------------------------------------------------- geometry ---

/// Geometry builder: vertices in clip space for the panel `w` x `h`, draw
/// commands merged when they share pass and texture.
struct Gb {
    w: f32,
    h: f32,
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
}

fn same_tex(a: &Option<Arc<Tex>>, b: Option<&Arc<Tex>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

impl Gb {
    fn vtx(&self, (x, y, d): (f32, f32, f32), uv: [f32; 2], aux: [f32; 2], c: [f32; 4], e: [f32; 4]) -> Vtx {
        Vtx { p: [(2.0 * x / self.w - 1.0) * d, (1.0 - 2.0 * y / self.h) * d, 0.0, d], uv, aux, c, e }
    }

    fn push(&mut self, pass: Pass, tex: Option<&Arc<Tex>>, first: usize) {
        let count = (self.verts.len() - first) as u32;
        if count == 0 {
            return;
        }
        if let Some(last) = self.cmds.last_mut() {
            if last.pass == pass && last.first + last.count == first as u32 && same_tex(&last.tex, tex) {
                last.count += count;
                return;
            }
        }
        self.cmds.push(Cmd { pass, tex: tex.cloned(), first: first as u32, count });
    }

    /// A quad from corners top-left, top-right, bottom-right, bottom-left.
    #[allow(clippy::too_many_arguments)]
    fn quad(&mut self, pass: Pass, tex: Option<&Arc<Tex>>, p: [(f32, f32, f32); 4], uv: [[f32; 2]; 4], aux: [[f32; 2]; 4], c: [[f32; 4]; 4], e: [f32; 4]) {
        let first = self.verts.len();
        let v: [Vtx; 4] = std::array::from_fn(|k| self.vtx(p[k], uv[k], aux[k], c[k], e));
        self.verts.extend_from_slice(&[v[0], v[1], v[2], v[0], v[2], v[3]]);
        self.push(pass, tex, first);
    }

    /// Screen-aligned textured rectangle.
    #[allow(clippy::too_many_arguments)]
    fn rect(&mut self, pass: Pass, tex: Option<&Arc<Tex>>, [x, y, w, h]: [f32; 4], [u0, v0, u1, v1]: [f32; 4], aux: [f32; 2], c: [f32; 4], e: [f32; 4]) {
        let p = [(x, y, 1.0), (x + w, y, 1.0), (x + w, y + h, 1.0), (x, y + h, 1.0)];
        self.quad(pass, tex, p, [[u0, v0], [u1, v0], [u1, v1], [u0, v1]], [aux; 4], [c; 4], e);
    }

    /// Vertical gradient (straight-alpha colours).
    fn solid(&mut self, [x, y, w, h]: [f32; 4], top: [f32; 4], bot: [f32; 4]) {
        let p = [(x, y, 1.0), (x + w, y, 1.0), (x + w, y + h, 1.0), (x, y + h, 1.0)];
        self.quad(Pass::Solid, None, p, [[0.0; 2]; 4], [[0.0; 2]; 4], [top, top, bot, bot], [0.0; 4]);
    }

    fn tri(&mut self, p: [(f32, f32); 3], c: [f32; 4]) {
        let first = self.verts.len();
        for q in p {
            let v = self.vtx((q.0, q.1, 1.0), [0.0; 2], [0.0; 2], c, [0.0; 4]);
            self.verts.push(v);
        }
        self.push(Pass::Solid, None, first);
    }

    /// Rounded box (filled or ring), soft edge `soft` (shadows, glows).
    #[allow(clippy::too_many_arguments)]
    fn shape(&mut self, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32, soft: f32, ring: f32, top: [f32; 4], bot: [f32; 4]) {
        let m = soft * 2.0 + 1.0;
        let (x0, y0, x1, y1) = (cx - hw - m, cy - hh - m, cx + hw + m, cy + hh + m);
        let p = [(x0, y0, 1.0), (x1, y0, 1.0), (x1, y1, 1.0), (x0, y1, 1.0)];
        let uv = [[x0 - cx, y0 - cy], [x1 - cx, y0 - cy], [x1 - cx, y1 - cy], [x0 - cx, y1 - cy]];
        self.quad(Pass::Shape, None, p, uv, [[hw, hh]; 4], [top, top, bot, bot], [radius, soft, ring, 0.0]);
    }

    fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), wd: f32, c: [f32; 4]) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let n = (dx * dx + dy * dy).sqrt().max(1e-3);
        let (nx, ny) = (-dy / n * wd / 2.0, dx / n * wd / 2.0);
        let p = [(x0 + nx, y0 + ny, 1.0), (x1 + nx, y1 + ny, 1.0), (x1 - nx, y1 - ny, 1.0), (x0 - nx, y0 - ny, 1.0)];
        self.quad(Pass::Solid, None, p, [[0.0; 2]; 4], [[0.0; 2]; 4], [c; 4], [0.0; 4]);
    }
}

fn rgba(c: [f32; 3], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], a]
}

fn mul(c: [f32; 3], k: f32) -> [f32; 3] {
    [c[0] * k, c[1] * k, c[2] * k]
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)]
}

fn color4(c: skin::COLORREF) -> [f32; 4] {
    let c3 = rgb3(c);
    [c3[0], c3[1], c3[2], 1.0]
}

/// Panel behind an open sleeve: a recessed glossy well with a notch.
fn draw_panel(s: &St, gb: &mut Gb, g: &Geo, row: usize, h: f32, now: Instant) {
    if h < 0.5 {
        return;
    }
    let l = &g.l;
    let y0 = g.panel_top(row);
    let w = l.w as f32;
    let acc = accent();
    // Glossy black well with a breath of the skin's depth tint.
    let td = rgb3(skin::cur().tint_deep);
    let flat = skin::is_flat();
    let base_top = [0.026 + td[0] * 0.04, 0.026 + td[1] * 0.04, 0.026 + td[2] * 0.04];
    let base_bot = [0.048 + td[0] * 0.09, 0.048 + td[1] * 0.09, 0.048 + td[2] * 0.09];
    // Flat skins: one solid colour, no light pools or shadows.
    let base_top = if flat { [0, 1, 2].map(|c| (base_top[c] + base_bot[c]) / 2.0) } else { base_top };
    let base_bot = if flat { base_top } else { base_bot };
    gb.solid([0.0, y0, w, h], rgba(base_top, 1.0), rgba(base_bot, 1.0));
    // Ambient light of the open album's colour behind its sleeve.
    let open = s.sleeves.iter().filter(|x| x.album / l.cols == row).map(|x| (x, smooth(x.t / 0.5) * if x.opening { 1.0 } else { (x.t / 0.6).min(1.0) })).collect::<Vec<_>>();
    for (sl, a) in &open {
        if *a <= 0.01 || flat {
            continue;
        }
        let sg = sgeo(g, sl);
        let cx = sg.hx - (sg.wl - sg.s) / 2.0;
        let cy = (sg.y0 + sg.s / 2.0).min(y0 + h - sg.s * 0.3);
        let hw = (sg.wl + sg.s) / 2.0;
        let ac = rgba(sl.tint, 0.13 * a);
        gb.shape(cx, cy, hw * 0.8, sg.s * 0.32, sg.s * 0.3, sg.s * 0.45, 0.0, ac, ac);
        // Soft shadow of the sleeve on the panel floor.
        let sh = smooth((sl.t - FLY.1 * 0.7) / 0.2);
        if sh > 0.0 {
            let open_w = sg.wl * smooth(phase(sl.t, FLAP));
            let c = [0.0, 0.0, 0.0, 0.55 * sh * a];
            gb.shape(sg.hx + sg.s / 2.0 - open_w / 2.0, sg.y0 + sg.s / 2.0 + px(6.0) as f32, (sg.s + open_w) / 2.0, sg.s / 2.0, px(4.0) as f32, px(12.0) as f32, 0.0, c, c);
        }
    }
    // Inner shadow at the top, light edge at the bottom (flat: a hairline).
    if flat {
        gb.solid([0.0, y0 + h - 1.0, w, 1.0], [0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]);
    } else {
        gb.solid([0.0, y0, w, (px(16.0) as f32).min(h)], [0.0, 0.0, 0.0, 0.55], [0.0, 0.0, 0.0, 0.0]);
        gb.solid([0.0, y0 + h - 1.0, w, 1.0], [1.0, 1.0, 1.0, 0.07], [1.0, 1.0, 1.0, 0.07]);
        gb.solid([0.0, y0 + h, w, px(6.0) as f32], [0.0, 0.0, 0.0, 0.35], [0.0, 0.0, 0.0, 0.0]);
    }
    // Notch pointing at the open album's cover, with the panel's lit edge.
    let Some(gp) = s.gaps.iter().find(|x| x.album / l.cols == row) else { return };
    let cx_of = |i: usize| g.cover(i).0 + l.thumb as f32 / 2.0;
    let nx = lerp(cx_of(gp.notch_from), cx_of(gp.album), gp.notch.at(now, s.slow));
    let a = (h / px(20.0) as f32).min(1.0);
    let (nw, nh) = (px(13.0) as f32, px(10.0) as f32);
    gb.tri([(nx - nw, y0 + 0.5), (nx, y0 - nh), (nx + nw, y0 + 0.5)], rgba(base_top, a));
    let edge = rgba(mul(acc, 0.9), 0.38 * a);
    let lw = 1.0;
    gb.line((0.0, y0 + 0.5), (nx - nw, y0 + 0.5), lw, edge);
    gb.line((nx - nw, y0 + 0.5), (nx, y0 - nh), lw, edge);
    gb.line((nx, y0 - nh), (nx + nw, y0 + 0.5), lw, edge);
    gb.line((nx + nw, y0 + 0.5), (w, y0 + 0.5), lw, edge);
}

/// One cell: cover (lifted on hover, with glint), shadow, selection,
/// caption, play button; an empty slot while its sleeve is out.
fn draw_cell(s: &mut St, gb: &mut Gb, g: &Geo, i: usize, budget: &mut usize, r: &Render) {
    let (x, y, t) = g.cover(i);
    let l = g.l;
    let focused = s.focused;
    let (lift, glint) = s.lift.get(&i).map(|e| (smooth(e.0), e.1.elapsed().as_secs_f32() / s.slow)).unwrap_or((0.0, 9.0));
    let out = s.sleeves.iter().any(|x| x.album == i && x.t > 0.0);
    let k = px(1.0) as f32;
    if s.sel == Some(i) && !out {
        let acc = accent();
        let (fill, ring) = if focused { (rgba(acc, 0.30), rgba(acc, 0.95)) } else { ([0.52, 0.54, 0.54, 0.22], [0.62, 0.64, 0.64, 0.6]) };
        gb.shape(x + t / 2.0, y + t / 2.0 - 3.0 * k * lift, t / 2.0 + 5.0 * k, t / 2.0 + 5.0 * k, 7.0 * k, 0.8, 0.0, fill, fill);
        gb.shape(x + t / 2.0, y + t / 2.0 - 3.0 * k * lift, t / 2.0 + 5.0 * k, t / 2.0 + 5.0 * k, 7.0 * k, 0.8, 1.2 * k, ring, ring);
    }
    if out {
        // The slot the cover left: a faint recess.
        gb.shape(x + t / 2.0, y + t / 2.0, t / 2.0, t / 2.0, 4.0 * k, 0.8, 0.0, [0.0, 0.0, 0.0, 0.45], [0.0, 0.0, 0.0, 0.25]);
        gb.shape(x + t / 2.0, y + t / 2.0, t / 2.0, t / 2.0, 4.0 * k, 0.8, 1.0, [1.0, 1.0, 1.0, 0.06], [1.0, 1.0, 1.0, 0.1]);
    } else {
        let sc = 1.0 + 0.05 * lift;
        let (cx, cy) = (x + t / 2.0, y + t / 2.0 - 6.0 * k * lift);
        let hs = t * sc / 2.0;
        let flat = skin::is_flat();
        if !flat {
            gb.shape(cx, cy + (3.0 + 9.0 * lift) * k, hs - (2.0 + 4.0 * lift) * k, hs - 2.0 * k, 4.0 * k, (4.0 + 12.0 * lift) * k, 0.0, [0.0, 0.0, 0.0, 0.55 + 0.3 * lift], [0.0, 0.0, 0.0, 0.7 + 0.3 * lift]);
        }
        if lift > 0.0 && !flat {
            // Rim light of the accent around the lifted cover.
            let acc = accent();
            gb.shape(cx, cy, hs, hs, 3.0 * k, 9.0 * k, 0.0, rgba(acc, 0.30 * lift), rgba(acc, 0.18 * lift));
        }
        let key = s.albums[i].first_track;
        if let Some(tex) = art(s, key, l.thumb > 170) {
            let gl = if lift > 0.0 { (-0.35 + 1.7 * (glint / 0.6)).min(3.0) } else { 3.0 };
            gb.rect(Pass::Art, Some(&tex), [(cx - hs).round(), (cy - hs).round(), (hs * 2.0).round(), (hs * 2.0).round()], crop(&tex), [1.0 + 0.04 * lift, 0.0], [1.0; 4], [gl, 0.55 * lift, 0.25 + 0.5 * lift, 0.0]);
        }
        // Hairline frame.
        gb.shape(cx, cy, hs, hs, 0.0, 0.6, 1.0, [1.0, 1.0, 1.0, 0.07 + 0.08 * lift], [0.0, 0.0, 0.0, 0.3]);
        if lift > 0.01 && s.hover == Some(i) {
            if let Some((b, _)) = s.play_btn.as_ref() {
                let bt = b[s.hover_play as usize].clone();
                let (bw, bh) = (bt.w as f32, bt.h as f32);
                let (bx, by) = play_btn_pos(cx, cy, hs);
                gb.rect(Pass::Premul, Some(&bt), [(bx - bw / 2.0).round(), (by - bh / 2.0).round(), bw, bh], [0.0, 0.0, 1.0, 1.0], [0.0; 2], [1.0, 1.0, 1.0, lift], [0.0; 4]);
            }
        }
    }
    if caption(s, i, &l, budget, r) {
        let sk = skin::cur();
        let tex = s.caps.get(&i).map(|e| e.0.clone()).unwrap_or_else(|| unreachable!());
        let (cw, ch) = (tex.w as f32, tex.h as f32);
        let cxl = (l.x0 + (i % l.cols) as i32 * l.cw + px(4.0)) as f32;
        let cy = (y + t + 6.0 * k).round();
        let split = px(17.0) as f32 / ch;
        let title_c = color4(if s.sel == Some(i) && focused { sk.sel_text } else { sk.row_text });
        let dim_c = color4(sk.dim);
        for (v0, v1, c) in [(0.0, split, title_c), (split, 1.0, dim_c)] {
            let p = [(cxl, cy + v0 * ch, 1.0), (cxl + cw, cy + v0 * ch, 1.0), (cxl + cw, cy + v1 * ch, 1.0), (cxl, cy + v1 * ch, 1.0)];
            gb.quad(Pass::Tint, Some(&tex), p, [[0.0, v0], [1.0, v0], [1.0, v1], [0.0, v1]], [[0.0; 2]; 4], [c; 4], [0.0; 4]);
        }
    }
}

fn play_btn_pos(cx: f32, cy: f32, hs: f32) -> (f32, f32) {
    let m = px(26.0) as f32;
    (cx + hs - m, cy + hs - m)
}

/// The sleeve's panels: chain positions in (x, z) and their angles.
struct Chain {
    pts: Vec<(f32, f32)>,
    psi: Vec<f32>,
}

fn chain(sg: &SGeo, t: f32) -> Chain {
    let n = sg.lens.len();
    let mut pts = vec![(sg.hx, 0.0)];
    let mut psi = Vec::with_capacity(n);
    let mut prev = 0.0f32;
    for j in 0..n {
        let u = if j == 0 { in_out(phase(t, FLAP)) } else { in_out(phase(t, (PANEL0 + (j - 1) as f32 * PANEL_STEP, PANEL0 + (j - 1) as f32 * PANEL_STEP + PANEL_DUR))) };
        let a = if j == 0 { u * PI } else { prev - PI + u * PI };
        psi.push(a);
        let (x, z) = pts[j];
        pts.push((x + sg.lens[j] * a.cos(), z + sg.lens[j] * a.sin()));
        prev = a;
    }
    Chain { pts, psi }
}

struct DiscDraw {
    cx: f32,
    cy: f32,
    r: f32,
    album: usize,
}

/// Draw sleeve `sl`: flying cover, tray and disc, the opening panels with
/// the page (rows cascading in).
fn draw_sleeve(s: &St, gb: &mut Gb, g: &Geo, sl: &Sleeve, disc_out: &mut Option<DiscDraw>) {
    let sg = sgeo(g, sl);
    let t = sl.t.max(0.0);
    if sl.t <= 0.0 && !sl.opening {
        return;
    }
    let Some(art) = art(s, sl.key, true) else { return };
    let cuv = crop(&art);
    let cam = sg.cam;
    let fly = in_out(phase(t, FLY));
    let k = px(1.0) as f32;
    if t < FLY.1 || sl.t < 0.0 {
        // In flight: from the cell to the closed sleeve.
        let (cx0, cy0, ct) = g.cover(sl.album);
        let (ax, ay, asz) = (cx0 + ct / 2.0, cy0 + ct / 2.0, ct);
        let (bx, by, bsz) = (sg.hx + sg.s / 2.0, sg.y0 + sg.s / 2.0, sg.s);
        let (x, y) = (lerp(ax, bx, fly), lerp(ay, by, fly) - (PI * fly).sin() * sg.s * 0.12);
        let hsz = lerp(asz, bsz, fly) / 2.0;
        let z = (PI * fly).sin() * sg.s * 0.30;
        let yaw = (PI * fly).sin() * 0.32 * if bx < ax { 1.0 } else { -1.0 };
        let (sn, cs) = yaw.sin_cos();
        let fc = Cam { cx: x, cy: y, f: cam.f };
        let p = |dx: f32, dy: f32| fc.p(x + dx * cs, y + dy, z + dx * sn);
        // Shadow under the flying cover.
        let sh = 0.35 + 0.25 * (PI * fly).sin();
        gb.shape(x + 10.0 * k * (PI * fly).sin(), y + hsz * 0.15 + 18.0 * k * (PI * fly).sin(), hsz * 0.95, hsz * 0.95, 4.0 * k, (6.0 + 22.0 * (PI * fly).sin()) * k, 0.0, [0.0, 0.0, 0.0, sh], [0.0, 0.0, 0.0, sh]);
        let quad = [p(-hsz, -hsz), p(hsz, -hsz), p(hsz, hsz), p(-hsz, hsz)];
        let uv = [[cuv[0], cuv[1]], [cuv[2], cuv[1]], [cuv[2], cuv[3]], [cuv[0], cuv[3]]];
        let gl = -0.4 + 1.8 * fly;
        gb.quad(Pass::Art, Some(&art), quad, uv, [[1.0, 0.0]; 4], [[1.0; 4]; 4], [gl, 0.35 * (PI * fly).sin(), 0.6, 0.0]);
        return;
    }
    let ch = chain(&sg, t);
    let flap = ch.psi[0];
    // Tray (only once the front lifts).
    let (tx, ty, ts) = (sg.hx, sg.y0, sg.s);
    if flap > 0.001 {
        gb.shape(tx + ts / 2.0, ty + ts / 2.0, ts / 2.0, ts / 2.0, 3.0 * k, 0.7, 0.0, [0.105, 0.11, 0.122, 1.0], [0.045, 0.047, 0.053, 1.0]);
        gb.shape(tx + ts / 2.0, ty + ts / 2.0, ts / 2.0 - 1.0, ts / 2.0 - 1.0, 3.0 * k, 0.7, 1.0, [1.0, 1.0, 1.0, 0.10], [1.0, 1.0, 1.0, 0.03]);
        // Recess and hub.
        let (dcx, dcy) = (tx + ts / 2.0, ty + ts / 2.0);
        let r = ts * 0.46;
        gb.shape(dcx, dcy, r + 3.0 * k, r + 3.0 * k, r + 3.0 * k, 1.5 * k, 0.0, [0.02, 0.02, 0.025, 0.9], [0.07, 0.072, 0.08, 0.9]);
        gb.shape(dcx, dcy, r * 0.2, r * 0.2, r * 0.2, 0.8, 0.0, [0.28, 0.29, 0.31, 1.0], [0.12, 0.125, 0.135, 1.0]);
        gb.shape(dcx, dcy, r * 0.13, r * 0.13, r * 0.13, 0.8, 1.4 * k, [0.55, 0.57, 0.6, 0.8], [0.3, 0.31, 0.33, 0.8]);
        // Light from the opening front falling across the tray.
        let lift = (flap / PI).clamp(0.0, 1.0);
        gb.solid([tx, ty, (ts * 0.55 * (1.0 - lift)).max(1.0), ts], [0.0, 0.0, 0.0, 0.5 * (1.0 - lift)], [0.0, 0.0, 0.0, 0.5 * (1.0 - lift)]);
        // Disc.
        let out = if s.disc.album == Some(sl.album) { s.disc.lift } else { 0.0 };
        let dz = out * ts * 0.07;
        let (px_, py_, d) = cam.p(dcx + out * ts * 0.14, dcy, dz);
        let rr = r / d;
        if out > 0.0 {
            gb.shape(dcx + out * (ts * 0.14 + 8.0 * k), dcy + out * 12.0 * k, r, r, r, (2.0 + 16.0 * out) * k, 0.0, [0.0, 0.0, 0.0, 0.6 * out], [0.0, 0.0, 0.0, 0.6 * out]);
        }
        let m = rr + px(22.0) as f32;
        let kk = m / rr;
        let c = [0.0, 0.0, 1.0 - out, 1.0];
        let p = [(px_ - m, py_ - m, 1.0), (px_ + m, py_ - m, 1.0), (px_ + m, py_ + m, 1.0), (px_ - m, py_ + m, 1.0)];
        let uv = [[-kk, -kk], [kk, -kk], [kk, kk], [-kk, kk]];
        gb.quad(Pass::Disc, Some(&art), p, uv, [[0.0; 2]; 4], [c; 4], [0.0; 4]);
        *disc_out = Some(DiscDraw { cx: px_, cy: py_, r: rr, album: sl.album });
        // Spine shadow at the hinge.
        gb.solid([tx - 2.0 * k, ty, 4.0 * k, ts], [0.0, 0.0, 0.0, 0.35 * lift], [0.0, 0.0, 0.0, 0.35 * lift]);
    }
    // The panels, back to front by the fold.
    let mut order = Vec::with_capacity(sg.lens.len());
    let inner_vis = |j: usize| {
        let a = cam.p(ch.pts[j].0, sg.y0, ch.pts[j].1).0;
        let b = cam.p(ch.pts[j + 1].0, sg.y0, ch.pts[j + 1].1).0;
        b < a
    };
    fn order_rec(j: usize, n: usize, vis: &dyn Fn(usize) -> bool, out: &mut Vec<usize>) {
        if j >= n {
            return;
        }
        if vis(j) {
            out.push(j);
            order_rec(j + 1, n, vis, out);
        } else {
            order_rec(j + 1, n, vis, out);
            out.push(j);
        }
    }
    order_rec(0, sg.lens.len(), &inner_vis, &mut order);
    let bg = tracks::pal_bg(&sl.pal);
    let page = if sl.open() { sl.page.as_ref() } else { sl.page_mips.as_ref().or(sl.page.as_ref()) };
    let strips = sl.tracks.strips();
    let mut cum = vec![0.0f32];
    for len in &sg.lens {
        cum.push(cum.last().copied().unwrap_or(0.0) + len);
    }
    for j in order {
        let (a, b) = (ch.pts[j], ch.pts[j + 1]);
        let psi = ch.psi[j];
        let bright = 0.40 + 0.60 * psi.cos().abs().powf(0.7);
        let at = |s01: f32, y: f32| {
            let x = lerp(a.0, b.0, s01);
            let z = lerp(a.1, b.1, s01);
            cam.p(x, sg.y0 + y, z)
        };
        let corners = [at(0.0, 0.0), at(1.0, 0.0), at(1.0, sg.s), at(0.0, sg.s)];
        if inner_vis(j) {
            // Inside: the page's slice [wl - cum[j+1], wl - cum[j]].
            let c = rgba(mul(bg, bright), 1.0);
            gb.quad(Pass::Solid, None, corners, [[0.0; 2]; 4], [[0.0; 2]; 4], [c; 4], [0.0; 4]);
            let Some(pt) = page else { continue };
            let (pw, ph) = (pt.w as f32, pt.h as f32);
            let x_hi = sg.wl - cum[j];
            let x_lo = sg.wl - cum[j + 1];
            let full = sl.open();
            let list: Vec<(f32, RECT)> = if full { vec![(0.0, RECT::new(0, 0, pw as i32, ph as i32))] } else { strips.clone() };
            for (ord, r) in list {
                let alpha = if full {
                    1.0
                } else if ord == 0.0 {
                    smooth((t - ROWS0 + 0.1) / ROW_DUR)
                } else {
                    smooth((t - ROWS0 - ord * ROW_STEP) / ROW_DUR)
                };
                if alpha <= 0.002 {
                    continue;
                }
                let (rx0, rx1) = ((r.left as f32).max(x_lo), (r.right as f32).min(x_hi));
                if rx1 <= rx0 {
                    continue;
                }
                let (ry0, ry1) = (r.top as f32, r.bottom as f32);
                // Page x -> position along the panel (0 at a, 1 at b).
                let sp = |x: f32| (x_hi - x) / (x_hi - x_lo);
                let q = [at(sp(rx0), ry0), at(sp(rx1), ry0), at(sp(rx1), ry1), at(sp(rx0), ry1)];
                let uv = [[rx0 / pw, ry0 / ph], [rx1 / pw, ry0 / ph], [rx1 / pw, ry1 / ph], [rx0 / pw, ry1 / ph]];
                gb.quad(Pass::Cover, Some(pt), q, uv, [[bright, 0.0]; 4], [[1.0, 1.0, 1.0, alpha]; 4], [0.0; 4]);
            }
            // Crease shading where panels meet.
            if j + 1 < sg.lens.len() && full {
                let (x, y0) = (b.0, sg.y0);
                gb.solid([x - 1.0, y0, 1.0, sg.s], [0.0, 0.0, 0.0, 0.07], [0.0, 0.0, 0.0, 0.12]);
                gb.solid([x, y0, 1.0, sg.s], [1.0, 1.0, 1.0, 0.025], [1.0, 1.0, 1.0, 0.04]);
            }
        } else if j == 0 {
            // The front: the album cover.
            let uv = [[cuv[0], cuv[1]], [cuv[2], cuv[1]], [cuv[2], cuv[3]], [cuv[0], cuv[3]]];
            let gl = if t < FLAP.0 + 0.2 { -0.4 + 1.8 * fly } else { 3.0 };
            gb.quad(Pass::Art, Some(&art), corners, uv, [[bright, 0.0]; 4], [[1.0; 4]; 4], [gl, 0.3, 0.5, 0.0]);
        } else {
            // Outside of an inner panel: plain card.
            let c0 = rgba(mul(bg, bright * 0.78), 1.0);
            let c1 = rgba(mul(bg, bright * 0.62), 1.0);
            gb.quad(Pass::Solid, None, corners, [[0.0; 2]; 4], [[0.0; 2]; 4], [c0, c0, c1, c1], [0.0; 4]);
        }
    }
    // Live overlays once the page lies flat: the playing track's marker.
    if sl.open() {
        if let (Some(p), Some(_)) = (sl.tracks.playing, page) {
            if let Some(r) = sl.tracks.row_rect(p) {
                let ox = sg.hx - sg.wl;
                let tm = s.t0.elapsed().as_secs_f32();
                let pulse = if sl.tracks.paused { 0.35 } else { 0.5 + 0.5 * (tm * 3.4).sin() };
                let acc = accent();
                let (mx, my) = (ox + r.left as f32 + px(13.0) as f32, sg.y0 + (r.top + r.bottom) as f32 / 2.0);
                gb.shape(mx, my, 3.0 * k, 3.0 * k, 3.0 * k, (5.0 + 5.0 * pulse) * k, 0.0, rgba(acc, 0.35 + 0.4 * pulse), rgba(acc, 0.35 + 0.4 * pulse));
                gb.shape(mx, my, 3.2 * k, 3.2 * k, 3.2 * k, 0.7, 0.0, rgba(mix3(acc, [1.0; 3], 0.45), 1.0), rgba(mix3(acc, [1.0; 3], 0.25), 1.0));
            }
        }
    }
}

/// Disc constants: spin, sheen, the album's progress and track starts.
fn disc_consts(s: &St, d: &DiscDraw) -> (gpu::VizConsts, [f32; gpu::VIZ_DATA]) {
    let acc = accent();
    let sl = s.sleeves.iter().find(|x| x.album == d.album);
    let tm = s.t0.elapsed().as_secs_f32();
    let mut c = gpu::VizConsts::default();
    let mut data = [0.0f32; gpu::VIZ_DATA];
    let (mut prog, mut ticks) = (0.0f32, 0usize);
    if let Some(sl) = sl {
        let total: f64 = sl.tracks.list.iter().map(|t| t.dur_ms as f64 / 1000.0).sum::<f64>().max(1e-3);
        let mut acc_t = 0.0f64;
        for (i, t) in sl.tracks.list.iter().enumerate() {
            if i > 0 && ticks < 32 {
                data[256 + ticks] = (acc_t / total) as f32;
                ticks += 1;
            }
            acc_t += t.dur_ms as f64 / 1000.0;
        }
        if let (Some(p), Some((_, _, pos, _))) = (sl.tracks.playing, playing()) {
            let start: f64 = sl.tracks.list[..p].iter().map(|t| t.dur_ms as f64 / 1000.0).sum();
            prog = ((start + pos) / total).clamp(0.0, 1.0) as f32;
        }
    }
    // Key light azimuth: fixed up-left, drifting a little.
    let sheen = -0.75 + 0.12 * (tm * 0.11).sin();
    let tint = sl.map_or(acc, |x| x.tint);
    let sk = skin::cur();
    let (hi, alt) = (rgb3(sk.accent_hi), rgb3(sk.viz_alt));
    c.v[0] = [tm % 3600.0, 0.0, 0.0, 0.0];
    c.v[3] = [tint[0], tint[1], tint[2], 0.0];
    c.v[4] = [acc[0], acc[1], acc[2], 0.0];
    c.d[0] = [d.cx, d.cy, d.r, s.disc.spin];
    c.d[1] = [prog, ticks as f32, sheen, -1.0e6];
    c.d[2] = [0.0, 0.0, 0.0, 0.5 + 0.5 * (tm * 2.2).sin()];
    c.d[3] = [hi[0], hi[1], hi[2], s.disc.v];
    c.d[4] = [alt[0], alt[1], alt[2], 0.0];
    (c, data)
}

// ---------------------------------------------------------------- frame ---

/// Build and draw one frame (the GPU panel's render).
fn frame(s: &mut St, r: &mut Render) {
    let now = Instant::now();
    let (w, ht) = (r.width as i32, r.height as i32);
    s.size = (w.max(1), ht.max(1));
    let l = s.lay();
    reskin(s);
    let moving = step(s, &l, now);
    *DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((r.device.clone(), r.queue.clone()));
    if s.renderer.is_none() {
        s.renderer = Some(Renderer::new(r.device, r.queue));
    }
    let rev = skin::rev();
    if s.placeholder.as_ref().is_none_or(|p| p.1 != rev) {
        s.placeholder = crate::flow::make_placeholder(r.device, r.queue).map(|t| (t, rev));
    }
    let g = geo(s, l, now);
    update_art(s, &g);
    play_buttons(s, r);
    pages(s, &g, r);
    let mut gb = Gb { w: w as f32, h: ht as f32, verts: std::mem::take(&mut s.verts), cmds: std::mem::take(&mut s.cmds) };
    gb.verts.clear();
    gb.cmds.clear();
    let bg = color4(skin::cur().list_bg);
    gb.solid([0.0, 0.0, w as f32, ht as f32], bg, bg);
    // Panels.
    for &(row, gh) in &g.gaps {
        draw_panel(s, &mut gb, &g, row, gh, now);
    }
    // Cells.
    let mut budget = CAPS_PER_FRAME;
    let mut row = g.first_row();
    let rows = s.rows(&l);
    while row < rows && g.row_y(row) - g.top < ht as f32 {
        for c in 0..l.cols {
            let i = row * l.cols + c;
            if i >= s.albums.len() {
                break;
            }
            draw_cell(s, &mut gb, &g, i, &mut budget, r);
        }
        row += 1;
    }
    // Sleeves on top: folding ones first.
    let mut disc = None;
    let order: Vec<usize> = (0..s.sleeves.len()).filter(|&i| !s.sleeves[i].opening).chain((0..s.sleeves.len()).filter(|&i| s.sleeves[i].opening)).collect();
    for i in order {
        let sl = &s.sleeves[i];
        let mut d = None;
        draw_sleeve(s, &mut gb, &g, sl, &mut d);
        if d.is_some() && (sl.opening || disc.is_none()) {
            disc = d;
        }
    }
    let disc_consts = disc.as_ref().map(|d| disc_consts(s, d));
    // g3.w: flat skin (no glint or sheen on the cover art).
    let flat = if skin::is_flat() { 1.0 } else { 0.0 };
    let consts = Consts { g0: [w as f32, ht as f32, 1.0e9, 0.0], g1: [0.0, 1.0e9, 1.0, 1.0], g2: [0.0; 4], g3: [0.0, 0.0, 0.0, flat] };
    if let Some(rd) = s.renderer.as_mut() {
        if let Some((vc, vd)) = &disc_consts {
            rd.set_viz(r.queue, vc, vd);
        }
        rd.render(r.device, r.queue, r.encoder, r.target, r.width, r.height, &gb.verts, &gb.cmds, &consts);
    }
    s.verts = gb.verts;
    s.cmds = gb.cmds;
    s.cmds.clear();
    let more = moving || s.more || !s.requested.is_empty();
    if let Some(id) = s.id {
        lime_ui::animate(id, more);
        // The scroll bar (2D layer) follows.
        let bar = (s.top.round() as i32, g.content_h(rows).round() as i32);
        if bar != s.bar_shown {
            lime_ui::invalidate_rect(id, RECT::new(w - px(14.0), 0, w, ht));
        }
    }
}

/// Scroll bar thumb (y, height), None when everything fits.
fn thumb(s: &St) -> Option<(f32, f32)> {
    let l = s.lay();
    let g = geo(s, l, Instant::now());
    let content = g.content_h(s.rows(&l));
    let vh = l.h as f32;
    if content <= vh + 0.5 {
        return None;
    }
    let th = (vh * vh / content).max(px(24.0) as f32).min(vh);
    let max = content - vh;
    Some(((vh - th) * (s.top / max).clamp(0.0, 1.0), th))
}

/// The 2D layer: an overlay scroll bar.
fn paint_bar(s: &mut St, c: &mut Canvas) {
    let l = s.lay();
    let g = geo(s, l, Instant::now());
    s.bar_shown = (s.top.round() as i32, g.content_h(s.rows(&l)).round() as i32);
    if let Some((ty, th)) = thumb(s) {
        let k = px(1.0) as f32;
        let w = if s.bar_drag.is_some() { 7.0 * k } else { 5.0 * k };
        c.rrect_a(l.w as f32 - w - 3.0 * k, ty + 2.0 * k, w, th - 4.0 * k, w / 2.0, Fill::A(wa(if s.bar_drag.is_some() { 110 } else { 70 })), None);
    }
}

// ---------------------------------------------------------------- input ---

#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    /// Album cover (`play`: on its play button).
    Cover(usize, bool),
    /// The open sleeve's page.
    Page(Hit),
    /// The disc / tray of the open sleeve.
    Disc,
    Panel,
    Empty,
}

fn at(s: &St, x: i32, y: i32) -> At {
    let l = s.lay();
    let now = Instant::now();
    let g = geo(s, l, now);
    let (fx, fy) = (x as f32, y as f32);
    // The open sleeve.
    if let Some(sl) = s.sleeves.iter().find(|x| x.open()) {
        let sg = sgeo(&g, sl);
        let (px0, py0) = (sg.hx - sg.wl, sg.y0);
        if fx >= px0 && fx < sg.hx && fy >= py0 && fy < py0 + sg.s {
            if let Some(h) = sl.tracks.hit((fx - px0) as i32, (fy - py0) as i32) {
                return At::Page(h);
            }
        }
        if fx >= sg.hx && fx < sg.hx + sg.s && fy >= sg.y0 && fy < sg.y0 + sg.s {
            return At::Disc;
        }
    }
    // Panels.
    for &(row, gh) in &g.gaps {
        let y0 = g.panel_top(row);
        if fy >= y0 && fy < y0 + gh {
            return At::Panel;
        }
    }
    // Cells.
    let rows = s.rows(&l);
    let mut r = g.first_row();
    while r < rows && g.row_y(r) - g.top < l.h as f32 {
        let ry = g.row_y(r) - g.top;
        if fy >= ry && fy < ry + l.ch as f32 {
            let cx = x - l.x0;
            if cx < 0 || cx / l.cw >= l.cols as i32 {
                return At::Empty;
            }
            let i = r * l.cols + (cx / l.cw) as usize;
            if i >= s.albums.len() {
                return At::Empty;
            }
            let (x0, y0, t) = g.cover(i);
            let lift = s.lift.get(&i).map_or(0.0, |e| smooth(e.0));
            let hs = t / 2.0 * (1.0 + 0.05 * lift);
            let (cx, cy) = (x0 + t / 2.0, y0 + t / 2.0 - 6.0 * px(1.0) as f32 * lift);
            let (bx, by) = play_btn_pos(cx, cy, hs);
            let on_btn = (fx - bx).hypot(fy - by) < px(18.0) as f32;
            let on_cover = fx >= x0 - 4.0 && fx < x0 + t + 4.0 && fy >= y0 - 6.0 && fy < y0 + t + px(40.0) as f32;
            if on_cover || on_btn {
                return At::Cover(i, on_btn && s.sleeves.iter().all(|x| x.album != i || x.t <= 0.0));
            }
            return At::Empty;
        }
        r += 1;
    }
    At::Empty
}

/// Mouse moved to (x, y): hover states and the pointer shape.
fn hover(x: i32, y: i32) {
    let changed = with(|s| {
        let a = at(s, x, y);
        let (cover, play) = match a {
            At::Cover(i, p) => (Some(i), p),
            _ => (None, false),
        };
        let mut changed = false;
        if cover != s.hover {
            if let Some(i) = cover {
                let e = s.lift.entry(i).or_insert((0.0, Instant::now()));
                if e.0 < 0.3 {
                    e.1 = Instant::now();
                }
            }
            s.hover = cover;
            changed = true;
        }
        if play != s.hover_play {
            s.hover_play = play;
            changed = true;
        }
        let page_hit = match a {
            At::Page(hh) => Some(hh),
            _ => None,
        };
        if let Some(sl) = s.sleeves.iter_mut().find(|x| x.open()) {
            let hh = page_hit.filter(|h| *h != Hit::Page);
            if sl.tracks.hover != hh {
                sl.tracks.hover = hh;
                sl.tracks.dirty = true;
                changed = true;
            }
        }
        let hand = matches!(a, At::Cover(..) | At::Disc | At::Page(Hit::Play | Hit::Shuffle | Hit::Row(_, Some(_))));
        lime_ui::set_cursor(if hand { lime_ui::Cursor::Pointer } else { lime_ui::Cursor::Default });
        changed
    })
    .unwrap_or(false);
    if changed {
        kick();
    }
}

fn mouse_down(x: i32, y: i32, dbl: bool, mods: Mods) {
    let a = with(|s| at(s, x, y)).unwrap_or(At::Empty);
    let (cmd, shift) = (mods.cmd, mods.shift);
    match a {
        At::Cover(i, true) => play_album(i, 0, false),
        At::Cover(i, false) => {
            let open = open_index();
            if dbl {
                if open != Some(i) {
                    open_album(i, Open::Click);
                }
                play_album(i, 0, false);
            } else if open == Some(i) {
                close_album();
            } else {
                with(|s| s.sel = Some(i));
                open_album(i, Open::Click);
            }
        }
        At::Page(Hit::Play) | At::Page(Hit::Shuffle) => {
            let shuffle = a == At::Page(Hit::Shuffle);
            if let Some(i) = open_index() {
                with(|s| {
                    if let Some(sl) = s.sleeves.iter_mut().find(|x| x.opening) {
                        sl.tracks.pressed = Some(if shuffle { Hit::Shuffle } else { Hit::Play });
                        sl.tracks.dirty = true;
                    }
                });
                play_album(i, 0, shuffle);
            }
        }
        At::Page(Hit::Row(r, star)) => {
            let rate = with(|s| {
                let sl = s.sleeves.iter_mut().find(|x| x.opening)?;
                let id = sl.tracks.list.get(r)?.id;
                let cur = sl.tracks.list[r].stars;
                if let (Some(n), false, false, false) = (star, cmd, shift, dbl) {
                    let n = if n == cur { 0 } else { n };
                    return Some((id, n));
                }
                let maybe_drag = sl.tracks.click(r, cmd, shift);
                s.drag = Drag { down: Some((x, y)), pending: maybe_drag.then_some(r), dragging: false };
                None
            })
            .flatten();
            if let Some((id, n)) = rate {
                app::set_rating(&[id], n);
                tracks_changed();
            } else if dbl {
                if let Some(i) = open_index() {
                    play_album(i, r, false);
                }
            } else if let Some(id) = id() {
                lime_ui::set_capture(id);
            }
            kick();
        }
        At::Disc => {
            let loaded = with(|s| s.disc.album.is_some() && s.disc.album == s.sleeves.iter().find(|x| x.opening).map(|x| x.album)).unwrap_or(false);
            if loaded {
                play_pause();
            } else if let Some(i) = open_index() {
                play_album(i, 0, false);
            }
        }
        At::Page(Hit::Page) | At::Panel => {}
        At::Empty => {
            with(|s| s.sel = None);
            kick();
        }
    }
}

/// Step to the album `d` places away (Left / Right), the panel in place.
fn step_album(d: i32) {
    let Some((cur, n)) = with(|s| (s.sleeves.iter().find(|x| x.opening).map(|x| x.album).or(s.sel), s.albums.len())) else { return };
    let Some(cur) = cur else { return };
    let t = (cur as i64 + d as i64).clamp(0, n as i64 - 1) as usize;
    if t == cur {
        return;
    }
    with(|s| s.sel = Some(t));
    if open_index().is_some() {
        open_album(t, Open::InPlace);
    } else {
        ensure_cell_visible(t);
    }
}

fn ensure_cell_visible(i: usize) {
    with(|s| {
        let l = s.lay();
        let g = geo(s, l, Instant::now());
        let y = g.row_y(i / l.cols);
        if y - s.target < 0.0 {
            s.target = y - l.pad as f32;
        } else if y + l.ch as f32 - s.target > l.h as f32 {
            s.target = y + l.ch as f32 - l.h as f32;
        }
        s.anchor = None;
    });
    kick();
}

/// Song shortcuts on track ids: rating (cmd 0..5), remove from library.
fn on_key_ids(k: u16, mods: Mods, ids: &[i64]) -> bool {
    if ids.is_empty() {
        return false;
    }
    if mods.cmd && (b'0' as u16..=b'5' as u16).contains(&k) {
        app::set_rating(ids, (k - b'0' as u16) as u8);
        tracks_changed();
        return true;
    }
    if k == vk::BACK || k == vk::DELETE {
        crate::actions::delete_ids(ids);
        return true;
    }
    false
}

fn key(k: u16, mods: Mods) -> bool {
    let (cmd, shift) = (mods.cmd, mods.shift);
    let open = open_index();
    if k == vk::SPACE {
        play_pause();
        return true;
    }
    if let Some(a) = open {
        // The tracklist has the keys.
        let ids = with(|s| s.sleeves.iter().find(|x| x.opening).map(|x| x.tracks.selected_ids())).flatten().unwrap_or_default();
        if on_key_ids(k, mods, &ids) {
            return true;
        }
        match k {
            vk::ESCAPE => close_album(),
            vk::LEFT => step_album(-1),
            vk::RIGHT => step_album(1),
            vk::RETURN => {
                let from = with(|s| s.sleeves.iter().find(|x| x.opening).and_then(|x| x.tracks.focus.or(x.tracks.selected().first().copied()))).flatten().unwrap_or(0);
                play_album(a, from, false);
            }
            vk::UP | vk::DOWN | vk::PRIOR | vk::NEXT | vk::HOME | vk::END => {
                with(|s| {
                    let Some(sl) = s.sleeves.iter_mut().find(|x| x.opening) else { return };
                    let n = sl.tracks.list.len();
                    if n == 0 {
                        return;
                    }
                    let per = sl.tracks.layout.as_ref().map_or(10, |l| l.per_col.max(1));
                    let cur = sl.tracks.focus;
                    let c = cur.unwrap_or(0);
                    let t = match k {
                        vk::UP | vk::DOWN if cur.is_none() => 0,
                        vk::UP => c.saturating_sub(1),
                        vk::DOWN => (c + 1).min(n - 1),
                        vk::PRIOR => c.saturating_sub(per),
                        vk::NEXT => (c + per).min(n - 1),
                        vk::HOME => 0,
                        _ => n - 1,
                    };
                    sl.tracks.move_to(t, shift);
                });
            }
            v if cmd && v == b'A' as u16 => {
                with(|s| {
                    if let Some(sl) = s.sleeves.iter_mut().find(|x| x.opening) {
                        sl.tracks.select_all();
                    }
                });
            }
            _ => return false,
        }
        kick();
        return true;
    }
    let (sel, n, cols) = with(|s| (s.sel, s.albums.len(), s.lay().cols)).unwrap_or((None, 0, 1));
    if n == 0 {
        return false;
    }
    let cur = sel.unwrap_or(0);
    let t = match k {
        vk::LEFT => Some(cur.saturating_sub(1)),
        vk::RIGHT => Some((cur + 1).min(n - 1)),
        vk::UP => Some(cur.saturating_sub(cols)),
        vk::DOWN => Some((cur + cols).min(n - 1)),
        vk::HOME => Some(0),
        vk::END => Some(n - 1),
        vk::RETURN => {
            if let Some(s) = sel {
                if cmd {
                    play_album(s, 0, false);
                } else {
                    open_album(s, Open::Click);
                }
            }
            None
        }
        _ => return false,
    };
    if let Some(t) = t {
        with(|s| s.sel = Some(t));
        ensure_cell_visible(t);
    }
    kick();
    true
}

/// The song context menu for what is under (x, y) (panel pixels).
fn context_menu(id: PanelId, x: i32, y: i32) {
    let a = with(|s| at(s, x, y)).unwrap_or(At::Empty);
    let r = match a {
        At::Page(Hit::Row(r, _)) => with(|s| {
            let sl = s.sleeves.iter_mut().find(|x| x.opening)?;
            if !sl.tracks.sel.get(r).copied().unwrap_or(false) {
                sl.tracks.click(r, false, false);
            }
            let first = sl.tracks.selected().first().copied().unwrap_or(0);
            Some((sl.tracks.selected_ids(), sl.album, first))
        })
        .flatten(),
        At::Page(_) | At::Disc | At::Panel => with(|s| s.sleeves.iter().find(|x| x.opening).map(|x| (x.tracks.selected_ids(), x.album, x.tracks.selected().first().copied().unwrap_or(0)))).flatten(),
        At::Cover(i, _) => with(|s| {
            s.sel = Some(i);
            Some((album_ids(s, i), i, 0))
        })
        .flatten(),
        At::Empty => None,
    };
    let Some((ids, album, from)) = r.filter(|v| !v.0.is_empty()) else { return };
    kick();
    let at = lime_ui::rect(id);
    crate::actions::song_menu_for(ids, at.left + x, at.top + y, Box::new(move || play_album(album, from, false)));
}

/// Mouse up / capture lost: end a track drag or resolve a click.
fn mouse_up(id: PanelId, x: i32, y: i32, released: bool) {
    let (dragging, pending, ids) = with(|s| {
        let d = std::mem::take(&mut s.drag);
        let mut ids = Vec::new();
        for sl in s.sleeves.iter_mut() {
            if sl.tracks.pressed.take().is_some() {
                sl.tracks.dirty = true;
            }
            if sl.opening {
                ids = sl.tracks.selected_ids();
            }
        }
        (d.dragging, d.pending, ids)
    })
    .unwrap_or((false, None, Vec::new()));
    if released {
        lime_ui::release_capture();
    }
    if dragging {
        lime_ui::set_cursor(lime_ui::Cursor::Default);
        let at = lime_ui::rect(id);
        let target = if released { ui::drag_over(at.left + x, at.top + y) } else { ui::Drop::None };
        ui::drag_end();
        if let ui::Drop::Playlist(pl) = target {
            crate::actions::add_to_playlist(pl, &ids);
        }
    } else if let Some(r) = pending {
        with(|s| {
            if let Some(sl) = s.sleeves.iter_mut().find(|x| x.opening) {
                sl.tracks.click_up(r);
            }
        });
    }
    kick();
}

fn bar_to(y: i32) {
    with(|s| {
        let Some((y0, top0)) = s.bar_drag else { return };
        let l = s.lay();
        let g = geo(s, l, Instant::now());
        let content = g.content_h(s.rows(&l));
        let vh = l.h as f32;
        let th = (vh * vh / content.max(1.0)).max(px(24.0) as f32).min(vh);
        let span = (vh - th).max(1.0);
        let max = (content - vh).max(0.0);
        let t = (top0 + (y - y0) as f32 / span * max).clamp(0.0, max);
        s.top = t;
        s.target = t;
        s.anchor = None;
    });
    kick();
}

pub struct GridPanel;

impl Panel for GridPanel {
    fn gpu(&self) -> bool {
        true
    }

    fn render(&mut self, r: &mut Render) {
        with(|s| frame(s, r));
    }

    fn paint(&mut self, c: &mut Canvas) {
        with(|s| paint_bar(s, c));
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match *e {
            Event::Size { w, h } => {
                with(|s| {
                    s.size = (w.max(1), h.max(1));
                    for sl in s.sleeves.iter_mut() {
                        sl.tracks.layout = None;
                    }
                });
                if w > 0 {
                    list_changed();
                }
                kick();
            }
            Event::Focus(on) => {
                with(|s| {
                    s.focused = on;
                    for sl in s.sleeves.iter_mut() {
                        sl.tracks.dirty = true;
                    }
                });
                kick();
            }
            Event::Timer(TIMER_TICK) => {
                // Playback moved on (another track, paused, stopped).
                let p = playing().map(|p| p.0 ^ ((p.1 as i64) << 62));
                if with(|s| std::mem::replace(&mut s.seen_playing, p) != p).unwrap_or(false) {
                    kick();
                }
            }
            Event::Wheel { delta, x, y, .. } => {
                let dy = match delta {
                    Wheel::Lines(_, l) => l * cell_h() as f32 / 2.0,
                    Wheel::Pixels(_, p) => p,
                };
                // Over a page that scrolls: scroll the tracklist.
                let page = with(|s| {
                    if let At::Page(_) = at(s, x, y) {
                        let sl = s.sleeves.iter_mut().find(|x| x.open())?;
                        Some(sl.tracks.scroll_by(-dy.round() as i32))
                    } else {
                        None
                    }
                })
                .flatten();
                if page != Some(true) {
                    with(|s| {
                        s.target -= dy;
                        s.anchor = None;
                    });
                }
                kick();
            }
            Event::MouseDown { button: Button::Left, x, y, clicks, mods } => {
                lime_ui::set_focus(id);
                // Scroll bar.
                let bar = with(|s| {
                    let l = s.lay();
                    match thumb(s) {
                        Some((ty, th)) if x >= l.w - px(12.0) => {
                            let fy = y as f32;
                            if fy < ty || fy >= ty + th {
                                // Jump so the thumb centres on the pointer.
                                let g = geo(s, l, Instant::now());
                                let max = (g.content_h(s.rows(&l)) - l.h as f32).max(0.0);
                                let t = ((fy - th / 2.0) / (l.h as f32 - th).max(1.0) * max).clamp(0.0, max);
                                s.top = t;
                                s.target = t;
                                s.anchor = None;
                            }
                            s.bar_drag = Some((y, s.top));
                            true
                        }
                        _ => false,
                    }
                })
                .unwrap_or(false);
                if bar {
                    lime_ui::set_capture(id);
                    kick();
                    return true;
                }
                mouse_down(x, y, clicks >= 2, mods);
            }
            Event::MouseDown { button: Button::Right, x, y, .. } => {
                lime_ui::set_focus(id);
                context_menu(id, x, y);
            }
            Event::MouseUp { button: Button::Left, x, y, .. } => {
                if with(|s| s.bar_drag.take().is_some()).unwrap_or(false) {
                    lime_ui::release_capture();
                    kick();
                    return true;
                }
                mouse_up(id, x, y, true);
            }
            Event::CaptureLost => {
                with(|s| s.bar_drag = None);
                mouse_up(id, 0, 0, false);
            }
            Event::MouseMove { x, y, .. } => {
                if with(|s| s.bar_drag.is_some()).unwrap_or(false) {
                    bar_to(y);
                    return true;
                }
                let drag = with(|s| match s.drag.down {
                    Some((dx, dy)) if s.drag.dragging || (x - dx).abs() > 5 || (y - dy).abs() > 5 => {
                        let any = s.sleeves.iter().any(|x| x.opening && x.tracks.nsel() > 0);
                        if any {
                            s.drag.dragging = true;
                            s.drag.pending = None;
                        }
                        any
                    }
                    _ => false,
                })
                .unwrap_or(false);
                if drag {
                    let at = lime_ui::rect(id);
                    let target = ui::drag_over(at.left + x, at.top + y);
                    lime_ui::set_cursor(if matches!(target, ui::Drop::Playlist(_)) { lime_ui::Cursor::Copy } else { lime_ui::Cursor::NotAllowed });
                    return true;
                }
                hover(x, y);
            }
            Event::MouseLeave => {
                let changed = with(|s| {
                    let c = s.hover.take().is_some() || std::mem::replace(&mut s.hover_play, false);
                    let mut p = false;
                    for sl in s.sleeves.iter_mut() {
                        if sl.tracks.hover.take().is_some() {
                            sl.tracks.dirty = true;
                            p = true;
                        }
                    }
                    c || p
                })
                .unwrap_or(false);
                if changed {
                    kick();
                }
            }
            Event::KeyDown { vk: k, mods, .. } => return key(k, mods),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn lay() -> Lay {
        Lay { w: 1000, h: 700, cols: 5, cw: 184, ch: 218, pad: 12, x0: 40, thumb: 160, s: 300, panel: 352, inset: 28 }
    }

    #[test]
    fn rows_below_a_panel_move_down_by_its_height() {
        let g = Geo { gaps: vec![(2, 352.0)], l: lay(), top: 0.0 };
        assert_eq!(g.row_y(0), 12.0);
        assert_eq!(g.row_y(2), 12.0 + 2.0 * 218.0);
        assert_eq!(g.row_y(3), 12.0 + 3.0 * 218.0 + 352.0);
        assert_eq!(g.panel_top(2), 12.0 + 3.0 * 218.0);
        assert_eq!(g.content_h(10), 12.0 + 10.0 * 218.0 + 352.0 + 12.0);
    }

    #[test]
    fn first_visible_row_accounts_for_panels() {
        let g = Geo { gaps: vec![(1, 352.0)], l: lay(), top: 12.0 + 2.0 * 218.0 + 352.0 + 5.0 };
        assert_eq!(g.first_row(), 2);
        let g = Geo { gaps: vec![], l: lay(), top: 0.0 };
        assert_eq!(g.first_row(), 0);
        let g = Geo { gaps: vec![], l: lay(), top: 12.0 + 40.0 * 218.0 + 1.0 };
        assert_eq!(g.first_row(), 40);
    }

    #[test]
    fn gatefold_chain_opens_flat_to_the_left() {
        let sg = SGeo { hx: 600.0, y0: 0.0, s: 300.0, wl: 820.0, lens: vec![300.0, 260.0, 260.0], cam: Cam { cx: 500.0, cy: 150.0, f: 990.0 } };
        let closed = chain(&sg, 0.0);
        // Closed: the front lies over the tray, the rest folded under it.
        assert!((closed.pts[1].0 - 900.0).abs() < 1e-3);
        let open = chain(&sg, 10.0);
        let xs: Vec<f32> = open.pts.iter().map(|p| p.0).collect();
        assert!((xs[1] - 300.0).abs() < 0.01 && (xs[2] - 40.0).abs() < 0.01 && (xs[3] + 220.0).abs() < 0.01, "{xs:?}");
        assert!(open.pts.iter().all(|p| p.1.abs() < 0.01));
    }

    #[test]
    fn tweens_ease_and_end() {
        let t = Tw { a: 0.0, b: 10.0, t0: Instant::now() - Duration::from_secs(5), d: 0.3 };
        assert!(t.done(Instant::now(), 1.0));
        assert_eq!(t.at(Instant::now(), 1.0), 10.0);
        assert!(in_out(0.5) > 0.49 && in_out(0.5) < 0.51);
    }
}
