// Album Flow shaders (WGSL), ported from the Win32 build's shaders.hlsl.
//
// Normal flow: backdrop, covers, reflections, overlays.
// Now Playing: a full-strip visualizer (additive light), the spinning disc
// with its progress ring, solid-colour quads (progress line). Vertices arrive in
// clip space with perspective (w = depth), so covers are perspective
// correct; the fragment position is in pixels (y down).

struct C {
    g0: vec4<f32>, // width, height, reflections stop y, horizon y (cover bottom)
    g1: vec4<f32>, // centre x, half width, edge-fade width, reflection length
    g2: vec4<f32>, // reflection start opacity, now-playing amount
    g3: vec4<f32>, // backdrop colour multipliers (skin); w = flat skin
};

// Now Playing constants.
struct Vz {
    v0: vec4<f32>, // time (s), viz opacity, beat pulse, level
    v1: vec4<f32>, // style weights: skyline, halo, aurora; lite
    v2: vec4<f32>, // focus x, focus y, cover size (px), bars top y
    v3: vec4<f32>, // tint rgb, bass
    v4: vec4<f32>, // accent rgb, highs
    v5: vec4<f32>, // ripple ages (s)
    v6: vec4<f32>, // ripple strengths
    v7: vec4<f32>, // level history scroll (fraction of a step), flat skin
    d0: vec4<f32>, // disc centre x, y, radius (px), spin (rad)
    d1: vec4<f32>, // album progress, tick count, key light azimuth, cover right x
    d2: vec4<f32>, // cover top y, cover bottom y, ring-over-cover opacity, ring pulse
    d3: vec4<f32>, // skin light-end colour; disc speed (rad/s)
    d4: vec4<f32>, // skin third colour; label radius (0 = 0.64)
};

@group(0) @binding(0) var<uniform> c: C;
@group(0) @binding(1) var<uniform> vz: Vz;
// Visualizer data: [0,64) bands, [64,128) peak caps, [128,256) level
// history (newest first), [256,288) track starts (album fraction),
// [288,320) smooth 32-point spectrum envelope.
@group(0) @binding(2) var vd: texture_2d<f32>;
@group(1) @binding(0) var tx: texture_2d<f32>;
@group(2) @binding(0) var sm: sampler;

struct VIn {
    @location(0) p: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) aux: vec2<f32>,
    @location(3) col: vec4<f32>,
    @location(4) e: vec4<f32>,
};

struct P {
    @builtin(position) p: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) uv: vec2<f32>,
    @location(1) aux: vec2<f32>,
    @location(2) col: vec4<f32>,
    @location(3) e: vec4<f32>,
};

@vertex fn vs(i: VIn) -> P {
    var o: P;
    o.p = i.p;
    o.uv = i.uv;
    o.aux = i.aux;
    o.col = i.col;
    o.e = i.e;
    return o;
}

fn edge(x: f32) -> f32 { return clamp((c.g1.y - abs(x - c.g1.x)) / c.g1.z, 0.0, 1.0); }

@fragment fn ps_bg(i: P) -> @location(0) vec4<f32> {
    let y = floor(i.p.y);
    var t: f32;
    if (y < c.g0.w) {
        let a = y / c.g0.w;
        t = a * a * a * 10.0;
    } else {
        let a = max(1.0 - (y - c.g0.w) / max(c.g0.y - c.g0.w, 1.0), 0.0);
        t = a * a * 10.0;
    }
    if (c.g3.w > 0.5) { t = 6.0; } // flat: an even backdrop, no horizon glow
    return vec4<f32>(floor(min(t * c.g3.rgb, vec3<f32>(255.0))) / 255.0, 1.0);
}

// Cover face: edge fade x brightness; in Now Playing the edge fade and the
// vertex alpha make it transparent instead of black (premultiplied).
@fragment fn ps_cover(i: P) -> @location(0) vec4<f32> {
    let s = textureSample(tx, sm, i.uv);
    let e = edge(i.p.x);
    let a = i.col.a * mix(1.0, e, c.g2.y);
    return vec4<f32>(s.rgb * (e * i.aux.x * i.col.a), a);
}

@fragment fn ps_refl(i: P) -> @location(0) vec4<f32> {
    let s = textureSample(tx, sm, i.uv);
    if (c.g0.z - i.p.y < 0.0) { discard; }
    let k = 1.0 - clamp(i.aux.y / c.g1.w, 0.0, 1.0);
    let op = c.g2.x * k * k * edge(i.p.x) * i.aux.x * i.col.a;
    let a = mix(i.col.a, op / max(c.g2.x, 0.001), c.g2.y);
    return vec4<f32>(s.rgb * op, a);
}

