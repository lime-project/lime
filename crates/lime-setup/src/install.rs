//! Install, upgrade and uninstall — shared by the wizard and silent mode.
//!
//! Upgrades are done file by file with a rollback: new files are written to
//! a staging folder inside the install folder (same volume), then each old
//! file is renamed to `*.lime-old` and the new one renamed into place. Any
//! failure puts every old file back. User data (`%APPDATA%\Lime`) is never
//! touched by an install; the uninstaller removes it only when asked, and
//! never anything outside the files it installed (no music, ever).

use crate::env;
use crate::payload::{safe_name, Payload};
use crate::sys::{self, Key, Victim};
use lime_update::install::{InstallInfo, Options};
use lime_update::version::Version;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const UNINSTALLER: &str = "uninstall.exe";
pub const STAGING: &str = ".lime-setup-new";
pub const OLD_SUFFIX: &str = ".lime-old";
pub const SHORTCUT: &str = "Lime.lnk";
pub const PUBLISHER: &str = "The Lime project";
/// Per-type registration for "Open audio files with Lime": extension,
/// ProgID, friendly type name, icon resource id in Lime.exe
/// (`crates/lime/src/filetype_icons.rs`, "Lime.exe,-<id>").
pub const FILE_TYPES: &[(&str, &str, &str, u16)] = &[
    (".flac", "Lime.FLAC", "FLAC audio", 101),
    (".mp3", "Lime.MP3", "MP3 audio", 102),
    (".m4a", "Lime.M4A", "MPEG-4 audio (M4A)", 103),
    (".aac", "Lime.AAC", "AAC audio", 104),
    (".ogg", "Lime.OGG", "Ogg Vorbis audio", 105),
    (".opus", "Lime.OPUS", "Opus audio", 106),
    (".wav", "Lime.WAV", "WAV audio", 107),
    (".aiff", "Lime.AIFF", "AIFF audio", 108),
    (".aif", "Lime.AIFF", "AIFF audio", 108),
    (".wv", "Lime.WV", "WavPack audio", 109),
    (".ape", "Lime.APE", "Monkey's Audio (APE)", 110),
    (".cue", "Lime.CUE", "Cue sheet", 111),
    (".m3u", "Lime.M3U", "M3U playlist", 112),
    (".m3u8", "Lime.M3U8", "M3U8 playlist", 112),
    (".pls", "Lime.PLS", "PLS playlist", 112),
];
/// The single ProgID of earlier versions (removed on upgrade/uninstall).
pub const PROG_ID: &str = "Lime.AudioFile";
/// `RegisteredApplications` value name (also `ms-settings:defaultapps?registeredAppUser=`).
pub const REGISTERED_APP: &str = "Lime";

/// Everything outside the install folder that an install touches.
#[derive(Debug, Clone)]
pub struct Target {
    pub dir: PathBuf,
    pub start_menu: PathBuf,
    pub desktop: PathBuf,
    pub uninstall_key: String,
    pub classes_key: String,
    /// HKCU root of `RegisteredApplications` and `Lime\Capabilities`.
    pub software_key: String,
    pub data_dirs: [PathBuf; 2],
    /// The folder is outside the user's private profile area: give it (and
    /// install.json) a protected owner-only DACL instead of inheriting e.g.
    /// "Authenticated Users: Modify" from a drive root.
    pub protect: bool,
}

/// Is `dir` inside `root` (textually, after making both absolute; any `..`
/// counts as outside)?
pub fn is_within(dir: &Path, root: &Path) -> bool {
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let n = |p: &Path| p.display().to_string().replace('/', "\\").trim_end_matches('\\').to_lowercase() + "\\";
    n(dir).starts_with(&n(root))
}

impl Target {
    pub fn for_dir(dir: PathBuf) -> Target {
        Target {
            protect: !is_within(&dir, &env::private_root()),
            dir,
            start_menu: env::start_menu_dir(),
            desktop: env::desktop_dir(),
            uninstall_key: env::uninstall_key(),
            classes_key: env::classes_key(),
            software_key: env::software_key(),
            data_dirs: env::data_dirs(),
        }
    }
}

#[derive(Debug)]
pub enum Fail {
    /// A newer version is installed and `/force` was not given.
    Downgrade { installed: String, ours: String },
    /// Lime keeps running from the install folder.
    Running(Vec<String>),
    Io(String),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Downgrade { installed, ours } => write!(f, "Lime {installed} is already installed, which is newer than this setup ({ours}). Uninstall it first, or run setup with /force."),
            Fail::Running(p) => write!(f, "Lime is still running ({}). Close it and try again.", p.join(", ")),
            Fail::Io(e) => write!(f, "{e}"),
        }
    }
}

impl Fail {
    pub fn exit_code(&self) -> i32 {
        match self {
            Fail::Downgrade { .. } => 2,
            Fail::Running(_) => 3,
            Fail::Io(_) => 1,
        }
    }
}

fn io<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> Fail {
    move |e| Fail::Io(format!("{what}: {e}"))
}

/// install.json as this installer writes it: lime-update's [`InstallInfo`]
/// plus the SHA-256 of every installed file (the uninstaller deletes only
/// files that still match). Lime's updater ignores the extra field.
#[derive(Debug, Clone, Default)]
pub struct Record {
    pub info: InstallInfo,
    /// file name → lower-case hex SHA-256 (empty for installs made before
    /// hashes were recorded).
    pub sha256: BTreeMap<String, String>,
}

pub const HASHES_KEY: &str = "sha256";

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

impl Record {
    /// Parse install.json (a UTF-8 BOM, e.g. from an editor, is tolerated).
    pub fn parse(bytes: &[u8]) -> Option<Record> {
        let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let v: serde_json::Value = serde_json::from_slice(b).ok()?;
        let sha256 = v
            .get(HASHES_KEY)
            .and_then(|m| m.as_object())
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_ascii_lowercase()))).collect())
            .unwrap_or_default();
        let info: InstallInfo = serde_json::from_value(v).ok()?;
        Some(Record { info, sha256 })
    }

    pub fn load(dir: &Path) -> Option<Record> {
        Record::parse(&std::fs::read(InstallInfo::path(dir)).ok()?)
    }

    pub fn to_json(&self) -> String {
        let mut v = serde_json::to_value(&self.info).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.insert(HASHES_KEY.into(), serde_json::to_value(&self.sha256).unwrap_or_default());
        }
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }
}

/// The version installed in `dir` (install.json), if any.
pub fn installed(dir: &Path) -> Option<InstallInfo> {
    Record::load(dir).map(|r| r.info)
}

