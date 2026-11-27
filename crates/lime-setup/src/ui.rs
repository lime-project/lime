//! The wizard: one borderless, custom-painted window in Lime's midnight
//! look (black glass, electric lime, Tahoma). Pages are painted; the only
//! native controls are the license viewer and the folder edit box.

use crate::env;
use crate::gfx::{self, Fill, G};
use crate::install::{self, Fail, Progress, Target};
use crate::payload::Payload;
use crate::sys::{self, w};
use crate::Cli;
use lime_update::install::{InstallInfo, Options};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ------------------------------------------------------------- colours ---

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const BG: COLORREF = rgb(0x0E, 0x11, 0x10);
const PANEL: COLORREF = rgb(0x07, 0x09, 0x08);
const TEXT: COLORREF = rgb(0xE6, 0xEC, 0xE6);
const DIM: COLORREF = rgb(0x8A, 0x96, 0x8E);
const FAINT: COLORREF = rgb(0x4E, 0x58, 0x52);
const LIME: COLORREF = rgb(0x9E, 0xF0, 0x1A);
const LIME_HI: COLORREF = rgb(0xCB, 0xFF, 0x6A);
const LIME_LO: COLORREF = rgb(0x4C, 0x86, 0x06);
const TEAL: COLORREF = rgb(0x2E, 0xC4, 0xB6);
const INK: COLORREF = rgb(0x0A, 0x14, 0x04);
const WARN: COLORREF = rgb(0xFF, 0xB4, 0x4A);

// Logical layout (96-dpi px).
const W: f32 = 660.0;
const H: f32 = 470.0;
const SIDE: f32 = 184.0;
const TITLE: f32 = 30.0;
const PAD: f32 = 28.0;
const FOOT: f32 = 60.0;

const WM_PROGRESS: u32 = 0x8000 + 1;
const WM_DONE: u32 = 0x8000 + 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Welcome,
    Alpha,
    License,
    Location,
    Options,
    Running,
    Progress,
    Finish,
    Error,
    UConfirm,
    UProgress,
    UDone,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wid {
    Back,
    Next,
    Cancel,
    Close,
    Min,
    Browse,
    /// Finish page: open Windows Settings at Lime's Default apps page.
    DefaultApps,
    Check(u8),
}

const CK_START: u8 = 0;
const CK_DESKTOP: u8 = 1;
const CK_ASSOC: u8 = 2;
const CK_LAUNCH: u8 = 3;
const CK_DATA: u8 = 4;

#[derive(Default)]
struct Shared {
    progress: f32,
    status: String,
    result: Option<Result<(), String>>,
}

