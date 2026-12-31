//! Album Flow "Now Playing": the playing album takes the stage.
//!
//! Entering sweeps the other covers away (they fold flat, slide out toward
//! the edges and sink back, staggered from the centre out, their
//! reflections fading first), the album cover eases forward, and a disc
//! slides out of its sleeve to the right and spins (always: pausing only
//! slows it). The disc has a rainbow diffraction sheen, the album art printed
//! on its label, a clear centre ring and hole, and a glowing progress ring
//! with ticks at the album's track starts. Behind it all a shader
//! visualizer plays (Skyline bars, Halo ring, Aurora ribbons; click the
//! background to cycle), tinted with the cover's colour, reflected on the
//! glossy floor and pulsing with the beat. The caption shows the track,
//! artist and album, and an LCD time row with the track's progress.
//!
//! Enter: playing an album from the flow, the [`Btn::Np`] button, `N`, or
//! leaving the playing album centred for a few seconds. Leave: wheel,
//! arrows, Esc, clicking the cover, the button. Double-click the
//! background (or `T`, or the button) for theatre: the strip grows over
//! the song list.
//!
//! Ported from the Win32 build's `albumflow/np.rs`. The GPU part (stage,
//! visualizer, progress line) is the same; the caption, times, buttons and
//! style toast are drawn on the panel's 2D layer.
//!
//! Debug: `LIME_VIS_SYNTH=1` feeds a synthetic signal; `LIME_NP_STYLE=0..2`,
//! `LIME_NP_THEATRE=1`, `LIME_NP_SLOW=k` (animation k times slower).

use super::*;
use crate::viz::Analyzer;
use lime_audio::SampleTap;

/// Length of the put-away timeline (s).
pub(super) const T_IN: f32 = 0.95;
/// Centred + idle this long while playing: enter by itself.
const IDLE_ENTER: Duration = Duration::from_secs(4);
pub(super) const STYLES: [&str; 3] = ["Skyline", "Halo", "Aurora"];
const BANDS: usize = 64;
/// Disc: radius and how far out of the sleeve (x cover size).
const DISC_R: f32 = 0.46;
const DISC_OUT: f32 = 0.86;
/// Spin (rev/s) while playing / paused.
const SPIN_PLAY: f32 = 0.42;
const SPIN_PAUSE: f32 = 0.07;
/// How long the style toast shows.
const TOAST: Duration = Duration::from_millis(1800);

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
    tint: [f32; 3],
    /// Smoothed track position (s) for the time row and ring.
    pos: f64,
    pub hover: Option<Btn>,
    toast: Option<(usize, Instant)>,
    pub slow: f32,
    /// Automatic gain: slow peak follower of the band levels, and the gain.
    agc: f32,
    agc_gain: f32,
    /// What the 2D layer last showed (repaint when it changes).
    pub shown2d: u64,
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
            tint: [0.5; 3],
            pos: 0.0,
            hover: None,
            toast: None,
            slow: env("LIME_NP_SLOW").and_then(|s| s.parse().ok()).unwrap_or(1.0f32).max(0.05),
            agc: 0.5,
            agc_gain: 1.0,
            shown2d: 0,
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
}

// --------------------------------------------------------------- colours ---

