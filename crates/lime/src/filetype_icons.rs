//! Per-filetype document icons (Explorer `DefaultIcon` for the file types
//! the installer associates with Lime): a white page with a folded corner,
//! the small lime-disc emblem, and a coloured label band with a short bold
//! label. Each type has its own accent; `.cue` sheets show a tracklist,
//! playlists show lines and a play triangle.
//!
//! Small sizes (16-64 px) use pixel-exact layouts and a pixel font so edges
//! and letters land on the pixel grid; 96 px and up use the same glyphs as
//! round-capped strokes. Plain Rust: `build.rs` includes this file (with
//! `icon.rs` for the emblem) and links every icon into Lime.exe as
//! `RT_GROUP_ICON` resources with the stable ids in [`IDS`], so the
//! registry can point at `"Lime.exe,-<id>"`.

use crate::icon;

/// Straight-alpha RGBA, 0..1.
type Px = [f32; 4];

fn hex(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0]
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn sat(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn over(dst: Px, src: [f32; 3], a: f32) -> Px {
    let a = sat(a);
    let oa = a + dst[3] * (1.0 - a);
    if oa <= 0.0 {
        return [0.0; 4];
    }
    let ch = |i: usize| (src[i] * a + dst[i] * dst[3] * (1.0 - a)) / oa;
    [ch(0), ch(1), ch(2), oa]
}

/// Icon group resource ids (`"Lime.exe,-<id>"`) and their keys. Stable:
/// the installer writes them into the registry.
pub const IDS: &[(u16, &str)] = &[
    (101, "flac"),
    (102, "mp3"),
    (103, "m4a"),
    (104, "aac"),
    (105, "ogg"),
    (106, "opus"),
    (107, "wav"),
    (108, "aiff"),
    (109, "wv"),
    (110, "ape"),
    (111, "cue"),
    (112, "playlist"),
    (113, "audio"),
];

/// File extension (lower case, no dot) to icon group id. ALAC lives in
/// `.m4a` files; extensions not listed use the generic audio icon (113).
pub const EXTS: &[(&str, u16)] = &[
    ("flac", 101),
    ("mp3", 102),
    ("m4a", 103),
    ("aac", 104),
    ("ogg", 105),
    ("oga", 105),
    ("opus", 106),
    ("wav", 107),
    ("aiff", 108),
    ("aif", 108),
    ("aifc", 108),
    ("wv", 109),
    ("ape", 110),
    ("cue", 111),
    ("m3u", 112),
    ("m3u8", 112),
    ("pls", 112),
];

/// Generic audio icon id (any other audio extension).
pub const GENERIC_ID: u16 = 113;

/// Icon group id for an extension (with or without the dot, any case).
pub fn id_for_ext(ext: &str) -> u16 {
    let e = ext.trim_start_matches('.').to_ascii_lowercase();
    EXTS.iter().find(|(x, _)| *x == e).map_or(GENERIC_ID, |(_, id)| *id)
}

/// Sizes stored per icon (same set as the app icon).
pub const SIZES: [u32; 10] = icon::SIZES;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Audio,
    Cue,
    Playlist,
    Generic,
}

struct Spec {
    id: u16,
    label: &'static str,
    /// Band colour.
    band: u32,
    /// Label colour on the band.
    ink: u32,
    kind: Kind,
}

const WHITE: u32 = 0xFFFFFF;

const SPECS: &[Spec] = &[
    Spec { id: 101, label: "FLAC", band: 0x86D41E, ink: 0x163A04, kind: Kind::Audio },
    Spec { id: 102, label: "MP3", band: 0xF57C14, ink: WHITE, kind: Kind::Audio },
    Spec { id: 103, label: "M4A", band: 0x2B8DEE, ink: WHITE, kind: Kind::Audio },
    Spec { id: 104, label: "AAC", band: 0x2847C2, ink: WHITE, kind: Kind::Audio },
    Spec { id: 105, label: "OGG", band: 0x8A3FD1, ink: WHITE, kind: Kind::Audio },
    Spec { id: 106, label: "OPUS", band: 0xC2369C, ink: WHITE, kind: Kind::Audio },
    Spec { id: 107, label: "WAV", band: 0x6A7B8C, ink: WHITE, kind: Kind::Audio },
    Spec { id: 108, label: "AIFF", band: 0xD7333A, ink: WHITE, kind: Kind::Audio },
    Spec { id: 109, label: "WV", band: 0x109E94, ink: WHITE, kind: Kind::Audio },
    Spec { id: 110, label: "APE", band: 0xF4B21C, ink: 0x4A2E00, kind: Kind::Audio },
    Spec { id: 111, label: "CUE", band: 0x2C3E6E, ink: WHITE, kind: Kind::Cue },
    Spec { id: 112, label: "LIST", band: 0xE2457A, ink: WHITE, kind: Kind::Playlist },
    Spec { id: 113, label: "", band: 0x3E444B, ink: 0xA8E436, kind: Kind::Generic },
];

// ---------------------------------------------------------------- glyphs --

/// Polylines on a cell grid (cell centres at integer points): the 5x7 set
/// spans x 0..4, y 0..6; the 3x5 set x 0..2, y 0..4.
type Glyph = &'static [&'static [(i8, i8)]];

