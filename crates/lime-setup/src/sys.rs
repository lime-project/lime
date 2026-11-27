//! Win32 helpers: registry, shortcuts (IShellLink), running-process
//! detection, waiting, known folders.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wp(p: &Path) -> Vec<u16> {
    w(&p.display().to_string())
}

// ------------------------------------------------------------ registry ---

pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// Create/open `HKCU\path` for writing.
    pub fn create(path: &str) -> std::io::Result<Key> {
        let p = w(path);
        let mut h: HKEY = null_mut();
        let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, null(), 0, KEY_READ | KEY_WRITE, null(), &mut h, null_mut()) };
        if r != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(r as i32));
        }
        Ok(Key(h))
    }

    pub fn open(path: &str) -> Option<Key> {
        let p = w(path);
        let mut h: HKEY = null_mut();
        let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_READ, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    pub fn set_str(&self, name: &str, v: &str) -> std::io::Result<()> {
        let n = w(name);
        let d = w(v);
        let r = unsafe { RegSetValueExW(self.0, if name.is_empty() { null() } else { n.as_ptr() }, 0, REG_SZ, d.as_ptr() as *const u8, (d.len() * 2) as u32) };
        if r != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }

    pub fn set_dword(&self, name: &str, v: u32) -> std::io::Result<()> {
        let n = w(name);
        let r = unsafe { RegSetValueExW(self.0, n.as_ptr(), 0, REG_DWORD, &v as *const u32 as *const u8, 4) };
        if r != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        let n = w(name);
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        let mut ty = 0u32;
        let r = unsafe { RegQueryValueExW(self.0, n.as_ptr(), null(), &mut ty, buf.as_mut_ptr() as *mut u8, &mut len) };
        if r != ERROR_SUCCESS || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
            return None;
        }
        let k = (len as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..k]);
        Some(s.trim_end_matches('\0').to_string())
    }

    pub fn delete_value(&self, name: &str) {
        let n = w(name);
        unsafe { RegDeleteValueW(self.0, n.as_ptr()) };
    }
}

/// Delete `HKCU\path` and everything below it (missing = fine).
pub fn delete_tree(path: &str) -> std::io::Result<()> {
    let p = w(path);
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, p.as_ptr()) };
    if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
        // RegDeleteTree leaves the key itself on some versions.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr()) };
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(r as i32))
    }
}

/// Delete `HKCU\path` if it has no subkeys and no values.
pub fn delete_if_empty(path: &str) {
    let p = w(path);
    let mut h: HKEY = null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_READ, &mut h) } != ERROR_SUCCESS {
        return;
    }
    let (mut subkeys, mut values) = (0u32, 0u32);
    let r = unsafe { RegQueryInfoKeyW(h, null_mut(), null_mut(), null(), &mut subkeys, null_mut(), null_mut(), &mut values, null_mut(), null_mut(), null_mut(), null_mut()) };
    unsafe { RegCloseKey(h) };
    if r == ERROR_SUCCESS && subkeys == 0 && values == 0 {
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr()) };
    }
}

// ----------------------------------------------------------- shortcuts ---

/// Create a .lnk at `lnk` pointing to `target`.
pub fn create_shortcut(lnk: &Path, target: &Path, description: &str) -> Result<(), String> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    if let Some(d) = lnk.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> windows::core::Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(target.as_os_str()))?;
            if let Some(d) = target.parent() {
                link.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))?;
            }
            link.SetDescription(&HSTRING::from(description))?;
            link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
            set_app_id(&link)?; // smtc:
            let pf: IPersistFile = link.cast()?;
            pf.Save(&HSTRING::from(lnk.as_os_str()), true)?;
            Ok(())
        })();
        r.map_err(|e| format!("shortcut {}: {e}", lnk.display()))
    }
}

