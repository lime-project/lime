//! Skins: colours, layout knobs and painter functions for every piece of
//! owner-drawn chrome. Two looks (all art procedural, own design), sharing
//! one layout, palette and typeface:
//!
//! * `midnight` (default): late-2000s glossy black player with its own
//!   window frame, bulbous glass transport in the top bar, a glowing lime
//!   LCD panel (seven-segment time, marquee title), dark lists/menus/dialogs.
//!   Bright electric lime is the light (glows, fills, selection, playing
//!   markers); a deep teal-green gives the glossy black its depth (ambient
//!   light, reflections, bezel and gradient tints).
//! * `midnight-flat`: the same layout and colours drawn flat: solid fills,
//!   hairline borders, no gloss, glows, bloom or reflections.
//!
//! Paint code asks `skin::cur()` for colours and calls the painters here, so
//! adding or tuning a skin touches mostly this file. Switching skins bumps
//! [`rev`] and sends [`wm_skin`] to every Lime window (see [`broadcast`]);
//! caches of skin-dependent pixels compare against [`rev`].

use crate::gfx::{argb, ca, ka, wa, Fill, G};
use crate::win::{fill, rgb};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

// ---------------------------------------------------------------- fonts ---

/// UI typeface of every skin (list, sidebar, menus, display, dialogs).
pub const FONT_FACE: &str = "Tahoma";

/// Shared UI fonts. Handles are created once per DPI and never destroyed,
/// so they can be cached freely (e.g. in another window's state).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Font {
    /// 8 pt — list rows, menus, sidebar, dialogs.
    Normal,
    /// 8 pt bold — selected sidebar item, grid album titles.
    Bold,
    /// 7.5 pt bold — sidebar section headers, small captions.
    Small,
    /// 11 pt bold — large titles.
    Big,
    /// 8 pt bold — window caption.
    Caption,
    /// 9 pt bold — LCD title line.
    LcdTitle,
    /// 8 pt — LCD artist/album line and small LCD readouts.
    Lcd,
}

impl Font {
    /// (height in 96-dpi px, weight).
    fn spec(self) -> (f32, i32) {
        match self {
            Font::Normal => (11.0, 400),
            Font::Bold => (11.0, 700),
            Font::Small => (10.0, 700),
            Font::Big => (15.0, 700),
            Font::Caption => (11.0, 700),
            Font::LcdTitle => (12.0, 700),
            Font::Lcd => (11.0, 400),
        }
    }
}

thread_local! {
    static DPI: Cell<u32> = const { Cell::new(96) };
    static FONTS: RefCell<Vec<(Font, u32, HFONT)>> = const { RefCell::new(Vec::new()) };
}

/// Set the DPI fonts are created for (main window DPI).
pub fn set_dpi(dpi: u32) {
    DPI.with(|d| d.set(dpi.max(48)));
}

/// A shared Tahoma UI font at the current DPI (UI thread only).
pub fn font(f: Font) -> HFONT {
    let dpi = DPI.with(|d| d.get());
    FONTS.with(|c| {
        if let Some(h) = c.borrow().iter().find(|e| e.0 == f && e.1 == dpi).map(|e| e.2) {
            return h;
        }
        let (h, weight) = f.spec();
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfHeight = -((h * dpi as f32 / 96.0).round() as i32);
        lf.lfWeight = weight;
        lf.lfCharSet = DEFAULT_CHARSET as u8;
        lf.lfQuality = CLEARTYPE_QUALITY as u8;
        lf.lfOutPrecision = OUT_TT_PRECIS as u8;
        for (i, ch) in FONT_FACE.encode_utf16().take(31).enumerate() {
            lf.lfFaceName[i] = ch;
        }
        let hf = unsafe { CreateFontIndirectW(&lf) };
        c.borrow_mut().push((f, dpi, hf));
        hf
    })
}

// ---------------------------------------------------------------- kinds ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Midnight,
    MidnightFlat,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Midnight, Kind::MidnightFlat];
    pub const DEFAULT: Kind = Kind::Midnight;

    pub fn name(self) -> &'static str {
        match self {
            Kind::Midnight => "midnight",
            Kind::MidnightFlat => "midnight-flat",
        }
    }

    /// Menu label (with mnemonic).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Midnight => "M&idnight",
            Kind::MidnightFlat => "Midnight &Flat",
        }
    }

    /// Plain display name (Preferences).
    pub fn title(self) -> &'static str {
        match self {
            Kind::Midnight => "Midnight",
            Kind::MidnightFlat => "Midnight Flat",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name().eq_ignore_ascii_case(s.trim()))
    }

    /// The skin a saved settings name selects: unknown names (including
    /// the retired graphite / metal / black / aero skins) fall back to the
    /// default.
    pub fn from_setting(s: &str) -> Kind {
        Kind::parse(s).unwrap_or(Kind::DEFAULT)
    }

    pub fn index(self) -> usize {
        Kind::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnState {
    Normal,
    Hot,
    Down,
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Prev,
    Play,
    Pause,
    Next,
}

/// Caption buttons of the custom window frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CapBtn {
    Min,
    Max,
    Restore,
    Close,
}

/// Colours and layout knobs of one skin.
#[derive(Clone, Copy)]
pub struct Skin {
    pub kind: Kind,
    /// Flat drawing: solid fills and hairlines, no gloss, glows, bloom or
    /// reflections (GDI+ fills are flattened by [`crate::gfx::G`] too).
    pub flat: bool,
    // ---- layout (96-dpi px)
    pub tool_h: f32,
    pub status_h: f32,
    pub pane_gap: f32,
    // ---- window / chrome text
    pub bg: COLORREF,
    pub dim: COLORREF,
    pub menu_text: COLORREF,
    pub menu_hot_text: COLORREF,
    pub status_text: COLORREF,
    /// Emboss under chrome text (None = no emboss).
    pub chrome_emboss: Option<u32>,
    pub chrome_glyph: COLORREF,
    // ---- lists
    pub list_bg: COLORREF,
    pub stripe: COLORREF,
    pub row_text: COLORREF,
    pub sel_text: COLORREF,
    pub sel_dim_text: COLORREF,
    pub playing: COLORREF,
    pub focus_frame: COLORREF,
    pub drop_fill: COLORREF,
    pub drop_edge: COLORREF,
    // ---- sidebar
    pub sidebar_bg: COLORREF,
    pub section_text: COLORREF,
    pub section_shadow: Option<COLORREF>,
    pub side_icon: COLORREF,
    // ---- header
    pub header_text: COLORREF,
    pub header_arrow: COLORREF,
    // ---- display
    pub display_text: COLORREF,
    pub display_dim: COLORREF,
    pub display_ink: COLORREF,
    // ---- search
    pub search_bg: COLORREF,
    pub search_text: COLORREF,
    pub search_icon: COLORREF,
    // ---- album grid placeholder
    pub ph_top: COLORREF,
    pub ph_bot: COLORREF,
    pub ph_ink: COLORREF,
    /// Accent (glows, fills).
    pub accent: COLORREF,
    /// Light end of the accent: lit glyphs, playheads, peak caps, the hot
    /// core of visualizer light.
    pub accent_hi: COLORREF,
    /// Deep end of the accent: bottoms of filled bars and selections.
    pub accent_lo: COLORREF,
    /// Depth tint: ambient light pools, reflections, bezel / panel tints.
    pub tint: COLORREF,
    /// Darkest depth tint (gradients behind glossy black).
    pub tint_deep: COLORREF,
    /// Engraved shadow under text on selection / hover bars.
    pub sel_shadow: COLORREF,
    /// Third visualizer colour (Aurora's far ribbon).
    pub viz_alt: COLORREF,
    /// Colour multipliers of the Album Flow backdrop gradient.
    pub flow_bg: [f32; 3],
    // ---- window frame (drawn by Lime, see frame.rs)
    /// Height of the menu row (= caption row).
    pub menu_h: f32,
    /// Room around round transport buttons for bezels and glows.
    pub btn_margin: f32,
    pub caption_text: COLORREF,
    pub caption_inactive: COLORREF,
    /// DWM window border colour (Windows 11).
    pub frame_border: COLORREF,
    // ---- dark UI: popup menus, dialogs, native title bars
    pub popup_bg: COLORREF,
    pub popup_text: COLORREF,
    pub popup_dim: COLORREF,
    pub popup_sep: COLORREF,
    pub dialog_bg: COLORREF,
    pub dialog_text: COLORREF,
    pub field_bg: COLORREF,
    pub field_text: COLORREF,
    // ---- LCD now-playing panel
    pub lcd_top: COLORREF,
    pub lcd_bot: COLORREF,
    pub lcd_text: COLORREF,
    pub lcd_dim: COLORREF,
    /// Bloom around lit LCD text and segments.
    pub lcd_glow: COLORREF,
    /// Unlit seven-segment ghosts.
    pub lcd_ghost: COLORREF,
    // ---- sidebar artwork panel
    pub art_bg: COLORREF,
    pub art_label: COLORREF,
}

