//! Colours, in the two encodings the painters already use:
//!
//! * "COLORREF" (`0x00BBGGRR`, opaque), made with [`rgb`];
//! * ARGB (`0xAARRGGBB`, straight alpha), made with [`argb`], [`ca`],
//!   [`wa`] and [`ka`].
//!
//! Keeping them means skin and paint code moves over from the Win32 build
//! without touching a single colour value.

/// A COLORREF: `0x00BBGGRR`.
pub type ColorRef = u32;

/// COLORREF from red, green, blue.
pub const fn rgb(r: u8, g: u8, b: u8) -> ColorRef {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// COLORREF (0x00BBGGRR) → opaque ARGB.
pub const fn argb(c: ColorRef) -> u32 {
    0xFF00_0000 | (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16) & 0xFF
}

/// COLORREF + alpha → ARGB.
pub const fn ca(c: ColorRef, a: u8) -> u32 {
    (argb(c) & 0x00FF_FFFF) | (a as u32) << 24
}

/// White with alpha.
pub const fn wa(a: u8) -> u32 {
    (a as u32) << 24 | 0x00FF_FFFF
}

/// Black with alpha.
pub const fn ka(a: u8) -> u32 {
    (a as u32) << 24
}

/// Red, green, blue of a COLORREF.
pub const fn parts(c: ColorRef) -> (u8, u8, u8) {
    ((c & 0xFF) as u8, (c >> 8 & 0xFF) as u8, (c >> 16 & 0xFF) as u8)
}

/// Mix two COLORREFs: `t` = 0 gives `a`, 1 gives `b`.
pub fn mix(a: ColorRef, b: ColorRef, t: f32) -> ColorRef {
    let (ar, ag, ab) = parts(a);
    let (br, bg, bb) = parts(b);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

/// Blend two ARGB colours (straight alpha) `t` of the way from `a` to `b`.
pub fn lerp_argb(a: u32, b: u32, t: f32) -> u32 {
    let ch = |sh: u32| {
        let (x, y) = (((a >> sh) & 0xFF) as f32, ((b >> sh) & 0xFF) as f32);
        ((x + (y - x) * t).round().clamp(0.0, 255.0) as u32) << sh
    };
    ch(0) | ch(8) | ch(16) | ch(24)
}

/// ARGB → tiny-skia colour.
pub(crate) fn sk(c: u32) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(rgb(0x12, 0x34, 0x56), 0x0056_3412);
        assert_eq!(argb(rgb(0x12, 0x34, 0x56)), 0xFF12_3456);
        assert_eq!(ca(rgb(1, 2, 3), 0x80), 0x8001_0203);
        assert_eq!(wa(10), 0x0AFF_FFFF);
        assert_eq!(ka(10), 0x0A00_0000);
        assert_eq!(mix(rgb(0, 0, 0), rgb(255, 255, 255), 0.5), rgb(128, 128, 128));
        assert_eq!(lerp_argb(0xFF00_0000, 0xFFFF_FFFF, 0.5), 0xFF80_8080);
    }
}