/// COLORREF as float RGB.
pub(crate) fn rgb3(c: COLORREF) -> [f32; 3] {
    [(c & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, ((c >> 16) & 0xFF) as f32 / 255.0]
}

/// Skin accent as float RGB.
pub(crate) fn accent() -> [f32; 3] {
    rgb3(skin::cur().accent)
}

/// The cover's most vivid colour (saturation- and brightness-weighted hue
/// histogram), brightened; `[-1; 3]` for black / grey covers (resolved with
/// [`or_depth`] on the UI thread: the skin is per thread).
pub(crate) fn vivid(w: u32, h: u32, bgra: &[u8]) -> [f32; 3] {
    let n = (w * h) as usize;
    let step = (n / 1500).max(1);
    let mut bins = [[0f32; 4]; 24];
    let mut seen = 0f32;
    for i in (0..n).step_by(step) {
        let Some(p) = bgra.get(i * 4..i * 4 + 4) else { break };
        let (b, g, r) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
        seen += 1.0;
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        if mx < 0.14 || sat < 0.2 {
            continue;
        }
        let d = (mx - mn).max(1e-4);
        let hue = if mx == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if mx == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        let k = ((hue / 6.0 * 24.0) as usize).min(23);
        let wgt = sat * sat * mx;
        let e = &mut bins[k];
        e[0] += r * wgt;
        e[1] += g * wgt;
        e[2] += b * wgt;
        e[3] += wgt;
    }
    let score = |k: usize| bins[(k + 23) % 24][3] * 0.5 + bins[k][3] + bins[(k + 1) % 24][3] * 0.5;
    let best = (0..24).max_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap_or(0);
    if score(best) < seen * 0.012 {
        return [-1.0; 3];
    }
    let e = bins[best];
    let c = [e[0] / e[3], e[1] / e[3], e[2] / e[3]];
    let mx = c[0].max(c[1]).max(c[2]).max(1e-3);
    c.map(|x| (x / mx).clamp(0.0, 1.0))
}

/// A [`vivid`] colour, or the skin's depth tint lifted toward the accent
/// where the cover has none (the visualizer light ramps from it to the
/// accent).
fn or_depth(c: [f32; 3]) -> [f32; 3] {
    if c[0] < 0.0 {
        let sk = skin::cur();
        rgb3(skin::mix(sk.tint, sk.accent, 0.1))
    } else {
        c
    }
}

/// Skin colours the visualizer / disc shaders take besides the accent:
/// `d3` = light end (peaks, sparkles, playheads), `d4` = third colour.
fn viz_colors() -> [[f32; 4]; 2] {
    let sk = skin::cur();
    let (h, a) = (rgb3(sk.accent_hi), rgb3(sk.viz_alt));
    [[h[0], h[1], h[2], 0.0], [a[0], a[1], a[2], 0.0]]
}

// --------------------------------------------------------------- easing ---

fn phase(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}
pub(super) fn smooth(x: f32) -> f32 {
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
    /// Centre cover: flow pose -> stage pose.
    pub c: f32,
    pub slide: f32,
    pub viz: f32,
    /// Caption: flow -> now playing.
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

/// Advance timeline, spin, analysis; returns the theatre amount when it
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
        np.an.update(np.tap.as_deref(), np.synth, dt, BANDS, playing);
        let tm = (now - np.t0).as_secs_f32();
        // Automatic gain: loud passages fill the height, quiet ones stay
        // calm (the gain is capped).
        let m = np.an.bars.iter().fold(0.0f32, |a, &b| a.max(b));
        np.agc += (m - np.agc) * k(if m > np.agc { 0.15 } else { 3.5 });
        np.agc_gain = (0.86 / np.agc.max(0.3)).clamp(1.0, 2.2);
        for (i, b) in np.bands.iter_mut().enumerate() {
            let lv = (np.an.bars.get(i).copied().unwrap_or(0.0) * np.agc_gain).min(1.0);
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
    let want = or_depth(s.np.album.as_ref().and_then(|a| s.tex.get(&a.key).map(|e| e.2)).unwrap_or([-1.0; 3]));
    let np = &mut s.np;
    for c in 0..3 {
        np.tint[c] += (want[c] - np.tint[c]) * k(0.5);
    }
    (np.theatre_t != th0).then(|| smooth(np.theatre_t))
}

/// Loudness history for the Aurora floor wave: a level sample every
/// `HIST_DT`, newest first (the newest one follows live).
const HIST_DT: f32 = 0.03;

fn history(np: &mut Np, dt: f32) {
    let sm = &np.an.samples;
    let tail = &sm[sm.len().saturating_sub(1024)..];
    let rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len().max(1) as f32).sqrt();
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

/// Constants and data texture for the visualizer and the disc.
pub(super) fn viz_data(s: &St, v: &View, nf: &NpFrame, st: &Stage, top: f32) -> (gpu::VizConsts, [f32; gpu::VIZ_DATA]) {
    let np = &s.np;
    let tm = (Instant::now() - np.t0).as_secs_f32();
    let acc = accent();
    // Tint: the cover's colour pulled a little toward the accent.
    let tint = [0, 1, 2].map(|c| np.tint[c] * 0.8 + acc[c] * 0.2);
    let w = np.style_w;
    let highs = np.bands[44..].iter().sum::<f32>() / (BANDS - 44) as f32;
    let (prog, ticks) = album_progress(np);
    let dr = st.ss * DISC_R;
    let dcx = st.scx + nf.slide * DISC_OUT * st.ss;
    // Key light up front to the upper left, drifting a little (the rainbow
    // stays with the light, not with the turning disc).
    let light = -0.75 + 0.12 * (tm * 0.11).sin();
    let mut c = gpu::VizConsts::default();
    c.v[0] = [tm % 3600.0, nf.viz, np.an.beat, np.an.level];
    c.v[1] = [w[0], w[1], w[2], 0.0];
    c.v[2] = [v.cx, st.scy, st.ss, top];
    c.v[3] = [tint[0], tint[1], tint[2], np.an.bass];
    c.v[4] = [acc[0], acc[1], acc[2], highs];
    c.v[5] = [np.ripples[0].0, np.ripples[1].0, np.ripples[2].0, np.ripples[3].0];
    c.v[6] = [np.ripples[0].1, np.ripples[1].1, np.ripples[2].1, np.ripples[3].1];
    // v7.y: flat skin (no atmosphere, floor reflection, sparkles or glows).
    c.v[7] = [np.hist_t / HIST_DT, if skin::is_flat() { 1.0 } else { 0.0 }, 0.0, 0.0];
    c.d[0] = [dcx, st.scy, dr, np.spin];
    c.d[1] = [prog, ticks.len() as f32, light, st.scx + st.ss / 2.0];
    c.d[2] = [st.scy - st.ss / 2.0, st.scy + st.ss / 2.0, 0.5, np.an.beat];
    [c.d[3], c.d[4]] = viz_colors();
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
    quad(out, [vq(v, x0, y0, [u0, w0], c), vq(v, x1, y0, [u1, w0], c), vq(v, x1, y1, [u1, w1], c), vq(v, x0, y1, [u0, w1], c)]);
}

/// The full-strip visualizer quad.
pub(super) fn viz_quad(s: &mut St, v: &View) {
    let first = s.verts.len();
    quad_uv(&mut s.verts, v, [0.0, 0.0, v.w as f32, v.h as f32], [0.0; 4], [1.0; 4]);
    push(s, Pass::Viz, None, first);
}

/// Disc (mode 0), its floor reflection (1) or its ring over the cover (2).
#[allow(clippy::too_many_arguments)]
fn disc(s: &mut St, v: &View, tex: &Arc<Tex>, st: &Stage, slide: f32, mode: u8, alpha: f32, horizon: f32) {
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
    push(s, Pass::Disc, Some(tex), first);
}

/// Stage: disc reflection, disc, album cover (cross-fading from the
/// previous album), the progress ring over the cover.
pub(super) fn draw_stage(s: &mut St, v: &View, nf: &NpFrame, st: &Stage, ph: &Arc<Tex>) {
    let tex_of = |s: &St, a: &Option<NpAlbum>| a.as_ref().and_then(|a| s.tex.get(&a.key).map(|e| e.0.clone())).unwrap_or_else(|| ph.clone());
    let cur = tex_of(s, &s.np.album);
    let prev = s.np.prev.as_ref().map(|_| tex_of(s, &s.np.prev));
    let x = smooth(s.np.xfade);
    let horizon = st.scy + st.ss / 2.0;
    if nf.slide > 0.001 {
        // Floor reflection of the disc (none on flat skins).
        if !skin::is_flat() {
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

fn solid(s: &mut St, v: &View, r: [f32; 4], c: [f32; 4]) {
    let first = s.verts.len();
    quad_uv(&mut s.verts, v, r, [0.0; 4], c);
    push(s, Pass::Solid, None, first);
}

/// Time row geometry: (line x0, line x1, centre y).
fn line_geom(v: &View) -> (f32, f32, f32) {
    let sr = v.slider;
    let w0 = 66.0 * px(1.0) as f32;
    (sr.left as f32 + w0, sr.right as f32 - w0, (sr.top + sr.bottom) as f32 / 2.0)
}

/// Caption fade-in of the now-playing caption and time row.
fn cap_alpha(nf: &NpFrame) -> f32 {
    if nf.cap > 0.5 {
        smooth(nf.cap * 2.0 - 1.0)
    } else {
        0.0
    }
}

/// Button geometry: size, top y, and the x of each wanted button.
fn buttons(s: &St, v: &View, nf: &NpFrame) -> (i32, i32, i32, Vec<(Btn, i32, f32)>) {
    let playing = s.np.seen_g.is_some() || s.np.visible();
    let (bw, bh, by) = (px(28.0), px(20.0), px(8.0));
    let bx = v.w - px(10.0) - bw;
    let mut want = Vec::new();
    if playing {
        want.push((Btn::Np, bx, 1.0));
    }
    if nf.cap > 0.0 {
        want.push((Btn::Theatre, bx - bw - px(6.0), nf.cap));
    }
    (bw, bh, by, want)
}

/// GPU part of the overlays (the progress line) and the hit areas; the
/// rest is the 2D layer ([`paint`]). Returns a key of what the 2D layer
/// shows, to repaint it when it changes.
pub(super) fn overlays(s: &mut St, v: &View, nf: &NpFrame) -> u64 {
    let (bw, bh, by, want) = buttons(s, v, nf);
    s.np.hit_btns = want.iter().map(|&(b, x, _)| (b, [x as f32, by as f32, (x + bw) as f32, (by + bh) as f32])).collect();
    let a = cap_alpha(nf);
    let len = app::with(|a| a.length_s).unwrap_or(0.0);
    if a > 0.0 {
        // Progress line where the slider was.
        let (lx0, lx1, yc) = line_geom(v);
        let k = px(1.0) as f32;
        let f = if len > 0.0 { (s.np.pos / len).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let acc = accent();
        let lw = (lx1 - lx0).max(0.0);
        let hx = lx0 + lw * f;
        solid(s, v, [lx0, yc - k, lx1, yc + k], [1.0, 1.0, 1.0, 0.13 * a]);
        solid(s, v, [lx0, yc - 3.0 * k, hx, yc + 3.0 * k], [acc[0], acc[1], acc[2], 0.16 * a]);
        solid(s, v, [lx0, yc - k, hx, yc + k], [acc[0] * 0.6 + 0.4, acc[1] * 0.6 + 0.4, acc[2] * 0.6 + 0.4, a]);
        let hi = rgb3(skin::cur().accent_hi);
        solid(s, v, [hx - 2.0 * k, yc - 3.0 * k, hx + 2.0 * k, yc + 3.0 * k], [hi[0], hi[1], hi[2], a]);
        s.np.hit_line = [lx0, v.slider.top as f32 - 4.0 * k, lx1, v.slider.bottom as f32 + 4.0 * k];
    } else {
        s.np.hit_line = [0.0; 4];
    }
    if s.np.toast.is_some_and(|t| t.1.elapsed() > TOAST) {
        s.np.toast = None;
    }
    // What the 2D layer shows.
    let q = |x: f32| (x * 64.0).round() as i32;
    let (title, sub) = caption(s);
    let times = if a > 0.0 { [fmt(s.np.pos), format!("-{}", fmt(len - s.np.pos))] } else { Default::default() };
    let toast = s.np.toast.map(|(i, at)| (i, q(toast_alpha(at, nf.cap))));
    let btns: Vec<(Btn, bool, bool, i32)> = want.iter().map(|&(b, _, al)| (b, s.np.hover == Some(b), btn_on(s, b), q(al))).collect();
    key_of((q(a), q(nf.cap), title, sub, times, toast, btns, v.w))
}

fn toast_alpha(at: Instant, cap: f32) -> f32 {
    let e = at.elapsed().as_secs_f32();
    smooth(e / 0.2) * (1.0 - smooth((e - 1.2) / 0.6)) * cap
}

fn btn_on(s: &St, b: Btn) -> bool {
    match b {
        Btn::Np => s.np.on,
        Btn::Theatre => s.np.theatre,
    }
}

fn key_of(v: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn fmt(secs: f64) -> String {
    app::fmt_time(secs.max(0.0) as u64)
}

/// Caption: title and artist / album of the playing track (or the album
/// on stage).
fn caption(s: &St) -> (String, String) {
    let info = app::with(|a| a.cur_row.as_ref().map(|r| (r.title.clone(), r.artist.clone(), r.album.clone()))).flatten();
    let alb = s.np.album.as_ref().and_then(|a| s.cat.as_ref().and_then(|c| c.albums.get(a.g as usize)).map(|e| (e.album.clone(), e.artist.clone())));
    match (info, alb) {
        (Some((t, ar, al)), _) => {
            let sub = match (ar.is_empty(), al.is_empty()) {
                (false, false) => format!("{ar} \u{b7} {al}"),
                (false, true) => ar,
                (true, false) => al,
                _ => String::new(),
            };
            (if t.is_empty() { "Unknown Title".to_string() } else { t }, sub)
        }
        (None, Some((al, ar))) => (al, ar),
        _ => (String::new(), String::new()),
    }
}

/// Regions of the 2D layer Now Playing draws in.
pub(super) fn regions(v: &View) -> [RECT; 3] {
    [
        // Caption and time row (the flow caption and slider).
        RECT::new(0, v.caption_y - px(2.0), v.w, v.h),
        // Buttons.
        RECT::new(v.w - px(90.0), 0, v.w, px(40.0)),
        // Style toast.
        RECT::new(0, 0, px(190.0), px(36.0)),
    ]
}

/// The 2D layer: caption, time row, buttons and the style toast.
pub(super) fn paint(s: &St, v: &View, c: &mut Canvas) {
    let nf = params(s);
    let sk = skin::cur();
    let a = cap_alpha(&nf);
    if a > 0.0 && nf.vis {
        let (title, sub) = caption(s);
        let flags = dt::CENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX;
        let (font_b, font_n) = (skin::font(Font::LcdTitle), skin::font(Font::Normal));
        let len = app::with(|a| a.length_s).unwrap_or(0.0);
        let pos = s.np.pos;
        c.faded(a, |c| {
            let mut r1 = RECT::new(px(12.0), v.caption_y + px(2.0), v.w - px(12.0), v.caption_y + px(19.0));
            c.text(&title, &mut r1, sk.caption_text, font_b, flags);
            let mut r2 = RECT::new(px(12.0), v.caption_y + px(19.0), v.w - px(12.0), v.caption_y + px(35.0));
            c.text(&sub, &mut r2, sk.dim, font_n, flags);
            // Times (seven-segment, LCD colours) either side of the line.
            let (lx0, lx1, yc) = line_geom(v);
            let dh = px(11.0) as f32;
            let gap = 8.0 * px(1.0) as f32 + px(3.0) as f32;
            let el = fmt(pos);
            let tw = skin::Skin::seven_seg_width(&el, dh);
            sk.seven_seg(c, &el, (lx0 - gap - tw).round(), (yc - dh / 2.0).round(), dh);
            sk.seven_seg(c, &format!("-{}", fmt(len - pos)), (lx1 + gap).round(), (yc - dh / 2.0).round(), dh);
        });
    }
    let (bw, bh, by, want) = buttons(s, v, &nf);
    for (b, x, al) in want {
        let (hot, on) = (s.np.hover == Some(b), btn_on(s, b));
        c.faded(al, |c| draw_button(c, b, hot, on, x as f32, by as f32, bw as f32, bh as f32));
    }
    if let Some((i, at)) = s.np.toast {
        let a = toast_alpha(at, nf.cap);
        let font = skin::font(Font::Big);
        c.faded(a, |c| {
            let mut r = RECT::new(px(16.0), px(8.0), px(180.0), px(30.0));
            c.text(STYLES[i], &mut r, sk.lcd_text, font, dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX);
        });
    }
}

/// Small glossy pill with an icon: equalizer (now playing), mini flow (back
/// to the flow), screen corners (theatre).
#[allow(clippy::too_many_arguments)]
fn draw_button(g: &mut Canvas, b: Btn, hot: bool, on: bool, x: f32, y: f32, w: f32, h: f32) {
    let sk = skin::cur();
    let accent = sk.accent;
    let tm = |c: COLORREF| argb(skin::mix(c, sk.tint_deep, 0.18));
    let k = px(1.0) as f32;
    let r = h / 2.0;
    let glow = if hot {
        90
    } else if b == Btn::Np && !on {
        60
    } else {
        30
    };
    g.rrect_a(x - 4.0 * k, y - 4.0 * k, w + 8.0 * k, h + 8.0 * k, r + 4.0 * k, Fill::Glow(ca(accent, glow), ca(accent, 0), 0.55), None);
    let edge = if hot || (b == Btn::Np && !on) || (b == Btn::Theatre && on) { ca(accent, 230) } else { tm(rgb(0x40, 0x44, 0x46)) };
    g.rrect_a(x, y, w, h, r, Fill::Stops([(0.0, tm(rgb(0x40, 0x42, 0x44))), (0.5, tm(rgb(0x1F, 0x21, 0x22))), (0.5, tm(rgb(0x0F, 0x11, 0x11))), (1.0, tm(rgb(0x18, 0x1A, 0x1B)))]), Some(edge));
    g.rrect_a(x + 2.0 * k, y + 1.0 * k, w - 4.0 * k, h * 0.42, r * 0.8, Fill::VA(wa(50), wa(6)), None);
    let soft = skin::mix(accent, sk.accent_hi, 0.5);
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
pub(super) fn playing_album(s: &St) -> Option<u32> {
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
    s.np.last = None;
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
}

pub(super) fn cycle_style(s: &mut St) {
    s.np.style = (s.np.style + 1) % STYLES.len();
    s.np.toast = Some((s.np.style, Instant::now()));
}

pub(super) fn toggle_theatre(s: &mut St) {
    s.np.theatre = !s.np.theatre;
}

/// 200 ms tick: album changes, idle entry, stop. Returns (redraw, flow
/// index to centre quietly).
pub(super) fn tick(s: &mut St) -> (bool, Option<usize>) {
    let mut redraw = false;
    let mut centre = None;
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
            if s.np.album.as_ref().is_none_or(|a| a.g != g) {
                if was.is_some() {
                    s.np.prev = s.np.album.take();
                    s.np.xfade = 0.0;
                }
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
        if !s.np.on && s.np.t == 0.0 && playing && centred && !s.np.idle_block && s.np.last_input.elapsed() >= IDLE_ENTER {
            enter(s, g);
            redraw = true;
        }
    }
    (redraw, centre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_staggers_from_the_centre_out() {
        assert_eq!(sweep(0.0, 1.0), 0.0);
        assert!(sweep(0.3, 1.0) > sweep(0.3, 5.0));
        assert!((sweep(T_IN, 8.0) - 1.0).abs() < 1e-4, "everything is gone at the end");
    }

    #[test]
    fn vivid_finds_the_colour_and_skips_grey() {
        let red: Vec<u8> = (0..64 * 64).flat_map(|_| [20u8, 30, 220, 255]).collect();
        let c = vivid(64, 64, &red);
        assert!(c[0] > 0.9 && c[1] < 0.3 && c[2] < 0.3, "{c:?}");
        let grey: Vec<u8> = (0..64 * 64).flat_map(|_| [128u8, 128, 128, 255]).collect();
        assert_eq!(vivid(64, 64, &grey), [-1.0; 3]);
    }

    #[test]
    fn timeline_runs_in_and_out() {
        let mut s = St::default();
        s.np.on = true;
        let t0 = Instant::now();
        s.np.last = Some(t0);
        let mut t = t0;
        for _ in 0..120 {
            t += Duration::from_millis(16);
            step(&mut s, t);
        }
        assert_eq!(s.np.t, T_IN);
        s.np.on = false;
        for _ in 0..120 {
            t += Duration::from_millis(16);
            step(&mut s, t);
        }
        assert_eq!(s.np.t, 0.0);
        assert!(!s.np.visible());
    }
}