const fn g(v: u8) -> COLORREF {
    rgb(v, v, v)
}

/// Midnight's electric lime.
const LIME: COLORREF = rgb(0x9E, 0xF0, 0x1A);

/// `a` blended toward `b` by `t` (0..1).
pub fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let ch = |sh: u32| {
        let (x, y) = (((a >> sh) & 0xFF) as f32, ((b >> sh) & 0xFF) as f32);
        (x + (y - x) * t).round().clamp(0.0, 255.0) as u8
    };
    rgb(ch(0), ch(8), ch(16))
}

/// Grey `v` with a breath of `tint` (`t` = 0..1), keeping its brightness.
pub fn tg(v: u8, tint: COLORREF, t: f32) -> COLORREF {
    let c = mix(g(v), tint, t);
    let l = |c: COLORREF| (c & 0xFF) as f32 * 0.3 + ((c >> 8) & 0xFF) as f32 * 0.59 + ((c >> 16) & 0xFF) as f32 * 0.11;
    let k = v as f32 / l(c).max(1.0);
    let ch = |sh: u32| (((c >> sh) & 0xFF) as f32 * k).round().clamp(0.0, 255.0) as u8;
    rgb(ch(0), ch(8), ch(16))
}

impl Skin {
    pub fn get(kind: Kind) -> Skin {
        let m = Self::midnight();
        match kind {
            Kind::Midnight => m,
            Kind::MidnightFlat => Skin {
                kind,
                flat: true,
                chrome_emboss: None,
                section_shadow: None,
                ..m
            },
        }
    }

    fn midnight() -> Skin {
        Skin {
            kind: Kind::Midnight,
            flat: false,
            tool_h: 80.0,
            status_h: 25.0,
            pane_gap: 1.0,
            bg: rgb(0x06, 0x09, 0x08),
            dim: rgb(0x84, 0x92, 0x8E),
            menu_text: rgb(0xD6, 0xDC, 0xD9),
            menu_hot_text: g(0xFF),
            status_text: rgb(0xA6, 0xB4, 0xAE),
            chrome_emboss: Some(ka(255)),
            chrome_glyph: rgb(0xBA, 0xC6, 0xC1),
            list_bg: rgb(0x14, 0x17, 0x16),
            stripe: rgb(0x1A, 0x1E, 0x1D),
            row_text: rgb(0xDE, 0xE3, 0xE0),
            sel_text: g(0xFF),
            sel_dim_text: rgb(0xDE, 0xE3, 0xE0),
            playing: LIME,
            focus_frame: rgb(0x46, 0x4E, 0x4B),
            drop_fill: rgb(0x1C, 0x3A, 0x10),
            drop_edge: LIME,
            sidebar_bg: rgb(0x1B, 0x20, 0x1F),
            section_text: rgb(0x7C, 0x9A, 0x90),
            section_shadow: Some(g(0x04)),
            side_icon: rgb(0x8C, 0xA8, 0x9E),
            header_text: rgb(0xC8, 0xD0, 0xCC),
            header_arrow: LIME,
            display_text: rgb(0xE6, 0xFF, 0xBC),
            display_dim: rgb(0x9C, 0xD0, 0x6A),
            display_ink: rgb(0x3A, 0x5E, 0x22),
            search_bg: rgb(0x0B, 0x0E, 0x0D),
            search_text: rgb(0xE4, 0xEA, 0xE6),
            search_icon: rgb(0x86, 0x96, 0x90),
            ph_top: rgb(0x2A, 0x2E, 0x2D),
            ph_bot: rgb(0x16, 0x18, 0x18),
            ph_ink: rgb(0x44, 0x4C, 0x49),
            accent: LIME,
            accent_hi: rgb(0xE4, 0xFF, 0xA8),
            accent_lo: rgb(0x46, 0x8E, 0x0C),
            tint: rgb(0x16, 0x8C, 0x78),
            tint_deep: rgb(0x0A, 0x2C, 0x28),
            sel_shadow: rgb(0x0C, 0x26, 0x06),
            viz_alt: rgb(0x22, 0xD8, 0xB4),
            flow_bg: [0.78, 1.22, 1.12],
            menu_h: 30.0,
            btn_margin: 10.0,
            caption_text: rgb(0xE8, 0xEE, 0xEA),
            caption_inactive: rgb(0x80, 0x8A, 0x86),
            frame_border: g(0x02),
            popup_bg: rgb(0x1C, 0x21, 0x20),
            popup_text: rgb(0xE2, 0xE7, 0xE4),
            popup_dim: rgb(0x6A, 0x76, 0x72),
            popup_sep: rgb(0x32, 0x39, 0x37),
            dialog_bg: rgb(0x1D, 0x22, 0x21),
            dialog_text: rgb(0xDE, 0xE3, 0xE0),
            field_bg: rgb(0x10, 0x13, 0x12),
            field_text: rgb(0xE8, 0xEE, 0xEA),
            lcd_top: rgb(0x13, 0x2E, 0x1B),
            lcd_bot: rgb(0x04, 0x0F, 0x09),
            lcd_text: rgb(0xD8, 0xFF, 0x9C),
            lcd_dim: rgb(0x8E, 0xC8, 0x5A),
            lcd_glow: rgb(0x36, 0x72, 0x14),
            lcd_ghost: rgb(0x13, 0x2C, 0x17),
            art_bg: rgb(0x13, 0x17, 0x16),
            art_label: rgb(0x7C, 0x9A, 0x90),
        }
    }

    /// Flat chrome: the one solid colour of the caption, toolbar and status
    /// bands.
    pub fn flat_chrome(&self) -> COLORREF {
        tg(0x15, self.tint_deep, 0.35)
    }

    /// Flat selection fill: the deep accent, dark enough for white text.
    pub fn flat_sel(&self) -> COLORREF {
        mix(self.accent_lo, g(0), 0.2)
    }

    /// Flat hairline between chrome and content.
    pub fn flat_line(&self) -> COLORREF {
        tg(0x26, self.tint_deep, 0.35)
    }
}

// ------------------------------------------------------- current skin ---

static KIND: AtomicU8 = AtomicU8::new(0);
static REV: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static FRAME: Cell<Frame> = Cell::new(Frame::default());
    static BCAST: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// The active skin (any thread).
pub fn cur() -> Skin {
    Skin::get(Kind::ALL[(KIND.load(Ordering::Relaxed) as usize).min(Kind::ALL.len() - 1)])
}

/// True when the active skin draws flat (cheap; GDI+ fills ask per brush).
pub fn is_flat() -> bool {
    KIND.load(Ordering::Relaxed) as usize == Kind::MidnightFlat.index()
}

/// Make `k` the active skin. Bumps [`rev`] when it changes.
pub fn set_cur(k: Kind) {
    let old = KIND.swap(k.index() as u8, Ordering::Relaxed);
    if old as usize != k.index() {
        REV.fetch_add(1, Ordering::Relaxed);
    }
}

/// Skin revision: changes on every switch. Caches of skin-dependent
/// pixels (textures, brushes, bitmaps) key on it.
pub fn rev() -> u32 {
    REV.load(Ordering::Relaxed)
}

/// Registered "skin changed" window message (sent by [`broadcast`] to every
/// Lime window: top-level windows and all their children). Windows that
/// cache skin-dependent resources drop them on it; everything is
/// invalidated and repainted right after.
pub fn wm_skin() -> u32 {
    static M: AtomicU32 = AtomicU32::new(0);
    let m = M.load(Ordering::Relaxed);
    if m != 0 {
        return m;
    }
    let name: Vec<u16> = "Lime.SkinChanged\0".encode_utf16().collect();
    let m = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(name.as_ptr()) };
    M.store(m, Ordering::Relaxed);
    m
}