@fragment fn ps_tex(i: P) -> @location(0) vec4<f32> { return textureSample(tx, sm, i.uv) * i.col.a; }

// White text coverage (premultiplied), tinted with the vertex colour.
@fragment fn ps_tint(i: P) -> @location(0) vec4<f32> {
    let s = textureSample(tx, sm, i.uv);
    return vec4<f32>(s.rgb * i.col.rgb, s.a) * i.col.a;
}

@fragment fn ps_solid(i: P) -> @location(0) vec4<f32> { return vec4<f32>(i.col.rgb * i.col.a, i.col.a); }

// Rounded box by signed distance: uv = position (px) from the centre, aux =
// half size, e = (corner radius, softness, ring width (0 = filled), -).
@fragment fn ps_shape(i: P) -> @location(0) vec4<f32> {
    let r = min(i.e.x, min(i.aux.x, i.aux.y));
    let q = abs(i.uv) - i.aux + r;
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    let s = max(i.e.y, 0.5);
    var a: f32;
    if (i.e.z > 0.0) {
        let dd = abs(d + i.e.z * 0.5) - i.e.z * 0.5;
        a = 1.0 - smoothstep(-s, s, dd);
    } else {
        let t = clamp(0.5 - d / (2.0 * s), 0.0, 1.0);
        a = select(t, t * t * (3.0 - 2.0 * t), i.e.y > 0.75);
    }
    a = a * i.col.a;
    return vec4<f32>(i.col.rgb * a, a);
}

// Cover art: brightness, a diagonal glint sweeping across (e.x = band
// position along the diagonal, e.y = strength) and a glossy top sheen (e.z).
@fragment fn ps_art(i: P) -> @location(0) vec4<f32> {
    var e = i.e;
    if (c.g3.w > 0.5) { e.y = 0.0; e.z = 0.0; } // flat skin: no glint or sheen
    var col = textureSample(tx, sm, i.uv).rgb * i.aux.x;
    let t = (i.uv.x + i.uv.y) * 0.5;
    let b = t - e.x;
    col = col + exp(-b * b / 0.0035) * e.y * vec3<f32>(1.0);
    let sh = clamp(1.0 - i.uv.y * 2.2, 0.0, 1.0);
    col = col + e.z * sh * sh * 0.18;
    return vec4<f32>(col * i.col.a, i.col.a);
}

// ------------------------------------------------------------ visualizer ---

fn ld_(i: i32) -> f32 { return textureLoad(vd, vec2<i32>(i, 0), 0).r; }
fn spec(i: i32) -> f32 { return ld_(clamp(i, 0, 63)); }
fn peakv(i: i32) -> f32 { return ld_(64 + clamp(i, 0, 63)); }
fn tickv(i: i32) -> f32 { return ld_(256 + i); }

fn specs(x0: f32) -> f32 {
    let x = clamp(x0, 0.0, 63.0);
    let f0 = floor(x);
    let f = x - f0;
    let i = i32(f0);
    return mix(spec(i), spec(i + 1), f * f * (3.0 - 2.0 * f));
}

fn lerpd(base: i32, n: i32, x0: f32) -> f32 {
    let x = clamp(x0, 0.0, f32(n) - 1.0);
    let f0 = floor(x);
    let f = x - f0;
    let i = i32(f0);
    let a = ld_(base + i);
    let b = ld_(base + min(i + 1, n - 1));
    return mix(a, b, f * f * (3.0 - 2.0 * f));
}
fn hist(x: f32) -> f32 { return lerpd(128, 128, x); }
fn envs(x: f32) -> f32 { return lerpd(288, 32, x); }
fn peaks(x: f32) -> f32 { return lerpd(64, 64, x); }

fn hash(p: vec2<f32>) -> f32 { return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453); }

// Low -> high: cover tint, skin accent, its light end.
fn ramp(t: f32) -> vec3<f32> {
    let k = mix(vz.v3.rgb * 0.85, vz.v4.rgb, saturate(t * 1.5));
    return mix(k, vz.d3.rgb, saturate((t - 0.66) * 2.6));
}

