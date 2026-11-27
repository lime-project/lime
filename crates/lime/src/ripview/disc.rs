//! The hero disc of the CD import view: a Direct3D child window (shared
//! [`crate::gpu`] device, vblank pump, the iridescent disc shader with the
//! album art printed on the label).
//!
//! The disc never stops turning while it is in the tray: it idles slowly
//! and spins fast while ripping, with nothing drawn over it (problem spots
//! belong in the track list and the log). Once a finished rip's disc has
//! spun down, the outcome badge (the notification check, or a warning /
//! error mark) sits at its lower right. Inserting slides the disc in;
//! ejecting spins it down and slides it out with a glint. With no disc an
//! empty tray (well, spindle and parked head) is shown.

use super::model;
use crate::gpu::{self, pump::Pump, Cmd, Pass, Shown, Tex, Vtx};
use crate::win::{px, w};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LimeRipDisc";
const WM_DISC_FRAME: u32 = WM_APP + 0x58;

static PUMP: Pump = Pump::new();

/// Art for the label: key, width, height, BGRA.
pub type Art = (u64, u32, u32, Arc<Vec<u8>>);

/// What the view wants shown (read every frame).
#[derive(Clone, Default)]
pub struct Scene {
    /// A disc is in the tray.
    pub present: bool,
    pub art: Option<Art>,
    /// Reading the TOC / looking up: a livelier idle.
    pub busy: bool,
    /// Rip progress, when ripping (or just finished).
    pub live: Option<Arc<std::sync::Mutex<model::Live>>>,
    pub ripping: bool,
    /// Track starts as fractions of the ripped extent (progress ring ticks).
    pub ticks: Vec<f32>,
    /// Bumped to trigger a glint (finish).
    pub glint: u32,
    /// Finished rip outcome (0 good, 1 problems, 2 failed): a status
    /// badge once the disc has spun down.
    pub outcome: Option<u8>,
}

struct St {
    hwnd: HWND,
    gpu: Option<gpu::Gpu>,
    failed: Option<Instant>,
    art: Option<(u64, Rc<Tex>)>,
    placeholder: Option<Rc<Tex>>,
    t0: Instant,
    last: Instant,
    spin: f32,
    /// Turns per second (eased).
    rate: f32,
    /// 0 = out of the tray, 1 = in.
    slide: f32,
    /// Ejecting: spin down, then slide out.
    eject_t: Option<f32>,
    shown_present: bool,
    glint_seen: u32,
    glint_t: f32,
    /// Outcome badge opacity (eased).
    badge: f32,
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
    occluded: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn register() {
    let n: &'static [u16] = Box::leak(w(CLASS).into_boxed_slice());
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc_),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()) },
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: n.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
}

pub fn create(parent: HWND) -> HWND {
    let c = w(CLASS);
    let h = unsafe { CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | WS_VISIBLE, 0, 0, 10, 10, parent, 920 as HMENU, null_mut(), null()) };
    gpu::warm_up();
    let now = Instant::now();
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            hwnd: h,
            gpu: None,
            failed: None,
            art: None,
            placeholder: None,
            t0: now,
            last: now,
            spin: 0.0,
            rate: 0.0,
            slide: 0.0,
            eject_t: None,
            shown_present: false,
            glint_seen: 0,
            glint_t: 9.0,
            badge: 0.0,
            verts: Vec::new(),
            cmds: Vec::new(),
            occluded: false,
        })
    });
    PUMP.start("lime-ripdisc-pump", h as isize, WM_DISC_FRAME);
    h
}

pub fn shutdown() {
    with(|s| {
        s.gpu = None;
        s.art = None;
        s.placeholder = None;
    });
    PUMP.quit();
}

/// Something changed (disc in/out, art, rip started): keep frames coming.
pub fn kick() {
    with(|s| {
        let visible = unsafe { IsWindowVisible(s.hwnd) != 0 };
        PUMP.set(visible, || s.gpu.as_ref().and_then(|g| g.output()));
    });
}

fn lose(s: &mut St) {
    s.gpu = None;
    s.art = None;
    s.placeholder = None;
}

