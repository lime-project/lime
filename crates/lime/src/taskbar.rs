//! smtc: taskbar thumbnail toolbar of the main window — Previous /
//! Play-Pause / Next under the taskbar preview (ITaskbarList3), with our
//! own drawn glyphs. The buttons send `WM_COMMAND` (`THBN_CLICKED` in the
//! high word) with the main window's own transport command ids, so the
//! existing command handler runs them. No taskbar progress indicator.

use std::cell::RefCell;
use std::sync::OnceLock;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, THBF_ENABLED, THB_FLAGS, THB_ICON, THB_TOOLTIP, THUMBBUTTON, TBPF_NOPROGRESS};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, RegisterWindowMessageW, ICONINFO};

#[derive(Clone, Copy)]
enum Glyph {
    Prev,
    Play,
    Pause,
    Next,
}

struct St {
    hwnd: HWND,
    list: ITaskbarList3,
    ids: [usize; 3],
    /// Prev, Play, Pause, Next.
    icons: [isize; 4],
    playing: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

/// The registered "TaskbarButtonCreated" message (0 if unavailable).
pub fn button_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| {
        let n: Vec<u16> = "TaskbarButtonCreated\0".encode_utf16().collect();
        unsafe { RegisterWindowMessageW(n.as_ptr()) }
    })
}

/// "TaskbarButtonCreated" for `hwnd`: add the buttons (again, after an
/// Explorer restart). `ids` = the Previous, Play/Pause and Next command ids.
pub fn on_button_created(hwnd: HWND, ids: [usize; 3]) {
    if let Err(e) = add(hwnd, ids) {
        log(&format!("thumbnail toolbar: {e}"));
    }
}

fn add(hwnd: HWND, ids: [usize; 3]) -> windows::core::Result<()> {
    // The UI thread is an STA (the shell dialogs need one); S_FALSE when
    // something initialised it already.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let list: ITaskbarList3 = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
    unsafe { list.HrInit()? };
    let h = windows::Win32::Foundation::HWND(hwnd as isize);
    let _ = unsafe { list.SetProgressState(h, TBPF_NOPROGRESS) };
    let size = icon_size(hwnd);
    let old = ST.with(|s| s.borrow_mut().take());
    let playing = old.as_ref().is_some_and(|o| o.playing) || crate::app::is_playing();
    if let Some(o) = old {
        destroy(o.icons);
    }
    let icons = [Glyph::Prev, Glyph::Play, Glyph::Pause, Glyph::Next].map(|g| make_icon(g, size));
    let st = St { hwnd, list, ids, icons, playing };
    let btns = st.buttons();
    // Added once per taskbar button; an update covers a repeated message.
    if unsafe { st.list.ThumbBarAddButtons(h, &btns) }.is_err() {
        unsafe { st.list.ThumbBarUpdateButtons(h, &btns)? };
    }
    ST.with(|s| *s.borrow_mut() = Some(st));
    Ok(())
}

impl St {
    fn buttons(&self) -> [THUMBBUTTON; 3] {
        let (play_icon, play_tip) = if self.playing { (self.icons[2], "Pause") } else { (self.icons[1], "Play") };
        [(self.ids[0], self.icons[0], "Previous"), (self.ids[1], play_icon, play_tip), (self.ids[2], self.icons[3], "Next")].map(|(id, icon, tip)| {
            let mut b = THUMBBUTTON { dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS, iId: id as u32, hIcon: HICON(icon), dwFlags: THBF_ENABLED, ..Default::default() };
            for (d, c) in b.szTip.iter_mut().zip(tip.encode_utf16()) {
                *d = c;
            }
            b
        })
    }
}

/// Swap the middle button between Play and Pause.
pub fn set_playing(playing: bool) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        if s.playing == playing {
            return;
        }
        s.playing = playing;
        let btns = s.buttons();
        if let Err(e) = unsafe { s.list.ThumbBarUpdateButtons(windows::Win32::Foundation::HWND(s.hwnd as isize), &btns) } {
            log(&format!("thumbnail toolbar update: {e}"));
        }
    });
}

pub fn shutdown() {
    if let Some(s) = ST.with(|s| s.borrow_mut().take()) {
        destroy(s.icons);
    }
}

fn destroy(icons: [isize; 4]) {
    for i in icons.into_iter().filter(|i| *i != 0) {
        unsafe { DestroyIcon(i as _) };
    }
}

