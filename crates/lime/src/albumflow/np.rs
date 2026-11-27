//! Album Flow "Now Playing": the playing album takes the stage.
//!
//! Entering sweeps the other covers away (they fold flat, slide out toward
//! the edges and sink back, staggered from the centre out, their
//! reflections fading first), the album cover eases forward, and a disc
//! slides out of its sleeve to the right and spins — always: pausing only
//! slows it. The disc has a rainbow diffraction sheen, the album art printed
//! on its label, a clear centre ring and hole, and a glowing progress ring
//! with ticks at the album's track starts. Behind it all a shader
//! visualizer plays (Skyline bars, Halo ring, Aurora ribbons; click the
//! background to cycle), tinted with the cover's colour, reflected on the
//! glossy floor and pulsing with the beat. The caption shows the track,
//! artist — album and an LCD time row with the track's progress.
//!
//! Enter: playing an album from the flow, the [`Btn::Np`] button, `N`, or
//! leaving the playing album centred for a few seconds. Leave: wheel,
//! arrows, Esc, clicking the cover, the button. Double-click the
//! background (or `T`, or the button) for theatre: the strip grows over
//! the song list.
//!
//! Debug: `LIME_NP_DEMO=1` fakes playback of the centred album (no audio)
//! and enters at start-up (`=N`: the N-th album; `LIME_NP_DEMO_END=1`: near
//! the track's end, then the next album); `LIME_VIS_SYNTH=1` feeds a synthetic signal;
//! `LIME_NP_STYLE=0..2`, `LIME_NP_THEATRE=1`, `LIME_NP_SLOW=k` (animation
//! k× slower), `LIME_NP_BENCH=FILE` (frame times in Now Playing).

use super::*;
use crate::viz::Analyzer;
use lime_audio::SampleTap;

/// Length of the put-away timeline (s).
pub(super) const T_IN: f32 = 0.95;
/// Centred + idle this long while playing: enter by itself.
const IDLE_ENTER: Duration = Duration::from_secs(4);
pub(super) const STYLES: [&str; 3] = ["Skyline", "Halo", "Aurora"];
const BANDS: usize = 64;
/// Disc: radius and how far out of the sleeve (× cover size).
const DISC_R: f32 = 0.46;
const DISC_OUT: f32 = 0.86;
/// Spin (rev/s) while playing / paused.
const SPIN_PLAY: f32 = 0.42;
const SPIN_PAUSE: f32 = 0.07;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Btn {
    /// Enter / leave Now Playing.
    Np,
    Theatre,
}

pub(super) struct NpAlbum {
    /// Catalogue album.
    pub g: u32,
    /// Texture key (first track).
    pub key: i64,
    /// (track id, start s) in album order, and the album length (s).
    starts: Vec<(i64, f64)>,
    total: f64,
}

pub(super) struct Np {
    /// Wanted on (the timeline runs toward `T_IN`) or off (toward 0).
    pub on: bool,
    pub t: f32,
    pub album: Option<NpAlbum>,
    /// Album being cross-faded out, and the fade (1 = done).
    prev: Option<NpAlbum>,
    xfade: f32,
    pub style: usize,
    style_w: [f32; 3],
    pub theatre: bool,
    theatre_t: f32,
    spin: f32,
    spin_v: f32,
    an: Analyzer,
    tap: Option<Arc<SampleTap>>,
    synth: bool,
    bands: [f32; BANDS],
    wave: [f32; 128],
    /// Smoothed level (history head) and time since the last history step.
    gain: f32,
    hist_t: f32,
    ripples: [(f32, f32); 4],
    t0: Instant,
    last: Option<Instant>,
    pub last_input: Instant,
    pub idle_block: bool,
    /// Playing album last seen (album changes).
    seen_g: Option<u32>,
    stopped_since: Option<Instant>,
    pub occluded: bool,
    tint: [f32; 3],
    /// Smoothed track position (s) for the time row and ring.
    pos: f64,
    pub hover: Option<Btn>,
    toast: Option<(usize, Instant)>,
    pub slow: f32,
    pub demo: bool,
    demo_started: bool,
    /// Demo: the fake track ended, move on to the next album.
    demo_next: bool,
    /// Automatic gain: slow peak follower of the band levels, and the gain.
    agc: f32,
    agc_gain: f32,
    pub bench: Option<Bench>,
    // GPU overlays.
    cap: Option<Overlay>,
    cap_dib: Option<Dib>,
    times: [Option<Overlay>; 2],
    btns: HashMap<(Btn, bool, bool), Overlay>,
    btns_key: u64,
    toasts: HashMap<usize, Overlay>,
    /// Hit areas of the last frame (strip px).
    pub hit_cover: [f32; 4],
    pub hit_disc: [f32; 3],
    pub hit_line: [f32; 4],
    pub hit_btns: Vec<(Btn, [f32; 4])>,
}

impl Default for Np {
    fn default() -> Self {
        let env = |k: &str| std::env::var(k).ok();
        let style = env("LIME_NP_STYLE").and_then(|s| s.parse().ok()).unwrap_or(0usize) % 3;
        let mut style_w = [0.0; 3];
        style_w[style] = 1.0;
        Np {
            on: false,
            t: 0.0,
            album: None,
            prev: None,
            xfade: 1.0,
            style,
            style_w,
            theatre: env("LIME_NP_THEATRE").is_some(),
            theatre_t: 0.0,
            spin: 0.0,
            spin_v: SPIN_PLAY * std::f32::consts::TAU,
            an: Analyzer::new(),
            tap: None,
            synth: env("LIME_VIS_SYNTH").is_some(),
            bands: [0.0; BANDS],
            wave: [0.0; 128],
            gain: 0.0,
            hist_t: 0.0,
            ripples: [(9.0, 0.0); 4],
            t0: Instant::now(),
            last: None,
            last_input: Instant::now(),
            idle_block: false,
            seen_g: None,
            stopped_since: None,
            occluded: false,
            tint: crate::gpu::util::or_depth([-1.0; 3]),
            pos: 0.0,
            hover: None,
            toast: None,
            slow: env("LIME_NP_SLOW").and_then(|s| s.parse().ok()).unwrap_or(1.0f32).max(0.05),
            demo: env("LIME_NP_DEMO").is_some(),
            demo_started: false,
            demo_next: false,
            agc: 0.5,
            agc_gain: 1.0,
            bench: env("LIME_NP_BENCH").map(|file| Bench { file, ..Bench::default() }),
            cap: None,
            cap_dib: None,
            times: [None, None],
            btns: HashMap::new(),
            btns_key: 0,
            toasts: HashMap::new(),
            hit_cover: [0.0; 4],
            hit_disc: [0.0; 3],
            hit_line: [0.0; 4],
            hit_btns: Vec::new(),
        }
    }
}

