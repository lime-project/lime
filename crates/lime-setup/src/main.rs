#![cfg_attr(not(test), windows_subsystem = "windows")]
//! LimeSetup.exe — Lime's own installer, uninstaller and update helper.
//!
//! ```text
//! LimeSetup.exe                         wizard (per-user install, no admin)
//! LimeSetup.exe /S [/D=DIR]             silent install / upgrade
//!     [/force]                          allow replacing a newer version
//!     [/desktop] [/nostartmenu] [/assoc] [/noassoc]   options (default: keep the existing ones)
//!     [/update /waitpid=PID /relaunch]  used by Lime's updater
//! uninstall.exe /uninstall [/S] [/removedata]
//! ```
//! `/D=` must come last (it may contain spaces). Exit codes: 0 ok, 1 error,
//! 2 newer version installed, 3 Lime still running, 4 cancelled, 5 damaged
//! installer. Log: `%TEMP%\LimeSetup.log`.
//!
//! All-users installs (Program Files + elevation) are not offered in the
//! alpha. Test mode: see [`env`].

mod env;
mod install;
mod payload;
mod sys;
mod ui;

#[path = "../../lime/src/gfx.rs"]
#[allow(dead_code)]
mod gfx;

/// The shared drawing code asks the app's skin whether it is flat; the
/// installer always uses the glossy look.
mod skin {
    pub fn is_flat() -> bool {
        false
    }
}

use lime_update::install::{InstallInfo, Options};
use std::path::PathBuf;

#[derive(Debug, Default, Clone)]
pub struct Cli {
    pub silent: bool,
    pub uninstall: bool,
    pub force: bool,
    pub update: bool,
    pub relaunch: bool,
    pub wait_pid: Option<u32>,
    pub dir: Option<PathBuf>,
    pub remove_data: bool,
    pub desktop: Option<bool>,
    pub start_menu: Option<bool>,
    pub assoc: Option<bool>,
    /// Internal: running as the uninstaller's temp copy.
    pub child: bool,
    pub parent: Option<u32>,
    /// Debug: open the wizard on this page (screenshots).
    pub shot: Option<String>,
}

impl Cli {
    pub fn parse(args: &[String]) -> Cli {
        let mut c = Cli::default();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            let l = a.to_ascii_lowercase();
            if l.starts_with("/d=") {
                // NSIS style: the rest of the command line is the folder.
                let mut d = a[3..].to_string();
                for more in &args[i + 1..] {
                    d.push(' ');
                    d.push_str(more);
                }
                let d = d.trim().trim_matches('"').to_string();
                if !d.is_empty() {
                    c.dir = Some(PathBuf::from(d));
                }
                break;
            }
            match l.as_str() {
                "/s" | "/silent" | "/quiet" => c.silent = true,
                "/uninstall" => c.uninstall = true,
                "/force" => c.force = true,
                "/update" => c.update = true,
                "/relaunch" => c.relaunch = true,
                "/removedata" => c.remove_data = true,
                "/desktop" => c.desktop = Some(true),
                "/nodesktop" => c.desktop = Some(false),
                "/startmenu" => c.start_menu = Some(true),
                "/nostartmenu" => c.start_menu = Some(false),
                "/assoc" => c.assoc = Some(true),
                "/noassoc" => c.assoc = Some(false),
                "/_child" => c.child = true,
                _ => {
                    if let Some(v) = l.strip_prefix("/waitpid=") {
                        c.wait_pid = v.parse().ok();
                    } else if let Some(v) = l.strip_prefix("/_parent=") {
                        c.parent = v.parse().ok();
                    } else if let Some(v) = l.strip_prefix("/shot=") {
                        c.shot = Some(v.to_string());
                    }
                }
            }
            i += 1;
        }
        c
    }

    /// Install options: explicit flags over the previous install's choices.
    pub fn options(&self, previous: Option<&InstallInfo>) -> Options {
        let mut o = previous.map(|p| p.options.clone()).unwrap_or_default();
        if let Some(v) = self.start_menu {
            o.start_menu = v;
        }
        if let Some(v) = self.desktop {
            o.desktop = v;
        }
        if let Some(v) = self.assoc {
            o.assoc = v;
        }
        o
    }
}

/// Install folder: /D=, else the registered install, else the default.
pub fn resolve_dir(cli: &Cli) -> PathBuf {
    cli.dir.clone().or_else(|| install::registered_dir(&env::uninstall_key())).unwrap_or_else(env::default_install_dir)
}

