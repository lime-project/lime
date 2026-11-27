//! about: system details for the About box and the "Copy details" text
//! (bug reports). Everything here is non-personal: no paths, no user or
//! computer names; device names are scrubbed of owner names.

/// What the About box shows in its LCD block.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SysInfo {
    /// GPU adapter ("NVIDIA GeForce RTX 3060 (12 GB)").
    pub gpu: String,
    /// Output device name, scrubbed.
    pub audio_device: String,
    /// "48 kHz · stereo · 32-bit float (shared)".
    pub audio_format: String,
    /// "Windows 11 IoT Enterprise LTSC 2024 (24H2), build 26100.2033".
    pub os: String,
    pub songs: u64,
    pub albums: u64,
    pub bytes: u64,
    pub duration_ms: u64,
}

/// Build identifier: the git hash when built from a checkout, else the
/// build date in compact form.
pub fn build_id() -> String {
    if !lime_update::GIT_HASH.is_empty() {
        lime_update::GIT_HASH.to_string()
    } else {
        env!("LIME_BUILD_STAMP").to_string()
    }
}

pub fn fmt_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    match u {
        0 => format!("{b} bytes"),
        _ if v >= 100.0 => format!("{v:.0} {}", UNITS[u]),
        _ => format!("{v:.1} {}", UNITS[u]),
    }
}

/// "12,345".
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// "12,345 songs · 1,024 albums · 412.3 GB".
pub fn library_line(i: &SysInfo) -> String {
    format!("{} \u{00B7} {} \u{00B7} {}", plural(i.songs, "song", "songs"), plural(i.albums, "album", "albums"), fmt_bytes(i.bytes))
}

pub fn audio_line(i: &SysInfo) -> String {
    match (i.audio_device.is_empty(), i.audio_format.is_empty()) {
        (true, _) => "No output device open".into(),
        (false, true) => i.audio_device.clone(),
        (false, false) => format!("{} \u{b7} {}", i.audio_device, i.audio_format),
    }
}