impl Np {
    /// Anything of Now Playing on screen (or coming)?
    pub fn visible(&self) -> bool {
        self.on || self.t > 0.0 || self.theatre_t > 0.0
    }

    /// Fully on stage and nothing in transition (only the visualizer and
    /// the disc move).
    fn steady_(&self) -> bool {
        self.on && self.t >= T_IN && (self.theatre_t == 0.0 || self.theatre_t == 1.0) && self.xfade >= 1.0
    }

    /// Drop everything that lived on the GPU.
    pub fn lose(&mut self) {
        self.cap = None;
        self.times = [None, None];
        self.btns.clear();
        self.toasts.clear();
    }
}

// --------------------------------------------------------------- easing ---

fn phase(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}
fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}
fn in_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
    }
}
fn out3(x: f32) -> f32 {
    1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3)
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Timeline values of one frame.
pub(super) struct NpFrame {
    pub vis: bool,
    pub t: f32,
    /// Centre cover: flow pose → stage pose.
    pub c: f32,
    pub slide: f32,
    pub viz: f32,
    /// Caption: flow → now playing.
    pub cap: f32,
    /// Flow index of the album on stage.
    pub focus: Option<usize>,
}

pub(super) fn params(s: &St) -> NpFrame {
    let t = s.np.t;
    let focus = s.np.album.as_ref().and_then(|a| s.flow_of.get(a.g as usize).copied()).filter(|&f| f != u32::MAX).map(|f| f as usize);
    NpFrame {
        vis: t > 0.0 && s.np.album.is_some(),
        t,
        c: in_out(phase(t, 0.06, 0.62)),
        slide: out3(phase(t, 0.42, T_IN)),
        viz: smooth(phase(t, 0.18, 0.85)),
        cap: smooth(phase(t, 0.3, 0.7)),
        focus,
    }
}

/// Put-away progress (0 = in the flow, 1 = gone) of a side cover `d`
/// places from the centre: staggered from the centre out.
pub(super) fn steady(s: &St) -> bool {
    s.np.steady_()
}

pub(super) fn sweep(t: f32, d: f32) -> f32 {
    let delay = (d.abs() - 0.5).clamp(0.0, 8.0) * 0.032;
    in_out(phase(t, delay, delay + 0.52))
}

/// Side cover pose with the put-away applied: (x, y, z, yaw, alpha,
/// reflection alpha).
pub(super) fn swept(v: &View, (x, z, phi): (f32, f32, f32), d: f32, u: f32) -> (f32, f32, f32, f32, f32, f32) {
    if u <= 0.0 {
        return (x, 0.0, z, phi, 1.0, 1.0);
    }
    let sign = if d == 0.0 { 1.0 } else { d.signum() };
    let out = v.w as f32 * 0.62 + v.s * 0.5;
    (
        x + sign * u * u * out + sign * u * v.s * 0.25,
        u * u * v.s * 0.07,
        z - u * v.s * 0.85,
        phi - sign * u * 0.42,
        1.0 - smooth(phase(u, 0.3, 1.0)),
        (1.0 - u).powi(2),
    )
}

/// Stage pose of the album cover (world x, y, z) for size `s`.
fn stage(v: &View, beat: f32) -> (f32, f32, f32) {
    let z = v.s * (0.07 + 0.012 * beat);
    // Cover + disc centred: the pair spans -0.5 .. DISC_OUT + DISC_R.
    let mid = (DISC_OUT + DISC_R - 0.5) / 2.0;
    // Up a little, as far as the strip's top margin allows (at the
    // largest beat bump).
    let scale = v.dcam / (v.dcam - v.s * 0.082);
    let y_min = (px(7.0) as f32 - v.cy) / scale + v.s / 2.0;
    (-mid * v.s, (-v.s * 0.03).max(y_min).min(0.0), z)
}

/// Where the album cover is on screen: (centre x, centre y, size) and
/// world pose (x, y, z, yaw).
pub(super) struct Stage {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub phi: f32,
    pub scx: f32,
    pub scy: f32,
    pub ss: f32,
    /// Alpha when there is no flow cover to grow from.
    pub alpha: f32,
}

pub(super) fn stage_pose(s: &St, v: &View, nf: &NpFrame) -> Stage {
    let (x1, y1, z1) = stage(v, s.np.an.beat);
    let (x0, y0, z0, phi0, alpha) = match nf.focus {
        Some(f) => {
            let d = f as f32 - s.pos;
            let (x, z, phi) = pose(d, v.s);
            (x, 0.0, z, phi, 1.0)
        }
        None => (x1, y1, z1, 0.0, nf.c),
    };
    let c = nf.c;
    let (x, y, z, phi) = (lerp(x0, x1, c), lerp(y0, y1, c), lerp(z0, z1, c), lerp(phi0, 0.0, c));
    let d = v.dcam - z;
    Stage { x, y, z, phi, scx: v.cx + x * v.f / d, scy: v.cy + y * v.f / d, ss: v.s * v.f / d, alpha }
}

// ------------------------------------------------------------ per frame ---