/// Tell every Lime window on this (the UI) thread that the skin changed,
/// re-apply list scrollbar themes, then repaint everything at once (frames,
/// children, erase), so the switch shows in one refresh.
pub fn broadcast() {
    use windows_sys::Win32::UI::Controls::SetWindowTheme;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn collect(h: HWND, _: LPARAM) -> windows_sys::core::BOOL {
        BCAST.with(|v| v.borrow_mut().push(h));
        1
    }
    let msg = wm_skin();
    let theme: Vec<u16> = cur().scroll_theme().encode_utf16().chain(Some(0)).collect();
    unsafe {
        BCAST.with(|v| v.borrow_mut().clear());
        EnumThreadWindows(windows_sys::Win32::System::Threading::GetCurrentThreadId(), Some(collect), 0);
        let tops: Vec<HWND> = BCAST.with(|v| std::mem::take(&mut *v.borrow_mut()));
        for &top in &tops {
            SendMessageW(top, msg, 0, 0);
            EnumChildWindows(top, Some(collect), 0);
            let kids: Vec<HWND> = BCAST.with(|v| std::mem::take(&mut *v.borrow_mut()));
            for h in kids {
                let style = GetWindowLongW(h, GWL_STYLE) as u32;
                if style & (WS_VSCROLL | WS_HSCROLL) != 0 {
                    SetWindowTheme(h, theme.as_ptr(), std::ptr::null());
                }
                SendMessageW(h, msg, 0, 0);
            }
        }
        for &top in &tops {
            if IsWindowVisible(top) != 0 {
                RedrawWindow(top, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW);
            }
        }
    }
}

/// Main-window geometry the backdrop painter needs (client coordinates).
#[derive(Clone, Copy, Default)]
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub menu_h: i32,
    pub tool_bot: i32,
    pub bot_top: i32,
    /// Now-playing display rect (ambient glow under it).
    pub lcd: RECT,
}

pub fn set_frame(f: Frame) {
    FRAME.with(|c| c.set(f));
}
pub fn frame() -> Frame {
    FRAME.with(|c| c.get())
}

fn k() -> f32 {
    crate::win::px(1.0) as f32
}

// ------------------------------------------------------------- backdrop ---

impl Skin {
    /// Paint the main window's background (chrome bands, pane borders) into
    /// `dc`, whose origin sits at (ox, oy) in main-window client
    /// coordinates. Children call this so they blend seamlessly.
    pub unsafe fn backdrop(&self, dc: HDC, ox: i32, oy: i32, _w: i32, _h: i32) {
        let f = frame();
        let (fw, fh) = (f.w as f32, f.h as f32);
        let (mh, tb, bt) = (f.menu_h as f32, f.tool_bot as f32, f.bot_top as f32);
        let gr = G::new(dc);
        gr.translate(-ox as f32, -oy as f32);
        let t = self.tint_deep;
        gr.rect(0.0, 0.0, fw, fh, Fill::Solid(self.bg));
        if self.flat {
            // One solid chrome colour; hairlines where chrome meets content.
            let c = self.flat_chrome();
            gr.rect(0.0, 0.0, fw, tb, Fill::Solid(c));
            gr.rect(0.0, tb - 1.0, fw, 1.0, Fill::Solid(g(0x00)));
            gr.rect(0.0, bt, fw, fh - bt, Fill::Solid(c));
            gr.rect(0.0, bt, fw, 1.0, Fill::Solid(g(0x00)));
            return;
        }
        let st = |a: u8, b: u8, c: u8, d: u8, e: f32| Fill::Stops([(0.0, argb(tg(a, t, 0.05))), (e, argb(tg(b, t, 0.12))), (e, argb(tg(c, t, 0.22))), (1.0, argb(tg(d, t, 0.3)))]);
        // Caption/menu row: glossy black with a hard reflection edge.
        gr.rect(0.0, 0.0, fw, mh, st(0x3A, 0x22, 0x16, 0x1A, 0.5));
        gr.rect(0.0, 0.0, fw, 1.0, Fill::A(wa(46)));
        gr.rect(0.0, mh - 1.0, fw, 1.0, Fill::Solid(g(0x00)));
        // Toolbar: deep glass slab, soft sheen on its upper part,
        // teal depth in the black below the reflection edge.
        let th = tb - mh;
        gr.rect(0.0, mh, fw, th, Fill::Stops([(0.0, argb(tg(0x2A, t, 0.05))), (0.48, argb(tg(0x17, t, 0.1))), (0.5, argb(tg(0x0F, t, 0.3))), (1.0, argb(tg(0x07, t, 0.45)))]));
        gr.rect(0.0, mh, fw, 1.0, Fill::A(wa(30)));
        // Ambient light pooling under the LCD: a wide teal wash with
        // a little lime spilling from the display.
        let l = f.lcd;
        if l.right > l.left {
            let (lx, lw) = (l.left as f32, (l.right - l.left) as f32);
            gr.ellipse_a(lx - lw * 0.2, l.bottom as f32 - th * 0.4, lw * 1.4, th * 1.0, Fill::Radial(ca(self.tint, 56), ca(self.tint, 0)), None);
            gr.ellipse_a(lx + lw * 0.1, l.bottom as f32 - th * 0.22, lw * 0.8, th * 0.5, Fill::Radial(ca(self.accent, 22), ca(self.accent, 0)), None);
        }
        gr.rect(0.0, tb - 2.0, fw, 1.0, Fill::A(wa(14)));
        gr.rect(0.0, tb - 1.0, fw, 1.0, Fill::Solid(g(0x00)));
        // Status bar: smaller gloss band.
        gr.rect(0.0, bt, fw, fh - bt, st(0x2C, 0x1A, 0x11, 0x16, 0.5));
        gr.rect(0.0, bt, fw, 1.0, Fill::Solid(g(0x00)));
        gr.rect(0.0, bt + 1.0, fw, 1.0, Fill::A(wa(30)));
    }

    // ------------------------------------------------------------ buttons ---

    /// A round transport button inscribed in (x, y, d).
    pub unsafe fn button(&self, gr: &G, x: f32, y: f32, d: f32, glyph: Glyph, st: BtnState, big: bool) {
        if self.flat {
            self.flat_button(gr, x, y, d, glyph, st, big);
        } else {
            self.glass_orb(gr, x, y, d, glyph, st, big);
        }
    }

    /// Flat transport button: a solid disc with a crisp glyph. Play/pause
    /// is a lime disc with a dark glyph; the others dark discs whose glyph
    /// lights lime on hover.
    unsafe fn flat_button(&self, gr: &G, x: f32, y: f32, d: f32, glyph: Glyph, st: BtnState, big: bool) {
        let hot = st == BtnState::Hot;
        let down = st == BtnState::Down;
        let t = self.tint_deep;
        let (face, ink) = if big {
            let face = if down {
                mix(self.accent, self.accent_lo, 0.45)
            } else if hot {
                mix(self.accent, self.accent_hi, 0.3)
            } else {
                self.accent
            };
            (face, g(0x0A))
        } else {
            let face = if down {
                tg(0x14, t, 0.35)
            } else if hot {
                tg(0x30, t, 0.3)
            } else {
                tg(0x24, t, 0.3)
            };
            (face, if hot || down { self.accent } else { g(0xE6) })
        };
        gr.ellipse(x, y, d, d, Fill::Solid(face), None);
        let scale = k() * if big { 1.3 } else { 1.1 } * d / (if big { 44.0 } else { 33.0 } * k());
        draw_glyph(gr, glyph, x + d / 2.0, y + d / 2.0, argb(ink), scale);
    }

