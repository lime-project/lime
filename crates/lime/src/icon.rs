//! Lime app icon (own procedural design): a glossy lime slice seen face-on
//! whose segments read as a compact disc: dark-green rind, pale pith, lime
//! flesh with radial membranes and faint "groove" rings, an iridescent sheen
//! across the flesh, a silver hub with a clear centre hole, and a 2000s-style
//! specular cap. Small sizes drop the fine detail and snap to the pixel grid.
//!
//! Plain Rust with no dependencies: `build.rs` includes this file to render
//! the icon (every size) into the executable's resources.

use std::f32::consts::PI;

/// Straight-alpha RGBA, 0..1.
type Px = [f32; 4];

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn hex(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0]
}

fn sat(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

/// Smooth 0..1 step of `x` over [a, b].
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = sat((x - a) / (b - a));
    t * t * (3.0 - 2.0 * t)
}

/// `src` over `dst` (straight alpha).
fn over(dst: Px, src: [f32; 3], a: f32) -> Px {
    let a = sat(a);
    let oa = a + dst[3] * (1.0 - a);
    if oa <= 0.0 {
        return [0.0; 4];
    }
    let ch = |i: usize| (src[i] * a + dst[i] * dst[3] * (1.0 - a)) / oa;
    [ch(0), ch(1), ch(2), oa]
}

fn hue(h: f32) -> [f32; 3] {
    let f = |o: f32| sat(((h + o).rem_euclid(1.0) * 6.0 - 3.0).abs() - 1.0);
    [f(0.0), f(2.0 / 3.0), f(1.0 / 3.0)]
}

/// Detail level by pixel size.
struct Lod {
    segs: f32,
    grooves: bool,
    sheen: bool,
    shadow: bool,
    /// 16-20 px: no silver hub (just a dark centre), bolder membranes.
    tiny: bool,
    /// about: false renders only the disc body (no sheen, specular cap or
    /// bounce light) so it can spin under fixed lighting.
    light: bool,
}