fn icon_size(hwnd: HWND) -> i32 {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.clamp(16, 64)
}

// -------------------------------------------------------------- glyphs ---

const LIME: [f32; 3] = [0.66, 0.89, 0.20];
const WHITE: [f32; 3] = [1.0, 1.0, 1.0];

/// Inside test of a triangle (any winding).
fn in_tri(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let s = |p: (f32, f32), q: (f32, f32), r: (f32, f32)| (p.0 - r.0) * (q.1 - r.1) - (q.0 - r.0) * (p.1 - r.1);
    let (d1, d2, d3) = (s(p, a, b), s(p, b, c), s(p, c, a));
    !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
}

fn in_rect(p: (f32, f32), x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    p.0 >= x0 && p.0 <= x1 && p.1 >= y0 && p.1 <= y1
}

/// Glyph shape in the unit square.
fn inside(g: Glyph, p: (f32, f32)) -> bool {
    let mirror = |p: (f32, f32)| (1.0 - p.0, p.1);
    match g {
        Glyph::Play => in_tri(p, (0.28, 0.18), (0.28, 0.82), (0.82, 0.5)),
        Glyph::Pause => in_rect(p, 0.24, 0.2, 0.42, 0.8) || in_rect(p, 0.58, 0.2, 0.76, 0.8),
        Glyph::Next => in_tri(p, (0.18, 0.2), (0.18, 0.8), (0.64, 0.5)) || in_rect(p, 0.66, 0.2, 0.8, 0.8),
        Glyph::Prev => inside(Glyph::Next, mirror(p)),
    }
}

/// Straight-alpha RGBA coverage of the glyph: colour fill with a soft dark
/// outline so it reads on light and dark previews alike.
fn render(g: Glyph, n: i32) -> Vec<[f32; 4]> {
    let color = if matches!(g, Glyph::Play | Glyph::Pause) { LIME } else { WHITE };
    let ss = 4;
    let nf = n as f32;
    let cov = |x: f32, y: f32| -> f32 {
        let mut c = 0;
        for j in 0..ss {
            for i in 0..ss {
                let p = ((x + (i as f32 + 0.5) / ss as f32) / nf, (y + (j as f32 + 0.5) / ss as f32) / nf);
                c += inside(g, p) as i32;
            }
        }
        c as f32 / (ss * ss) as f32
    };
    let r = (nf / 16.0).max(1.0);
    let mut out = Vec::with_capacity((n * n) as usize);
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32, y as f32);
            let fill = cov(fx, fy);
            let mut edge = 0.0f32;
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7), (0.7, 0.7)] {
                edge = edge.max(cov(fx + dx * r, fy + dy * r));
            }
            let ea = edge * 0.55;
            let a = fill + ea * (1.0 - fill);
            let mix = |c: f32| if a > 0.0 { (c * fill) / a } else { 0.0 };
            out.push([mix(color[0]), mix(color[1]), mix(color[2]), a]);
        }
    }
    out
}

/// A 32-bpp alpha icon of the glyph (0 on failure).
fn make_icon(g: Glyph, n: i32) -> isize {
    let px = render(g, n);
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: n,
            biHeight: -n,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return 0;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (n * n * 4) as usize);
        for (d, p) in dst.chunks_exact_mut(4).zip(&px) {
            // Icons take straight (non-premultiplied) BGRA.
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            d.copy_from_slice(&[b(p[2]), b(p[1]), b(p[0]), b(p[3])]);
        }
        let mask = CreateBitmap(n, n, 1, 1, std::ptr::null());
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color);
        DeleteObject(mask);
        icon as isize
    }
}

fn log(msg: &str) {
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        lime_update::log_to(&std::path::PathBuf::from(d).join("Lime").join("logs").join("smtc.log"), msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_have_ink_and_outline() {
        for g in [Glyph::Prev, Glyph::Play, Glyph::Pause, Glyph::Next] {
            let px = render(g, 16);
            let solid = px.iter().filter(|p| p[3] > 0.95).count();
            assert!(solid > 20, "glyph too thin");
            assert!(px[0][3] == 0.0, "corner must stay transparent");
        }
        // Prev mirrors Next.
        let (p, n) = (render(Glyph::Prev, 16), render(Glyph::Next, 16));
        for y in 0..16 {
            for x in 0..16 {
                assert!((p[y * 16 + x][3] - n[y * 16 + 15 - x][3]).abs() < 0.2);
            }
        }
    }
}
