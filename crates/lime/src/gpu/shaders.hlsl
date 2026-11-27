// Album Flow shaders (Direct3D 11, shader model 4.0).
//
// Normal flow: backdrop, covers, reflections, overlays.
// Now Playing: a full-strip visualizer (additive light), the spinning disc
// with its progress ring, solid-colour quads (progress line).

cbuffer C : register(b0) {
    float4 g0; // width, height, reflections stop y, horizon y (cover bottom)
    float4 g1; // centre x, half width, edge-fade width, reflection length
    float4 g2; // reflection start opacity, now-playing amount (edge fade -> alpha)
    float4 g3; // backdrop colour multipliers (skin); w = flat skin
};

cbuffer V : register(b1) {
    float4 v0; // time (s), viz opacity, beat pulse, level
    float4 v1; // style weights: skyline, halo, aurora; lite (WARP)
    float4 v2; // focus x, focus y, cover size (px), bars top y
    float4 v3; // tint rgb, bass
    float4 v4; // accent rgb, highs
    float4 v5; // ripple ages (s)
    float4 v6; // ripple strengths
    float4 v7; // level history scroll (fraction of a step), flat skin
    float4 d0; // disc centre x, y, radius (px), spin (rad)
    float4 d1; // album progress, tick count, key light azimuth, cover right x
    float4 d2; // cover top y, cover bottom y, ring-over-cover opacity, ring pulse
    float4 d3; // skin light-end colour (peaks, sparkles, hot cores); disc speed (rad/s)
    float4 d4; // skin third colour (Aurora's far ribbon); label radius (0 = 0.64)
};

Texture2D tx : register(t0);
// Visualizer data: [0,64) bands, [64,128) peak caps, [128,256) level
// history (newest first), [256,288) track starts (album fraction),
// [288,320) smooth 32-point spectrum envelope.
Texture2D<float> vd : register(t1);
SamplerState sm : register(s0);

struct V { float4 p : POSITION; float2 uv : TEXCOORD0; float2 aux : TEXCOORD1; float4 c : TEXCOORD2; float4 e : TEXCOORD3; };
struct P { float4 p : SV_Position; centroid float2 uv : TEXCOORD0; float2 aux : TEXCOORD1; float4 c : TEXCOORD2; float4 e : TEXCOORD3; };

P vs(V i) { P o; o.p = i.p; o.uv = i.uv; o.aux = i.aux; o.c = i.c; o.e = i.e; return o; }

float edge(float x) { return saturate((g1.y - abs(x - g1.x)) / g1.z); }

float4 ps_bg(P i) : SV_Target {
    float y = floor(i.p.y);
    float t;
    if (y < g0.w) { float a = y / g0.w; t = a * a * a * 10.0; }
    else { float a = max(1.0 - (y - g0.w) / max(g0.y - g0.w, 1.0), 0.0); t = a * a * 10.0; }
    if (g3.w > 0.5) t = 6.0; // flat: an even backdrop, no horizon glow
    return float4(floor(min(t * g3.rgb, 255.0)) / 255.0, 1.0);
}

// Cover face: edge fade x brightness; in Now Playing the edge fade and the
// vertex alpha make it transparent instead of black (premultiplied).
float4 ps_cover(P i) : SV_Target {
    float e = edge(i.p.x);
    float a = i.c.a * lerp(1.0, e, g2.y);
    return float4(tx.Sample(sm, i.uv).rgb * (e * i.aux.x * i.c.a), a);
}

float4 ps_refl(P i) : SV_Target {
    clip(g0.z - i.p.y);
    float k = 1.0 - saturate(i.aux.y / g1.w);
    float op = g2.x * k * k * edge(i.p.x) * i.aux.x * i.c.a;
    float a = lerp(i.c.a, op / max(g2.x, 0.001), g2.y);
    return float4(tx.Sample(sm, i.uv).rgb * op, a);
}

float4 ps_tex(P i) : SV_Target { return tx.Sample(sm, i.uv) * i.c.a; }

float4 ps_solid(P i) : SV_Target { return float4(i.c.rgb * i.c.a, i.c.a); }

