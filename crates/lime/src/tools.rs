//! Library tools wired to `lime-ops`: Find Duplicates, Show Dead Tracks,
//! Analyze Loudness, Organize Library (+ undo), library XML import/export,
//! Sync to Folder, Sync iPod. (Song Info saving and CD import live in their
//! dialogs but use the same background-job mechanism.)
//!
//! Background work: [`run_bg`] opens its own database connection on a
//! worker thread, runs the job, and queues a completion closure that runs on
//! the UI thread (`WM_APP_JOB`). Progress text goes through [`set_progress`]
//! and is shown in the status bar by the poll timer.

use crate::app::{self, WM_APP_JOB};
use crate::sidebar;
use crate::win::{self, ui};
use lime_db::{Db, DupOptions};
use std::path::PathBuf;
use std::sync::Mutex;

type Done = Box<dyn FnOnce() + Send>;

static DONE: Mutex<Vec<Done>> = Mutex::new(Vec::new());
static PROGRESS: Mutex<Option<String>> = Mutex::new(None);

pub const JOB_DONE: usize = 1;

/// Update the status-bar note from a worker thread.
pub fn set_progress(s: String) {
    *PROGRESS.lock().unwrap() = Some(s);
}

/// Run `work` on a worker thread with its own database connection. The
/// closure it returns runs on the UI thread afterwards. `note` is shown in
/// the status bar meanwhile.
pub fn run_bg<F>(note: &str, work: F)
where
    F: FnOnce(&mut Db) -> Done + Send + 'static,
{
    app::set_busy(Some(note.to_string()));
    let main = ui(|u| u.main) as isize;
    let path = app::db_path();
    std::thread::Builder::new()
        .name("lime job".into())
        .spawn(move || {
            let done: Done = match Db::open(&path) {
                Ok(mut db) => work(&mut db),
                Err(e) => {
                    let m = format!("Could not open the library database:\n{e}");
                    Box::new(move || win::message_box(&m))
                }
            };
            DONE.lock().unwrap().push(Box::new(move || {
                app::set_busy(None);
                done();
            }));
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(main as _, WM_APP_JOB, JOB_DONE, 0) };
        })
        .expect("spawn job thread");
}

/// UI thread: run queued completions.
pub fn on_job(_kind: usize) {
    loop {
        let next = {
            let mut q = DONE.lock().unwrap();
            if q.is_empty() {
                None
            } else {
                Some(q.remove(0))
            }
        };
        match next {
            Some(f) => f(),
            None => break,
        }
    }
}

/// Poll timer: copy worker progress into the status bar.
pub fn poll() {
    // Background loudness measuring note.
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let g = crate::loudscan::note_gen();
    if SEEN.swap(g, std::sync::atomic::Ordering::Relaxed) != g {
        win::refresh_status();
    }
    if let Some(p) = PROGRESS.lock().unwrap().take() {
        if app::with(|a| a.busy.is_some()).unwrap_or(false) {
            app::with(|a| a.busy = Some(p));
            win::refresh_status();
        }
    }
}

pub fn busy() -> bool {
    if app::with(|a| a.busy.is_some()).unwrap_or(false) {
        win::message_box("Another library task is still running. Please wait for it to finish.");
        return true;
    }
    false
}

/// Refresh everything that shows library data.
pub fn refresh_all() {
    sidebar::rebuild();
    crate::browser::reload_panes();
    app::reload_view(true);
    crate::grid::reload();
    crate::slsk::wish::library_changed(); // wish: a found album may be complete now
}

// ----------------------------------------------------------- duplicates --

pub fn find_duplicates() {
    let groups = app::with(|a| a.db.find_duplicates(DupOptions { same_album: false, duration_tolerance_ms: Some(3000) })).and_then(|r| r.ok()).unwrap_or_default();
    if groups.is_empty() {
        win::info("No duplicate songs found.");
        return;
    }
    let ids: Vec<i64> = groups.into_iter().flatten().collect();
    sidebar::show_temp("Duplicates", ids);
}

// ------------------------------------------------------------ dead tracks --

pub fn dead_tracks() {
    if busy() {
        return;
    }
    run_bg("Looking for missing files…", |db| {
        let ids = db.dead_tracks().unwrap_or_default();
        Box::new(move || {
            if ids.is_empty() {
                win::info("Every song's file was found.");
            } else {
                sidebar::show_temp("Dead Tracks", ids);
            }
        })
    });
}

// --------------------------------------------------------------- loudness --

