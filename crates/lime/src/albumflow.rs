//! Album Flow: a strip above the song list showing the view's albums as a
//! 3-D flow. The centre cover faces front, side covers are turned ~66° in
//! perspective and overlap, every cover stands on a glossy black floor with
//! a fading reflection, and the album / artist caption sits under the centre
//! cover with a scrollbar-style slider below.
//!
//! Rendering is on the GPU ([`gpu`]): Direct3D 11 on a flip-model swap chain
//! of the strip's child window, covers as perspective-correct textured quads
//! (anisotropic + mip-mapped, MSAA edges), reflections as mirrored quads,
//! caption and slider as small overlay textures drawn with GDI / GDI+ and
//! re-made only when they change.
//!
//! Frames are paced by vblank: while something moves, a pump thread waits
//! for the monitor's vertical blank (or, where that wait does not block, as
//! on variable-refresh displays, for the compositor / DWM's predicted next
//! vblank) and posts `WM_FLOW_FRAME`; when nothing
//! moves the pump sleeps and nothing is drawn. Input while idle draws its
//! first frame at once (lowest latency), with the motion already one frame
//! along.
//!
//! Art: 320 px thumbnails from the `lime-art` loader, decoded on its
//! workers; each cover becomes a GPU texture once (mip chain built and
//! texture created on worker threads, the D3D11 device being free-threaded),
//! kept in an LRU around the visible window. The UI thread never decodes,
//! scales or uploads. Requests go out centre first plus a few covers ahead
//! in the scroll direction; on a long fling the covers flown past are
//! skipped and the landing spot is requested straight away. The device is
//! made in the background at start-up and again after a device loss.
//!
//! Debug: `LIME_FLOW_BENCH_NOLOSS` skips the bench's simulated device loss.
//!
//! Album order follows the song list (first appearance of each album in the
//! current view, so the flow sorts like the list). Selecting a song moves
//! the flow to its album; moving the flow selects that album's first track
//! once it settles. The list notifies the strip on changes
//! ([`list_changed`]), no polling.
//!
//! Now Playing ([`np`]): the playing album on stage with a spinning disc
//! and a shader visualizer behind it.
//!
//! Debug: `LIME_FLOW_SYNTH=N` replaces the library with N synthetic albums,
//! `LIME_FLOW_BENCH=FILE` flies around automatically and writes frame-time
//! statistics to FILE, `LIME_FLOW_WARP=1` forces the software rasterizer.

mod np;

use crate::gpu;
use crate::gpu::pump::Pump;
use crate::gpu::util::{color, key_of, put_layer, vivid, Dib, Overlay};

use crate::app::{self, WM_APP_ART};
use crate::gfx::{argb, ca, ka, wa, Fill, G};
use crate::list;
use crate::win::{self, px, ui, w};
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, Thumb, ThumbSize};
use lime_db::{AlbumEntry, AlbumSort, BrowseFilter};
use gpu::{Cmd, Pass, Shown, Vtx};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeAlbumFlow";

/// Pump → UI: draw the next frame (vblank).
const WM_FLOW_FRAME: u32 = WM_APP + 0x40;
/// Song list changed (view, order or selection): re-sync.
const WM_FLOW_SYNC: u32 = WM_APP + 0x41;

const TIMER_SELECT: usize = 2;
const TIMER_BENCH: usize = 3;
/// Now Playing housekeeping (album changes, idle entry, occlusion).
const TIMER_NP: usize = 4;
/// Background click: cycle the visualizer unless a double-click follows.
const TIMER_CLICK: usize = 5;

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
/// GPU cover textures kept (≈ 545 KB of video memory each with mips).
const MAX_TEX: usize = 128;
/// Covers requested beyond the visible ones in the scroll direction.
const PREFETCH: i32 = 12;
/// UI-thread uploads per frame at most and their time budget (ms): only
/// used when a worker could not make the texture (e.g. after a device loss).
const UPLOADS: usize = 16;
const UPLOAD_MS: f32 = 2.0;
/// Album → file path lookups (database) per frame at most.
const LOOKUPS: usize = 32;
/// Flow → list selection: delay after the flow settles.
const SELECT_MS: u32 = 150;

// ---------------------------------------------------------------- state ---