// (a) Skyline: a mirrored spectrum of glowing LCD bars, bass behind the cover.
fn skyline(p: vec2<f32>, yy: f32, H: f32, soft: f32) -> vec3<f32> {
    let pitch = max(c.g0.x * 0.5 / 64.0, 4.0);
    let d = abs(p.x - vz.v2.x);
    let i = i32(floor(d / pitch));
    let bw = pitch * 0.56;
    let R = (4.0 + 9.0 * vz.v0.w) * soft;
    let t = saturate(yy / H);
    let seg = 0.62 + 0.38 * step(1.25, max(yy, 0.0) % 4.0);
    var acc = vec3<f32>(0.0);
    for (var k = -1; k <= 1; k++) {
        let j = i + k;
        if (j >= 0 && j <= 63) {
            let e = spec(j);
            let h = H * e;
            let dx = max(abs(d - (f32(j) + 0.5) * pitch) - bw * 0.5, 0.0);
            let dy = max(yy - h, 0.0);
            let core = saturate(1.0 - dx / soft) * saturate(h - yy + 0.5) * step(0.0, yy);
            acc += ramp(t) * core * seg * 1.1;
            let gl = exp(-(dx * dx + dy * dy) / (R * R)) * (1.0 - vz.v7.y);
            acc += ramp(min(e + 0.15, 1.0)) * gl * (0.18 + 0.5 * e);
            let pk = peakv(j);
            let pd = abs(yy - H * pk - 1.0);
            let on = step(0.025, pk);
            acc += vz.d3.rgb * saturate(1.4 - pd / soft) * saturate(1.0 - dx / soft) * on * 0.9;
            acc += vz.v4.rgb * exp(-pd * pd / (10.0 * soft * soft)) * saturate(1.0 - dx / (3.0 * soft)) * on * 0.22 * (1.0 - vz.v7.y);
        }
    }
    return acc;
}

// Skyline for software rasterizers: own bar only, one glow term.
fn skyline_lite(p: vec2<f32>, yy: f32, H: f32) -> vec3<f32> {
    let pitch = max(c.g0.x * 0.5 / 64.0, 4.0);
    let d = abs(p.x - vz.v2.x);
    let j = min(i32(floor(d / pitch)), 63);
    let e = spec(j);
    let h = H * e;
    let dx = max(abs(d - (f32(j) + 0.5) * pitch) - pitch * 0.28, 0.0);
    let t = saturate(yy / H);
    let core = saturate(1.0 - dx) * saturate(h - yy + 0.5) * step(0.0, yy);
    let gl = saturate(1.0 - max(yy - h, 0.0) / 14.0) * saturate(1.0 - dx / 4.0) * step(0.0, yy);
    let pd = abs(yy - H * peakv(j) - 1.0);
    return ramp(t) * core + ramp(e) * gl * 0.25 + vz.d3.rgb * saturate(1.4 - pd) * saturate(1.0 - dx) * step(0.025, peakv(j));
}

// (b) Halo: a radial spectrum ring around the stage (an ellipse: the strip
// is wide) with a soft body, a peak ring, slow light rays, and rings
// rippling out on each beat.
fn halo(p: vec2<f32>, s: f32) -> vec3<f32> {
    let q = (p - vz.v2.xy) / vec2<f32>(1.45, 0.62);
    let r = length(q);
    let ang = atan2(q.x, -q.y);
    let u = saturate((abs(ang) / 3.14159 - 0.08) / 0.84);
    let e = mix(envs(u * 31.0), specs(u * 63.0), 0.18);
    let R0 = s * (0.82 + 0.05 * vz.v0.z);
    let span = s * 0.8;
    let R = R0 + span * e;
    let t = saturate((r - R0) / span);
    var acc = vec3<f32>(0.0);
    // Body: glow filling the ring out to the spectrum edge.
    let inside = saturate((R - r) / 3.0) * saturate((r - R0) / 2.0 + 1.0);
    acc += ramp(t * 0.85) * inside * (0.1 + 0.32 * t * t);
    let de = r - R;
    acc += ramp(min(e + 0.3, 1.0)) * exp(-de * de / 3.5) * 0.9;
    acc += vz.v4.rgb * exp(-abs(de) / 11.0) * (0.1 + 0.3 * e);
    let pk = peaks(u * 63.0);
    let dp = r - (R0 + span * pk);
    acc += vz.d3.rgb * exp(-dp * dp / 1.4) * 0.4 * step(0.025, pk);
    let db = r - R0;
    acc += mix(vz.v3.rgb, vz.v4.rgb, 0.6) * (exp(-db * db / 2.0) * 0.75 + exp(-abs(db) / 16.0) * 0.14);
    // Rays turning slowly, swelling with the bass.
    let ray = pow(0.5 + 0.5 * cos(ang * 14.0 + vz.v0.x * 0.25), 10.0) * pow(0.5 + 0.5 * cos(ang * 5.0 - vz.v0.x * 0.17), 3.0);
    acc += mix(vz.v3.rgb, vz.v4.rgb, 0.5) * ray * exp(-max(r - R0, 0.0) / (s * 0.9)) * step(R0, r) * (0.05 + 0.22 * vz.v3.w);
    for (var k = 0; k < 4; k++) {
        let age = vz.v5[k];
        let rr = R0 + age * s * 2.0;
        let dr = r - rr;
        let w = 3.0 + age * 30.0;
        acc += mix(vz.v4.rgb, vz.v3.rgb, 0.35) * exp(-dr * dr / (w * w)) * vz.v6[k] * exp(-age * 1.4) * 0.5;
    }
    return acc;
}