/// Advance timeline, spin, analysis; returns true when the theatre size
/// changed (re-layout, outside the state borrow).
pub(super) fn step(s: &mut St, now: Instant) -> Option<f32> {
    let np = &mut s.np;
    let dt = np.last.map_or(1.0 / 60.0, |l| (now - l).as_secs_f32()).clamp(0.0, 0.1);
    np.last = Some(now);
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    // Timeline.
    if np.on {
        np.t = (np.t + dt / np.slow).min(T_IN);
    } else {
        np.t = (np.t - dt * 1.35 / np.slow).max(0.0);
    }
    // Theatre follows only while on stage.
    let want_th = np.theatre && np.on;
    let th0 = np.theatre_t;
    np.theatre_t = if want_th { (np.theatre_t + dt / (0.5 * np.slow)).min(1.0) } else { (np.theatre_t - dt / (0.42 * np.slow)).max(0.0) };
    // Playback.
    let (playing, pos, len) = app::with(|a| (a.cur_row.is_some() && !a.paused, a.position_s, a.length_s)).unwrap_or((false, 0.0, 0.0));
    let target_v = if playing { SPIN_PLAY } else { SPIN_PAUSE } * std::f32::consts::TAU;
    np.spin_v += (target_v - np.spin_v) * k(0.7);
    np.spin = (np.spin + np.spin_v * dt) % (std::f32::consts::TAU * 64.0);
    if np.demo && playing {
        let ended = app::with(|a| {
            a.position_s += dt as f64;
            a.length_s > 0.0 && a.position_s > a.length_s
        });
        if ended == Some(true) {
            np.demo_next = true;
        }
    }
    if playing {
        np.pos += dt as f64;
    }
    if (np.pos - pos).abs() > 0.4 || !playing {
        np.pos = pos;
    } else {
        np.pos += (pos - np.pos) * k(0.5) as f64;
    }
    np.pos = np.pos.clamp(0.0, len.max(0.0));
    // Analysis (only while the visualizer shows).
    if np.visible() {
        if np.tap.is_none() {
            np.tap = app::with(|a| a.engine.as_ref().map(|e| e.sample_tap())).flatten();
        }
        let synth = np.synth || (np.demo && playing);
        np.an.update(np.tap.as_deref(), synth, dt, BANDS, playing);
        let tm = (now - np.t0).as_secs_f32();
        // Automatic gain: loud passages fill the height, quiet ones stay
        // calm (the gain is capped).
        let m = np.an.bars.iter().fold(0.0f32, |a, &b| a.max(b));
        np.agc += (m - np.agc) * k(if m > np.agc { 0.15 } else { 3.5 });
        np.agc_gain = (0.86 / np.agc.max(0.3)).clamp(1.0, 2.2);
        for (i, b) in np.bands.iter_mut().enumerate() {
            let lv = (np.an.bars[i] * np.agc_gain).min(1.0);
            // Quiet passages breathe instead of freezing.
            let idle = 0.035 + 0.025 * (tm * 0.7 + i as f32 * 0.37).sin() * (0.5 + 0.5 * (tm * 0.31 + i as f32 * 0.11).sin());
            let lv = lv.max(idle);
            let tau = if lv > *b { 0.045 } else { 0.16 };
            *b += (lv - *b) * k(tau);
        }
        history(np, dt);
        // Ripples on beats.
        for r in np.ripples.iter_mut() {
            r.0 += dt;
        }
        if np.an.beat > 0.55 {
            let newest = np.ripples.iter().map(|r| r.0).fold(9.0f32, f32::min);
            if newest > 0.25 {
                if let Some(r) = np.ripples.iter_mut().max_by(|a, b| a.0.total_cmp(&b.0)) {
                    *r = (0.0, np.an.beat.min(1.0));
                }
            }
        }
        let sel = np.style;
        for (i, w) in np.style_w.iter_mut().enumerate() {
            let target = if i == sel { 1.0 } else { 0.0 };
            *w += (target - *w) * k(0.28);
            if (*w - target).abs() < 0.002 {
                *w = target;
            }
        }
    }
    np.xfade = (np.xfade + dt / 0.7).min(1.0);
    if np.xfade >= 1.0 {
        np.prev = None;
    }
    // Tint toward the cover's colour (colourless covers: the skin's depth
    // tint, so the light still ramps from deep to the accent).
    let want = crate::gpu::util::or_depth(np.album.as_ref().and_then(|a| s.tex.get(&a.key).map(|e| e.2)).unwrap_or([-1.0; 3]));
    let np = &mut s.np;
    for c in 0..3 {
        np.tint[c] += (want[c] - np.tint[c]) * k(0.5);
    }
    if np.theatre_t != th0 {
        Some(smooth(np.theatre_t))
    } else {
        None
    }
}

/// Loudness history for the Aurora floor wave: a level sample every
/// `HIST_DT`, newest first (the newest one follows live).
const HIST_DT: f32 = 0.03;

fn history(np: &mut Np, dt: f32) {
    let sm = &np.an.samples;
    let tail = &sm[sm.len() - 1024..];
    let rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
    let lv = ((20.0 * (rms + 1e-6).log10() + 44.0) / 38.0).clamp(0.0, 1.0);
    np.gain += (lv - np.gain) * (1.0 - (-dt / 0.05).exp());
    np.hist_t += dt;
    while np.hist_t >= HIST_DT {
        np.hist_t -= HIST_DT;
        np.wave.copy_within(0..127, 1);
    }
    np.wave[0] = np.gain;
}

/// Album progress (0..1) and track starts (fractions).
fn album_progress(np: &Np) -> (f32, Vec<f32>) {
    let Some(a) = &np.album else { return (0.0, Vec::new()) };
    let cur = app::with(|x| x.cur_id).flatten();
    let total = a.total.max(1e-3);
    let ticks: Vec<f32> = a.starts.iter().skip(1).take(32).map(|t| (t.1 / total) as f32).collect();
    let start = cur.and_then(|c| a.starts.iter().find(|t| t.0 == c)).map(|t| t.1);
    let p = match start {
        Some(st) => ((st + np.pos) / total) as f32,
        None => {
            let len = app::with(|x| x.length_s).unwrap_or(0.0);
            if len > 0.0 {
                (np.pos / len) as f32
            } else {
                0.0
            }
        }
    };
    (p.clamp(0.0, 1.0), ticks)
}

pub(super) fn accent() -> [f32; 3] {
    gpu::util::accent()
}