struct FlowAlbum {
    /// Index into the catalogue (or synthetic number).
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

/// Decoded cover pixels (BGRA, top-down) waiting for upload.
enum Px {
    Thumb(Arc<Thumb>),
    Raw(u32, u32, Vec<u8>),
}

impl Px {
    fn parts(&self) -> (u32, u32, &[u8]) {
        match self {
            Px::Thumb(t) => (t.width, t.height, &t.bgra),
            Px::Raw(w, h, b) => (*w, *h, b),
        }
    }
}

/// Worker → UI: art results.
enum Got {
    /// Ready texture, made on a worker for device `epoch`, and the cover's
    /// vivid colour.
    Tex(gpu::Tex, u64, [f32; 3]),
    /// Pixels only (no device yet): uploaded on the UI thread.
    Px(Px),
    NoArt,
}

/// Worker → UI mailbox (one `WM_APP_ART` in flight at most).
struct Mail {
    inbox: Mutex<Vec<(i64, Got)>>,
    posted: AtomicBool,
    hwnd: AtomicIsize,
}

static MAIL: Mail = Mail {
    inbox: Mutex::new(Vec::new()),
    posted: AtomicBool::new(false),
    hwnd: AtomicIsize::new(0),
};

fn deliver(k: i64, got: Got) {
    MAIL.inbox.lock().unwrap_or_else(|e| e.into_inner()).push((k, got));
    if !MAIL.posted.swap(true, Ordering::AcqRel) {
        unsafe { PostMessageW(MAIL.hwnd.load(Ordering::Acquire) as HWND, WM_APP_ART, 0, 0) };
    }
}

/// Device for worker-side texture creation (None while there is none).
static UPLOADER: Mutex<Option<gpu::Uploader>> = Mutex::new(None);
/// Queue of the texture-making workers.
static UPQ: Mutex<Option<mpsc::Sender<(i64, Px)>>> = Mutex::new(None);

/// Make the cover texture here (worker thread), mips and all.
fn to_gpu(px: Px) -> Got {
    let up = UPLOADER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(up) = up else { return Got::Px(px) };
    let (w, h, b) = px.parts();
    let t0 = Instant::now();
    let r = up.cover(w, h, b);
    let col = vivid(w, h, b);
    TEX_NS.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    TEX_N.fetch_add(1, Ordering::Relaxed);
    match r {
        Ok(t) => Got::Tex(t, up.epoch, col),
        Err(_) => Got::Px(px),
    }
}

/// Worker-side texture building time (bench report).
static TEX_NS: AtomicU64 = AtomicU64::new(0);
static TEX_N: AtomicU64 = AtomicU64::new(0);

/// Hand decoded pixels to the texture workers.
fn upload_async(k: i64, px: Px) {
    let q = UPQ.lock().unwrap_or_else(|e| e.into_inner());
    match q.as_ref() {
        Some(tx) => {
            if let Err(mpsc::SendError((k, px))) = tx.send((k, px)) {
                drop(q);
                deliver(k, Got::Px(px));
            }
        }
        None => {
            drop(q);
            deliver(k, Got::Px(px));
        }
    }
}

fn upload_workers() {
    let (tx, rx) = mpsc::channel::<(i64, Px)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let rx = rx.clone();
        let _ = std::thread::Builder::new()
            .name(format!("lime-flow-upload-{i}"))
            .spawn(move || loop {
                let Ok((k, px)) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else {
                    return;
                };
                deliver(k, to_gpu(px));
            });
    }
    *UPQ.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

/// Synthetic covers are made on worker threads, like real art.
struct SynthPool {
    tx: mpsc::Sender<(i64, u32, u64)>,
    gen: Arc<AtomicU64>,
}

#[derive(Default)]
struct Perf {
    /// CPU ms per drawn frame (animation step, art, geometry, overlays,
    /// submit, present).
    frames: Vec<f32>,
    /// ms spent uploading covers, per frame that uploaded any.
    uploads: Vec<f32>,
    uploaded: u32,
    anim_start: Option<Instant>,
    anim_frames: u32,
    anim_secs: f32,
    /// Input → first frame showing the motion submitted (ms).
    lat: Vec<f32>,
    lat_start: Option<(Instant, f32)>,
    /// Time between consecutive animated frames (ms).
    intervals: Vec<f32>,
    last_frame: Option<Instant>,
    /// Cover in view → real art drawn (ms).
    load: Vec<f32>,
    want: HashMap<i64, Instant>,
    sync_us: Vec<f32>,
    select_ms: Vec<f32>,
    cpu0: f64,
    lost: u32,
    ticks: u32,
    user_moves: u32,
    /// Per frame: art (requests + uploads), geometry, overlays, submit + present (ms).
    parts: [Vec<f32>; 4],
    frames_total: u64,
    /// Bench over: (frames drawn so far, when) to count idle frames.
    idle_mark: Option<(u64, Instant)>,
    /// Device + swap chain creation (ms).
    create_ms: Vec<f32>,
    /// Frames not presented because the queue was full.
    skipped: u32,
}

struct St {
    hwnd: HWND,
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
    wheel_rest: i32,
    gpu: Option<gpu::Gpu>,
    /// Last failed device creation (retried after a while).
    gpu_failed: Option<Instant>,
    /// GPU cover textures by album key (first track id), with LRU stamp
    /// and vivid colour.
    tex: HashMap<i64, (Rc<gpu::Tex>, u64, [f32; 3])>,
    placeholder: Option<Rc<gpu::Tex>>,
    stamp: u64,
    /// Albums known to have no artwork.
    noart: HashSet<i64>,
    /// Requested and not yet uploaded.
    requested: HashSet<i64>,
    /// Decoded, waiting for an upload slot.
    pending: HashMap<i64, Px>,
    loader: Option<ArtLoader<i64>>,
    synth_pool: Option<SynthPool>,
    paths: HashMap<i64, Option<String>>,
    gen: u64,
    /// (far fling, request centre) of the current request generation.
    req_key: (bool, i32),
    /// Requests were cut short by a per-frame limit: draw again.
    more: bool,
    hits: Vec<Hit>,
    /// Song-list row last seen / set (sync).
    list_row: Option<usize>,
    /// The flow moved: select its album in the list once it settles.
    select_pending: bool,
    synth: usize,
    bench: Option<(String, Instant, u32)>,
    perf: Perf,
    caption: Option<Overlay>,
    caption_dib: Option<Dib>,
    track: Option<Overlay>,
    /// Slider thumb at quarter-pixel offsets (× focused).
    thumbs: HashMap<(i32, bool), Overlay>,
    thumbs_key: u64,
    /// `skin::rev` the skin-dependent textures were made for.
    skin_rev: u32,
    last_present: Option<Instant>,
    dirty: bool,
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
    np: np::Np,
}

impl Default for St {
    fn default() -> Self {
        St {
            hwnd: null_mut(),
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
            wheel_rest: 0,
            gpu: None,
            gpu_failed: None,
            tex: HashMap::new(),
            placeholder: None,
            stamp: 0,
            noart: HashSet::new(),
            requested: HashSet::new(),
            pending: HashMap::new(),
            loader: None,
            synth_pool: None,
            paths: HashMap::new(),
            gen: 1,
            req_key: (false, i32::MIN),
            more: false,
            hits: Vec::new(),
            list_row: None,
            select_pending: false,
            synth: 0,
            bench: None,
            perf: Perf::default(),
            caption: None,
            caption_dib: None,
            track: None,
            thumbs: HashMap::new(),
            thumbs_key: 0,
            skin_rev: crate::skin::rev(),
            last_present: None,
            dirty: true,
            verts: Vec::new(),
            cmds: Vec::new(),
            np: np::Np::default(),
        }
    }
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    /// Strip window and "sync message posted" (outside `ST`: the list calls
    /// in while `ST` may be borrowed).
    static HWND_: Cell<isize> = const { Cell::new(0) };
    static SYNC_POSTED: Cell<bool> = const { Cell::new(false) };
}

static PUMP: Pump = Pump::new();

fn pump() -> &'static Pump {
    &PUMP
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

// ------------------------------------------------------------ public API ---

/// Create the strip as a child of `parent` and register it with the main
/// layout (`win::set_albumflow_hwnd`). Call once at start-up.
pub fn create(parent: HWND) {
    unsafe {
        let hinst = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(flow_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: n.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let h = CreateWindowExW(
            0,
            n.as_ptr(),
            null(),
            WS_CHILD | WS_CLIPSIBLINGS | WS_TABSTOP,
            0,
            0,
            10,
            10,
            parent,
            820 as HMENU,
            hinst,
            null(),
        );
        let target = h as isize;
        HWND_.with(|c| c.set(target));
        let synth = std::env::var("LIME_FLOW_SYNTH")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0usize);
        let bench = std::env::var("LIME_FLOW_BENCH")
            .ok()
            .map(|f| (f, Instant::now(), 0u32));
        MAIL.hwnd.store(target, Ordering::Release);
        gpu::warm_up();
        upload_workers();
        let loader = if synth > 0 {
            None
        } else {
            ArtCache::default_dir()
                .and_then(|d| ArtCache::new(d).ok())
                .map(|cache| {
                    let cfg = LoaderConfig {
                        memory_budget: 32 << 20,
                        ..LoaderConfig::default()
                    };
                    ArtLoader::new(Arc::new(cache), cfg, move |k: i64, res| {
                        match res {
                            Ok(t) => upload_async(k, Px::Thumb(t)),
                            Err(_) => deliver(k, Got::NoArt),
                        }
                    })
                })
        };
        let synth_pool = (synth > 0).then(synth_workers);
        pump().start("lime-flow-pump", target, WM_FLOW_FRAME);
        with(|s| {
            s.hwnd = h;
            s.loader = loader;
            s.synth_pool = synth_pool;
            s.synth = synth;
            s.bench = bench.clone();
            s.perf.cpu0 = cpu_secs();
            if synth > 0 {
                s.flow = (0..synth)
                    .map(|i| FlowAlbum {
                        g: i as u32,
                        album: format!("Synthetic Album {}", i + 1),
                        artist: format!("Test Artist {}", i / 7 + 1),
                        first_track: -(i as i64) - 1,
                        first_row: 0,
                    })
                    .collect();
                s.pos = (synth / 2) as f32;
                s.target = s.pos;
            }
        });
        win::set_albumflow_hwnd(h);
        if synth > 0 || bench.is_some() {
            win::set_albumflow_visible(true);
        }
        if bench.is_some() {
            SetTimer(h, TIMER_BENCH, 600, None);
        }
        SetTimer(h, TIMER_NP, 200, None);
        PostMessageW(h, WM_FLOW_SYNC, 0, 0);
    }
}

/// The song list `list` changed (contents, order or selection). Cheap: posts
/// one sync message to the strip (coalesced) when it is shown.
pub fn list_changed(list: HWND) {
    let h = HWND_.with(|c| c.get()) as HWND;
    if h.is_null() || SYNC_POSTED.with(|c| c.get()) || !win::ui_ready() || !shown() || list != ui(|u| u.songs) {
        return;
    }
    SYNC_POSTED.with(|c| c.set(true));
    unsafe { PostMessageW(h, WM_FLOW_SYNC, 0, 0) };
}

pub fn hwnd() -> HWND {
    HWND_.with(|c| c.get()) as HWND
}

/// The strip is on screen (View ▸ Album Flow; placed by `win::layout`).
pub fn shown() -> bool {
    win::albumflow_rect().is_some()
}

pub(crate) fn cpu_secs() -> f64 {
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut a, mut b, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = (zeroed(), zeroed(), zeroed(), zeroed());
        GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        t(k) + t(u)
    }
}

pub(crate) fn stats(v: &[f32]) -> String {
    if v.is_empty() {
        return "n 0".into();
    }
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let avg = v.iter().sum::<f32>() / v.len() as f32;
    format!(
        "n {} avg {:.2} p50 {:.2} p95 {:.2} p99 {:.2} max {:.2}",
        v.len(),
        avg,
        v[v.len() / 2],
        v[v.len() * 95 / 100],
        v[v.len() * 99 / 100],
        v[v.len() - 1]
    )
}

/// Frame-time statistics so far (bench report).
pub fn perf_summary(secs: f32) -> String {
    with(|s| {
        let p = &s.perf;
        let fps = if p.anim_secs > 0.0 { p.anim_frames as f32 / p.anim_secs } else { 0.0 };
        let dev = match &s.gpu {
            Some(g) => format!("{} {}x{} MSAA {}x", if g.warp { "WARP" } else { "hardware" }, g.w, g.h, g.samples),
            None => "no device".into(),
        };
        format!(
            "albums {} | {} | animated fps {:.1} | device losses {} (re)creations ms {:?} | present queue full (frame skipped) {} | bench ticks {} user moves {}\nframe cpu ms: {}\n  art {}\n  geometry {}\n  overlays {}\n  submit+present {}\ncover textures: {} (built on workers: avg {:.2} ms each, mips included) | UI-thread fallback uploads per frame ms: {}\nlatency(input->frame submitted) ms: {}\nframe interval ms: {} | >20ms: {}\ncover load ms: {}\nsync us: {}\nflow->list select+list paint ms: {}\nprocess cpu during bench: {:.1}% of one core",
            s.flow.len(),
            dev,
            fps,
            p.lost,
            p.create_ms.iter().map(|x| x.round() as i32).collect::<Vec<_>>(),
            p.skipped,
            p.ticks,
            p.user_moves,
            stats(&p.frames),
            stats(&p.parts[0]),
            stats(&p.parts[1]),
            stats(&p.parts[2]),
            stats(&p.parts[3]),
            p.uploaded,
            TEX_NS.load(Ordering::Relaxed) as f64 / 1e6 / TEX_N.load(Ordering::Relaxed).max(1) as f64,
            stats(&p.uploads),
            stats(&p.lat),
            stats(&p.intervals),
            p.intervals.iter().filter(|&&x| x > 20.0).count(),
            stats(&p.load),
            stats(&p.sync_us),
            stats(&p.select_ms),
            (cpu_secs() - p.cpu0) / secs as f64 * 100.0
        )
    })
    .unwrap_or_default()
}