    /// Midnight: a bulbous black glass orb in a dark chrome bezel, with a
    /// big specular cap, reflected light in its base and a lime
    /// halo and glyph on hover/press. (x, y, d) is the glass face; the
    /// bezel and halo extend `btn_margin` around it.
    unsafe fn glass_orb(&self, gr: &G, x: f32, y: f32, d: f32, glyph: Glyph, st: BtnState, big: bool) {
        let k = k();
        let hot = st == BtnState::Hot;
        let down = st == BtnState::Down;
        let b = if big { 3.5 } else { 3.0 } * k;
        let (bx, by, bd) = (x - b, y - b, d + b * 2.0);
        // Contact shadow below the bezel.
        gr.ellipse_a(bx - 1.0, by + 1.5 * k, bd + 2.0, bd + 2.0, Fill::Radial(ka(190), ka(0)), None);
        // Lime halo (always faint on the big button).
        if hot || down || big {
            let r = 6.0 * k;
            let a = if down { 200 } else if hot { 170 } else { 50 };
            gr.ellipse_a(bx - r, by - r, bd + r * 2.0, bd + r * 2.0, Fill::Glow(ca(self.accent, a), ca(self.accent, 0), bd / (bd + r * 2.0)), None);
        }
        // Chrome-black bezel ring: lit from above, a bright lip at its base.
        gr.ellipse_a(bx, by, bd, bd, Fill::Stops([(0.0, argb(g(0x6A))), (0.45, argb(g(0x26))), (0.8, argb(g(0x08))), (1.0, argb(g(0x3A)))]), Some(ka(255)));
        gr.ring_a(bx + 0.8, by + 0.8, bd - 1.6, bd - 1.6, 1.0, wa(34));
        // Groove between bezel and glass.
        gr.ellipse_a(x - 1.0, y - 1.0, d + 2.0, d + 2.0, Fill::A(ka(255)), None);
        // Glass face.
        let face = if down {
            Fill::Stops([(0.0, argb(g(0x02))), (0.5, argb(g(0x08))), (0.8, argb(g(0x10))), (1.0, argb(g(0x1C)))])
        } else {
            Fill::Stops([(0.0, argb(g(0x34))), (0.42, argb(g(0x14))), (0.75, argb(g(0x04))), (1.0, argb(g(0x12)))])
        };
        gr.ellipse_a(x, y, d, d, face, None);
        gr.clip_ellipse(x, y, d, d);
        // Reflected light in the bulb's base: teal at rest, lime when lit.
        let (gc, ga) = if hot || down { (self.accent, 200) } else { (mix(self.tint, g(0xC0), 0.45), 80) };
        gr.ellipse_a(x + d * 0.08, y + d * 0.52, d * 0.84, d * 0.72, Fill::Radial(ca(gc, ga), ca(gc, 0)), None);
        if down {
            gr.rect(x, y, d, d * 0.5, Fill::VA(ka(150), ka(0)));
        }
        gr.unclip();
        // Specular cap: a crisp glossy reflection over the upper half.
        let (hx, hy, hw, hh) = (x + d * 0.13, y + d * 0.035, d * 0.74, d * 0.5);
        let top = if down { 60 } else if hot { 200 } else { 170 };
        gr.ellipse_a(hx, hy, hw, hh, Fill::VA(wa(top), wa(6)), None);
        // Thin rim light around the glass.
        gr.ring_a(x + 0.5, y + 0.5, d - 1.0, d - 1.0, 1.0, wa(if hot { 40 } else { 22 }));
        // Glyph: dark engraving shadow, accent bloom when lit, then the core.
        let scale = k * if big { 1.3 } else { 1.1 } * d / (if big { 44.0 } else { 33.0 } * k);
        let (cx, cy) = (x + d / 2.0, y + d / 2.0);
        draw_glyph(gr, glyph, cx, cy + 1.0, ka(240), scale);
        let ink = if hot || down {
            for (dx, dy) in [(-1.2, 0.0), (1.2, 0.0), (0.0, -1.2), (0.0, 1.2)] {
                draw_glyph(gr, glyph, cx + dx * k, cy + dy * k, ca(self.accent, 110), scale);
            }
            argb(self.accent_hi)
        } else {
            argb(g(0xEC))
        };
        draw_glyph(gr, glyph, cx, cy, ink, scale);
    }