/// Remove anything that could identify the user from `s`: the given
/// secrets (user name, computer name, profile path), Windows-style paths,
/// and possessive owner prefixes in device names ("Alex's AirPods" →
/// "AirPods").
pub fn scrub(s: &str, secrets: &[String]) -> String {
    // Paths first ("C:\...", "\\server\...", anything with a backslash), so
    // a redacted user name can't hide the rest of a profile path.
    let mut out = s
        .split(' ')
        .map(|t| {
            let b = t.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
            if drive || t.contains('\\') {
                "<path>".to_string()
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    for sec in secrets.iter().filter(|x| x.trim().chars().count() >= 2) {
        // Case-insensitive replace.
        let lower = out.to_lowercase();
        let needle = sec.trim().to_lowercase();
        let mut res = String::new();
        let mut last = 0;
        for (i, _) in lower.match_indices(&needle) {
            if i >= last && out.is_char_boundary(i) && out.is_char_boundary(i + needle.len()) {
                res.push_str(&out[last..i]);
                res.push_str("<redacted>");
                last = i + needle.len();
            }
        }
        res.push_str(&out[last..]);
        out = res;
    }
    // Possessives: drop a "<word>'s " / "<word>’s " prefix on each word run.
    let mut words: Vec<&str> = Vec::new();
    for wd in out.split(' ') {
        let low = wd.to_lowercase();
        if (low.ends_with("'s") || low.ends_with("\u{2019}s")) && wd.chars().count() > 2 {
            continue;
        }
        words.push(wd);
    }
    let out = words.join(" ");
    out.trim().to_string()
}

/// The user/computer names and profile folders that must never appear.
pub fn secrets() -> Vec<String> {
    let mut v = Vec::new();
    for k in ["USERNAME", "COMPUTERNAME", "USERDOMAIN", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HOMEPATH"] {
        if let Ok(s) = std::env::var(k) {
            if !s.trim().is_empty() {
                v.push(s);
            }
        }
    }
    // Longest first so "C:\Users\alex\AppData" goes before "alex".
    v.sort_by_key(|s| std::cmp::Reverse(s.len()));
    v
}

/// Plain-text block for bug reports.
pub fn details_text(i: &SysInfo, update_line: &str, secrets: &[String]) -> String {
    let lines = [
        format!("Lime {} ({} build)", lime_update::VERSION, if lime_update::stage().is_empty() { "release".to_string() } else { lime_update::stage() }),
        format!("Build: {} \u{00B7} {}", lime_update::BUILD_DATE, build_id()),
        format!("OS: {}", i.os),
        format!("GPU: {}", i.gpu),
        format!("Audio: {}", audio_line(i)),
        format!("Library: {}", library_line(i)),
        format!("Updates: {update_line}"),
    ];
    let mut out = String::new();
    for l in lines {
        out.push_str(&scrub(&l, secrets));
        out.push_str("\r\n");
    }
    out
}

/// "48 kHz" / "44.1 kHz".
pub fn khz(rate: u32) -> String {
    if rate % 1000 == 0 {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f64 / 1000.0)
    }
}

pub fn channels(n: usize) -> String {
    match n {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    }
}

/// Windows product line from registry values: ProductName says "Windows
/// 10" on Windows 11 too, so the build number decides.
pub fn os_name(product: &str, display_version: &str, build: u32, ubr: u32) -> String {
    let mut name = if product.is_empty() { "Windows".to_string() } else { product.to_string() };
    if build >= 22_000 {
        name = name.replace("Windows 10", "Windows 11");
    }
    let mut s = name;
    if !display_version.is_empty() {
        s.push_str(&format!(" ({display_version})"));
    }
    if build > 0 {
        s.push_str(&format!(", build {build}"));
        if ubr > 0 {
            s.push_str(&format!(".{ubr}"));
        }
    }
    s
}

#[cfg(windows)]
pub mod probe {
    //! Win32 / DXGI queries (UI thread, cheap; cached by the caller).
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::*;

    fn reg_sz(name: &str) -> String {
        let key: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0".encode_utf16().collect();
        let val: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = [0u16; 256];
        let mut cb = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as *mut _, &mut cb) };
        if r != 0 {
            return String::new();
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    fn reg_dword(name: &str) -> u32 {
        let key: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0".encode_utf16().collect();
        let val: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut v: u32 = 0;
        let mut cb = 4u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut _, &mut cb) };
        if r != 0 {
            0
        } else {
            v
        }
    }

    pub fn os() -> String {
        let build = reg_sz("CurrentBuildNumber").parse().unwrap_or(0);
        os_name(&reg_sz("ProductName"), &reg_sz("DisplayVersion"), build, reg_dword("UBR"))
    }

    /// First hardware DXGI adapter (what the GPU views use by default).
    pub fn gpu() -> String {
        use windows::Win32::Graphics::Dxgi::*;
        unsafe {
            let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return "Unavailable".into() };
            let mut soft = None;
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let mut d: DXGI_ADAPTER_DESC1 = std::mem::zeroed();
                if a.GetDesc1(&mut d).is_err() {
                    continue;
                }
                let n = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                let name = String::from_utf16_lossy(&d.Description[..n]).trim().to_string();
                if d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    soft.get_or_insert(name);
                    continue;
                }
                let mem = d.DedicatedVideoMemory as u64;
                return if mem >= 512 << 20 { format!("{name} ({} GB)", ((mem as f64) / (1u64 << 30) as f64).round().max(1.0)) } else { name };
            }
            soft.unwrap_or_else(|| "Unavailable".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SysInfo {
        SysInfo {
            gpu: "NVIDIA GeForce RTX 3060 (12 GB)".into(),
            audio_device: "Speakers (Realtek(R) Audio)".into(),
            audio_format: "48 kHz \u{00B7} stereo".into(),
            os: os_name("Windows 10 Pro", "24H2", 26100, 2033),
            songs: 12_345,
            albums: 1_024,
            bytes: 412 * (1 << 30),
            duration_ms: 0,
        }
    }

    #[test]
    fn details_have_no_personal_paths_or_names() {
        let mut i = sample();
        i.audio_device = "Alex Smith's AirPods Pro".into();
        i.gpu = "GPU at C:\\Users\\alexs\\AppData\\x.dll on DESKTOP-ALEX".into();
        let fake_secrets = vec!["C:\\Users\\alexs".to_string(), "alexs".to_string(), "DESKTOP-ALEX".to_string(), "Alex Smith".to_string()];
        let t = details_text(&i, "alpha channel, automatic checks on", &fake_secrets);
        for bad in ["alexs", "Alex", "DESKTOP", "C:\\", "Users", "AppData"] {
            assert!(!t.contains(bad), "{bad:?} leaked into:\n{t}");
        }
        assert!(t.contains("AirPods Pro"), "{t}");
        assert!(t.contains(lime_update::VERSION));
        assert!(t.contains("Windows 11 Pro (24H2), build 26100.2033"));
        assert!(t.contains("12,345 songs \u{00B7} 1,024 albums \u{00B7} 412 GB"), "{t}");
        // The real environment's names never show up either.
        let real = secrets();
        let t = details_text(&sample(), "x", &real);
        for s in real.iter().filter(|s| s.len() >= 2) {
            assert!(!t.to_lowercase().contains(&s.to_lowercase()), "{s:?} leaked");
        }
        assert!(!t.contains(":\\"), "no paths: {t}");
    }

    #[test]
    fn formatting() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(fmt_bytes(512), "512 bytes");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(khz(44_100), "44.1 kHz");
        assert_eq!(khz(48_000), "48 kHz");
        assert_eq!(os_name("Windows 10 Home", "", 19045, 0), "Windows 10 Home, build 19045");
        assert_eq!(library_line(&SysInfo { songs: 1, albums: 1, ..Default::default() }), "1 song \u{00B7} 1 album \u{00B7} 0 bytes");
        assert!(build_id().len() >= 7);
    }
}
