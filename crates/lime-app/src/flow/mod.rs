//! Album Flow: a strip above the song list showing the view's albums as a
//! 3-D flow. The centre cover faces front, side covers are turned ~66° in
//! perspective and overlap, every cover stands on a glossy black floor with
//! a fading reflection, and the album / artist caption sits under the
//! centre cover with a scrollbar-style slider below.
//!
//! Ported from the Win32 build's albumflow.rs (same geometry, animation,
//! art pipeline and list sync). Rendering is a GPU panel ([`gpu`], wgpu);
//! the caption and slider are the panel's 2D layer on top, repainted only
//! where they change. While it moves the panel animates (a frame per
//! display refresh); idle, nothing is drawn.
//!
//! Art: 320 px thumbnails from a lime-art loader, decoded on its workers;
//! each cover becomes a GPU texture once, mip chain and all, on texture
//! workers, kept in an LRU around the visible window. Requests go out
//! centre first plus a few covers ahead in the scroll direction; on a long
//! fling the covers flown past are skipped.
//!
//! Album order follows the song list (first appearance of each album in the
//! current view). Selecting a song moves the flow to its album; moving the
//! flow selects that album's first track once it settles.
//!
//! Now Playing ([`np`]): the playing album takes the stage with a spinning
//! disc and a visualizer; theatre mode grows the strip over the song list.

pub mod gpu;
pub(crate) mod np;

use crate::app;
use crate::skin::{self, Font, COLORREF, RECT};
use crate::ui;
use gpu::{Cmd, Consts, Pass, Renderer, Tex, Vtx};
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, Thumb, ThumbSize};
use lime_db::{AlbumEntry, AlbumSort, BrowseFilter};
use lime_ui::{argb, ca, dt, ka, px, rgb, vk, wa, wgpu, Button, Canvas, Event, Fill, Panel, PanelId, Render, Wheel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Turn of the side covers.
const THETA: f32 = 66.0 * std::f32::consts::PI / 180.0;
/// Centre offset of the first side cover / spacing of the rest (× size).
const SIDE0: f32 = 0.84;
const STEP: f32 = 0.27;
/// How far side covers sit behind the centre cover (× size).
const ZBACK: f32 = 0.36;
/// Camera distance (× size).
const CAMERA: f32 = 2.6;
/// Reflection: start opacity and length (× cover height).
const REFL_A: f32 = 0.36;
const REFL_LEN: f32 = 0.34;
/// Ease-out time constant of the scroll animation (s).
const TAU: f32 = 0.085;
/// Nominal frame time: the first frame after input is already this far along.
const FRAME: Duration = Duration::from_micros(16_667);
/// GPU cover textures kept.
const MAX_TEX: usize = 128;
/// Covers requested beyond the visible ones in the scroll direction.
const PREFETCH: i32 = 12;
/// Album → file path lookups (database) per frame at most.
const LOOKUPS: usize = 32;
/// Flow → list selection: delay after the flow settles.
const SELECT_MS: u64 = 150;
/// Strip height (96-dpi units).
pub const STRIP_H: f32 = 300.0;
/// Panel timer: a single click on the Now Playing background (cycles the
/// visualizer unless a double-click follows).
const TIMER_CLICK: u32 = 1;
/// Now Playing housekeeping (album changes, idle entry) every this often.
const NP_TICK: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------- state ---

struct FlowAlbum {
    /// Index into the catalogue.
    g: u32,
    album: String,
    artist: String,
    first_track: i64,
    /// First row of the album in the song list.
    first_row: usize,
}

/// Every album of the library and the track → album map.
struct Catalog {
    albums: Vec<AlbumEntry>,
    of_track: HashMap<i64, u32>,
}

#[derive(Clone, Copy)]
struct Hit {
    idx: usize,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

/// Worker → UI: art results.
enum Got {
    /// The texture and the cover's vivid colour (Now Playing tint).
    Tex(Arc<Tex>, [f32; 3]),
    NoArt,
}

static INBOX: Mutex<Vec<(i64, Got)>> = Mutex::new(Vec::new());
static POSTED: AtomicBool = AtomicBool::new(false);
/// GPU device for the texture workers (set on the first render).
type Handles = (wgpu::Device, wgpu::Queue);
static DEVICE: Mutex<Option<Handles>> = Mutex::new(None);
/// Queue of the texture-making workers.
type UploadQueue = mpsc::Sender<(i64, Arc<Thumb>)>;
static UPQ: Mutex<Option<UploadQueue>> = Mutex::new(None);
/// The proxy to wake the UI thread with art.
static PROXY: Mutex<Option<lime_ui::Proxy>> = Mutex::new(None);

fn deliver(k: i64, got: Got) {
    INBOX.lock().unwrap_or_else(|e| e.into_inner()).push((k, got));
    if !POSTED.swap(true, Ordering::AcqRel) {
        if let Some(p) = PROXY.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            p.post(Box::new(ui::Msg::Flow));
        }
    }
}

fn upload_workers() {
    let (tx, rx) = mpsc::channel::<(i64, Arc<Thumb>)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let rx = rx.clone();
        let _ = std::thread::Builder::new().name(format!("lime-flow-upload-{i}")).spawn(move || loop {
            let Ok((k, t)) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
            let dev = DEVICE.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match dev {
                Some((d, q)) => {
                    let tex = gpu::cover(&d, &q, t.width, t.height, &t.bgra, true);
                    deliver(k, Got::Tex(Arc::new(tex), np::vivid(t.width, t.height, &t.bgra)));
                }
                None => deliver(k, Got::NoArt),
            }
        });
    }
    *UPQ.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

struct St {
    id: Option<PanelId>,
    cat: Option<Catalog>,
    flow: Vec<FlowAlbum>,
    /// flow index of each catalogue album (u32::MAX = not in view).
    flow_of: Vec<u32>,
    fp: u64,
    pos: f32,
    target: f32,
    last_tick: Instant,
    animating: bool,
    /// Last scroll direction (prefetch side).
    dir: f32,
    /// Slider drag: grab offset (px) inside the thumb.
    drag: Option<f32>,
    /// Smooth scrolling (trackpads): pixels not yet turned into steps.
    wheel_rest: f32,
    renderer: Option<Renderer>,
    /// GPU cover textures by album key (first track id), with LRU stamp
    /// and the cover's vivid colour.
    tex: HashMap<i64, (Arc<Tex>, u64, [f32; 3])>,
    placeholder: Option<(Arc<Tex>, u32)>,
    stamp: u64,
    noart: HashSet<i64>,
    requested: HashSet<i64>,
    loader: Option<ArtLoader<i64>>,
    paths: HashMap<i64, Option<String>>,
    gen: u64,
    req_key: (bool, i32),
    /// Requests were cut short by the per-frame limit: draw again.
    more: bool,
    hits: Vec<Hit>,
    list_row: Option<usize>,
    /// The flow moved: select its album in the list once it settles.
    select_pending: bool,
    select_at: Option<Instant>,
    focused: bool,
    size: (i32, i32),
    /// What the 2D layer last showed: (caption album index, thumb x).
    shown: (usize, i32),
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
    np: np::Np,
    np_tick: Option<Instant>,
}

impl Default for St {
    fn default() -> Self {
        St {
            id: None,
            cat: None,
            flow: Vec::new(),
            flow_of: Vec::new(),
            fp: 0,
            pos: 0.0,
            target: 0.0,
            last_tick: Instant::now(),
            animating: false,
            dir: 1.0,
            drag: None,
            wheel_rest: 0.0,
            renderer: None,
            tex: HashMap::new(),
            placeholder: None,
            stamp: 0,
            noart: HashSet::new(),
            requested: HashSet::new(),
            loader: None,
            paths: HashMap::new(),
            gen: 1,
            req_key: (false, i32::MIN),
            more: false,
            hits: Vec::new(),
            list_row: None,
            select_pending: false,
            select_at: None,
            focused: false,
            size: (0, 0),
            shown: (usize::MAX, i32::MIN),
            verts: Vec::new(),
            cmds: Vec::new(),
            np: np::Np::default(),
            np_tick: None,
        }
    }
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    /// Theatre amount (0 = normal strip .. 1 = the whole right column),
    /// read by the window layout.
    static THEATRE: Cell<f32> = const { Cell::new(0.0) };
}

/// A layout pass is on its way (theatre size changed).
static LAYOUT_POSTED: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

// ------------------------------------------------------------ public API ---

/// Start the art loader and texture workers (inside `lime_ui::run`).
pub fn init(id: PanelId) {
    *PROXY.lock().unwrap_or_else(|e| e.into_inner()) = lime_ui::proxy();
    upload_workers();
    let loader = ArtCache::default_dir().and_then(|d| ArtCache::new(d).ok()).map(|cache| {
        let cfg = LoaderConfig { memory_budget: 32 << 20, ..LoaderConfig::default() };
        ArtLoader::new(Arc::new(cache), cfg, move |k: i64, res| match res {
            Ok(t) => {
                let q = UPQ.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tx) = q.as_ref() {
                    let _ = tx.send((k, t));
                }
            }
            Err(_) => deliver(k, Got::NoArt),
        })
    });
    with(|s| {
        s.id = Some(id);
        s.loader = loader;
    });
}