    /// Window caption button (minimise / maximise / restore / close): small
    /// glossy black capsules (flat: plain squares lit on hover), close
    /// turns red.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn caption_button(&self, gr: &G, x: f32, y: f32, w: f32, h: f32, which: CapBtn, st: BtnState, active: bool) {
        let k = k();
        let r = 3.0 * k;
        let hot = st == BtnState::Hot;
        let down = st == BtnState::Down;
        let close = which == CapBtn::Close;
        if self.flat {
            let face = if close && (hot || down) {
                Some(if down { rgb(0xA8, 0x22, 0x1A) } else { rgb(0xD2, 0x32, 0x26) })
            } else if down {
                Some(tg(0x0C, self.tint_deep, 0.3))
            } else if hot {
                Some(tg(0x2C, self.tint_deep, 0.3))
            } else {
                None
            };
            if let Some(c) = face {
                gr.rrect(x, y, w, h, r, Fill::Solid(c), None);
            }
        } else {
            gr.rrect_a(x, y + 1.0, w, h, r, Fill::A(wa(18)), None);
            let face = if close && (hot || down) {
                if down {
                    Fill::Vertical(rgb(0x90, 0x14, 0x10), rgb(0xC0, 0x28, 0x1E))
                } else {
                    Fill::Stops([(0.0, argb(rgb(0xF4, 0x6A, 0x5C))), (0.5, argb(rgb(0xD8, 0x34, 0x26))), (0.5, argb(rgb(0xB8, 0x1E, 0x14))), (1.0, argb(rgb(0xD8, 0x3A, 0x2C)))])
                }
            } else if down {
                Fill::Vertical(g(0x06), g(0x1A))
            } else if hot {
                Fill::Stops([(0.0, argb(g(0x5A))), (0.5, argb(g(0x34))), (0.5, argb(g(0x20))), (1.0, argb(g(0x2E)))])
            } else {
                Fill::Stops([(0.0, argb(g(0x42))), (0.5, argb(g(0x26))), (0.5, argb(g(0x14))), (1.0, argb(g(0x1C)))])
            };
            gr.rrect_a(x, y, w, h, r, face, Some(ka(255)));
            gr.rrect_line(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r - 1.0, wa(if hot { 46 } else { 26 }), 1.0);
            if hot && !close {
                gr.clip_rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r);
                gr.ellipse_a(x + w * 0.1, y + h * 0.45, w * 0.8, h, Fill::Radial(ca(self.accent, 150), ca(self.accent, 0)), None);
                gr.unclip();
            }
        }
        let ink = if !active && !hot {
            argb(g(0x7A))
        } else if close && hot {
            argb(g(0xFF))
        } else if hot {
            argb(self.accent_hi)
        } else {
            argb(g(0xD8))
        };
        let (cx, cy) = ((x + w / 2.0).round(), (y + h / 2.0).round());
        let s = 4.0 * k;
        let shadow = ka(220);
        let bg = if self.flat { self.flat_chrome() } else { g(0x1C) };
        let glyph = |dy: f32, c: u32| match which {
            CapBtn::Min => gr.rect(cx - s, cy + s * 0.55 + dy, s * 2.0, (1.6 * k).round().max(2.0), Fill::A(c)),
            CapBtn::Max => {
                gr.rrect_line(cx - s, cy - s * 0.85 + dy, s * 2.0, s * 1.7, 0.5, c, 1.0);
                gr.rect(cx - s + 0.5, cy - s * 0.85 + dy + 0.5, s * 2.0 - 1.0, 1.0 * k + 0.5, Fill::A(c));
            }
            CapBtn::Restore => {
                let q = s * 0.7;
                gr.rrect_line(cx - s + q * 0.5, cy - s * 0.95 + dy, s * 1.5, s * 1.3, 0.5, c, 1.0);
                gr.rrect_a(cx - s, cy - s * 0.35 + dy, s * 1.5, s * 1.3, 0.5, Fill::A(argb(bg)), Some(c));
                gr.rect(cx - s + 0.5, cy - s * 0.35 + dy + 0.5, s * 1.5 - 1.0, 1.0 * k, Fill::A(c));
            }
            CapBtn::Close => {
                let t = 1.5 * k;
                gr.line_a(cx - s * 0.8, cy - s * 0.8 + dy, cx + s * 0.8, cy + s * 0.8 + dy, t, c);
                gr.line_a(cx + s * 0.8, cy - s * 0.8 + dy, cx - s * 0.8, cy + s * 0.8 + dy, t, c);
            }
        };
        if !self.flat {
            glyph(1.0, shadow);
        }
        glyph(0.0, ink);
    }

    /// Dialog push button: a small black glass capsule (flat: a solid
    /// rounded rect with a hairline); hover lights lime, the default /
    /// focused button gets a lime rim. Text is drawn by the caller (white).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn glass_button(&self, gr: &G, x: f32, y: f32, w: f32, h: f32, hot: bool, down: bool, rim: bool, disabled: bool) {
        let k = k();
        let r = 3.5 * k;
        let t = self.tint_deep;
        if self.flat {
            let face = if disabled {
                tg(0x20, t, 0.25)
            } else if down {
                tg(0x16, t, 0.35)
            } else if hot {
                tg(0x36, t, 0.3)
            } else {
                tg(0x2A, t, 0.3)
            };
            let edge = if disabled {
                tg(0x26, t, 0.25)
            } else if rim {
                self.accent
            } else if hot {
                mix(self.accent, face, 0.45)
            } else {
                tg(0x3A, t, 0.3)
            };
            gr.rrect(x, y, w, h, r, Fill::Solid(face), Some(edge));
            return;
        }
        gr.rrect_a(x, y + 1.0, w, h, r, Fill::A(wa(16)), None);
        let face = if down {
            Fill::Stops([(0.0, argb(tg(0x06, t, 0.2))), (0.5, argb(tg(0x10, t, 0.3))), (0.5, argb(tg(0x14, t, 0.35))), (1.0, argb(tg(0x22, t, 0.35)))])
        } else if hot {
            Fill::Stops([(0.0, argb(tg(0x58, t, 0.1))), (0.5, argb(tg(0x34, t, 0.15))), (0.5, argb(tg(0x22, t, 0.3))), (1.0, argb(tg(0x2C, t, 0.35)))])
        } else {
            Fill::Stops([(0.0, argb(tg(0x46, t, 0.1))), (0.5, argb(tg(0x2A, t, 0.15))), (0.5, argb(tg(0x18, t, 0.3))), (1.0, argb(tg(0x20, t, 0.35)))])
        };
        let edge = if disabled {
            argb(g(0x08))
        } else if rim || hot {
            ca(mix(self.accent, g(0), 0.2), if rim { 230 } else { 150 })
        } else {
            argb(g(0x02))
        };
        gr.rrect_a(x, y, w, h, r, face, Some(edge));
        gr.clip_rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r - 1.0);
        if (hot || down) && !disabled {
            gr.ellipse_a(x + w * 0.08, y + h * 0.45, w * 0.84, h * 1.1, Fill::Radial(ca(self.accent, if down { 70 } else { 90 }), ca(self.accent, 0)), None);
        } else if rim && !disabled {
            gr.ellipse_a(x + w * 0.15, y + h * 0.6, w * 0.7, h * 0.9, Fill::Radial(ca(self.accent, 36), ca(self.accent, 0)), None);
        }
        if !down {
            gr.rect(x, y, w, h * 0.5, Fill::VA(wa(if hot { 40 } else { 26 }), wa(6)));
        }
        gr.unclip();
        gr.rrect_line(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r - 1.0, wa(if hot { 34 } else { 20 }), 1.0);
    }

    // ------------------------------------------------------------ display ---

    /// The now-playing panel filling (0, 0, w, h).
    pub unsafe fn display_panel(&self, gr: &G, w: f32, h: f32) {
        self.lcd_panel(gr, w, h)
    }

    /// A seek/volume track with an optional fill fraction and knob.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn track(&self, gr: &G, x: f32, y: f32, w: f32, h: f32, frac: Option<f32>, knob: f32) {
        let r = h / 2.0;
        if self.flat {
            gr.rrect(x, y, w, h, r, Fill::Solid(tg(0x08, self.tint_deep, 0.4)), Some(self.flat_line()));
        } else {
            gr.rrect_a(x, y + 1.0, w, h, r, Fill::A(wa(24)), None);
            gr.rrect_a(x, y, w, h, r, Fill::Vertical(g(0x02), tg(0x24, self.tint_deep, 0.4)), Some(argb(g(0x00))));
        }
        let Some(f) = frac else { return };
        let fx = (w * f.clamp(0.0, 1.0)).max(0.0);
        if fx > h * 0.6 {
            if self.flat {
                gr.rrect(x, y, fx, h, r, Fill::Solid(self.accent), None);
            } else {
                let gl = 3.0 * k();
                gr.rrect_a(x - gl, y - gl, fx + gl * 2.0, h + gl * 2.0, r + gl, Fill::A(ca(self.accent, 50)), None);
                gr.rrect_a(x, y, fx, h, r, Fill::Vertical(mix(self.accent, self.accent_hi, 0.35), self.accent_lo), None);
                gr.rrect_a(x + 1.0, y + 1.0, fx - 2.0, h / 2.0 - 0.5, r / 2.0, Fill::A(wa(70)), None);
            }
        }
        if knob <= 0.0 {
            return;
        }
        let cx = (x + fx).clamp(x + knob / 2.0 - 1.0, x + w - knob / 2.0 + 1.0);
        let cy = y + h / 2.0;
        if self.flat {
            gr.ellipse(cx - knob / 2.0, cy - knob / 2.0, knob, knob, Fill::Solid(g(0xF0)), None);
        } else {
            gr.ellipse_a(cx - knob, cy - knob, knob * 2.0, knob * 2.0, Fill::Radial(ca(self.accent, 110), ca(self.accent, 0)), None);
            gr.ellipse_a(cx - knob / 2.0, cy - knob / 2.0, knob, knob, Fill::Vertical(g(0xFF), g(0xB8)), Some(g(0x10)));
        }
    }

    // ------------------------------------------------------------- search ---

    pub unsafe fn search_field(&self, gr: &G, x: f32, y: f32, w: f32, h: f32) {
        let r = h / 2.0;
        if self.flat {
            gr.rrect(x, y, w, h, r, Fill::Solid(self.search_bg), Some(self.flat_line()));
            return;
        }
        gr.rrect_a(x, y + 1.0, w, h, r, Fill::A(wa(26)), None);
        gr.rrect(x, y, w, h, r, Fill::Solid(self.search_bg), Some(g(0x02)));
        gr.clip_rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r);
        gr.rect(x, y, w, 4.0 * k(), Fill::VA(ka(120), ka(0)));
        gr.unclip();
    }

    // --------------------------------------------------------------- menu ---

    /// Background of a hot / open menu-bar title.
    pub unsafe fn menu_hot(&self, gr: &G, x: f32, y: f32, w: f32, h: f32, open: bool) {
        let r = 3.0 * k();
        if self.flat {
            let c = if open { mix(self.tint_deep, self.accent_lo, 0.25) } else { self.flat_sel() };
            gr.rrect(x, y, w, h, r, Fill::Solid(c), None);
            return;
        }
        if open {
            // Open menu title: a recessed teal-green well.
            let (a, b) = (self.tint_deep, mix(self.tint_deep, self.accent_lo, 0.35));
            gr.rrect_a(x, y, w, h, r, Fill::Stops([(0.0, argb(mix(a, g(0), 0.3))), (0.5, argb(a)), (0.5, argb(mix(a, b, 0.5))), (1.0, argb(b))]), Some(self.sel_shadow));
            gr.rect(x + r, y + h - 2.0, w - r * 2.0, 1.0, Fill::A(ca(self.accent, 80)));
        } else {
            let (fillc, top, _) = self.sel_fill(true);
            gr.rrect_a(x, y, w, h, r, fillc, Some(self.sel_shadow));
            gr.rrect_line(x + 1.0, y + 1.0, w - 2.0, h - 2.0, r - 1.0, top & 0x60FF_FFFF, 1.0);
        }
    }

    // -------------------------------------------------------------- lists ---

    /// Row background for song / browser lists.
    pub unsafe fn row_bg(&self, dc: HDC, rr: &RECT, odd: bool, sel: bool, focused: bool, hot: bool) {
        let (x, y, w, h) = (rr.left as f32, rr.top as f32, (rr.right - rr.left) as f32, (rr.bottom - rr.top) as f32);
        if !sel {
            if odd && self.stripe != self.list_bg {
                fill(dc, rr, self.stripe);
            }
            if hot {
                let gr = G::new(dc);
                gr.rect(x, y, w, h, Fill::A(ca(self.tint, 34)));
                gr.rect(x, y, w, h, Fill::A(ca(self.accent, 8)));
            }
            return;
        }
        if self.flat {
            fill(dc, rr, if focused { self.flat_sel() } else { tg(0x34, self.tint_deep, 0.3) });
            return;
        }
        let gr = G::new(dc);
        let (fillc, top, bot) = self.sel_fill(focused);
        gr.rect(x, y, w, h, fillc);
        gr.rect(x, y, w, 1.0, Fill::A(top));
        gr.rect(x, y + h - 1.0, w, 1.0, Fill::A(bot));
    }

    /// Selection fill + top/bottom edge lines.
    fn sel_fill(&self, focused: bool) -> (Fill, u32, u32) {
        let st = |a: COLORREF, b: COLORREF, c: COLORREF, d: COLORREF| Fill::Stops([(0.0, argb(a)), (0.5, argb(b)), (0.5, argb(c)), (1.0, argb(d))]);
        if focused {
            // Glossy deep-lime bar (white text reads at >= 4.5:1 on all
            // of it), a lit lime lip on top.
            let [a, b, c, d] = self.sel_stops();
            (st(a, b, c, d), argb(mix(self.accent, self.accent_hi, 0.2)), argb(self.sel_shadow))
        } else {
            let t = self.tint_deep;
            (st(tg(0x4A, t, 0.2), tg(0x3A, t, 0.25), tg(0x30, t, 0.3), tg(0x36, t, 0.3)), argb(tg(0x5A, t, 0.2)), argb(g(0x12)))
        }
    }

    /// Focused selection gradient (top, above / below the gloss edge,
    /// bottom): the deep end of the accent, dark enough for white text.
    /// Flat skins use one stop throughout ([`Skin::flat_sel`]).
    pub fn sel_stops(&self) -> [COLORREF; 4] {
        if self.flat {
            return [self.flat_sel(); 4];
        }
        let lo = self.accent_lo;
        [lo, mix(lo, g(0), 0.13), mix(lo, g(0), 0.28), mix(lo, g(0), 0.18)]
    }

    /// Sidebar (source list) selection.
    pub unsafe fn side_sel(&self, dc: HDC, rr: &RECT, focused: bool) {
        let (x, y, w, h) = (rr.left as f32, rr.top as f32, (rr.right - rr.left) as f32, (rr.bottom - rr.top) as f32);
        let t = self.tint_deep;
        if self.flat {
            if focused {
                fill(dc, rr, self.flat_sel());
                fill(dc, &RECT { right: rr.left + crate::win::px(3.0), ..*rr }, self.accent);
            } else {
                fill(dc, rr, tg(0x36, t, 0.3));
            }
            return;
        }
        let gr = G::new(dc);
        if focused {
            let [a, b, c, d] = self.sel_stops();
            gr.rect(x, y, w, h, Fill::Stops([(0.0, argb(a)), (0.5, argb(b)), (0.5, argb(c)), (1.0, argb(d))]));
            gr.rect(x, y, w, 1.0, Fill::Solid(mix(self.accent, self.accent_hi, 0.2)));
            gr.rect(x, y + h - 1.0, w, 1.0, Fill::Solid(self.sel_shadow));
            // Lime light pooling in the lower half.
            gr.rect(x, y + h * 0.5, w, h * 0.5 - 1.0, Fill::VA(ca(self.accent, 0), ca(self.accent, 26)));
        } else {
            gr.rect(x, y, w, h, Fill::Vertical(tg(0x44, t, 0.2), tg(0x30, t, 0.3)));
            gr.rect(x, y, w, 1.0, Fill::Solid(tg(0x5A, t, 0.2)));
        }
    }

    /// Column-header cell background (separator and base line included).
    pub unsafe fn header_item(&self, dc: HDC, r: &RECT, sorted: bool, pressed: bool) {
        let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let gr = G::new(dc);
        let st = |a: COLORREF, b: COLORREF, c: COLORREF, d: COLORREF| Fill::Stops([(0.0, argb(a)), (0.5, argb(b)), (0.5, argb(c)), (1.0, argb(d))]);
        if self.flat {
            let face = if pressed {
                tg(0x10, self.tint_deep, 0.3)
            } else if sorted {
                tg(0x26, self.tint, 0.45)
            } else {
                tg(0x1C, self.tint_deep, 0.3)
            };
            gr.rect(x, y, w, h, Fill::Solid(face));
            gr.rect(x + w - 1.0, y + 4.0, 1.0, h - 8.0, Fill::Solid(tg(0x30, self.tint_deep, 0.3)));
            gr.rect(x, y + h - 1.0, w, 1.0, Fill::Solid(g(0x00)));
            return;
        }
        let face = if pressed {
            Fill::Vertical(g(0x0C), g(0x1E))
        } else if sorted {
            // Sorted column: lit from within by the teal depth tint.
            let t = self.tint;
            st(tg(0x4A, t, 0.55), tg(0x34, t, 0.6), tg(0x22, t, 0.65), tg(0x2A, t, 0.65))
        } else {
            let t = self.tint_deep;
            st(tg(0x3C, t, 0.1), tg(0x2A, t, 0.15), tg(0x1C, t, 0.25), tg(0x22, t, 0.25))
        };
        gr.rect(x, y, w, h, face);
        gr.rect(x + w - 1.0, y + 3.0, 1.0, h - 6.0, Fill::Solid(g(0x06)));
        gr.rect(x + w, y + 3.0, 1.0, h - 6.0, Fill::A(wa(26)));
        gr.rect(x, y + h - 1.0, w, 1.0, Fill::Solid(g(0x00)));
    }

    /// Header area right of the last column.
    pub unsafe fn header_blank(&self, dc: HDC, r: &RECT) {
        // Widen past the edge so no separator shows at the far right.
        self.header_item(dc, &RECT { right: r.right + 2, ..*r }, false, false);
    }

    /// Scrollbar theme for list windows.
    pub fn scroll_theme(&self) -> &'static str {
        "DarkMode_Explorer"
    }
}