/// Install folder of an existing per-user install (registry entry).
pub fn registered_dir(uninstall_key: &str) -> Option<PathBuf> {
    let k = Key::open(uninstall_key)?;
    let d = k.get_str("InstallLocation")?;
    let p = PathBuf::from(d);
    installed(&p).map(|_| p)
}

/// Refuse to replace a newer install unless forced.
pub fn check_downgrade(dir: &Path, ours: &str, force: bool) -> Result<Option<InstallInfo>, Fail> {
    let cur = installed(dir);
    if let Some(i) = &cur {
        if let (Ok(a), Ok(b)) = (Version::parse(&i.version), Version::parse(ours)) {
            if a > b && !force {
                return Err(Fail::Downgrade { installed: i.version.clone(), ours: ours.to_string() });
            }
        }
    }
    Ok(cur)
}

/// Remove leftovers of an interrupted earlier run: the staging folder and
/// `<name>.lime-old` for the program files we know (`names`) — never other
/// `*.lime-old` files, links or folders.
fn clean_leftovers(dir: &Path, names: &[String]) {
    // remove_dir_all removes a junction itself, never what it points to.
    let _ = std::fs::remove_dir_all(dir.join(STAGING));
    let Some(canon) = sys::canonical_dir(dir) else { return };
    for n in names.iter().filter(|n| safe_name(n)) {
        let old = format!("{n}{OLD_SUFFIX}");
        if let Ok(Some(v)) = Victim::open(&dir.join(&old), &canon) {
            let _ = v.delete();
        }
    }
}

/// Delete program file `name` from `dir` only if it is a plain file
/// directly inside the install folder (no junction / symlink / hard-to-see
/// redirection) and its content is exactly what we installed (`sha256`).
/// `sha256 == None` (installs from before hashes were recorded) is only
/// allowed for our own fixed file names ([`KNOWN_FILES`]).
fn remove_verified(dir: &Path, canon: &str, name: &str, sha256: Option<&str>) -> Result<(), String> {
    if !safe_name(name) {
        return Err("not a plain file name; left alone".into());
    }
    let Some(mut v) = Victim::open(&dir.join(name), canon)? else { return Ok(()) };
    match sha256 {
        Some(want) => {
            let got = v.sha256_hex().map_err(|e| e.to_string())?;
            if !got.eq_ignore_ascii_case(want) {
                return Err("changed since it was installed; left alone".into());
            }
        }
        None if is_known(name) => {}
        None => return Err("not recorded by the installer; left alone".into()),
    }
    v.delete().map_err(|e| e.to_string())
}

/// Files to remove for an install record: hash-verified when hashes were
/// recorded, else (older installs / no install.json) only our fixed names.
fn removal_list(rec: Option<&Record>) -> Vec<(String, Option<String>)> {
    match rec {
        Some(r) if !r.sha256.is_empty() => r.sha256.iter().map(|(n, h)| (n.clone(), Some(h.clone()))).collect(),
        Some(r) => r.info.files.iter().filter(|f| is_known(f)).map(|f| (f.clone(), None)).collect(),
        None => EXE_FILES.iter().chain(LEGACY_FILES).map(|f| (f.to_string(), None)).collect(),
    }
}

/// A folder that is neither empty nor a Lime install (only our staging
/// leftovers count as empty).
pub fn is_foreign(dir: &Path) -> bool {
    dir.is_dir()
        && Record::load(dir).is_none()
        && std::fs::read_dir(dir).map(|rd| rd.flatten().any(|e| e.file_name() != STAGING)).unwrap_or(true)
}

/// Protect a folder outside the profile (see [`Target::protect`]).
fn protect(t: &Target, p: &Path) -> Result<(), Fail> {
    if !t.protect {
        return Ok(());
    }
    match sys::protect(p) {
        Ok(()) => {
            env::log(&format!("protected {}: {}", p.display(), sys::dacl_sddl(p).unwrap_or_default()));
            Ok(())
        }
        // FAT/exFAT volumes have no ACLs at all.
        Err(e) if e.contains("not supported") => {
            env::log(&format!("warning: {e}"));
            Ok(())
        }
        Err(e) => Err(Fail::Io(format!("could not restrict access to {}: {e}", p.display()))),
    }
}

fn old_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(OLD_SUFFIX);
    PathBuf::from(s)
}

/// Swap staged files into `dir`; on failure put everything back.
fn swap_in(dir: &Path, names: &[String]) -> Result<(), Fail> {
    let staging = dir.join(STAGING);
    // (target, had an old file)
    let mut done: Vec<(PathBuf, bool)> = Vec::new();
    let mut err = None;
    for n in names {
        let target = dir.join(n);
        // symlink_metadata: a (dangling) link counts as existing too.
        let had_old = std::fs::symlink_metadata(&target).is_ok();
        if had_old {
            if let Err(e) = std::fs::rename(&target, old_name(&target)) {
                err = Some(format!("{n}: {e}"));
                break;
            }
        }
        if let Err(e) = std::fs::rename(staging.join(n), &target) {
            if had_old {
                let _ = std::fs::rename(old_name(&target), &target);
            }
            err = Some(format!("{n}: {e}"));
            break;
        }
        done.push((target, had_old));
    }
    if let Some(e) = err {
        env::log(&format!("swap failed ({e}); rolling back {} files", done.len()));
        for (t, had_old) in done.into_iter().rev() {
            let _ = std::fs::remove_file(&t);
            if had_old {
                let _ = std::fs::rename(old_name(&t), &t);
            }
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Fail::Io(format!("could not replace the program files ({e}); the previous version was restored")));
    }
    Ok(())
}

pub struct Progress<'a>(pub &'a mut dyn FnMut(f32, &str));

impl Progress<'_> {
    fn step(&mut self, f: f32, s: &str) {
        (self.0)(f, s);
    }
}

