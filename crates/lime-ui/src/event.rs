//! Input events delivered to panels.
//!
//! Positions are panel-local physical pixels (like Win32 client
//! coordinates). Keys are Win32 virtual-key codes ([`vk`]) so the existing
//! keyboard handling ports over unchanged.

use std::any::Any;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Modifier keys. `cmd` is the platform's command key: ⌘ on macOS, Ctrl
/// elsewhere. Shortcuts test `cmd` (Cmd+A on a Mac, Ctrl+A on Windows and
/// Linux); `ctrl` is the physical Control key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// ⌘ / Windows key / Super.
    pub logo: bool,
    pub cmd: bool,
}

/// Mouse wheel / trackpad scroll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wheel {
    /// Notches of a mouse wheel (positive = up / left).
    Lines(f32, f32),
    /// Smooth scrolling (trackpads), in pixels (positive = content moves
    /// down / right, like `Lines`).
    Pixels(f32, f32),
}

impl Wheel {
    /// Vertical amount in lines (`line_px` = pixels per line for smooth
    /// scrolling).
    pub fn lines_y(&self, line_px: f32) -> f32 {
        match *self {
            Wheel::Lines(_, y) => y,
            Wheel::Pixels(_, y) => y / line_px.max(1.0),
        }
    }
}

#[derive(Debug)]
pub enum Event {
    /// The panel was given a new size (also on first layout).
    Size { w: i32, h: i32 },
    MouseMove { x: i32, y: i32, mods: Mods },
    /// `clicks`: 1, 2 (double click) or 3.
    MouseDown { button: Button, x: i32, y: i32, clicks: u8, mods: Mods },
    MouseUp { button: Button, x: i32, y: i32, mods: Mods },
    Wheel { delta: Wheel, x: i32, y: i32, mods: Mods },
    /// The pointer left the panel (and it does not hold the capture).
    MouseLeave,
    /// A capture taken with [`crate::set_capture`] was lost.
    CaptureLost,
    KeyDown { vk: u16, mods: Mods, repeat: bool },
    KeyUp { vk: u16, mods: Mods },
    /// Typed text (after the keyboard layout; not sent for shortcuts).
    Char(String),
    Focus(bool),
    /// A timer set with [`crate::set_timer`] fired.
    Timer(u32),
    /// The window became active / inactive (sent to every panel).
    Activate(bool),
}

/// An application message posted with [`crate::Proxy::post`] (from any
/// thread) and received by the handler given to [`crate::run`].
pub type UserEvent = Box<dyn Any + Send>;

/// Win32 virtual-key codes for the keys Lime handles.
pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12;
    pub const PAUSE: u16 = 0x13;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21;
    pub const NEXT: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
    pub const LWIN: u16 = 0x5B;
    pub const APPS: u16 = 0x5D;
    pub const F1: u16 = 0x70;
    pub const OEM_PLUS: u16 = 0xBB;
    pub const OEM_COMMA: u16 = 0xBC;
    pub const OEM_MINUS: u16 = 0xBD;
    pub const OEM_PERIOD: u16 = 0xBE;
    pub const OEM_2: u16 = 0xBF;
    pub const MEDIA_NEXT_TRACK: u16 = 0xB0;
    pub const MEDIA_PREV_TRACK: u16 = 0xB1;
    pub const MEDIA_STOP: u16 = 0xB2;
    pub const MEDIA_PLAY_PAUSE: u16 = 0xB3;
    pub const VOLUME_MUTE: u16 = 0xAD;
    pub const VOLUME_DOWN: u16 = 0xAE;
    pub const VOLUME_UP: u16 = 0xAF;
}

