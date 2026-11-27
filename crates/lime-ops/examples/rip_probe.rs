//! Developer tool (never shipped): optical-drive and disc diagnostics.
//!
//! ```text
//! cargo run -p lime-ops --example rip_probe --release -- drives
//! cargo run -p lime-ops --example rip_probe --release -- inspect DRIVE      (DRIVE "sim" = demo disc)
//! cargo run -p lime-ops --example rip_probe --release -- quick DRIVE
//! cargo run -p lime-ops --example rip_probe --release -- probe DRIVE [--quick] [--no-save]
//! cargo run -p lime-ops --example rip_probe --release -- verify DIR
//! ```
//!
//! `probe` records the drive profile in Lime's drive database unless
//! `--no-save`; everything else is read-only.

use std::path::Path;

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Res {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pos: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with("--")).collect();
    let on = |k: &str| args.iter().any(|a| a == k);
    let need = |i: usize, what: &str| -> Res<&str> { pos.get(i).copied().ok_or_else(|| format!("missing {what}").into()) };
    match pos.first().copied() {
        Some("drives") => drives(),
        Some("inspect") => {
            let drive = need(1, "DRIVE")?;
            with_disc(drive, &mut |s| {
                print!("{}", lime_ops::rip::disc_report(s.info()));
                Ok(())
            })
        }
        Some("quick") => quick(need(1, "DRIVE")?),
        Some("probe") => probe(need(1, "DRIVE")?, on("--quick"), !on("--no-save")),
        Some("verify") => verify(need(1, "DIR")?),
        _ => Err("usage: rip_probe drives | inspect DRIVE | quick DRIVE | probe DRIVE [--quick] [--no-save] | verify DIR".into()),
    }
}

fn drives() -> Res {
    let drives = lime_ops::rip::list_drives();
    for d in &drives {
        match &d.info {
            Some(i) => println!("{}  {} (rev {})", d.path, i.display_name(), i.revision),
            None => println!("{}  (cannot open)", d.path),
        }
        if let Some(c) = &d.capabilities {
            println!(
                "    CD-DA {}  accurate stream {}  C2 {}  ISRC {}  UPC {}  buffer {:?} KiB  max {}",
                c.cdda_supported,
                c.accurate_stream,
                c.c2_pointers,
                c.isrc,
                c.upc,
                c.buffer_kib,
                c.max_read_speed_x().map(|x| format!("{x:.0}x")).unwrap_or_else(|| "?".into())
            );
        }
        if let Some(e) = &d.error {
            println!("    {e}");
        }
    }
    println!("{} optical drive(s)", drives.len());
    Ok(())
}

/// TEST UNIT READY + READ TOC only (what the GUI does on WM_DEVICECHANGE).
fn quick(drive: &str) -> Res {
    let q = if drive == "sim" {
        lime_rip::media::quick_disc_from(&mut lime_ops::rip::demo_drive())?
    } else {
        #[cfg(windows)]
        {
            lime_rip::media::quick_disc(drive.trim_end_matches([':', '\\']).chars().last().unwrap_or('?'))?
        }
        #[cfg(not(windows))]
        None
    };
    match q {
        None => println!("no disc"),
        Some(q) => println!(
            "{}: {} audio track(s), {}{}  MusicBrainz {}  AccurateRip {}",
            q.drive.display_name(),
            q.audio_tracks,
            lime_rip::toc::format_time(q.audio_frames),
            if q.has_data { " (+ data track)" } else { "" },
            q.ids.musicbrainz,
            q.ids.accuraterip.display()
        ),
    }
    Ok(())
}

/// Drive capability detection (read-only on the disc) → drive database.
fn probe(drive: &str, quick: bool, save: bool) -> Res {
    let po = if quick { lime_rip::profile::ProbeOptions::report_only() } else { Default::default() };
    let dbp = lime_ops::rip::pipeline::drive_db_path();
    let mut dbs = lime_rip::profile::DriveDb::load(&dbp).unwrap_or_default();
    with_disc(drive, &mut |s| {
        let p = s.probe(&po)?;
        println!("{}", p.drive.display_name());
        println!("  {}", p.summary_line());
        if let Some(f) = &p.features {
            println!("  GET CONFIGURATION: profile {:#06x}, {} features, CD Read C2 {} CD-Text {}", f.current_profile, f.codes.len(), f.cd_read_c2, f.cd_read_cd_text);
        }
        println!("  recommended: {}", p.recommendation_text());
        for n in &p.notes {
            println!("    - {n}");
        }
        if save {
            dbs.set_profile(p);
        }
        Ok(())
    })?;
    if save {
        dbs.save(&dbp)?;
        println!("saved to {}", dbp.display());
    }
    Ok(())
}

/// Check .sfv / .md5 / .sha256 files and FLAC MD5s of a rip folder.
fn verify(dir: &str) -> Res {
    let rep = lime_ops::rip::pipeline::verify_folder(Path::new(dir), &mut |i, n, p| {
        if i < n {
            eprint!("\r  {i}/{n} {}            ", p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
        }
    })?;
    eprintln!();
    print!("{}", rep.render());
    if !rep.all_ok() {
        return Err("verification failed".into());
    }
    Ok(())
}

/// Run `f` on the inspected disc in `drive` ("sim" = the demo disc).
fn with_disc(drive: &str, f: &mut dyn FnMut(&mut dyn Disc) -> Res) -> Res {
    if drive == "sim" {
        let mut s = lime_ops::rip::inspect(lime_ops::rip::demo_drive())?;
        return f(&mut s);
    }
    #[cfg(windows)]
    {
        let mut s = lime_ops::rip::inspect(lime_ops::rip::open_drive(drive)?)?;
        f(&mut s)
    }
    #[cfg(not(windows))]
    {
        let _ = f;
        Err(format!("no drive support on this platform ({drive})").into())
    }
}

/// What the commands need from a rip session, object-safe.
trait Disc {
    fn info(&self) -> &lime_rip::session::DiscInfo;
    fn probe(&mut self, o: &lime_rip::profile::ProbeOptions) -> Res<lime_rip::profile::DriveProfile>;
}

impl<D: lime_rip::CdDrive> Disc for lime_rip::RipSession<D> {
    fn info(&self) -> &lime_rip::session::DiscInfo {
        lime_rip::RipSession::info(self)
    }
    fn probe(&mut self, o: &lime_rip::profile::ProbeOptions) -> Res<lime_rip::profile::DriveProfile> {
        let toc = lime_rip::RipSession::info(self).toc.clone();
        Ok(lime_rip::profile::probe_drive(self.drive_mut(), &toc, o, &lime_rip::CancelToken::new())?)
    }
}