fn ensure_gpu(s: &mut St, w: i32, h: i32) -> bool {
    if s.gpu.is_none() {
        if s.failed.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return false;
        }
        match gpu::Gpu::new(s.hwnd as isize, w as u32, h as u32) {
            Ok(g) => {
                s.gpu = Some(g);
                s.failed = None;
            }
            Err(gpu::Error::Pending) => return false,
            Err(e) => {
                eprintln!("ripview: no Direct3D device: {}", e.text());
                s.failed = Some(Instant::now());
                return false;
            }
        }
    }
    if let Err(e) = s.gpu.as_mut().expect("gpu").resize(w as u32, h as u32) {
        if matches!(e, gpu::Error::Lost) {
            lose(s);
        }
        return false;
    }
    if s.placeholder.is_none() {
        if let Some((n, bytes)) = unsafe { crate::albumflow::make_placeholder() } {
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

// ------------------------------------------------------------ geometry --

struct Gb {
    w: f32,
    h: f32,
    verts: Vec<Vtx>,
    cmds: Vec<Cmd>,
}

impl Gb {
    fn vtx(&self, x: f32, y: f32, uv: [f32; 2], aux: [f32; 2], c: [f32; 4], e: [f32; 4]) -> Vtx {
        Vtx { p: [2.0 * x / self.w - 1.0, 1.0 - 2.0 * y / self.h, 0.0, 1.0], uv, aux, c, e }
    }

    fn push(&mut self, pass: Pass, srv: Option<&Tex>, first: usize) {
        let count = (self.verts.len() - first) as u32;
        if count == 0 {
            return;
        }
        let srv = srv.map(|t| t.srv());
        if let Some(last) = self.cmds.last_mut() {
            if last.pass == pass && last.first + last.count == first as u32 && last.srv.as_ref().map(|s| s.as_raw()) == srv.as_ref().map(|s| s.as_raw()) {
                last.count += count;
                return;
            }
        }
        self.cmds.push(Cmd { pass, srv, first: first as u32, count, factor: [0.0; 4] });
    }

    #[allow(clippy::too_many_arguments)]
    fn quad(&mut self, pass: Pass, srv: Option<&Tex>, [x0, y0, x1, y1]: [f32; 4], [u0, v0, u1, v1]: [f32; 4], aux: [f32; 2], c: [[f32; 4]; 2], e: [f32; 4]) {
        let first = self.verts.len();
        let v = [
            self.vtx(x0, y0, [u0, v0], aux, c[0], e),
            self.vtx(x1, y0, [u1, v0], aux, c[0], e),
            self.vtx(x1, y1, [u1, v1], aux, c[1], e),
            self.vtx(x0, y1, [u0, v1], aux, c[1], e),
        ];
        self.verts.extend_from_slice(&[v[0], v[1], v[2], v[0], v[2], v[3]]);
        self.push(pass, srv, first);
    }

    fn solid(&mut self, r: [f32; 4], top: [f32; 4], bot: [f32; 4]) {
        self.quad(Pass::Solid, None, r, [0.0; 4], [0.0; 2], [top, bot], [0.0; 4]);
    }

    /// Rounded box / circle / ring by signed distance (premultiplied).
    #[allow(clippy::too_many_arguments)]
    fn shape(&mut self, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32, soft: f32, ring: f32, c: [f32; 4]) {
        let m = soft * 2.0 + 1.0;
        let (x0, y0, x1, y1) = (cx - hw - m, cy - hh - m, cx + hw + m, cy + hh + m);
        self.quad(Pass::Shape, None, [x0, y0, x1, y1], [x0 - cx, y0 - cy, x1 - cx, y1 - cy], [hw, hh], [c, c], [radius, soft, ring, 0.0]);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, soft: f32, c: [f32; 4]) {
        self.shape(cx, cy, r, r, r, soft, 0.0, c);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, soft: f32, c: [f32; 4]) {
        self.shape(cx, cy, r, r, r, soft, width, c);
    }

    fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), wd: f32, c: [f32; 4]) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let n = (dx * dx + dy * dy).sqrt().max(1e-3);
        let (nx, ny) = (-dy / n * wd / 2.0, dx / n * wd / 2.0);
        let first = self.verts.len();
        let p = [(x0 + nx, y0 + ny), (x1 + nx, y1 + ny), (x1 - nx, y1 - ny), (x0 - nx, y0 - ny)];
        let v: [Vtx; 4] = std::array::from_fn(|k| self.vtx(p[k].0, p[k].1, [0.0; 2], [0.0; 2], c, [0.0; 4]));
        self.verts.extend_from_slice(&[v[0], v[1], v[2], v[0], v[2], v[3]]);
        self.push(Pass::Solid, None, first);
    }
}

fn rgba(c: [f32; 3], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], a]
}