fn glyph7(c: char) -> Glyph {
    match c {
        'F' => &[&[(4, 0), (0, 0), (0, 6)], &[(0, 3), (3, 3)]],
        'L' => &[&[(0, 0), (0, 6), (4, 6)]],
        'A' => &[&[(0, 6), (0, 1), (1, 0), (3, 0), (4, 1), (4, 6)], &[(0, 3), (4, 3)]],
        'C' => &[&[(4, 1), (3, 0), (1, 0), (0, 1), (0, 5), (1, 6), (3, 6), (4, 5)]],
        'M' => &[&[(0, 6), (0, 0), (2, 2), (4, 0), (4, 6)], &[(2, 2), (2, 3)]],
        'P' => &[&[(0, 6), (0, 0), (3, 0), (4, 1), (4, 2), (3, 3), (0, 3)]],
        '3' => &[&[(0, 1), (1, 0), (3, 0), (4, 1), (4, 2), (3, 3), (1, 3)], &[(3, 3), (4, 4), (4, 5), (3, 6), (1, 6), (0, 5)]],
        '4' => &[&[(3, 6), (3, 0), (0, 3), (0, 4), (4, 4)]],
        'O' => &[&[(1, 0), (3, 0), (4, 1), (4, 5), (3, 6), (1, 6), (0, 5), (0, 1), (1, 0)]],
        'G' => &[&[(4, 1), (3, 0), (1, 0), (0, 1), (0, 5), (1, 6), (3, 6), (4, 5), (4, 3), (2, 3)]],
        'U' => &[&[(0, 0), (0, 5), (1, 6), (3, 6), (4, 5), (4, 0)]],
        'S' => &[&[(4, 1), (3, 0), (1, 0), (0, 1), (0, 2), (1, 3), (3, 3), (4, 4), (4, 5), (3, 6), (1, 6), (0, 5)]],
        'W' => &[&[(0, 0), (0, 6), (2, 4), (4, 6), (4, 0)], &[(2, 4), (2, 3)]],
        'V' => &[&[(0, 0), (0, 4), (2, 6), (4, 4), (4, 0)]],
        'I' => &[&[(0, 0), (2, 0)], &[(1, 0), (1, 6)], &[(0, 6), (2, 6)]],
        'E' => &[&[(4, 0), (0, 0), (0, 6), (4, 6)], &[(0, 3), (3, 3)]],
        'T' => &[&[(0, 0), (4, 0)], &[(2, 0), (2, 6)]],
        // Music note (generic audio).
        '*' => &[&[(3, 5), (3, 0), (4, 1), (4, 2)], &[(1, 4), (2, 4), (3, 5), (2, 6), (1, 6), (0, 5), (1, 4)], &[(1, 5), (2, 5)]],
        _ => &[],
    }
}

fn glyph5(c: char) -> Glyph {
    match c {
        'F' => &[&[(2, 0), (0, 0), (0, 4)], &[(0, 2), (1, 2)]],
        'L' => &[&[(0, 0), (0, 4), (2, 4)]],
        'A' => &[&[(0, 4), (0, 1), (1, 0), (2, 1), (2, 4)], &[(0, 2), (2, 2)]],
        'C' => &[&[(2, 0), (1, 0), (0, 1), (0, 3), (1, 4), (2, 4)]],
        'M' => &[&[(0, 4), (0, 0), (2, 2), (4, 0), (4, 4)]],
        'P' => &[&[(0, 4), (0, 0), (2, 0), (2, 2), (0, 2)]],
        '3' => &[&[(0, 0), (2, 0), (2, 4), (0, 4)], &[(1, 2), (2, 2)]],
        '4' => &[&[(0, 0), (0, 2), (2, 2)], &[(2, 0), (2, 4)]],
        'O' => &[&[(0, 0), (2, 0), (2, 4), (0, 4), (0, 0)]],
        'G' => &[&[(2, 0), (0, 0), (0, 4), (2, 4), (2, 2)]],
        'U' => &[&[(0, 0), (0, 4), (2, 4), (2, 0)]],
        'S' => &[&[(2, 0), (0, 0), (0, 2), (2, 2), (2, 4), (0, 4)]],
        'W' => &[&[(0, 0), (0, 4), (2, 2), (4, 4), (4, 0)]],
        'V' => &[&[(0, 0), (0, 3), (1, 4), (2, 3), (2, 0)]],
        'I' => &[&[(0, 0), (2, 0)], &[(1, 0), (1, 4)], &[(0, 4), (2, 4)]],
        'E' => &[&[(2, 0), (0, 0), (0, 4), (2, 4)], &[(0, 2), (1, 2)]],
        'T' => &[&[(0, 0), (2, 0)], &[(1, 0), (1, 4)]],
        '*' => &[&[(2, 3), (2, 0)], &[(0, 3), (1, 3), (1, 4), (0, 4), (0, 3)], &[(2, 0), (2, 1)]],
        _ => &[],
    }
}