/// A winit key → Win32 virtual-key code (0 = not mapped).
pub(crate) fn to_vk(code: winit::keyboard::KeyCode) -> u16 {
    use winit::keyboard::KeyCode as K;
    let letter = |c: u8| c as u16;
    match code {
        K::Backspace => vk::BACK,
        K::Tab => vk::TAB,
        K::Enter | K::NumpadEnter => vk::RETURN,
        K::ShiftLeft | K::ShiftRight => vk::SHIFT,
        K::ControlLeft | K::ControlRight => vk::CONTROL,
        K::AltLeft | K::AltRight => vk::MENU,
        K::SuperLeft | K::SuperRight => vk::LWIN,
        K::Pause => vk::PAUSE,
        K::Escape => vk::ESCAPE,
        K::Space => vk::SPACE,
        K::PageUp => vk::PRIOR,
        K::PageDown => vk::NEXT,
        K::End => vk::END,
        K::Home => vk::HOME,
        K::ArrowLeft => vk::LEFT,
        K::ArrowUp => vk::UP,
        K::ArrowRight => vk::RIGHT,
        K::ArrowDown => vk::DOWN,
        K::Insert => vk::INSERT,
        K::Delete => vk::DELETE,
        K::ContextMenu => vk::APPS,
        K::Equal | K::NumpadAdd => vk::OEM_PLUS,
        K::Comma => vk::OEM_COMMA,
        K::Minus | K::NumpadSubtract => vk::OEM_MINUS,
        K::Period => vk::OEM_PERIOD,
        K::Slash => vk::OEM_2,
        K::MediaTrackNext => vk::MEDIA_NEXT_TRACK,
        K::MediaTrackPrevious => vk::MEDIA_PREV_TRACK,
        K::MediaStop => vk::MEDIA_STOP,
        K::MediaPlayPause => vk::MEDIA_PLAY_PAUSE,
        K::AudioVolumeMute => vk::VOLUME_MUTE,
        K::AudioVolumeDown => vk::VOLUME_DOWN,
        K::AudioVolumeUp => vk::VOLUME_UP,
        K::Digit0 | K::Numpad0 => letter(b'0'),
        K::Digit1 | K::Numpad1 => letter(b'1'),
        K::Digit2 | K::Numpad2 => letter(b'2'),
        K::Digit3 | K::Numpad3 => letter(b'3'),
        K::Digit4 | K::Numpad4 => letter(b'4'),
        K::Digit5 | K::Numpad5 => letter(b'5'),
        K::Digit6 | K::Numpad6 => letter(b'6'),
        K::Digit7 | K::Numpad7 => letter(b'7'),
        K::Digit8 | K::Numpad8 => letter(b'8'),
        K::Digit9 | K::Numpad9 => letter(b'9'),
        K::KeyA => letter(b'A'),
        K::KeyB => letter(b'B'),
        K::KeyC => letter(b'C'),
        K::KeyD => letter(b'D'),
        K::KeyE => letter(b'E'),
        K::KeyF => letter(b'F'),
        K::KeyG => letter(b'G'),
        K::KeyH => letter(b'H'),
        K::KeyI => letter(b'I'),
        K::KeyJ => letter(b'J'),
        K::KeyK => letter(b'K'),
        K::KeyL => letter(b'L'),
        K::KeyM => letter(b'M'),
        K::KeyN => letter(b'N'),
        K::KeyO => letter(b'O'),
        K::KeyP => letter(b'P'),
        K::KeyQ => letter(b'Q'),
        K::KeyR => letter(b'R'),
        K::KeyS => letter(b'S'),
        K::KeyT => letter(b'T'),
        K::KeyU => letter(b'U'),
        K::KeyV => letter(b'V'),
        K::KeyW => letter(b'W'),
        K::KeyX => letter(b'X'),
        K::KeyY => letter(b'Y'),
        K::KeyZ => letter(b'Z'),
        K::F1 => vk::F1,
        K::F2 => vk::F1 + 1,
        K::F3 => vk::F1 + 2,
        K::F4 => vk::F1 + 3,
        K::F5 => vk::F1 + 4,
        K::F6 => vk::F1 + 5,
        K::F7 => vk::F1 + 6,
        K::F8 => vk::F1 + 7,
        K::F9 => vk::F1 + 8,
        K::F10 => vk::F1 + 9,
        K::F11 => vk::F1 + 10,
        K::F12 => vk::F1 + 11,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::KeyCode;

    #[test]
    fn vk_codes_match_win32() {
        assert_eq!(to_vk(KeyCode::KeyA), 0x41);
        assert_eq!(to_vk(KeyCode::Digit7), 0x37);
        assert_eq!(to_vk(KeyCode::ArrowDown), 0x28);
        assert_eq!(to_vk(KeyCode::F5), 0x74);
        assert_eq!(to_vk(KeyCode::Enter), 0x0D);
    }

    #[test]
    fn smooth_scroll_in_lines() {
        assert_eq!(Wheel::Lines(0.0, 2.0).lines_y(20.0), 2.0);
        assert_eq!(Wheel::Pixels(0.0, 40.0).lines_y(20.0), 2.0);
    }
}
