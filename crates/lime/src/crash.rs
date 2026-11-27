//! crash: fatal crash reports.
//!
//! [`install`] (first thing in `main`) sets a panic hook and an unhandled
//! exception filter. A panic on the main (UI) thread, or an unhandled SEH
//! exception on any thread, writes a plain-text report to
//! `%LOCALAPPDATA%\Lime\crashes\crash-<UTC stamp>-<pid>.txt` and shows a
//! small task dialog (Copy report / Open folder / Report on GitHub /
//! Close). Panics on other threads are not fatal (decoder workers catch
//! them with `catch_unwind`), so they only go through the previous hook.
//!
//! The whole report is scrubbed with the About box's [`scrub`]: no user
//! names, computer names or absolute paths (source paths are shortened to
//! `crates/...` / `registry/...` first so they stay readable).
//!
//! [`offer_previous`] (startup) shows the dialog once for a report that was
//! never shown (for example when the process died before the dialog
//! could open). Shown reports are listed in `acknowledged.txt` next to
//! them; only the newest [`KEEP`] reports are kept.
//!
//! Debug: `--debug-crash` panics on the main thread, `--debug-crash=seh`
//! raises an access violation (see `cli.rs`; not in the help text).

use crate::about::info::scrub;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Reports kept in the crashes folder (older ones are deleted).
pub const KEEP: usize = 20;
/// Names of reports already shown to the user, one per line.
const ACK_FILE: &str = "acknowledged.txt";
/// Log lines taken from each of the most recent log files.
const LOG_LINES: usize = 15;
const LOG_FILES: usize = 3;

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);
/// Set once a fatal crash was reported, so a follow-up panic (e.g. "panic
/// in a function that cannot unwind") or exception doesn't report twice.
static REPORTED: AtomicBool = AtomicBool::new(false);

/// `%LOCALAPPDATA%\Lime\crashes`.
pub fn crash_dir() -> Option<PathBuf> {
    lime_db::paths::local_dir().map(|d| d.join("crashes"))
}

/// What went wrong (filled by the panic hook or the exception filter).
#[derive(Debug, Clone, Default)]
pub struct Crash {
    /// "Panic" / "Unhandled exception".
    pub kind: String,
    pub message: String,
    /// "crates/lime/src/win.rs:120:9" or "Lime.exe+0x1a2b3c".
    pub location: String,
    pub thread: String,
    /// "0xC0000005 (access violation, write at 0x10)".
    pub exception: Option<String>,
    pub backtrace: String,
}

/// The report text (CRLF lines), scrubbed of `secrets` and paths.
pub fn build_report(c: &Crash, time: &str, os: &str, logs: &str, secrets: &[String]) -> String {
    let stage = lime_update::stage();
    let mut s = String::new();
    s.push_str("Lime crash report\n");
    s.push_str(&format!("Version: Lime {} ({} build)\n", lime_update::VERSION, if stage.is_empty() { "release" } else { &stage }));
    s.push_str(&format!("Build: {} {}\n", lime_update::BUILD_DATE, crate::about::info::build_id()));
    s.push_str(&format!("Time: {time}\n"));
    s.push_str(&format!("OS: {os}\n"));
    s.push_str(&format!("Kind: {}\n", c.kind));
    s.push_str(&format!("Thread: {}\n", c.thread));
    if let Some(e) = &c.exception {
        s.push_str(&format!("Exception: {e}\n"));
    }
    s.push_str(&format!("Message: {}\n", c.message));
    s.push_str(&format!("Location: {}\n", c.location));
    s.push_str("\nBacktrace:\n");
    s.push_str(if c.backtrace.trim().is_empty() { "(not available)" } else { c.backtrace.trim_end() });
    s.push_str("\n\nRecent log lines:\n");
    s.push_str(if logs.trim().is_empty() { "(none)" } else { logs.trim_end() });
    s.push('\n');
    scrub_report(&s, secrets)
}

/// [`scrub`] every line (keeping its indentation), after shortening source
/// paths so backtraces stay useful.
pub fn scrub_report(s: &str, secrets: &[String]) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.lines() {
        let body = line.trim_start();
        let indent = &line[..line.len() - body.len()];
        let short: Vec<String> = body.split(' ').map(shorten_path).collect();
        out.push_str(indent);
        out.push_str(&scrub(&short.join(" "), secrets));
        out.push_str("\r\n");
    }
    out
}