struct St {
    hwnd: HWND,
    scale: f32,
    fonts: [HFONT; 5],
    icon: HICON,
    uninstall: bool,
    page: Page,
    payload: Option<Arc<Payload>>,
    cli: Cli,
    version: String,
    existing: Option<InstallInfo>,
    downgrade: Option<String>,
    options: Options,
    launch: bool,
    remove_data: bool,
    dir: PathBuf,
    error: String,
    running: Vec<String>,
    shared: Arc<Mutex<Shared>>,
    widgets: Vec<(RECT, Wid, bool)>,
    hover: Option<Wid>,
    down: Option<Wid>,
    license: HWND,
    path: HWND,
    edit_brush: HBRUSH,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const F_NORMAL: usize = 0;
const F_BOLD: usize = 1;
const F_BIG: usize = 2;
const F_SMALL: usize = 3;
const F_HUGE: usize = 4;

fn make_fonts(scale: f32) -> [HFONT; 5] {
    let f = |h: f32, bold: bool| unsafe {
        let face = w("Tahoma");
        CreateFontW(-(h * scale).round() as i32, 0, 0, 0, if bold { 700 } else { 400 }, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32, DEFAULT_PITCH as u32, face.as_ptr())
    };
    [f(13.0, false), f(13.0, true), f(21.0, true), f(11.0, false), f(28.0, true)]
}

pub fn error_box(msg: &str) {
    let t = w(msg);
    let c = w("Lime Setup");
    unsafe { MessageBoxW(null_mut(), t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONERROR) };
}

fn ask(owner: HWND, msg: &str) -> bool {
    let t = w(msg);
    let c = w("Lime Setup");
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

// ----------------------------------------------------------------- entry ---

pub fn run_install(cli: Cli, payload: Payload) -> i32 {
    let dir = crate::resolve_dir(&cli);
    let existing = install::installed(&dir);
    let version = payload.info.version.clone();
    let downgrade = install::check_downgrade(&dir, &version, cli.force).err().map(|e| e.to_string());
    let options = cli.options(existing.as_ref());
    let page = if downgrade.is_some() { Page::Error } else { Page::Welcome };
    let error = downgrade.clone().unwrap_or_default();
    run(St {
        hwnd: null_mut(),
        scale: 1.0,
        fonts: [null_mut(); 5],
        icon: null_mut(),
        uninstall: false,
        page,
        payload: Some(Arc::new(payload)),
        cli,
        version,
        existing,
        downgrade,
        options,
        launch: true,
        remove_data: false,
        dir,
        error,
        running: Vec::new(),
        shared: Arc::default(),
        widgets: Vec::new(),
        hover: None,
        down: None,
        license: null_mut(),
        path: null_mut(),
        edit_brush: null_mut(),
    })
}

pub fn run_uninstall(cli: Cli) -> i32 {
    let dir = cli.dir.clone().unwrap_or_else(env::default_install_dir);
    let existing = install::installed(&dir);
    let version = existing.as_ref().map(|i| i.version.clone()).unwrap_or_default();
    run(St {
        hwnd: null_mut(),
        scale: 1.0,
        fonts: [null_mut(); 5],
        icon: null_mut(),
        uninstall: true,
        page: Page::UConfirm,
        payload: None,
        remove_data: cli.remove_data,
        cli,
        version,
        existing,
        downgrade: None,
        options: Options::default(),
        launch: false,
        dir,
        error: String::new(),
        running: Vec::new(),
        shared: Arc::default(),
        widgets: Vec::new(),
        hover: None,
        down: None,
        license: null_mut(),
        path: null_mut(),
        edit_brush: null_mut(),
    })
}

fn run(mut st: St) -> i32 {
    unsafe {
        crate::gfx::startup();
        let hinst = GetModuleHandleW(null());
        let cls = w("LimeSetupWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(proc_),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadImageW(hinst, 1 as _, IMAGE_ICON, 32, 32, 0) as HICON,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: LoadImageW(hinst, 1 as _, IMAGE_ICON, 16, 16, 0) as HICON,
        };
        RegisterClassExW(&wc);
        let scale = GetDpiForSystem() as f32 / 96.0;
        st.scale = scale;
        st.fonts = make_fonts(scale);
        st.icon = LoadImageW(hinst, 1 as _, IMAGE_ICON, (64.0 * scale) as i32, (64.0 * scale) as i32, 0) as HICON;
        st.edit_brush = CreateSolidBrush(PANEL);
        if let Some(s) = st.cli.shot.clone() {
            apply_shot(&mut st, &s);
        }
        let (ww, wh) = ((W * scale) as i32, (H * scale) as i32);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let title = w(&if st.uninstall { "Uninstall Lime".to_string() } else { format!("Lime {} Setup", st.version) });
        let hwnd = CreateWindowExW(WS_EX_APPWINDOW, cls.as_ptr(), title.as_ptr(), WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN, (sw - ww) / 2, (sh - wh) / 3, ww, wh, null_mut(), null_mut(), hinst, null());
        st.hwnd = hwnd;
        // Windows 11: rounded corners.
        let pref: u32 = 2;
        DwmSetWindowAttribute(hwnd, 33, &pref as *const u32 as *const _, 4);
        let real = GetDpiForWindow(hwnd) as f32 / 96.0;
        if (real - scale).abs() > 0.01 {
            st.scale = real;
            st.fonts = make_fonts(real);
            SetWindowPos(hwnd, null_mut(), 0, 0, (W * real) as i32, (H * real) as i32, SWP_NOMOVE | SWP_NOZORDER);
        }
        create_edits(&mut st);
        ST.with(|s| *s.borrow_mut() = Some(st));
        show_page();
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_KEYDOWN && (msg.wParam == VK_RETURN as usize || msg.wParam == VK_ESCAPE as usize) {
                // Enter = primary button, Esc = cancel, even inside the edits.
                let is_license = with(|s| s.license == msg.hwnd).unwrap_or(false);
                if !(is_license && msg.wParam == VK_RETURN as usize) {
                    click(if msg.wParam == VK_RETURN as usize { Wid::Next } else { Wid::Cancel });
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let r = with(|s| (s.page, s.shared.lock().ok().and_then(|x| x.result.clone()))).unwrap_or((Page::Error, None));
    match r {
        (_, Some(Ok(()))) => 0,
        (Page::Error, _) if with(|s| s.downgrade.is_some()).unwrap_or(false) => 2,
        (_, Some(Err(_))) => 1,
        _ => 4,
    }
}

fn apply_shot(st: &mut St, s: &str) {
    st.page = match s {
        "alpha" => Page::Alpha,
        "license" => Page::License,
        "location" => Page::Location,
        "options" => Page::Options,
        "running" => {
            st.running = vec!["Lime.exe".into()];
            Page::Running
        }
        "progress" | "uprogress" => {
            if let Ok(mut x) = st.shared.lock() {
                x.progress = 0.62;
                x.status = if s == "progress" { "Copying Lime.exe\u{2026}".into() } else { "Removing shortcuts\u{2026}".into() };
            }
            if s == "progress" {
                Page::Progress
            } else {
                Page::UProgress
            }
        }
        "finish" => Page::Finish,
        "udone" => Page::UDone,
        "uconfirm" => Page::UConfirm,
        "error" => {
            st.error = Fail::Downgrade { installed: "0.2.0".into(), ours: st.version.clone() }.to_string();
            Page::Error
        }
        _ => st.page,
    };
}

fn px(s: &St, v: f32) -> i32 {
    (v * s.scale).round() as i32
}

fn content_rect(s: &St) -> RECT {
    RECT { left: px(s, SIDE + PAD), top: px(s, TITLE + 18.0), right: px(s, W - PAD), bottom: px(s, H - FOOT - 10.0) }
}

unsafe fn create_edits(st: &mut St) {
    let hinst = GetModuleHandleW(null());
    let edit = w("EDIT");
    let style = WS_CHILD | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32;
    st.license = CreateWindowExW(0, edit.as_ptr(), null(), style, 0, 0, 10, 10, st.hwnd, 101 as HMENU, hinst, null());
    st.path = CreateWindowExW(0, edit.as_ptr(), null(), WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, 0, 10, 10, st.hwnd, 102 as HMENU, hinst, null());
    let dark = w("DarkMode_Explorer");
    for h in [st.license, st.path] {
        SendMessageW(h, WM_SETFONT, st.fonts[F_NORMAL] as WPARAM, 1);
        SetWindowTheme(h, dark.as_ptr(), null());
    }
    let lic = st.payload.as_ref().and_then(|p| p.files.iter().find(|f| f.0.eq_ignore_ascii_case("LICENSE.txt")).map(|f| String::from_utf8_lossy(&f.1).to_string()));
    let lic = lic.unwrap_or_else(|| "Lime is free software under the GNU General Public License v3.0 only (GPL-3.0-only). The full license text is not included in this build; it is at https://www.gnu.org/licenses/gpl-3.0.txt\r\n\r\nLime is alpha software provided \"as is\", without warranty of any kind.".into());
    let lic = lic.replace("\r\n", "\n").replace('\n', "\r\n");
    let t = w(&lic);
    SetWindowTextW(st.license, t.as_ptr());
    let p = w(&st.dir.display().to_string());
    SetWindowTextW(st.path, p.as_ptr());
    layout_edits(st);
}

unsafe fn layout_edits(st: &St) {
    let c = content_rect(st);
    let top = c.top + px(st, 70.0);
    SetWindowPos(st.license, null_mut(), c.left + px(st, 6.0), top + px(st, 6.0), c.right - c.left - px(st, 12.0), c.bottom - top - px(st, 44.0), SWP_NOZORDER);
    let ptop = c.top + px(st, 100.0);
    SetWindowPos(st.path, null_mut(), c.left + px(st, 8.0), ptop + px(st, 7.0), c.right - c.left - px(st, 130.0), px(st, 18.0), SWP_NOZORDER);
}

fn show_page() {
    with(|s| unsafe {
        ShowWindow(s.license, if s.page == Page::License { SW_SHOW } else { SW_HIDE });
        let editable = s.existing.is_none() || s.cli.force;
        ShowWindow(s.path, if s.page == Page::Location { SW_SHOW } else { SW_HIDE });
        SendMessageW(s.path, 0x00CF /* EM_SETREADONLY */, (!editable) as usize, 0);
        if s.page == Page::Location {
            SetFocus(s.path);
        } else {
            SetFocus(s.hwnd);
        }
        s.hover = None;
        InvalidateRect(s.hwnd, null(), 0);
    });
}

fn set_page(p: Page) {
    with(|s| s.page = p);
    show_page();
}

fn read_path(s: &St) -> PathBuf {
    unsafe {
        let n = GetWindowTextLengthW(s.path);
        let mut b = vec![0u16; n as usize + 1];
        let k = GetWindowTextW(s.path, b.as_mut_ptr(), b.len() as i32);
        PathBuf::from(String::from_utf16_lossy(&b[..k.max(0) as usize]).trim().trim_matches('"'))
    }
}

// ------------------------------------------------------------- actions ---

fn steps(s: &St) -> Vec<(&'static str, bool)> {
    if s.uninstall {
        let p = s.page;
        return vec![("Confirm", p == Page::UConfirm), ("Uninstall", p == Page::UProgress), ("Done", p == Page::UDone)];
    }
    let p = s.page;
    vec![
        ("Welcome", p == Page::Welcome),
        ("Alpha notice", p == Page::Alpha),
        ("License", p == Page::License),
        ("Install location", p == Page::Location),
        ("Options", p == Page::Options || p == Page::Running),
        ("Installing", p == Page::Progress),
        ("Finish", p == Page::Finish || p == Page::Error),
    ]
}

fn click(id: Wid) {
    let Some((page, hwnd, enabled)) = with(|s| (s.page, s.hwnd, s.widgets.iter().find(|w| w.1 == id).map(|w| w.2))) else { return };
    // Keyboard shortcuts only act on buttons that are on the page.
    if matches!(id, Wid::Next | Wid::Back | Wid::Cancel) && enabled != Some(true) {
        return;
    }
    match id {
        Wid::Min => unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        },
        Wid::Close | Wid::Cancel => match page {
            Page::Progress | Page::UProgress => {}
            Page::Finish | Page::Error | Page::UDone => finish(),
            _ => {
                if with(|s| s.uninstall).unwrap_or(false) || ask(hwnd, "Quit Lime Setup? Lime will not be installed.") {
                    unsafe { DestroyWindow(hwnd) };
                }
            }
        },
        Wid::Back => set_page(match page {
            Page::Alpha => Page::Welcome,
            Page::License => Page::Alpha,
            Page::Location => Page::License,
            Page::Options | Page::Running => Page::Location,
            p => p,
        }),
        Wid::Next => match page {
            Page::Welcome => set_page(Page::Alpha),
            Page::Alpha => set_page(Page::License),
            Page::License => set_page(Page::Location),
            Page::Location => {
                if let Some(Err(e)) = with(validate_dir) {
                    error_text(hwnd, &e);
                } else {
                    set_page(Page::Options);
                }
            }
            Page::Options => start_install(false),
            Page::Running => start_install(true),
            Page::Finish | Page::Error | Page::UDone => finish(),
            Page::UConfirm => start_uninstall(false),
            Page::Progress | Page::UProgress => {}
        },
        Wid::Browse => browse(),
        Wid::DefaultApps => open_default_apps(),
        Wid::Check(k) => {
            with(|s| match k {
                CK_START => s.options.start_menu = !s.options.start_menu,
                CK_DESKTOP => s.options.desktop = !s.options.desktop,
                CK_ASSOC => s.options.assoc = !s.options.assoc,
                CK_LAUNCH => s.launch = !s.launch,
                CK_DATA => s.remove_data = !s.remove_data,
                _ => {}
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
        }
    }
}

fn error_text(owner: HWND, msg: &str) {
    let t = w(msg);
    let c = w("Lime Setup");
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING) };
}

fn validate_dir(s: &mut St) -> Result<(), String> {
    let mut d = read_path(s);
    if !d.is_absolute() || d.as_os_str().len() < 4 {
        return Err("Please choose a full folder path, for example C:\\Users\\You\\AppData\\Local\\Programs\\Lime.".into());
    }
    // A non-empty folder that is not a Lime install gets a Lime subfolder,
    // so the uninstaller never shares a folder with other files.
    if install::is_foreign(&d) && !d.ends_with("Lime") {
        d = d.join("Lime");
        let t = w(&d.display().to_string());
        unsafe { SetWindowTextW(s.path, t.as_ptr()) };
    }
    if install::is_foreign(&d) && !s.cli.force {
        return Err(format!("{} already contains other files. Please choose an empty folder or a new one.", d.display()));
    }
    if s.existing.is_none() {
        s.existing = install::installed(&d);
        s.options = s.cli.options(s.existing.as_ref());
    }
    if let Err(e) = install::check_downgrade(&d, &s.version, s.cli.force) {
        return Err(e.to_string());
    }
    s.dir = d;
    Ok(())
}

fn browse() {
    let Some((hwnd, cur)) = with(|s| (s.hwnd, read_path(s))) else { return };
    if let Some(p) = pick_folder(hwnd, &cur) {
        let p = if p.ends_with("Lime") { p } else { p.join("Lime") };
        with(|s| unsafe {
            let t = w(&p.display().to_string());
            SetWindowTextW(s.path, t.as_ptr());
        });
    }
}

fn pick_folder(owner: HWND, start: &std::path::Path) -> Option<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST).ok()?;
        let _ = d.SetTitle(&HSTRING::from("Choose where to install Lime"));
        let mut s = start.to_path_buf();
        while !s.is_dir() {
            if !s.pop() {
                break;
            }
        }
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(s.as_os_str()), None) {
            let _ = d.SetFolder(&item);
        }
        d.Show(windows::Win32::Foundation::HWND(owner as isize)).ok()?;
        let r = d.GetResult().ok()?;
        let p = r.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let out = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        out.map(PathBuf::from)
    }
}