// (c) Aurora: luminous ribbons drifting across the strip, shaped by the
// spectrum envelope, with shimmering curtains rising from them.
fn aurora(p: vec2<f32>, H: f32, fy: f32) -> vec3<f32> {
    let tm = vz.v0.x;
    let nx = abs(p.x - vz.v2.x) / (c.g0.x * 0.5);
    let e = envs(nx * 31.0);
    var acc = vec3<f32>(0.0);
    for (var k = 0; k < 3; k++) {
        let fk = f32(k);
        let base = fy - H * (0.26 + 0.17 * fk);
        let wv = 0.6 * sin(p.x * (0.0042 + 0.0014 * fk) + tm * (0.42 + 0.18 * fk) + fk * 2.1)
               + 0.4 * sin(p.x * (0.0105 - 0.002 * fk) - tm * (0.65 + 0.15 * fk) + fk);
        let amp = H * (0.05 + 0.3 * e) * (1.0 - 0.2 * fk);
        let y = base - amp * wv;
        let dy = p.y - y;
        var col = vz.v4.rgb;
        if (k == 1) { col = mix(vz.v3.rgb, vz.v4.rgb, 0.15); }
        if (k == 2) { col = mix(vz.d4.rgb, vz.v4.rgb, 0.25); }
        let w = 1.5 + 0.8 * fk;
        let core = exp(-dy * dy / (w * w)) * (0.7 - 0.12 * fk);
        let sft = exp(-abs(dy) / (8.0 + 12.0 * e)) * 0.16;
        // Curtains: fine vertical streaks drifting along, fading upward.
        let up = -dy;
        let x = p.x + fk * 137.0;
        var streak = 0.5 + 0.22 * sin(x * 0.131 + tm * 1.9) + 0.18 * sin(x * 0.317 - tm * 2.6) + 0.1 * sin(x * 0.057 + tm * 0.7);
        streak = streak * streak * 1.6;
        let reach = H * (0.16 + 0.34 * e);
        let curtain = saturate(up / 4.0) * exp(-max(up, 0.0) / reach) * streak * (0.1 + 0.42 * e);
        acc += col * (core + sft + curtain);
    }
    return acc;
}

// Aurora: the loudness of the last seconds as a thin ribbon lying on the
// floor, flowing out from the stage to both edges.
fn floorwave(p: vec2<f32>, fy: f32, H: f32) -> vec3<f32> {
    let nx = abs(p.x - vz.v2.x) / (c.g0.x * 0.5);
    let a = hist(nx * 127.0 - vz.v7.x);
    let half_h = 0.6 + a * a * H * 0.07;
    let d = abs(p.y - fy) - half_h;
    let fade = 1.0 - smoothstep(0.7, 1.0, nx);
    let col = mix(vz.v4.rgb, vz.d3.rgb, 0.3 * a);
    let ed = exp(-d * d / 1.2) * 0.5;
    let fl = saturate(-d) * 0.07;
    let glow = exp(-max(d, 0.0) / 7.0) * 0.08 * (1.0 - vz.v7.y);
    return col * (ed + fl + glow) * fade;
}

// Drifting sparkles (two layers of hashed cells), twinkling with the highs.
fn sparkles(p: vec2<f32>, amount: f32) -> vec3<f32> {
    var acc = vec3<f32>(0.0);
    for (var l = 0; l < 2; l++) {
        let fl = f32(l);
        let cell = select(41.0, 23.0, l == 0);
        let vel = select(vec2<f32>(-6.0, -3.5), vec2<f32>(-11.0, -6.0), l == 0);
        let q = p - vel * vz.v0.x;
        let id = floor(q / cell);
        let f = q - id * cell;
        let h1 = hash(id + fl * 17.0);
        let h2 = hash(id + 3.1 + fl * 5.0);
        let h3 = hash(id + 7.7 + fl * 2.0);
        let cc = vec2<f32>(h1, h2) * (cell - 6.0) + 3.0;
        let d2 = dot(f - cc, f - cc);
        let tw = 0.5 + 0.5 * sin(vz.v0.x * (0.8 + 2.5 * h3) + h1 * 40.0);
        let sz = 0.6 + 1.0 * h3;
        acc += mix(vz.v4.rgb, vz.d3.rgb, h2) * exp(-d2 / (sz * sz)) * tw * step(0.45, h3) * (0.5 + vz.v4.w);
    }
    return acc * amount;
}