// ------------------------------------------------------------------ LCD ---

impl Skin {
    /// Inset of the LCD glass inside its bezel (device px).
    pub fn lcd_inset(&self) -> f32 {
        4.0 * k()
    }

    /// Midnight LCD: recessed chrome-black bezel around lime-green LCD glass
    /// with a scanline / pixel-grid texture, inner shadow, a soft backlight
    /// bloom and a curved glass reflection. Flat: one solid dark-green
    /// panel with a hairline border.
    unsafe fn lcd_panel(&self, gr: &G, w: f32, h: f32) {
        let k = k();
        let r = 7.0 * k;
        if self.flat {
            gr.rrect(0.0, 0.0, w, h - 1.0, r, Fill::Solid(self.flat_lcd()), Some(tg(0x2C, self.tint_deep, 0.5)));
            return;
        }
        // Bezel: lit lip at the base, dark recess at the top.
        gr.rrect_a(0.0, 1.0, w, h - 1.0, r, Fill::A(wa(34)), None);
        gr.rrect_a(0.0, 0.0, w, h - 1.0, r, Fill::Stops([(0.0, argb(g(0x02))), (0.5, argb(g(0x10))), (0.85, argb(g(0x1E))), (1.0, argb(g(0x30)))]), Some(ka(255)));
        let i = self.lcd_inset();
        let (ix, iy, iw, ih) = (i, i, w - i * 2.0, h - 1.0 - i * 2.0);
        let ir = (r - i * 0.5).max(2.0);
        gr.rrect_a(ix - 1.0, iy - 1.0, iw + 2.0, ih + 2.0, ir + 1.0, Fill::A(ka(255)), None);
        gr.rrect_a(ix, iy, iw, ih, ir, Fill::Vertical(self.lcd_top, self.lcd_bot), None);
        gr.clip_rrect(ix, iy, iw, ih, ir);
        // Backlight bloom.
        gr.ellipse_a(ix + iw * 0.05, iy - ih * 0.15, iw * 0.9, ih * 1.5, Fill::Radial(ca(self.lcd_glow, 120), ca(self.lcd_glow, 0)), None);
        // Pixel grid: faint columns every 3 px, scanlines every 2 px.
        let mut xx = ix.floor();
        while xx < ix + iw {
            gr.rect(xx, iy, 1.0, ih, Fill::A(ka(22)));
            xx += 3.0;
        }
        let mut yy = iy.floor();
        while yy < iy + ih {
            gr.rect(ix, yy, iw, 1.0, Fill::A(ka(44)));
            yy += 2.0;
        }
        // Inner shadow from the bezel.
        gr.rect(ix, iy, iw, 7.0 * k, Fill::VA(ka(190), ka(0)));
        gr.rect(ix, iy, 5.0 * k, ih, Fill::A(ka(40)));
        gr.rect(ix + iw - 5.0 * k, iy, 5.0 * k, ih, Fill::A(ka(40)));
        // Curved glass reflection over the upper part.
        gr.ellipse_a(ix - iw * 0.15, iy - ih * 1.35, iw * 1.3, ih * 1.95, Fill::VA(wa(5), wa(30)), None);
        gr.unclip();
        gr.rrect_line(ix, iy, iw, ih, ir, ca(self.lcd_glow, 90), 1.0);
    }