/// smtc: stamp the shortcut with Lime's AppUserModelID (the id Lime.exe
/// sets for itself), so the media flyout and the taskbar resolve the app's
/// name and icon through it.
fn set_app_id(link: &windows::Win32::UI::Shell::IShellLinkW) -> windows::core::Result<()> {
    use windows::core::{Interface, PROPVARIANT};
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantChangeType, PVCHF_DEFAULT};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    let store: IPropertyStore = link.cast()?;
    // The property is VT_LPWSTR; the string conversion gives a BSTR.
    let bstr = PROPVARIANT::from(lime_update::APP_USER_MODEL_ID);
    let mut v = PROPVARIANT::new();
    unsafe {
        PropVariantChangeType(&mut v, &bstr, PVCHF_DEFAULT, VT_LPWSTR)?;
        store.SetValue(&PKEY_AppUserModel_ID, &v)?;
        store.Commit()
    }
}

/// smtc: the AppUserModelID stored in the shortcut `lnk` (tests).
#[cfg(test)]
pub fn shortcut_app_id(lnk: &Path) -> Option<String> {
    use windows::core::{Interface, BSTR, HSTRING};
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let v = link.cast::<IPropertyStore>().ok()?.GetValue(&PKEY_AppUserModel_ID).ok()?;
        BSTR::try_from(&v).ok().map(|b| b.to_string())
    }
}

pub fn known_desktop() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Desktop)
}

/// %APPDATA% / %LOCALAPPDATA% from the shell (the fallback when the
/// environment variables are missing or not absolute).
pub fn known_app_data(local: bool) -> Option<PathBuf> {
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};
    known_folder(if local { &FOLDERID_LocalAppData } else { &FOLDERID_RoamingAppData })
}

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
    unsafe {
        let mut p: windows_sys::core::PWSTR = null_mut();
        if SHGetKnownFolderPath(id, 0, null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        windows_sys::Win32::System::Com::CoTaskMemFree(p as *const _);
        Some(PathBuf::from(s))
    }
}

/// Tell Explorer that file associations changed.
pub fn notify_assoc_changed() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

// ----------------------------------------------------------- processes ---

fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n);
        CloseHandle(h);
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])))
    }
}

fn norm(p: &Path) -> String {
    p.display().to_string().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Processes whose executable lives directly in `dir` (Lime.exe,
/// uninstall.exe, …), excluding ourselves.
pub fn processes_in(dir: &Path) -> Vec<(u32, String)> {
    let d = norm(dir);
    let me = std::process::id();
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let pid = e.th32ProcessID;
            if pid != me && pid != 0 {
                let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..n]);
                let ln = name.to_lowercase();
                if ln.ends_with(".exe") && (ln.starts_with("lime") || ln == "uninstall.exe") {
                    if let Some(p) = image_path(pid) {
                        if p.parent().map(norm).as_deref() == Some(d.as_str()) {
                            out.push((pid, name));
                        }
                    }
                }
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// Ask Lime windows of `pid` to close (as if the user clicked ×).
pub fn request_close(pid: u32) {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
        let mut p = 0u32;
        GetWindowThreadProcessId(h, &mut p);
        if p == lp as u32 && IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() {
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
        1
    }
    unsafe { EnumWindows(Some(each), pid as LPARAM) };
}

/// Wait for `pid` to exit; true when it did (or never existed).
pub fn wait_pid(pid: u32, ms: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true;
        }
        let r = WaitForSingleObject(h, ms);
        CloseHandle(h);
        r == WAIT_OBJECT_0
    }
}