fn seg_dist(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { sat(((px - a.0) * dx + (py - a.1) * dy) / l2) } else { 0.0 };
    let (cx, cy) = (a.0 + dx * t - px, a.1 + dy * t - py);
    (cx * cx + cy * cy).sqrt()
}

fn glyph_dist(g: Glyph, x: f32, y: f32) -> f32 {
    let mut d = f32::MAX;
    for line in g {
        for w in line.windows(2) {
            d = d.min(seg_dist(x, y, (w[0].0 as f32, w[0].1 as f32), (w[1].0 as f32, w[1].1 as f32)));
        }
        if line.len() == 1 {
            d = d.min(seg_dist(x, y, (line[0].0 as f32, line[0].1 as f32), (line[0].0 as f32, line[0].1 as f32)));
        }
    }
    d
}

#[derive(Clone, Copy)]
enum Font {
    /// 3x5 cells.
    Small,
    /// 5x7 cells.
    Large,
}

impl Font {
    fn cells(self) -> (i32, i32) {
        match self {
            Font::Small => (3, 5),
            Font::Large => (5, 7),
        }
    }
    fn glyph(self, c: char) -> Glyph {
        match self {
            Font::Small => glyph5(c),
            Font::Large => glyph7(c),
        }
    }
}

/// How the label is drawn.
#[derive(Clone, Copy)]
enum Text {
    None,
    /// Pixel font: each cell is `cell`² px.
    Pixel { font: Font, cell: i32 },
    /// Round-capped strokes on the 5x7 grid: `u` px per cell, stroke width.
    Stroke { u: f32, w: f32 },
}

/// Width of a glyph in cells (rightmost point + 1).
fn glyph_w(g: Glyph) -> i32 {
    g.iter().flat_map(|l| l.iter()).map(|p| p.0 as i32 + 1).max().unwrap_or(1)
}

/// A label laid out in pixels.
struct Label {
    /// Glyphs with their left edge (px) and width in cells.
    glyphs: Vec<(Glyph, f32, i32)>,
    text: Text,
    /// Top of the text box (px).
    oy: f32,
    /// Bounding box (px) for a quick reject.
    bb: [f32; 4],
    /// Pixel fonts: rasterised cells, per glyph, row-major.
    cells: Vec<Vec<bool>>,
}

impl Label {
    fn new(s: &str, text: Text, band: [f32; 4]) -> Label {
        let (font, cell_w, cell_h, gap) = match text {
            Text::None => return Label { glyphs: Vec::new(), text, oy: 0.0, bb: [0.0; 4], cells: Vec::new() },
            Text::Pixel { font, cell } => {
                let (_, ch) = font.cells();
                (font, cell as f32, (ch * cell) as f32, cell as f32)
            }
            Text::Stroke { u, .. } => (Font::Large, u, 7.0 * u, u * 1.15),
        };
        let widths: Vec<f32> = s.chars().map(|c| glyph_w(font.glyph(c)) as f32 * cell_w).collect();
        let n = widths.len() as f32;
        let tw = widths.iter().sum::<f32>() + (n - 1.0).max(0.0) * gap;
        let mut ox = band[0] + (band[2] - band[0] - tw) / 2.0;
        let mut oy = band[1] + (band[3] - band[1] - cell_h) / 2.0;
        if let Text::Pixel { .. } = text {
            ox = ox.round();
            oy = oy.round();
        }
        let mut glyphs = Vec::new();
        let mut cells = Vec::new();
        let mut x = ox;
        for (c, w) in s.chars().zip(&widths) {
            let g = font.glyph(c);
            let cw = glyph_w(g);
            glyphs.push((g, x, cw));
            x += w + gap;
            let (_, ch) = font.cells();
            let mut v = vec![false; (cw * ch) as usize];
            for j in 0..ch {
                for k in 0..cw {
                    v[(j * cw + k) as usize] = glyph_dist(g, k as f32, j as f32) <= 0.52;
                }
            }
            cells.push(v);
        }
        let pad = match text {
            Text::Stroke { w, .. } => w,
            _ => 0.0,
        };
        Label { glyphs, text, oy, bb: [ox - pad, oy - pad, ox + tw + pad, oy + cell_h + pad], cells }
    }

    /// Ink coverage (0 or 1) of the sample point.
    fn hit(&self, x: f32, y: f32) -> bool {
        if x < self.bb[0] || x >= self.bb[2] || y < self.bb[1] || y >= self.bb[3] {
            return false;
        }
        match self.text {
            Text::None => false,
            Text::Pixel { font, cell } => {
                let (_, ch) = font.cells();
                for (gi, &(_, gx, cw)) in self.glyphs.iter().enumerate() {
                    if x >= gx && x < gx + (cw * cell) as f32 {
                        let k = ((x - gx) / cell as f32).floor() as i32;
                        let j = ((y - self.oy) / cell as f32).floor() as i32;
                        return (0..cw).contains(&k) && (0..ch).contains(&j) && self.cells[gi][(j * cw + k) as usize];
                    }
                }
                false
            }
            Text::Stroke { u, w } => {
                for (g, gx, _) in &self.glyphs {
                    let lx = (x - gx) / u - 0.5;
                    let ly = (y - self.oy) / u - 0.5;
                    if (-2.0..7.0).contains(&lx) && glyph_dist(g, lx, ly) * u <= w / 2.0 {
                        return true;
                    }
                }
                false
            }
        }
    }
}