fn start_install(close_running: bool) {
    let Some((hwnd, dir, opts, force, payload, shared)) = with(|s| (s.hwnd, s.dir.clone(), s.options.clone(), s.cli.force, s.payload.clone(), s.shared.clone())) else { return };
    let Some(payload) = payload else { return };
    if close_running {
        for (pid, _) in sys::processes_in(&dir) {
            sys::request_close(pid);
        }
        let ok = sys::wait_dir_free(&dir, 15_000);
        if !ok {
            let names: Vec<String> = sys::processes_in(&dir).into_iter().map(|p| p.1).collect();
            with(|s| s.running = names);
            error_text(hwnd, "Lime did not close. Please close it yourself (check for unsaved work), then click the button again.");
            unsafe { InvalidateRect(hwnd, null(), 0) };
            return;
        }
    }
    let running: Vec<String> = sys::processes_in(&dir).into_iter().map(|p| p.1).collect();
    if !running.is_empty() {
        with(|s| s.running = running);
        set_page(Page::Running);
        return;
    }
    set_page(Page::Progress);
    let hw = hwnd as isize;
    std::thread::spawn(move || {
        let t = Target::for_dir(dir);
        let sh = shared.clone();
        let mut cb = |f: f32, msg: &str| {
            if let Ok(mut x) = sh.lock() {
                x.progress = f;
                if x.status != msg {
                    x.status = msg.to_string();
                }
            }
            unsafe { PostMessageW(hw as HWND, WM_PROGRESS, 0, 0) };
        };
        let r = install::install(&payload, &t, &opts, force, &mut Progress(&mut cb)).map(|_| ()).map_err(|e| e.to_string());
        if let Ok(mut x) = shared.lock() {
            x.result = Some(r);
        }
        unsafe { PostMessageW(hw as HWND, WM_DONE, 0, 0) };
    });
}