pub fn analyze_loudness() {
    if busy() {
        return;
    }
    let ids = app::with(|a| lime_ops::analyze::missing_ids(&a.db).unwrap_or_default()).unwrap_or_default();
    if ids.is_empty() {
        win::info("Every song already has ReplayGain information.");
        return;
    }
    if !win::confirm(&format!(
        "Analyze the loudness of {} songs without ReplayGain information?\n\nThe results are stored in the library (the files are not changed) and used by volume leveling.",
        ids.len()
    )) {
        return;
    }
    run_bg(&format!("Analyzing loudness of {} songs…", ids.len()), move |db| {
        let res = lime_ops::analyze::analyze_and_store(db, &ids, &|done, total| set_progress(format!("Analyzing loudness… {done} of {total} albums")));
        Box::new(move || {
            match res {
                Ok(r) => {
                    let ok = r.iter().filter(|t| t.result.is_ok()).count();
                    let failed = r.len() - ok;
                    let mut m = format!("Stored ReplayGain values for {ok} songs.");
                    if failed > 0 {
                        m.push_str(&format!("\n{failed} songs could not be analyzed."));
                    }
                    win::info(&m);
                }
                Err(e) => win::message_box(&format!("Loudness analysis failed:\n{e}")),
            }
            app::reload_view(true);
        })
    });
}

// --------------------------------------------------------------- organize --

pub fn journal_dir() -> PathBuf {
    crate::settings::Settings::dir().join("organize-journals")
}

pub fn organize() {
    if busy() {
        return;
    }
    if app::is_scanning() {
        win::message_box("The library is being updated. Try again when the scan has finished.");
        return;
    }
    let folders = app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default();
    let Some(root) = folders.first().cloned() else {
        win::message_box("Add a library folder first.");
        return;
    };
    let mut msg = format!("Organize Library moves song files inside\n\n    {root}\n\ninto Artist\\Album\\## Title folders and file names.\n\nA preview is computed first. Continue?");
    if folders.len() > 1 {
        msg.push_str(&format!("\n\n(Only the first library folder is organized; files in the other {} folders are skipped.)", folders.len() - 1));
    }
    if !win::confirm(&msg) {
        return;
    }
    run_bg("Organize: planning…", move |db| {
        let ids = lime_ops::all_track_ids(db).unwrap_or_default();
        let plan = lime_ops::organize::plan(db, &ids, &lime_organize::Options::new(PathBuf::from(&root)));
        Box::new(move || match plan {
            Ok(p) => confirm_organize(p),
            Err(e) => win::message_box(&format!("Could not plan the organize run:\n{e}")),
        })
    });
}

fn confirm_organize(plan: lime_organize::Plan) {
    let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
    for s in &plan.skipped {
        *reasons.entry(format!("{:?}", s.reason)).or_default() += 1;
    }
    let skipped = if reasons.is_empty() { "none".to_string() } else { reasons.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ") };
    if plan.moves.is_empty() {
        win::info(&format!("Nothing to move. The library folder is already organized.\n\nSkipped: {skipped}"));
        return;
    }
    let examples: String = plan.moves.iter().take(5).map(|m| format!("  {}\n    \u{2192} {}\n", m.from.display(), m.to.display())).collect();
    let msg = format!(
        "{} files will be moved.\nSkipped: {skipped}\n\nFor example:\n{examples}\nAn undo journal is saved; Library \u{25B8} Undo Last Organize reverses the run.\n\nMove the files now?",
        plan.moves.len()
    );
    if !win::confirm(&msg) {
        return;
    }
    app::with(|a| a.suspend_scan = true);
    let jp = lime_ops::organize::default_journal_path(&journal_dir());
    let _ = std::fs::create_dir_all(journal_dir());
    run_bg(&format!("Organize: moving {} files…", plan.moves.len()), move |db| {
        let res = lime_ops::organize::execute(db, &plan, Some(&jp));
        Box::new(move || {
            app::resume_scans();
            refresh_all();
            match res {
                Ok((rep, updated)) => {
                    let mut msg = format!("Moved {} files ({updated} library entries updated).", rep.done.len());
                    if !rep.failed.is_empty() {
                        msg.push_str(&format!("\n\n{} could not be moved:\n", rep.failed.len()));
                        for (m, e) in rep.failed.iter().take(8) {
                            msg.push_str(&format!("{}: {e}\n", m.from.display()));
                        }
                    }
                    if let Some(e) = rep.journal_error {
                        msg.push_str(&format!("\n\nThe undo journal could not be saved: {e}"));
                    }
                    win::info(&msg);
                }
                Err(e) => win::message_box(&format!("Organize failed:\n{e}")),
            }
        })
    });
}

fn last_journal() -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(journal_dir())
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("organize-")))
        .collect();
    v.sort();
    v.pop()
}