// ---------------------------------------------------------------- layout --

/// Geometry of one icon size, in pixels.
struct Lay {
    /// Page: left, top, right, bottom.
    page: [f32; 4],
    fold: f32,
    /// Corner radius of the page (not the folded corner).
    rad: f32,
    /// Keyline width.
    line: f32,
    band: [f32; 4],
    band_rad: f32,
    /// Band keyline width (0 = none).
    band_line: f32,
    /// Emblem: left, top, diameter (px).
    emblem: (f32, f32, u32),
    text: Text,
    /// Lines / tracklist area (cue, playlist): left, top, right, bottom.
    motif: [f32; 4],
    /// Thickness of a motif line.
    row: f32,
    /// Glossy highlights and soft shadows.
    rich: bool,
}

fn lay(n: u32) -> Lay {
    let f = n as f32;
    let r4 = |a: f32, b: f32, c: f32, d: f32| [a, b, c, d];
    match n {
        16 => Lay {
            page: r4(2.0, 0.0, 14.0, 16.0),
            fold: 4.0,
            rad: 0.0,
            line: 1.0,
            band: r4(1.0, 8.0, 15.0, 14.0),
            band_rad: 0.0,
            band_line: 0.0,
            emblem: (4.0, 1.0, 6),
            text: Text::None,
            motif: r4(4.0, 2.0, 12.0, 7.0),
            row: 1.0,
            rich: false,
        },
        20 => Lay {
            page: r4(3.0, 0.0, 17.0, 20.0),
            fold: 5.0,
            rad: 0.0,
            line: 1.0,
            band: r4(1.0, 10.0, 19.0, 17.0),
            band_rad: 0.0,
            band_line: 0.0,
            emblem: (6.0, 2.0, 7),
            text: Text::None,
            motif: r4(5.0, 2.0, 15.0, 9.0),
            row: 1.0,
            rich: false,
        },
        24 => Lay {
            page: r4(3.0, 0.0, 21.0, 24.0),
            fold: 6.0,
            rad: 0.0,
            line: 1.0,
            band: r4(1.0, 12.0, 23.0, 20.0),
            band_rad: 1.0,
            band_line: 0.0,
            emblem: (6.0, 2.0, 9),
            text: Text::Pixel { font: Font::Small, cell: 1 },
            motif: r4(6.0, 3.0, 18.0, 10.0),
            row: 1.0,
            rich: false,
        },
        32 => Lay {
            page: r4(4.0, 0.0, 28.0, 32.0),
            fold: 7.0,
            rad: 1.0,
            line: 1.0,
            band: r4(1.0, 16.0, 31.0, 27.0),
            band_rad: 1.5,
            band_line: 1.0,
            emblem: (9.0, 3.0, 12),
            text: Text::Pixel { font: Font::Large, cell: 1 },
            motif: r4(7.0, 3.0, 25.0, 14.0),
            row: 1.0,
            rich: false,
        },
        40 => Lay {
            page: r4(5.0, 0.0, 35.0, 40.0),
            fold: 9.0,
            rad: 1.5,
            line: 1.0,
            band: r4(1.0, 20.0, 39.0, 34.0),
            band_rad: 2.0,
            band_line: 1.0,
            emblem: (12.0, 3.0, 15),
            text: Text::Pixel { font: Font::Small, cell: 2 },
            motif: r4(9.0, 4.0, 31.0, 17.0),
            row: 2.0,
            rich: true,
        },
        48 => Lay {
            page: r4(6.0, 0.0, 42.0, 48.0),
            fold: 11.0,
            rad: 2.0,
            line: 1.0,
            band: r4(2.0, 24.0, 46.0, 40.0),
            band_rad: 2.5,
            band_line: 1.0,
            emblem: (14.0, 4.0, 18),
            text: Text::Pixel { font: Font::Small, cell: 2 },
            motif: r4(11.0, 5.0, 37.0, 20.0),
            row: 2.0,
            rich: true,
        },
        64 => Lay {
            page: r4(8.0, 0.0, 56.0, 64.0),
            fold: 14.0,
            rad: 2.5,
            line: 1.0,
            band: r4(3.0, 32.0, 61.0, 52.0),
            band_rad: 3.0,
            band_line: 1.0,
            emblem: (19.0, 5.0, 24),
            text: Text::Pixel { font: Font::Large, cell: 2 },
            motif: r4(14.0, 6.0, 50.0, 27.0),
            row: 3.0,
            rich: true,
        },
        _ => {
            let k = |x: f32| (x * f).round();
            let band = [k(0.055), k(0.5), k(0.945), k(0.8)];
            let bw = band[2] - band[0];
            let bh = band[3] - band[1];
            let u = (bw * 0.82 / 23.0).min(bh * 0.58 / 7.0);
            let d = k(0.375) as u32;
            Lay {
                page: [k(0.125), 0.0, k(0.875), f],
                fold: k(0.22),
                rad: f * 0.04,
                line: (f / 64.0).max(1.0),
                band,
                band_rad: f * 0.045,
                band_line: (f / 96.0).max(1.0),
                emblem: (k(0.5) - (d / 2) as f32 - k(0.03), k(0.08), d),
                text: Text::Stroke { u, w: u * 1.32 },
                motif: [k(0.22), k(0.1), k(0.78), k(0.43)],
                row: k(0.045),
                rich: true,
            }
        }
    }
}