/// Colour of one sample at (x, y) in units: the disc spans [-1, 1].
fn sample(x: f32, y: f32, px: f32, lod: &Lod, rr: f32) -> Px {
    let r = (x * x + y * y).sqrt();
    let ang = y.atan2(x);
    let mut c: Px = [0.0; 4];
    // Soft drop shadow (large sizes).
    if lod.shadow {
        let (sx, sy) = (x, y - 0.06);
        let sr = (sx * sx + sy * sy).sqrt();
        let a = (1.0 - smooth(rr - 0.04, rr + 0.09, sr)) * 0.45;
        c = over(c, [0.0, 0.05, 0.03], a);
    }
    let edge = px * 0.7;
    let inside = 1.0 - smooth(rr - edge, rr + edge, r);
    if inside <= 0.0 {
        return c;
    }
    // Rind: dark green, lit from above.
    let ly = sat(0.5 - y * 0.5);
    let rind = mix(hex(0x1F5A0A), hex(0x58AE1C), ly);
    let mut col = rind;
    let rind_w = (0.13f32).max(px * 1.6);
    let pith_w = (0.045f32).max(px * 0.9);
    let flesh_r = rr - rind_w - pith_w;
    // Pith ring.
    let pith = 1.0 - smooth(rr - rind_w - edge, rr - rind_w + edge, r);
    col = mix(col, hex(0xEAF8C4), pith);
    // Flesh: lime, brighter toward the centre and the light.
    let fl = 1.0 - smooth(flesh_r - edge, flesh_r + edge, r);
    if fl > 0.0 {
        let t = sat(r / flesh_r);
        let mut f = mix(hex(0xD6FF62), hex(0x86D414), t * t);
        f = mix(f, hex(0x6CBC10), sat(y * 0.35 + 0.1));
        // Segment membranes: pale radial lines, wider near the rim so each
        // wedge ends rounded; they fade into the hub.
        let n = lod.segs;
        let a = (ang / (2.0 * PI) * n + n * 4.0 + 0.5).rem_euclid(1.0) - 0.5;
        let d = a.abs() * 2.0 * PI / n * r;
        let w = (0.018 + 0.05 * sat((t - 0.55) / 0.45).powi(2)).max(px * if lod.tiny { 0.5 } else { 0.55 });
        let mem = (1.0 - smooth(w - px * 0.6, w + px * 0.6, d)) * smooth(0.16, 0.3, r);
        // Juice vesicles: soft teardrop shading inside each wedge.
        let ves = if lod.grooves { (1.0 - (a.abs() * 2.0)).powf(0.6) * 0.1 } else { 0.0 };
        f = mix(f, hex(0xF2FFD0), ves * t);
        // Grooves: faint concentric rings, like the data side of a disc.
        if lod.grooves {
            let g = (r * 70.0 * PI).sin() * 0.5 + 0.5;
            f = mix(f, hex(0xF4FFE0), g * 0.06 * smooth(0.25, 0.4, r));
        }
        // Iridescent sheen along a diagonal, like light on a CD.
        if lod.sheen {
            let rel = ang + 0.8;
            let bow = rel.cos().abs().powi(10) * smooth(0.22, 0.5, r) * (1.0 - smooth(flesh_r * 0.85, flesh_r, r));
            let rb = hue(r * 1.3 + rel * 0.2 + 0.25);
            f = mix(f, mix(rb, hex(0xFFFFFF), 0.35), bow * 0.32);
        }
        f = mix(f, hex(0xF0FCD8), mem * 0.92);
        col = mix(col, f, fl);
    }
    // Hub: silver clamping ring with a clear hole in the middle.
    let hub_r = if lod.tiny { 0.0 } else { (0.24f32).max(px * 2.6) };
    let hole_r = if lod.tiny { px * 1.05 } else { (0.085f32).max(px * 1.2) };
    let hub = if lod.tiny { 0.0 } else { 1.0 - smooth(hub_r - edge, hub_r + edge, r) };
    if hub > 0.0 {
        let s = mix(hex(0xF4F8F0), hex(0x8E9A90), sat(0.5 + y / hub_r * 0.5));
        let ring = (1.0 - smooth(px * 0.4, px * 1.2, (r - hub_r * 0.62).abs())) * 0.35;
        let s = mix(s, hex(0x5C6A5E), ring);
        col = mix(col, s, hub);
        // Thin lime rim around the hub.
        let lip = 1.0 - smooth(px * 0.3, px * 1.1, (r - hub_r).abs());
        col = mix(col, hex(0x4C9A10), lip * 0.8);
    }
    let mut a = inside;
    let hole = 1.0 - smooth(hole_r - edge, hole_r + edge, r);
    if lod.tiny {
        // A one-pixel hole would read as noise: a dark dot instead.
        col = mix(col, hex(0x1A3A10), hole);
    } else {
        a *= 1.0 - hole;
    }
    // Hole edge: a dark lip so the hole reads even where the backdrop is pale.
    let lip = 1.0 - smooth(px * 0.2, px * 1.0, (r - hole_r).abs());
    col = mix(col, hex(0x24302A), lip * 0.9);
    // Outer rim: a dark keyline, then a bright lip on the top edge.
    let key = 1.0 - smooth(px * 0.3, px * 1.1, rr - r);
    col = mix(col, hex(0x0C2A06), key * 0.85);
    if !lod.light {
        return over(c, col, a);
    }
    // Specular cap over the upper half (classic glossy dome).
    let (gx, gy) = (x / 0.8, (y + 0.42) / 0.5);
    let gd = (gx * gx + gy * gy).sqrt();
    let cap = (1.0 - smooth(0.95, 1.0, gd)) * sat(0.9 - (y + 0.92) * 0.85);
    col = mix(col, hex(0xFFFFFF), cap * if lod.tiny { 0.35 } else { 0.7 });
    // Soft bottom bounce light.
    let bl = (1.0 - smooth(0.0, 0.55, ((x / 0.7).powi(2) + ((y - 0.72) / 0.22).powi(2)).sqrt())) * 0.25;
    col = mix(col, hex(0xE4FFA8), bl * (1.0 - hub));
    over(c, col, a)
}

/// Render the icon at `size`² px: straight-alpha RGBA bytes, top-down.
pub fn render(size: u32) -> Vec<u8> {
    render_lod(size, true)
}

/// about: the disc body only (no drop shadow, sheen or specular lighting),
/// for spinning it under lighting drawn on top.
pub fn render_body(size: u32) -> Vec<u8> {
    render_lod(size, false)
}