/// Stop the workers and drop the GPU objects (before quitting).
pub fn shutdown() {
    let l = with(|s| {
        s.tex.clear();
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

/// Is the strip on screen?
pub fn shown() -> bool {
    id().is_some_and(lime_ui::is_visible)
}

/// Something changed: draw a frame.
fn kick() {
    if let Some(id) = id() {
        lime_ui::invalidate(id);
    }
}

/// Art arrived (`Msg::Flow`).
pub fn on_mail() {
    POSTED.store(false, Ordering::Release);
    kick();
}

/// The song list changed (view, order or selection): follow it.
pub fn list_changed() {
    if shown() {
        sync_now();
    }
}

/// On the UI poll: select the album the flow settled on; Now Playing
/// housekeeping.
pub fn tick() {
    let due = with(|s| s.select_at.is_some_and(|t| Instant::now() >= t)).unwrap_or(false);
    if due {
        with(|s| s.select_at = None);
        push_select();
    }
    if !shown() {
        return;
    }
    let run = with(|s| {
        let now = Instant::now();
        let due = s.np_tick.is_none_or(|t| now >= t);
        if due {
            s.np_tick = Some(now + NP_TICK);
        }
        due
    })
    .unwrap_or(false);
    if !run {
        return;
    }
    let (redraw, centre) = with(np::tick).unwrap_or((false, None));
    if let Some(c) = centre {
        with(|s| {
            s.pos = c as f32;
            s.target = c as f32;
            s.animating = false;
        });
    }
    if redraw {
        kick_live();
    }
}

/// The strip was hidden: give the cover textures back, leave the stage.
pub fn hidden() {
    with(|s| {
        s.tex.clear();
        s.requested.clear();
        s.req_key = (false, i32::MIN);
        np::leave(s, false);
        s.np.t = 0.0;
        s.np.theatre = false;
    });
    THEATRE.with(|t| t.set(0.0));
}

/// Theatre amount for the layout (0 = normal strip .. 1 = the whole right
/// column).
pub fn theatre() -> f32 {
    THEATRE.with(|t| t.get())
}

/// The layout pass asked for by a theatre change ran (`Msg::FlowLayout`).
pub fn layout_done() {
    LAYOUT_POSTED.store(false, Ordering::Release);
}

/// Draw and keep drawing while Now Playing shows.
fn kick_live() {
    if let Some(id) = id() {
        lime_ui::invalidate(id);
        let live = with(|s| s.np.visible()).unwrap_or(false);
        if live {
            lime_ui::animate(id, true);
        }
    }
}

/// Put the theatre size into effect (a layout pass, after this frame).
fn set_theatre(t: f32) {
    THEATRE.with(|c| c.set(t));
    if !LAYOUT_POSTED.swap(true, Ordering::AcqRel) {
        if let Some(p) = PROXY.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            p.post(Box::new(ui::Msg::FlowLayout));
        }
    }
}

// --------------------------------------------------------------- layout ---

struct View {
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    s: f32,
    f: f32,
    dcam: f32,
    /// Reflections stop here (caption / slider zone below).
    floor_y: f32,
    slider: RECT,
    caption_y: i32,
}

fn view(w: i32, h: i32) -> View {
    let k = px(1.0) as f32;
    let slider_h = 12.0 * k;
    let slider_y = h as f32 - slider_h - 7.0 * k;
    let caption_y = slider_y - 35.0 * k;
    let top = 10.0 * k;
    let s = ((caption_y - top) / 1.17).min(w as f32 * 0.3).max(16.0);
    // A tall strip: the covers and their floor centred in it.
    let top = top + ((caption_y - top) - s * 1.17).max(0.0) * 0.42;
    let cy = top + s / 2.0;
    let sw = (w as f32 * 0.56).max(120.0 * k);
    let sx = (w as f32 - sw) / 2.0;
    View {
        w,
        h,
        cx: w as f32 / 2.0,
        cy,
        s,
        f: s * CAMERA,
        dcam: s * CAMERA,
        floor_y: slider_y - 2.0 * k,
        slider: RECT::new(sx as i32, slider_y as i32, (sx + sw) as i32, (slider_y + slider_h) as i32),
        caption_y: caption_y as i32,
    }
}

/// Covers drawn on each side of the centre.
fn side_count(v: &View) -> i32 {
    let side_step = STEP * v.s * v.f / (v.dcam + ZBACK * v.s);
    (((v.w as f32 / 2.0) / side_step.max(1.0)).ceil() as i32 + 3).min(48)
}

/// (x, z, yaw) of a cover `d` places from the centre.
fn pose(d: f32, s: f32) -> (f32, f32, f32) {
    let a = d.abs();
    let sign = d.signum();
    let e = a.min(1.0);
    let e = 1.0 - (1.0 - e) * (1.0 - e);
    let x = if a < 1.0 { d * s * SIDE0 } else { sign * s * (SIDE0 + (a - 1.0) * STEP) };
    let z = -e * s * ZBACK;
    // Turn relative to the line of sight, so every side cover shows the
    // same slice whatever its distance from the centre.
    let view = (x / (CAMERA * s - z)).atan();
    (x, z, view - sign * e * THETA)
}

/// Screen x extent of a cover.
fn span(v: &View, xc: f32, zc: f32, phi: f32) -> Option<(f32, f32)> {
    let (sn, cs) = phi.sin_cos();
    let half = v.s / 2.0;
    let proj = |xl: f32| v.cx + (xc + xl * cs) * v.f / (v.dcam - zc - xl * sn);
    let (xa, xb) = (proj(-half), proj(half));
    let (x0, x1) = (xa.min(xb), xa.max(xb));
    if x1 < 0.0 || x0 > v.w as f32 || x1 - x0 < 0.25 {
        return None;
    }
    Some((x0, x1))
}

/// Slider thumb (x, width) inside the track.
fn thumb_geom(v: &View, n: usize, pos: f32) -> (f32, f32) {
    let tw = v.slider.width() as f32;
    let vis = (v.w as f32 / (STEP * v.s)).max(1.0);
    let k = px(1.0) as f32;
    let w = (tw * (vis / n.max(1) as f32)).clamp(34.0 * k, tw * 0.5);
    let f = if n > 1 { pos / (n - 1) as f32 } else { 0.0 };
    (v.slider.left as f32 + (tw - w) * f.clamp(0.0, 1.0), w)
}

// ------------------------------------------------------------- geometry ---

/// Clip-space vertex for strip pixel (x, y) at perspective depth `d`.
fn vtx(v: &View, x: f32, y: f32, d: f32, uv: [f32; 2], aux: [f32; 2]) -> Vtx {
    Vtx { p: [(2.0 * x / v.w as f32 - 1.0) * d, (1.0 - 2.0 * y / v.h as f32) * d, 0.0, d], uv, aux, c: [1.0; 4], e: [0.0; 4] }
}

/// Two triangles from corners top-left, top-right, bottom-right, bottom-left.
fn quad(out: &mut Vec<Vtx>, c: [Vtx; 4]) {
    out.extend_from_slice(&[c[0], c[1], c[2], c[0], c[2], c[3]]);
}

fn push(s: &mut St, pass: Pass, tex: Option<&Arc<Tex>>, first: usize) {
    let count = (s.verts.len() - first) as u32;
    if count > 0 {
        s.cmds.push(Cmd { pass, tex: tex.cloned(), first: first as u32, count });
    }
}

/// One cover and its floor reflection; `a` / `ra` fade the cover / the
/// reflection.
#[allow(clippy::too_many_arguments)]
fn cover_quads(s: &mut St, v: &View, tex: &Arc<Tex>, xc: f32, yc: f32, zc: f32, phi: f32, bright: f32, a: f32, ra: f32) {
    let (sn, cs) = phi.sin_cos();
    let half = v.s / 2.0;
    let at = |xl: f32, yl: f32, uv: [f32; 2], t: f32, alpha: f32| {
        let d = v.dcam - zc - xl * sn;
        let x = v.cx + (xc + xl * cs) * v.f / d;
        let y = v.cy + (yc + yl) * v.f / d;
        let mut p = vtx(v, x, y, d, uv, [bright, t]);
        p.c[3] = alpha;
        p
    };
    let first = s.verts.len();
    quad(&mut s.verts, [at(-half, -half, [0.0, 0.0], 0.0, a), at(half, -half, [1.0, 0.0], 0.0, a), at(half, half, [1.0, 1.0], 0.0, a), at(-half, half, [0.0, 1.0], 0.0, a)]);
    push(s, Pass::Cover, Some(tex), first);
    let alpha = a * ra;
    // Flat skins: no floor reflections.
    if alpha <= 0.002 || skin::is_flat() {
        return;
    }
    // Mirror image below the floor line, faded out after REFL_LEN.
    let first = s.verts.len();
    let yl = half + v.s * REFL_LEN;
    quad(
        &mut s.verts,
        [
            at(-half, half, [0.0, 1.0], 0.0, alpha),
            at(half, half, [1.0, 1.0], 0.0, alpha),
            at(half, yl, [1.0, 1.0 - REFL_LEN], REFL_LEN, alpha),
            at(-half, yl, [0.0, 1.0 - REFL_LEN], REFL_LEN, alpha),
        ],
    );
    push(s, Pass::Refl, Some(tex), first);
}

// ------------------------------------------------------------- textures ---

/// Flow indices whose art is wanted, most urgent first, and the request
/// key. On a long fling only the landing spot is wanted.
fn wanted(s: &St, k: i32) -> (Vec<usize>, (bool, i32)) {
    let n = s.flow.len() as i32;
    if n == 0 {
        return (Vec::new(), (false, 0));
    }
    let far = (s.target - s.pos).abs() > k as f32 + 0.5;
    let c = if far { s.target.round() } else { s.pos.round() } as i32;
    let c = c.clamp(0, n - 1);
    let (lo_x, hi_x) = if far {
        (PREFETCH / 2, PREFETCH / 2)
    } else if s.dir > 0.0 {
        (0, PREFETCH)
    } else {
        (PREFETCH, 0)
    };
    let (lo, hi) = ((c - k - lo_x).max(0), (c + k + hi_x).min(n - 1));
    let mut out = Vec::with_capacity((hi - lo + 1) as usize);
    out.push(c as usize);
    for d in 1..=n {
        let (a, b) = (c + d, c - d);
        if a > hi && b < lo {
            break;
        }
        if a <= hi {
            out.push(a as usize);
        }
        if b >= lo {
            out.push(b as usize);
        }
    }
    (out, (far, c))
}

/// The placeholder cover (a note on dark glass), drawn with the skin.
pub(crate) fn make_placeholder(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Arc<Tex>> {
    let n = 256u32;
    let mut pm = lime_ui::tiny_skia::Pixmap::new(n, n)?;
    {
        let mut g = Canvas::new(pm.as_mut(), (0, 0), (n as i32, n as i32), false);
        let sk = skin::cur();
        let t = |c: COLORREF| skin::mix(c, sk.tint_deep, 0.18);
        let f = n as f32;
        g.rect(0.0, 0.0, f, f, Fill::Stops([(0.0, argb(t(rgb(0x40, 0x42, 0x44)))), (0.55, argb(t(rgb(0x26, 0x28, 0x29)))), (0.56, argb(t(rgb(0x1F, 0x21, 0x22)))), (1.0, argb(t(rgb(0x15, 0x16, 0x17))))]));
        g.ellipse_a(f * 0.1, f * 0.05, f * 0.8, f * 0.7, Fill::Radial(ca(sk.tint, 48), ca(sk.tint, 0)), None);
        let ink = ca(skin::mix(rgb(0xA4, 0xAA, 0xAE), sk.tint, 0.12), 150);
        let (cx, cy) = (f * 0.5, f * 0.5);
        g.ellipse_a(cx - f * 0.17, cy + f * 0.06, f * 0.17, f * 0.13, Fill::A(ink), None);
        g.ellipse_a(cx + f * 0.06, cy + f * 0.01, f * 0.17, f * 0.13, Fill::A(ink), None);
        g.rect(cx - f * 0.016, cy - f * 0.24, f * 0.028, f * 0.37, Fill::A(ink));
        g.rect(cx + f * 0.204, cy - f * 0.29, f * 0.028, f * 0.37, Fill::A(ink));
        g.poly_a(&[(cx - f * 0.016, cy - f * 0.24), (cx + f * 0.232, cy - f * 0.29), (cx + f * 0.232, cy - f * 0.22), (cx - f * 0.016, cy - f * 0.17)], ink);
    }
    Some(Arc::new(gpu::cover(device, queue, n, n, pm.data(), false)))
}

/// Take finished art, request what the view needs, evict old textures.
fn update_art(s: &mut St, k: i32) {
    let got = std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()));
    for (key, got) in got {
        s.requested.remove(&key);
        match got {
            Got::Tex(t, col) => {
                s.tex.entry(key).or_insert((t, s.stamp, col));
            }
            Got::NoArt => {
                s.noart.insert(key);
            }
        }
    }
    let (want, key) = wanted(s, k);
    // New request generation when the spot changes: the loader drops what
    // is still queued for the old one (flown past).
    if key != s.req_key {
        s.req_key = key;
        s.gen += 1;
        if let Some(l) = &s.loader {
            l.set_generation(s.gen);
        }
        s.requested.clear();
    }
    s.stamp += 1;
    let stamp = s.stamp;
    let mut lookups = 0;
    s.more = false;
    let mut keys: Vec<i64> = want.iter().map(|&i| s.flow[i].first_track).collect();
    // The album on stage, also when it is not in the current view.
    if let Some(k) = s.np.album.as_ref().filter(|_| s.np.visible()).map(|a| a.key) {
        if !keys.contains(&k) {
            keys.insert(0, k);
        }
    }
    let mut rank: HashSet<i64> = HashSet::with_capacity(keys.len());
    for key in keys {
        rank.insert(key);
        if let Some(e) = s.tex.get_mut(&key) {
            e.1 = stamp;
            continue;
        }
        if s.noart.contains(&key) || s.requested.contains(&key) {
            continue;
        }
        let path = match s.paths.get(&key) {
            Some(p) => p.clone(),
            None => {
                if lookups >= LOOKUPS {
                    s.more = true;
                    continue;
                }
                lookups += 1;
                let p = app::with(|a| a.db.path_of(key).ok().flatten()).flatten();
                s.paths.insert(key, p.clone());
                p
            }
        };
        match (path, &s.loader) {
            (Some(p), Some(l)) => match l.request(key, p, ThumbSize::S320, s.gen) {
                RequestStatus::Ready(t) => {
                    let q = UPQ.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tx) = q.as_ref() {
                        let _ = tx.send((key, t));
                    }
                    s.requested.insert(key);
                }
                RequestStatus::NoArt => {
                    s.noart.insert(key);
                }
                RequestStatus::Queued => {
                    s.requested.insert(key);
                }
                RequestStatus::Stale => {}
            },
            _ => {
                s.noart.insert(key);
            }
        }
    }
    let cap = MAX_TEX.max(rank.len() + 16);
    if s.tex.len() > cap {
        let mut old: Vec<(u64, i64)> = s.tex.iter().filter(|(k, _)| !rank.contains(k)).map(|(k, e)| (e.1, *k)).collect();
        old.sort_unstable();
        let extra = s.tex.len() - cap;
        for (_, k) in old.into_iter().take(extra) {
            s.tex.remove(&k);
        }
    }
}