/// Constants and data texture for the visualizer and the disc.
pub(super) fn viz_data(s: &St, v: &View, nf: &NpFrame, st: &Stage, top: f32) -> (gpu::VizConsts, [f32; gpu::VIZ_DATA]) {
    let np = &s.np;
    let tm = (Instant::now() - np.t0).as_secs_f32();
    let acc = accent();
    // Tint: the cover's colour pulled a little toward the accent.
    let tint = [0, 1, 2].map(|c| np.tint[c] * 0.8 + acc[c] * 0.2);
    let lite = s.gpu.as_ref().is_some_and(|g| g.warp);
    let mut w = np.style_w;
    if lite {
        // Software rasterizer: Skyline only (the cheapest).
        w = [1.0, 0.0, 0.0];
    }
    let highs = np.bands[44..].iter().sum::<f32>() / (BANDS - 44) as f32;
    let (prog, ticks) = album_progress(np);
    let dr = st.ss * DISC_R;
    let dcx = st.scx + nf.slide * DISC_OUT * st.ss;
    // Key light up front to the upper left, drifting a little (the rainbow
    // stays with the light, not with the turning disc).
    let light = -0.75 + 0.12 * (tm * 0.11).sin();
    let mut c = gpu::VizConsts::default();
    c.v[0] = [tm % 3600.0, nf.viz, np.an.beat, np.an.level];
    c.v[1] = [w[0], w[1], w[2], if lite { 1.0 } else { 0.0 }];
    c.v[2] = [v.cx, st.scy, st.ss, top];
    c.v[3] = [tint[0], tint[1], tint[2], np.an.bass];
    c.v[4] = [acc[0], acc[1], acc[2], highs];
    c.v[5] = [np.ripples[0].0, np.ripples[1].0, np.ripples[2].0, np.ripples[3].0];
    c.v[6] = [np.ripples[0].1, np.ripples[1].1, np.ripples[2].1, np.ripples[3].1];
    // v7.y: flat skin (no atmosphere, floor reflection, sparkles or glows).
    c.v[7] = [np.hist_t / HIST_DT, if crate::skin::is_flat() { 1.0 } else { 0.0 }, 0.0, 0.0];
    c.d[0] = [dcx, st.scy, dr, np.spin];
    c.d[1] = [prog, ticks.len() as f32, light, st.scx + st.ss / 2.0];
    c.d[2] = [st.scy - st.ss / 2.0, st.scy + st.ss / 2.0, 0.5, np.an.beat];
    [c.d[3], c.d[4]] = gpu::util::viz_colors();
    c.d[3][3] = np.spin_v;
    let mut d = [0.0f32; gpu::VIZ_DATA];
    for i in 0..BANDS {
        // Gentle compression so loud masters do not peg every bar.
        d[i] = np.bands[i].powf(1.15) * 0.92;
        d[64 + i] = (np.an.peaks.get(i).map_or(0.0, |p| p.0) * np.agc_gain).min(1.0).powf(1.15) * 0.92;
    }
    d[128..256].copy_from_slice(&np.wave);
    for (i, t) in ticks.iter().enumerate() {
        d[256 + i] = *t;
    }
    // Smooth 32-point envelope of the spectrum (Halo body, Aurora).
    for j in 0..32 {
        let (mut acc, mut wsum) = (0.0, 0.0);
        for k in -5i32..=6 {
            let i = (j as i32 * 2 + k).clamp(0, BANDS as i32 - 1) as usize;
            let w = 7.0 - (k as f32 - 0.5).abs();
            acc += d[i] * w;
            wsum += w;
        }
        d[288 + j] = acc / wsum;
    }
    (c, d)
}

// ------------------------------------------------------------- geometry ---

fn vq(v: &View, x: f32, y: f32, uv: [f32; 2], c: [f32; 4]) -> Vtx {
    let mut t = vtx(v, x, y, 1.0, uv, [0.0; 2]);
    t.c = c;
    t
}

/// Screen-aligned quad with local coordinates `uv` at its corners.
fn quad_uv(out: &mut Vec<Vtx>, v: &View, [x0, y0, x1, y1]: [f32; 4], [u0, w0, u1, w1]: [f32; 4], c: [f32; 4]) {
    quad(
        out,
        [
            vq(v, x0, y0, [u0, w0], c),
            vq(v, x1, y0, [u1, w0], c),
            vq(v, x1, y1, [u1, w1], c),
            vq(v, x0, y1, [u0, w1], c),
        ],
    );
}

/// The full-strip visualizer quad.
pub(super) fn viz_quad(s: &mut St, v: &View) {
    let first = s.verts.len();
    quad_uv(&mut s.verts, v, [0.0, 0.0, v.w as f32, v.h as f32], [0.0; 4], [1.0; 4]);
    push(s, Pass::Viz, None, first, [0.0; 4]);
}

/// Disc (or its reflection / its ring over the cover).
#[allow(clippy::too_many_arguments)]
fn disc(s: &mut St, v: &View, tex: &gpu::Tex, st: &Stage, slide: f32, mode: u8, alpha: f32, horizon: f32) {
    let r = st.ss * DISC_R;
    let (cx, cy) = (st.scx + slide * DISC_OUT * st.ss, st.scy);
    let m = r + px(22.0) as f32;
    let k = m / r;
    let first = s.verts.len();
    let c = [if mode == 1 { 1.0 } else { 0.0 }, if mode == 2 { 1.0 } else { 0.0 }, 0.0, alpha];
    if mode == 1 {
        // Mirrored about the floor line.
        let (y0, y1) = (2.0 * horizon - (cy - m), 2.0 * horizon - (cy + m));
        quad_uv(&mut s.verts, v, [cx - m, y1, cx + m, y0], [-k, k, k, -k], c);
    } else {
        quad_uv(&mut s.verts, v, [cx - m, cy - m, cx + m, cy + m], [-k, -k, k, k], c);
    }
    push(s, Pass::Disc, Some(tex), first, [0.0; 4]);
}