fn start_uninstall(close_running: bool) {
    let Some((hwnd, dir, data, shared)) = with(|s| (s.hwnd, s.dir.clone(), s.remove_data, s.shared.clone())) else { return };
    if close_running {
        for (pid, _) in sys::processes_in(&dir) {
            sys::request_close(pid);
        }
    }
    if !sys::wait_dir_free(&dir, if close_running { 15_000 } else { 0 }) {
        if ask(hwnd, "Lime is running. Close it now? (Lime is asked to close normally, as if you clicked its close button.)") {
            start_uninstall(true);
        }
        return;
    }
    set_page(Page::UProgress);
    let hw = hwnd as isize;
    std::thread::spawn(move || {
        let t = Target::for_dir(dir);
        let sh = shared.clone();
        let mut cb = |f: f32, msg: &str| {
            if let Ok(mut x) = sh.lock() {
                x.progress = f;
                x.status = msg.to_string();
            }
            unsafe { PostMessageW(hw as HWND, WM_PROGRESS, 0, 0) };
        };
        let r = install::uninstall(&t, data, &mut Progress(&mut cb)).map_err(|e| e.to_string());
        if let Ok(mut x) = shared.lock() {
            x.result = Some(r);
        }
        unsafe { PostMessageW(hw as HWND, WM_DONE, 0, 0) };
    });
}

fn on_done() {
    let Some((uninstall, r)) = with(|s| (s.uninstall, s.shared.lock().ok().and_then(|x| x.result.clone()))) else { return };
    match (uninstall, r) {
        (false, Some(Ok(()))) => set_page(Page::Finish),
        (true, Some(Ok(()))) => set_page(Page::UDone),
        (true, Some(Err(e))) => {
            with(|s| s.error = e);
            set_page(Page::UDone);
        }
        (_, Some(Err(e))) => {
            with(|s| s.error = e);
            set_page(Page::Error);
        }
        _ => {}
    }
}

/// Windows never lets an app make itself the default player; the user
/// picks Lime in Settings (Lime's own page there on Windows 11).
fn open_default_apps() {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let uri = format!("ms-settings:defaultapps?registeredAppUser={}", crate::install::REGISTERED_APP);
    if env::is_test() {
        env::log(&format!("test mode: not opening {uri}"));
        return;
    }
    let (verb, u) = (sys::w("open"), sys::w(&uri));
    unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), u.as_ptr(), null(), null(), SW_SHOWNORMAL) };
}

fn finish() {
    let Some((hwnd, page, launch, dir, uninstall)) = with(|s| (s.hwnd, s.page, s.launch, s.dir.clone(), s.uninstall)) else { return };
    if page == Page::Finish && launch && !uninstall {
        if env::may_launch_lime() {
            let _ = sys::spawn(&dir.join("Lime.exe"), &[], false);
        } else {
            env::log("test mode: not launching Lime");
        }
    }
    unsafe { DestroyWindow(hwnd) };
}

// --------------------------------------------------------------- paint ---

unsafe fn text(dc: HDC, s: &str, r: &mut RECT, c: COLORREF, f: HFONT, flags: u32) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    SelectObject(dc, f as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, c);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, r, flags | DT_NOPREFIX)
}

/// Height of wrapped text in `width`.
unsafe fn text_height(dc: HDC, s: &str, width: i32, f: HFONT) -> i32 {
    let mut r = RECT { left: 0, top: 0, right: width, bottom: 0 };
    let t: Vec<u16> = s.encode_utf16().collect();
    SelectObject(dc, f as HGDIOBJ);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_WORDBREAK | DT_EDITCONTROL | DT_CALCRECT | DT_NOPREFIX);
    r.bottom
}

fn page_title(s: &St) -> (String, String) {
    let upgrade = s.existing.as_ref().map(|i| i.version.clone());
    match s.page {
        Page::Welcome => (
            format!("Welcome to Lime {}", short_version(&s.version)),
            match &upgrade {
                Some(_) => "Upgrade your Lime installation".into(),
                None => "The library-first music manager".into(),
            },
        ),
        Page::Alpha => ("This is an alpha".into(), "Please read before you continue".into()),
        Page::License => ("License".into(), "Please read the license terms".into()),
        Page::Location => ("Install location".into(), "Where should Lime live?".into()),
        Page::Options => ("Options".into(), "Shortcuts and file types".into()),
        Page::Running => ("Lime is running".into(), "It needs to close before setup can continue".into()),
        Page::Progress => (if upgrade.is_some() { "Upgrading Lime".into() } else { "Installing Lime".into() }, "This only takes a moment".into()),
        Page::Finish => ("Lime is ready".into(), format!("Version {} was installed successfully", s.version)),
        Page::Error => ("Setup could not finish".into(), "Nothing was changed on your computer".into()),
        Page::UConfirm => ("Uninstall Lime".into(), if s.version.is_empty() { "Remove Lime from this computer".into() } else { format!("Remove Lime {} from this computer", s.version) }),
        Page::UProgress => ("Uninstalling".into(), "Removing Lime\u{2026}".into()),
        Page::UDone => (if s.error.is_empty() { "Lime was removed".into() } else { "Lime was mostly removed".into() }, if s.error.is_empty() { "Thanks for trying Lime".into() } else { "Some items need your attention".into() }),
    }
}

fn short_version(v: &str) -> String {
    match lime_update::version::Version::parse(v) {
        Ok(p) if p.stage().is_some() => format!("{}.{} {}", p.major, p.minor, p.stage().unwrap()),
        _ => v.to_string(),
    }
}

fn body(s: &St) -> String {
    let dir = s.dir.display();
    match s.page {
        Page::Welcome => match &s.existing {
            Some(i) => format!(
                "Lime {} is installed in\n{dir}\n\nSetup will upgrade it to {}. Your library, playlists, play counts and settings are kept, and your library database is backed up before anything changes.\n\nClick Next to continue.",
                i.version, s.version
            ),
            None => format!(
                "Setup will install Lime {} for your user account. No administrator rights are needed, and nothing outside the install folder, your Start Menu and Lime's own settings folder is changed.\n\nClick Next to continue.",
                s.version
            ),
        },
        Page::Alpha => "\u{2022}  Lime is early software. Some features are experimental: they may be unfinished, slow, or change between builds.\n\n\
\u{2022}  Your library database is backed up automatically every time setup upgrades Lime (kept in %APPDATA%\\Lime\\backups).\n\n\
\u{2022}  Lime never deletes or rewrites your music files unless you ask it to (tag editing, Organize).\n\n\
\u{2022}  Lime checks for updates once a day; the check sends only your Lime version. Turn it off any time in Help \u{25B8} Automatically Check for Updates."
            .into(),
        Page::Location => match &s.existing {
            Some(_) if !s.cli.force => "Lime is already installed here; the upgrade goes into the same folder.".into(),
            _ => "Lime is installed for your user account only. The default folder needs no administrator rights.\n\nAll-users installs (Program Files) are not available in the alpha.".into(),
        },
        Page::Running => format!(
            "Lime is open ({}). Setup can ask it to close (like clicking its close button, so your library and settings are saved) and then continue.",
            s.running.join(", ")
        ),
        Page::Error => s.error.clone(),
        Page::UConfirm => format!("Lime will be removed from\n{dir}\n\nYour music files are never touched. Shortcuts and the Apps & Features entry are removed too."),
        Page::UDone => {
            if s.error.is_empty() {
                if s.remove_data {
                    "Lime and its settings, library database and caches were removed. Your music files were not touched.".into()
                } else {
                    "Lime was removed. Your library, playlists and settings were kept in %APPDATA%\\Lime. Reinstall Lime any time to pick up where you left off. Your music files were not touched.".into()
                }
            } else {
                s.error.clone()
            }
        }
        Page::Finish => {
            if s.existing.is_some() {
                "Lime was upgraded. Your library and settings were kept.".into()
            } else {
                "Lime was installed. On first start it asks for the folder that holds your music.".into()
            }
        }
        _ => String::new(),
    }
}