fn main() {
    // DLL-planting hardening (the setup is typically run from Downloads):
    // before anything can trigger a delay-loaded import (build.rs), restrict
    // the DLL search to System32.
    unsafe {
        windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = Cli::parse(&args);
    env::SILENT.store(cli.silent, std::sync::atomic::Ordering::Relaxed);
    env::log(&format!("LimeSetup {} started: {:?}{}", lime_update::VERSION, args, if env::is_test() { " [test mode]" } else { "" }));
    let code = run(cli);
    env::log(&format!("exit {code}"));
    std::process::exit(code);
}

fn run(cli: Cli) -> i32 {
    let payload = match payload::load_self() {
        Ok(p) => p,
        Err(e) => {
            env::log(&format!("payload: {e}"));
            if !cli.silent {
                ui::error_box(&e);
            }
            return 5;
        }
    };
    // A bare stub (uninstall.exe) only uninstalls.
    if cli.uninstall || payload.is_none() {
        return uninstall_entry(cli);
    }
    let payload = payload.unwrap();
    env::log(&format!("payload: Lime {} ({} files, built {})", payload.info.version, payload.files.len(), payload.info.build_date));
    if cli.silent {
        return silent_install(&cli, &payload);
    }
    ui::run_install(cli, payload)
}

fn silent_install(cli: &Cli, p: &payload::Payload) -> i32 {
    if let Some(pid) = cli.wait_pid {
        env::log(&format!("waiting for pid {pid} to exit"));
        if !sys::wait_pid(pid, 60_000) {
            env::log("timed out waiting for Lime to exit");
            return 3;
        }
    }
    let dir = resolve_dir(cli);
    if !sys::wait_dir_free(&dir, 30_000) {
        let r = install::Fail::Running(sys::processes_in(&dir).into_iter().map(|p| p.1).collect());
        env::log(&r.to_string());
        return r.exit_code();
    }
    let previous = install::installed(&dir);
    let t = install::Target::for_dir(dir.clone());
    let mut sink = |_: f32, _: &str| {};
    match install::install(p, &t, &cli.options(previous.as_ref()), cli.force, &mut install::Progress(&mut sink)) {
        Ok(_) => {
            if cli.relaunch && env::may_launch_lime() {
                let _ = sys::spawn(&dir.join("Lime.exe"), &[], false);
            }
            0
        }
        Err(e) => {
            env::log(&format!("install failed: {e}"));
            e.exit_code()
        }
    }
}

/// Name prefix of the uninstaller's private temp folder.
pub const TEMP_PREFIX: &str = "LimeUninstall";

/// Uninstall: the copy in the install folder hands over to a temp copy
/// (a running exe cannot delete itself), which does the work.
fn uninstall_entry(mut cli: Cli) -> i32 {
    let exe = std::env::current_exe().unwrap_or_default();
    if cli.dir.is_none() {
        let here = exe.parent().map(PathBuf::from).unwrap_or_default();
        cli.dir = Some(if install::installed(&here).is_some() || here.join("Lime.exe").exists() { here } else { resolve_dir(&cli) });
    }
    let dir = cli.dir.clone().unwrap();
    if !cli.child {
        // A fresh random folder (create-new) holds the temp copy, so nothing
        // pre-planted in %TEMP% sits next to it.
        let tmp = match sys::fresh_temp_dir(TEMP_PREFIX).and_then(|d| {
            let t = d.join("LimeUninstall.exe");
            std::fs::copy(&exe, &t).map(|_| t)
        }) {
            Ok(t) => t,
            Err(e) => {
                env::log(&format!("copy to temp failed: {e}"));
                return 1;
            }
        };
        let mut a: Vec<String> = vec!["/uninstall".into(), "/_child".into(), format!("/_parent={}", std::process::id())];
        if cli.silent {
            a.push("/S".into());
        }
        if cli.remove_data {
            a.push("/removedata".into());
        }
        a.push(format!("/D={}", dir.display()));
        return match sys::spawn(&tmp, &a, false) {
            Ok(()) => 0,
            Err(e) => {
                env::log(&format!("starting the uninstaller failed: {e}"));
                1
            }
        };
    }
    if let Some(pid) = cli.parent {
        sys::wait_pid(pid, 15_000);
    }
    let code = if cli.silent {
        if !sys::wait_dir_free(&dir, 30_000) {
            3
        } else {
            let mut sink = |_: f32, _: &str| {};
            match install::uninstall(&install::Target::for_dir(dir), cli.remove_data, &mut install::Progress(&mut sink)) {
                Ok(()) => 0,
                Err(e) => e.exit_code(),
            }
        }
    } else {
        ui::run_uninstall(cli)
    };
    sys::delete_after_exit(&exe);
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn cli() {
        let c = Cli::parse(&a(&["/S", "/update", "/waitpid=42", "/relaunch", "/D=C:\\Users\\Me\\My", "Programs\\Lime"]));
        assert!(c.silent && c.update && c.relaunch);
        assert_eq!(c.wait_pid, Some(42));
        assert_eq!(c.dir, Some(PathBuf::from(r"C:\Users\Me\My Programs\Lime")));
        let c = Cli::parse(&a(&["/uninstall", "/s", "/REMOVEDATA"]));
        assert!(c.uninstall && c.silent && c.remove_data && c.dir.is_none());
        let prev = InstallInfo { options: Options { start_menu: false, desktop: true, assoc: true }, ..Default::default() };
        let o = Cli::parse(&a(&["/noassoc"])).options(Some(&prev));
        assert!(!o.start_menu && o.desktop && !o.assoc);
        let o = Cli::parse(&[]).options(None);
        assert!(o.start_menu && !o.desktop && !o.assoc);
    }
}