    /// Flat LCD panel colour (text drawn on it must read as on `lcd_top`).
    pub fn flat_lcd(&self) -> COLORREF {
        mix(self.lcd_top, self.lcd_bot, 0.45)
    }

    /// LCD progress bar: dark groove, accent fill with bloom and a bright
    /// playhead (flat: solid groove, solid fill, small solid playhead).
    pub unsafe fn lcd_seek(&self, gr: &G, x: f32, y: f32, w: f32, h: f32, frac: Option<f32>) {
        let r = h / 2.0;
        if self.flat {
            gr.rrect(x, y, w, h, r, Fill::Solid(self.lcd_ghost), None);
            let Some(f) = frac else { return };
            let fx = (w * f.clamp(0.0, 1.0)).max(h);
            gr.rrect(x, y, fx, h, r, Fill::Solid(self.accent), None);
            let (cx, cy) = (x + fx, y + h / 2.0);
            gr.ellipse(cx - h * 0.85, cy - h * 0.85, h * 1.7, h * 1.7, Fill::Solid(self.accent_hi), None);
            return;
        }
        gr.rrect_a(x, y, w, h, r, Fill::A(ca(self.lcd_ghost, 255)), Some(ka(200)));
        let Some(f) = frac else { return };
        let fx = (w * f.clamp(0.0, 1.0)).max(h);
        let gl = 3.0 * k();
        gr.rrect_a(x - gl, y - gl, fx + gl * 2.0, h + gl * 2.0, r + gl, Fill::A(ca(self.accent, 46)), None);
        gr.rrect_a(x, y, fx, h, r, Fill::Vertical(mix(self.accent, self.accent_hi, 0.45), self.accent_lo), None);
        gr.rect(x + r, y, fx - r * 2.0, 1.0, Fill::A(wa(110)));
        let (cx, cy) = (x + fx, y + h / 2.0);
        let s = h * 1.9;
        gr.ellipse_a(cx - s, cy - s, s * 2.0, s * 2.0, Fill::Radial(ca(self.lcd_text, 150), ca(self.accent, 0)), None);
        gr.ellipse_a(cx - h * 0.75, cy - h * 0.75, h * 1.5, h * 1.5, Fill::A(argb(mix(self.accent_hi, g(0xFF), 0.5))), None);
    }

    /// Seven-segment readout of `s` (digits, ':', '-', ' ') with its left
    /// edge at `x`, top at `y`, digit height `h`. Unlit segments show as
    /// faint ghosts; lit ones bloom (flat: lit segments only, no bloom).
    /// Returns the drawn width.
    pub unsafe fn seven_seg(&self, gr: &G, s: &str, x: f32, y: f32, h: f32) -> f32 {
        let lit = argb(self.lcd_text);
        let ghost = if self.flat { ca(self.lcd_ghost, 120) } else { argb(self.lcd_ghost) };
        let bloom = ca(self.accent, 70);
        let mut cx = x;
        for ch in s.chars() {
            let adv = seg_advance(ch, h);
            let mask = seg_mask(ch);
            if ch == ':' {
                let d = h * 0.13;
                for fy in [0.3, 0.72] {
                    let (px_, py) = (cx + adv * 0.5 - d / 2.0 + (1.0 - fy) * h * SEG_SLANT, y + h * fy - d / 2.0);
                    if !self.flat {
                        gr.ellipse_a(px_ - d * 0.6, py - d * 0.6, d * 2.2, d * 2.2, Fill::Radial(bloom, ca(self.accent, 0)), None);
                    }
                    gr.rrect_a(px_, py, d, d, d * 0.2, Fill::A(lit), None);
                }
            } else if ch != ' ' || mask != 0 {
                for (i, seg) in SEGS.iter().enumerate() {
                    let on = mask & (1 << i) != 0;
                    let pts = seg_poly(*seg, cx, y, h, 1.0);
                    if on {
                        if !self.flat {
                            gr.poly_a(&seg_poly(*seg, cx, y, h, 2.1), bloom);
                        }
                        gr.poly_a(&pts, lit);
                    } else {
                        gr.poly_a(&pts, ghost);
                    }
                }
            } else {
                for seg in SEGS.iter() {
                    gr.poly_a(&seg_poly(*seg, cx, y, h, 1.0), ghost);
                }
            }
            cx += adv;
        }
        cx - x
    }

    /// Width `seven_seg` would use for `s`.
    pub fn seven_seg_width(s: &str, h: f32) -> f32 {
        s.chars().map(|c| seg_advance(c, h)).sum()
    }

    /// Album art with a mirrored, fading reflection below it on `bg`.
    /// `art` = (width, height, bgra); `refl` is the reflection height
    /// (flat skins draw no reflection, shadow or sheen).
    pub unsafe fn art_with_reflection(&self, dc: HDC, x: i32, y: i32, size: i32, refl: i32, art: Option<(u32, u32, &[u8])>) {
        let k = k();
        let refl = if self.flat { 0 } else { refl };
        let gr = G::new(dc);
        let (fx, fy, fs) = (x as f32, y as f32, size as f32);
        if !self.flat {
            // Soft shadow around the cover.
            gr.rrect_a(fx - 3.0 * k, fy - 1.0 * k, fs + 6.0 * k, fs + 5.0 * k, 4.0 * k, Fill::A(ka(70)), None);
        }
        drop(gr);
        match art {
            Some((w, h, px)) => {
                crate::gfx::draw_bgra(dc, (x, y, size, size), w, h, px);
                if refl > 0 {
                    // Mirrored: a negative destination height flips it.
                    crate::gfx::draw_bgra_flipped(dc, (x, y + size + 1, size, refl), w, h, px, refl as f32 / size as f32);
                }
            }
            None => {
                let gr = G::new(dc);
                gr.rect(fx, fy, fs, fs, Fill::Vertical(self.ph_top, self.ph_bot));
                let (cx, cy, s) = (fx + fs / 2.0, fy + fs / 2.0, fs / 70.0);
                let ink = Fill::Solid(self.ph_ink);
                gr.ellipse(cx - 8.5 * s * 1.6, cy + 2.0 * s * 1.6, 8.5 * s * 1.6, 6.5 * s * 1.6, ink, None);
                gr.rrect(cx - 1.6 * s * 1.6, cy - 11.0 * s * 1.6, 2.0 * s * 1.6, 16.0 * s * 1.6, 0.5, ink, None);
                gr.poly(&[(cx - 0.2 * s * 1.6, cy - 11.0 * s * 1.6), (cx + 7.0 * s * 1.6, cy - 6.5 * s * 1.6), (cx + 6.2 * s * 1.6, cy - 3.2 * s * 1.6), (cx - 0.2 * s * 1.6, cy - 7.0 * s * 1.6)], self.ph_ink);
                if refl > 0 {
                    gr.rect(fx, fy + fs + 1.0, fs, refl as f32, Fill::Vertical(self.ph_bot, self.ph_top));
                }
            }
        }
        let gr = G::new(dc);
        if refl > 0 {
            // Fade the reflection into the panel background.
            gr.rect(fx, fy + fs + 1.0, fs, refl as f32, Fill::VA(ca(self.art_bg, 150), ca(self.art_bg, 255)));
        }
        if self.flat {
            gr.rrect_line(fx - 1.0, fy - 1.0, fs + 2.0, fs + 2.0, 1.0, ka(255), 1.0);
            return;
        }
        // Thin frame and a glossy sheen across the cover.
        gr.rect(fx, fy, fs, 1.0, Fill::A(wa(60)));
        gr.rrect_line(fx - 1.0, fy - 1.0, fs + 2.0, fs + 2.0, 1.0, ka(255), 1.0);
        gr.poly_a(&[(fx, fy), (fx + fs, fy), (fx + fs, fy + fs * 0.22), (fx, fy + fs * 0.48)], wa(16));
    }
}
/// Seven-segment geometry: italic slant (x shift per unit height).
const SEG_SLANT: f32 = 0.07;