pub fn undo_organize() {
    if busy() {
        return;
    }
    let Some(path) = last_journal() else {
        win::info("There is no organize run to undo.");
        return;
    };
    let journal = match lime_organize::load_journal(&path) {
        Ok(j) => j,
        Err(e) => {
            win::message_box(&format!("Could not read the undo journal:\n{e}"));
            return;
        }
    };
    let when = crate::columns::fmt_date(Some(journal.created as i64));
    if !win::confirm(&format!("Undo the organize run of {when}?\n\n{} files will be moved back.", journal.entries.len())) {
        return;
    }
    app::with(|a| a.suspend_scan = true);
    run_bg("Undoing organize…", move |db| {
        let res = lime_ops::organize::undo(db, &journal);
        Box::new(move || {
            let _ = std::fs::rename(&path, path.with_extension("undone"));
            app::resume_scans();
            refresh_all();
            match res {
                Ok((r, updated)) => {
                    let mut msg = format!("Restored {} files ({updated} library entries updated).", r.restored.len());
                    if !r.failed.is_empty() {
                        msg.push_str(&format!("\n\n{} could not be restored:\n", r.failed.len()));
                        for (e, err) in r.failed.iter().take(8) {
                            msg.push_str(&format!("{}: {err}\n", e.to.display()));
                        }
                    }
                    win::info(&msg);
                }
                Err(e) => win::message_box(&format!("Undo failed:\n{e}")),
            }
        })
    });
}

// ------------------------------------------------------ library XML import --

pub fn import_library_xml() {
    if busy() {
        return;
    }
    let owner = ui(|u| u.main);
    let Some(xml) = crate::dialogs::open_file(owner, "Library XML file (*.xml)\0*.xml\0All files\0*.*\0\0") else { return };
    if !win::confirm(&format!(
        "Import the library file\n\n    {}\n\ninto your Lime library?\n\nPlaylists, play counts and ratings from the library XML file are added or updated; songs whose files are missing are recorded from the XML.",
        xml.display()
    )) {
        return;
    }
    app::with(|a| a.suspend_scan = true);
    run_bg("Importing library file…", move |db| {
        let res = lime_ops::library_xml::import_library_xml_file(db, &xml, &lime_ops::library_xml::LibraryXmlImportOptions::default());
        Box::new(move || {
            app::resume_scans();
            refresh_all();
            match res {
                Ok(s) => {
                    let r = &s.report;
                    let mut m = format!(
                        "Library file import finished.\n\nTracks: {} in the XML, {} found on disk, {} remapped, {} missing\n  added {}, updated {} ({} read from tags, {} from the XML only)\n\nPlaylists: {} created, {} updated, {} folders\n  smart: {} converted, {} stored as static lists, {} rules kept unevaluated",
                        r.tracks_total,
                        r.tracks_found,
                        r.tracks_remapped,
                        r.tracks_missing,
                        s.tracks_added,
                        s.tracks_updated,
                        s.tracks_from_tags,
                        s.tracks_from_xml,
                        s.playlists_created,
                        s.playlists_updated,
                        r.folders,
                        s.smart_converted,
                        s.smart_as_static,
                        s.smart_rules_unsupported
                    );
                    if !s.notes.is_empty() {
                        m.push_str("\n\nNotes:\n");
                        for n in s.notes.iter().take(10) {
                            m.push_str(n);
                            m.push('\n');
                        }
                        if s.notes.len() > 10 {
                            m.push_str(&format!("… and {} more", s.notes.len() - 10));
                        }
                    }
                    win::info(&m);
                }
                Err(e) => win::message_box(&format!("The library file import failed:\n{e}")),
            }
        })
    });
}

pub fn export_library_xml() {
    if busy() {
        return;
    }
    let owner = ui(|u| u.main);
    let Some(path) = crate::dialogs::save_file(owner, "Library XML file (*.xml)\0*.xml\0\0", "Lime Library.xml") else { return };
    run_bg("Exporting library file…", move |db| {
        let res = lime_ops::library_xml::export_library_xml_file(db, &path);
        Box::new(move || match res {
            Ok((t, p)) => win::info(&format!("Exported {t} songs and {p} playlists to\n{}", path.display())),
            Err(e) => win::message_box(&format!("Export failed:\n{e}")),
        })
    });
}

// ------------------------------------------------------------------- sync --

/// Sync to a folder (phone / player mounted as a drive) with the fit
/// planner: opens the Sync dialog for the chosen folder.
pub fn sync_folder() {
    if busy() {
        return;
    }
    let Some(dest) = win::pick_folder("Choose the folder to sync to (e.g. a phone or player mounted as a drive)") else { return };
    crate::dialogs::sync::open(crate::dialogs::sync::Target::Folder(PathBuf::from(dest)));
}