/// Stage: disc reflection, disc, album cover (cross-fading from the
/// previous album), the progress ring over the cover.
pub(super) fn draw_stage(s: &mut St, v: &View, nf: &NpFrame, st: &Stage, ph: &Rc<gpu::Tex>) {
    let tex_of = |s: &St, a: &Option<NpAlbum>| a.as_ref().and_then(|a| s.tex.get(&a.key).map(|e| e.0.clone())).unwrap_or_else(|| ph.clone());
    let cur = tex_of(s, &s.np.album);
    let prev = s.np.prev.as_ref().map(|_| tex_of(s, &s.np.prev));
    let x = smooth(s.np.xfade);
    let horizon = st.scy + st.ss / 2.0;
    if nf.slide > 0.001 {
        // Floor reflection of the disc (none on flat skins).
        if !crate::skin::is_flat() {
            disc(s, v, &cur, st, nf.slide, 1, 1.0, horizon);
            if let Some(p) = &prev {
                disc(s, v, p, st, nf.slide, 1, 1.0 - x, horizon);
            }
        }
        disc(s, v, &cur, st, nf.slide, 0, 1.0, horizon);
        if let Some(p) = &prev {
            disc(s, v, p, st, nf.slide, 0, 1.0 - x, horizon);
        }
    }
    cover_quads(s, v, &cur, st.x, st.y, st.z, st.phi, 1.0, st.alpha, st.alpha);
    if let Some(p) = &prev {
        cover_quads(s, v, p, st.x, st.y, st.z, st.phi, 1.0, 1.0 - x, 1.0 - x);
    }
    if nf.slide > 0.001 {
        disc(s, v, &cur, st, nf.slide, 2, nf.slide, horizon);
    }
    s.np.hit_cover = [st.scx - st.ss / 2.0, st.scy - st.ss / 2.0, st.scx + st.ss / 2.0, st.scy + st.ss / 2.0];
    s.np.hit_disc = [st.scx + nf.slide * DISC_OUT * st.ss, st.scy, st.ss * DISC_R * nf.slide.min(1.0)];
}

// ------------------------------------------------------------- overlays ---

#[allow(clippy::too_many_arguments)]
fn ov_rect(s: &mut St, v: &View, pass: Pass, o_tex: &gpu::Tex, x: f32, y: f32, a: f32, factor: [f32; 4]) {
    let first = s.verts.len();
    let (w, h) = (o_tex.w as f32, o_tex.h as f32);
    quad_uv(&mut s.verts, v, [x, y, x + w, y + h], [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 1.0, a]);
    let count = (s.verts.len() - first) as u32;
    s.cmds.push(Cmd { pass, srv: Some(o_tex.srv()), first: first as u32, count, factor });
}

fn solid(s: &mut St, v: &View, r: [f32; 4], c: [f32; 4]) {
    let first = s.verts.len();
    quad_uv(&mut s.verts, v, r, [0.0; 4], c);
    push(s, Pass::Solid, None, first, [0.0; 4]);
}

/// Text layer (white-on-black coverage) of `w`×`h` drawn by `f`.
unsafe fn text_layer(slot: &mut Option<Dib>, w: i32, h: i32, f: impl FnOnce(HDC)) -> Option<&Dib> {
    if slot.as_ref().is_none_or(|d| d.w != w || d.h != h) {
        *slot = Dib::new(w, h);
    }
    let d = slot.as_ref()?;
    d.clear();
    f(d.dc);
    Some(d)
}

fn fmt(secs: f64) -> String {
    app::fmt_time(secs.max(0.0) as u64)
}