// ---------------------------------------------------------------- frame ---

/// Advance the scroll animation to `now`; true when it just settled.
fn step(s: &mut St, now: Instant) -> bool {
    if !s.animating {
        return false;
    }
    let dt = (now - s.last_tick).as_secs_f32().min(0.1);
    s.last_tick = now;
    let tau = if s.drag.is_some() { TAU * 0.6 } else { TAU };
    let k = 1.0 - (-dt / tau).exp();
    let diff = s.target - s.pos;
    // Ease out, but never crawl: at least ~4 covers/s near the end.
    let mut stepv = diff * k;
    let min = 4.0 * dt;
    if stepv.abs() < min {
        stepv = diff.signum() * min.min(diff.abs());
    }
    s.pos += stepv;
    if (s.target - s.pos).abs() < 1e-3 {
        s.pos = s.target;
        s.animating = false;
        if s.select_pending && s.drag.is_none() {
            s.select_at = Some(now + Duration::from_millis(SELECT_MS));
        }
        return true;
    }
    false
}

/// The skin's backdrop colour multipliers; `w` = flat.
fn flow_bg() -> [f32; 4] {
    let sk = skin::cur();
    let b = sk.flow_bg;
    [b[0], b[1], b[2], if sk.flat { 1.0 } else { 0.0 }]
}

