//! Packaging guard for the DLL-planting hardening (audit F1): every shipped
//! exe may import statically only KnownDLLs, ntdll and API sets (those
//! never come from the exe's folder); everything else must be delay-loaded
//! (see crates/lime/link_hardening.rs), and `/DEPENDENTLOADFLAG` must be
//! LOAD_LIBRARY_SEARCH_SYSTEM32.

/// KnownDLLs of Windows 10/11 (HKLM\…\Session Manager\KnownDLLs) + ntdll.
const SAFE: &[&str] = &[
    "kernel32.dll", "ntdll.dll", "advapi32.dll", "clbcatq.dll", "combase.dll", "comdlg32.dll", "coml2.dll", "difxapi.dll", "gdi32.dll",
    "gdiplus.dll", "imagehlp.dll", "imm32.dll", "msctf.dll", "msvcrt.dll", "normaliz.dll", "nsi.dll", "ole32.dll", "oleaut32.dll", "psapi.dll",
    "rpcrt4.dll", "sechost.dll", "setupapi.dll", "shcore.dll", "shell32.dll", "shlwapi.dll", "user32.dll", "wldap32.dll", "ws2_32.dll",
];

pub struct PeInfo {
    pub imports: Vec<String>,
    pub delay: Vec<String>,
    pub dependent_load_flags: u16,
}

pub fn parse(d: &[u8]) -> Option<PeInfo> {
    let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c)? as usize;
    if d.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let nsec = u16_at(pe + 6)? as usize;
    let optsz = u16_at(pe + 20)? as usize;
    let opt = pe + 24;
    if u16_at(opt)? != 0x20b {
        return None;
    }
    let dd = opt + 112;
    let secs: Vec<(usize, usize, usize)> = (0..nsec)
        .filter_map(|i| {
            let s = opt + optsz + 40 * i;
            let vs = u32_at(s + 8)? as usize;
            let va = u32_at(s + 12)? as usize;
            let rs = u32_at(s + 16)? as usize;
            let ra = u32_at(s + 20)? as usize;
            Some((va, vs.max(rs), ra))
        })
        .collect();
    let r2o = |rva: usize| secs.iter().find(|(va, sz, _)| *va <= rva && rva < va + sz).map(|(va, _, ra)| rva - va + ra);
    let cstr = |o: usize| -> Option<String> {
        let end = d.get(o..)?.iter().position(|b| *b == 0)?;
        Some(String::from_utf8_lossy(&d[o..o + end]).to_ascii_lowercase())
    };
    let table = |idx: usize, step: usize, name_at: usize| -> Option<Vec<String>> {
        let rva = u32_at(dd + 8 * idx)? as usize;
        let mut out = Vec::new();
        if rva == 0 {
            return Some(out);
        }
        let mut o = r2o(rva)?;
        loop {
            let e = d.get(o..o + step)?;
            if e.iter().all(|b| *b == 0) {
                break;
            }
            out.push(cstr(r2o(u32_at(o + name_at)? as usize)?)?);
            o += step;
        }
        Some(out)
    };
    let imports = table(1, 20, 12)?;
    let delay = table(13, 32, 4)?;
    let lc = u32_at(dd + 8 * 10)? as usize;
    let dependent_load_flags = if lc == 0 { 0 } else { u16_at(r2o(lc)? + 0x4E).unwrap_or(0) };
    Some(PeInfo { imports, delay, dependent_load_flags })
}

/// Problems with `exe` (empty = hardened).
pub fn problems(exe: &[u8]) -> Vec<String> {
    let Some(i) = parse(exe) else { return vec!["not a PE32+ image".into()] };
    let mut p: Vec<String> = i
        .imports
        .iter()
        .filter(|n| !SAFE.contains(&n.as_str()) && !n.starts_with("api-ms-win-") && !n.starts_with("ext-ms-win-"))
        .map(|n| format!("statically imports {n} (not a KnownDLL: delay-load it in build.rs)"))
        .collect();
    if i.dependent_load_flags != 0x800 {
        p.push(format!("DependentLoadFlags is {:#x}, expected 0x800", i.dependent_load_flags));
    }
    p
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn own_exe_parses() {
        // The test binary itself is a PE32+ image built with the same flags
        // apart from the bin-only link args.
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let i = super::parse(&me).unwrap();
        assert!(i.imports.iter().any(|n| n == "kernel32.dll"));
        assert!(!i.imports.iter().any(|n| n.starts_with("vcruntime")), "static CRT: {:?}", i.imports);
    }
}