// ------------------------------------------------------------- rendering --

/// Signed distance to a rounded box (negative inside).
fn box_sdf(x: f32, y: f32, b: [f32; 4], r: f32) -> f32 {
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let (hx, hy) = ((b[2] - b[0]) / 2.0 - r, (b[3] - b[1]) / 2.0 - r);
    let (qx, qy) = ((x - cx).abs() - hx, (y - cy).abs() - hy);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    out + qx.max(qy).min(0.0) - r
}

/// Motif shapes (cue tracklist, playlist lines) as filled rectangles /
/// triangles: returns (colour, alpha) of the topmost shape at the point.
struct Motif {
    rects: Vec<([f32; 4], [f32; 3])>,
    /// Lime dots: centre x, y, radius.
    dots: Vec<(f32, f32, f32)>,
    /// Play triangle: tip right; (left, top, right, bottom).
    tri: Option<[f32; 4]>,
}

fn motif(kind: Kind, l: &Lay, n: u32, accent: u32) -> Motif {
    let mut rects = Vec::new();
    let mut dots = Vec::new();
    let mut tri = None;
    let [x0, y0, x1, y1] = l.motif;
    let th = l.row;
    let ink = hex(0x56616C);
    let lime = hex(0x6DBB14);
    // Right edge available at height y (the folded corner cuts the top).
    let fold_x = |y: f32| {
        let fx = l.page[2] - l.fold - l.line - th.max(1.0);
        if y < l.page[1] + l.fold + l.line {
            fx
        } else {
            x1
        }
    };
    match kind {
        Kind::Cue => {
            let rows = if n <= 20 { 3 } else { 4 };
            let step = ((y1 - y0 - th) / (rows - 1) as f32).floor().max(th + 1.0);
            for i in 0..rows {
                let y = y0 + i as f32 * step;
                // Track bullets: accent ticks when tiny, lime squares, then
                // lime dots (little discs) from 64 px.
                let bullet = if n >= 32 { (th * 2.0).min(step - 1.0).max(th) } else { th };
                let by = y - ((bullet - th) / 2.0).floor();
                if n >= 64 {
                    let r = (step * 0.34).min(th * 1.1);
                    dots.push((x0 + bullet / 2.0, y + th / 2.0, r));
                } else {
                    rects.push(([x0, by, x0 + bullet + if n <= 20 { 1.0 } else { 0.0 }, by + bullet], if n <= 20 { hex(accent) } else { lime }));
                }
                let lx = x0 + bullet + if n <= 20 { 2.0 } else { (th * 1.5).round().max(2.0) };
                let full = fold_x(y);
                let len = [1.0, 0.8, 0.92, 0.7][i % 4];
                let rx = (lx + (full - lx) * len).round();
                rects.push(([lx, y, rx.max(lx + 1.0), y + th], ink));
            }
        }
        Kind::Playlist => {
            let rows = 3;
            let step = ((y1 - y0 - th) / (rows - 1) as f32).floor().max(th + 1.0);
            let tw = ((x1 - x0) * 0.36).round().max(3.0);
            let th_tri = (tw * 1.15).round().max(4.0).min(y1 - y0 + th);
            let tb = y1 + th;
            let tl = x1 - tw;
            tri = Some([tl, tb - th_tri, x1, tb]);
            for i in 0..rows {
                let y = y0 + i as f32 * step;
                let mut rx = fold_x(y);
                if y + th > tb - th_tri - 1.0 {
                    rx = tl - (th * 1.5).round().max(1.0);
                }
                let rx = if i == 0 { rx.min(x0 + ((x1 - x0) * 0.8).round()) } else { rx };
                rects.push(([x0, y, rx, y + th], ink));
            }
        }
        _ => {}
    }
    Motif { rects, dots, tri }
}

struct Ctx<'a> {
    s: &'a Spec,
    l: Lay,
    label: Label,
    motif: Motif,
    n: f32,
}