// ------------------------------------------------------------ art input ---

/// Placeholder art: dark brushed gradient with a music note (256² BGRA).
pub(crate) unsafe fn make_placeholder() -> Option<(u32, Vec<u8>)> {
    let n = 256i32;
    let d = Dib::new(n, n)?;
    let sk = crate::skin::cur();
    let t = |c: COLORREF| crate::skin::mix(c, sk.tint_deep, 0.18);
    {
        let g = G::new(d.dc);
        let f = n as f32;
        g.rect(
            0.0,
            0.0,
            f,
            f,
            Fill::Stops([
                (0.0, argb(t(rgb(0x40, 0x42, 0x44)))),
                (0.55, argb(t(rgb(0x26, 0x28, 0x29)))),
                (0.56, argb(t(rgb(0x1F, 0x21, 0x22)))),
                (1.0, argb(t(rgb(0x15, 0x16, 0x17)))),
            ]),
        );
        g.ellipse_a(
            f * 0.1,
            f * 0.05,
            f * 0.8,
            f * 0.7,
            Fill::Radial(ca(sk.tint, 48), ca(sk.tint, 0)),
            None,
        );
        let ink = ca(crate::skin::mix(rgb(0xA4, 0xAA, 0xAE), sk.tint, 0.12), 150);
        let (cx, cy) = (f * 0.5, f * 0.5);
        g.ellipse_a(cx - f * 0.17, cy + f * 0.06, f * 0.17, f * 0.13, Fill::A(ink), None);
        g.ellipse_a(cx + f * 0.06, cy + f * 0.01, f * 0.17, f * 0.13, Fill::A(ink), None);
        g.rect(cx - f * 0.016, cy - f * 0.24, f * 0.028, f * 0.37, Fill::A(ink));
        g.rect(cx + f * 0.204, cy - f * 0.29, f * 0.028, f * 0.37, Fill::A(ink));
        g.poly_a(
            &[
                (cx - f * 0.016, cy - f * 0.24),
                (cx + f * 0.232, cy - f * 0.29),
                (cx + f * 0.232, cy - f * 0.22),
                (cx - f * 0.016, cy - f * 0.17),
            ],
            ink,
        );
        g.rrect_line(0.0, 0.0, f, f, 0.0, wa(26), 1.0);
    }
    Some((n as u32, d.bytes().to_vec()))
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    win::rgb(r, g, b)
}

/// Procedural cover for synthetic albums (bench / screenshots).
pub(crate) fn synth_bytes(i: u32) -> Vec<u8> {
    let n = 320usize;
    let h = (i.wrapping_mul(2654435761)) ^ 0x9E37;
    let hue = |k: u32| {
        let a = ((h >> k) & 255) as f32 / 255.0 * 6.0;
        let f = |o: f32| ((((a + o) % 6.0) - 3.0).abs() - 1.0).clamp(0.0, 1.0);
        [f(0.0), f(4.0), f(2.0)]
    };
    let (c1, c2) = (hue(0), hue(8));
    let style = h % 3;
    let mut bytes = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 / n as f32, y as f32 / n as f32);
            let t = match style {
                0 => fy,
                1 => ((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() * 1.6,
                _ => {
                    if ((x / 40) + (y / 40)) % 2 == 0 {
                        0.2
                    } else {
                        0.8
                    }
                }
            }
            .clamp(0.0, 1.0);
            let ring = ((fx - 0.62).powi(2) + (fy - 0.4).powi(2)).sqrt();
            let lift = if (0.16..0.19).contains(&ring) { 0.35 } else { 0.0 };
            let i4 = (y * n + x) * 4;
            for c in 0..3 {
                let v = (c1[c] * (1.0 - t) + c2[c] * t) * 0.85 + lift;
                bytes[i4 + 2 - c] = (v.clamp(0.0, 1.0) * 235.0 + 10.0) as u8;
            }
            bytes[i4 + 3] = 255;
        }
    }
    bytes
}

fn synth_workers() -> SynthPool {
    let (tx, rx) = mpsc::channel::<(i64, u32, u64)>();
    let rx = Arc::new(Mutex::new(rx));
    let gen = Arc::new(AtomicU64::new(0));
    for i in 0..3 {
        let (rx, gen) = (rx.clone(), gen.clone());
        let _ = std::thread::Builder::new()
            .name(format!("lime-flow-synth-{i}"))
            .spawn(move || loop {
                let Ok((k, g, at)) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else {
                    return;
                };
                if at < gen.load(Ordering::Acquire) {
                    continue;
                }
                deliver(k, to_gpu(Px::Raw(320, 320, synth_bytes(g))));
            });
    }
    SynthPool { tx, gen }
}

// ----------------------------------------------------------------- pump ---

fn pump_set(s: &St, on: bool) {
    pump().set(on, || s.gpu.as_ref().and_then(|d| d.output()));
}

fn pump_active() -> bool {
    pump().active()
}