/// User-facing text for a sync error.
pub fn sync_error(e: &lime_ops::Error) -> String {
    match e {
        lime_ops::Error::NeedsHash58Key(name) => format!(
            "{name} protects its music database with a device-specific signature (hash58), and the device's FireWire GUID needed to sign it could not be read (no SysInfoExtended file, no FirewireGuid in SysInfo, and the device did not answer the identification query).

Nothing was written to the iPod. Reconnecting it in disk mode usually lets Lime read the GUID."
        ),
        e => format!("Sync failed:
{e}"),
    }
}

/// Let the user pick one of the database backups of `dev` and restore it
/// after confirming. True when a backup was restored.
pub fn restore_ipod_db(dev: &lime_ipod::DeviceInfo) -> bool {
    use lime_ops::ipod_backup;
    let Some(root) = ipod_backup::default_root() else {
        win::message_box("%LOCALAPPDATA% is not set, so Lime cannot find its iPod backups.");
        return false;
    };
    let list = ipod_backup::list_backups(&root, dev);
    if list.is_empty() {
        win::info(&format!(
            "There are no database backups of {} yet.\n\nLime backs up the iPod's database automatically before every sync.",
            dev.display_name()
        ));
        return false;
    }
    let describe = |b: &ipod_backup::BackupInfo| {
        let songs = match b.song_count {
            Some(1) => "1 song".to_string(),
            Some(n) => format!("{n} songs"),
            None => "song count unknown".to_string(),
        };
        let why = if b.reason == "before restore" { ", taken before a restore" } else { "" };
        format!("{} ({songs}{why})", crate::columns::fmt_date(Some(b.created_unix)))
    };
    let names: Vec<String> = list.iter().map(describe).collect();
    let Some(i) = win::choose(&names) else { return false };
    let b = &list[i];
    if !win::confirm(&format!(
        "Restore the database of {} from the backup of {}?\n\nThe iPod's song list, playlists, play counts and artwork database go back to how they were then. No music files are deleted: songs copied to the iPod after that backup stay on it but are not listed until you sync again.\n\nThe current database is backed up first, so this can be undone.",
        dev.display_name(),
        describe(b)
    )) {
        return false;
    }
    match ipod_backup::restore(&root, dev, b) {
        Ok(rep) => {
            win::info(&format!("The iPod database was restored ({} files).\n\nEject the iPod before unplugging it.", rep.restored.len()));
            true
        }
        Err(e) => {
            win::message_box(&format!("The iPod database was not restored.\n\n{e}"));
            false
        }
    }
}

/// Detect a connected iPod and offer to restore one of its database backups.
pub fn restore_ipod() {
    if busy() {
        return;
    }
    let devices = lime_ipod::device::detect_devices();
    if devices.is_empty() {
        win::info("No iPod was found.\n\nConnect the iPod and enable disk mode so it appears as a drive, then try again.");
        return;
    }
    let dev = if devices.len() == 1 {
        devices.into_iter().next().unwrap()
    } else {
        let names: Vec<String> = devices.iter().map(|d| format!("{} ({})", d.display_name(), d.root.display())).collect();
        match win::choose(&names) {
            Some(i) => devices.into_iter().nth(i).unwrap(),
            None => return,
        }
    };
    restore_ipod_db(&dev);
}

/// Detect a connected iPod and open the Sync dialog for it.
pub fn sync_ipod() {
    if busy() {
        return;
    }
    let devices = lime_ipod::device::detect_devices();
    if devices.is_empty() {
        win::info("No iPod was found.

Connect the iPod and enable disk mode so it appears as a drive, then try again.");
        return;
    }
    let dev = if devices.len() == 1 {
        devices.into_iter().next().unwrap()
    } else {
        let names: Vec<String> = devices.iter().map(|d| format!("{} ({})", d.display_name(), d.root.display())).collect();
        match win::choose(&names) {
            Some(i) => devices.into_iter().nth(i).unwrap(),
            None => return,
        }
    };
    if let lime_ipod::Writability::ReadOnly(why) = &dev.capabilities.writability {
        win::message_box(&format!("{} cannot be synced: {why}", dev.display_name()));
        return;
    }
    if dev.capabilities.writability == lime_ipod::Writability::NeedsHash58Key {
        win::message_box(&sync_error(&lime_ops::Error::NeedsHash58Key(dev.display_name())));
        return;
    }
    crate::dialogs::sync::open(crate::dialogs::sync::Target::Ipod(Box::new(dev)));
}
