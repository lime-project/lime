//! Command-line switches handled before the window opens.
//!
//! * `--version`: print "Lime <version> (<build date>)" to stdout and exit
//!   (read by the packager; visible when stdout is redirected).
//! * Builds with the `dev-feed` feature only (the packager's end-to-end
//!   test; never shipped): `--update-check` and `--update-apply` drive the
//!   same update client as the in-app updater without any UI.

/// `Some(exit code)` when a switch was handled and Lime should quit.
pub fn run(args: &[String]) -> Option<i32> {
    if args.iter().skip(1).any(|a| a == "--version") {
        println!("Lime {}", lime_update::build_info());
        return Some(0);
    }
    // crash: hidden test crash (`--debug-crash`, `--debug-crash=seh`), see crash.rs.
    if let Some(a) = args.iter().skip(1).find(|a| *a == "--debug-crash" || a.starts_with("--debug-crash=")) {
        crate::crash::debug_crash(a.strip_prefix("--debug-crash=").unwrap_or("panic"));
    }
    #[cfg(feature = "dev-feed")]
    {
        let apply = args.iter().any(|a| a == "--update-apply");
        if apply || args.iter().any(|a| a == "--update-check") {
            return Some(match update(apply) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            });
        }
    }
    None
}

/// Check the feed; with `apply`, download, verify and hand over to the
/// setup (it waits for this process to exit, then swaps the files).
#[cfg(feature = "dev-feed")]
fn update(apply: bool) -> Result<(), Box<dyn std::error::Error>> {
    use lime_update::client;
    use lime_update::manifest::Decision;
    let install = lime_update::install::InstallInfo::for_current_exe();
    let channel = install.as_ref().map(|i| i.channel.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| lime_update::CHANNEL.to_string());
    println!("Lime {} ({} channel, {})", lime_update::build_info(), channel, if install.is_some() { "installed" } else { "portable" });
    println!("feed: {}", lime_update::feed_url(&channel));
    let c = client::check(&channel)?;
    let m = &c.manifest;
    match c.decision {
        Decision::UpToDate => println!("up to date (feed has {})", m.version),
        Decision::Available { manual } => {
            println!("update available: {} (released {}, {} bytes, signed by key {})", m.version, m.release_date, m.setup.size, m.key_id);
            if !apply {
                return Ok(());
            }
            let Some(info) = install.filter(|_| !manual) else {
                println!("this copy cannot update itself; download it from {}", if m.page_url.is_empty() { &m.setup.url } else { &m.page_url });
                return Ok(());
            };
            let dir = lime_update::updates_dir().ok_or("no %LOCALAPPDATA%")?;
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let setup = client::download(m, &dir, &cancel, |_, _| {})?;
            println!("verified {}", setup.display());
            client::launch_setup(m, &setup, std::path::Path::new(&info.install_dir), std::process::id(), false)?;
            println!("setup started; it installs {} into {} once this process exits", m.version, info.install_dir);
        }
    }
    Ok(())
}