/// Something changed: draw. `now`: right away when idle (input), else on
/// the next vblank.
fn kick(h: HWND, now: bool) {
    let draw_now = with(|s| {
        s.dirty = true;
        let ok = now && !pump_active() && s.last_present.is_none_or(|t| t.elapsed() >= Duration::from_millis(12));
        if !ok {
            pump_set(s, true);
        }
        ok
    })
    .unwrap_or(false);
    if draw_now {
        frame(h);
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
    // A tall strip (theatre): the covers and their floor centred in it.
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
        slider: RECT {
            left: sx as i32,
            top: slider_y as i32,
            right: (sx + sw) as i32,
            bottom: (slider_y + slider_h) as i32,
        },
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
    let x = if a < 1.0 {
        d * s * SIDE0
    } else {
        sign * s * (SIDE0 + (a - 1.0) * STEP)
    };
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

/// Slider thumb rect (x, width) inside the track.
fn thumb_geom(v: &View, n: usize, pos: f32) -> (f32, f32) {
    let tw = (v.slider.right - v.slider.left) as f32;
    let vis = (v.w as f32 / (STEP * v.s)).max(1.0);
    let k = px(1.0) as f32;
    let w = (tw * (vis / n.max(1) as f32)).clamp(34.0 * k, tw * 0.5);
    let f = if n > 1 { pos / (n - 1) as f32 } else { 0.0 };
    (v.slider.left as f32 + (tw - w) * f.clamp(0.0, 1.0), w)
}

// ------------------------------------------------------------- geometry ---

/// Clip-space vertex for strip pixel (x, y) at perspective depth `d`.
fn vtx(v: &View, x: f32, y: f32, d: f32, uv: [f32; 2], aux: [f32; 2]) -> Vtx {
    Vtx {
        p: [(2.0 * x / v.w as f32 - 1.0) * d, (1.0 - 2.0 * y / v.h as f32) * d, 0.0, d],
        uv,
        aux,
        c: [1.0; 4],
        e: [0.0; 4],
    }
}

/// Two triangles from corners in order top-left, top-right, bottom-right,
/// bottom-left.
fn quad(out: &mut Vec<Vtx>, c: [Vtx; 4]) {
    out.extend_from_slice(&[c[0], c[1], c[2], c[0], c[2], c[3]]);
}

/// A screen-aligned textured rectangle (texture rows `v0..v1`), opacity `a`.
fn rect(out: &mut Vec<Vtx>, v: &View, [x, y, w, h]: [f32; 4], v0: f32, v1: f32, a: f32) {
    let mut c = [
        vtx(v, x, y, 1.0, [0.0, v0], [0.0; 2]),
        vtx(v, x + w, y, 1.0, [1.0, v0], [0.0; 2]),
        vtx(v, x + w, y + h, 1.0, [1.0, v1], [0.0; 2]),
        vtx(v, x, y + h, 1.0, [0.0, v1], [0.0; 2]),
    ];
    for t in &mut c {
        t.c[3] = a;
    }
    quad(out, c);
}

fn push(s: &mut St, pass: Pass, srv: Option<&gpu::Tex>, first: usize, factor: [f32; 4]) {
    let count = (s.verts.len() - first) as u32;
    if count > 0 {
        s.cmds.push(Cmd {
            pass,
            srv: srv.map(|t| t.srv()),
            first: first as u32,
            count,
            factor,
        });
    }
}

/// One cover and its floor reflection; `yc` lifts / drops it (world),
/// `a` / `ra` fade the cover / the reflection.
#[allow(clippy::too_many_arguments)]
fn cover_quads(s: &mut St, v: &View, tex: &gpu::Tex, xc: f32, yc: f32, zc: f32, phi: f32, bright: f32, a: f32, ra: f32) {
    let (sn, cs) = phi.sin_cos();
    let half = v.s / 2.0;
    let mut alpha = a;
    let at = |xl: f32, yl: f32, uv: [f32; 2], t: f32, alpha: f32| {
        let d = v.dcam - zc - xl * sn;
        let x = v.cx + (xc + xl * cs) * v.f / d;
        let y = v.cy + (yc + yl) * v.f / d;
        let mut p = vtx(v, x, y, d, uv, [bright, t]);
        p.c[3] = alpha;
        p
    };
    let first = s.verts.len();
    quad(
        &mut s.verts,
        [
            at(-half, -half, [0.0, 0.0], 0.0, alpha),
            at(half, -half, [1.0, 0.0], 0.0, alpha),
            at(half, half, [1.0, 1.0], 0.0, alpha),
            at(-half, half, [0.0, 1.0], 0.0, alpha),
        ],
    );
    push(s, Pass::Cover, Some(tex), first, [0.0; 4]);
    alpha = a * ra;
    // Flat skins: no floor reflections.
    if alpha <= 0.002 || crate::skin::is_flat() {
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
    push(s, Pass::Refl, Some(tex), first, [0.0; 4]);
}

// ------------------------------------------------------------- textures ---

/// Flow indices whose art is wanted, most urgent first, and the request
/// key. On a long fling only the landing spot is wanted (the covers flown
/// past are skipped); otherwise the visible window plus a few ahead.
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

/// Skin switched: drop the skin-dependent textures (placeholder art,
/// slider, Now Playing buttons); they are re-made on demand.
fn reskin(s: &mut St) {
    let rev = crate::skin::rev();
    if s.skin_rev == rev {
        return;
    }
    s.skin_rev = rev;
    s.placeholder = None;
    s.caption = None;
    s.track = None;
    s.thumbs.clear();
    s.thumbs_key = 0;
    s.np.lose();
    s.dirty = true;
}

/// GPU gone: drop everything that lived on it.
fn lose(s: &mut St) {
    *UPLOADER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    s.gpu = None;
    s.tex.clear();
    s.placeholder = None;
    s.caption = None;
    s.track = None;
    s.thumbs.clear();
    s.np.lose();
    s.requested.clear();
    s.req_key = (false, i32::MIN);
    s.perf.lost += 1;
    s.dirty = true;
}

/// Device and swap chain (created on first use / after loss).
fn ensure_gpu(s: &mut St, h: HWND, w: i32, ht: i32) -> bool {
    if s.gpu.is_none() {
        if s.gpu_failed.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        let t0 = Instant::now();
        match gpu::Gpu::new(h as isize, w as u32, ht as u32) {
            Ok(g) => {
                if s.bench.is_some() {
                    s.perf.create_ms.push(t0.elapsed().as_secs_f32() * 1000.0);
                    s.perf.create_ms.extend(g.timing);
                }
                *UPLOADER.lock().unwrap_or_else(|e| e.into_inner()) = Some(g.uploader());
                s.gpu = Some(g);
                s.gpu_failed = None;
            }
            // Still being made on its thread: the pump polls again.
            Err(gpu::Error::Pending) => return false,
            Err(e) => {
                eprintln!("albumflow: no Direct3D device: {}", e.text());
                s.gpu_failed = Some(Instant::now());
                return false;
            }
        }
    }
    let g = s.gpu.as_mut().expect("gpu");
    if let Err(e) = g.resize(w as u32, ht as u32) {
        if matches!(e, gpu::Error::Lost) {
            lose(s);
        }
        return false;
    }
    if s.placeholder.is_none() {
        if let Some((n, bytes)) = unsafe { make_placeholder() } {
            match s.gpu.as_ref().expect("gpu").uploader().cover(n, n, &bytes) {
                Ok(t) => s.placeholder = Some(Rc::new(t)),
                Err(gpu::Error::Lost) => {
                    lose(s);
                    return false;
                }
                Err(_) => {}
            }
        }
    }
    s.placeholder.is_some()
}

/// Take decoded art, request what the view needs, upload within budget,
/// evict the least recently used textures.
fn update_art(s: &mut St, k: i32) {
    let got = std::mem::take(&mut *MAIL.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    let epoch = s.gpu.as_ref().map_or(0, |g| g.epoch);
    let mut arrived = 0u32;
    for (key, got) in got {
        match got {
            Got::Tex(t, e, col) => {
                s.requested.remove(&key);
                if e == epoch && !s.tex.contains_key(&key) {
                    s.tex.insert(key, (Rc::new(t), s.stamp, col));
                    arrived += 1;
                }
            }
            Got::Px(p) => {
                if !s.tex.contains_key(&key) {
                    s.pending.insert(key, p);
                    s.requested.insert(key);
                }
            }
            Got::NoArt => {
                s.noart.insert(key);
                s.requested.remove(&key);
            }
        }
    }
    s.perf.uploaded += arrived;
    let (want, key) = wanted(s, k);
    // The album on stage, also when it is not in the current view.
    let stage = s.np.album.as_ref().filter(|_| s.np.visible()).map(|a| a.key);
    // New request generation when the spot changes: the loader drops what
    // is still queued for the old one (flown past).
    if key != s.req_key {
        s.req_key = key;
        s.gen += 1;
        if let Some(l) = &s.loader {
            l.set_generation(s.gen);
        }
        if let Some(p) = &s.synth_pool {
            p.gen.store(s.gen, Ordering::Release);
        }
        s.requested = s.pending.keys().copied().collect();
    }
    s.stamp += 1;
    let stamp = s.stamp;
    let mut lookups = 0;
    s.more = false;
    let mut rank: HashMap<i64, usize> = HashMap::with_capacity(want.len() + 1);
    let mut keys: Vec<(i64, Option<u32>)> = want.iter().map(|&i| (s.flow[i].first_track, Some(s.flow[i].g))).collect();
    if let Some(k) = stage {
        keys.insert(0, (k, None));
    }
    for (r, (key, synth_g)) in keys.into_iter().enumerate() {
        rank.insert(key, r);
        if let Some(e) = s.tex.get_mut(&key) {
            e.1 = stamp;
            continue;
        }
        if s.noart.contains(&key) || s.requested.contains(&key) {
            continue;
        }
        if let (Some(p), Some(g)) = (&s.synth_pool, synth_g) {
            let _ = p.tx.send((key, g, s.gen));
            s.requested.insert(key);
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
                    upload_async(key, Px::Thumb(t));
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
    // Uploads: most urgent first; drop what is no longer wanted.
    let requested = &mut s.requested;
    s.pending.retain(|k, _| {
        let keep = rank.contains_key(k);
        if !keep {
            requested.remove(k);
        }
        keep
    });
    if !s.pending.is_empty() && s.gpu.is_some() {
        let mut order: Vec<i64> = s.pending.keys().copied().collect();
        order.sort_by_key(|k| rank[k]);
        let t0 = Instant::now();
        let mut n = 0;
        for key in order {
            if n >= UPLOADS || t0.elapsed().as_secs_f32() * 1000.0 > UPLOAD_MS {
                break;
            }
            let Some(p) = s.pending.remove(&key) else { continue };
            s.requested.remove(&key);
            let (w, h, b) = p.parts();
            match s.gpu.as_ref().expect("gpu").uploader().cover(w, h, b) {
                Ok(t) => {
                    s.tex.insert(key, (Rc::new(t), stamp, vivid(w, h, b)));
                    n += 1;
                }
                Err(gpu::Error::Lost) => {
                    lose(s);
                    return;
                }
                Err(_) => {
                    s.noart.insert(key);
                }
            }
        }
        if n > 0 && s.bench.is_some() {
            s.perf.uploads.push(t0.elapsed().as_secs_f32() * 1000.0);
            s.perf.uploaded += n as u32;
        }
    }
    let cap = MAX_TEX.max(rank.len() + 16);
    if s.tex.len() > cap {
        let mut old: Vec<(u64, i64)> = s
            .tex
            .iter()
            .filter(|(k, _)| !rank.contains_key(k))
            .map(|(k, e)| (e.1, *k))
            .collect();
        old.sort_unstable();
        let extra = s.tex.len() - cap;
        for (_, k) in old.into_iter().take(extra) {
            s.tex.remove(&k);
        }
    }
}

// ------------------------------------------------------------- overlays ---

/// Caption, slider track and thumb: re-drawn only when they change; `fade`
/// is their opacity (Now Playing takes their place).
fn overlays(s: &mut St, v: &View, focused: bool, fade: f32) -> Result<(), gpu::Error> {
    let font_b = crate::skin::font(crate::skin::Font::LcdTitle);
    let font_n = crate::skin::font(crate::skin::Font::Normal);
    let sk = crate::skin::cur();
    let accent = sk.accent;
    let n = s.flow.len();
    let scale = px(100.0);
    // Caption (white-on-black ClearType coverage, tinted when drawn).
    let idx = if n > 0 { (s.pos.round() as usize).min(n - 1) } else { usize::MAX };
    let (cy0, ch) = if n > 0 { (v.caption_y, px(36.0)) } else { (0, v.caption_y.max(1)) };
    let ckey = key_of((s.fp, s.synth, idx, v.w, cy0, ch, font_b as isize, font_n as isize));
    if s.caption.as_ref().is_none_or(|o| o.key != ckey) {
        if s.caption_dib.as_ref().is_none_or(|d| d.w != v.w || d.h != ch) {
            s.caption_dib = unsafe { Dib::new(v.w, ch) };
        }
        if let Some(d) = s.caption_dib.as_ref() {
            unsafe {
                d.clear();
                let white = rgb(255, 255, 255);
                let flags = DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX;
                if n > 0 {
                    let a = &s.flow[idx];
                    let album = if a.album.is_empty() { "Unknown Album" } else { a.album.as_str() };
                    let artist = if a.artist.is_empty() { "Unknown Artist" } else { a.artist.as_str() };
                    let mut r1 = RECT { left: px(12.0), top: px(2.0), right: v.w - px(12.0), bottom: px(19.0) };
                    win::text(d.dc, album, &mut r1, white, font_b, flags);
                    let mut r2 = RECT { top: px(19.0), bottom: px(35.0), ..r1 };
                    win::text(d.dc, artist, &mut r2, white, font_n, flags);
                } else {
                    let mut r = RECT { left: 0, top: 0, right: v.w, bottom: ch };
                    win::text(d.dc, "No albums", &mut r, white, font_b, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
            }
            put_layer(s.gpu.as_ref().expect("gpu"), &mut s.caption, d, 0, cy0, ckey)?;
        }
    }
    // Slider track (premultiplied GDI+ layer).
    let sr = v.slider;
    let (sx, sy, sw, sh) = (
        sr.left as f32,
        sr.top as f32,
        (sr.right - sr.left) as f32,
        (sr.bottom - sr.top) as f32,
    );
    let r = sh / 2.0;
    let tkey = key_of((sr.left, sr.top, sr.right, sr.bottom, sk.tint_deep, s.skin_rev));
    if s.track.as_ref().is_none_or(|o| o.key != tkey) {
        let (x0, y0) = (sr.left - 4, sr.top - 4);
        if let Some(d) = unsafe { Dib::new(sw as i32 + 8, sh as i32 + 8) } {
            unsafe {
                d.clear();
                d.draw_alpha(|g| {
                    g.translate(-x0 as f32, -y0 as f32);
                    if !sk.flat {
                        g.rrect_a(sx, sy + 1.0, sw, sh, r, Fill::A(wa(16)), None);
                    }
                    g.rrect_a(
                        sx,
                        sy,
                        sw,
                        sh,
                        r,
                        Fill::VA(argb(rgb(0x04, 0x05, 0x05)), argb(crate::skin::mix(rgb(0x17, 0x18, 0x19), sk.tint_deep, 0.35))),
                        Some(argb(crate::skin::mix(rgb(0x32, 0x34, 0x35), sk.tint_deep, 0.2))),
                    );
                });
            }
            put_layer(s.gpu.as_ref().expect("gpu"), &mut s.track, &d, x0, y0, tkey)?;
        }
    }
    // Thumb: cached per quarter-pixel offset and state, drawn pixel-aligned.
    if n > 1 {
        let (tx, tw) = thumb_geom(v, n, s.pos);
        let active = focused || s.drag.is_some();
        let k = key_of((tw.to_bits(), sr.top, sh as i32, accent, sk.tint_deep, scale));
        if k != s.thumbs_key {
            s.thumbs.clear();
            s.thumbs_key = k;
        }
        let q = ((tx - tx.floor()) * 4.0).round() as i32;
        let (ix, q) = (tx.floor() as i32 + q / 4, q % 4);
        if !s.thumbs.contains_key(&(q, active)) {
            let lw = tw.ceil() as i32 + 10;
            if let Some(d) = unsafe { Dib::new(lw, sh as i32 + 8) } {
                unsafe {
                    d.clear();
                    d.draw_alpha(|g| {
                        // Thumb at x = q/4 (layer origin 4 px to its left).
                        g.translate(4.0, -(sr.top - 4) as f32);
                        let tx = q as f32 / 4.0;
                        let (y, r) = (sy, r);
                        let tm = |c: COLORREF| argb(crate::skin::mix(c, sk.tint_deep, 0.16));
                        let edge = if active { ca(accent, 255) } else { tm(rgb(0x5E, 0x62, 0x64)) };
                        if active && !sk.flat {
                            g.rrect_a(tx - 3.0, y - 3.0, tw + 6.0, sh + 6.0, r + 3.0, Fill::A(ca(accent, 40)), None);
                        }
                        g.rrect_a(
                            tx,
                            y,
                            tw,
                            sh,
                            r,
                            Fill::Stops([
                                (0.0, tm(rgb(0x80, 0x84, 0x86))),
                                (0.5, tm(rgb(0x4E, 0x52, 0x54))),
                                (0.5, tm(rgb(0x34, 0x37, 0x38))),
                                (1.0, tm(rgb(0x44, 0x48, 0x4A))),
                            ]),
                            Some(edge),
                        );
                        g.rrect_a(tx + 2.0, y + 1.0, tw - 4.0, sh * 0.45, r * 0.8, Fill::VA(wa(90), wa(10)), None);
                        // Grip.
                        let (gx, gy) = ((tx + tw / 2.0).round(), y + sh / 2.0);
                        for dx in [-3.0f32, 0.0, 3.0] {
                            g.line_a(gx + dx, gy - sh * 0.22, gx + dx, gy + sh * 0.22, 1.0, ka(140));
                            if !sk.flat {
                                g.line_a(gx + dx + 1.0, gy - sh * 0.22, gx + dx + 1.0, gy + sh * 0.22, 1.0, wa(50));
                            }
                        }
                    });
                }
                let mut slot = None;
                put_layer(s.gpu.as_ref().expect("gpu"), &mut slot, &d, 0, sr.top - 4, 0)?;
                if let Some(o) = slot {
                    s.thumbs.insert((q, active), o);
                }
            }
        }
        if let Some(o) = s.thumbs.get_mut(&(q, active)) {
            o.x = ix - 4;
        }
    }
    // Emit: caption, track, thumb.
    let mut emit: Vec<(Pass, &Overlay, f32, f32, [f32; 4])> = Vec::new();
    if let Some(o) = &s.caption {
        if n > 0 {
            let split = px(19.0) as f32 / o.tex.h as f32;
            emit.push((Pass::Text, o, 0.0, split, color(sk.caption_text)));
            emit.push((Pass::Text, o, split, 1.0, color(sk.dim)));
        } else {
            emit.push((Pass::Text, o, 0.0, 1.0, color(crate::skin::mix(sk.dim, rgb(0, 0, 0), 0.15))));
        }
    }
    if let Some(o) = &s.track {
        emit.push((Pass::Premul, o, 0.0, 1.0, [0.0; 4]));
    }
    if n > 1 {
        let (tx, _) = thumb_geom(v, n, s.pos);
        let q = ((tx - tx.floor()) * 4.0).round() as i32 % 4;
        if let Some(o) = s.thumbs.get(&(q, focused || s.drag.is_some())) {
            emit.push((Pass::Premul, o, 0.0, 1.0, [0.0; 4]));
        }
    }
    if fade <= 0.002 {
        return Ok(());
    }
    for (pass, o, v0, v1, factor) in emit {
        let first = s.verts.len();
        let (h, w) = (o.tex.h as f32, o.tex.w as f32);
        rect(&mut s.verts, v, [o.x as f32, o.y as f32 + v0 * h, w, (v1 - v0) * h], v0, v1, fade);
        let count = (s.verts.len() - first) as u32;
        s.cmds.push(Cmd { pass, srv: Some(o.tex.srv()), first: first as u32, count, factor });
    }
    Ok(())
}

// ---------------------------------------------------------------- frame ---

/// Advance the scroll animation to `now`.
fn step(s: &mut St, now: Instant) {
    if !s.animating {
        return;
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
        if let Some(t0) = s.perf.anim_start.take() {
            s.perf.anim_secs += t0.elapsed().as_secs_f32();
        }
        if s.select_pending && s.drag.is_none() {
            unsafe { SetTimer(s.hwnd, TIMER_SELECT, SELECT_MS, None) };
        }
    }
}

/// Draw and present one frame; keeps the pump running while needed.
fn frame(h: HWND) {
    let t0 = Instant::now();
    let mut cr: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    let (w, ht) = (cr.right, cr.bottom);
    // Minimized counts as hidden (the window stays "visible" then).
    let visible = unsafe { IsWindowVisible(h) != 0 && IsIconic(GetAncestor(h, GA_ROOT)) == 0 };
    let focused = unsafe { GetFocus() } == h;
    let v = view(w.max(1), ht.max(1));
    let k_side = side_count(&v);
    let theatre = with(|s| {
        s.dirty = false;
        reskin(s);
        step(s, t0);
        let theatre = np::step(s, t0);
        if !visible || w < 2 || ht < 2 || !ensure_gpu(s, h, w, ht) {
            let retry = s.gpu.is_none() && visible && s.gpu_failed.is_none();
            pump_set(s, s.animating || retry);
            return theatre;
        }
        update_art(s, k_side);
        let t_art = Instant::now();
        if s.gpu.is_none() {
            pump_set(s, true);
            return theatre;
        }
        s.verts.clear();
        s.cmds.clear();
        s.hits.clear();
        let nf = np::params(s);
        let stage = nf.vis.then(|| np::stage_pose(s, &v, &nf));
        // Backdrop.
        quad(
            &mut s.verts,
            [
                vtx(&v, 0.0, 0.0, 1.0, [0.0; 2], [0.0; 2]),
                vtx(&v, w as f32, 0.0, 1.0, [0.0; 2], [0.0; 2]),
                vtx(&v, w as f32, ht as f32, 1.0, [0.0; 2], [0.0; 2]),
                vtx(&v, 0.0, ht as f32, 1.0, [0.0; 2], [0.0; 2]),
            ],
        );
        push(s, Pass::Bg, None, 0, [0.0; 4]);
        // Now Playing: visualizer behind everything.
        if let Some(st) = &stage {
            let (vc, vd) = np::viz_data(s, &v, &nf, st, px(6.0) as f32);
            s.gpu.as_mut().expect("gpu").set_viz(&vc, &vd);
            if nf.viz > 0.0 {
                np::viz_quad(s, &v);
            }
        }
        // Covers, far first, the centre last.
        let n = s.flow.len();
        if n > 0 {
            let c = s.pos.round() as i32;
            let lo = (c - k_side).max(0);
            let hi = (c + k_side).min(n as i32 - 1);
            let mut order: Vec<i32> = (lo..=hi).collect();
            let pos = s.pos;
            order.sort_by(|a, b| (*b as f32 - pos).abs().total_cmp(&(*a as f32 - pos).abs()));
            let ph = s.placeholder.clone().expect("placeholder");
            let now = Instant::now();
            let track = s.bench.is_some();
            let mut seen = Vec::with_capacity(order.len());
            for i in order {
                if nf.vis && nf.focus == Some(i as usize) {
                    continue;
                }
                let d = i as f32 - s.pos;
                let base = pose(d, v.s);
                let (xc, yc, zc, phi, a, ra) = if nf.vis {
                    np::swept(&v, base, d, np::sweep(nf.t, d))
                } else {
                    (base.0, 0.0, base.1, base.2, 1.0, 1.0)
                };
                if a <= 0.002 {
                    continue;
                }
                let Some((x0, x1)) = span(&v, xc, zc, phi) else { continue };
                let key = s.flow[i as usize].first_track;
                let tex = s.tex.get(&key).map(|e| e.0.clone());
                if track {
                    seen.push(key);
                    match &tex {
                        Some(_) => {
                            if let Some(t) = s.perf.want.remove(&key) {
                                s.perf.load.push((now - t).as_secs_f32() * 1000.0);
                            }
                        }
                        None if !s.noart.contains(&key) => {
                            s.perf.want.entry(key).or_insert(now);
                        }
                        None => {}
                    }
                }
                let bright = 1.0 - 0.12 * d.abs().min(1.0);
                cover_quads(s, &v, tex.as_deref().unwrap_or(&*ph), xc, yc, zc, phi, bright, a, ra);
                if !s.np.on {
                    // Hit box: the cover's screen bounds.
                    let (sn, _) = phi.sin_cos();
                    let near = (v.dcam - zc - v.s / 2.0 * sn.abs()).max(1.0);
                    let hmax = v.s / 2.0 * v.f / near;
                    s.hits.push(Hit { idx: i as usize, x0, x1, y0: v.cy - hmax, y1: v.cy + hmax });
                }
            }
            if track {
                s.perf.want.retain(|k, _| seen.contains(k));
            }
        }
        if let Some(st) = &stage {
            let ph = s.placeholder.clone().expect("placeholder");
            np::draw_stage(s, &v, &nf, st, &ph);
        }
        let t_geo = Instant::now();
        // Flow caption out first, then the now-playing one in (no overlap).
        let r = overlays(s, &v, focused, 1.0 - (nf.cap * 2.0).min(1.0)).and_then(|_| np::overlays(s, &v, &nf));
        if let Err(e) = r {
            if matches!(e, gpu::Error::Lost) {
                lose(s);
            }
            pump_set(s, true);
            return theatre;
        }
        let horizon = (v.cy + v.s / 2.0).max(1.0);
        let horizon = match &stage {
            Some(st) => horizon + (st.scy + st.ss / 2.0 - horizon) * nf.c,
            None => horizon,
        };
        let consts = gpu::Consts {
            g0: [w as f32, ht as f32, v.floor_y, horizon],
            g1: [v.cx, w as f32 * 0.5, w as f32 * 0.09, REFL_LEN],
            g2: [REFL_A, if nf.vis { (nf.t / np::T_IN).min(1.0) } else { 0.0 }, 0.0, 0.0],
            g3: gpu::util::flow_bg(),
        };
        let t_ov = Instant::now();
        // Software rasterizer, steady Now Playing: nothing needs MSAA (front
        // facing quads, the disc anti-aliases itself), which costs it most.
        let steady = np::steady(s);
        if let Some(g) = s.gpu.as_mut() {
            g.use_msaa = !(g.warp && steady);
        }
        let (verts, cmds) = (std::mem::take(&mut s.verts), std::mem::take(&mut s.cmds));
        let r = s.gpu.as_mut().expect("gpu").render(&verts, &cmds, &consts);
        s.verts = verts;
        s.cmds = cmds;
        s.cmds.clear();
        let shown = r.as_ref().ok().copied();
        match r {
            Ok(Shown::Busy) => {
                s.dirty = true;
                s.perf.skipped += 1;
            }
            Ok(Shown::Occluded) => {
                // Covered or minimized: stop until the 200 ms tick sees it
                // again.
                s.np.occluded = true;
                s.last_present = Some(Instant::now());
            }
            Ok(Shown::Yes) if s.bench.is_some() => {
                let now = Instant::now();
                s.last_present = Some(now);
                if let Some((t, p)) = s.perf.lat_start {
                    if (s.pos - p).abs() > 1e-4 {
                        s.perf.lat.push((now - t).as_secs_f32() * 1000.0);
                        s.perf.lat_start = None;
                    }
                }
                if s.animating {
                    s.perf.anim_frames += 1;
                    if let Some(lp) = s.perf.last_frame {
                        s.perf.intervals.push((now - lp).as_secs_f32() * 1000.0);
                    }
                    s.perf.last_frame = Some(now);
                } else {
                    s.perf.last_frame = None;
                }
                s.perf.frames.push(t0.elapsed().as_secs_f32() * 1000.0);
                s.perf.frames_total += 1;
                let ms = |a: Instant, b: Instant| (b - a).as_secs_f32() * 1000.0;
                for (i, x) in [ms(t0, t_art), ms(t_art, t_geo), ms(t_geo, t_ov), ms(t_ov, now)].into_iter().enumerate() {
                    s.perf.parts[i].push(x);
                }
            }
            Ok(Shown::Yes) => {
                s.last_present = Some(Instant::now());
                s.np.occluded = false;
            }
            Err(gpu::Error::Lost) => lose(s),
            Err(e) => eprintln!("albumflow: draw failed: {}", e.text()),
        }
        if let (Some(shown), true) = (shown, s.np.bench.is_some()) {
            np::bench(s, shown, t0.elapsed().as_secs_f32() * 1000.0);
        }
        let more = s.animating || s.dirty || s.more || !s.pending.is_empty() || s.gpu.is_none() || np_live(s);
        pump_set(s, more);
        theatre
    })
    .flatten();
    if let Some(t) = theatre {
        win::set_albumflow_theatre(t);
    }
}

/// Now Playing needs frames (it animates continuously while shown).
fn np_live(s: &St) -> bool {
    s.np.visible() && !s.np.occluded
}

// ----------------------------------------------------------- navigation ---

fn animate_to(t: f32, from_user: bool) {
    let h = with(|s| {
        let n = s.flow.len();
        if n == 0 {
            return None;
        }
        let t = t.clamp(0.0, (n - 1) as f32);
        if (t - s.target).abs() < 1e-4 && !s.animating && (s.pos - t).abs() < 1e-4 {
            return None;
        }
        s.target = t;
        if (t - s.pos).abs() > 1e-4 {
            s.dir = (t - s.pos).signum();
        }
        if from_user {
            s.np.last_input = Instant::now();
            s.perf.user_moves += 1;
            if s.perf.lat_start.is_none() && s.bench.is_some() {
                s.perf.lat_start = Some((Instant::now(), s.pos));
            }
            if s.synth == 0 {
                s.select_pending = true;
                unsafe { KillTimer(s.hwnd, TIMER_SELECT) };
            }
        }
        if !s.animating {
            s.animating = true;
            let now = Instant::now();
            s.last_tick = now.checked_sub(FRAME).unwrap_or(now);
            s.perf.anim_start = Some(now);
        }
        Some(s.hwnd)
    })
    .flatten();
    if let Some(h) = h {
        kick(h, true);
    }
}

fn current() -> Option<usize> {
    with(|s| (!s.flow.is_empty()).then(|| s.target.round() as usize)).flatten()
}

fn play(i: usize) {
    let Some((g, synth)) = with(|s| s.flow.get(i).map(|a| (a.g, s.synth > 0))).flatten() else {
        return;
    };
    if synth {
        return;
    }
    let key = with(|s| s.cat.as_ref().and_then(|c| c.albums.get(g as usize)).map(|a| a.key.clone())).flatten();
    let Some(key) = key else { return };
    let ids = app::with(|a| a.db.album_tracks(&key).unwrap_or_default()).unwrap_or_default();
    app::play_ids(&ids, 0);
    // Started from the flow: put the album on stage.
    if !ids.is_empty() {
        with(|s| np::enter(s, g));
        kick(hwnd(), true);
    }
}

/// Put the playing album on stage (button / `N`), centring it first.
fn np_enter_playing() {
    let r = with(|s| {
        let id = app::with(|a| a.cur_id).flatten()?;
        let g = *s.cat.as_ref()?.of_track.get(&id)?;
        np::enter(s, g);
        Some(s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX))
    })
    .flatten();
    if let Some(f) = r {
        if let Some(f) = f {
            animate_to(f as f32, false);
        }
        kick(hwnd(), true);
    }
}

/// Leave the stage (user input) and redraw.
fn np_leave(h: HWND) {
    with(|s| np::leave(s, true));
    kick(h, true);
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
        let of_track = pairs
            .into_iter()
            .filter_map(|(id, k)| index.get(k.as_str()).map(|&g| (id, g)))
            .collect();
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
            let Some(cat) = s.cat.as_ref() else {
                return false;
            };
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
                        flow.push(FlowAlbum {
                            g,
                            album: e.album.clone(),
                            artist: e.artist.clone(),
                            first_track: e.first_track,
                            first_row: row,
                        });
                    }
                }
            });
            let centre = keep
                .and_then(|g| flow_of.get(g as usize).copied())
                .filter(|&f| f != u32::MAX)
                .unwrap_or(0) as f32;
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
    kick(hwnd(), false);
}

/// Follow view changes and the song-list selection (on `WM_FLOW_SYNC`).
fn sync_now() {
    let h = hwnd();
    if h.is_null() || !shown() || with(|s| s.synth > 0).unwrap_or(true) {
        return;
    }
    let Some(fp) = app::with(|a| fingerprint(a)) else {
        return;
    };
    if with(|s| s.fp != fp).unwrap_or(false) {
        rebuild(fp);
    }
    let songs = ui(|u| u.songs);
    let row = list::selected(songs);
    if with(|s| s.list_row == row || s.select_pending).unwrap_or(true) {
        return;
    }
    with(|s| s.list_row = row);
    let Some(row) = row else { return };
    let Some(id) = app::with(|a| a.ids.get(row).copied()).flatten() else {
        return;
    };
    let f = with(|s| {
        let g = *s.cat.as_ref()?.of_track.get(&id)?;
        s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX)
    })
    .flatten();
    if let Some(f) = f {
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
    let push = with(|s| {
        if !s.select_pending || s.drag.is_some() || s.animating {
            return None;
        }
        s.select_pending = false;
        let row = s.flow.get(s.target.round() as usize)?.first_row;
        s.list_row = Some(row);
        Some((row, s.bench.is_some()))
    })
    .flatten();
    if let Some((row, bench)) = push {
        let songs = ui(|u| u.songs);
        let t = Instant::now();
        list::select_rows(songs, &[row]);
        if bench {
            unsafe { UpdateWindow(songs) };
            with(|s| s.perf.select_ms.push(t.elapsed().as_secs_f32() * 1000.0));
        }
    }
}

fn bench_tick(h: HWND) {
    let Some((file, start, step)) = with(|s| s.bench.clone()).flatten() else {
        return;
    };
    let n = with(|s| s.flow.len()).unwrap_or(0);
    if n == 0 {
        return;
    }
    let el = start.elapsed().as_secs_f32();
    if el > 20.0 {
        // Then 8 s idle: count the frames drawn meanwhile (should be none).
        match with(|s| s.perf.idle_mark).flatten() {
            None => {
                let summary = perf_summary(el);
                let _ = std::fs::write(&file, format!("{summary}\n"));
                with(|s| s.perf.idle_mark = Some((s.perf.frames_total, Instant::now())));
            }
            Some((f0, t0)) if t0.elapsed() >= Duration::from_secs(8) => {
                let f = with(|s| s.perf.frames_total).unwrap_or(0) - f0;
                if let Ok(mut fh) = std::fs::OpenOptions::new().append(true).open(&file) {
                    use std::io::Write;
                    let _ = writeln!(fh, "frames drawn during {:.1} s idle after the bench: {f}", t0.elapsed().as_secs_f32());
                }
                with(|s| s.bench = None);
                unsafe { KillTimer(h, TIMER_BENCH) };
            }
            Some(_) => {}
        }
        return;
    }
    // Simulated device loss once, mid-run (exercises recovery).
    if step == 15 && std::env::var_os("LIME_FLOW_BENCH_NOLOSS").is_none() {
        with(lose);
    }
    // Alternate: single steps, short hops, long jumps across the library.
    let cur = with(|s| s.target).unwrap_or(0.0);
    with(|s| s.perf.ticks += 1);
    let pattern = [1.0f32, 1.0, 1.0, -1.0, 6.0, -3.0, 40.0, 250.0, -1200.0, 2.0, 1.0, 900.0];
    let d = pattern[step as usize % pattern.len()];
    let t = (cur + d).rem_euclid(n as f32);
    with(|s| {
        if let Some(b) = s.bench.as_mut() {
            b.2 += 1;
        }
    });
    animate_to(t.round(), true);
}

// ---------------------------------------------------------------- input ---

fn client_view(h: HWND) -> View {
    let mut cr: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    view(cr.right.max(1), cr.bottom.max(1))
}

fn slider_to(h: HWND, x: i32, grab: f32) {
    let v = client_view(h);
    let n = with(|s| s.flow.len()).unwrap_or(0);
    if n < 2 {
        return;
    }
    let (_, tw) = thumb_geom(&v, n, 0.0);
    let track = (v.slider.right - v.slider.left) as f32 - tw;
    let f = ((x as f32 - grab - v.slider.left as f32) / track.max(1.0)).clamp(0.0, 1.0);
    animate_to((f * (n - 1) as f32).round(), true);
}

unsafe extern "system" fn flow_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !win::ui_ready() {
        return DefWindowProcW(h, msg, wp, lp);
    }
    let pt = || ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // The swap chain keeps its content; just make sure a frame comes.
            // Black until the device is there (it is made in the background).
            if with(|s| s.gpu.is_none()).unwrap_or(true) {
                let mut ps: PAINTSTRUCT = zeroed();
                let dc = BeginPaint(h, &mut ps);
                FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH) as HBRUSH);
                EndPaint(h, &ps);
            } else {
                ValidateRect(h, null());
            }
            kick(h, false);
            0
        }
        WM_FLOW_FRAME => {
            pump().arrived();
            // Software rasterizer: steady Now Playing on every other vblank.
            let throttle = with(|s| {
                s.gpu.as_ref().is_some_and(|g| g.warp)
                    && np::steady(s)
                    && !s.animating
                    && !s.dirty
                    && s.last_present.is_some_and(|t| t.elapsed() < Duration::from_millis(20))
            })
            .unwrap_or(false);
            if throttle {
                return 0;
            }
            let need = with(|s| {
                let need = s.dirty || s.animating || s.more || !s.pending.is_empty() || s.gpu.is_none() || np_live(s);
                if !need {
                    pump_set(s, false);
                }
                need
            })
            .unwrap_or(false);
            if need {
                frame(h);
            }
            0
        }
        WM_SIZE => {
            kick(h, true);
            0
        }
        WM_SHOWWINDOW => {
            if wp == 0 && lp == 0 {
                // Hidden (not just the parent minimizing): give the cover
                // textures back.
                with(|s| {
                    s.tex.clear();
                    s.pending.clear();
                    s.requested.clear();
                    s.req_key = (false, i32::MIN);
                    np::leave(s, false);
                    s.np.t = 0.0;
                    s.np.theatre = false;
                    pump_set(s, false);
                });
                win::set_albumflow_theatre(0.0);
            } else {
                PostMessageW(h, WM_FLOW_SYNC, 0, 0);
                kick(h, false);
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_APP_ART => {
            MAIL.posted.store(false, Ordering::Release);
            kick(h, false);
            0
        }
        WM_FLOW_SYNC => {
            SYNC_POSTED.with(|c| c.set(false));
            let t = Instant::now();
            sync_now();
            with(|s| {
                if s.bench.is_some() {
                    s.perf.sync_us.push(t.elapsed().as_secs_f32() * 1e6);
                }
            });
            0
        }
        WM_TIMER => {
            match wp {
                TIMER_SELECT => {
                    KillTimer(h, TIMER_SELECT);
                    push_select();
                }
                TIMER_BENCH => bench_tick(h),
                TIMER_NP => {
                    if shown() {
                        let (redraw, centre) = with(np::tick).unwrap_or((false, None));
                        if let Some(c) = centre {
                            with(|s| {
                                s.pos = c as f32;
                                s.target = c as f32;
                                s.animating = false;
                            });
                        }
                        if redraw {
                            kick(h, false);
                        }
                    }
                }
                TIMER_CLICK => {
                    KillTimer(h, TIMER_CLICK);
                    with(np::cycle_style);
                    kick(h, true);
                }
                _ => {}
            }
            0
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            if np_on() {
                // The first notch only brings the flow back.
                with(|s| s.wheel_rest = 0);
                np_leave(h);
                return 0;
            }
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            let delta = if msg == WM_MOUSEWHEEL { -delta } else { delta };
            let steps = with(|s| {
                s.wheel_rest += delta;
                let st = s.wheel_rest / 120;
                s.wheel_rest -= st * 120;
                st
            })
            .unwrap_or(0);
            if steps != 0 {
                let t = with(|s| s.target).unwrap_or(0.0);
                animate_to(t + steps as f32, true);
            }
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetFocus(h);
            let (x, y) = pt();
            let (fx, fy) = (x as f32, y as f32);
            let inside = |r: [f32; 4]| fx >= r[0] && fx < r[2] && fy >= r[1] && fy < r[3];
            with(|s| s.np.last_input = Instant::now());
            let btn = with(|s| s.np.hit_btns.iter().find(|b| inside(b.1)).map(|b| b.0)).flatten();
            if let Some(b) = btn {
                match b {
                    np::Btn::Np if np_on() => np_leave(h),
                    np::Btn::Np => np_enter_playing(),
                    np::Btn::Theatre => {
                        with(np::toggle_theatre);
                        kick(h, true);
                    }
                }
                return 0;
            }
            if np_on() {
                let (cover, disc, line) = with(|s| (s.np.hit_cover, s.np.hit_disc, s.np.hit_line)).unwrap_or_default();
                let on_disc = (fx - disc[0]).hypot(fy - disc[1]) < disc[2];
                if line[2] > line[0] && inside(line) {
                    app::seek_fraction(((fx - line[0]) / (line[2] - line[0])) as f64);
                } else if on_disc {
                    app::play_pause();
                } else if inside(cover) {
                    np_leave(h);
                } else if msg == WM_LBUTTONDBLCLK {
                    KillTimer(h, TIMER_CLICK);
                    with(np::toggle_theatre);
                    kick(h, true);
                } else {
                    SetTimer(h, TIMER_CLICK, GetDoubleClickTime(), None);
                }
                return 0;
            }
            let v = client_view(h);
            let sr = v.slider;
            let n = with(|s| s.flow.len()).unwrap_or(0);
            if y >= sr.top - px(4.0) && y < sr.bottom + px(4.0) && x >= sr.left && x < sr.right && n > 1 {
                let pos = with(|s| s.pos).unwrap_or(0.0);
                let (tx, tw) = thumb_geom(&v, n, pos);
                let grab = if (x as f32) >= tx && (x as f32) < tx + tw { x as f32 - tx } else { tw / 2.0 };
                with(|s| s.drag = Some(grab));
                SetCapture(h);
                slider_to(h, x, grab);
                kick(h, true);
                return 0;
            }
            let hit = with(|s| {
                s.hits
                    .iter()
                    .rev()
                    .find(|r| (x as f32) >= r.x0 && (x as f32) < r.x1 && (y as f32) >= r.y0 && (y as f32) < r.y1)
                    .map(|r| r.idx)
            })
            .flatten();
            if let Some(i) = hit {
                if msg == WM_LBUTTONDBLCLK && current() == Some(i) {
                    play(i);
                } else {
                    animate_to(i as f32, true);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            if let Some(grab) = with(|s| s.drag).flatten() {
                slider_to(h, pt().0, grab);
            }
            let (x, y) = pt();
            let (fx, fy) = (x as f32, y as f32);
            let changed = with(|s| {
                let hot = s.np.hit_btns.iter().find(|b| fx >= b.1[0] && fx < b.1[2] && fy >= b.1[1] && fy < b.1[3]).map(|b| b.0);
                let changed = hot != s.np.hover;
                s.np.hover = hot;
                changed
            })
            .unwrap_or(false);
            if changed {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
                kick(h, true);
            }
            0
        }
        WM_MOUSELEAVE => {
            if with(|s| s.np.hover.take().is_some()).unwrap_or(false) {
                kick(h, true);
            }
            0
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            if with(|s| s.drag.take().is_some()).unwrap_or(false) {
                if msg == WM_LBUTTONUP {
                    ReleaseCapture();
                }
                let settle = with(|s| {
                    s.select_pending = s.synth == 0;
                    s.select_pending && !s.animating
                })
                .unwrap_or(false);
                if settle {
                    SetTimer(h, TIMER_SELECT, SELECT_MS, None);
                }
                kick(h, true);
            }
            0
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            kick(h, true);
            0
        }
        WM_GETDLGCODE => (DLGC_WANTARROWS | DLGC_WANTCHARS) as LRESULT,
        WM_KEYDOWN => {
            with(|s| s.np.last_input = Instant::now());
            let vk = wp as u16;
            if np_on() {
                match vk {
                    VK_ESCAPE | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END => np_leave(h),
                    0x56 /* V */ => {
                        with(np::cycle_style);
                        kick(h, true);
                    }
                    0x54 /* T */ => {
                        with(np::toggle_theatre);
                        kick(h, true);
                    }
                    0x4E /* N */ => np_leave(h),
                    VK_SPACE => app::play_pause(),
                    VK_TAB => {
                        SetFocus(ui(|u| u.songs));
                    }
                    _ => return DefWindowProcW(h, msg, wp, lp),
                }
                return 0;
            }
            if vk == 0x4E {
                np_enter_playing();
                return 0;
            }
            let t = with(|s| s.target).unwrap_or(0.0);
            let n = with(|s| s.flow.len()).unwrap_or(0) as f32;
            match wp as u16 {
                VK_LEFT | VK_UP => animate_to(t - 1.0, true),
                VK_RIGHT | VK_DOWN => animate_to(t + 1.0, true),
                VK_PRIOR => animate_to(t - 10.0, true),
                VK_NEXT => animate_to(t + 10.0, true),
                VK_HOME => animate_to(0.0, true),
                VK_END => animate_to(n - 1.0, true),
                VK_RETURN => {
                    if let Some(i) = current() {
                        play(i);
                    }
                }
                VK_SPACE => app::play_pause(),
                VK_TAB => {
                    SetFocus(ui(|u| u.songs));
                }
                _ => return DefWindowProcW(h, msg, wp, lp),
            }
            0
        }
        WM_DESTROY => {
            KillTimer(h, TIMER_SELECT);
            KillTimer(h, TIMER_BENCH);
            KillTimer(h, TIMER_NP);
            KillTimer(h, TIMER_CLICK);
            let l = with(|s| {
                s.gpu = None;
                s.tex.clear();
                s.placeholder = None;
                s.caption = None;
                s.track = None;
                s.thumbs.clear();
                s.np.lose();
                s.loader.take()
            })
            .flatten();
            pump().quit();
            *UPQ.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *UPLOADER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            drop(l);
            HWND_.with(|c| c.set(0));
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(n: usize, pos: f32, target: f32, dir: f32) -> St {
        St {
            flow: (0..n)
                .map(|i| FlowAlbum { g: i as u32, album: String::new(), artist: String::new(), first_track: i as i64, first_row: i })
                .collect(),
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
    fn wanted_stays_in_range() {
        let (w, _) = wanted(&st(5, 0.0, 0.0, -1.0), 20);
        let mut v = w.clone();
        v.sort();
        assert_eq!(v, vec![0, 1, 2, 3, 4]);
        assert!(wanted(&st(0, 0.0, 0.0, 1.0), 20).0.is_empty());
    }
}