/// Wait until nothing runs from `dir` (up to `ms`).
pub fn wait_dir_free(dir: &Path, ms: u64) -> bool {
    let t = std::time::Instant::now();
    loop {
        if processes_in(dir).is_empty() {
            return true;
        }
        if t.elapsed().as_millis() as u64 > ms {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Start a program without waiting (CREATE_NO_WINDOW for console tools).
pub fn spawn(exe: &Path, args: &[String], hidden: bool) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(exe);
    c.args(args);
    if let Some(d) = exe.parent() {
        c.current_dir(d);
    }
    if hidden {
        c.creation_flags(0x0800_0000);
    }
    c.spawn().map(|_| ())
}

/// `%SystemRoot%\System32` (GetSystemDirectoryW; never from the environment).
pub fn system_dir() -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = vec![0u16; 520];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// A fresh, private folder under %TEMP% for the uninstaller's temp copy:
/// random name, created with create-new semantics (fails rather than reuse
/// something that already exists — no pre-planted DLLs or files).
pub fn fresh_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    use std::hash::{BuildHasher, Hasher};
    let base = std::env::temp_dir();
    let mut last = None;
    for i in 0..16u32 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        h.write_u32(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let d = base.join(format!("{prefix}-{:016x}", h.finish()));
        match std::fs::create_dir(&d) {
            Ok(()) => return Ok(d),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no temp folder")))
}

/// Delete `file` (and its folder, when that is one of our
/// [`fresh_temp_dir`]s) a moment after we exit — the uninstaller's temp
/// copy cannot delete itself. Runs System32's cmd.exe and PING.EXE by full
/// path, with System32 as the working directory and AutoRun off (`/d`), so
/// nothing is resolved from %TEMP%, the current directory or PATH.
pub fn delete_after_exit(file: &Path) {
    use std::os::windows::process::CommandExt;
    let sys32 = system_dir();
    let mut line = format!("/d /q /c \"\"{}\" -n 4 127.0.0.1 >nul & del /f /q \"{}\"", sys32.join("PING.EXE").display(), file.display());
    if let Some(d) = file.parent().filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(crate::TEMP_PREFIX))) {
        line.push_str(&format!(" & rd \"{}\"", d.display()));
    }
    line.push('"');
    let _ = std::process::Command::new(sys32.join("cmd.exe")).raw_arg(line).current_dir(&sys32).creation_flags(0x0800_0000).spawn();
}

// ------------------------------------------------------------ security ---

fn take_wstr(s: windows_sys::core::PWSTR) -> String {
    unsafe {
        let mut k = 0;
        while *s.add(k) != 0 {
            k += 1;
        }
        let r = String::from_utf16_lossy(std::slice::from_raw_parts(s, k));
        LocalFree(s as _);
        r
    }
}

/// String SID of the user running setup.
fn current_user_sid() -> Option<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    unsafe {
        let mut tok: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return None;
        }
        let mut buf = vec![0u64; 128];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut n);
        CloseHandle(tok);
        if ok == 0 {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: windows_sys::core::PWSTR = null_mut();
        if ConvertSidToStringSidW(tu.User.Sid, &mut s) == 0 || s.is_null() {
            return None;
        }
        Some(take_wstr(s))
    }
}

/// SDDL of the protected DACL put on an install folder outside the user's
/// profile: the user, SYSTEM and Administrators get full control and
/// nothing is inherited from the parent (e.g. "Authenticated Users: Modify"
/// on a drive root), so other accounts cannot replace Lime.exe.
pub fn private_sddl(container: bool) -> Option<String> {
    let me = current_user_sid()?;
    let inh = if container { "OICI" } else { "" };
    Some(format!("D:P(A;{inh};FA;;;{me})(A;{inh};FA;;;SY)(A;{inh};FA;;;BA)"))
}

/// Replace the DACL of `path` with [`private_sddl`] (protected: nothing
/// inherited from the parent; a folder's children inherit the new one).
pub fn protect(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::Authorization::*;
    use windows_sys::Win32::Security::*;
    let sddl = private_sddl(path.is_dir()).ok_or("could not read the current user's SID")?;
    let ws = w(&sddl);
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(ws.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
            return Err(format!("SDDL: {}", std::io::Error::last_os_error()));
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = null_mut();
        let r = if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0 {
            Err(format!("DACL: {}", std::io::Error::last_os_error()))
        } else {
            let p = wp(path);
            let e = SetNamedSecurityInfoW(p.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null_mut(), null_mut(), dacl, null());
            if e == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("{}: {}", path.display(), std::io::Error::from_raw_os_error(e as i32)))
            }
        };
        LocalFree(sd as _);
        r
    }
}