// Light behind the cover and on the floor, swelling with the bass / beats.
fn atmosphere(p: vec2<f32>, s: f32, fy: f32) -> vec3<f32> {
    let q = (p - vz.v2.xy) / vec2<f32>(s * 1.7, s * 0.95);
    var k = mix(vz.v3.rgb, vz.v4.rgb, 0.35) * exp(-dot(q, q)) * (0.09 + 0.22 * vz.v3.w + 0.3 * vz.v0.z);
    let dl = p.y - fy;
    let hx = exp(-abs(p.x - vz.v2.x) / (c.g0.x * 0.3));
    k += mix(vz.v4.rgb, vz.v3.rgb, 0.3) * (exp(-dl * dl / 10.0) * 0.6 + exp(-abs(dl) / 22.0) * 0.25) * hx * (0.12 + 0.6 * vz.v0.z);
    return k;
}

@fragment fn ps_viz(i: P) -> @location(0) vec4<f32> {
    let p = i.p.xy;
    let fy = c.g0.w;
    let H = max(fy - vz.v2.w, 8.0);
    let s = vz.v2.z;
    let lite = vz.v1.w;
    if (lite > 0.5) {
        var l = vec3<f32>(0.0);
        if (p.y <= fy) { l = skyline_lite(p, fy - p.y, H); }
        let dl = p.y - fy;
        l += vz.v4.rgb * saturate(1.0 - abs(dl) / 3.0) * (0.15 + 0.5 * vz.v0.z);
        return vec4<f32>(l * vz.v0.y, 0.0);
    }
    let flatsk = vz.v7.y;
    var col = vec3<f32>(0.0);
    if (flatsk <= 0.5) { col = atmosphere(p, s, fy); }
    var pm = p;
    var rf = 1.0;
    var soft = 1.0;
    if (p.y > fy) {
        // Glossy floor: the scene mirrored, dimmer and softer, fading out.
        let dd = p.y - fy;
        rf = select(0.3 * exp(-dd / max(H * 0.3, 8.0)), 0.0, flatsk > 0.5);
        pm = vec2<f32>(p.x, fy - dd);
        soft = 1.8;
    }
    if (rf > 0.002) {
        var st = vec3<f32>(0.0);
        if (vz.v1.x > 0.002) { st += skyline(pm, fy - pm.y, H, soft) * vz.v1.x; }
        if (vz.v1.y > 0.002) { st += halo(pm, s) * vz.v1.y; }
        if (vz.v1.z > 0.002) { st += aurora(pm, H, fy) * vz.v1.z; }
        if (flatsk < 0.5) { st += sparkles(pm, 0.25 + 0.75 * vz.v1.z); }
        col += st * rf;
    }
    if (vz.v1.z > 0.002) { col += floorwave(p, fy, H) * vz.v1.z; }
    col *= vz.v0.y;
    col = 1.0 - exp(-col * 1.1);
    col += (hash(p + fract(vz.v0.x)) - 0.5) / 255.0;
    return vec4<f32>(max(col, vec3<f32>(0.0)), 0.0);
}

// ------------------------------------------------------------------ disc ---
//
// A compact disc, drawn on a screen-aligned quad (uv = position in disc
// radii, rim at 1). Disc frame: x right, y down, z toward the eye.
// Radii (of 60 mm): spindle hole 7.5 mm, clear polycarbonate hub with the
// stacking ring, the metal starting in a smooth mirror band, the printed
// label (the album art, out to d4.w or 0.64), the data area (lead-in at
// 23 mm, program to ~57.7 mm) and the clear outer rim.
//
// Lit by a soft key light (azimuth d1.z, measured clockwise from up, in
// front of and above the disc) and a small fill light opposite. The
// rainbow is real diffraction off the spiral track, so it stays put
// relative to the lights while the label and the surface turn under it.
// d3.w = angular speed (rad/s) for motion blur (0 = none).

const R_HOLE: f32 = 0.125;
const R_STACK: f32 = 0.243;
const R_METAL: f32 = 0.282;
const R_LABEL0: f32 = 0.306;
const R_LEADIN: f32 = 0.383;
const R_PROG0: f32 = 0.4167;
const R_DATA1: f32 = 0.962;
const R_EDGE: f32 = 0.984;
const EYE: f32 = 3.5;

fn bump3(x: vec3<f32>, y: vec3<f32>) -> vec3<f32> { return saturate(1.0 - x * x - y); }

// Visible spectrum, nm -> RGB (Zucconi's six-bump fit); dark outside
// ~400..700 nm.
fn spectral(w: f32) -> vec3<f32> {
    let x = (w - 400.0) / 300.0;
    return bump3(vec3<f32>(3.54585, 2.93225, 2.41594) * (x - vec3<f32>(0.69549, 0.49228, 0.27700)), vec3<f32>(0.02313, 0.15225, 0.52608))
         + bump3(vec3<f32>(3.90307, 3.21183, 3.96587) * (x - vec3<f32>(0.11749, 0.86755, 0.66078)), vec3<f32>(0.84897, 0.88445, 0.73949));
}