/// Install / upgrade `payload` into `t.dir`. The caller has already made
/// sure Lime is not running from there.
pub fn install(p: &Payload, t: &Target, options: &Options, force: bool, prog: &mut Progress) -> Result<InstallInfo, Fail> {
    let dir = &t.dir;
    env::log(&format!("install {} into {} (options {:?}, force {force})", p.info.version, dir.display(), options));
    let previous = check_downgrade(dir, &p.info.version, force)?;
    let prev_rec = Record::load(dir);
    // Never share a folder with someone else's files (the uninstaller and
    // leftover cleanup must not have anything else to get wrong).
    if prev_rec.is_none() && is_foreign(dir) && !force {
        return Err(Fail::Io(format!("{} is not empty and is not a Lime install folder. Choose an empty folder (or run setup with /force).", dir.display())));
    }
    std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    protect(t, dir)?;
    let mut known: Vec<String> = p.files.iter().map(|f| f.0.clone()).chain([UNINSTALLER.to_string()]).collect();
    if let Some(r) = &prev_rec {
        known.extend(r.info.files.iter().cloned());
    }
    clean_leftovers(dir, &known);

    // 1. Stage every file (the slow part).
    let staging = dir.join(STAGING);
    std::fs::create_dir_all(&staging).map_err(io("creating the staging folder"))?;
    let total = p.total_size().max(1) as f64;
    let mut written = 0u64;
    let mut names = Vec::new();
    let mut hashes = BTreeMap::new();
    let all = p.files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).chain(std::iter::once((UNINSTALLER, p.stub.as_slice())));
    for (n, b) in all {
        if !safe_name(n) {
            return Err(Fail::Io(format!("bad file name in payload: {n}")));
        }
        prog.step((written as f64 / total * 0.75) as f32, &format!("Copying {n}\u{2026}"));
        let dst = staging.join(n);
        // Write in chunks so progress moves for the big exe.
        use std::io::Write;
        let mut f = std::fs::File::create(&dst).map_err(io(format!("writing {n}")))?;
        for c in b.chunks(1 << 20) {
            f.write_all(c).map_err(io(format!("writing {n}")))?;
            written += c.len() as u64;
            prog.step((written as f64 / total * 0.75) as f32, &format!("Copying {n}\u{2026}"));
        }
        f.sync_all().map_err(io(format!("writing {n}")))?;
        names.push(n.to_string());
        hashes.insert(n.to_string(), hex(&Sha256::digest(b)));
    }

    // 2. Back up the library database (Lime is closed, so a file copy is
    //    consistent), then swap into place (rollback on failure).
    prog.step(0.76, "Backing up your library database\u{2026}");
    match backup_library(t, previous.as_ref().map(|i| i.version.as_str()).unwrap_or("new")) {
        Ok(Some(p)) => env::log(&format!("library backup: {}", p.display())),
        Ok(None) => {}
        Err(e) => return Err(Fail::Io(format!("could not back up the library database ({e}); nothing was changed"))),
    }
    prog.step(0.78, "Replacing program files\u{2026}");
    swap_in(dir, &names)?;

    // 3. install.json, obsolete files of the previous version.
    let mut info = InstallInfo {
        version: p.info.version.clone(),
        channel: if p.info.channel.is_empty() { lime_update::CHANNEL.into() } else { p.info.channel.clone() },
        install_dir: dir.display().to_string(),
        installed_at: lime_update::now_utc(),
        options: options.clone(),
        files: names.clone(),
        ..Default::default()
    };
    if let (Some(rec), Some(canon)) = (&prev_rec, sys::canonical_dir(dir)) {
        for (f, h) in removal_list(Some(rec)).into_iter().filter(|(f, _)| !names.contains(f)) {
            if let Err(e) = remove_verified(dir, &canon, &f, h.as_deref()) {
                env::log(&format!("obsolete {f}: {e}"));
            }
        }
    }
    let ij = InstallInfo::path(dir);
    let tmp = ij.with_extension("json.tmp");
    let rec = Record { info: info.clone(), sha256: hashes };
    std::fs::write(&tmp, rec.to_json()).and_then(|_| std::fs::rename(&tmp, &ij)).map_err(io("writing install.json"))?;
    protect(t, &ij)?;

    // 4. Shortcuts and file associations.
    prog.step(0.85, "Creating shortcuts\u{2026}");
    let exe = dir.join("Lime.exe");
    let mut warn = Vec::new();
    for (on, folder) in [(options.start_menu, &t.start_menu), (options.desktop, &t.desktop)] {
        let lnk = folder.join(SHORTCUT);
        if on {
            if let Err(e) = sys::create_shortcut(&lnk, &exe, "Lime music manager") {
                warn.push(e);
            }
        } else {
            let _ = std::fs::remove_file(&lnk);
        }
    }
    let had_assoc = previous.as_ref().is_some_and(|p| p.options.assoc);
    if options.assoc {
        if let Err(e) = register_assoc(t, &exe) {
            warn.push(format!("file associations: {e}"));
        }
    } else if had_assoc {
        unregister_assoc(t);
    }
    if options.assoc || had_assoc {
        sys::notify_assoc_changed();
    }

    // 5. Apps & features entry.
    prog.step(0.93, "Registering the uninstaller\u{2026}");
    let size_kb = (p.total_size() / 1024) as u32;
    write_uninstall_entry(t, &info, size_kb).map_err(io("registering the uninstaller"))?;

    // 6. Done: drop the old files.
    clean_leftovers(dir, &known);
    for w in &warn {
        env::log(&format!("warning: {w}"));
    }
    info.files = names;
    prog.step(1.0, "Done");
    env::log(&format!("installed {} into {}", info.version, dir.display()));
    Ok(info)
}

/// Library backups kept in `%APPDATA%\Lime\backups`.
pub const KEEP_BACKUPS: usize = 3;

/// Copy `library.db` (+ `-wal`) to `backups\library-<from>-<date>.db`,
/// keeping the newest [`KEEP_BACKUPS`]. `None` = no library yet.
pub fn backup_library(t: &Target, from_version: &str) -> std::io::Result<Option<PathBuf>> {
    let data = &t.data_dirs[0];
    let db = data.join("library.db");
    if !db.is_file() {
        return Ok(None);
    }
    let dir = data.join("backups");
    std::fs::create_dir_all(&dir)?;
    let stamp = lime_update::now_utc().replace([':', ' '], "").replace('-', "");
    let tag: String = from_version.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
    let dst = dir.join(format!("library-{tag}-{stamp}.db"));
    std::fs::copy(&db, &dst)?;
    let wal = data.join("library.db-wal");
    if wal.is_file() {
        let mut w = dst.as_os_str().to_owned();
        w.push("-wal");
        std::fs::copy(&wal, PathBuf::from(w))?;
    }
    // Prune: newest first by the time stamp at the end of the name (copies
    // keep the database's own modification time, so that is no use).
    let mut all: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)?
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| {
            let n = p.file_name()?.to_str()?.to_string();
            let stem = n.strip_prefix("library-")?.strip_suffix(".db")?;
            Some((stem.rsplit('-').next()?.to_string(), p))
        })
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in all.into_iter().skip(KEEP_BACKUPS) {
        let _ = std::fs::remove_file(&p);
        let mut w = p.into_os_string();
        w.push("-wal");
        let _ = std::fs::remove_file(PathBuf::from(w));
    }
    Ok(Some(dst))
}