#[derive(Clone, Copy)]
enum Seg {
    H(f32),
    V(bool, bool),
}

/// a, b, c, d, e, f, g.
const SEGS: [Seg; 7] = [Seg::H(0.0), Seg::V(true, true), Seg::V(true, false), Seg::H(1.0), Seg::V(false, false), Seg::V(false, true), Seg::H(0.5)];

fn seg_mask(c: char) -> u8 {
    match c {
        '0' => 0b0111111,
        '1' => 0b0000110,
        '2' => 0b1011011,
        '3' => 0b1001111,
        '4' => 0b1100110,
        '5' => 0b1101101,
        '6' => 0b1111101,
        '7' => 0b0000111,
        '8' => 0b1111111,
        '9' => 0b1101111,
        '-' => 0b1000000,
        _ => 0,
    }
}

fn seg_advance(c: char, h: f32) -> f32 {
    match c {
        ':' => h * 0.32,
        _ => h * 0.7,
    }
}

/// Polygon of one segment in a digit cell at (x, y) of height `h`;
/// `grow` widens it (bloom pass).
fn seg_poly(s: Seg, x: f32, y: f32, h: f32, grow: f32) -> Vec<(f32, f32)> {
    let w = h * 0.5;
    let t = h * 0.14 * grow;
    let gap = h * 0.03;
    let x0 = x + h * 0.06;
    let (top, mid, bot) = (y + t / grow / 2.0, y + h / 2.0, y + h - t / grow / 2.0);
    let skew = |px_: f32, py: f32| (px_ + (y + h - py) * SEG_SLANT, py);
    let pts: Vec<(f32, f32)> = match s {
        Seg::H(f) => {
            let yc = top + (bot - top) * f;
            let (l, r) = (x0 + gap, x0 + w - gap);
            let e = (t / 2.0).min((r - l) / 2.0 - 0.5);
            vec![(l, yc), (l + e, yc - t / 2.0), (r - e, yc - t / 2.0), (r, yc), (r - e, yc + t / 2.0), (l + e, yc + t / 2.0)]
        }
        Seg::V(right, upper) => {
            let xc = if right { x0 + w } else { x0 };
            let (a, b) = if upper { (top + gap, mid - gap) } else { (mid + gap, bot - gap) };
            let e = (t / 2.0).min((b - a) / 2.0 - 0.5);
            vec![(xc, a), (xc + t / 2.0, a + e), (xc + t / 2.0, b - e), (xc, b), (xc - t / 2.0, b - e), (xc - t / 2.0, a + e)]
        }
    };
    pts.into_iter().map(|(a, b)| skew(a, b)).collect()
}
/// Transport symbols, anti-aliased, centred on (cx, cy).
pub unsafe fn draw_glyph(gr: &G, gl: Glyph, cx: f32, cy: f32, color: u32, scale: f32) {
    let cy = cy - 0.5;
    let h = 5.0 * scale;
    match gl {
        Glyph::Play => {
            let x = cx - h * 0.6;
            gr.poly_a(&[(x, cy - h * 1.1), (x, cy + h * 1.1), (x + h * 1.9, cy)], color);
        }
        Glyph::Pause => {
            let (bw, gap) = (h * 0.62, h * 0.42);
            gr.rrect_a(cx - gap - bw, cy - h, bw, h * 2.0, 1.0, Fill::A(color), None);
            gr.rrect_a(cx + gap, cy - h, bw, h * 2.0, 1.0, Fill::A(color), None);
        }
        Glyph::Prev => {
            gr.poly_a(&[(cx + 0.5, cy - h * 0.8), (cx + 0.5, cy + h * 0.8), (cx - h * 1.1, cy)], color);
            gr.poly_a(&[(cx + h * 1.4, cy - h * 0.8), (cx + h * 1.4, cy + h * 0.8), (cx - 0.2, cy)], color);
        }
        Glyph::Next => {
            gr.poly_a(&[(cx - 0.5, cy - h * 0.8), (cx - 0.5, cy + h * 0.8), (cx + h * 1.1, cy)], color);
            gr.poly_a(&[(cx - h * 1.4, cy - h * 0.8), (cx - h * 1.4, cy + h * 0.8), (cx + 0.2, cy)], color);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_roundtrip() {
        for k in Kind::ALL {
            assert_eq!(Kind::parse(k.name()), Some(k));
            assert_eq!(Kind::ALL[k.index()], k);
        }
        assert_eq!(Kind::parse(" MIDNIGHT-FLAT "), Some(Kind::MidnightFlat));
        assert_eq!(Kind::parse("nope"), None);
    }

    #[test]
    fn retired_skins_fall_back_to_midnight() {
        for old in ["graphite", "metal", "black", "aero", "", "nope"] {
            assert_eq!(Kind::from_setting(old), Kind::Midnight, "{old}");
        }
        assert_eq!(Kind::from_setting("midnight-flat"), Kind::MidnightFlat);
    }

    #[test]
    fn flat_shares_layout_and_palette() {
        let (m, f) = (Skin::get(Kind::Midnight), Skin::get(Kind::MidnightFlat));
        assert!(!m.flat && f.flat);
        assert_eq!((m.tool_h, m.status_h, m.menu_h, m.btn_margin, m.pane_gap), (f.tool_h, f.status_h, f.menu_h, f.btn_margin, f.pane_gap));
        assert_eq!((m.accent, m.tint, m.list_bg, m.row_text, m.lcd_text), (f.accent, f.tint, f.list_bg, f.row_text, f.lcd_text));
    }

    #[test]
    fn switching_bumps_rev() {
        let r0 = rev();
        set_cur(Kind::MidnightFlat);
        assert!(is_flat() && cur().flat);
        let r1 = rev();
        assert_ne!(r0, r1);
        set_cur(Kind::MidnightFlat);
        assert_eq!(rev(), r1, "same skin: no bump");
        set_cur(Kind::Midnight);
        assert!(!is_flat() && rev() != r1);
    }

    #[test]
    fn readable_contrast() {
        // Relative luminance contrast (WCAG) of list text on its background.
        fn lum(c: COLORREF) -> f64 {
            let ch = |v: u32| {
                let v = v as f64 / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c & 0xFF) + 0.7152 * ch((c >> 8) & 0xFF) + 0.0722 * ch((c >> 16) & 0xFF)
        }
        fn contrast(a: COLORREF, b: COLORREF) -> f64 {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        }
        for k in Kind::ALL {
            let s = Skin::get(k);
            assert!(contrast(s.row_text, s.list_bg) >= 7.0, "{k:?} rows");
            assert!(contrast(s.row_text, s.stripe) >= 7.0, "{k:?} stripes");
            assert!(contrast(s.dim, s.list_bg) >= 3.0, "{k:?} dim");
            assert!(contrast(s.search_text, s.search_bg) >= 7.0, "{k:?} search");
            assert!(contrast(s.row_text, s.sidebar_bg) >= 7.0, "{k:?} sidebar");
            // White text on the selection bar (all four stops but the thin
            // gloss band at the very top, and on average).
            let st = s.sel_stops();
            let avg = mix(mix(st[0], st[1], 0.5), mix(st[2], st[3], 0.5), 0.5);
            assert!(contrast(s.sel_text, avg) >= 4.5, "{k:?} selection average");
            for c in &st[1..] {
                assert!(contrast(s.sel_text, *c) >= 4.5, "{k:?} selection stop");
            }
            assert!(contrast(s.sel_text, st[0]) >= 3.8, "{k:?} selection gloss");
            // Lime marks and LCD text on their backgrounds.
            assert!(contrast(s.playing, s.list_bg) >= 7.0, "{k:?} playing marker");
            assert!(contrast(s.lcd_text, s.lcd_top) >= 7.0, "{k:?} lcd text");
            assert!(contrast(s.lcd_dim, s.lcd_top) >= 4.5, "{k:?} lcd dim");
        }
        // Flat: white on the flat selection, LCD text on the flat panel,
        // dark glyph on the lime play button.
        let f = Skin::get(Kind::MidnightFlat);
        assert!(contrast(f.sel_text, f.flat_sel()) >= 4.5, "flat selection");
        assert!(contrast(f.lcd_dim, f.flat_lcd()) >= 4.5, "flat lcd");
        assert!(contrast(g(0x0A), f.accent) >= 7.0, "flat play glyph");
    }
}
