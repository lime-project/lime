//! Build info for every Lime binary (they all link this crate):
//!
//! * `LIME_VERSION`: the workspace version (`[workspace.package] version`),
//!   or `LIME_VERSION_OVERRIDE` when set (test builds of a "next" version).
//! * `LIME_BUILD_DATE`: `LIME_BUILD_DATE` from the environment (the packager
//!   sets it), else today's UTC date when this script runs.
//! * `LIME_GIT_HASH`: short commit hash when the workspace is a git repo.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LIME_VERSION_OVERRIDE");
    println!("cargo:rerun-if-env-changed=LIME_BUILD_DATE");

    let version = std::env::var("LIME_VERSION_OVERRIDE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap());
    println!("cargo:rustc-env=LIME_VERSION={}", version.trim());

    let date = std::env::var("LIME_BUILD_DATE").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(today);
    println!("cargo:rustc-env=LIME_BUILD_DATE={}", date.trim());

    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let mut hash = String::new();
    if root.join(".git").exists() {
        println!("cargo:rerun-if-changed={}", root.join(".git/HEAD").display());
        if let Ok(o) = Command::new("git").args(["rev-parse", "--short=10", "HEAD"]).current_dir(&root).output() {
            if o.status.success() {
                hash = String::from_utf8_lossy(&o.stdout).trim().to_string();
            }
        }
    }
    println!("cargo:rustc-env=LIME_GIT_HASH={hash}");
}

/// Today's UTC date as YYYY-MM-DD (civil-from-days, no dependencies).
fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}