fn write_uninstall_entry(t: &Target, info: &InstallInfo, size_kb: u32) -> std::io::Result<()> {
    let k = Key::create(&t.uninstall_key)?;
    let dir = &t.dir;
    let un = dir.join(UNINSTALLER);
    k.set_str("DisplayName", "Lime")?;
    k.set_str("DisplayVersion", &info.version)?;
    k.set_str("Publisher", PUBLISHER)?;
    k.set_str("DisplayIcon", &format!("{},0", dir.join("Lime.exe").display()))?;
    k.set_str("InstallLocation", &dir.display().to_string())?;
    k.set_str("UninstallString", &format!("\"{}\" /uninstall", un.display()))?;
    k.set_str("QuietUninstallString", &format!("\"{}\" /uninstall /S", un.display()))?;
    k.set_str("InstallDate", &lime_update::today().replace('-', ""))?;
    k.set_str("Comments", "Library-first music manager (alpha)")?;
    k.set_dword("EstimatedSize", size_kb)?;
    k.set_dword("NoModify", 1)?;
    k.set_dword("NoRepair", 1)?;
    if let Ok(v) = Version::parse(&info.version) {
        k.set_dword("VersionMajor", v.major as u32)?;
        k.set_dword("VersionMinor", v.minor as u32)?;
    }
    Ok(())
}

/// Per-type ProgIDs (own icon, type name, Play / Add to Lime Queue
/// verbs), "Open with" entries and the Default apps registration. Lime is
/// offered for these files but never becomes the default handler behind
/// the user's back: Windows lets only the user pick that (Settings).
fn register_assoc(t: &Target, exe: &Path) -> std::io::Result<()> {
    let c = &t.classes_key;
    let exe_s = exe.display().to_string();
    let open = format!("\"{exe_s}\" \"%1\"");
    let enqueue = format!("\"{exe_s}\" --enqueue \"%1\"");
    let verbs = |root: &str| -> std::io::Result<()> {
        Key::create(&format!(r"{root}\shell"))?.set_str("", "open")?;
        let o = Key::create(&format!(r"{root}\shell\open"))?;
        o.set_str("", "Play with Lime")?;
        o.set_str("MultiSelectModel", "Player")?;
        Key::create(&format!(r"{root}\shell\open\command"))?.set_str("", &open)?;
        let q = Key::create(&format!(r"{root}\shell\enqueue"))?;
        q.set_str("", "Add to Lime Queue")?;
        q.set_str("MultiSelectModel", "Player")?;
        Key::create(&format!(r"{root}\shell\enqueue\command"))?.set_str("", &enqueue)?;
        Ok(())
    };
    // Start clean: earlier versions' single ProgID, renamed types.
    unregister_assoc(t);
    let caps_path = format!(r"{}\Lime\Capabilities", t.software_key);
    let caps = Key::create(&caps_path)?;
    caps.set_str("ApplicationName", "Lime")?;
    caps.set_str("ApplicationDescription", "Library-first music manager")?;
    caps.set_str("ApplicationIcon", &format!("{exe_s},0"))?;
    let fa = Key::create(&format!(r"{caps_path}\FileAssociations"))?;
    let app = Key::create(&format!(r"{c}\Applications\Lime.exe"))?;
    app.set_str("FriendlyAppName", "Lime")?;
    verbs(&format!(r"{c}\Applications\Lime.exe"))?;
    let types = Key::create(&format!(r"{c}\Applications\Lime.exe\SupportedTypes"))?;
    for &(ext, prog, name, icon) in FILE_TYPES {
        let root = format!(r"{c}\{prog}");
        let k = Key::create(&root)?;
        k.set_str("", name)?;
        k.set_str("FriendlyTypeName", name)?;
        Key::create(&format!(r"{root}\DefaultIcon"))?.set_str("", &format!("{exe_s},-{icon}"))?;
        verbs(&root)?;
        Key::create(&format!(r"{c}\{ext}\OpenWithProgids"))?.set_str(prog, "")?;
        types.set_str(ext, "")?;
        fa.set_str(ext, prog)?;
    }
    Key::create(&format!(r"{}\RegisteredApplications", t.software_key))?.set_str(REGISTERED_APP, &caps_path)?;
    Ok(())
}

/// Remove what [`register_assoc`] (or an earlier version) wrote, and only
/// that: our values under each extension, our ProgIDs, our application
/// entries. Extension keys left empty by this are removed too.
fn unregister_assoc(t: &Target) {
    let c = &t.classes_key;
    let mut exts: Vec<&str> = FILE_TYPES.iter().map(|f| f.0).collect();
    exts.extend(LEGACY_EXTS);
    exts.sort_unstable();
    exts.dedup();
    for e in exts {
        let owp = format!(r"{c}\{e}\OpenWithProgids");
        if Key::open(&owp).is_some() {
            // Key::open is read-only; reopen writable to delete the values.
            if let Ok(k) = Key::create(&owp) {
                k.delete_value(PROG_ID);
                for f in FILE_TYPES.iter().filter(|f| f.0 == e) {
                    k.delete_value(f.1);
                }
            }
            sys::delete_if_empty(&owp);
            sys::delete_if_empty(&format!(r"{c}\{e}"));
        }
    }
    let _ = sys::delete_tree(&format!(r"{c}\{PROG_ID}"));
    for f in FILE_TYPES {
        let _ = sys::delete_tree(&format!(r"{c}\{}", f.1));
    }
    let _ = sys::delete_tree(&format!(r"{c}\Applications\Lime.exe"));
    if let Some(k) = Key::open(&format!(r"{}\RegisteredApplications", t.software_key)) {
        drop(k);
        if let Ok(k) = Key::create(&format!(r"{}\RegisteredApplications", t.software_key)) {
            k.delete_value(REGISTERED_APP);
        }
    }
    let _ = sys::delete_tree(&format!(r"{}\Lime\Capabilities", t.software_key));
    sys::delete_if_empty(&format!(r"{}\Lime", t.software_key));
}

/// Extensions earlier versions registered "Open with" entries for.
const LEGACY_EXTS: &[&str] = &[".flac", ".mp3", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".aiff", ".wv", ".ape"];

/// True when an install wrote file associations (current or older layout).
fn has_assoc(t: &Target) -> bool {
    Key::open(&format!(r"{}\{PROG_ID}", t.classes_key)).is_some()
        || FILE_TYPES.iter().any(|f| Key::open(&format!(r"{}\{}", t.classes_key, f.1)).is_some())
        || Key::open(&format!(r"{}\Lime\Capabilities", t.software_key)).is_some()
}