/// `...\.cargo\registry\src\<index>\foo-1.0\src\lib.rs` → `registry/foo-1.0/src/lib.rs`,
/// `...\crates\lime\src\win.rs:12:5` → `crates/lime/src/win.rs:12:5`. Anything else unchanged.
fn shorten_path(t: &str) -> String {
    let low = t.to_ascii_lowercase().replace('/', "\\");
    if let Some(i) = low.find("\\registry\\src\\") {
        let rest = &t[i + "\\registry\\src\\".len()..];
        if let Some(j) = rest.find(['\\', '/']) {
            return format!("registry/{}", rest[j + 1..].replace('\\', "/"));
        }
    }
    if low.contains("\\rustc\\") {
        if let Some(i) = low.find("\\library\\") {
            return format!("rust/{}", t[i + 1..].replace('\\', "/"));
        }
    }
    let at = if low.starts_with("crates\\") { Some(0) } else { low.find("\\crates\\").map(|i| i + 1) };
    match at {
        Some(i) => t[i..].replace('\\', "/"),
        None => t.to_string(),
    }
}

/// The last `per_file` lines of the `files` most recently written `*.log`
/// files in `dir` (only the tail of a big file is read).
pub fn tail_logs(dir: &Path, files: usize, per_file: usize) -> String {
    let Ok(rd) = std::fs::read_dir(dir) else { return String::new() };
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = String::new();
    for (_, p) in logs.into_iter().take(files) {
        let Ok(mut f) = std::fs::File::open(&p) else { continue };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(16 * 1024)));
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let lines: Vec<&str> = text.lines().collect();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        out.push_str(&format!("[{name}]\n"));
        for l in &lines[lines.len().saturating_sub(per_file)..] {
            out.push_str("  ");
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// "20261126-213045" (UTC).
pub fn stamp(secs: u64) -> String {
    let (y, m, d) = lime_update::civil(secs);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

/// Write `text` as `crash-<stamp>-<pid>.txt` in `dir`, then drop old reports.
pub fn write_report(dir: &Path, text: &str, stamp: &str, pid: u32) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let p = dir.join(format!("crash-{stamp}-{pid}.txt"));
    std::fs::write(&p, text)?;
    rotate(dir, KEEP);
    Ok(p)
}

/// Report file names in `dir`, oldest first (the stamp sorts by time).
pub fn reports(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("crash-") && n.ends_with(".txt"))
        .collect();
    v.sort();
    v
}

/// Keep the newest `keep` reports; also forget acknowledgements of
/// deleted ones.
pub fn rotate(dir: &Path, keep: usize) {
    let all = reports(dir);
    let n = all.len().saturating_sub(keep);
    for name in &all[..n] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let live: HashSet<&String> = all[n..].iter().collect();
    let acked = acknowledged(dir);
    if acked.iter().any(|a| !live.contains(a)) {
        let mut kept: Vec<&String> = acked.iter().filter(|a| live.contains(a)).collect();
        kept.sort();
        let _ = std::fs::write(dir.join(ACK_FILE), kept.iter().map(|s| format!("{s}\n")).collect::<String>());
    }
}

fn acknowledged(dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(dir.join(ACK_FILE)).map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

/// Reports never shown to the user, oldest first.
pub fn unacknowledged(dir: &Path) -> Vec<String> {
    let acked = acknowledged(dir);
    reports(dir).into_iter().filter(|n| !acked.contains(n)).collect()
}

/// Mark reports as shown.
pub fn acknowledge(dir: &Path, names: &[String]) -> std::io::Result<()> {
    let mut acked = acknowledged(dir);
    acked.extend(names.iter().cloned());
    let mut v: Vec<String> = acked.into_iter().collect();
    v.sort();
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(ACK_FILE), v.iter().map(|s| format!("{s}\n")).collect::<String>())
}

/// The new-issue URL with a short title and body, or None unless it is a
/// real https link.
pub fn issue_url() -> Option<String> {
    use crate::about::url_encode;
    if lime_update::links::is_placeholder() {
        return None;
    }
    let title = format!("Crash: Lime {}", lime_update::VERSION);
    let body = "Lime closed unexpectedly.\n\nThe crash report was copied to the clipboard. Please paste it below.\n\n**What were you doing when it happened?**\n\n\n**Crash report**\n\n";
    let u = format!("{}?title={}&body={}", lime_update::links::NEW_ISSUE_URL, url_encode(&title), url_encode(body));
    lime_update::links::is_safe_https(&u).then_some(u)
}