// The spectrum averaged over w +- hw (the pixel's footprint): three taps
// while a band is wider than a pixel, its mean colour once it is not.
fn spectral_aa(w: f32, hw: f32) -> vec3<f32> {
    let s = (spectral(w - hw * 0.6) + spectral(w) + spectral(w + hw * 0.6)) * (1.0 / 3.0);
    let vis = saturate((min(w + hw, 700.0) - max(w - hw, 400.0)) / max(2.0 * hw, 1.0));
    return mix(s, vec3<f32>(0.33, 0.3, 0.3) * vis, saturate(hw / 90.0 - 0.3));
}

// Grating coordinates for a light at L: (radial, tangential) components of
// (to eye - from light).
fn grating(q: vec2<f32>, g: vec2<f32>, L: vec3<f32>) -> vec2<f32> {
    let p = vec3<f32>(q, 0.0);
    let o = normalize(vec3<f32>(0.0, 0.0, EYE) - p);
    let l = normalize(p - L);
    let h = o.xy - l.xy;
    return vec2<f32>(dot(h, g), dot(h, vec2<f32>(-g.y, g.x)));
}

// Orders 1..3 off a 1.6 um pitch, the wedge widened by the light's size
// `sz` and by the pixel footprint `fw` (energy kept).
fn rainbow(rt: vec2<f32>, fw: vec2<f32>, sz: f32, lite: bool) -> vec3<f32> {
    let s = sqrt(sz * sz + fw.y * fw.y);
    let wedge = exp(-rt.y * rt.y / (s * s)) * (sz / s);
    let rho = abs(rt.x);
    var acc = vec3<f32>(0.0);
    if (wedge > 0.004) {
        for (var m = 1; m <= 3; m++) {
            let fm = f32(m);
            let lam = 1600.0 * rho / fm;
            let hw = 1600.0 * fw.x / fm * 0.5;
            var k = spectral_aa(lam, hw);
            if (lite) { k = spectral(lam); }
            var wt = 0.36;
            if (m == 1) { wt = 1.0; } else if (m == 2) { wt = 0.62; }
            acc += k * wt;
        }
    }
    return acc * wedge;
}

// Band-limited radial value noise (concentric texture that cannot moire:
// it fades out before its rings get finer than ~2 px).
fn rnoise(r: f32, f: f32, px: f32) -> f32 {
    let x = r * f;
    let i0 = floor(x);
    var t = x - i0;
    t = t * t * (3.0 - 2.0 * t);
    let n = mix(hash(vec2<f32>(i0, 3.7)), hash(vec2<f32>(i0 + 1.0, 3.7)), t) - 0.5;
    return n * saturate(1.6 - f * px * 3.2);
}

// Progress ring just outside the rim: dim track, lit arc to the album
// position, tick marks at track starts, a glowing head.
fn ring(r: f32, a01: f32, px: f32) -> vec4<f32> {
    let Rr = 1.0 + 7.0 * px;
    let dr = (r - Rr) / px;
    let prog = vz.d1.x;
    let circ = 6.28318 * Rr / px;
    let lit = saturate((prog - a01) * circ + 0.5);
    let ln = saturate(1.25 - abs(dr));
    let pulse = 0.55 + 0.45 * vz.d2.w;
    var acc = vz.v4.rgb * ln * 0.2;
    let hi = mix(vz.v4.rgb, vec3<f32>(1.0), 0.72);
    acc += mix(vz.v4.rgb, hi, 0.45) * ln * lit;
    acc += vz.v4.rgb * exp(-dr * dr / 18.0) * lit * 0.5 * pulse;
    let n = i32(vz.d1.y);
    for (var k = 0; k < 32; k++) {
        if (k >= n) { break; }
        let f = tickv(k);
        let da = abs(fract(a01 - f + 0.5) - 0.5) * circ;
        let tk = saturate(1.1 - da) * saturate(4.5 - abs(dr));
        acc += hi * tk * select(0.4, 1.0, f <= prog);
    }
    let ha = abs(fract(a01 - prog + 0.5) - 0.5) * circ;
    let hd = ha * ha + dr * dr;
    acc += mix(hi, vec3<f32>(1.0), 0.5) * exp(-hd / 5.0) + vz.v4.rgb * exp(-hd / 50.0) * 0.6 * pulse;
    return vec4<f32>(acc, saturate(max(acc.r, max(acc.g, acc.b))));
}

