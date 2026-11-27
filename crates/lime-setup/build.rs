// Same icon as Lime.exe (drawn by crates/lime/src/icon.rs) + a manifest:
// common controls v6, per-monitor-v2 DPI, asInvoker (per-user install, no UAC).
#[path = "../lime/src/icon.rs"]
#[allow(dead_code)]
mod icon;
#[path = "../lime/link_hardening.rs"]
mod link_hardening;

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Lime.Setup")).expect("embed manifest");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
            let res = out.join("lime-setup-icon.res");
            std::fs::write(&res, icon::res()).expect("write icon res");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
    }
    link_hardening::emit(&["dwmapi.dll", "uxtheme.dll", "bcryptprimitives.dll", "propsys.dll" /* smtc: shortcut AUMID */]);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../lime/link_hardening.rs");
    println!("cargo:rerun-if-changed=../lime/src/icon.rs");
}