/// Build and draw one frame (the GPU panel's render).
fn frame(s: &mut St, r: &mut Render) -> Option<f32> {
    let (w, ht) = (r.width as i32, r.height as i32);
    let now = Instant::now();
    let settled = step(s, now);
    let theatre = np::step(s, now);
    *DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((r.device.clone(), r.queue.clone()));
    if s.renderer.is_none() {
        s.renderer = Some(Renderer::new(r.device, r.queue));
    }
    let rev = skin::rev();
    if s.placeholder.as_ref().is_none_or(|p| p.1 != rev) {
        s.placeholder = make_placeholder(r.device, r.queue).map(|t| (t, rev));
    }
    let v = view(w.max(1), ht.max(1));
    let k_side = side_count(&v);
    update_art(s, k_side);
    s.verts.clear();
    s.cmds.clear();
    s.hits.clear();
    let nf = np::params(s);
    let stage = nf.vis.then(|| np::stage_pose(s, &v, &nf));
    // Backdrop.
    quad(
        &mut s.verts,
        [vtx(&v, 0.0, 0.0, 1.0, [0.0; 2], [0.0; 2]), vtx(&v, w as f32, 0.0, 1.0, [0.0; 2], [0.0; 2]), vtx(&v, w as f32, ht as f32, 1.0, [0.0; 2], [0.0; 2]), vtx(&v, 0.0, ht as f32, 1.0, [0.0; 2], [0.0; 2])],
    );
    push(s, Pass::Bg, None, 0);
    // Now Playing: visualizer behind everything.
    if let Some(st) = &stage {
        let (vc, vd) = np::viz_data(s, &v, &nf, st, px(6.0) as f32);
        if let Some(rd) = s.renderer.as_mut() {
            rd.set_viz(r.queue, &vc, &vd);
        }
        if nf.viz > 0.0 {
            np::viz_quad(s, &v);
        }
    }
    // Covers, far first, the centre last.
    let n = s.flow.len();
    if let (true, Some((ph, _))) = (n > 0, s.placeholder.clone()) {
        let c = s.pos.round() as i32;
        let lo = (c - k_side).max(0);
        let hi = (c + k_side).min(n as i32 - 1);
        let mut order: Vec<i32> = (lo..=hi).collect();
        let pos = s.pos;
        order.sort_by(|a, b| (*b as f32 - pos).abs().total_cmp(&(*a as f32 - pos).abs()));
        for i in order {
            if nf.vis && nf.focus == Some(i as usize) {
                continue;
            }
            let d = i as f32 - s.pos;
            let base = pose(d, v.s);
            let (xc, yc, zc, phi, a, ra) = if nf.vis { np::swept(&v, base, d, np::sweep(nf.t, d)) } else { (base.0, 0.0, base.1, base.2, 1.0, 1.0) };
            if a <= 0.002 {
                continue;
            }
            let Some((x0, x1)) = span(&v, xc, zc, phi) else { continue };
            let key = s.flow[i as usize].first_track;
            let tex = s.tex.get(&key).map(|e| e.0.clone()).unwrap_or_else(|| ph.clone());
            let bright = 1.0 - 0.12 * d.abs().min(1.0);
            cover_quads(s, &v, &tex, xc, yc, zc, phi, bright, a, ra);
            if s.np.on {
                continue;
            }
            // Hit box: the cover's screen bounds.
            let (sn, _) = phi.sin_cos();
            let near = (v.dcam - zc - v.s / 2.0 * sn.abs()).max(1.0);
            let hmax = v.s / 2.0 * v.f / near;
            s.hits.push(Hit { idx: i as usize, x0, x1, y0: v.cy - hmax, y1: v.cy + hmax });
        }
    }
    if let (Some(st), Some((ph, _))) = (&stage, s.placeholder.clone()) {
        np::draw_stage(s, &v, &nf, st, &ph);
    }
    let np_key = np::overlays(s, &v, &nf);
    let horizon = (v.cy + v.s / 2.0).max(1.0);
    let horizon = match &stage {
        Some(st) => horizon + (st.scy + st.ss / 2.0 - horizon) * nf.c,
        None => horizon,
    };
    let np_amount = if nf.vis { (nf.t / np::T_IN).min(1.0) } else { 0.0 };
    let consts = Consts { g0: [w as f32, ht as f32, v.floor_y, horizon], g1: [v.cx, w as f32 * 0.5, w as f32 * 0.09, REFL_LEN], g2: [REFL_A, np_amount, 0.0, 0.0], g3: flow_bg() };
    let (verts, cmds) = (std::mem::take(&mut s.verts), std::mem::take(&mut s.cmds));
    if let Some(rd) = s.renderer.as_mut() {
        rd.render(r.device, r.queue, r.encoder, r.target, r.width, r.height, &verts, &cmds, &consts);
    }
    s.verts = verts;
    s.cmds = cmds;
    s.cmds.clear();
    // The 2D layer: repaint the caption / slider where they changed.
    if let Some(id) = s.id {
        let idx = if n > 0 { (s.pos.round() as usize).min(n - 1) } else { usize::MAX };
        let tx = if n > 1 { thumb_geom(&v, n, s.pos).0.round() as i32 } else { i32::MIN };
        if s.shown.0 != idx {
            lime_ui::invalidate_rect(id, RECT::new(0, v.caption_y - px(2.0), w, v.caption_y + px(38.0)));
        }
        if s.shown.1 != tx {
            lime_ui::invalidate_rect(id, RECT::new(v.slider.left - px(6.0), v.slider.top - px(6.0), v.slider.right + px(6.0), v.slider.bottom + px(6.0)));
        }
        if s.np.shown2d != np_key {
            s.np.shown2d = np_key;
            for r in np::regions(&v) {
                lime_ui::invalidate_rect(id, r);
            }
        }
        let live = s.np.visible();
        lime_ui::animate(id, s.animating || s.more || !s.requested.is_empty() || live);
        if settled {
            lime_ui::animate(id, s.more || !s.requested.is_empty() || live);
        }
    }
    theatre
}