fn sample(c: &Ctx, x: f32, y: f32) -> Px {
    let l = &c.l;
    let s = c.s;
    let mut px: Px = [0.0; 4];
    let [pl, pt, pr, pb] = l.page;
    // Soft shadow under the page (large sizes).
    if l.rich && c.n >= 96.0 {
        let d = box_sdf(x, y - c.n * 0.012, [pl, pt, pr, pb], l.rad);
        let a = (1.0 - sat((d + c.n * 0.004) / (c.n * 0.03))) * 0.22;
        px = over(px, [0.0, 0.0, 0.0], a);
    }
    // Page body: rounded box minus the folded corner.
    let diag = ((x - (pr - l.fold)) - (y - pt)) / std::f32::consts::SQRT_2;
    let d = box_sdf(x, y, l.page, l.rad).max(diag);
    let accent = hex(s.band);
    if d < 0.0 {
        let t = sat((y - pt) / (pb - pt));
        let mut col = mix(hex(0xFFFFFF), hex(0xE6EAEE), t);
        if s.kind == Kind::Cue {
            col = mix(hex(0xFFFDF4), hex(0xEDE8D8), t);
        }
        col = mix(col, accent, 0.05);
        // Shadow cast by the flap onto the page.
        if l.rich {
            let fx = pr - l.fold;
            let fy = pt + l.fold;
            if x < fx + 0.5 && y > pt && x > fx - l.fold * 0.35 && y < fy + l.fold * 0.35 {
                let k = sat(1.0 - ((fx - x).max(0.0) + (y - fy).max(0.0)) / (l.fold * 0.35));
                col = mix(col, hex(0x9AA4AE), k * 0.22);
            }
        }
        // Keyline.
        if d > -l.line {
            col = mix(col, hex(0x7A848E), 0.9);
        }
        px = over(px, col, 1.0);
        // Folded flap: triangle (r-f, t), (r-f, t+f), (r, t+f).
        let fx = pr - l.fold;
        let fy = pt + l.fold;
        if x >= fx && y <= fy && diag <= 0.0 {
            let u = sat(((x - fx) + (fy - y)) / l.fold);
            let mut fc = mix(hex(0xF7F9FB), hex(0xC9D1D9), u);
            fc = mix(fc, accent, 0.06);
            let edge = x < fx + l.line || y > fy - l.line || diag > -l.line;
            if edge {
                fc = mix(fc, hex(0x7A848E), 0.9);
            }
            px = over(px, fc, 1.0);
        }
    }
    // Motif.
    for (r, col) in &c.motif.rects {
        if x >= r[0] && x < r[2] && y >= r[1] && y < r[3] {
            px = over(px, *col, 1.0);
        }
    }
    for &(cx, cy, r) in &c.motif.dots {
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        if d < r {
            let col = if d > r - l.line * 1.2 { hex(0x2F6A08) } else { mix(hex(0xC8F55A), hex(0x7CC41A), sat((y - cy + r) / (2.0 * r))) };
            px = over(px, col, 1.0);
        }
    }
    if let Some([tl, tt, tr, tb]) = c.motif.tri {
        let my = (tt + tb) / 2.0;
        let hw = (tb - tt) / 2.0;
        if x >= tl && x < tr {
            let k = 1.0 - (x - tl) / (tr - tl);
            if (y - my).abs() < hw * k {
                let outline = c.n >= 32.0 && ((y - my).abs() > hw * k - l.line * 1.3 || x < tl + l.line);
                px = over(px, if outline { hex(0x2F6A08) } else { hex(0x8CD62A) }, 1.0);
            }
        }
    }
    // Small analytic emblem (sizes without a rendered disc).
    let (ex, ey, ed) = l.emblem;
    if matches!(s.kind, Kind::Audio | Kind::Generic) && ed < 9 {
        let r = ed as f32 / 2.0;
        let (cx, cy) = (ex + r, ey + r);
        let dist = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        if dist < r {
            let col = if dist > r - 1.0 {
                hex(0x2E6A0C)
            } else if dist < 0.9 && ed >= 7 {
                hex(0x24461A)
            } else {
                mix(hex(0xC8F55A), hex(0x7CC41A), sat((y - ey) / ed as f32))
            };
            px = over(px, col, 1.0);
        }
    }
    // Label band.
    let bd = box_sdf(x, y, l.band, l.band_rad);
    if bd < 0.0 {
        let t = sat((y - l.band[1]) / (l.band[3] - l.band[1]));
        let mut col = mix(mix(accent, hex(0xFFFFFF), 0.18), mix(accent, hex(0x000000), 0.18), t);
        if l.rich && t < 0.48 {
            col = mix(col, hex(0xFFFFFF), 0.16 * (1.0 - t / 0.48) + 0.06);
        }
        if l.band_line > 0.0 && bd > -l.band_line {
            col = mix(accent, hex(0x000000), 0.42);
        } else if l.band_line == 0.0 && y >= l.band[3] - 1.0 {
            col = mix(accent, hex(0x000000), 0.32);
        }
        px = over(px, col, 1.0);
        if c.label.hit(x, y) {
            px = over(px, hex(s.ink), 1.0);
        }
    }
    px
}