/// SDDL form of the DACL of `path` (tests / logging).
pub fn dacl_sddl(path: &Path) -> Option<String> {
    use windows_sys::Win32::Security::Authorization::*;
    use windows_sys::Win32::Security::*;
    let p = wp(path);
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        if GetNamedSecurityInfoW(p.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), null_mut(), null_mut(), &mut sd) != ERROR_SUCCESS {
            return None;
        }
        let mut s: windows_sys::core::PWSTR = null_mut();
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut s, null_mut());
        LocalFree(sd as _);
        (ok != 0 && !s.is_null()).then(|| take_wstr(s))
    }
}

// ------------------------------------------------- careful file removal ---

/// A program file opened for a verified delete: never through a reparse
/// point (junction / symlink), never a folder, and its final path must lie
/// directly inside the install folder.
pub struct Victim {
    file: std::fs::File,
}

/// Normalized final path of an open handle (`\\?\c:\…`, lower-case).
fn final_path(h: HANDLE) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, VOLUME_NAME_DOS};
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]).to_lowercase())
}

/// Canonical path of the install folder (reparse points resolved), in the
/// same form as [`final_path`].
pub fn canonical_dir(dir: &Path) -> Option<String> {
    std::fs::canonicalize(dir).ok().map(|p| p.display().to_string().trim_end_matches('\\').to_lowercase())
}

impl Victim {
    /// Open `path`, which must be a plain file directly inside the folder
    /// whose [`canonical_dir`] is `dir_canon`. `Err` says why it must not be
    /// touched; `Ok(None)` = it does not exist.
    pub fn open(path: &Path, dir_canon: &str) -> Result<Option<Victim>, String> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows_sys::Win32::Storage::FileSystem::*;
        let p = wp(path);
        let h = unsafe { CreateFileW(p.as_ptr(), FILE_GENERIC_READ | DELETE, FILE_SHARE_READ, null(), OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, null_mut()) };
        if h == INVALID_HANDLE_VALUE {
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error().map(|c| c as u32) {
                Some(ERROR_FILE_NOT_FOUND) | Some(ERROR_PATH_NOT_FOUND) => Ok(None),
                _ => Err(e.to_string()),
            };
        }
        let file = unsafe { std::fs::File::from_raw_handle(h as _) };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err("is a link, junction or folder; left alone".into());
        }
        let fp = final_path(file.as_raw_handle() as HANDLE).ok_or("could not resolve its final path")?;
        let parent = fp.rsplit_once('\\').map(|x| x.0).unwrap_or("");
        if parent != dir_canon {
            return Err(format!("resolves outside the install folder ({fp}); left alone"));
        }
        Ok(Some(Victim { file }))
    }

    pub fn sha256_hex(&mut self) -> std::io::Result<String> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = self.file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(crate::install::hex(&h.finalize()))
    }

    /// Delete through the verified handle (no second path lookup).
    pub fn delete(self) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO};
        let d = FILE_DISPOSITION_INFO { DeleteFile: true };
        let ok = unsafe { SetFileInformationByHandle(self.file.as_raw_handle() as HANDLE, FileDispositionInfo, &d as *const _ as *const _, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// smtc: shortcuts carry Lime's AppUserModelID.
    #[test]
    fn shortcut_has_app_id() {
        let dir = std::env::temp_dir().join(format!("lime-setup-lnk-{}", std::process::id()));
        let lnk = dir.join("Lime.lnk");
        let target = std::env::current_exe().unwrap();
        super::create_shortcut(&lnk, &target, "test").unwrap();
        assert_eq!(super::shortcut_app_id(&lnk).as_deref(), Some(lime_update::APP_USER_MODEL_ID));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