/// Caption and slider (the panel's 2D layer over the GPU picture).
fn overlays(s: &mut St, c: &mut Canvas) {
    let (w, h) = (c.width(), c.height());
    let v = view(w.max(1), h.max(1));
    // Flow caption out first, then the now-playing one in (no overlap).
    let nf = np::params(s);
    let a = 1.0 - (nf.cap * 2.0).min(1.0);
    c.faded(a, |c| flow_overlays(s, &v, c));
    np::paint(s, &v, c);
}

/// The flow's caption and slider.
fn flow_overlays(s: &mut St, v: &View, c: &mut Canvas) {
    let w = c.width();
    let sk = skin::cur();
    let n = s.flow.len();
    let idx = if n > 0 { (s.pos.round() as usize).min(n - 1) } else { usize::MAX };
    let font_b = skin::font(Font::LcdTitle);
    let font_n = skin::font(Font::Normal);
    let flags = dt::CENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX;
    if n > 0 {
        let a = &s.flow[idx];
        let album = if a.album.is_empty() { "Unknown Album" } else { a.album.as_str() };
        let artist = if a.artist.is_empty() { "Unknown Artist" } else { a.artist.as_str() };
        let mut r1 = RECT::new(px(12.0), v.caption_y + px(2.0), w - px(12.0), v.caption_y + px(19.0));
        c.text(album, &mut r1, sk.caption_text, font_b, flags);
        let mut r2 = RECT::new(px(12.0), v.caption_y + px(19.0), w - px(12.0), v.caption_y + px(35.0));
        c.text(artist, &mut r2, sk.dim, font_n, flags);
    } else {
        let mut r = RECT::new(0, 0, w, v.caption_y.max(1));
        c.text("No albums", &mut r, skin::mix(sk.dim, rgb(0, 0, 0), 0.15), font_b, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
    }
    // Slider track.
    let sr = v.slider;
    let (sx, sy, sw, sh) = (sr.left as f32, sr.top as f32, sr.width() as f32, sr.height() as f32);
    let rad = sh / 2.0;
    if !sk.flat {
        c.rrect_a(sx, sy + 1.0, sw, sh, rad, Fill::A(wa(16)), None);
    }
    c.rrect_a(sx, sy, sw, sh, rad, Fill::VA(argb(rgb(0x04, 0x05, 0x05)), argb(skin::mix(rgb(0x17, 0x18, 0x19), sk.tint_deep, 0.35))), Some(argb(skin::mix(rgb(0x32, 0x34, 0x35), sk.tint_deep, 0.2))));
    // Thumb.
    let mut tx_shown = i32::MIN;
    if n > 1 {
        let (tx, tw) = thumb_geom(v, n, s.pos);
        let tx = tx.round();
        tx_shown = tx as i32;
        let active = s.focused || s.drag.is_some();
        let tm = |col: COLORREF| argb(skin::mix(col, sk.tint_deep, 0.16));
        let edge = if active { ca(sk.accent, 255) } else { tm(rgb(0x5E, 0x62, 0x64)) };
        if active && !sk.flat {
            c.rrect_a(tx - 3.0, sy - 3.0, tw + 6.0, sh + 6.0, rad + 3.0, Fill::A(ca(sk.accent, 40)), None);
        }
        c.rrect_a(tx, sy, tw, sh, rad, Fill::Stops([(0.0, tm(rgb(0x80, 0x84, 0x86))), (0.5, tm(rgb(0x4E, 0x52, 0x54))), (0.5, tm(rgb(0x34, 0x37, 0x38))), (1.0, tm(rgb(0x44, 0x48, 0x4A)))]), Some(edge));
        c.rrect_a(tx + 2.0, sy + 1.0, tw - 4.0, sh * 0.45, rad * 0.8, Fill::VA(wa(90), wa(10)), None);
        // Grip.
        let (gx, gy) = ((tx + tw / 2.0).round(), sy + sh / 2.0);
        for dx in [-3.0f32, 0.0, 3.0] {
            c.line_a(gx + dx, gy - sh * 0.22, gx + dx, gy + sh * 0.22, 1.0, ka(140));
            if !sk.flat {
                c.line_a(gx + dx + 1.0, gy - sh * 0.22, gx + dx + 1.0, gy + sh * 0.22, 1.0, wa(50));
            }
        }
    }
    s.shown = (idx, tx_shown);
}

// ----------------------------------------------------------- navigation ---

fn animate_to(t: f32, from_user: bool) {
    let moved = with(|s| {
        if from_user {
            s.np.last_input = Instant::now();
        }
        let n = s.flow.len();
        if n == 0 {
            return false;
        }
        let t = t.clamp(0.0, (n - 1) as f32);
        if (t - s.target).abs() < 1e-4 && !s.animating && (s.pos - t).abs() < 1e-4 {
            return false;
        }
        s.target = t;
        if (t - s.pos).abs() > 1e-4 {
            s.dir = (t - s.pos).signum();
        }
        if from_user {
            s.select_pending = true;
            s.select_at = None;
        }
        if !s.animating {
            s.animating = true;
            let now = Instant::now();
            s.last_tick = now.checked_sub(FRAME).unwrap_or(now);
        }
        true
    })
    .unwrap_or(false);
    if moved {
        if let Some(id) = id() {
            lime_ui::animate(id, true);
        }
    }
}

fn current() -> Option<usize> {
    with(|s| (!s.flow.is_empty()).then(|| s.target.round() as usize)).flatten()
}

/// Play album `i` of the flow.
fn play(i: usize) {
    let key = with(|s| {
        let g = s.flow.get(i)?.g;
        s.cat.as_ref()?.albums.get(g as usize).map(|a| a.key.clone())
    })
    .flatten();
    let Some(key) = key else { return };
    let ids = app::with(|a| a.db.album_tracks(&key).unwrap_or_default()).unwrap_or_default();
    app::play_ids(&ids, 0);
    ui::now_playing_changed();
    // Started from the flow: put the album on stage.
    if !ids.is_empty() {
        if let Some(g) = with(|s| s.flow.get(i).map(|a| a.g)).flatten() {
            with(|s| np::enter(s, g));
            kick_live();
        }
    }
}

/// Put the playing album on stage (button / `N`), centring it first.
fn np_enter_playing() {
    let r = with(|s| {
        let g = np::playing_album(s)?;
        np::enter(s, g);
        Some(s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX))
    })
    .flatten();
    if let Some(f) = r {
        if let Some(f) = f {
            animate_to(f as f32, false);
        }
        kick_live();
    }
}