// Coverage of the band r0..r1 (anti-aliased over one pixel).
fn band(r: f32, r0: f32, r1: f32, px: f32) -> f32 {
    return saturate((r - r0) / px + 0.5) * saturate((r1 - r) / px + 0.5);
}

// A thin line at radius r0 (width w, at least a pixel; dimmer when wider).
fn hair(r: f32, r0: f32, w: f32, px: f32) -> f32 {
    let ww = max(w, px);
    return saturate(1.0 - abs(r - r0) / ww) * (w / ww);
}

@fragment fn ps_disc(i: P) -> @location(0) vec4<f32> {
    let q = i.uv;
    let r = length(q);
    let px = 1.0 / max(vz.d0.z, 1.0);
    let ang = atan2(q.x, -q.y);
    let a01 = fract(ang / 6.28318 + 1.0);
    let lite = vz.v1.w > 0.5;
    let g = q / max(r, 1e-4);
    // Lights, high above the disc: key and a dimmer fill to its side.
    let ld = vec2<f32>(sin(vz.d1.z), -cos(vz.d1.z));
    let lf = vec2<f32>(sin(vz.d1.z + 1.9), -cos(vz.d1.z + 1.9));
    let rt1 = grating(q, g, vec3<f32>(ld * 0.5, 3.0));
    let rt2 = grating(q, g, vec3<f32>(lf * 0.5, 3.0));
    let fw = fwidth(vec4<f32>(rt1, rt2));
    // Disc frame: turns with the disc.
    let spin = vz.d0.w;
    let cs = cos(spin);
    let sn = sin(spin);
    let rq = vec2<f32>(q.x * cs + q.y * sn, -q.x * sn + q.y * cs);
    let LR = select(0.64, vz.d4.w, vz.d4.w > 0.0);
    let auv = rq / (2.0 * LR) + 0.5;
    let adx = dpdx(auv);
    let ady = dpdy(auv);

    var o = ring(r, a01, px) * (1.0 - i.col.b);
    if (i.col.g > 0.5) {
        // The ring where it passes over the cover (the disc itself is behind).
        let m = saturate(vz.d1.w - i.p.x) * step(vz.d2.x, i.p.y) * step(i.p.y, vz.d2.y);
        return o * (vz.d2.z * m * i.col.a);
    }
    if (r < 1.0 + px) {
        let rel = ang - vz.d1.z;
        let lit = dot(g, ld); // which side faces the key light
        // Motion blur: the arc the disc turns in ~2/3 of a 60 Hz frame.
        let arc = abs(vz.d3.w) * 0.011;
        // Soft varnish / polycarbonate gloss: the key light's soft box.
        let sp = q - ld * 0.52;
        let gloss = exp(-dot(sp, sp) / 0.22) * 0.08 + exp(-dot(sp, sp) / 0.02) * 0.04;

        // --- Data area: mirror silver, anisotropic (radial streaks along
        // the light), the spiral's diffraction, a fine concentric texture.
        var c2 = cos(rel);
        c2 *= c2;
        var cf = cos(ang - vz.d1.z - 1.9);
        cf *= cf;
        let silver = vec3<f32>(0.2, 0.205, 0.215) + vec3<f32>(0.55, 0.56, 0.57) * c2 * c2 + 0.07 * lit + 0.08 * cf * cf * cf;
        var col = silver;
        // The room's colour in the mirror (cover tint / accent).
        col = mix(col, vz.v3.rgb * (0.25 + 0.6 * c2), 0.07);
        if (!lite) {
            col *= 1.0 + 0.07 * rnoise(r, 70.0, px) + 0.05 * rnoise(r, 230.0, px) + 0.035 * rnoise(r, 610.0, px);
            // Pressing irregularities: faint, turning with the disc (blurred
            // when fast).
            let pa = atan2(rq.x, -rq.y);
            col *= 1.0 + 0.025 * sin(pa * 3.0 + r * 9.0) * sin(pa * 7.0 - r * 23.0) * saturate(1.0 - arc * 7.0 / 3.14159);
            // Track gaps: thin rings where the album's tracks start (the
            // program area fills up at constant linear velocity).
            let n = i32(vz.d1.y);
            var gap = 0.0;
            for (var k = 0; k < 32; k++) {
                if (k >= n) { break; }
                let rk = sqrt(R_PROG0 * R_PROG0 + tickv(k) * (R_DATA1 * R_DATA1 - R_PROG0 * R_PROG0));
                gap += hair(r, rk, 0.0025, px);
            }
            col *= 1.0 - 0.1 * saturate(gap);
        }
        // What the track diffracts is taken from the mirror reflection.
        var rb = rainbow(rt1, fw.xy, 0.035, lite);
        if (!lite) { rb += rainbow(rt2, fw.zw, 0.02, false) * 0.45; }
        col = col * (1.0 - 0.45 * saturate(dot(rb, vec3<f32>(0.3, 0.4, 0.3)))) + rb * 1.1;
        // Lead-in and the end of the program area: subtle steps.
        col *= 1.0 - 0.18 * hair(r, max(LR, R_LEADIN), 0.004, px) - 0.12 * hair(r, R_DATA1, 0.004, px);
        col *= 1.0 + 0.06 * band(r, R_DATA1, R_EDGE, px);

        // --- Mirror band: the metal starts here, smooth (no track).
        let mb = band(r, R_METAL, R_LABEL0 + 0.5 * px, px);
        let mirror = silver * 1.08 + 0.03;
        col = mix(col, mirror, mb);

        // --- Printed label: the album art, turning.
        let lb = band(r, R_LABEL0, LR, px);
        if (lb > 0.0) {
            var art = vec3<f32>(0.0);
            var nb = clamp(i32(arc * r * vz.d0.z * 0.5) + 1, 1, 7);
            if (lite) { nb = 1; }
            for (var k = 0; k < 7; k++) {
                if (k >= nb) { break; }
                var a = 0.0;
                if (nb > 1) { a = arc * ((f32(k) + 0.5) / f32(nb) - 0.5); }
                let ca = cos(a);
                let sa = sin(a);
                let pq = vec2<f32>(rq.x * ca - rq.y * sa, rq.x * sa + rq.y * ca);
                art += textureSampleGrad(tx, sm, pq / (2.0 * LR) + 0.5, adx, ady).rgb;
            }
            art /= f32(nb);
            // Ink on a white base coat: a little lift, the light falling
            // across, the varnish catching the soft box.
            var lab = art * (0.86 + 0.1 * lit) + 0.025;
            // Edges: a bright bevel inside on the lit side.
            let edge_in = hair(r, LR - 1.2 * px, 0.6 * px, px);
            lab += 0.18 * saturate(lit) * edge_in;
            col = mix(col, lab, lb);
        }
        col *= 1.0 - 0.3 * hair(r, LR + 0.8 * px, 0.8 * px, px) - 0.25 * hair(r, R_LABEL0, 0.6 * px, px);

        // --- Clear hub: polycarbonate, the stacking ring moulded in.
        var alpha = 1.0;
        let hub = 1.0 - saturate((r - R_METAL) / px + 0.5);
        if (hub > 0.0) {
            var pc = vec3<f32>(0.62, 0.66, 0.7) * (0.12 + 0.1 * c2) + 0.04 * lit;
            // Stacking ring: a raised ridge, lit on the light side.
            let sr = r - R_STACK;
            let ridge = saturate(1.0 - abs(sr) / max(0.011, px));
            pc += ridge * (0.12 + 0.3 * saturate(lit * sign(-sr) + 0.4));
            // Refraction lines at the hole and where the metal begins.
            pc += 0.4 * hair(r, R_HOLE + 0.7 * px, 0.6 * px, px) * (0.5 + 0.5 * lit);
            pc += 0.22 * hair(r, R_METAL - 0.7 * px, 0.6 * px, px);
            col = mix(col, pc, hub);
            alpha = mix(1.0, 0.42 + 0.35 * ridge, hub);
        }
        col += gloss * (1.0 - 0.6 * hub);

        // --- Clear outer rim, with its edge catching the light.
        let rim = band(r, R_EDGE, 2.0, px);
        if (rim > 0.0) {
            let rc = vec3<f32>(0.13, 0.14, 0.15) + 0.65 * pow(saturate(lit), 6.0) * hair(r, 1.0 - 1.3 * px, 0.8 * px, px);
            col = mix(col, rc, rim);
            alpha = mix(alpha, 0.72, rim);
        }
        col += vec3<f32>(0.94, 0.96, 0.98) * hair(r, 1.0 - 1.2 * px, 0.8 * px, px) * (0.12 + 0.5 * pow(abs(c2), 4.0));
        alpha *= saturate((1.0 - r) / px + 0.5) * saturate((r - R_HOLE) / px + 0.5);
        // Shadow of the sleeve edge.
        let sx = i.p.x - vz.d1.w;
        let inY = step(vz.d2.x, i.p.y) * step(i.p.y, vz.d2.y);
        col *= 1.0 - 0.6 * exp(-max(sx, 0.0) / 9.0) * inY;
        let d = vec4<f32>(col * alpha, alpha);
        o = d + o * (1.0 - d.a);
    }
    if (i.col.r > 0.5) {
        if (i.p.y - c.g0.w < 0.0) { discard; }
        let k = 1.0 - saturate((i.p.y - c.g0.w) / max(c.g1.w * vz.v2.z, 1.0));
        o *= c.g2.x * k * k;
    }
    return o * i.col.a;
}
