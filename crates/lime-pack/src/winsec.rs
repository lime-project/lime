//! The few Win32 calls lime-pack needs to keep a private signing key
//! private: an owner-only DACL, DPAPI wrapping and the final (reparse
//! points resolved) path of an existing folder.
#![allow(unsafe_code)]

use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn take_wstr(s: windows_sys::core::PWSTR) -> String {
    // SAFETY: `s` is a NUL-terminated string allocated by the system with
    // LocalAlloc; it is read once and freed.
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

/// String SID of the current user.
pub fn user_sid() -> Result<String, String> {
    // SAFETY: token handle and buffers are owned locally; the TOKEN_USER is
    // read from a buffer the call filled and that outlives the read.
    unsafe {
        let mut tok: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut buf = vec![0u64; 128];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut n);
        CloseHandle(tok);
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: windows_sys::core::PWSTR = null_mut();
        if ConvertSidToStringSidW(tu.User.Sid, &mut s) == 0 || s.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(take_wstr(s))
    }
}

/// Give `path` a protected DACL granting only the current user access.
pub fn owner_only(path: &Path) -> Result<(), String> {
    let sddl = w(&format!("D:P(A;;FA;;;{})", user_sid()?));
    let p = w(&path.display().to_string());
    // SAFETY: the security descriptor is allocated by the system, used while
    // alive and freed once; all strings are NUL-terminated and outlive the calls.
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = null_mut();
        let r = if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0 {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            match SetNamedSecurityInfoW(p.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null_mut(), null_mut(), dacl, null()) {
                ERROR_SUCCESS => Ok(()),
                e => Err(std::io::Error::from_raw_os_error(e as i32).to_string()),
            }
        };
        LocalFree(sd as _);
        r
    }
}

/// SDDL of the DACL of `path` (tests).
#[cfg(test)]
pub fn dacl(path: &Path) -> Option<String> {
    let p = w(&path.display().to_string());
    // SAFETY: as in owner_only.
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

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    let desc = w("Lime update-signing key");
    // SAFETY: input points into `data` for the duration of the call; the
    // output blob is allocated by the system, copied and freed.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, desc.as_ptr(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Ok(v)
    }
}

/// DPAPI-encrypt for the current Windows user.
pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(data, true)
}

pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(data, false)
}