/// Leave the stage (user input).
fn np_leave() {
    with(|s| np::leave(s, true));
    kick_live();
}

fn np_on() -> bool {
    with(|s| s.np.on).unwrap_or(false)
}

// ------------------------------------------------------------------ sync ---

/// Cheap fingerprint of the song list's contents and order.
fn fingerprint(a: &app::App) -> u64 {
    let ids = &a.ids;
    let mut hsh: u64 = 0xcbf2_9ce4_8422_2325 ^ ids.len() as u64;
    let mut mix = |v: u64| {
        hsh ^= v;
        hsh = hsh.wrapping_mul(0x100_0000_01b3);
    };
    let n = ids.len();
    if n > 0 {
        let probes = n.min(97);
        for p in 0..probes {
            mix(ids[p * (n - 1) / probes.max(1)] as u64);
        }
        mix(ids[n - 1] as u64);
    }
    for b in a.source.key().bytes().chain(a.search.bytes()) {
        mix(b as u64);
    }
    hsh
}

fn load_catalog() -> Option<Catalog> {
    app::with(|a| {
        let albums = a.db.browse_albums(&BrowseFilter::default(), AlbumSort::Artist).ok()?;
        let index: HashMap<&str, u32> = albums.iter().enumerate().map(|(i, e)| (e.key.as_str(), i as u32)).collect();
        let pairs = a.db.track_album_keys().ok()?;
        let of_track = pairs.into_iter().filter_map(|(id, k)| index.get(k.as_str()).map(|&g| (id, g))).collect();
        Some(Catalog { albums, of_track })
    })
    .flatten()
}