fn render_lod(size: u32, light: bool) -> Vec<u8> {
    let n = size as f32;
    let lod = Lod {
        segs: if size <= 20 { 6.0 } else if size <= 40 { 8.0 } else { 10.0 },
        grooves: size >= 64,
        sheen: light && size >= 32,
        shadow: light && size >= 48,
        tiny: size <= 20,
        light,
    };
    // Radius in pixels, snapped so the rim lands on a pixel edge at small
    // sizes (crisp 16 / 32).
    let margin = if size <= 16 { 0.5 } else if size <= 32 { 1.0 } else { n * 0.045 };
    let rp = (n / 2.0 - margin).floor() + if size <= 32 { 0.0 } else { 0.5 };
    let rr = 1.0;
    let px = 1.0 / rp;
    let ss = if size <= 64 { 6 } else { 4 };
    let mut out = vec![0u8; (size * size * 4) as usize];
    for j in 0..size {
        for i in 0..size {
            let mut acc = [0.0f32; 4];
            for sj in 0..ss {
                for si in 0..ss {
                    let fx = i as f32 + (si as f32 + 0.5) / ss as f32;
                    let fy = j as f32 + (sj as f32 + 0.5) / ss as f32;
                    let x = (fx - n / 2.0) / rp;
                    let y = (fy - n / 2.0) / rp;
                    let p = sample(x, y, px, &lod, rr);
                    acc[0] += p[0] * p[3];
                    acc[1] += p[1] * p[3];
                    acc[2] += p[2] * p[3];
                    acc[3] += p[3];
                }
            }
            let k = (ss * ss) as f32;
            let a = acc[3] / k;
            let o = ((j * size + i) * 4) as usize;
            let un = |v: f32| if a > 0.0 { (v / k / a).clamp(0.0, 1.0) } else { 0.0 };
            out[o] = (un(acc[0]) * 255.0).round() as u8;
            out[o + 1] = (un(acc[1]) * 255.0).round() as u8;
            out[o + 2] = (un(acc[2]) * 255.0).round() as u8;
            out[o + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

/// Sizes stored in the executable (16-256; Windows picks per DPI).
pub const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

/// Icon image (`BITMAPINFOHEADER` + 32-bpp BGRA bottom-up + AND mask), as
/// stored in .ico files and `RT_ICON` resources.
pub fn dib(size: u32) -> Vec<u8> {
    let rgba = render(size);
    let mut v = Vec::new();
    let le32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    le32(&mut v, 40);
    le32(&mut v, size);
    le32(&mut v, size * 2);
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    for _ in 0..6 {
        le32(&mut v, 0);
    }
    for j in (0..size).rev() {
        for i in 0..size {
            let o = ((j * size + i) * 4) as usize;
            v.extend_from_slice(&[rgba[o + 2], rgba[o + 1], rgba[o], rgba[o + 3]]);
        }
    }
    let row = size.div_ceil(32) * 4;
    v.extend(std::iter::repeat_n(0u8, (row * size) as usize));
    v
}

/// A complete .ico file with every size in [`SIZES`].
pub fn ico() -> Vec<u8> {
    let imgs: Vec<Vec<u8>> = SIZES.iter().map(|&s| dib(s)).collect();
    let mut v = Vec::new();
    v.extend_from_slice(&[0, 0, 1, 0]);
    v.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut off = 6 + 16 * SIZES.len() as u32;
    for (s, img) in SIZES.iter().zip(&imgs) {
        let b = if *s >= 256 { 0 } else { *s as u8 };
        v.extend_from_slice(&[b, b, 0, 0]);
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&32u16.to_le_bytes());
        v.extend_from_slice(&(img.len() as u32).to_le_bytes());
        v.extend_from_slice(&off.to_le_bytes());
        off += img.len() as u32;
    }
    for img in imgs {
        v.extend_from_slice(&img);
    }
    v
}

/// A compiled resource file (.res) holding the icon group as resource 1
/// (`RT_GROUP_ICON`) with its images as `RT_ICON` 1..n; `link.exe` takes
/// it as an input.
pub fn res() -> Vec<u8> {
    fn entry(v: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
        let le32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        let le16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
        le32(v, data.len() as u32);
        le32(v, 32);
        le16(v, 0xFFFF);
        le16(v, kind);
        le16(v, 0xFFFF);
        le16(v, id);
        le32(v, 0); // data version
        le16(v, flags);
        le16(v, if kind == 0 { 0 } else { 0x0409 }); // language: en-US
        le32(v, 0); // version
        le32(v, 0); // characteristics
        v.extend_from_slice(data);
        while v.len() % 4 != 0 {
            v.push(0);
        }
    }
    let mut v = Vec::new();
    // Leading empty entry that marks a 32-bit .res file.
    entry(&mut v, 0, 0, 0, &[]);
    let mut group = vec![0, 0, 1, 0];
    group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    for (i, &s) in SIZES.iter().enumerate() {
        let img = dib(s);
        let id = i as u16 + 1;
        entry(&mut v, 3, id, 0x1010, &img);
        let b = if s >= 256 { 0 } else { s as u8 };
        group.extend_from_slice(&[b, b, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&32u16.to_le_bytes());
        group.extend_from_slice(&(img.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut v, 14, 1, 0x1030, &group);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_sizes_are_round_and_crisp() {
        for s in [16u32, 32] {
            let px = render(s);
            let a = |x: u32, y: u32| px[((y * s + x) * 4 + 3) as usize];
            // Transparent corners, an opaque body, a clear centre hole.
            assert_eq!(a(0, 0), 0);
            assert_eq!(a(s - 1, s - 1), 0);
            assert_eq!(a(s / 2, 2), 255, "rim at {s}");
            assert_eq!(a(3, s / 2), 255, "flesh at {s}");
            if s >= 32 {
                assert!(a(s / 2, s / 2) < 200, "hole at {s}");
            }
        }
    }

    #[test]
    fn ico_and_res_are_well_formed() {
        let ico = ico();
        assert_eq!(&ico[..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([ico[4], ico[5]]) as usize, SIZES.len());
        let res = res();
        // Null entry, one RT_ICON per size, the group.
        let (mut off, mut n) = (0usize, 0);
        while off < res.len() {
            let len = u32::from_le_bytes(res[off..off + 4].try_into().unwrap()) as usize;
            let hdr = u32::from_le_bytes(res[off + 4..off + 8].try_into().unwrap()) as usize;
            off += (hdr + len).div_ceil(4) * 4;
            n += 1;
        }
        assert_eq!(off, res.len());
        assert_eq!(n, SIZES.len() + 2);
    }
}