/// "0xC0000005 (access violation, write at 0x10)".
pub fn describe_exception(code: u32, info: &[usize]) -> String {
    let name = match code {
        0xC000_0005 => "access violation",
        0xC000_0006 => "in-page error",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer divide by zero",
        0xC000_0095 => "integer overflow",
        0xC000_00FD => "stack overflow",
        0xC000_0409 => "stack buffer overrun",
        0xC000_0374 => "heap corruption",
        0x8000_0003 => "breakpoint",
        0xE06D_7363 => "C++ exception",
        _ => "",
    };
    let mut s = format!("0x{code:08X}");
    if !name.is_empty() {
        s.push_str(&format!(" ({name}"));
        if code == 0xC000_0005 && info.len() >= 2 {
            let op = match info[0] {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "access",
            };
            s.push_str(&format!(", {op} at 0x{:X}", info[1]));
        }
        s.push(')');
    }
    s
}

fn thread_label() -> String {
    let t = std::thread::current();
    let name = t.name().unwrap_or("unnamed").to_string();
    if is_main_thread() && name != "main" {
        format!("{name} (main)")
    } else {
        name
    }
}

// ------------------------------------------------------------- runtime ---

#[cfg(windows)]
pub use sys::{debug_crash, install, offer_previous};

#[cfg(windows)]
fn is_main_thread() -> bool {
    let id = MAIN_THREAD.load(Ordering::SeqCst);
    id != 0 && id == unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn is_main_thread() -> bool {
    false
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
    use windows_sys::Win32::UI::Controls::{TASKDIALOGCONFIG, TASKDIALOG_BUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Hook panics and unhandled exceptions. Call first thing on the main thread.
    pub fn install() {
        MAIN_THREAD.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Ordering::SeqCst);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            prev(info);
            if !is_main_thread() || REPORTED.swap(true, Ordering::SeqCst) {
                return;
            }
            let p = info.payload();
            let message = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "(no message)".into());
            let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
            fatal(Crash {
                kind: "Panic".into(),
                message,
                location,
                thread: thread_label(),
                exception: None,
                backtrace: std::backtrace::Backtrace::force_capture().to_string(),
            });
        }));
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }

    unsafe extern "system" fn filter(ep: *const EXCEPTION_POINTERS) -> i32 {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
        if REPORTED.swap(true, Ordering::SeqCst) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let rec = if ep.is_null() { null_mut() } else { (*ep).ExceptionRecord };
        let (exception, location) = if rec.is_null() {
            (None, String::new())
        } else {
            let r = &*rec;
            let n = (r.NumberParameters as usize).min(r.ExceptionInformation.len());
            (Some(describe_exception(r.ExceptionCode as u32, &r.ExceptionInformation[..n])), module_offset(r.ExceptionAddress as usize))
        };
        fatal(Crash {
            kind: "Unhandled exception".into(),
            message: "The process raised an exception that nothing handled.".into(),
            location,
            thread: thread_label(),
            exception,
            backtrace: std::backtrace::Backtrace::force_capture().to_string(),
        });
        EXCEPTION_EXECUTE_HANDLER
    }

    /// "Lime.exe+0x1a2b3c" (module file name only).
    fn module_offset(addr: usize) -> String {
        use windows_sys::Win32::System::LibraryLoader::*;
        let mut m: HMODULE = null_mut();
        let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as *const u16, &mut m) };
        if ok == 0 || m.is_null() {
            return format!("0x{addr:X}");
        }
        let mut buf = [0u16; 260];
        let n = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let full = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let name = full.rsplit(['\\', '/']).next().unwrap_or("module");
        format!("{name}+0x{:X}", addr.wrapping_sub(m as usize))
    }

    /// Write the report and show the dialog (on a helper thread, so the
    /// crashed thread's windows don't get messages while it waits).
    fn fatal(c: Crash) {
        let secrets = crate::about::info::secrets();
        let logs = lime_db::paths::local_dir().map(|d| tail_logs(&d.join("logs"), LOG_FILES, LOG_LINES)).unwrap_or_default();
        let text = build_report(&c, &lime_update::now_utc(), &crate::about::info::probe::os(), &logs, &secrets);
        let dir = crash_dir();
        let saved = dir.as_deref().and_then(|d| write_report(d, &text, &stamp(lime_update::unix_now()), std::process::id()).ok());
        let show = {
            let text = text.clone();
            let dir = dir.clone();
            let ok = saved.is_some();
            move || dialog(Moment::Now, &text, dir.as_deref(), ok)
        };
        let shown = match std::thread::Builder::new().name("crash-dialog".into()).spawn(show.clone()) {
            Ok(h) => h.join().unwrap_or(false),
            Err(_) => show(),
        };
        if let (true, Some(d), Some(p)) = (shown, dir.as_deref(), saved.as_ref()) {
            if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
                let _ = acknowledge(d, &[n.to_string()]);
            }
        }
    }

    /// At startup: show the newest report that was never shown, once.
    pub fn offer_previous() {
        let Some(dir) = crash_dir() else { return };
        rotate(&dir, KEEP);
        let pending = unacknowledged(&dir);
        let Some(last) = pending.last() else { return };
        // Mark first, so a crash in the dialog can't bring it back forever.
        let _ = acknowledge(&dir, &pending);
        if let Ok(text) = std::fs::read_to_string(dir.join(last)) {
            dialog(Moment::LastTime, &text, Some(&dir), true);
        }
    }

    /// `--debug-crash` / `--debug-crash=seh`.
    pub fn debug_crash(kind: &str) -> ! {
        if kind == "seh" {
            // Unmapped, aligned, non-null: a plain access violation.
            unsafe { std::ptr::write_volatile(0x10 as *mut u32, 1) };
        }
        panic!("Test crash requested with --debug-crash");
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Moment {
        Now,
        LastTime,
    }

    const ID_COPY: i32 = 100;
    const ID_FOLDER: i32 = 101;
    const ID_GITHUB: i32 = 102;
    const ID_CLOSE: i32 = 103;

    struct Ctx {
        text: String,
        dir: Option<PathBuf>,
        url: Option<String>,
    }

    type TaskDialogIndirectFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> i32;

    /// Resolved at run time: only the Common Controls 6 comctl32 (the
    /// exe's manifest) has it; a missing export must not stop the exe from
    /// loading.
    fn task_dialog_indirect() -> Option<TaskDialogIndirectFn> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let lib = unsafe { LoadLibraryW(w("comctl32.dll").as_ptr()) };
        if lib.is_null() {
            return None;
        }
        let f = unsafe { GetProcAddress(lib, c"TaskDialogIndirect".as_ptr() as *const u8) }?;
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirectFn>(f) })
    }

    /// Show the crash dialog; true once the user saw it.
    fn dialog(when: Moment, text: &str, dir: Option<&Path>, saved: bool) -> bool {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        let title = w("Lime");
        let main = w(match when {
            Moment::Now => "Lime ran into a problem and closed.",
            Moment::LastTime => "Lime closed unexpectedly last time.",
        });
        let content = w(if saved { "A report was saved." } else { "The report could not be saved, but you can copy it." });
        let ctx = Ctx { text: text.to_string(), dir: dir.map(Path::to_path_buf), url: issue_url() };
        let Some(tdi) = task_dialog_indirect() else {
            let t = w(&format!("{}\n\n{}\n\nCopy the report to the clipboard?", String::from_utf16_lossy(&main[..main.len() - 1]), String::from_utf16_lossy(&content[..content.len() - 1])));
            if unsafe { MessageBoxW(null_mut(), t.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONERROR | MB_SETFOREGROUND) } == IDYES {
                copy_text(null_mut(), &ctx.text);
            }
            return true;
        };
        let labels = [w("Copy report"), w("Open folder"), w("Report on GitHub"), w("Close")];
        let mut buttons = vec![TASKDIALOG_BUTTON { nButtonID: ID_COPY, pszButtonText: labels[0].as_ptr() }];
        if saved && ctx.dir.is_some() {
            buttons.push(TASKDIALOG_BUTTON { nButtonID: ID_FOLDER, pszButtonText: labels[1].as_ptr() });
        }
        if ctx.url.is_some() {
            buttons.push(TASKDIALOG_BUTTON { nButtonID: ID_GITHUB, pszButtonText: labels[2].as_ptr() });
        }
        buttons.push(TASKDIALOG_BUTTON { nButtonID: ID_CLOSE, pszButtonText: labels[3].as_ptr() });
        let mut cfg: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
        cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
        cfg.dwFlags = 0x0008 /* TDF_ALLOW_DIALOG_CANCELLATION */;
        cfg.pszWindowTitle = title.as_ptr();
        cfg.Anonymous1.pszMainIcon = 0xFFFE as *const u16; // TD_ERROR_ICON
        cfg.pszMainInstruction = main.as_ptr();
        cfg.pszContent = content.as_ptr();
        cfg.cButtons = buttons.len() as u32;
        cfg.pButtons = buttons.as_ptr();
        cfg.nDefaultButton = ID_CLOSE;
        cfg.pfCallback = Some(callback);
        cfg.lpCallbackData = &ctx as *const Ctx as isize;
        let hr = unsafe { tdi(&cfg, null_mut(), null_mut(), null_mut()) };
        hr >= 0
    }

    unsafe extern "system" fn callback(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM, data: isize) -> i32 {
        const TDN_CREATED: u32 = 0;
        const TDN_BUTTON_CLICKED: u32 = 2;
        const TDM_SET_ELEMENT_TEXT: u32 = WM_USER + 108;
        const TDE_CONTENT: usize = 0;
        const S_FALSE: i32 = 1;
        if msg == TDN_CREATED {
            SetForegroundWindow(hwnd);
        }
        if msg != TDN_BUTTON_CLICKED || data == 0 {
            return 0;
        }
        let ctx = &*(data as *const Ctx);
        let note = |s: &str| {
            let t = w(s);
            SendMessageW(hwnd, TDM_SET_ELEMENT_TEXT, TDE_CONTENT, t.as_ptr() as LPARAM);
        };
        match wparam as i32 {
            ID_COPY => {
                note(if copy_text(hwnd, &ctx.text) { "The report was copied to the clipboard." } else { "Could not copy the report to the clipboard." });
                S_FALSE
            }
            ID_FOLDER => {
                if let Some(d) = &ctx.dir {
                    use std::os::windows::ffi::OsStrExt;
                    let p: Vec<u16> = d.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                    let op = w("open");
                    windows_sys::Win32::UI::Shell::ShellExecuteW(hwnd, op.as_ptr(), p.as_ptr(), null(), null(), SW_SHOWNORMAL);
                }
                S_FALSE
            }
            ID_GITHUB => {
                let copied = copy_text(hwnd, &ctx.text);
                if let Some(u) = ctx.url.as_deref().filter(|u| lime_update::links::is_safe_https(u)) {
                    let op = w("open");
                    let t = w(u);
                    let r = windows_sys::Win32::UI::Shell::ShellExecuteW(hwnd, op.as_ptr(), t.as_ptr(), null(), null(), SW_SHOWNORMAL);
                    note(match (r as isize > 32, copied) {
                        (true, true) => "The report was copied to the clipboard. Paste it into the new issue.",
                        (true, false) => "Could not copy the report. Use Open folder to attach the file.",
                        (false, _) => "Could not open the browser.",
                    });
                }
                S_FALSE
            }
            _ => 0,
        }
    }

    /// Put `s` on the clipboard as Unicode text (no UI state involved).
    fn copy_text(owner: HWND, s: &str) -> bool {
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::System::Memory::*;
        let t: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if OpenClipboard(owner) == 0 {
                return false;
            }
            EmptyClipboard();
            let mem = GlobalAlloc(GMEM_MOVEABLE, t.len() * 2);
            let mut ok = false;
            if !mem.is_null() {
                let p = GlobalLock(mem) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
                    GlobalUnlock(mem);
                    ok = !SetClipboardData(13 /* CF_UNICODETEXT */, mem as HANDLE).is_null();
                }
                if !ok {
                    GlobalFree(mem);
                }
            }
            CloseClipboard();
            ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-crash-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn sample() -> Crash {
        Crash {
            kind: "Panic".into(),
            message: "index out of bounds".into(),
            location: "crates\\lime\\src\\win.rs:12:5".into(),
            thread: "main".into(),
            exception: None,
            backtrace: "   0: lime::win::run\n             at C:\\Users\\alexj\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\foo-1.2.3\\src\\lib.rs:7:1\n   1: lime::main\n             at D:\\Work\\alexj\\rustbar\\crates\\lime\\src\\main.rs:90:5".into(),
        }
    }

    #[test]
    fn report_contents() {
        let r = build_report(&sample(), "2026-11-26 21:30:45Z", "Windows 11 Pro (24H2), build 26100", "[update.log]\n  checked\n", &[]);
        assert!(r.contains(&format!("Version: Lime {}", lime_update::VERSION)), "{r}");
        assert!(r.contains("Message: index out of bounds"));
        assert!(r.contains("Location: crates/lime/src/win.rs:12:5"), "{r}");
        assert!(r.contains("\r\nBacktrace:\r\n"));
        assert!(r.contains("             at crates/lime/src/main.rs:90:5"), "{r}");
        assert!(r.contains("at registry/foo-1.2.3/src/lib.rs:7:1"), "{r}");
        assert!(r.contains("OS: Windows 11 Pro (24H2), build 26100"));
        assert!(r.contains("  checked"));
        let mut c = sample();
        c.kind = "Unhandled exception".into();
        c.exception = Some(describe_exception(0xC000_0005, &[1, 0x10]));
        let r = build_report(&c, "t", "os", "", &[]);
        assert!(r.contains("Exception: 0xC0000005 (access violation, write at 0x10)"), "{r}");
        assert!(r.contains("Recent log lines:\r\n(none)"));
    }

    #[test]
    fn report_is_scrubbed() {
        let mut c = sample();
        c.message = "could not open C:\\Users\\alexj\\Music\\song.flac for alexj on ALEX-PC".into();
        let logs = "[lime.log]\n  scan of C:\\Users\\alexj\\Music done\n  hello alexj\n";
        let secrets = vec!["C:\\Users\\alexj".to_string(), "alexj".to_string(), "ALEX-PC".to_string()];
        let r = build_report(&c, "t", "os", logs, &secrets);
        assert!(!r.to_lowercase().contains("alexj"), "{r}");
        assert!(!r.contains("ALEX-PC"), "{r}");
        assert!(!r.contains("C:\\"), "{r}");
        assert!(r.contains("Message: could not open <path> for <redacted> on <redacted>"), "{r}");
    }

    #[test]
    fn write_rotate_and_acknowledge() {
        let d = tmp("rot");
        for i in 0..(KEEP + 5) {
            write_report(&d, "x", &format!("20261126-{:06}", i), 7).unwrap();
        }
        let all = reports(&d);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all[0], "crash-20261126-000005-7.txt");
        assert_eq!(std::fs::read_to_string(d.join(&all[0])).unwrap(), "x");
        // Unrelated files are never touched.
        std::fs::write(d.join("notes.txt"), "keep").unwrap();
        assert_eq!(unacknowledged(&d).len(), KEEP);
        acknowledge(&d, &all[..KEEP - 1]).unwrap();
        assert_eq!(unacknowledged(&d), vec![all[KEEP - 1].clone()]);
        acknowledge(&d, &all[KEEP - 1..]).unwrap();
        assert!(unacknowledged(&d).is_empty());
        // Rotation drops acknowledgements of deleted reports.
        write_report(&d, "y", "20261127-000000", 7).unwrap();
        let ack = std::fs::read_to_string(d.join(ACK_FILE)).unwrap();
        assert!(!ack.contains("000005-7"), "{ack}");
        assert_eq!(unacknowledged(&d), vec!["crash-20261127-000000-7.txt".to_string()]);
        assert!(d.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn log_tail() {
        let d = tmp("logs");
        std::fs::create_dir_all(&d).unwrap();
        let body: String = (0..100).map(|i| format!("line {i}\n")).collect();
        std::fs::write(d.join("update.log"), body).unwrap();
        std::fs::write(d.join("other.txt"), "ignored").unwrap();
        let t = tail_logs(&d, 3, 5);
        assert!(t.starts_with("[update.log]\n"), "{t}");
        assert!(t.contains("  line 99\n") && t.contains("  line 95\n") && !t.contains("line 94\n"), "{t}");
        assert!(!t.contains("ignored"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn misc() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(describe_exception(0x1234, &[]), "0x00001234");
        assert_eq!(shorten_path("hello"), "hello");
        assert_eq!(shorten_path("/rustc/abc123/library\\std\\src\\panicking.rs:10"), "rust/library/std/src/panicking.rs:10");
        if let Some(u) = issue_url() {
            assert!(u.starts_with(lime_update::links::NEW_ISSUE_URL) && lime_update::links::is_safe_https(&u));
            assert!(u.contains("?title=Crash%3A%20Lime%20"));
        }
    }
}