fn ease(cur: f32, target: f32, dt: f32, tau: f32) -> f32 {
    cur + (target - cur) * (1.0 - (-dt / tau.max(1e-3)).exp())
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

// ---------------------------------------------------------------- frame --

fn frame(h: HWND) {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    let (cw, ch) = (cr.right, cr.bottom);
    let visible = unsafe { IsWindowVisible(h) != 0 && IsIconic(GetAncestor(h, GA_ROOT)) == 0 };
    let scene = super::scene();
    let now = Instant::now();
    with(|s| {
        let dt = (now - s.last).as_secs_f32().min(0.1);
        s.last = now;
        let tm = (now - s.t0).as_secs_f32();
        if !visible || cw < 8 || ch < 8 || !ensure_gpu(s, cw, ch) {
            let retry = visible && s.gpu.is_none() && s.failed.is_none();
            PUMP.set(retry, || None);
            if s.gpu.is_none() && visible {
                unsafe { InvalidateRect(h, null(), 0) };
            }
            return;
        }
        // Art texture.
        if let Some((key, aw, ah, bytes)) = &scene.art {
            if s.art.as_ref().map(|a| a.0) != Some(*key) {
                match s.gpu.as_ref().expect("gpu").uploader().cover(*aw, *ah, bytes) {
                    Ok(t) => s.art = Some((*key, Rc::new(t))),
                    Err(gpu::Error::Lost) => {
                        lose(s);
                        return;
                    }
                    Err(_) => {}
                }
            }
        } else if s.slide < 0.01 {
            s.art = None;
        }
        // Live progress snapshot.
        let snap = scene.live.as_ref().map(|l| l.lock().unwrap_or_else(|e| e.into_inner()).clone());
        // Tray / eject animation.
        if scene.present && !s.shown_present {
            s.shown_present = true;
            s.eject_t = None;
            if s.slide < 0.01 {
                s.spin = tm * 0.7;
            }
        } else if !scene.present && s.shown_present {
            s.shown_present = false;
            s.eject_t = Some(0.0);
            s.glint_t = 0.0;
        }
        if scene.glint != s.glint_seen {
            s.glint_seen = scene.glint;
            s.glint_t = 0.0;
        }
        s.glint_t += dt;
        let target_rate = if let Some(t) = s.eject_t.as_mut() {
            *t += dt;
            0.0
        } else if !scene.present {
            0.0
        } else if scene.ripping {
            let sp = snap.as_ref().map_or(0.0, |l| l.speed_x);
            2.2 + sp.min(48.0) * 0.03
        } else if scene.busy {
            0.55
        } else {
            0.16
        };
        s.rate = ease(s.rate, target_rate, dt, if target_rate < s.rate { 0.55 } else { 0.9 });
        s.spin = (s.spin + s.rate * dt * std::f32::consts::TAU) % (std::f32::consts::TAU * 1000.0);
        let slide_target = match s.eject_t {
            Some(t) if t > 0.9 || s.rate < 0.03 => 0.0,
            Some(_) => 1.0,
            None if scene.present => 1.0,
            None => 0.0,
        };
        s.slide = ease(s.slide, slide_target, dt, if slide_target > s.slide { 0.22 } else { 0.16 });
        if s.slide < 0.002 && slide_target == 0.0 {
            s.slide = 0.0;
            s.eject_t = None;
        }
        // Outcome badge: once the finished disc has spun down.
        let badge_target = if scene.outcome.is_some() && !scene.ripping && s.eject_t.is_none() && s.rate < 0.4 { 1.0 } else { 0.0 };
        s.badge = ease(s.badge, badge_target, dt, 0.18);

        let sk = crate::skin::cur();
        let acc = gpu::util::accent();
        let (wf, hf) = (cw as f32, ch as f32);
        let mut gb = Gb { w: wf, h: hf, verts: std::mem::take(&mut s.verts), cmds: std::mem::take(&mut s.cmds) };
        gb.verts.clear();
        gb.cmds.clear();
        // Background: the view's colour, a soft stage light.
        let bg = gpu::util::color(sk.list_bg);
        gb.solid([0.0, 0.0, wf, hf], bg, bg);
        let k = px(1.0) as f32;
        let r = (wf.min(hf) / 2.0 - 16.0 * k).max(10.0);
        let (cx, cy) = (wf / 2.0, hf / 2.0);
        // (No stage light on flat skins; the disc itself stays realistic.)
        if !sk.flat {
            gb.circle(cx, cy, r * 1.05, r * 0.45, rgba(acc, 0.05 + 0.04 * scene.ripping as u8 as f32));
        }
        // The tray well and spindle (visible when the disc is out).
        gb.circle(cx, cy + 2.0 * k, r + 3.0 * k, 6.0 * k, [0.0, 0.0, 0.0, 0.55]);
        gb.circle(cx, cy, r + 2.0 * k, 1.0, [0.035, 0.04, 0.045, 1.0]);
        gb.ring(cx, cy, r + 2.0 * k, 1.2 * k, 1.0, [0.16, 0.17, 0.18, 0.9]);
        gb.ring(cx, cy, r * 0.26, 1.0 * k, 1.0, [0.2, 0.21, 0.22, 0.7]);
        gb.circle(cx, cy, r * 0.075, 1.0, [0.1, 0.105, 0.11, 1.0]);
        gb.ring(cx, cy, r * 0.075, 1.4 * k, 1.0, [0.32, 0.33, 0.35, 0.9]);
        // Empty tray: a dashed guide circle breathing slowly.
        if s.slide < 0.98 {
            let a = (1.0 - s.slide) * (0.18 + 0.08 * (tm * 1.6).sin());
            for i in 0..48 {
                let t0 = i as f32 / 48.0 * std::f32::consts::TAU + tm * 0.08;
                let t1 = t0 + std::f32::consts::TAU / 48.0 * 0.55;
                let rr = r * 0.83;
                gb.line((cx + rr * t0.cos(), cy + rr * t0.sin()), (cx + rr * t1.cos(), cy + rr * t1.sin()), 1.4 * k, rgba(acc, a));
            }
        }
        // The disc.
        let slide = smooth(s.slide);
        let dcx = cx - (1.0 - slide) * (r * 2.0 + 24.0 * k);
        if slide > 0.002 {
            let tex = s.art.as_ref().map(|a| a.1.clone()).or_else(|| s.placeholder.clone());
            if let Some(tex) = tex {
                // Shadow.
                gb.circle(dcx + 3.0 * k, cy + 6.0 * k, r, 10.0 * k, [0.0, 0.0, 0.0, 0.5 * slide]);
                let m = r + 14.0 * k;
                let kk = m / r;
                // No progress ring (c[2] = 1): the LCD shows the progress.
                let c = [0.0, 0.0, 1.0, slide.max(0.0)];
                gb.quad(Pass::Disc, Some(&tex), [dcx - m, cy - m, dcx + m, cy + m], [-kk, -kk, kk, kk], [0.0; 2], [c, c], [0.0; 4]);
            }
        }
        // Outcome badge at the disc's lower right (the toast's check badge
        // geometry, [`super::ui::result_strokes`]).
        if let Some(level) = scene.outcome.filter(|_| s.badge > 0.01) {
            let a = s.badge * smooth((s.slide - 0.6) / 0.4);
            let d = 30.0 * k;
            let (bx, by) = (dcx + r * 0.70 - d / 2.0, cy + r * 0.70 - d / 2.0);
            let (top, bot, ink) = super::ui::result_colors(level);
            let (top, bot, ink) = (gpu::util::color(top), gpu::util::color(bot), gpu::util::color(ink));
            let half = d / 2.0;
            gb.circle(bx + half, by + half + 1.5 * k, half + 2.5 * k, 3.0 * k, [0.0, 0.0, 0.0, 0.6 * a]);
            gb.circle(bx + half, by + half, half, 1.0, rgba([bot[0], bot[1], bot[2]], a));
            gb.circle(bx + half, by + half - half * 0.18, half * 0.80, half * 0.5, rgba([top[0], top[1], top[2]], 0.9 * a));
            let sc = d / 26.0;
            let wd = super::ui::RESULT_STROKE * sc * if level == 1 { 2.8 / 2.6 } else { 1.0 };
            let ink = rgba([ink[0], ink[1], ink[2]], a);
            for &(x0, y0, x1, y1) in super::ui::result_strokes(level) {
                if x0 == x1 && y0 == y1 {
                    gb.circle(bx + x0 * sc, by + y0 * sc, wd * 0.6, 1.0, ink);
                } else {
                    gb.line((bx + x0 * sc, by + y0 * sc), (bx + x1 * sc, by + y1 * sc), wd, ink);
                }
            }
        }        // Glint (finish / eject): a flash sweeping across.
        if s.glint_t < 0.9 && s.slide > 0.05 {
            let g = 1.0 - s.glint_t / 0.9;
            let x = dcx - r + s.glint_t / 0.9 * r * 2.0;
            gb.shape(x, cy - r * 0.15, r * 0.06, r * 0.75, r * 0.06, r * 0.25, 0.0, [1.0, 1.0, 1.0, 0.22 * g * g * slide]);
            gb.circle(dcx, cy, r, r * 0.4, [1.0, 1.0, 1.0, 0.05 * g]);
        }
        // Shader constants.
        let mut c = gpu::VizConsts::default();
        let (prog, ticks) = match &snap {
            Some(l) => (l.progress(), scene.ticks.clone()),
            None => (0.0, Vec::new()),
        };
        let sheen = if s.glint_t < 0.9 { -0.75 + s.glint_t / 0.9 * std::f32::consts::TAU } else { -0.75 + 0.12 * (tm * 0.11).sin() };
        c.v[0] = [tm % 3600.0, 0.0, 0.0, 0.0];
        c.v[3] = [acc[0], acc[1], acc[2], 0.0];
        c.v[4] = [acc[0], acc[1], acc[2], 0.0];
        c.d[0] = [dcx, cy, r, s.spin];
        c.d[1] = [prog, ticks.len().min(32) as f32, sheen, -1.0e6];
        c.d[2] = [0.0, 0.0, 0.0, 0.5 + 0.5 * (tm * 2.2).sin()];
        [c.d[3], c.d[4]] = gpu::util::viz_colors();
        c.d[4][3] = model::LABEL_R;
        c.d[3][3] = s.rate * std::f32::consts::TAU; // disc: motion blur
        let mut data = [0.0f32; gpu::VIZ_DATA];
        for (i, t) in ticks.iter().take(32).enumerate() {
            data[256 + i] = *t;
        }
        let g = s.gpu.as_mut().expect("gpu");
        g.set_viz(&c, &data);
        g.use_msaa = !g.warp;
        let consts = gpu::Consts { g0: [wf, hf, 1.0e9, 0.0], g1: [0.0, 1.0e9, 1.0, 1.0], g2: [0.0; 4], g3: [0.0; 4] };
        let res = g.render(&gb.verts, &gb.cmds, &consts);
        s.verts = gb.verts;
        s.cmds = gb.cmds;
        match res {
            Ok(Shown::Occluded) => s.occluded = true,
            Ok(_) => s.occluded = false,
            Err(gpu::Error::Lost) => lose(s),
            Err(e) => eprintln!("ripview: draw failed: {}", e.text()),
        }
        let animating = scene.present || s.slide > 0.0 || s.rate > 0.01 || s.glint_t < 0.9 || s.eject_t.is_some();
        // Empty tray: a slow breathing guide, a few frames a second suffice.
        let more = (animating || s.gpu.is_none()) && !s.occluded;
        PUMP.set(more, || s.gpu.as_ref().and_then(|g| g.output()));
        if !animating && !s.occluded {
            unsafe { SetTimer(h, 1, 120, None) };
        }
    });
}

/// GDI fallback (no Direct3D): a flat disc.
unsafe fn paint_fallback(h: HWND) {
    crate::win::buffered_paint(h, |dc, cr| {
        let sk = crate::skin::cur();
        crate::win::fill(dc, &cr, sk.list_bg);
        // The disc is an object, not chrome: exact fills on flat skins too.
        let g = crate::gfx::G::new(dc).exact();
        let r = (cr.right.min(cr.bottom) as f32 / 2.0 - px(16.0) as f32).max(4.0);
        let (cx, cy) = (cr.right as f32 / 2.0, cr.bottom as f32 / 2.0);
        let present = super::scene().present;
        if present {
            g.ellipse(cx - r, cy - r, r * 2.0, r * 2.0, crate::gfx::Fill::Vertical(crate::win::rgb(0x70, 0x74, 0x78), crate::win::rgb(0x30, 0x32, 0x34)), Some(crate::win::rgb(0x10, 0x10, 0x10)));
        }
        g.ellipse(cx - r * 0.2, cy - r * 0.2, r * 0.4, r * 0.4, crate::gfx::Fill::Solid(sk.list_bg), Some(sk.accent));
    });
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            if with(|s| s.gpu.is_none()).unwrap_or(true) {
                paint_fallback(h);
            } else {
                ValidateRect(h, null());
            }
            kick();
            0
        }
        WM_DISC_FRAME => {
            PUMP.arrived();
            frame(h);
            0
        }
        WM_TIMER => {
            KillTimer(h, wp);
            frame(h);
            0
        }
        WM_SIZE | WM_SHOWWINDOW => {
            kick();
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_LBUTTONDOWN | WM_RBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSEWHEEL => {
            // Clicks on the disc go to the view (it owns the commands).
            let parent = GetParent(h);
            let mut pt = POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 };
            if msg != WM_MOUSEWHEEL {
                MapWindowPoints(h, parent, &mut pt, 1);
                return SendMessageW(parent, msg, wp, ((pt.y as u16 as isize) << 16) | pt.x as u16 as isize);
            }
            SendMessageW(parent, msg, wp, lp)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