/// Render one icon at `size`² px: straight-alpha RGBA, top-down.
fn render_spec(s: &Spec, size: u32) -> Vec<u8> {
    let l = lay(size);
    // The generic icon shows a music note instead of letters.
    let label_str = if s.kind == Kind::Generic { "*" } else { s.label };
    let text = match l.text {
        Text::Stroke { u, w } if s.kind == Kind::Generic => Text::Stroke { u: u * 1.3, w: w * 1.3 },
        t => t,
    };
    let label = Label::new(label_str, text, l.band);
    let motif = motif(s.kind, &l, size, s.band);
    let emblem = l.emblem;
    let ctx = Ctx { s, l, label, motif, n: size as f32 };
    let n = size as usize;
    let ss = if size <= 64 { 6 } else { 4 };
    let mut out = vec![0u8; n * n * 4];
    for j in 0..n {
        for i in 0..n {
            let mut acc = [0.0f32; 4];
            for sj in 0..ss {
                for si in 0..ss {
                    let x = i as f32 + (si as f32 + 0.5) / ss as f32;
                    let y = j as f32 + (sj as f32 + 0.5) / ss as f32;
                    let p = sample(&ctx, x, y);
                    acc[0] += p[0] * p[3];
                    acc[1] += p[1] * p[3];
                    acc[2] += p[2] * p[3];
                    acc[3] += p[3];
                }
            }
            let k = (ss * ss) as f32;
            let a = acc[3] / k;
            let o = (j * n + i) * 4;
            let un = |v: f32| if a > 0.0 { (v / k / a).clamp(0.0, 1.0) } else { 0.0 };
            out[o] = (un(acc[0]) * 255.0).round() as u8;
            out[o + 1] = (un(acc[1]) * 255.0).round() as u8;
            out[o + 2] = (un(acc[2]) * 255.0).round() as u8;
            out[o + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    // Emblem: the app icon's lime disc, composited at pixel resolution.
    let (ex, ey, ed) = emblem;
    if matches!(s.kind, Kind::Audio | Kind::Generic) && ed >= 9 {
        let disc = icon::render(ed);
        let (ox, oy) = (ex as i32, ey as i32);
        for j in 0..ed as i32 {
            for i in 0..ed as i32 {
                let (x, y) = (ox + i, oy + j);
                if x < 0 || y < 0 || x >= size as i32 || y >= size as i32 {
                    continue;
                }
                let so = ((j * ed as i32 + i) * 4) as usize;
                let sa = disc[so + 3] as f32 / 255.0;
                if sa <= 0.0 {
                    continue;
                }
                let o = ((y as usize) * n + x as usize) * 4;
                let d: Px = [out[o] as f32 / 255.0, out[o + 1] as f32 / 255.0, out[o + 2] as f32 / 255.0, out[o + 3] as f32 / 255.0];
                let p = over(d, [disc[so] as f32 / 255.0, disc[so + 1] as f32 / 255.0, disc[so + 2] as f32 / 255.0], sa);
                for c in 0..4 {
                    out[o + c] = (p[c].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
    out
}

fn spec(id: u16) -> &'static Spec {
    SPECS.iter().find(|s| s.id == id).expect("known icon id")
}

/// Render icon `id` (one of [`IDS`]) at `size`² px: straight-alpha RGBA.
pub fn render(id: u16, size: u32) -> Vec<u8> {
    render_spec(spec(id), size)
}

/// Icon image (`BITMAPINFOHEADER` + 32-bpp BGRA bottom-up + AND mask).
fn dib(rgba: &[u8], size: u32) -> Vec<u8> {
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

/// `RT_ICON` image id of icon group `id`, size index `i` (1000 + id*16 + i;
/// never collides with the app icon's 1..10).
pub fn image_id(id: u16, i: usize) -> u16 {
    1000 + id * 16 + i as u16
}

/// A compiled resource file (.res) with every file-type icon: groups
/// `RT_GROUP_ICON` [`IDS`], images `RT_ICON` [`image_id`]. Linked next to
/// the app icon's .res.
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
        le32(v, 0);
        le16(v, flags);
        le16(v, if kind == 0 { 0 } else { 0x0409 });
        le32(v, 0);
        le32(v, 0);
        v.extend_from_slice(data);
        while v.len() % 4 != 0 {
            v.push(0);
        }
    }
    let mut v = Vec::new();
    entry(&mut v, 0, 0, 0, &[]);
    for &(gid, _) in IDS {
        let mut group = vec![0, 0, 1, 0];
        group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
        for (i, &s) in SIZES.iter().enumerate() {
            let img = dib(&render(gid, s), s);
            let id = image_id(gid, i);
            entry(&mut v, 3, id, 0x1010, &img);
            let b = if s >= 256 { 0 } else { s as u8 };
            group.extend_from_slice(&[b, b, 0, 0]);
            group.extend_from_slice(&1u16.to_le_bytes());
            group.extend_from_slice(&32u16.to_le_bytes());
            group.extend_from_slice(&(img.len() as u32).to_le_bytes());
            group.extend_from_slice(&id.to_le_bytes());
        }
        entry(&mut v, 14, gid, 0x1030, &group);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_specs_and_exts() {
        assert_eq!(IDS.len(), SPECS.len());
        for (&(id, _), s) in IDS.iter().zip(SPECS) {
            assert_eq!(id, s.id);
            assert!(id > 100, "group ids stay above the app icon's");
        }
        for (_, id) in EXTS {
            assert!(IDS.iter().any(|(i, _)| i == id));
        }
        assert_eq!(id_for_ext(".FLAC"), 101);
        assert_eq!(id_for_ext("aif"), 108);
        assert_eq!(id_for_ext("m3u8"), 112);
        assert_eq!(id_for_ext("mpc"), GENERIC_ID);
        // Every label glyph exists in both fonts.
        for s in SPECS {
            for ch in s.label.chars() {
                assert!(!glyph7(ch).is_empty() && !glyph5(ch).is_empty(), "glyph {ch}");
            }
        }
    }

    #[test]
    fn icons_are_distinct_and_shaped() {
        for &s in &[16u32, 32] {
            let all: Vec<Vec<u8>> = IDS.iter().map(|(id, _)| render(*id, s)).collect();
            for (i, a) in all.iter().enumerate() {
                let alpha = |x: u32, y: u32| a[((y * s + x) * 4 + 3) as usize];
                assert_eq!(alpha(0, 0), 0, "transparent corner");
                assert_eq!(alpha(s - 1, 0), 0, "folded corner cut");
                assert_eq!(alpha(s / 2, s - 1), 255, "page bottom");
                for b in &all[i + 1..] {
                    assert_ne!(a, b, "icons differ at {s}");
                }
            }
        }
    }

    #[test]
    fn res_is_well_formed() {
        let res = res();
        let (mut off, mut groups, mut images) = (0usize, Vec::new(), 0);
        while off < res.len() {
            let len = u32::from_le_bytes(res[off..off + 4].try_into().unwrap()) as usize;
            let hdr = u32::from_le_bytes(res[off + 4..off + 8].try_into().unwrap()) as usize;
            let kind = u16::from_le_bytes([res[off + 10], res[off + 11]]);
            let id = u16::from_le_bytes([res[off + 14], res[off + 15]]);
            match kind {
                14 => groups.push(id),
                3 => {
                    assert!(id > 10);
                    images += 1;
                }
                _ => {}
            }
            off += (hdr + len).div_ceil(4) * 4;
        }
        assert_eq!(off, res.len());
        assert_eq!(groups, IDS.iter().map(|(i, _)| *i).collect::<Vec<_>>());
        assert_eq!(images, IDS.len() * SIZES.len());
    }

    /// Preview sheet: every icon at every size on light and dark
    /// backgrounds (`LIME_ICON_PREVIEW`), plus 4x zooms of 16/24/32 next to
    /// it (`*_zoom.png`).
    #[test]
    #[ignore]
    fn preview_sheet() {
        let Some(path) = std::env::var_os("LIME_ICON_PREVIEW") else { return };
        let bgs = [[0xF3u8, 0xF3, 0xF3, 255], [0x1C, 0x1E, 0x22, 255]];
        let blit = |img: &mut image::RgbaImage, rgba: &[u8], s: u32, ox: u32, oy: u32, z: u32| {
            for j in 0..s * z {
                for i in 0..s * z {
                    let o = (((j / z) * s + i / z) * 4) as usize;
                    let a = rgba[o + 3] as f32 / 255.0;
                    let (x, y) = (ox + i, oy + j);
                    let d = img.get_pixel(x, y).0;
                    let c = |k: usize| (rgba[o + k] as f32 * a + d[k] as f32 * (1.0 - a)).round() as u8;
                    img.put_pixel(x, y, image::Rgba([c(0), c(1), c(2), 255]));
                }
            }
        };
        // All sizes: per icon a 266 px column: 256, then 128 + 96, then 16..64.
        let (cw, ph) = (266u32, 256 + 128 + 64 + 50);
        let mut img = image::RgbaImage::new(IDS.len() as u32 * cw + 10, ph * 2);
        for (pi, bg) in bgs.iter().enumerate() {
            let py = pi as u32 * ph;
            for y in py..py + ph {
                for x in 0..img.width() {
                    img.put_pixel(x, y, image::Rgba(*bg));
                }
            }
            for (k, (id, _)) in IDS.iter().enumerate() {
                let ox = 10 + k as u32 * cw;
                blit(&mut img, &render(*id, 256), 256, ox, py + 10, 1);
                blit(&mut img, &render(*id, 128), 128, ox, py + 276, 1);
                blit(&mut img, &render(*id, 96), 96, ox + 140, py + 276, 1);
                let mut x = ox;
                for &s in &[16u32, 20, 24, 32, 40, 48, 64] {
                    if x + s > ox + 256 {
                        break;
                    }
                    blit(&mut img, &render(*id, s), s, x, py + 414 + (64 - s), 1);
                    x += s + 4;
                }
            }
        }
        img.save(&path).unwrap();
        // 4x zooms of the pixel-tuned sizes.
        let zoom = [16u32, 24, 32];
        let zh: u32 = zoom.iter().map(|z| z * 4 + 8).sum::<u32>() + 8;
        let mut z = image::RgbaImage::new(IDS.len() as u32 * 136 + 10, zh * 2);
        for (pi, bg) in bgs.iter().enumerate() {
            let py = pi as u32 * zh;
            for y in py..py + zh {
                for x in 0..z.width() {
                    z.put_pixel(x, y, image::Rgba(*bg));
                }
            }
            for (k, (id, _)) in IDS.iter().enumerate() {
                let mut y = py + 8;
                for &s in &zoom {
                    blit(&mut z, &render(*id, s), s, 10 + k as u32 * 136, y, 4);
                    y += s * 4 + 8;
                }
            }
        }
        let p = std::path::PathBuf::from(&path);
        z.save(p.with_file_name(format!("{}_zoom.png", p.file_stem().unwrap().to_string_lossy()))).unwrap();
    }
}