/// Rebuild the album order from the song list (keeps the centre album).
fn rebuild(fp: u64) {
    if with(|s| s.cat.is_none()).unwrap_or(false) {
        let c = load_catalog();
        with(|s| s.cat = c);
    }
    for attempt in 0..2 {
        let missing = with(|s| {
            let Some(cat) = s.cat.as_ref() else { return false };
            let keep = s.flow.get(s.target.round() as usize).map(|a| a.g);
            let mut flow_of = vec![u32::MAX; cat.albums.len()];
            let mut flow = Vec::new();
            let mut missing = false;
            app::with(|a| {
                for (row, id) in a.ids.iter().enumerate() {
                    let Some(&g) = cat.of_track.get(id) else {
                        missing = true;
                        continue;
                    };
                    if flow_of[g as usize] == u32::MAX {
                        flow_of[g as usize] = flow.len() as u32;
                        let e = &cat.albums[g as usize];
                        flow.push(FlowAlbum { g, album: e.album.clone(), artist: e.artist.clone(), first_track: e.first_track, first_row: row });
                    }
                }
            });
            let centre = keep.and_then(|g| flow_of.get(g as usize).copied()).filter(|&f| f != u32::MAX).unwrap_or(0) as f32;
            s.flow = flow;
            s.flow_of = flow_of;
            s.pos = centre;
            s.target = centre;
            s.animating = false;
            s.fp = fp;
            s.list_row = None;
            s.req_key = (false, i32::MIN);
            missing
        })
        .unwrap_or(false);
        if !missing || attempt == 1 {
            break;
        }
        // New tracks since the catalogue was read (rescan): reload once.
        let c = load_catalog();
        with(|s| {
            s.cat = c;
            s.paths.clear();
            s.noart.clear();
        });
    }
    kick();
}

/// Follow view changes and the song-list selection.
fn sync_now() {
    let Some(fp) = app::with(|a| fingerprint(a)) else { return };
    if with(|s| s.fp != fp).unwrap_or(false) {
        rebuild(fp);
    }
    let row = ui::songs_selected();
    if with(|s| s.list_row == row || s.select_pending).unwrap_or(true) {
        return;
    }
    with(|s| s.list_row = row);
    let Some(row) = row else { return };
    let Some(id) = app::row_id(row) else { return };
    let f = with(|s| {
        let g = *s.cat.as_ref()?.of_track.get(&id)?;
        s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX)
    })
    .flatten();
    if let Some(f) = f {
        // The album on stage stays; another one brings the flow back.
        let keep = with(|s| s.np.on && s.np.album.as_ref().and_then(|a| s.flow_of.get(a.g as usize).copied()) == Some(f)).unwrap_or(false);
        if keep {
            return;
        }
        with(|s| np::leave(s, false));
        animate_to(f as f32, false);
    }
}

/// The flow settled after the user moved it: select its album in the list.
fn push_select() {
    let row = with(|s| {
        if !s.select_pending || s.drag.is_some() || s.animating {
            return None;
        }
        s.select_pending = false;
        let row = s.flow.get(s.target.round() as usize)?.first_row;
        s.list_row = Some(row);
        Some(row)
    })
    .flatten();
    if let Some(row) = row {
        ui::songs_select_rows(&[row]);
        ui::songs_reveal(row);
    }
}

// ---------------------------------------------------------------- panel ---

fn slider_to(x: i32, grab: f32) {
    let (w, h) = with(|s| s.size).unwrap_or((1, 1));
    let v = view(w.max(1), h.max(1));
    let n = with(|s| s.flow.len()).unwrap_or(0);
    if n < 2 {
        return;
    }
    let (_, tw) = thumb_geom(&v, n, 0.0);
    let track = v.slider.width() as f32 - tw;
    let f = ((x as f32 - grab - v.slider.left as f32) / track.max(1.0)).clamp(0.0, 1.0);
    animate_to((f * (n - 1) as f32).round(), true);
}

/// Letter keys (virtual-key codes).
const K_N: u16 = b'N' as u16;
const K_T: u16 = b'T' as u16;
const K_V: u16 = b'V' as u16;

pub struct FlowPanel;

impl Panel for FlowPanel {
    fn gpu(&self) -> bool {
        true
    }

    fn render(&mut self, r: &mut Render) {
        if let Some(Some(t)) = with(|s| frame(s, r)) {
            set_theatre(t);
        }
    }

