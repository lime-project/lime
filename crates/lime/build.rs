// The app icon is drawn procedurally (src/icon.rs) at build time.
#[path = "src/icon.rs"]
#[allow(dead_code)]
mod icon;
#[path = "src/filetype_icons.rs"]
#[allow(dead_code)]
mod filetype_icons;
#[path = "link_hardening.rs"]
mod link_hardening;
// about: LICENSE + THIRD-PARTY-NOTICES, generated exactly like lime-pack ships them.
#[path = "../lime-update/src/notices.rs"]
#[allow(dead_code)]
mod notices;

fn main() {
    // Common Controls v6 (visual styles) + per-monitor-v2 DPI awareness.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Lime"))
            .expect("embed manifest");
        // Icon: every size as a compiled resource the linker takes as is,
        // plus a plain .ico next to it (handy for previews / installers).
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
        std::fs::write(out.join("lime.ico"), icon::ico()).expect("write lime.ico");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            // App icon (group 1) first, then the file-type icons (groups
            // 101..113, see filetype_icons::IDS) in the same .res; the
            // second file's leading null entry (32 bytes) is dropped.
            let mut data = icon::res();
            data.extend_from_slice(&filetype_icons::res()[32..]);
            let res = out.join("lime-icon.res");
            std::fs::write(&res, data).expect("write lime-icon.res");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
    }
    // Non-KnownDLL imports (see link_hardening.rs).
    link_hardening::emit(&[
        "dwmapi.dll", "uxtheme.dll", "comctl32.dll", "crypt32.dll", "bcrypt.dll", "bcryptprimitives.dll", "d3d11.dll",
        "d3dcompiler_47.dll", "mfplat.dll", "dxgi.dll", // about: GPU name via DXGI
    ]);
    about_notices(); // about:
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=link_hardening.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=src/filetype_icons.rs");
}

/// about: embed the license and third-party notices for the About box's
/// Licenses viewer (`OUT_DIR/LICENSE.txt`, `OUT_DIR/THIRD-PARTY-NOTICES.txt`).
fn about_notices() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir")).join("../..");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    std::fs::write(out.join("LICENSE.txt"), notices::license_text(&root, &version)).expect("write LICENSE.txt");
    std::fs::write(out.join("THIRD-PARTY-NOTICES.txt"), notices::third_party_notices_full(&root, &cargo)).expect("write notices");
    // Build id for builds outside git: the UTC time this script ran
    // ("20261126.1342"); git checkouts use the commit hash instead.
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let z = (secs / 86_400) as i64 + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    println!("cargo:rustc-env=LIME_BUILD_STAMP={y:04}{m:02}{d:02}.{:02}{:02}", secs / 3600 % 24, secs / 60 % 60);
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=../lime-update/src/notices.rs");
    println!("cargo:rerun-if-changed=../lime-update/licenses");
    for n in notices::LICENSE_FILES {
        println!("cargo:rerun-if-changed=../../{n}");
    }
}