/// Caption, time row, buttons and the style toast.
#[allow(clippy::map_entry)]
pub(super) fn overlays(s: &mut St, v: &View, nf: &NpFrame) -> Result<(), gpu::Error> {
    let g = s.gpu.as_ref().expect("gpu");
    let white = rgb(255, 255, 255);
    let flags = DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX;
    let font_b = crate::skin::font(crate::skin::Font::LcdTitle);
    let font_n = crate::skin::font(crate::skin::Font::Normal);
    let ch = px(36.0);
    if nf.cap > 0.0 {
        // Caption: title / artist — album.
        let info = app::with(|a| a.cur_row.as_ref().map(|r| (r.id, r.title.clone(), r.artist.clone(), r.album.clone()))).flatten();
        let alb = s.np.album.as_ref().and_then(|a| s.cat.as_ref().and_then(|c| c.albums.get(a.g as usize)).map(|e| (e.album.clone(), e.artist.clone())));
        let (id, title, sub) = match (&info, &alb) {
            (Some((id, t, ar, al)), _) => {
                let sub = match (ar.is_empty(), al.is_empty()) {
                    (false, false) => format!("{ar} \u{b7} {al}"),
                    (false, true) => ar.clone(),
                    (true, false) => al.clone(),
                    _ => String::new(),
                };
                (*id, if t.is_empty() { "Unknown Title".to_string() } else { t.clone() }, sub)
            }
            (None, Some((al, ar))) => (0, al.clone(), ar.clone()),
            _ => (0, String::new(), String::new()),
        };
        let key = key_of((id, &title, &sub, v.w, v.caption_y, ch, font_b as isize, font_n as isize));
        if s.np.cap.as_ref().is_none_or(|o| o.key != key) {
            let d = unsafe {
                text_layer(&mut s.np.cap_dib, v.w, ch, |dc| {
                    let mut r1 = RECT { left: px(12.0), top: px(2.0), right: v.w - px(12.0), bottom: px(19.0) };
                    win::text(dc, &title, &mut r1, white, font_b, flags);
                    let mut r2 = RECT { top: px(19.0), bottom: px(35.0), ..r1 };
                    win::text(dc, &sub, &mut r2, white, font_n, flags);
                })
            };
            if let Some(d) = d {
                put_layer(g, &mut s.np.cap, d, 0, v.caption_y, key)?;
            }
        }
        // Times (seven-segment, LCD colours).
        let len = app::with(|a| a.length_s).unwrap_or(0.0);
        let pos = s.np.pos;
        let dh = px(11.0) as f32;
        for (i, txt) in [fmt(pos), format!("-{}", fmt(len - pos))].into_iter().enumerate() {
            let key = key_of((&txt, px(100.0)));
            if s.np.times[i].as_ref().is_none_or(|o| o.key != key) {
                let tw = crate::skin::Skin::seven_seg_width(&txt, dh).ceil() as i32 + px(6.0);
                if let Some(d) = unsafe { Dib::new(tw, dh as i32 + px(6.0)) } {
                    unsafe {
                        d.clear();
                        d.draw_alpha(|gr| {
                            crate::skin::cur().seven_seg(gr, &txt, px(3.0) as f32, px(3.0) as f32, dh);
                        });
                    }
                    let mut slot = s.np.times[i].take();
                    put_layer(g, &mut slot, &d, 0, 0, key)?;
                    s.np.times[i] = slot;
                }
            }
        }
    }
    // Buttons (top right): now playing / back to the flow, theatre.
    let playing = s.np.seen_g.is_some() || s.np.visible();
    let bw = px(28.0);
    let bh = px(20.0);
    let by = px(8.0);
    let bx = v.w - px(10.0) - bw;
    let mut want: Vec<(Btn, i32, f32)> = Vec::new();
    if playing {
        want.push((Btn::Np, bx, 1.0));
    }
    if nf.cap > 0.0 {
        want.push((Btn::Theatre, bx - bw - px(6.0), nf.cap));
    }
    let bkey = key_of((bw, bh, crate::skin::cur().accent));
    if bkey != s.np.btns_key {
        s.np.btns.clear();
        s.np.btns_key = bkey;
    }
    s.np.hit_btns.clear();
    for &(b, x, _) in &want {
        let on = match b {
            Btn::Np => s.np.on,
            Btn::Theatre => s.np.theatre,
        };
        let hot = s.np.hover == Some(b);
        if !s.np.btns.contains_key(&(b, hot, on)) {
            if let Some(d) = unsafe { Dib::new(bw + px(12.0), bh + px(12.0)) } {
                unsafe {
                    d.clear();
                    d.draw_alpha(|gr| draw_button(gr, b, hot, on, px(6.0) as f32, px(6.0) as f32, bw as f32, bh as f32));
                }
                let mut slot = None;
                put_layer(g, &mut slot, &d, 0, 0, 0)?;
                if let Some(o) = slot {
                    s.np.btns.insert((b, hot, on), o);
                }
            }
        }
        s.np.hit_btns.push((b, [x as f32, by as f32, (x + bw) as f32, (by + bh) as f32]));
    }
    // Style toast.
    if let Some((i, at)) = s.np.toast {
        if at.elapsed() > Duration::from_millis(1800) {
            s.np.toast = None;
        } else if !s.np.toasts.contains_key(&i) {
            let font = crate::skin::font(crate::skin::Font::Big);
            let (tw, th) = (px(160.0), px(22.0));
            if let Some(d) = unsafe { Dib::new(tw, th) } {
                unsafe {
                    d.clear();
                    let mut r = RECT { left: px(4.0), top: 0, right: tw, bottom: th };
                    win::text(d.dc, STYLES[i], &mut r, white, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
                let mut slot = None;
                put_layer(g, &mut slot, &d, 0, 0, 0)?;
                if let Some(o) = slot {
                    s.np.toasts.insert(i, o);
                }
            }
        }
    }
    // Emit.
    if nf.cap > 0.5 {
        let a = smooth(nf.cap * 2.0 - 1.0);
        if let Some(o) = s.np.cap.take() {
            let split = px(19.0) as f32 / o.tex.h as f32;
            let first = s.verts.len();
            let (w, h) = (o.tex.w as f32, o.tex.h as f32);
            let y = o.y as f32;
            quad_uv(&mut s.verts, v, [0.0, y, w, y + split * h], [0.0, 0.0, 1.0, split], [1.0, 1.0, 1.0, a]);
            s.cmds.push(Cmd { pass: Pass::Text, srv: Some(o.tex.srv()), first: first as u32, count: 6, factor: color(crate::skin::cur().caption_text) });
            let first = s.verts.len();
            quad_uv(&mut s.verts, v, [0.0, y + split * h, w, y + h], [0.0, split, 1.0, 1.0], [1.0, 1.0, 1.0, a]);
            s.cmds.push(Cmd { pass: Pass::Text, srv: Some(o.tex.srv()), first: first as u32, count: 6, factor: color(crate::skin::cur().dim) });
            s.np.cap = Some(o);
        }
        // Time row where the slider was: elapsed, progress line, remaining.
        let sr = v.slider;
        let yc = (sr.top + sr.bottom) as f32 / 2.0;
        let k = px(1.0) as f32;
        let tl = s.np.times[0].as_ref().map(|o| (o.tex.w as f32, o.tex.h as f32)).unwrap_or((0.0, 0.0));
        let tr = s.np.times[1].as_ref().map(|o| (o.tex.w as f32, o.tex.h as f32)).unwrap_or((0.0, 0.0));
        let gap = 8.0 * k;
        let w0 = 66.0 * k;
        let (lx0, lx1) = (sr.left as f32 + w0, sr.right as f32 - w0);
        let len = app::with(|a| a.length_s).unwrap_or(0.0);
        let f = if len > 0.0 { (s.np.pos / len).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let acc = accent();
        let lw = (lx1 - lx0).max(0.0);
        let hx = lx0 + lw * f;
        solid(s, v, [lx0, yc - 1.0 * k, lx1, yc + 1.0 * k], [1.0, 1.0, 1.0, 0.13 * a]);
        solid(s, v, [lx0, yc - 3.0 * k, hx, yc + 3.0 * k], [acc[0], acc[1], acc[2], 0.16 * a]);
        solid(s, v, [lx0, yc - 1.0 * k, hx, yc + 1.0 * k], [acc[0] * 0.6 + 0.4, acc[1] * 0.6 + 0.4, acc[2] * 0.6 + 0.4, a]);
        let hi = gpu::util::rgb3(crate::skin::cur().accent_hi);
        solid(s, v, [hx - 2.0 * k, yc - 3.0 * k, hx + 2.0 * k, yc + 3.0 * k], [hi[0], hi[1], hi[2], a]);
        s.np.hit_line = [lx0, sr.top as f32 - 4.0 * k, lx1, sr.bottom as f32 + 4.0 * k];
        let ty = |h: f32| (yc - h / 2.0).round();
        if let Some(o) = s.np.times[0].take() {
            ov_rect(s, v, Pass::Premul, &o.tex, (lx0 - gap - tl.0).round(), ty(tl.1), a, [0.0; 4]);
            s.np.times[0] = Some(o);
        }
        if let Some(o) = s.np.times[1].take() {
            ov_rect(s, v, Pass::Premul, &o.tex, (lx1 + gap).round(), ty(tr.1), a, [0.0; 4]);
            s.np.times[1] = Some(o);
        }
    } else {
        s.np.hit_line = [0.0; 4];
    }
    for &(b, x, a) in &want {
        let on = match b {
            Btn::Np => s.np.on,
            Btn::Theatre => s.np.theatre,
        };
        let hot = s.np.hover == Some(b);
        if let Some(o) = s.np.btns.remove(&(b, hot, on)) {
            ov_rect(s, v, Pass::Premul, &o.tex, (x - px(6.0)) as f32, (by - px(6.0)) as f32, a, [0.0; 4]);
            s.np.btns.insert((b, hot, on), o);
        }
    }
    if let Some((i, at)) = s.np.toast {
        let e = at.elapsed().as_secs_f32();
        let a = smooth(e / 0.2) * (1.0 - smooth((e - 1.2) / 0.6)) * nf.cap;
        if let Some(o) = s.np.toasts.remove(&i) {
            ov_rect(s, v, Pass::Text, &o.tex, px(12.0) as f32, px(8.0) as f32, a, color(crate::skin::cur().lcd_text));
            s.np.toasts.insert(i, o);
        }
    }
    Ok(())
}

/// Small glossy pill with an icon: equalizer (now playing), mini flow (back
/// to the flow), screen corners (theatre).
#[allow(clippy::too_many_arguments)]
unsafe fn draw_button(g: &G, b: Btn, hot: bool, on: bool, x: f32, y: f32, w: f32, h: f32) {
    let sk = crate::skin::cur();
    let accent = sk.accent;
    let tm = |c: COLORREF| argb(crate::skin::mix(c, sk.tint_deep, 0.18));
    let k = px(1.0) as f32;
    let r = h / 2.0;
    let glow = if hot { 90 } else if b == Btn::Np && !on { 60 } else { 30 };
    g.rrect_a(x - 4.0 * k, y - 4.0 * k, w + 8.0 * k, h + 8.0 * k, r + 4.0 * k, Fill::Glow(ca(accent, glow), ca(accent, 0), 0.55), None);
    let edge = if hot || (b == Btn::Np && !on) || (b == Btn::Theatre && on) { ca(accent, 230) } else { tm(rgb(0x40, 0x44, 0x46)) };
    g.rrect_a(
        x,
        y,
        w,
        h,
        r,
        Fill::Stops([
            (0.0, tm(rgb(0x40, 0x42, 0x44))),
            (0.5, tm(rgb(0x1F, 0x21, 0x22))),
            (0.5, tm(rgb(0x0F, 0x11, 0x11))),
            (1.0, tm(rgb(0x18, 0x1A, 0x1B))),
        ]),
        Some(edge),
    );
    g.rrect_a(x + 2.0 * k, y + 1.0 * k, w - 4.0 * k, h * 0.42, r * 0.8, Fill::VA(wa(50), wa(6)), None);
    let soft = crate::skin::mix(accent, sk.accent_hi, 0.5);
    let ink = if hot { argb(sk.accent_hi) } else { ca(soft, 235) };
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    match (b, on) {
        (Btn::Np, false) => {
            // Equalizer bars.
            for (i, hh) in [0.45f32, 0.85, 0.6, 0.75].iter().enumerate() {
                let bx = cx - 6.5 * k + i as f32 * 3.6 * k;
                let bh = hh * 10.0 * k;
                g.rect(bx, cy + 5.0 * k - bh, 2.2 * k, bh, Fill::A(ink));
            }
        }
        (Btn::Np, true) => {
            // Mini album flow: a front cover between two turned ones.
            g.poly_a(&[(cx - 9.0 * k, cy - 3.0 * k), (cx - 5.0 * k, cy - 5.0 * k), (cx - 5.0 * k, cy + 5.0 * k), (cx - 9.0 * k, cy + 3.5 * k)], ca(soft, 150));
            g.poly_a(&[(cx + 9.0 * k, cy - 3.0 * k), (cx + 5.0 * k, cy - 5.0 * k), (cx + 5.0 * k, cy + 5.0 * k), (cx + 9.0 * k, cy + 3.5 * k)], ca(soft, 150));
            g.rect(cx - 3.8 * k, cy - 5.5 * k, 7.6 * k, 11.0 * k, Fill::A(ink));
        }
        (Btn::Theatre, _) => {
            // Corner brackets: outward (grow) or inward (shrink).
            let (hw, hh) = (7.0 * k, 5.0 * k);
            let l = 3.2 * k;
            let lw = 1.6 * k;
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let (px_, py) = (cx + sx * hw, cy + sy * hh);
                let d = if on { 1.0 } else { -1.0 };
                g.line_a(px_, py, px_ + sx * l * d, py, lw, ink);
                g.line_a(px_, py, px_, py + sy * l * d, lw, ink);
            }
        }
    }
}

// ---------------------------------------------------------------- state ---

/// Tracks of album `g` and where they start.
fn album_info(s: &St, g: u32) -> Option<NpAlbum> {
    let e = s.cat.as_ref()?.albums.get(g as usize)?;
    let key = e.first_track;
    let (starts, total) = app::with(|a| {
        let ids = a.db.album_tracks(&e.key).unwrap_or_default();
        let rows = a.db.rows(&ids).unwrap_or_default();
        let dur: HashMap<i64, u64> = rows.iter().map(|r| (r.id, r.duration_ms)).collect();
        let mut t = 0.0f64;
        let mut starts = Vec::with_capacity(ids.len());
        for id in ids {
            starts.push((id, t));
            t += dur.get(&id).copied().unwrap_or(0) as f64 / 1000.0;
        }
        (starts, t)
    })
    .unwrap_or_default();
    Some(NpAlbum { g, key, starts, total })
}

/// Catalogue album of the playing track.
fn playing_album(s: &St) -> Option<u32> {
    let id = app::with(|a| a.cur_id).flatten()?;
    s.cat.as_ref()?.of_track.get(&id).copied()
}

/// Put album `g` on stage (entering if needed).
pub(super) fn enter(s: &mut St, g: u32) {
    let same = s.np.album.as_ref().is_some_and(|a| a.g == g);
    if !same {
        s.np.album = album_info(s, g);
    }
    if s.np.album.is_none() {
        return;
    }
    s.np.on = true;
    s.np.idle_block = false;
    s.np.stopped_since = None;
    s.np.occluded = false;
    s.np.last = None;
    s.dirty = true;
}

pub(super) fn leave(s: &mut St, user: bool) {
    if !s.np.on {
        return;
    }
    s.np.on = false;
    // Theatre ends with the stage (an idle entry must not cover the list).
    s.np.theatre = false;
    s.np.last_input = Instant::now();
    if user {
        s.np.idle_block = true;
    }
    s.dirty = true;
}

pub(super) fn cycle_style(s: &mut St) {
    s.np.style = (s.np.style + 1) % STYLES.len();
    s.np.toast = Some((s.np.style, Instant::now()));
    s.dirty = true;
}

pub(super) fn toggle_theatre(s: &mut St) {
    s.np.theatre = !s.np.theatre;
    s.dirty = true;
}

/// 200 ms tick: album changes, idle entry, stop, occlusion recovery.
/// Returns (redraw, flow index to centre quietly).
pub(super) fn tick(s: &mut St) -> (bool, Option<usize>) {
    let mut redraw = false;
    let mut centre = None;
    if s.np.demo && !s.np.demo_started && s.np.t0.elapsed() > Duration::from_millis(1800) && !s.flow.is_empty() && s.cat.is_some() {
        s.np.demo_started = true;
        // LIME_NP_DEMO=N (N > 1): the N-th album of the view.
        let at = std::env::var("LIME_NP_DEMO").ok().and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 1);
        if let Some(n) = at {
            s.pos = (n.min(s.flow.len() - 1)) as f32;
            s.target = s.pos;
        }
        let i = (s.target.round() as usize).min(s.flow.len() - 1);
        let row = s.flow[i].first_row;
        app::demo_now_playing(row);
        // LIME_NP_DEMO_END=1: 5 s before the end (album change soon).
        let end = std::env::var_os("LIME_NP_DEMO_END").is_some();
        app::with(|a| a.position_s = if end { (a.length_s - 5.0).max(0.0) } else { 0.0 });
        if let Some(g) = playing_album(s) {
            enter(s, g);
        }
        redraw = true;
    }
    if s.np.demo_next {
        // Demo: the next album of the view (cross-fade test).
        s.np.demo_next = false;
        let cur = s.np.album.as_ref().and_then(|a| s.flow_of.get(a.g as usize).copied()).filter(|&f| f != u32::MAX);
        if let Some(f) = cur {
            if let Some(next) = s.flow.get(f as usize + 1) {
                app::demo_now_playing(next.first_row);
                app::with(|a| a.position_s = 0.0);
            }
        }
    }
    let pg = playing_album(s);
    let has_track = app::with(|a| a.cur_row.is_some()).unwrap_or(false);
    let playing = app::is_playing();
    if pg != s.np.seen_g {
        let was = s.np.seen_g;
        s.np.seen_g = pg;
        redraw = true;
        // The stage follows playback to another album: cross-fade and
        // re-centre the flow quietly.
        if let (Some(g), true) = (pg, s.np.on) {
            if s.np.album.as_ref().is_none_or(|a| a.g != g) && was.is_some() {
                s.np.prev = s.np.album.take();
                s.np.xfade = 0.0;
                s.np.album = album_info(s, g);
            } else if s.np.album.as_ref().is_none_or(|a| a.g != g) {
                s.np.album = album_info(s, g);
            }
            centre = s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX).map(|f| f as usize);
        }
        s.np.idle_block = false;
    }
    // Stopped: leave after a moment.
    if s.np.on && !has_track {
        let t = *s.np.stopped_since.get_or_insert_with(Instant::now);
        if t.elapsed() > Duration::from_millis(1500) {
            leave(s, false);
            redraw = true;
        }
    } else {
        s.np.stopped_since = None;
    }
    // Idle with the playing album centred: enter.
    if let Some(g) = pg {
        let idx = s.flow_of.get(g as usize).copied().filter(|&f| f != u32::MAX);
        let centred = idx.is_some_and(|f| f as f32 == s.target.round() && !s.animating && s.drag.is_none());
        if !centred {
            s.np.idle_block = false;
        }
        if !s.np.on && s.np.t == 0.0 && playing && centred && !s.np.idle_block && s.np.last_input.elapsed() >= IDLE_ENTER && s.synth == 0 {
            enter(s, g);
            redraw = true;
        }
    }
    // Occluded / minimized: look again.
    if s.np.visible() {
        if s.np.occluded {
            if s.gpu.as_ref().is_some_and(|g| g.visible_again()) {
                s.np.occluded = false;
                redraw = true;
            }
        } else if !pump_active() {
            redraw = true;
        }
    }
    (redraw, centre)
}