    fn paint(&mut self, c: &mut Canvas) {
        with(|s| overlays(s, c));
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match *e {
            Event::Size { w, h } => {
                with(|s| s.size = (w, h));
                if w > 0 {
                    sync_now();
                }
            }
            Event::Focus(on) => {
                with(|s| s.focused = on);
                lime_ui::invalidate(id);
            }
            Event::Wheel { .. } if np_on() => {
                // The first notch only brings the flow back.
                with(|s| s.wheel_rest = 0.0);
                np_leave();
            }
            Event::Timer(TIMER_CLICK) => {
                lime_ui::kill_timer(id, TIMER_CLICK);
                with(np::cycle_style);
                kick_live();
            }
            Event::Wheel { delta, .. } => {
                let steps = with(|s| {
                    let d = match delta {
                        // Either axis scrolls (trackpads swipe sideways).
                        Wheel::Lines(x, y) => (if x.abs() > y.abs() { -x } else { -y }) * 1.0,
                        Wheel::Pixels(x, y) => (if x.abs() > y.abs() { -x } else { -y }) / px(40.0) as f32,
                    };
                    s.wheel_rest += d;
                    let st = s.wheel_rest.trunc();
                    s.wheel_rest -= st;
                    st
                })
                .unwrap_or(0.0);
                if steps != 0.0 {
                    let t = with(|s| s.target).unwrap_or(0.0);
                    animate_to(t + steps, true);
                }
            }
            Event::MouseDown { button: Button::Left, x, y, clicks, .. } => {
                lime_ui::set_focus(id);
                let (fx, fy) = (x as f32, y as f32);
                let inside = |r: [f32; 4]| fx >= r[0] && fx < r[2] && fy >= r[1] && fy < r[3];
                with(|s| s.np.last_input = Instant::now());
                let btn = with(|s| s.np.hit_btns.iter().find(|b| inside(b.1)).map(|b| b.0)).flatten();
                if let Some(b) = btn {
                    match b {
                        np::Btn::Np if np_on() => np_leave(),
                        np::Btn::Np => np_enter_playing(),
                        np::Btn::Theatre => {
                            with(np::toggle_theatre);
                            kick_live();
                        }
                    }
                    return true;
                }
                if np_on() {
                    let (cover, disc, line) = with(|s| (s.np.hit_cover, s.np.hit_disc, s.np.hit_line)).unwrap_or_default();
                    let on_disc = (fx - disc[0]).hypot(fy - disc[1]) < disc[2];
                    if line[2] > line[0] && inside(line) {
                        app::seek_fraction(((fx - line[0]) / (line[2] - line[0])) as f64);
                    } else if on_disc {
                        app::play_pause();
                    } else if inside(cover) {
                        np_leave();
                    } else if clicks >= 2 {
                        lime_ui::kill_timer(id, TIMER_CLICK);
                        with(np::toggle_theatre);
                        kick_live();
                    } else {
                        lime_ui::set_timer(id, TIMER_CLICK, 350);
                    }
                    return true;
                }
                let (w, h) = with(|s| s.size).unwrap_or((1, 1));
                let v = view(w.max(1), h.max(1));
                let sr = v.slider;
                let n = with(|s| s.flow.len()).unwrap_or(0);
                if y >= sr.top - px(4.0) && y < sr.bottom + px(4.0) && x >= sr.left && x < sr.right && n > 1 {
                    let pos = with(|s| s.pos).unwrap_or(0.0);
                    let (tx, tw) = thumb_geom(&v, n, pos);
                    let grab = if (x as f32) >= tx && (x as f32) < tx + tw { x as f32 - tx } else { tw / 2.0 };
                    with(|s| s.drag = Some(grab));
                    lime_ui::set_capture(id);
                    slider_to(x, grab);
                    return true;
                }
                let hit = with(|s| s.hits.iter().rev().find(|r| (x as f32) >= r.x0 && (x as f32) < r.x1 && (y as f32) >= r.y0 && (y as f32) < r.y1).map(|r| r.idx)).flatten();
                if let Some(i) = hit {
                    if clicks == 2 && current() == Some(i) {
                        play(i);
                    } else {
                        animate_to(i as f32, true);
                    }
                }
            }
            Event::MouseMove { x, y, .. } => {
                if let Some(grab) = with(|s| s.drag).flatten() {
                    slider_to(x, grab);
                }
                let (fx, fy) = (x as f32, y as f32);
                let changed = with(|s| {
                    let hot = s.np.hit_btns.iter().find(|b| fx >= b.1[0] && fx < b.1[2] && fy >= b.1[1] && fy < b.1[3]).map(|b| b.0);
                    std::mem::replace(&mut s.np.hover, hot) != hot
                })
                .unwrap_or(false);
                if changed {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseLeave => {
                if with(|s| s.np.hover.take().is_some()).unwrap_or(false) {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseUp { button: Button::Left, .. } | Event::CaptureLost => {
                if with(|s| s.drag.take().is_some()).unwrap_or(false) {
                    lime_ui::release_capture();
                    with(|s| {
                        s.select_pending = true;
                        if !s.animating {
                            s.select_at = Some(Instant::now() + Duration::from_millis(SELECT_MS));
                        }
                    });
                    lime_ui::invalidate(id);
                }
            }
            Event::KeyDown { vk: k, .. } => {
                with(|s| s.np.last_input = Instant::now());
                if np_on() {
                    match k {
                        vk::ESCAPE | vk::LEFT | vk::UP | vk::RIGHT | vk::DOWN | vk::PRIOR | vk::NEXT | vk::HOME | vk::END => np_leave(),
                        K_V => {
                            with(np::cycle_style);
                            kick_live();
                        }
                        K_T => {
                            with(np::toggle_theatre);
                            kick_live();
                        }
                        K_N => np_leave(),
                        vk::SPACE => app::play_pause(),
                        vk::TAB => ui::focus_songs(),
                        _ => return false,
                    }
                    return true;
                }
                if k == K_N {
                    np_enter_playing();
                    return true;
                }
                let t = with(|s| s.target).unwrap_or(0.0);
                let n = with(|s| s.flow.len()).unwrap_or(0) as f32;
                match k {
                    vk::LEFT | vk::UP => animate_to(t - 1.0, true),
                    vk::RIGHT | vk::DOWN => animate_to(t + 1.0, true),
                    vk::PRIOR => animate_to(t - 10.0, true),
                    vk::NEXT => animate_to(t + 10.0, true),
                    vk::HOME => animate_to(0.0, true),
                    vk::END => animate_to(n - 1.0, true),
                    vk::RETURN => {
                        if let Some(i) = current() {
                            play(i);
                        }
                    }
                    vk::SPACE => app::play_pause(),
                    vk::TAB => ui::focus_songs(),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(n: usize, pos: f32, target: f32, dir: f32) -> St {
        St {
            flow: (0..n).map(|i| FlowAlbum { g: i as u32, album: String::new(), artist: String::new(), first_track: i as i64, first_row: i }).collect(),
            pos,
            target,
            dir,
            ..St::default()
        }
    }

    #[test]
    fn wanted_is_centre_first_and_prefetches_ahead() {
        let (w, key) = wanted(&st(1000, 500.0, 500.0, 1.0), 10);
        assert_eq!(key, (false, 500));
        assert_eq!(&w[..3], &[500, 501, 499]);
        assert!(w.contains(&(510 + PREFETCH as usize)));
        assert!(!w.contains(&489));
        let (w, _) = wanted(&st(1000, 500.0, 499.0, -1.0), 10);
        assert!(w.contains(&(490 - PREFETCH as usize)) && !w.contains(&511));
    }

    #[test]
    fn long_fling_requests_the_landing_spot_only() {
        let (w, key) = wanted(&st(10000, 100.0, 5000.0, 1.0), 20);
        assert_eq!(key, (true, 5000));
        assert_eq!(w[0], 5000);
        assert!(w.iter().all(|&i| (i as i32 - 5000).abs() <= 20 + PREFETCH));
    }

    #[test]
    fn side_covers_turn_away_symmetrically() {
        let (x0, z0, p0) = pose(0.0, 100.0);
        assert_eq!((x0, z0, p0), (0.0, 0.0, 0.0));
        let (xl, zl, pl) = pose(-2.0, 100.0);
        let (xr, zr, pr) = pose(2.0, 100.0);
        assert!((xl + xr).abs() < 1e-3 && (zl - zr).abs() < 1e-3 && (pl + pr).abs() < 1e-3);
        assert!(zr < 0.0, "side covers sit behind");
    }

    #[test]
    fn scroll_animation_settles_on_the_target() {
        let mut s = st(10, 0.0, 5.0, 1.0);
        s.animating = true;
        let t0 = Instant::now();
        s.last_tick = t0;
        let mut t = t0;
        for _ in 0..200 {
            t += FRAME;
            if step(&mut s, t) {
                break;
            }
        }
        assert!(!s.animating && s.pos == 5.0);
    }
}