unsafe fn button(g: &G, dc: &HDC, s: &St, r: RECT, label: &str, primary: bool, enabled: bool, hot: bool, pressed: bool) {
    let k = s.scale;
    let (x, y, ww, hh) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let rad = hh / 2.0;
    if primary && enabled {
        let (a, b, c, d) = if pressed { (LIME, rgb(0x86, 0xD0, 0x12), LIME_LO, rgb(0x5C, 0x9C, 0x08)) } else if hot { (rgb(0xE0, 0xFF, 0x9A), LIME_HI, LIME, rgb(0x6C, 0xB4, 0x0C)) } else { (LIME_HI, LIME, rgb(0x78, 0xC4, 0x0E), LIME_LO) };
        // Glow under the primary button.
        g.rrect_a(x - 3.0 * k, y - 2.0 * k, ww + 6.0 * k, hh + 5.0 * k, rad + 3.0 * k, Fill::A(gfx::ca(LIME, if hot { 60 } else { 34 })), None);
        g.rrect(x, y, ww, hh, rad, Fill::Stops([(0.0, gfx::argb(a)), (0.48, gfx::argb(b)), (0.52, gfx::argb(c)), (1.0, gfx::argb(d))]), Some(rgb(0x3A, 0x6A, 0x04)));
        g.rrect_a(x + 2.0 * k, y + 1.0 * k, ww - 4.0 * k, hh * 0.46, rad - 1.0, Fill::VA(gfx::wa(110), gfx::wa(20)), None);
        let mut t = r;
        text(*dc, label, &mut t, INK, s.fonts[F_BOLD], DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    } else {
        let (top, bot) = if !enabled { (rgb(0x22, 0x26, 0x24), rgb(0x16, 0x18, 0x17)) } else if pressed { (rgb(0x14, 0x17, 0x16), rgb(0x24, 0x29, 0x27)) } else if hot { (rgb(0x4A, 0x52, 0x4E), rgb(0x1E, 0x22, 0x20)) } else { (rgb(0x3A, 0x41, 0x3D), rgb(0x16, 0x19, 0x18)) };
        let edge = if hot && enabled { rgb(0x6E, 0x9A, 0x3A) } else { rgb(0x46, 0x4E, 0x4A) };
        g.rrect(x, y, ww, hh, rad, Fill::Stops([(0.0, gfx::argb(top)), (0.5, gfx::argb(mix(top, bot, 0.6))), (0.52, gfx::argb(mix(top, bot, 0.8))), (1.0, gfx::argb(bot))]), Some(edge));
        g.rrect_a(x + 2.0 * k, y + 1.0 * k, ww - 4.0 * k, hh * 0.46, rad - 1.0, Fill::VA(gfx::wa(if enabled { 34 } else { 10 }), gfx::wa(4)), None);
        let mut t = r;
        text(*dc, label, &mut t, if enabled { TEXT } else { FAINT }, s.fonts[F_BOLD], DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let c = |s: u32| -> f32 { ((a >> s) & 0xFF) as f32 * (1.0 - t) + ((b >> s) & 0xFF) as f32 * t };
    rgb(c(0) as u8, c(8) as u8, c(16) as u8)
}

unsafe fn check(g: &G, dc: HDC, s: &St, x: i32, y: i32, width: i32, label: &str, note: &str, on: bool, id: Wid, out: &mut Vec<(RECT, Wid, bool)>) -> i32 {
    let k = s.scale;
    let hot = s.hover == Some(id);
    let b = 17.0 * k;
    let (bx, by) = (x as f32, y as f32 + 1.0 * k);
    if on {
        g.rrect(bx, by, b, b, 4.0 * k, Fill::Stops([(0.0, gfx::argb(LIME_HI)), (0.48, gfx::argb(LIME)), (0.52, gfx::argb(rgb(0x78, 0xC4, 0x0E))), (1.0, gfx::argb(LIME_LO))]), Some(rgb(0x3A, 0x6A, 0x04)));
        g.line(bx + 4.0 * k, by + 8.8 * k, bx + 7.4 * k, by + 12.2 * k, 2.2 * k, INK);
        g.line(bx + 7.4 * k, by + 12.2 * k, bx + 13.2 * k, by + 4.8 * k, 2.2 * k, INK);
    } else {
        g.rrect(bx, by, b, b, 4.0 * k, Fill::Vertical(rgb(0x0A, 0x0C, 0x0B), rgb(0x1E, 0x22, 0x20)), Some(if hot { LIME } else { rgb(0x5A, 0x64, 0x5E) }));
    }
    let tx = x + px(s, 28.0);
    let mut r = RECT { left: tx, top: y, right: x + width, bottom: y + px(s, 20.0) };
    text(dc, label, &mut r, if hot { rgb(0xFF, 0xFF, 0xFF) } else { TEXT }, s.fonts[F_NORMAL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    let mut h = px(s, 20.0);
    if !note.is_empty() {
        let nh = text_height(dc, note, x + width - tx, s.fonts[F_SMALL]);
        let mut nr = RECT { left: tx, top: y + px(s, 20.0), right: x + width, bottom: y + px(s, 20.0) + nh };
        text(dc, note, &mut nr, DIM, s.fonts[F_SMALL], DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL);
        h += nh;
    }
    out.push((RECT { left: x, top: y, right: x + width, bottom: y + h }, id, true));
    h
}

unsafe fn progress_bar(g: &G, dc: HDC, s: &St, r: RECT, f: f32, status: &str) {
    let k = s.scale;
    let (x, y, ww, hh) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, px(s, 18.0) as f32);
    g.rrect(x, y, ww, hh, hh / 2.0, Fill::Vertical(rgb(0x03, 0x04, 0x04), rgb(0x16, 0x1A, 0x18)), Some(rgb(0x30, 0x36, 0x33)));
    let fw = (ww - 4.0 * k) * f.clamp(0.0, 1.0);
    if fw > hh * 0.5 {
        g.rrect_a(x + 2.0 * k - 2.0 * k, y - 2.0 * k, fw + 4.0 * k, hh + 4.0 * k, hh / 2.0 + 2.0 * k, Fill::A(gfx::ca(LIME, 30)), None);
        g.rrect(x + 2.0 * k, y + 2.0 * k, fw, hh - 4.0 * k, (hh - 4.0 * k) / 2.0, Fill::Stops([(0.0, gfx::argb(LIME_HI)), (0.48, gfx::argb(LIME)), (0.52, gfx::argb(rgb(0x78, 0xC4, 0x0E))), (1.0, gfx::argb(LIME_LO))]), None);
        g.rrect_a(x + 4.0 * k, y + 3.0 * k, (fw - 4.0 * k).max(1.0), hh * 0.32, hh * 0.2, Fill::VA(gfx::wa(120), gfx::wa(20)), None);
    }
    let mut t = RECT { left: r.left, top: r.top + px(s, 28.0), right: r.right - px(s, 60.0), bottom: r.top + px(s, 48.0) };
    text(dc, status, &mut t, DIM, s.fonts[F_NORMAL], DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
    let mut p = RECT { left: r.right - px(s, 60.0), top: r.top + px(s, 28.0), right: r.right, bottom: r.top + px(s, 48.0) };
    text(dc, &format!("{}%", (f * 100.0).round() as i32), &mut p, LIME, s.fonts[F_BOLD], DT_RIGHT | DT_SINGLELINE);
}

unsafe fn paint(s: &mut St, dc: HDC, cr: RECT) {
    let k = s.scale;
    let g = G::new(dc);
    let (ww, wh) = (cr.right as f32, cr.bottom as f32);
    let mut widgets: Vec<(RECT, Wid, bool)> = Vec::new();
    // Base.
    g.rect(0.0, 0.0, ww, wh, Fill::Solid(BG));
    // Content area: faint lime light pooling at the bottom-right.
    g.rect(SIDE * k, wh * 0.45, ww - SIDE * k, wh * 0.55, Fill::VA(gfx::ca(BG, 0), gfx::ca(rgb(0x12, 0x1C, 0x10), 255)));
    // Sidebar: black glass with a gloss cap.
    let sw = SIDE * k;
    g.rect(0.0, 0.0, sw, wh, Fill::Stops([(0.0, gfx::argb(rgb(0x2A, 0x30, 0x2D))), (0.36, gfx::argb(rgb(0x14, 0x17, 0x16))), (0.37, gfx::argb(rgb(0x09, 0x0B, 0x0A))), (1.0, gfx::argb(rgb(0x04, 0x05, 0x05)))]));
    g.rect(0.0, 0.0, sw, wh * 0.36, Fill::VA(gfx::wa(26), gfx::wa(6)));
    g.ellipse_a(-sw * 0.4, wh * 0.72, sw * 1.8, wh * 0.6, Fill::Glow(gfx::ca(LIME, 46), gfx::ca(LIME, 0), 0.0), None);
    g.line(sw - 0.5, 0.0, sw - 0.5, wh, 1.0, rgb(0x2C, 0x34, 0x30));
    g.line(sw + 0.5, 0.0, sw + 0.5, wh, 1.0, rgb(0x03, 0x04, 0x04));
    // Icon with a soft lime halo, wordmark, version.
    let isz = 64.0 * k;
    let ix = (sw - isz) / 2.0;
    let iy = 44.0 * k;
    g.ellipse_a(ix - 14.0 * k, iy - 10.0 * k, isz + 28.0 * k, isz + 28.0 * k, Fill::Glow(gfx::ca(LIME, 70), gfx::ca(LIME, 0), 0.2), None);
    drop(g);
    DrawIconEx(dc, ix as i32, iy as i32, s.icon, isz as i32, isz as i32, 0, null_mut(), DI_NORMAL);
    let mut r = RECT { left: 0, top: (iy + isz + 8.0 * k) as i32, right: sw as i32, bottom: (iy + isz + 40.0 * k) as i32 };
    text(dc, "Lime", &mut r, rgb(0xFF, 0xFF, 0xFF), s.fonts[F_HUGE], DT_CENTER | DT_SINGLELINE | DT_VCENTER);
    let g = G::new(dc);
    // "alpha" pill.
    let stage = lime_update::version::Version::parse(&s.version).ok().and_then(|v| v.stage().map(String::from)).unwrap_or_default();
    let mut vr = RECT { left: 0, top: r.bottom + px(s, 4.0), right: sw as i32, bottom: r.bottom + px(s, 22.0) };
    if !stage.is_empty() {
        let pw = px(s, 52.0);
        let pr = RECT { left: (sw as i32 - pw) / 2, top: vr.top, right: (sw as i32 + pw) / 2, bottom: vr.bottom };
        g.rrect(pr.left as f32, pr.top as f32, pw as f32, (pr.bottom - pr.top) as f32, 9.0 * k, Fill::Vertical(LIME_HI, LIME_LO), None);
        let mut t = pr;
        text(dc, &stage.to_uppercase(), &mut t, INK, s.fonts[F_SMALL], DT_CENTER | DT_SINGLELINE | DT_VCENTER);
        vr.top += px(s, 22.0);
        vr.bottom += px(s, 22.0);
    }
    text(dc, &s.version, &mut vr, DIM, s.fonts[F_SMALL], DT_CENTER | DT_SINGLELINE | DT_VCENTER);
    // Steps.
    let mut y = vr.bottom + px(s, 26.0);
    let st = steps(s);
    let cur = st.iter().position(|x| x.1).unwrap_or(0);
    for (i, (name, active)) in st.iter().enumerate() {
        let cx = px(s, 30.0) as f32;
        let cy = y as f32 + 9.0 * k;
        if *active {
            g.ellipse_a(cx - 9.0 * k, cy - 9.0 * k, 18.0 * k, 18.0 * k, Fill::Glow(gfx::ca(LIME, 150), gfx::ca(LIME, 0), 0.2), None);
            g.ellipse(cx - 4.5 * k, cy - 4.5 * k, 9.0 * k, 9.0 * k, Fill::Vertical(LIME_HI, LIME), None);
        } else if i < cur {
            g.ellipse(cx - 4.0 * k, cy - 4.0 * k, 8.0 * k, 8.0 * k, Fill::Solid(TEAL), None);
        } else {
            g.ring(cx - 4.0 * k, cy - 4.0 * k, 8.0 * k, 8.0 * k, 1.2 * k, FAINT);
        }
        let mut tr = RECT { left: px(s, 46.0), top: y, right: sw as i32 - px(s, 8.0), bottom: y + px(s, 18.0) };
        text(dc, name, &mut tr, if *active { rgb(0xFF, 0xFF, 0xFF) } else if i < cur { rgb(0xB8, 0xC8, 0xBE) } else { FAINT }, if *active { s.fonts[F_BOLD] } else { s.fonts[F_NORMAL] }, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        y += px(s, 26.0);
    }

    // Title bar: caption + minimize / close.
    let mut cap = RECT { left: sw as i32 + px(s, 14.0), top: 0, right: cr.right - px(s, 80.0), bottom: px(s, TITLE) };
    let cap_text = if s.uninstall { "Uninstall Lime".to_string() } else { format!("Lime {} Setup", s.version) };
    text(dc, &cap_text, &mut cap, DIM, s.fonts[F_SMALL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    let bw = px(s, 40.0);
    for (i, id) in [Wid::Close, Wid::Min].into_iter().enumerate() {
        let rr = RECT { left: cr.right - bw * (i as i32 + 1), top: 0, right: cr.right - bw * i as i32, bottom: px(s, TITLE) };
        let hot = s.hover == Some(id);
        if hot {
            g.rect(rr.left as f32, 0.0, bw as f32, px(s, TITLE) as f32, Fill::Solid(if id == Wid::Close { rgb(0xC4, 0x2B, 0x1C) } else { rgb(0x2A, 0x30, 0x2D) }));
        }
        let (mx, my) = ((rr.left + rr.right) as f32 / 2.0, (rr.top + rr.bottom) as f32 / 2.0);
        let c = if hot { rgb(0xFF, 0xFF, 0xFF) } else { DIM };
        if id == Wid::Close {
            g.line(mx - 5.0 * k, my - 5.0 * k, mx + 5.0 * k, my + 5.0 * k, 1.3 * k, c);
            g.line(mx + 5.0 * k, my - 5.0 * k, mx - 5.0 * k, my + 5.0 * k, 1.3 * k, c);
        } else {
            g.line(mx - 5.0 * k, my, mx + 5.0 * k, my, 1.3 * k, c);
        }
        widgets.push((rr, id, true));
    }

    // Page heading.
    let c = content_rect(s);
    let (title, sub) = page_title(s);
    let mut tr = RECT { left: c.left, top: c.top, right: c.right, bottom: c.top + px(s, 30.0) };
    text(dc, &title, &mut tr, rgb(0xFF, 0xFF, 0xFF), s.fonts[F_BIG], DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    let mut sr = RECT { left: c.left, top: c.top + px(s, 32.0), right: c.right, bottom: c.top + px(s, 50.0) };
    text(dc, &sub, &mut sr, LIME, s.fonts[F_NORMAL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    g.line(c.left as f32, c.top as f32 + 58.0 * k, c.right as f32, c.top as f32 + 58.0 * k, 1.0, rgb(0x24, 0x2A, 0x27));

    // Page body.
    let top = c.top + px(s, 70.0);
    let b = body(s);
    if !b.is_empty() && !matches!(s.page, Page::Location) {
        let color = if matches!(s.page, Page::Error) || (s.page == Page::UDone && !s.error.is_empty()) { WARN } else { rgb(0xD2, 0xDA, 0xD4) };
        let mut br = RECT { left: c.left, top, right: c.right, bottom: c.bottom };
        text(dc, &b, &mut br, color, s.fonts[F_NORMAL], DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL);
    }
    let cw = c.right - c.left;
    match s.page {
        Page::License => {
            let er = RECT { left: c.left, top, right: c.right, bottom: c.bottom - px(s, 32.0) };
            g.rrect(er.left as f32, er.top as f32, (er.right - er.left) as f32, (er.bottom - er.top) as f32, 6.0 * k, Fill::Solid(PANEL), Some(rgb(0x34, 0x3C, 0x38)));
            let mut nr = RECT { left: c.left, top: c.bottom - px(s, 24.0), right: c.right, bottom: c.bottom };
            text(dc, "Click \u{201C}I Agree\u{201D} to accept the license and continue.", &mut nr, DIM, s.fonts[F_SMALL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        }
        Page::Location => {
            let mut lr = RECT { left: c.left, top, right: c.right, bottom: top + px(s, 20.0) };
            text(dc, "Install Lime in this folder:", &mut lr, TEXT, s.fonts[F_NORMAL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
            let ptop = c.top + px(s, 100.0);
            g.rrect(c.left as f32, ptop as f32, (cw - px(s, 114.0)) as f32, 32.0 * k, 6.0 * k, Fill::Solid(PANEL), Some(rgb(0x34, 0x3C, 0x38)));
            let br = RECT { left: c.right - px(s, 100.0), top: ptop + px(s, 1.0), right: c.right, bottom: ptop + px(s, 31.0) };
            let editable = s.existing.is_none() || s.cli.force;
            button(&g, &dc, s, br, "Browse\u{2026}", false, editable, s.hover == Some(Wid::Browse), s.down == Some(Wid::Browse));
            widgets.push((br, Wid::Browse, editable));
            let note = body(s);
            let mut nr = RECT { left: c.left, top: ptop + px(s, 48.0), right: c.right, bottom: c.bottom };
            text(dc, &note, &mut nr, DIM, s.fonts[F_NORMAL], DT_LEFT | DT_WORDBREAK);
            let free = disk_free(&s.dir);
            let need = s.payload.as_ref().map(|p| p.total_size()).unwrap_or(0);
            let mut fr = RECT { left: c.left, top: c.bottom - px(s, 20.0), right: c.right, bottom: c.bottom };
            let line = match free {
                Some(f) => format!("Space required: {:.1} MB     Space available: {:.1} GB", need as f64 / 1048576.0, f as f64 / 1073741824.0),
                None => format!("Space required: {:.1} MB", need as f64 / 1048576.0),
            };
            text(dc, &line, &mut fr, FAINT, s.fonts[F_SMALL], DT_LEFT | DT_SINGLELINE);
        }
        Page::Options => {
            let mut y = top;
            let o = s.options.clone();
            y += check(&g, dc, s, c.left, y, cw, "Add Lime to the Start Menu", "", o.start_menu, Wid::Check(CK_START), &mut widgets) + px(s, 12.0);
            y += check(&g, dc, s, c.left, y, cw, "Put a shortcut on the desktop", "", o.desktop, Wid::Check(CK_DESKTOP), &mut widgets) + px(s, 12.0);
            check(&g, dc, s, c.left, y, cw, "Open audio files with Lime", "Adds Lime to \u{201C}Open with\u{201D} for FLAC, MP3, AAC/M4A, Ogg, Opus, WAV, AIFF, WavPack and APE files, cue sheets and playlists, with Lime's file icons, and lists Lime in Windows Default apps. Your current default player stays the default.", o.assoc, Wid::Check(CK_ASSOC), &mut widgets);
            let mut nr = RECT { left: c.left, top: c.bottom - px(s, 34.0), right: c.right, bottom: c.bottom };
            text(dc, &format!("Installing to {}", s.dir.display()), &mut nr, FAINT, s.fonts[F_SMALL], DT_LEFT | DT_WORDBREAK | DT_PATH_ELLIPSIS);
        }
        Page::Progress | Page::UProgress => {
            let (f, status) = s.shared.lock().map(|x| (x.progress, x.status.clone())).unwrap_or_default();
            let pr = RECT { left: c.left, top: top + px(s, 20.0), right: c.right, bottom: top + px(s, 70.0) };
            progress_bar(&g, dc, s, pr, f, &status);
        }
        Page::Finish => {
            let bh = text_height(dc, &b, cw, s.fonts[F_NORMAL]);
            let mut y = top + bh + px(s, 22.0);
            y += check(&g, dc, s, c.left, y, cw, "Launch Lime now", "", s.launch, Wid::Check(CK_LAUNCH), &mut widgets);
            if s.options.assoc {
                y += px(s, 22.0);
                let note = "Lime is now listed for audio files, cue sheets and playlists. To make it the player that opens them on double click, choose Lime in Windows Settings.";
                let nh = text_height(dc, note, cw, s.fonts[F_SMALL]);
                let mut nr = RECT { left: c.left, top: y, right: c.right, bottom: y + nh };
                text(dc, note, &mut nr, DIM, s.fonts[F_SMALL], DT_LEFT | DT_WORDBREAK);
                y += nh + px(s, 10.0);
                let br = RECT { left: c.left, top: y, right: c.left + px(s, 190.0), bottom: y + px(s, 30.0) };
                button(&g, &dc, s, br, "Choose Default Apps\u{2026}", false, true, s.hover == Some(Wid::DefaultApps), s.down == Some(Wid::DefaultApps));
                widgets.push((br, Wid::DefaultApps, true));
            }
        }
        Page::UConfirm => {
            let bh = text_height(dc, &b, cw, s.fonts[F_NORMAL]);
            let [roam, local] = crate::env::data_dirs();
            let note = format!("Your library database, playlists, play counts and settings ({}) and caches ({}). Default: keep them.", roam.display(), local.display());
            check(&g, dc, s, c.left, top + bh + px(s, 22.0), cw, "Also remove my Lime library, settings and caches", &note, s.remove_data, Wid::Check(CK_DATA), &mut widgets);
        }
        _ => {}
    }

    // Footer.
    let fy = cr.bottom - px(s, FOOT);
    g.line(sw, fy as f32, ww, fy as f32, 1.0, rgb(0x22, 0x28, 0x25));
    g.line(sw, fy as f32 + 1.0, ww, fy as f32 + 1.0, 1.0, rgb(0x04, 0x05, 0x05));
    let (bw, bh) = (px(s, 104.0), px(s, 30.0));
    let by = fy + (px(s, FOOT) - bh) / 2;
    let upgrade = s.existing.is_some();
    // (id, label, primary, enabled)
    let buttons: Vec<(Wid, String, bool, bool)> = match s.page {
        Page::Welcome => vec![(Wid::Next, "Next".into(), true, true), (Wid::Cancel, "Cancel".into(), false, true)],
        Page::Alpha | Page::Location => vec![(Wid::Back, "Back".into(), false, true), (Wid::Next, "Next".into(), true, true), (Wid::Cancel, "Cancel".into(), false, true)],
        Page::License => vec![(Wid::Back, "Back".into(), false, true), (Wid::Next, "I Agree".into(), true, true), (Wid::Cancel, "Cancel".into(), false, true)],
        Page::Options => vec![(Wid::Back, "Back".into(), false, true), (Wid::Next, if upgrade { "Upgrade".into() } else { "Install".into() }, true, true), (Wid::Cancel, "Cancel".into(), false, true)],
        Page::Running => vec![(Wid::Back, "Back".into(), false, true), (Wid::Next, "Close Lime".into(), true, true), (Wid::Cancel, "Cancel".into(), false, true)],
        Page::Progress | Page::UProgress => vec![(Wid::Cancel, "Cancel".into(), false, false)],
        Page::Finish => vec![(Wid::Next, "Finish".into(), true, true)],
        Page::Error | Page::UDone => vec![(Wid::Next, "Close".into(), true, true)],
        Page::UConfirm => vec![(Wid::Next, "Uninstall".into(), true, true), (Wid::Cancel, "Cancel".into(), false, true)],
    };
    let mut x = cr.right - px(s, PAD);
    for (id, label, primary, enabled) in buttons.iter().rev() {
        let gap = if *id == Wid::Cancel { px(s, 16.0) } else { px(s, 8.0) };
        let r = RECT { left: x - bw, top: by, right: x, bottom: by + bh };
        button(&g, &dc, s, r, label, *primary, *enabled, s.hover == Some(*id), s.down == Some(*id));
        widgets.push((r, *id, *enabled));
        x = r.left - gap;
    }
    if !s.uninstall && matches!(s.page, Page::Welcome | Page::Alpha | Page::License | Page::Location | Page::Options) {
        let mut lr = RECT { left: sw as i32 + px(s, PAD), top: fy, right: x, bottom: cr.bottom };
        text(dc, if env::is_test() { "TEST MODE" } else { "Per-user install \u{2022} no admin" }, &mut lr, if env::is_test() { WARN } else { FAINT }, s.fonts[F_SMALL], DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    }
    drop(g);
    s.widgets = widgets;
}

fn disk_free(dir: &std::path::Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut d = dir.to_path_buf();
    while !d.exists() {
        if !d.pop() {
            return None;
        }
    }
    let p = sys::wp(&d);
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(p.as_ptr(), &mut free, null_mut(), null_mut()) };
    (ok != 0).then_some(free)
}

unsafe fn on_paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut r: RECT = zeroed();
    GetClientRect(hwnd, &mut r);
    let (cw, ch) = (r.right.max(1), r.bottom.max(1));
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, cw, ch);
    let old = SelectObject(mem, bmp as HGDIOBJ);
    with(|s| paint(s, mem, r));
    BitBlt(dc, 0, 0, cw, ch, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp as HGDIOBJ);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

fn hit(x: i32, y: i32) -> Option<Wid> {
    with(|s| s.widgets.iter().find(|(r, _, en)| *en && x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|w| w.1)).flatten()
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            on_paint(hwnd);
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT { x: xy(lp).0, y: xy(lp).1 };
            ScreenToClient(hwnd, &mut pt);
            if hit(pt.x, pt.y).is_some() {
                return HTCLIENT as LRESULT;
            }
            let (title, side) = with(|s| (px(s, TITLE), px(s, SIDE))).unwrap_or((30, 180));
            if pt.y < title || pt.x < side {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let h = hit(x, y);
            let changed = with(|s| std::mem::replace(&mut s.hover, h) != h).unwrap_or(false);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            with(|s| {
                s.hover = None;
                s.down = None;
            });
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            with(|s| s.down = None);
            if let Some(h) = hit(x, y) {
                with(|s| s.down = Some(h));
                SetCapture(hwnd);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let (x, y) = xy(lp);
            let down = with(|s| s.down.take()).flatten();
            InvalidateRect(hwnd, null(), 0);
            if let Some(d) = down {
                if hit(x, y) == Some(d) {
                    click(d);
                }
            }
            0
        }
        WM_SETCURSOR => {
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            ScreenToClient(hwnd, &mut pt);
            if (lp & 0xFFFF) as u32 == HTCLIENT && hit(pt.x, pt.y).is_some() {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            SetTextColor(wp as HDC, rgb(0xD8, 0xE0, 0xDA));
            SetBkColor(wp as HDC, PANEL);
            with(|s| s.edit_brush).unwrap_or(null_mut()) as LRESULT
        }
        WM_PROGRESS => {
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_DONE => {
            on_done();
            0
        }
        0x02E0 /* WM_DPICHANGED */ => {
            let dpi = (wp & 0xFFFF) as f32;
            let r = &*(lp as *const RECT);
            with(|s| {
                s.scale = dpi / 96.0;
                s.fonts = make_fonts(s.scale);
                for h in [s.license, s.path] {
                    SendMessageW(h, WM_SETFONT, s.fonts[F_NORMAL] as WPARAM, 1);
                }
                let hinst = GetModuleHandleW(null());
                s.icon = LoadImageW(hinst, 1 as _, IMAGE_ICON, (64.0 * s.scale) as i32, (64.0 * s.scale) as i32, 0) as HICON;
            });
            SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(|s| layout_edits(s));
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_CLOSE => {
            click(Wid::Close);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