// Rounded box by signed distance: uv = position (px) from the centre, aux =
// half size, e = (corner radius, softness, ring width (0 = filled), -).
// Softness widens the edge into a shadow / glow falloff.
float4 ps_shape(P i) : SV_Target {
    float r = min(i.e.x, min(i.aux.x, i.aux.y));
    float2 q = abs(i.uv) - i.aux + r;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
    float s = max(i.e.y, 0.5);
    float a;
    if (i.e.z > 0.0) {
        float dd = abs(d + i.e.z * 0.5) - i.e.z * 0.5;
        a = 1.0 - smoothstep(-s, s, dd);
    } else {
        float t = saturate(0.5 - d / (2.0 * s));
        a = i.e.y > 0.75 ? t * t * (3.0 - 2.0 * t) : t;
    }
    a *= i.c.a;
    return float4(i.c.rgb * a, a);
}

// Cover art: brightness, a diagonal glint sweeping across (e.x = band
// position along the diagonal, e.y = strength) and a glossy top sheen (e.z).
float4 ps_art(P i) : SV_Target {
    if (g3.w > 0.5) { i.e.y = 0.0; i.e.z = 0.0; } // flat skin: no glint or sheen
    float3 c = tx.Sample(sm, i.uv).rgb * i.aux.x;
    float t = (i.uv.x + i.uv.y) * 0.5;
    float b = t - i.e.x;
    c += exp(-b * b / 0.0035) * i.e.y * float3(1.0, 1.0, 1.0);
    c += i.e.z * saturate(1.0 - i.uv.y * 2.2) * saturate(1.0 - i.uv.y * 2.2) * 0.18;
    return float4(c * i.c.a, i.c.a);
}

// ------------------------------------------------------------ visualizer ---

float spec(int i) { return vd.Load(int3(clamp(i, 0, 63), 0, 0)); }
float peakv(int i) { return vd.Load(int3(64 + clamp(i, 0, 63), 0, 0)); }
float tickv(int i) { return vd.Load(int3(256 + i, 0, 0)); }

float specs(float x) {
    x = clamp(x, 0.0, 63.0);
    float f0 = floor(x);
    float f = x - f0;
    int i = (int)f0;
    return lerp(spec(i), spec(i + 1), f * f * (3.0 - 2.0 * f));
}

float lerpd(int base, int n, float x) {
    x = clamp(x, 0.0, n - 1.0);
    float f0 = floor(x);
    float f = x - f0;
    int i = (int)f0;
    float a = vd.Load(int3(base + i, 0, 0));
    float b = vd.Load(int3(base + min(i + 1, n - 1), 0, 0));
    return lerp(a, b, f * f * (3.0 - 2.0 * f));
}
float hist(float x) { return lerpd(128, 128, x); }
float envs(float x) { return lerpd(288, 32, x); }
float peaks(float x) { return lerpd(64, 64, x); }

float hash(float2 p) { return frac(sin(dot(p, float2(127.1, 311.7))) * 43758.5453); }

