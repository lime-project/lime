//! Colour extraction from thumbnails: average and dominant colour (grid
//! placeholders), and a background + primary/secondary text colour set for
//! an expanded album view, with guaranteed contrast.
//!
//! Background = the most common colour around the image border (that's what
//! the text sits next to). Text colours = the most common colours in the
//! whole image that are clearly distinct from the background and meet WCAG
//! contrast (primary ≥ 4.5:1, secondary ≥ 3:1); otherwise synthesised from
//! white/black.

use crate::Thumb;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const WHITE: Rgb = Rgb { r: 255, g: 255, b: 255 };
    pub const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Rgb { r, g, b }
    }

    /// Win32 `COLORREF` (0x00BBGGRR).
    pub fn colorref(self) -> u32 {
        self.r as u32 | (self.g as u32) << 8 | (self.b as u32) << 16
    }

    /// WCAG relative luminance, 0..=1.
    pub fn luminance(self) -> f32 {
        fn lin(c: u8) -> f32 {
            let c = c as f32 / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    pub fn is_dark(self) -> bool {
        self.luminance() < 0.18
    }

    /// Linear mix: `t = 0` → self, `t = 1` → other.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
        Rgb::new(m(self.r, other.r), m(self.g, other.g), m(self.b, other.b))
    }

    fn dist2(self, o: Rgb) -> i32 {
        let d = |a: u8, b: u8| a as i32 - b as i32;
        d(self.r, o.r).pow(2) + d(self.g, o.g).pow(2) + d(self.b, o.b).pow(2)
    }
}

/// WCAG contrast ratio, 1..=21.
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Colours for an expanded view / grid placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtColors {
    pub background: Rgb,
    /// Contrast ≥ 4.5 against `background`.
    pub primary: Rgb,
    /// Contrast ≥ 3 against `background`, distinct from `primary`.
    pub secondary: Rgb,
    pub average: Rgb,
}

/// Un-premultiplied opaque-ish pixels (alpha ≥ 128), optionally only the
/// border ring.
fn pixels(t: &Thumb, border_only: bool) -> impl Iterator<Item = Rgb> + '_ {
    let ring = (t.width.min(t.height) / 10).max(1);
    let (w, h) = (t.width, t.height);
    t.bgra.as_chunks::<4>().0.iter().enumerate().filter_map(move |(i, p)| {
        if border_only {
            let (x, y) = (i as u32 % w, i as u32 / w);
            if x >= ring && y >= ring && x + ring < w && y + ring < h {
                return None;
            }
        }
        let a = p[3] as u32;
        if a < 128 {
            return None;
        }
        let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
        Some(Rgb::new(un(p[2]), un(p[1]), un(p[0])))
    })
}

/// Histogram over 4096 buckets (4 bits/channel) with per-bucket sums, so a
/// bucket's colour is the true mean of its pixels. Sorted by count desc.
fn histogram(px: impl Iterator<Item = Rgb>) -> Vec<(u32, Rgb)> {
    let mut count = vec![0u32; 4096];
    let mut sum = vec![[0u64; 3]; 4096];
    for c in px {
        let i = ((c.r as usize >> 4) << 8) | ((c.g as usize >> 4) << 4) | (c.b as usize >> 4);
        count[i] += 1;
        sum[i][0] += c.r as u64;
        sum[i][1] += c.g as u64;
        sum[i][2] += c.b as u64;
    }
    let mut out: Vec<(u32, Rgb)> = (0..4096)
        .filter(|&i| count[i] > 0)
        .map(|i| {
            let n = count[i] as u64;
            (count[i], Rgb::new((sum[i][0] / n) as u8, (sum[i][1] / n) as u8, (sum[i][2] / n) as u8))
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.0));
    out
}

/// Mean colour of the thumb (white for an empty/transparent one).
pub fn average_color(t: &Thumb) -> Rgb {
    let (mut s, mut n) = ([0u64; 3], 0u64);
    for c in pixels(t, false) {
        s[0] += c.r as u64;
        s[1] += c.g as u64;
        s[2] += c.b as u64;
        n += 1;
    }
    if n == 0 {
        return Rgb::WHITE;
    }
    Rgb::new((s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8)
}

/// Most common colour (merging near-identical shades). Best grid placeholder.
pub fn dominant_color(t: &Thumb) -> Rgb {
    merged(histogram(pixels(t, false))).first().map_or(Rgb::WHITE, |c| c.1)
}

/// Merge buckets within a small distance of a more popular one, so a
/// gradient of one hue counts as one colour.
fn merged(hist: Vec<(u32, Rgb)>) -> Vec<(u32, Rgb)> {
    let mut out: Vec<(u32, Rgb)> = Vec::new();
    for (n, c) in hist.into_iter().take(256) {
        if let Some(m) = out.iter_mut().find(|m| m.1.dist2(c) < 24 * 24) {
            m.0 += n;
        } else {
            out.push((n, c));
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.0));
    out
}

/// Push `c` towards white or black until it reaches `min` contrast on `bg`.
fn ensure_contrast(c: Rgb, bg: Rgb, min: f32) -> Rgb {
    if contrast_ratio(c, bg) >= min {
        return c;
    }
    let target = if bg.is_dark() { Rgb::WHITE } else { Rgb::BLACK };
    for step in 1..=20 {
        let m = c.mix(target, step as f32 / 20.0);
        if contrast_ratio(m, bg) >= min {
            return m;
        }
    }
    target
}

/// Background, primary and secondary text colours (plus average).
pub fn art_colors(t: &Thumb) -> ArtColors {
    let average = average_color(t);
    let background = merged(histogram(pixels(t, true))).first().map_or(average, |c| c.1);
    let all = merged(histogram(pixels(t, false)));
    let total: u32 = all.iter().map(|c| c.0).sum::<u32>().max(1);
    let min_share = total / 100; // ignore specks under 1 %
    let candidates: Vec<Rgb> = all
        .iter()
        .filter(|c| c.0 >= min_share && c.1.dist2(background) > 60 * 60)
        .map(|c| c.1)
        .collect();
    let fallback = if background.is_dark() { Rgb::WHITE } else { Rgb::new(16, 16, 16) };
    let primary = candidates
        .iter()
        .copied()
        .find(|&c| contrast_ratio(c, background) >= 4.5)
        .or_else(|| candidates.iter().copied().find(|&c| contrast_ratio(c, background) >= 3.0))
        .map_or(fallback, |c| ensure_contrast(c, background, 4.5));
    let secondary = candidates
        .iter()
        .copied()
        .filter(|&c| c.dist2(primary) > 48 * 48)
        .find(|&c| contrast_ratio(c, background) >= 3.0)
        .unwrap_or_else(|| ensure_contrast(primary.mix(background, 0.35), background, 3.0));
    ArtColors { background, primary, secondary, average }
}
