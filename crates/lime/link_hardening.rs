//! Link-time DLL-planting hardening shared by the build scripts of every
//! Lime executable (Lime.exe, LimeSetup.exe / uninstall.exe).
//!
//! * `/DEPENDENTLOADFLAG:0x800` (LOAD_LIBRARY_SEARCH_SYSTEM32) — DLLs that
//!   load on our behalf resolve their own imports from System32 only.
//! * `/DELAYLOAD` for every imported DLL that is not a KnownDLL: those would
//!   otherwise be searched for in the exe's folder first (e.g. a planted
//!   `dwmapi.dll` next to a setup in Downloads). Delay-loaded, they load on
//!   first use — after `main` has called
//!   `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`.
//! * `/PDBALTPATH:%_PDB%` — embed only the PDB file name, not the build path.
//!
//! The binary must call that `SetDefaultDllDirectories` first thing in main.

pub fn emit(delay_load: &[&str]) {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    println!("cargo:rustc-link-arg-bins=/PDBALTPATH:%_PDB%");
    // LNK4199 "/DELAYLOAD ignored": test harnesses of the bins import less.
    println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    for d in delay_load {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{d}");
    }
    if !delay_load.is_empty() {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
}