/// Our fixed program file names: what an install.json without hashes (from
/// before they were recorded) may make the uninstaller delete.
const KNOWN_FILES: &[&str] = &["Lime.exe", "README.txt", "LICENSE.txt", "THIRD-PARTY-NOTICES.txt", UNINSTALLER];
/// Program files of earlier versions that are no longer shipped (the old
/// command-line tool). An upgrade or uninstall removes them under the same
/// rules as our other files: only if unchanged when install.json recorded
/// their hash, by name for installs from before hashes were recorded.
const LEGACY_FILES: &[&str] = &["lime-cli.exe"];
/// Without any install.json only our executables are removed (generic
/// names like README.txt could be anybody's).
const EXE_FILES: &[&str] = &["Lime.exe", UNINSTALLER];

fn is_known(name: &str) -> bool {
    KNOWN_FILES.contains(&name) || LEGACY_FILES.contains(&name)
}

/// Remove the program files, shortcuts and registry entries; with
/// `remove_data` also Lime's settings, library database and caches.
/// `keep` = a file that cannot be deleted yet (the running uninstaller).
pub fn uninstall(t: &Target, remove_data: bool, prog: &mut Progress) -> Result<(), Fail> {
    let dir = &t.dir;
    env::log(&format!("uninstall from {} (remove data: {remove_data})", dir.display()));
    let rec = Record::load(dir);
    let info = rec.as_ref().map(|r| r.info.clone());
    let mut files = removal_list(rec.as_ref());
    if !files.iter().any(|f| f.0 == UNINSTALLER) && rec.as_ref().is_none_or(|r| r.sha256.is_empty()) {
        files.push((UNINSTALLER.into(), None));
    }
    let n = files.len().max(1) as f32;
    let mut failed = Vec::new();
    match sys::canonical_dir(dir) {
        Some(canon) => {
            for (i, (f, h)) in files.iter().enumerate() {
                prog.step(i as f32 / n * 0.6, &format!("Removing {f}\u{2026}"));
                if let Err(e) = remove_verified(dir, &canon, f, h.as_deref()) {
                    failed.push(format!("{f}: {e}"));
                }
            }
            if let Ok(Some(v)) = Victim::open(&InstallInfo::path(dir), &canon) {
                let _ = v.delete();
            }
        }
        None if dir.exists() => failed.push(format!("{}: cannot resolve the folder", dir.display())),
        None => {}
    }
    let names: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
    clean_leftovers(dir, &names);
    prog.step(0.7, "Removing shortcuts\u{2026}");
    for folder in [&t.start_menu, &t.desktop] {
        let _ = std::fs::remove_file(folder.join(SHORTCUT));
    }
    if info.as_ref().is_some_and(|i| i.options.assoc) || has_assoc(t) {
        unregister_assoc(t);
        sys::notify_assoc_changed();
    }
    prog.step(0.8, "Removing the uninstall entry\u{2026}");
    let _ = sys::delete_tree(&t.uninstall_key);
    if remove_data {
        prog.step(0.9, "Removing settings and library data\u{2026}");
        for d in &t.data_dirs {
            if d.exists() {
                if let Err(e) = std::fs::remove_dir_all(d) {
                    failed.push(format!("{}: {e}", d.display()));
                }
            }
        }
    }
    // Only an empty folder is removed (never anything we did not install).
    let _ = std::fs::remove_dir(dir);
    prog.step(1.0, "Done");
    if failed.is_empty() {
        env::log("uninstalled");
        Ok(())
    } else {
        env::log(&format!("uninstall left: {}", failed.join("; ")));
        Err(Fail::Io(format!("Some files could not be removed:\n{}", failed.join("\n"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::Info;

    fn payload(v: &str, lime: &[u8]) -> Payload {
        Payload {
            info: Info { version: v.into(), channel: "alpha".into(), build_date: String::new() },
            files: vec![("Lime.exe".into(), lime.to_vec()), ("LICENSE.txt".into(), b"license".to_vec()), ("README.txt".into(), b"readme".to_vec())],
            stub: b"MZ stub".to_vec(),
        }
    }

    fn target(root: &Path) -> Target {
        let id = format!("unit-{}-{}", std::process::id(), root.file_name().unwrap().to_string_lossy());
        Target {
            dir: root.join("Programs").join("Lime"),
            start_menu: root.join("StartMenu"),
            desktop: root.join("Desktop"),
            uninstall_key: format!(r"{}\{id}\Uninstall\Lime", env::TEST_REG_ROOT),
            classes_key: format!(r"{}\{id}\Classes", env::TEST_REG_ROOT),
            software_key: format!(r"{}\{id}\Software", env::TEST_REG_ROOT),
            data_dirs: [root.join(r"AppData\Roaming\Lime"), root.join(r"AppData\Local\Lime")],
            protect: false,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-setup-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cleanup(t: &Target, root: &Path) {
        let base = t.uninstall_key.rsplitn(3, '\\').nth(2).unwrap().to_string();
        let _ = sys::delete_tree(&base);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Every key and value of the associations, as Windows reads them.
    fn check_assoc_written(t: &Target) {
        let c = &t.classes_key;
        let exe = t.dir.join("Lime.exe").display().to_string();
        let caps = format!(r"{}\Lime\Capabilities", t.software_key);
        assert_eq!(Key::open(&format!(r"{}\RegisteredApplications", t.software_key)).unwrap().get_str(REGISTERED_APP).as_deref(), Some(caps.as_str()));
        let ck = Key::open(&caps).unwrap();
        assert_eq!(ck.get_str("ApplicationName").as_deref(), Some("Lime"));
        assert!(ck.get_str("ApplicationDescription").is_some());
        let fa = Key::open(&format!(r"{caps}\FileAssociations")).unwrap();
        for &(ext, prog, name, icon) in FILE_TYPES {
            assert_eq!(fa.get_str(ext).as_deref(), Some(prog), "{ext}");
            let owp = Key::open(&format!(r"{c}\{ext}\OpenWithProgids")).unwrap();
            assert_eq!(owp.get_str(prog).as_deref(), Some(""), "{ext} OpenWithProgids");
            assert!(owp.get_str(PROG_ID).is_none(), "old ProgID gone");
            let pk = Key::open(&format!(r"{c}\{prog}")).unwrap();
            assert_eq!(pk.get_str("FriendlyTypeName").as_deref(), Some(name));
            assert_eq!(pk.get_str("").as_deref(), Some(name));
            assert_eq!(Key::open(&format!(r"{c}\{prog}\DefaultIcon")).unwrap().get_str("").unwrap(), format!("{exe},-{icon}"));
            assert_eq!(Key::open(&format!(r"{c}\{prog}\shell\open\command")).unwrap().get_str("").unwrap(), format!("\"{exe}\" \"%1\""));
            assert_eq!(Key::open(&format!(r"{c}\{prog}\shell\open")).unwrap().get_str("").as_deref(), Some("Play with Lime"));
            assert_eq!(Key::open(&format!(r"{c}\{prog}\shell\enqueue\command")).unwrap().get_str("").unwrap(), format!("\"{exe}\" --enqueue \"%1\""));
            assert!(!name.contains('\u{2014}') && !name.contains('\u{2013}'));
        }
        assert!(Key::open(&format!(r"{c}\Applications\Lime.exe\SupportedTypes")).unwrap().get_str(".cue").is_some());
        assert!(Key::open(&format!(r"{c}\{PROG_ID}")).is_none());
    }

    fn check_assoc_removed(t: &Target) {
        let c = &t.classes_key;
        for &(ext, prog, ..) in FILE_TYPES {
            assert!(Key::open(&format!(r"{c}\{prog}")).is_none(), "{prog} removed");
            assert!(Key::open(&format!(r"{c}\{ext}")).is_none(), "{ext} left empty and removed");
        }
        assert!(Key::open(&format!(r"{c}\Applications\Lime.exe")).is_none());
        assert!(Key::open(&format!(r"{}\Lime", t.software_key)).is_none());
        assert!(Key::open(&format!(r"{}\RegisteredApplications", t.software_key)).unwrap().get_str(REGISTERED_APP).is_none());
    }

    #[test]
    fn assoc_keeps_other_apps_entries() {
        let root = scratch("assoc");
        let t = target(&root);
        let c = t.classes_key.clone();
        // Another player's entries and an earlier Lime's single ProgID.
        Key::create(&format!(r"{c}\.flac")).unwrap().set_str("", "Other.FLAC").unwrap();
        Key::create(&format!(r"{c}\.flac\OpenWithProgids")).unwrap().set_str("Other.FLAC", "").unwrap();
        Key::create(&format!(r"{c}\.mp3\OpenWithProgids")).unwrap().set_str(PROG_ID, "").unwrap();
        Key::create(&format!(r"{c}\{PROG_ID}\shell\open\command")).unwrap().set_str("", "x").unwrap();
        Key::create(&format!(r"{}\RegisteredApplications", t.software_key)).unwrap().set_str("Other", r"Software\Other\Capabilities").unwrap();
        Key::create(&format!(r"{}\Lime\Settings", t.software_key)).unwrap().set_str("x", "y").unwrap();
        let exe = t.dir.join("Lime.exe");
        register_assoc(&t, &exe).unwrap();
        check_assoc_written(&t);
        assert!(has_assoc(&t));
        unregister_assoc(&t);
        let flac = Key::open(&format!(r"{c}\.flac")).expect("other app's extension key kept");
        assert_eq!(flac.get_str("").as_deref(), Some("Other.FLAC"));
        let owp = Key::open(&format!(r"{c}\.flac\OpenWithProgids")).unwrap();
        assert_eq!(owp.get_str("Other.FLAC").as_deref(), Some(""));
        assert!(owp.get_str("Lime.FLAC").is_none());
        assert!(Key::open(&format!(r"{c}\.mp3")).is_none(), "only our values were there");
        assert!(Key::open(&format!(r"{c}\{PROG_ID}")).is_none());
        let ra = Key::open(&format!(r"{}\RegisteredApplications", t.software_key)).unwrap();
        assert!(ra.get_str("Other").is_some() && ra.get_str(REGISTERED_APP).is_none());
        assert!(Key::open(&format!(r"{}\Lime\Capabilities", t.software_key)).is_none());
        assert!(Key::open(&format!(r"{}\Lime\Settings", t.software_key)).is_some(), "not ours: kept");
        assert!(!has_assoc(&t));
        cleanup(&t, &root);
    }

    #[test]
    fn install_upgrade_downgrade_uninstall() {
        let root = scratch("cycle");
        let t = target(&root);
        let mut sink = |_: f32, _: &str| {};
        let opts = Options { start_menu: true, desktop: true, assoc: true };
        let i = install(&payload("0.1.0-alpha.1", b"A"), &t, &opts, false, &mut Progress(&mut sink)).unwrap();
        assert_eq!(i.version, "0.1.0-alpha.1");
        assert_eq!(std::fs::read(t.dir.join("Lime.exe")).unwrap(), b"A");
        assert_eq!(std::fs::read(t.dir.join(UNINSTALLER)).unwrap(), b"MZ stub");
        assert!(t.start_menu.join(SHORTCUT).exists() && t.desktop.join(SHORTCUT).exists());
        let k = Key::open(&t.uninstall_key).unwrap();
        assert_eq!(k.get_str("DisplayVersion").as_deref(), Some("0.1.0-alpha.1"));
        assert_eq!(registered_dir(&t.uninstall_key).as_deref(), Some(t.dir.as_path()));
        assert!(Key::open(&format!(r"{}\.flac\OpenWithProgids", t.classes_key)).is_some());
        check_assoc_written(&t);

        // User data survives an upgrade.
        std::fs::create_dir_all(&t.data_dirs[0]).unwrap();
        std::fs::write(t.data_dirs[0].join("settings.json"), "{\"volume\":0.5}").unwrap();
        std::fs::write(t.data_dirs[0].join("library.db"), "db").unwrap();
        // Upgrade (B), with a file the user dropped in the folder.
        std::fs::write(t.dir.join("my-notes.txt"), "keep").unwrap();
        let mut p2 = payload("0.1.0-alpha.2", b"B");
        p2.files.retain(|f| f.0 != "README.txt");
        let opts2 = Options { start_menu: true, desktop: false, assoc: false };
        install(&p2, &t, &opts2, false, &mut Progress(&mut sink)).unwrap();
        assert_eq!(std::fs::read(t.dir.join("Lime.exe")).unwrap(), b"B");
        assert!(!t.dir.join("README.txt").exists(), "obsolete file removed");
        assert!(!t.desktop.join(SHORTCUT).exists(), "desktop shortcut follows the option");
        assert!(Key::open(&format!(r"{}\{PROG_ID}", t.classes_key)).is_none(), "associations removed");
        check_assoc_removed(&t);
        assert!(std::fs::read_dir(&t.dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(OLD_SUFFIX)));
        assert!(!t.dir.join(STAGING).exists());
        assert_eq!(Key::open(&t.uninstall_key).unwrap().get_str("DisplayVersion").as_deref(), Some("0.1.0-alpha.2"));
        assert_eq!(std::fs::read_to_string(t.data_dirs[0].join("settings.json")).unwrap(), "{\"volume\":0.5}");
        let backups: Vec<_> = std::fs::read_dir(t.data_dirs[0].join("backups")).unwrap().flatten().collect();
        assert_eq!(backups.len(), 1, "library backed up before the upgrade");
        assert!(backups[0].file_name().to_string_lossy().starts_with("library-0.1.0-alpha.1-"));

        // Downgrade refused unless forced.
        let r = install(&payload("0.1.0-alpha.1", b"A"), &t, &opts2, false, &mut Progress(&mut sink));
        assert!(matches!(r, Err(Fail::Downgrade { .. })));
        assert_eq!(std::fs::read(t.dir.join("Lime.exe")).unwrap(), b"B");

        // Uninstall keeps user data and foreign files by default.
        uninstall(&t, false, &mut Progress(&mut sink)).unwrap();
        assert!(!t.dir.join("Lime.exe").exists() && !t.dir.join(UNINSTALLER).exists() && !t.dir.join("install.json").exists());
        assert!(t.dir.join("my-notes.txt").exists(), "never deletes files it did not install");
        assert!(t.data_dirs[0].join("settings.json").exists());
        assert!(Key::open(&t.uninstall_key).is_none());
        assert!(!t.start_menu.join(SHORTCUT).exists());
        cleanup(&t, &root);
    }

    #[test]
    fn uninstall_with_data_and_rollback() {
        let root = scratch("data");
        let t = target(&root);
        let mut sink = |_: f32, _: &str| {};
        install(&payload("0.1.0-alpha.1", b"A"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        // Rollback: a file that cannot be replaced (held open without
        // sharing, after Lime.exe was already swapped) restores the old version.
        let mut p2 = payload("0.1.0-alpha.2", b"B");
        p2.files.push(("zz-blocked.txt".into(), b"x".to_vec()));
        std::fs::write(t.dir.join("zz-blocked.txt"), "old").unwrap();
        let hold = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(t.dir.join("zz-blocked.txt")).unwrap()
        };
        let r = install(&p2, &t, &Options::default(), false, &mut Progress(&mut sink));
        assert!(matches!(r, Err(Fail::Io(_))), "{r:?}");
        drop(hold);
        assert_eq!(std::fs::read(t.dir.join("Lime.exe")).unwrap(), b"A", "rolled back");
        assert_eq!(installed(&t.dir).unwrap().version, "0.1.0-alpha.1");
        assert!(!t.dir.join("Lime.exe.lime-old").exists());
        std::fs::remove_file(t.dir.join("zz-blocked.txt")).unwrap();

        for d in &t.data_dirs {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("x"), "1").unwrap();
        }
        uninstall(&t, true, &mut Progress(&mut sink)).unwrap();
        assert!(t.data_dirs.iter().all(|d| !d.exists()));
        assert!(!t.dir.exists(), "empty install folder removed");
        cleanup(&t, &root);
    }

    fn junction(link: &Path, to: &Path) {
        let st = std::process::Command::new(sys::system_dir().join("cmd.exe")).arg("/c").arg("mklink").arg("/J").arg(link).arg(to).output().unwrap();
        assert!(st.status.success(), "mklink: {}", String::from_utf8_lossy(&st.stderr));
    }

    fn sha(b: &[u8]) -> String {
        hex(&Sha256::digest(b))
    }

    /// Audit F3: a tampered install.json / junctions inside the install
    /// folder must never make upgrade or uninstall delete anything outside
    /// it, nor files that are not exactly what was installed.
    #[test]
    fn uninstall_never_follows_junctions_or_deletes_foreign_files() {
        let root = scratch("junction");
        let t = target(&root);
        let mut sink = |_: f32, _: &str| {};
        install(&payload("0.1.0-alpha.1", b"A"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        let rec = Record::load(&t.dir).unwrap();
        assert_eq!(rec.sha256.get("Lime.exe").map(String::as_str), Some(sha(b"A").as_str()));
        assert_eq!(rec.sha256.get(UNINSTALLER).map(String::as_str), Some(sha(b"MZ stub").as_str()));

        // The victim: a folder outside the install folder.
        let victim = root.join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("precious.txt"), "precious").unwrap();
        std::fs::write(victim.join("README.txt"), "readme").unwrap();
        std::fs::write(victim.join("foreign.lime-old"), "x").unwrap();
        // 1. a junction inside the install folder + an install.json entry
        //    through it (with the right hash, even);
        junction(&t.dir.join("sub"), &victim);
        // 2. a program file replaced by a junction to the victim folder;
        std::fs::remove_file(t.dir.join("README.txt")).unwrap();
        junction(&t.dir.join("README.txt"), &victim);
        // 3. a program file the user changed after installing;
        std::fs::write(t.dir.join("LICENSE.txt"), "patched by the user").unwrap();
        // 4. a foreign *.lime-old in the folder.
        std::fs::write(t.dir.join("notes.lime-old"), "mine").unwrap();
        let mut bad = rec.clone();
        for n in [r"sub\precious.txt", r"..\victim\precious.txt", r"sub/README.txt", "sub", r"C:\Windows\win.ini"] {
            bad.info.files.push(n.into());
            bad.sha256.insert(n.into(), sha(b"precious"));
        }
        // Written with a UTF-8 BOM (Notepad) — still understood.
        let mut j = b"\xEF\xBB\xBF".to_vec();
        j.extend_from_slice(bad.to_json().as_bytes());
        std::fs::write(InstallInfo::path(&t.dir), j).unwrap();
        assert_eq!(Record::load(&t.dir).unwrap().info.version, "0.1.0-alpha.1", "BOM tolerated");

        // An upgrade that drops those names must not delete through them.
        install(&payload("0.1.0-alpha.2", b"B"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        assert!(victim.join("precious.txt").exists() && victim.join("README.txt").exists() && victim.join("foreign.lime-old").exists());
        assert_eq!(std::fs::read_to_string(t.dir.join("notes.lime-old")).unwrap(), "mine", "only our own *.lime-old are cleaned");

        // Put the hostile entries back (the upgrade rewrote install.json).
        let mut rec2 = Record::load(&t.dir).unwrap();
        for n in [r"sub\precious.txt", r"..\victim\precious.txt", "sub"] {
            rec2.sha256.insert(n.into(), sha(b"precious"));
        }
        rec2.sha256.insert("README.txt".into(), sha(b"readme"));
        std::fs::write(t.dir.join("LICENSE.txt"), "patched again").unwrap();
        std::fs::write(InstallInfo::path(&t.dir), rec2.to_json()).unwrap();
        let r = uninstall(&t, false, &mut Progress(&mut sink));
        assert!(r.is_err(), "reports what it left alone");
        assert_eq!(std::fs::read_to_string(victim.join("precious.txt")).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(victim.join("README.txt")).unwrap(), "readme");
        assert!(victim.join("foreign.lime-old").exists());
        assert!(t.dir.join("LICENSE.txt").exists(), "changed file kept");
        assert!(t.dir.join("notes.lime-old").exists());
        assert!(!t.dir.join("Lime.exe").exists() && !t.dir.join(UNINSTALLER).exists(), "verified files removed");
        let _ = std::fs::remove_dir(t.dir.join("sub"));
        let _ = std::fs::remove_dir(t.dir.join("README.txt"));
        cleanup(&t, &root);
    }

    /// lime-cli.exe (shipped by earlier versions) goes away on upgrade when
    /// unchanged, stays when the user changed it, and is removed by name for
    /// installs from before hashes were recorded.
    #[test]
    fn legacy_command_line_tool_is_removed() {
        let mut sink = |_: f32, _: &str| {};
        let old = || {
            let mut p = payload("0.1.0-alpha.1", b"A");
            p.files.push((LEGACY_FILES[0].into(), b"cli".to_vec()));
            p
        };
        let cli = |t: &Target| t.dir.join(LEGACY_FILES[0]);

        let root = scratch("legacy");
        let t = target(&root);
        install(&old(), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        assert!(cli(&t).exists());
        install(&payload("0.1.0-alpha.2", b"B"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        assert!(!cli(&t).exists(), "unchanged legacy file removed on upgrade");
        assert!(!Record::load(&t.dir).unwrap().info.files.iter().any(|f| f == LEGACY_FILES[0]));
        cleanup(&t, &root);

        let root = scratch("legacy-changed");
        let t = target(&root);
        install(&old(), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        std::fs::write(cli(&t), "patched by the user").unwrap();
        install(&payload("0.1.0-alpha.2", b"B"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        assert_eq!(std::fs::read_to_string(cli(&t)).unwrap(), "patched by the user", "changed legacy file kept");
        std::fs::remove_file(cli(&t)).unwrap();
        cleanup(&t, &root);

        // An install.json from before hashes were recorded: by name.
        let root = scratch("legacy-nohash");
        let t = target(&root);
        install(&old(), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        let mut rec = Record::load(&t.dir).unwrap();
        rec.sha256.clear();
        std::fs::write(InstallInfo::path(&t.dir), rec.to_json()).unwrap();
        uninstall(&t, false, &mut Progress(&mut sink)).unwrap();
        assert!(!cli(&t).exists() && !t.dir.join("Lime.exe").exists());
        cleanup(&t, &root);
    }

    /// Audit F10: no install into someone else's non-empty folder without
    /// /force.
    #[test]
    fn refuses_foreign_non_empty_folder() {
        let root = scratch("foreign");
        let t = target(&root);
        std::fs::create_dir_all(&t.dir).unwrap();
        std::fs::write(t.dir.join("their.doc"), "x").unwrap();
        std::fs::write(t.dir.join("Lime.exe.lime-old"), "theirs").unwrap();
        let mut sink = |_: f32, _: &str| {};
        let r = install(&payload("0.1.0-alpha.1", b"A"), &t, &Options::default(), false, &mut Progress(&mut sink));
        assert!(matches!(&r, Err(Fail::Io(e)) if e.contains("not empty")), "{r:?}");
        assert!(!t.dir.join("Lime.exe").exists() && t.dir.join("Lime.exe.lime-old").exists());
        install(&payload("0.1.0-alpha.1", b"A"), &t, &Options::default(), true, &mut Progress(&mut sink)).unwrap();
        assert!(t.dir.join("their.doc").exists());
        uninstall(&t, false, &mut Progress(&mut sink)).unwrap();
        assert!(t.dir.join("their.doc").exists());
        cleanup(&t, &root);
    }

    /// Audit F2: a folder outside the profile gets a protected owner-only DACL.
    #[test]
    fn protects_folders_outside_the_profile() {
        let root = scratch("acl");
        let mut t = target(&root);
        t.protect = true;
        let mut sink = |_: f32, _: &str| {};
        install(&payload("0.1.0-alpha.1", b"A"), &t, &Options::default(), false, &mut Progress(&mut sink)).unwrap();
        for p in [t.dir.clone(), InstallInfo::path(&t.dir), t.dir.join("Lime.exe")] {
            let d = sys::dacl_sddl(&p).unwrap();
            let me = sys::private_sddl(false).unwrap();
            let me = me.split(";;;").nth(1).unwrap().split(')').next().unwrap().to_string();
            // SDDL shows the built-in Administrator (RID 500, as on CI
            // runners) by its alias "LA".
            let me = if me.starts_with("S-1-5-21-") && me.ends_with("-500") { "LA".to_string() } else { me };
            assert!(!d.contains(";AU)") && !d.contains(";BU)") && !d.contains(";WD)"), "{}: {d}", p.display());
            assert!(d.contains(&me) && d.contains(";SY)") && d.contains(";BA)"), "{}: {d}", p.display());
            if p == t.dir || p == InstallInfo::path(&t.dir) {
                assert!(d.starts_with("D:P"), "{}: {d}", p.display());
            }
        }
        uninstall(&t, false, &mut Progress(&mut sink)).unwrap();
        cleanup(&t, &root);
    }

    #[test]
    fn within() {
        let r = Path::new(r"C:\Users\Me\AppData\Local");
        assert!(is_within(Path::new(r"C:\Users\Me\AppData\Local\Programs\Lime"), r));
        assert!(is_within(Path::new(r"c:/users/me/appdata/local/Programs/Lime"), r));
        assert!(!is_within(Path::new(r"C:\Users\Me\AppData\LocalLow\Lime"), r));
        assert!(!is_within(Path::new(r"C:\Users\Me\AppData\Local\..\..\..\Lime"), r));
        assert!(!is_within(Path::new(r"D:\Lime"), r));
        assert!(!is_within(Path::new(r"Lime"), r));
    }
}