float3 hsv(float h) { return saturate(abs(frac(h + float3(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0) - 1.0); }

// Low -> high: cover tint, skin accent, its light end.
float3 ramp(float t) {
    float3 c = lerp(v3.rgb * 0.85, v4.rgb, saturate(t * 1.5));
    return lerp(c, d3.rgb, saturate((t - 0.66) * 2.6));
}

// (a) Skyline: a mirrored spectrum of glowing LCD bars, bass behind the cover.
float3 skyline(float2 p, float yy, float H, float soft) {
    float pitch = max(g0.x * 0.5 / 64.0, 4.0);
    float d = abs(p.x - v2.x);
    int i = (int)floor(d / pitch);
    float bw = pitch * 0.56;
    float R = (4.0 + 9.0 * v0.w) * soft;
    float t = saturate(yy / H);
    float seg = 0.62 + 0.38 * step(1.25, fmod(max(yy, 0.0), 4.0));
    float3 acc = 0;
    [unroll] for (int k = -1; k <= 1; k++) {
        int j = i + k;
        if (j >= 0 && j <= 63) {
            float e = spec(j);
            float h = H * e;
            float dx = max(abs(d - (j + 0.5) * pitch) - bw * 0.5, 0.0);
            float dy = max(yy - h, 0.0);
            float core = saturate(1.0 - dx / soft) * saturate(h - yy + 0.5) * step(0.0, yy);
            acc += ramp(t) * core * seg * 1.1;
            float gl = exp(-(dx * dx + dy * dy) / (R * R)) * (1.0 - v7.y);
            acc += ramp(min(e + 0.15, 1.0)) * gl * (0.18 + 0.5 * e);
            float pk = peakv(j);
            float pd = abs(yy - H * pk - 1.0);
            float on = step(0.025, pk);
            acc += d3.rgb * saturate(1.4 - pd / soft) * saturate(1.0 - dx / soft) * on * 0.9;
            acc += v4.rgb * exp(-pd * pd / (10.0 * soft * soft)) * saturate(1.0 - dx / (3.0 * soft)) * on * 0.22 * (1.0 - v7.y);
        }
    }
    return acc;
}

// Skyline for the software rasterizer: own bar only, one glow term.
float3 skyline_lite(float2 p, float yy, float H) {
    float pitch = max(g0.x * 0.5 / 64.0, 4.0);
    float d = abs(p.x - v2.x);
    int j = min((int)floor(d / pitch), 63);
    float e = spec(j);
    float h = H * e;
    float dx = max(abs(d - (j + 0.5) * pitch) - pitch * 0.28, 0.0);
    float t = saturate(yy / H);
    float core = saturate(1.0 - dx) * saturate(h - yy + 0.5) * step(0.0, yy);
    float gl = saturate(1.0 - max(yy - h, 0.0) / 14.0) * saturate(1.0 - dx / 4.0) * step(0.0, yy);
    float pd = abs(yy - H * peakv(j) - 1.0);
    return ramp(t) * core + ramp(e) * gl * 0.25 + d3.rgb * saturate(1.4 - pd) * saturate(1.0 - dx) * step(0.025, peakv(j));
}

// (b) Halo: a radial spectrum ring around the stage (an ellipse: the strip
// is wide) with a soft body, a peak ring, slow light rays, and rings
// rippling out on each beat.
float3 halo(float2 p, float s) {
    float2 q = (p - v2.xy) / float2(1.45, 0.62);
    float r = length(q);
    float ang = atan2(q.x, -q.y);
    float u = saturate((abs(ang) / 3.14159 - 0.08) / 0.84);
    float e = lerp(envs(u * 31.0), specs(u * 63.0), 0.18);
    float R0 = s * (0.82 + 0.05 * v0.z);
    float span = s * 0.8;
    float R = R0 + span * e;
    float t = saturate((r - R0) / span);
    float3 acc = 0;
    // Body: glow filling the ring out to the spectrum edge.
    float inside = saturate((R - r) / 3.0) * saturate((r - R0) / 2.0 + 1.0);
    acc += ramp(t * 0.85) * inside * (0.1 + 0.32 * t * t);
    float de = r - R;
    acc += ramp(min(e + 0.3, 1.0)) * exp(-de * de / 3.5) * 0.9;
    acc += v4.rgb * exp(-abs(de) / 11.0) * (0.1 + 0.3 * e);
    float pk = peaks(u * 63.0);
    float dp = r - (R0 + span * pk);
    acc += d3.rgb * exp(-dp * dp / 1.4) * 0.4 * step(0.025, pk);
    float db = r - R0;
    acc += lerp(v3.rgb, v4.rgb, 0.6) * (exp(-db * db / 2.0) * 0.75 + exp(-abs(db) / 16.0) * 0.14);
    // Rays turning slowly, swelling with the bass.
    float ray = pow(0.5 + 0.5 * cos(ang * 14.0 + v0.x * 0.25), 10.0) * pow(0.5 + 0.5 * cos(ang * 5.0 - v0.x * 0.17), 3.0);
    acc += lerp(v3.rgb, v4.rgb, 0.5) * ray * exp(-max(r - R0, 0.0) / (s * 0.9)) * step(R0, r) * (0.05 + 0.22 * v3.w);
    [unroll] for (int k = 0; k < 4; k++) {
        float age = v5[k];
        float rr = R0 + age * s * 2.0;
        float dr = r - rr;
        float w = 3.0 + age * 30.0;
        acc += lerp(v4.rgb, v3.rgb, 0.35) * exp(-dr * dr / (w * w)) * v6[k] * exp(-age * 1.4) * 0.5;
    }
    return acc;
}

// (c) Aurora: luminous ribbons drifting across the strip, shaped by the
// spectrum envelope, with shimmering curtains rising from them.
float3 aurora(float2 p, float H, float fy) {
    float tm = v0.x;
    float nx = abs(p.x - v2.x) / (g0.x * 0.5);
    float e = envs(nx * 31.0);
    float3 acc = 0;
    [unroll] for (int k = 0; k < 3; k++) {
        float fk = k;
        float base = fy - H * (0.26 + 0.17 * fk);
        float wv = 0.6 * sin(p.x * (0.0042 + 0.0014 * fk) + tm * (0.42 + 0.18 * fk) + fk * 2.1)
                 + 0.4 * sin(p.x * (0.0105 - 0.002 * fk) - tm * (0.65 + 0.15 * fk) + fk);
        float amp = H * (0.05 + 0.3 * e) * (1.0 - 0.2 * fk);
        float y = base - amp * wv;
        float dy = p.y - y;
        float3 col = k == 0 ? v4.rgb : (k == 1 ? lerp(v3.rgb, v4.rgb, 0.15) : lerp(d4.rgb, v4.rgb, 0.25));
        float w = 1.5 + 0.8 * fk;
        float core = exp(-dy * dy / (w * w)) * (0.7 - 0.12 * fk);
        float soft = exp(-abs(dy) / (8.0 + 12.0 * e)) * 0.16;
        // Curtains: fine vertical streaks drifting along, fading upward.
        float up = -dy;
        float x = p.x + fk * 137.0;
        float streak = 0.5 + 0.22 * sin(x * 0.131 + tm * 1.9) + 0.18 * sin(x * 0.317 - tm * 2.6) + 0.1 * sin(x * 0.057 + tm * 0.7);
        streak = streak * streak * 1.6;
        float reach = H * (0.16 + 0.34 * e);
        float curtain = saturate(up / 4.0) * exp(-max(up, 0.0) / reach) * streak * (0.1 + 0.42 * e);
        acc += col * (core + soft + curtain);
    }
    return acc;
}

// Aurora: the loudness of the last seconds as a thin ribbon lying on the
// floor, flowing out from the stage to both edges.
float3 floorwave(float2 p, float fy, float H) {
    float nx = abs(p.x - v2.x) / (g0.x * 0.5);
    float a = hist(nx * 127.0 - v7.x);
    float half_h = 0.6 + a * a * H * 0.07;
    float d = abs(p.y - fy) - half_h;
    float fade = 1.0 - smoothstep(0.7, 1.0, nx);
    float3 col = lerp(v4.rgb, d3.rgb, 0.3 * a);
    float edge = exp(-d * d / 1.2) * 0.5;
    float fill = saturate(-d) * 0.07;
    float glow = exp(-max(d, 0.0) / 7.0) * 0.08 * (1.0 - v7.y);
    return col * (edge + fill + glow) * fade;
}

// Drifting sparkles (two layers of hashed cells), twinkling with the highs.
float3 sparkles(float2 p, float amount) {
    float3 acc = 0;
    [unroll] for (int l = 0; l < 2; l++) {
        float cell = l == 0 ? 23.0 : 41.0;
        float2 vel = l == 0 ? float2(-11.0, -6.0) : float2(-6.0, -3.5);
        float2 q = p - vel * v0.x;
        float2 id = floor(q / cell);
        float2 f = q - id * cell;
        float h1 = hash(id + l * 17.0);
        float h2 = hash(id + 3.1 + l * 5.0);
        float h3 = hash(id + 7.7 + l * 2.0);
        float2 c = float2(h1, h2) * (cell - 6.0) + 3.0;
        float d2 = dot(f - c, f - c);
        float tw = 0.5 + 0.5 * sin(v0.x * (0.8 + 2.5 * h3) + h1 * 40.0);
        float sz = 0.6 + 1.0 * h3;
        acc += lerp(v4.rgb, d3.rgb, h2) * exp(-d2 / (sz * sz)) * tw * step(0.45, h3) * (0.5 + v4.w);
    }
    return acc * amount;
}

// Light behind the cover and on the floor, swelling with the bass / beats.
float3 atmosphere(float2 p, float s, float fy) {
    float2 q = (p - v2.xy) / float2(s * 1.7, s * 0.95);
    float3 c = lerp(v3.rgb, v4.rgb, 0.35) * exp(-dot(q, q)) * (0.09 + 0.22 * v3.w + 0.3 * v0.z);
    float dl = p.y - fy;
    float hx = exp(-abs(p.x - v2.x) / (g0.x * 0.3));
    c += lerp(v4.rgb, v3.rgb, 0.3) * (exp(-dl * dl / 10.0) * 0.6 + exp(-abs(dl) / 22.0) * 0.25) * hx * (0.12 + 0.6 * v0.z);
    return c;
}

float4 ps_viz(P i) : SV_Target {
    float2 p = i.p.xy;
    float fy = g0.w;
    float H = max(fy - v2.w, 8.0);
    float s = v2.z;
    float lite = v1.w;
    if (lite > 0.5) {
        float3 l = p.y <= fy ? skyline_lite(p, fy - p.y, H) : 0.0;
        float dl = p.y - fy;
        l += v4.rgb * saturate(1.0 - abs(dl) / 3.0) * (0.15 + 0.5 * v0.z);
        return float4(l * v0.y, 0.0);
    }
    float flatsk = v7.y;
    float3 c = flatsk > 0.5 ? float3(0.0, 0.0, 0.0) : atmosphere(p, s, fy);
    float2 pm = p;
    float rf = 1.0;
    float soft = 1.0;
    if (p.y > fy) {
        // Glossy floor: the scene mirrored, dimmer and softer, fading out.
        float dd = p.y - fy;
        rf = (lite > 0.5 || flatsk > 0.5) ? 0.0 : 0.3 * exp(-dd / max(H * 0.3, 8.0));
        pm = float2(p.x, fy - dd);
        soft = 1.8;
    }
    if (rf > 0.002) {
        float3 st = 0;
        if (v1.x > 0.002) st += skyline(pm, fy - pm.y, H, soft) * v1.x;
        if (v1.y > 0.002) st += halo(pm, s) * v1.y;
        if (v1.z > 0.002) st += aurora(pm, H, fy) * v1.z;
        if (lite < 0.5 && flatsk < 0.5) st += sparkles(pm, 0.25 + 0.75 * v1.z);
        c += st * rf;
    }
    if (v1.z > 0.002) c += floorwave(p, fy, H) * v1.z;
    c *= v0.y;
    c = 1.0 - exp(-c * 1.1);
    c += (hash(p + frac(v0.x)) - 0.5) / 255.0;
    return float4(max(c, 0.0), 0.0);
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

static const float R_HOLE = 0.125;
static const float R_STACK = 0.243;
static const float R_METAL = 0.282;
static const float R_LABEL0 = 0.306;
static const float R_LEADIN = 0.383;
static const float R_PROG0 = 0.4167;
static const float R_DATA1 = 0.962;
static const float R_EDGE = 0.984;
static const float EYE = 3.5;

float3 bump3(float3 x, float3 y) { return saturate(1.0 - x * x - y); }

// Visible spectrum, nm -> RGB (Zucconi's six-bump fit); dark outside
// ~400..700 nm.
float3 spectral(float w) {
    float x = (w - 400.0) / 300.0;
    return bump3(float3(3.54585, 2.93225, 2.41594) * (x - float3(0.69549, 0.49228, 0.27700)), float3(0.02313, 0.15225, 0.52608))
         + bump3(float3(3.90307, 3.21183, 3.96587) * (x - float3(0.11749, 0.86755, 0.66078)), float3(0.84897, 0.88445, 0.73949));
}

// The spectrum averaged over w ± hw (the pixel's footprint): three taps
// while a band is wider than a pixel, its mean colour once it is not.
float3 spectral_aa(float w, float hw) {
    float3 s = (spectral(w - hw * 0.6) + spectral(w) + spectral(w + hw * 0.6)) * (1.0 / 3.0);
    float vis = saturate((min(w + hw, 700.0) - max(w - hw, 400.0)) / max(2.0 * hw, 1.0));
    return lerp(s, float3(0.33, 0.3, 0.3) * vis, saturate(hw / 90.0 - 0.3));
}

// Grating coordinates for a light at L: (radial, tangential) components of
// (to eye − from light). Along the radius sin θo − sin θi = mλ/d; across
// the track the light must reflect mirror-like (tangential ≈ 0), which
// leaves two narrow wedges along the light's azimuth.
float2 grating(float2 q, float2 g, float3 L) {
    float3 p = float3(q, 0.0);
    float3 o = normalize(float3(0.0, 0.0, EYE) - p);
    float3 l = normalize(p - L);
    float2 h = o.xy - l.xy;
    return float2(dot(h, g), dot(h, float2(-g.y, g.x)));
}

// Orders 1..3 off a 1.6 µm pitch, the wedge widened by the light's size
// `sz` and by the pixel footprint `fw` (energy kept).
float3 rainbow(float2 rt, float2 fw, float sz, bool lite) {
    float s = sqrt(sz * sz + fw.y * fw.y);
    float wedge = exp(-rt.y * rt.y / (s * s)) * (sz / s);
    float rho = abs(rt.x);
    float3 acc = 0;
    if (wedge > 0.004) {
        [unroll] for (int m = 1; m <= 3; m++) {
            float lam = 1600.0 * rho / m;
            float hw = 1600.0 * fw.x / m * 0.5;
            float3 c = lite ? spectral(lam) : spectral_aa(lam, hw);
            acc += c * (m == 1 ? 1.0 : (m == 2 ? 0.62 : 0.36));
        }
    }
    return acc * wedge;
}

// Band-limited radial value noise (concentric texture that cannot moiré:
// it fades out before its rings get finer than ~2 px).
float rnoise(float r, float f, float px) {
    float x = r * f;
    float i0 = floor(x);
    float t = x - i0;
    t = t * t * (3.0 - 2.0 * t);
    float n = lerp(hash(float2(i0, 3.7)), hash(float2(i0 + 1.0, 3.7)), t) - 0.5;
    return n * saturate(1.6 - f * px * 3.2);
}

// Progress ring just outside the rim: dim track, lit arc to the album
// position, tick marks at track starts, a glowing head.
float4 ring(float r, float a01, float px) {
    float Rr = 1.0 + 7.0 * px;
    float dr = (r - Rr) / px;
    float prog = d1.x;
    float circ = 6.28318 * Rr / px;
    float lit = saturate((prog - a01) * circ + 0.5);
    float ln = saturate(1.25 - abs(dr));
    float pulse = 0.55 + 0.45 * d2.w;
    float3 acc = v4.rgb * ln * 0.2;
    float3 hi = lerp(v4.rgb, float3(1.0, 1.0, 1.0), 0.72);
    acc += lerp(v4.rgb, hi, 0.45) * ln * lit;
    acc += v4.rgb * exp(-dr * dr / 18.0) * lit * 0.5 * pulse;
    int n = (int)d1.y;
    for (int k = 0; k < 32; k++) {
        if (k >= n) break;
        float f = tickv(k);
        float da = abs(frac(a01 - f + 0.5) - 0.5) * circ;
        float tk = saturate(1.1 - da) * saturate(4.5 - abs(dr));
        acc += hi * tk * (f <= prog ? 1.0 : 0.4);
    }
    float ha = abs(frac(a01 - prog + 0.5) - 0.5) * circ;
    float hd = ha * ha + dr * dr;
    acc += lerp(hi, float3(1.0, 1.0, 1.0), 0.5) * exp(-hd / 5.0) + v4.rgb * exp(-hd / 50.0) * 0.6 * pulse;
    return float4(acc, saturate(max(acc.r, max(acc.g, acc.b))));
}

// Coverage of the band r0..r1 (anti-aliased over one pixel).
float band(float r, float r0, float r1, float px) {
    return saturate((r - r0) / px + 0.5) * saturate((r1 - r) / px + 0.5);
}

// A thin line at radius r0 (width w, at least a pixel; dimmer when wider).
float hair(float r, float r0, float w, float px) {
    float ww = max(w, px);
    return saturate(1.0 - abs(r - r0) / ww) * (w / ww);
}

float4 ps_disc(P i) : SV_Target {
    float2 q = i.uv;
    float r = length(q);
    float px = 1.0 / max(d0.z, 1.0);
    float ang = atan2(q.x, -q.y);
    float a01 = frac(ang / 6.28318 + 1.0);
    bool lite = v1.w > 0.5;
    float2 g = q / max(r, 1e-4);
    // Lights, high above the disc: key and a dimmer fill to its side.
    float2 ld = float2(sin(d1.z), -cos(d1.z));
    float2 lf = float2(sin(d1.z + 1.9), -cos(d1.z + 1.9));
    float2 rt1 = grating(q, g, float3(ld * 0.5, 3.0));
    float2 rt2 = grating(q, g, float3(lf * 0.5, 3.0));
    float4 fw = fwidth(float4(rt1, rt2));
    // Disc frame: turns with the disc.
    float spin = d0.w;
    float cs = cos(spin);
    float sn = sin(spin);
    float2 rq = float2(q.x * cs + q.y * sn, -q.x * sn + q.y * cs);
    float LR = d4.w > 0.0 ? d4.w : 0.64; // ripview: label radius (d4.w; rip view = clamping area)
    float2 auv = rq / (2.0 * LR) + 0.5;
    float2 adx = ddx(auv);
    float2 ady = ddy(auv);

    float4 o = ring(r, a01, px) * (1.0 - i.c.b);
    if (i.c.g > 0.5) {
        // The ring where it passes over the cover (the disc itself is behind).
        float m = saturate(d1.w - i.p.x) * step(d2.x, i.p.y) * step(i.p.y, d2.y);
        return o * (d2.z * m * i.c.a);
    }
    if (r < 1.0 + px) {
        float rel = ang - d1.z;
        float lit = dot(g, ld); // which side faces the key light
        // Motion blur: the arc the disc turns in ~2/3 of a 60 Hz frame.
        float arc = abs(d3.w) * 0.011;
        // Soft varnish / polycarbonate gloss: the key light's soft box.
        float2 sp = q - ld * 0.52;
        float gloss = exp(-dot(sp, sp) / 0.22) * 0.08 + exp(-dot(sp, sp) / 0.02) * 0.04;

        // --- Data area: mirror silver, anisotropic (radial streaks along
        // the light), the spiral's diffraction, a fine concentric texture.
        float c2 = cos(rel);
        c2 *= c2;
        float cf = cos(ang - d1.z - 1.9);
        cf *= cf;
        float3 silver = float3(0.2, 0.205, 0.215) + float3(0.55, 0.56, 0.57) * c2 * c2 + 0.07 * lit + 0.08 * cf * cf * cf;
        float3 col = silver;
        // The room's colour in the mirror (cover tint / accent).
        col = lerp(col, v3.rgb * (0.25 + 0.6 * c2), 0.07);
        if (!lite) {
            col *= 1.0 + 0.07 * rnoise(r, 70.0, px) + 0.05 * rnoise(r, 230.0, px) + 0.035 * rnoise(r, 610.0, px);
            // Pressing irregularities: faint, turning with the disc (blurred
            // when fast).
            float pa = atan2(rq.x, -rq.y);
            col *= 1.0 + 0.025 * sin(pa * 3.0 + r * 9.0) * sin(pa * 7.0 - r * 23.0) * saturate(1.0 - arc * 7.0 / 3.14159);
            // Track gaps: thin rings where the album's tracks start (the
            // program area fills up at constant linear velocity).
            int n = (int)d1.y;
            float gap = 0.0;
            for (int k = 0; k < 32; k++) {
                if (k >= n) break;
                float rk = sqrt(R_PROG0 * R_PROG0 + tickv(k) * (R_DATA1 * R_DATA1 - R_PROG0 * R_PROG0));
                gap += hair(r, rk, 0.0025, px);
            }
            col *= 1.0 - 0.1 * saturate(gap);
        }
        // What the track diffracts is taken from the mirror reflection.
        float3 rb = rainbow(rt1, fw.xy, 0.035, lite);
        if (!lite) rb += rainbow(rt2, fw.zw, 0.02, false) * 0.45;
        col = col * (1.0 - 0.45 * saturate(dot(rb, float3(0.3, 0.4, 0.3)))) + rb * 1.1;
        // Lead-in and the end of the program area: subtle steps.
        col *= 1.0 - 0.18 * hair(r, max(LR, R_LEADIN), 0.004, px) - 0.12 * hair(r, R_DATA1, 0.004, px);
        col *= 1.0 + 0.06 * band(r, R_DATA1, R_EDGE, px);

        // --- Mirror band: the metal starts here, smooth (no track).
        float mb = band(r, R_METAL, R_LABEL0 + 0.5 * px, px);
        float3 mirror = silver * 1.08 + 0.03;
        col = lerp(col, mirror, mb);

        // --- Printed label: the album art, turning.
        float lb = band(r, R_LABEL0, LR, px);
        if (lb > 0.0) {
            float3 art = 0;
            int nb = lite ? 1 : clamp((int)(arc * r * d0.z * 0.5) + 1, 1, 7);
            float2 c0 = rq;
            for (int k = 0; k < 7; k++) {
                if (k >= nb) break;
                float a = nb > 1 ? arc * ((k + 0.5) / nb - 0.5) : 0.0;
                float ca = cos(a);
                float sa = sin(a);
                float2 pq = float2(c0.x * ca - c0.y * sa, c0.x * sa + c0.y * ca);
                art += tx.SampleGrad(sm, pq / (2.0 * LR) + 0.5, adx, ady).rgb;
            }
            art /= nb;
            // Ink on a white base coat: a little lift, the light falling
            // across, the varnish catching the soft box.
            float3 lab = art * (0.86 + 0.1 * lit) + 0.025;
            // Edges: a hairline of shadow outside the print, a bright bevel
            // inside on the lit side.
            float edge_in = hair(r, LR - 1.2 * px, 0.6 * px, px);
            lab += 0.18 * saturate(lit) * edge_in;
            col = lerp(col, lab, lb);
        }
        col *= 1.0 - 0.3 * hair(r, LR + 0.8 * px, 0.8 * px, px) - 0.25 * hair(r, R_LABEL0, 0.6 * px, px);

        // --- Clear hub: polycarbonate, the stacking ring moulded in.
        float alpha = 1.0;
        float hub = 1.0 - saturate((r - R_METAL) / px + 0.5);
        if (hub > 0.0) {
            float3 pc = float3(0.62, 0.66, 0.7) * (0.12 + 0.1 * c2) + 0.04 * lit;
            // Stacking ring: a raised ridge, lit on the light side.
            float sr = r - R_STACK;
            float ridge = saturate(1.0 - abs(sr) / max(0.011, px));
            pc += ridge * (0.12 + 0.3 * saturate(lit * sign(-sr) + 0.4));
            // Refraction lines at the hole and where the metal begins.
            pc += 0.4 * hair(r, R_HOLE + 0.7 * px, 0.6 * px, px) * (0.5 + 0.5 * lit);
            pc += 0.22 * hair(r, R_METAL - 0.7 * px, 0.6 * px, px);
            col = lerp(col, pc, hub);
            alpha = lerp(1.0, 0.42 + 0.35 * ridge, hub);
        }
        col += gloss * (1.0 - 0.6 * hub);

        // --- Clear outer rim, with its edge catching the light.
        float rim = band(r, R_EDGE, 2.0, px);
        if (rim > 0.0) {
            float3 rc = float3(0.13, 0.14, 0.15) + 0.65 * pow(saturate(lit), 6.0) * hair(r, 1.0 - 1.3 * px, 0.8 * px, px);
            col = lerp(col, rc, rim);
            alpha = lerp(alpha, 0.72, rim);
        }
        col += float3(0.94, 0.96, 0.98) * hair(r, 1.0 - 1.2 * px, 0.8 * px, px) * (0.12 + 0.5 * pow(abs(c2), 4.0));
        alpha *= saturate((1.0 - r) / px + 0.5) * saturate((r - R_HOLE) / px + 0.5);
        // Shadow of the sleeve edge.
        float sx = i.p.x - d1.w;
        float inY = step(d2.x, i.p.y) * step(i.p.y, d2.y);
        col *= 1.0 - 0.6 * exp(-max(sx, 0.0) / 9.0) * inY;
        float4 d = float4(col * alpha, alpha);
        o = d + o * (1.0 - d.a);
    }
    if (i.c.r > 0.5) {
        clip(i.p.y - g0.w);
        float k = 1.0 - saturate((i.p.y - g0.w) / max(g1.w * v2.z, 1.0));
        o *= g2.x * k * k;
    }
    return o * i.c.a;
}