/// Frame statistics while fully on stage (`LIME_NP_BENCH`).
#[derive(Default)]
pub(super) struct Bench {
    file: String,
    start: Option<Instant>,
    cpu0: f64,
    frames: Vec<f32>,
    intervals: Vec<f32>,
    last: Option<Instant>,
    busy: u32,
    occluded: u32,
}

/// One frame went out (`shown`) taking `ms` of CPU.
pub(super) fn bench(s: &mut St, shown: Shown, ms: f32) {
    if s.np.t < T_IN {
        return;
    }
    let dev = s.gpu.as_ref().map_or("no device".to_string(), |g| format!("{} {}x{} MSAA {}x", if g.warp { "WARP" } else { "hardware" }, g.w, g.h, g.samples));
    let (style, theatre) = (STYLES[s.np.style], s.np.theatre);
    let Some(b) = s.np.bench.as_mut() else { return };
    let now = Instant::now();
    let st = *b.start.get_or_insert(now);
    if b.cpu0 == 0.0 {
        b.cpu0 = cpu_secs();
    }
    match shown {
        Shown::Yes => {
            b.frames.push(ms);
            if let Some(l) = b.last {
                b.intervals.push((now - l).as_secs_f32() * 1000.0);
            }
            b.last = Some(now);
        }
        Shown::Busy => b.busy += 1,
        Shown::Occluded => b.occluded += 1,
    }
    let el = (now - st).as_secs_f32();
    if el >= 12.0 {
        let cpu = (cpu_secs() - b.cpu0) / el as f64 * 100.0;
        let txt = format!(
            "now playing | {dev} | style {style} | theatre {theatre} | {:.1} fps | queue full {} | occluded {}
frame cpu ms: {}
frame interval ms: {} | >20ms: {}
process cpu: {:.1}% of one core
",
            b.frames.len() as f32 / el,
            b.busy,
            b.occluded,
            stats(&b.frames),
            stats(&b.intervals),
            b.intervals.iter().filter(|&&x| x > 20.0).count(),
            cpu
        );
        let _ = std::fs::write(&b.file, txt);
        s.np.bench = None;
    }
}
