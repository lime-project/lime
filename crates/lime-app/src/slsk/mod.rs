//! Soulseek screen (sidebar ▸ NETWORK ▸ Soulseek).
//!
//! Locked until the user accepts the agreement (stored with its version and
//! date in `soulseek.json`; asked again when [`config::TERMS_VERSION`]
//! changes). Then: sign in (password in the Keychain on macOS, encrypted on
//! Linux; see [`config`]), search the Soulseek
//! network with results grouped into album folders, download folders or
//! files, follow transfers, optionally share folders (off by default).
//!
//! The `lime_slsk::Client` lives on a background owner thread ([`conn`]);
//! the UI is woken through the event loop (`Msg::Slsk`) and only calls the
//! client's cheap, non-blocking methods. `LIME_SLSK_MOCK=1` swaps the
//! network for an in-process loopback mock ([`mock`]).
//!
//! Ported from the Win32 build: the controller here is the same; the view,
//! browse view, preferences and notification are drawn with lime-ui.

mod browse;
pub mod config;
mod conn;
pub mod cover;
pub(crate) mod draw;
mod mock;
pub mod model;
mod prefs;
mod provider;
mod verify;
pub mod view;
pub mod wish; // wish: wishlist planning + "Found on Soulseek"

use crate::app::{self, Source};
use config::{CoverMode, SlskSettings};
use lime_slsk::search::WantedTrack;
use lime_slsk::cover::{classify, FileClass};
use lime_slsk::{ClientConfig, Event, FileEntry, Password, UploadInfo};
use model::{Cand, Job, JobFile, Sort};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use crate::skin::RECT;
use lime_ui::PanelId;

/// Agreement accepted (read by the acquire provider from any thread).
static UNLOCKED: AtomicBool = AtomicBool::new(false);
/// Password for this session, kept in memory only when it isn't remembered
/// and only until disconnect / sign-out / turning Soulseek off.
/// [`Password`] wipes its memory on drop.
static SESSION_PW: Mutex<Option<Password>> = Mutex::new(None);

fn clear_session_password() {
    // Dropping the old value wipes it.
    let old = SESSION_PW.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(old);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Tab {
    #[default]
    Search,
    Transfers,
    Uploads,
    /// One user's folder ("Browse User's Folder"); see [`browse`].
    Browse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Page {
    Agreement,
    Login,
    Main,
}

/// A row of the results list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RowRef {
    Group(usize),
    File(usize, usize),
    /// Files view (the "Complete albums" chip is off): index into `files`.
    Flat(usize),
    /// Albums view: the "Covers" line of an expanded album.
    CoversHead(usize),
    /// Albums view: a cover candidate (album, index into its files).
    Cover(usize, usize),
}

/// The cover picker panel: one remote folder's safe pictures, a preview of
/// the focused one, "Use this cover".
#[derive(Debug, Clone)]
pub(crate) struct Picker {
    pub user: String,
    pub dir: String,
    /// Remote path of the previewed candidate.
    pub focus: Option<String>,
}

#[derive(Default)]
pub(crate) struct St {
    /// The view panel's client size.
    pub size: (i32, i32),
    /// The pointer in window coordinates (menus open there).
    pub pointer: (i32, i32),
    /// Scroll bar thumb drag: (pointer y at start, scroll at start).
    pub thumb_drag: Option<(i32, i32)>,
    /// The pointer is over the scroll bar.
    pub bar_hot: bool,
    pub cfg: SlskSettings,
    pub tab: Tab,
    pub agree: bool,
    pub last_status: Option<conn::Status>,
    // ---- search
    pub token: Option<u32>,
    /// Second search for the query spelled as a library artist spells it
    /// ("asap rocky" → "A$AP rocky"); its results merge into the first's.
    pub alt_token: Option<u32>,
    pub query: String,
    pub started: Option<Instant>,
    pub dirty: bool,
    pub last_build: Option<Instant>,
    /// Full folder listings fetched with "Browse user's folder".
    pub browsed: HashMap<(String, String), Vec<FileEntry>>,
    /// Pictures of a folder's artwork subfolders ("Scans", …) from its
    /// listing (`lime_slsk::cover::artwork_images`): part of a whole-folder
    /// download.
    pub art: HashMap<(String, String), Vec<FileEntry>>,
    pub browse_req: HashSet<(String, String)>,
    /// Folder listings asked for by a job's cover fetch.
    pub cover_req: HashSet<(String, String)>,
    /// Numbers the per-job quarantine folders.
    pub cover_seq: u64,
    pub cands: Vec<Cand>,
    pub wanted: Vec<WantedTrack>,
    pub wanted_label: String,
    pub expanded: HashSet<(String, String)>,
    pub sel: Option<(String, String)>,
    pub sel_files: BTreeSet<String>,
    pub rows: Vec<RowRef>,
    /// Top of each row in content coordinates (len = rows + 1).
    pub row_y: Vec<i32>,
    // ---- transfers
    pub jobs: Vec<Job>,
    pub uploads: Vec<UploadInfo>,
    pub share_counts: Option<(usize, usize)>,
    pub last_poll: Option<Instant>,
    // ---- view
    pub scroll: [i32; 4],
    pub content_h: i32,
    pub hits: Vec<(RECT, view::Hit, bool)>,
    pub hover: Option<view::Hit>,
    pub hover_row: Option<usize>,
    /// Transfers rows (content y top, bottom, job, file) for hit tests.
    pub trows: Vec<(i32, i32, usize, Option<usize>)>,
    /// Login form "Remember me".
    pub remember_ui: bool,
    /// One-line message under the header (transient: cleared a few seconds
    /// after it last changed; live download activity shows otherwise).
    pub note: String,
    pub note_seen: String,
    pub note_at: Option<Instant>,
    // ---- files view
    pub files: Vec<model::FileHit>,
    /// Selected files (user, remote path).
    pub fsel: BTreeSet<(String, String)>,
    /// Shift-click anchor (user, remote path).
    pub fanchor: Option<(String, String)>,
    /// Grouped results of the last build (kept after the search ends).
    pub last_groups: Vec<lime_slsk::search::AlbumCandidate>,
    /// "Complete albums" chosen for this search by the Missing-tracks flow
    /// (whole album → on, single songs → off); `None` = the user's choice.
    pub complete_override: Option<bool>,
    /// "Download whole folder" waiting for the folder listing (key, since,
    /// open the cover picker right away).
    pub folder_dl: Vec<((String, String), Instant, bool)>,
    /// Numbers jobs ([`Job::seq`]).
    pub job_seq: u64,
    /// In-place progress pills: (user, dir or path) → (first shown, state,
    /// state since) for the morph / done pulse.
    pub dl_seen: HashMap<(String, String), (Instant, model::DlKind, Instant)>,
    /// Pills animating in the last paint (client rects) — the 30 fps timer
    /// repaints only these.
    pub dl_anim: Vec<RECT>,
    /// Hover tip of a pill (drawn last).
    pub dl_tip: Option<(RECT, String)>,
    /// Debug/screenshots: fake jobs for the first file rows (pill states).
    pub demo_pills: bool,
    /// Debug/screenshots: show Details of the first rejected song.
    pub demo_details: bool,
    /// Debug/screenshots: 1 = expand the best result, 2 = also download
    /// the two best and show Transfers.
    pub demo: u8,
    /// Debug: import finished downloads right away (as if Import was clicked).
    pub demo_import: bool,
    /// Missing-tracks request waiting for a connection.
    pub pending: Option<(String, Vec<WantedTrack>, String)>,
    /// Wishlist tokens → wish (Preferences: "Keep looking for albums with
    /// missing songs").
    pub wishes: HashMap<u32, String>,
    /// The browse view's state (its tab shows while this is set).
    pub browse: Option<browse::Browse>,
    /// Debug: browse (user, folder) once connected.
    pub pending_browse: Option<(String, String)>,
    // ---- covers ("Album covers from Soulseek")
    /// Previews of cover candidates (each in its own quarantine folder).
    pub previews: Vec<cover::Preview>,
    /// Covers picked before downloading: (user, dir) → (remote path, pick).
    pub cover_pick: HashMap<(String, String), (String, cover::Pick)>,
    pub picker: Option<Picker>,
    /// Picker panel (client coordinates) and its hits while shown.
    pub picker_rect: Option<RECT>,
    pub picker_hits: Vec<(RECT, view::Hit)>,
    /// Debug/screenshots: preview and focus the first candidate once known.
    pub demo_cover: bool,
    /// Debug: once a job's songs are done, choose its first cover candidate
    /// in the picker and use it (the late-pick path).
    pub demo_late: bool,
}

impl St {
    pub fn page(&self) -> Page {
        if !self.cfg.unlocked() {
            return Page::Agreement;
        }
        match conn::status() {
            conn::Status::Connected { .. } | conn::Status::Connecting | conn::Status::Waiting { .. } => Page::Main,
            conn::Status::Error(_) => Page::Login,
            conn::Status::Disconnected if have_password(&self.cfg) => Page::Main,
            conn::Status::Disconnected => Page::Login,
        }
    }
    pub fn scroll(&self) -> i32 {
        self.scroll[self.tab as usize]
    }
    /// Results grouped into (complete) album folders; otherwise a flat
    /// list of files.
    pub fn albums_mode(&self) -> bool {
        self.complete_override.unwrap_or(self.cfg.filter.complete)
    }
    pub fn tabs(&self) -> Vec<Tab> {
        let mut v = vec![Tab::Search, Tab::Transfers];
        if self.cfg.share.enabled {
            v.push(Tab::Uploads);
        }
        if self.browse.is_some() {
            v.push(Tab::Browse);
        }
        v
    }
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

pub(crate) fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

fn have_password(cfg: &SlskSettings) -> bool {
    SESSION_PW.lock().unwrap().is_some() || (cfg.remember && cfg.password_dpapi.is_some())
}

pub fn unlocked() -> bool {
    UNLOCKED.load(Ordering::SeqCst)
}

fn set_unlocked(on: bool) {
    UNLOCKED.store(on, Ordering::SeqCst);
    if on {
        provider::register();
    } else {
        provider::unregister();
    }
}

/// Debug / screenshot launches never touch the real network on their own.
fn quiet_launch() -> bool {
    std::env::args().any(|a| a == "--open-dialog" || a == "--no-scan") && !mock::enabled()
}

// ------------------------------------------------------------- lifecycle --

/// Create the (hidden) view and its fields; called once by `ui::build`.
pub fn create(win: lime_ui::WinId) -> PanelId {
    let cfg = SlskSettings::load();
    let unlocked = cfg.unlocked();
    with(|s| {
        s.remember_ui = cfg.remember;
        s.cfg = cfg;
    });
    let view = view::create(win);
    sweep_quarantine();
    verify::sweep();
    conn::set_wake();
    set_unlocked(unlocked);
    let auto = with(|s| s.cfg.unlocked() && s.cfg.auto_connect && s.cfg.remember && s.cfg.password_dpapi.is_some() && !s.cfg.username.is_empty()).unwrap_or(false);
    if auto && !quiet_launch() {
        connect_saved();
    }
    view
}

pub fn shown() -> bool {
    app::source() == Source::Soulseek
}

/// A notification's Show: the Soulseek screen on the Transfers tab.
pub fn show_transfers() {
    with(|s| s.tab = Tab::Transfers);
    app::set_source(Source::Soulseek);
    refresh();
}

/// The sidebar selected the Soulseek source.
pub fn on_show() {
    refresh();
}

pub(crate) fn refresh() {
    view::sync_children();
    if let Some(v) = view::view_panel() {
        lime_ui::invalidate(v);
    }
}

pub(crate) fn save_cfg() {
    if let Some(c) = with(|s| s.cfg.clone()) {
        c.save();
    }
}

/// Window closing: end the search and disconnect cleanly.
pub fn shutdown() {
    let tokens = with(|s| [s.token.take(), s.alt_token.take()]).unwrap_or_default();
    if let Some(c) = conn::client() {
        for t in tokens.into_iter().flatten() {
            c.end_search(t);
        }
    }
    save_cfg();
    crate::toast::hide_notify();
    conn::shutdown(Duration::from_secs(3));
}

/// Sidebar text (activity shows as a badge, see [`side_status`]).
pub fn label() -> String {
    "Soulseek".into()
}

/// Connection state for the sidebar dot (UI-independent, see `status`).
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    Connected { user: String },
    Connecting,
    /// Lost; next attempt in `secs`.
    Retrying { reason: String, secs: u64 },
    Off,
    Error(String),
}

/// The sidebar indicator of the Soulseek row: `None` while locked (the
/// padlock icon says it all).
pub fn status_indicator(locked: bool, link: &Link, downloads: usize, checking: usize, rejected: usize) -> Option<crate::status::Indicator> {
    use crate::status::{Dot, Indicator};
    if locked {
        return None;
    }
    let (dot, mut tip) = match link {
        Link::Connected { user } => (Dot::Ok, format!("Connected as {user}")),
        Link::Connecting => (Dot::Busy, "Connecting to the Soulseek server\u{2026}".to_string()),
        Link::Retrying { reason, secs } => {
            let r = if reason.is_empty() { String::new() } else { format!(" (connection lost: {reason})") };
            (Dot::Busy, format!("Reconnecting in {secs} s{r}"))
        }
        Link::Off => (Dot::Off, "Disconnected".to_string()),
        Link::Error(e) => (Dot::Error, format!("Disconnected: {}", error_fact(e))),
    };
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if downloads > 0 {
        tip.push_str(&format!("\n{} in progress", plural(downloads, "download")));
    }
    if checking > 0 {
        tip.push_str(&format!("\nChecking {}\u{2026}", plural(checking, "downloaded file")));
    }
    if rejected > 0 {
        tip.push_str(&format!("\n{} rejected (see Transfers)", plural(rejected, "file")));
    }
    Some(Indicator { dot: Some(dot), badge: (downloads > 0).then(|| downloads.to_string()), badge_active: true, tip, ..Default::default() })
}

/// A connection error as a short fact: "login rejected (wrong password)".
fn error_fact(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("wrong password") {
        "login rejected (wrong password)".into()
    } else if l.contains("does not accept this username") {
        "login rejected (username not accepted)".into()
    } else if l.contains("another place") {
        "your account logged in from another place".into()
    } else if let Some(r) = e.strip_prefix("Login failed: ") {
        format!("login rejected ({})", r.trim_end_matches('.'))
    } else {
        e.trim_end_matches('.').to_string()
    }
}

/// The live indicator for the sidebar.
pub fn side_status() -> Option<crate::status::Indicator> {
    let link = match conn::status() {
        conn::Status::Connected { user } => Link::Connected { user },
        conn::Status::Connecting => Link::Connecting,
        conn::Status::Waiting { reason, retry_at } => Link::Retrying { reason, secs: retry_at.saturating_duration_since(Instant::now()).as_secs() },
        conn::Status::Disconnected => Link::Off,
        conn::Status::Error(e) => Link::Error(e),
    };
    let (dl, checking, rejected) = with(|s| {
        let dl = s.jobs.iter().flat_map(|j| &j.files).filter(|f| !f.terminal()).count();
        let checking = s.jobs.iter().map(|j| j.checking_count()).sum();
        let rejected = s.jobs.iter().flat_map(|j| &j.files).filter(|f| matches!(f.check, model::Check::Rejected { .. })).count();
        (dl, checking, rejected)
    })
    .unwrap_or((0, 0, 0));
    status_indicator(!unlocked(), &link, dl, checking, rejected)
}

/// Sidebar icon index for the entry (see `sidebar::draw_side_icon`).
pub fn side_icon_index() -> u8 {
    if unlocked() {
        7
    } else {
        8
    }
}

/// Sidebar hook: draw icons 7 (network) / 8 (network, locked).
pub fn draw_side_icon(g: &mut lime_ui::Canvas, icon: u8, cx: f32, cy: f32, c: crate::skin::COLORREF) {
    draw::side_icon(g, cx, cy, c, icon == 8);
}

fn sidebar_refresh() {
    crate::status::kick();
    crate::ui::sidebar_refresh();
}

// ------------------------------------------------------------- agreement --

pub(crate) fn accept_terms() {
    with(|s| {
        s.cfg.accept_terms(config::now_unix());
        s.agree = false;
    });
    save_cfg();
    set_unlocked(true);
    sidebar_refresh();
    // A remembered account connects right away.
    let auto = with(|s| s.cfg.remember && s.cfg.password_dpapi.is_some() && !s.cfg.username.is_empty()).unwrap_or(false);
    if auto {
        connect_saved();
    }
    refresh();
}

/// Preferences ▸ Soulseek ▸ Turn off: disconnect and lock again.
pub(crate) fn revoke_terms() {
    end_search();
    conn::disconnect();
    clear_session_password();
    with(|s| s.cfg.revoke_terms());
    save_cfg();
    set_unlocked(false);
    crate::toast::hide_notify();
    sidebar_refresh();
    refresh();
}

// ------------------------------------------------------------ connection --

fn client_config(cfg: &SlskSettings, pw: Password) -> ClientConfig {
    let mut c = ClientConfig::new(cfg.username.trim(), pw);
    c.listen_port = cfg.listen_port;
    c.upnp = cfg.upnp;
    c.download_dir = cfg.download_dir();
    c.incomplete_dir = cfg.incomplete_dir();
    c.share = cfg.share.to_config();
    c.description = "Lime".into();
    c
}

/// Sign in from the login form.
pub(crate) fn login(user: String, pass: String, remember: bool) {
    if user.trim().is_empty() || pass.is_empty() {
        with(|s| s.note = "Enter your Soulseek username and password.".into());
        refresh();
        return;
    }
    let blob = if remember { config::protect(&pass) } else { None };
    let typed = Password::new(pass);
    // Remembered (stored): no plain copy kept for the session.
    *SESSION_PW.lock().unwrap() = if blob.is_some() { None } else { Some(typed.clone()) };
    with(|s| {
        s.cfg.username = user.trim().to_string();
        s.cfg.remember = remember;
        s.cfg.password_dpapi = blob;
        s.note.clear();
    });
    save_cfg();
    // Connect with what was typed: reading it straight back from the
    // Keychain would ask for access a second time.
    connect_with(Some(typed));
}

/// Connect with the stored account.
pub(crate) fn connect_saved() {
    connect_with(None);
}

/// Connect with `typed` (just entered), else the session's or the stored
/// password.
fn connect_with(typed: Option<Password>) {
    let Some(cfg) = with(|s| s.cfg.clone()) else { return };
    if !cfg.unlocked() {
        return;
    }
    // The client gets its own copy and drops it right after signing in.
    let pw = typed.or_else(|| SESSION_PW.lock().unwrap().clone()).or_else(|| cfg.password_dpapi.as_deref().and_then(config::unprotect).map(Password::new));
    let Some(pw) = pw else {
        with(|s| s.note = "Sign in to connect.".into());
        refresh();
        return;
    };
    default_to_watch_folder();
    let cfg = with(|s| s.cfg.clone()).unwrap_or(cfg);
    let _ = std::fs::create_dir_all(cfg.download_dir());
    conn::connect(client_config(&cfg, pw));
    refresh();
}

/// Preferences: a new password typed in the dialog (no reconnect).
pub(crate) fn login_saved_only(pass: String, remember: bool) {
    let blob = if remember { config::protect(&pass) } else { None };
    *SESSION_PW.lock().unwrap() = if blob.is_some() { None } else { Some(Password::new(pass)) };
    with(|s| s.cfg.password_dpapi = blob);
}

/// Preferences: "Remember me" turned on for the password of this session.
/// The plain text is not kept, so it is saved at the next sign-in.
pub(crate) fn remember_session_password() {
    if SESSION_PW.lock().unwrap().is_some() {
        with(|s| s.note = "Your password is saved the next time you sign in.".into());
    }
}

/// First use: download into an existing watch folder (imported
/// automatically) unless the user chose a folder.
pub(crate) fn default_to_watch_folder() {
    let unset = with(|s| s.cfg.download_dir.is_none()).unwrap_or(false);
    if !unset {
        return;
    }
    if let Some(wf) = watch_folder_list().into_iter().next() {
        with(|s| s.cfg.download_dir = Some(wf));
        save_cfg();
    }
}

/// Preferences: make the download folder a watch folder (move-organize).
pub(crate) fn add_download_dir_as_watch(dir: &Path) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    let p = dir.to_string_lossy().into_owned();
    let lib = app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default();
    if lib.iter().any(|l| lime_ops::import::within(Path::new(l), dir) || lime_ops::import::within(dir, Path::new(l))) {
        return Err("The downloads folder is inside a library folder (or contains one); choose a separate folder first.".into());
    }
    let mode = if lib.is_empty() { "in_place" } else { "move" };
    app::with(|a| a.db.watch_folder_set(&p, mode, false).map(|_| ()).map_err(|e| e.to_string())).unwrap_or(Ok(()))?;
    crate::importer::start();
    Ok(())
}

pub(crate) fn disconnect() {
    end_search();
    conn::disconnect();
    clear_session_password();
    refresh();
}

/// Forget the stored password (Preferences / login form).
pub(crate) fn forget_password() {
    clear_session_password();
    with(|s| s.cfg.password_dpapi = None);
    config::forget_stored();
    save_cfg();
}

// ---------------------------------------------------------------- search --

pub(crate) fn end_search() {
    let tokens = with(|s| {
        s.started = None;
        [s.token.take(), s.alt_token.take()]
    })
    .unwrap_or_default();
    if let Some(c) = conn::client() {
        for t in tokens.into_iter().flatten() {
            c.end_search(t);
        }
    }
}

/// The query spelled the way a library artist spells it, when that differs
/// only by symbol letters ("asap rocky" → "A$AP rocky"): Soulseek peers
/// match words literally, so both spellings are searched.
fn symbol_variant(q: &str) -> Option<String> {
    let names = app::with(|a| a.db.symbol_names().unwrap_or_default()).unwrap_or_default();
    lime_search::symbol_variant(q, names.iter().map(String::as_str))
}

/// Give the client the wishlist the preference asks for (empty when off).
/// The client searches one wish per server wishlist interval; see
/// [`wish`] for which albums and in what order.
pub(crate) fn sync_wishlist() {
    wish::sync(); // wish
}

/// Start a network search (replacing the current one).
pub(crate) fn start_search(q: &str, wanted: Vec<WantedTrack>, wanted_label: String) {
    let q = q.trim().to_string();
    if q.is_empty() {
        return;
    }
    if !lime_slsk::SearchQuery::parse(&q).is_searchable() {
        with(|s| s.note = "Type at least one word to search for. -word and filters like bitrate>=320 only narrow the results.".into());
        refresh();
        return;
    }
    end_search();
    with(|s| {
        s.query = q.clone();
        s.cfg.push_history(&q);
        s.wanted = wanted;
        s.wanted_label = wanted_label;
        s.cands.clear();
        s.files.clear();
        s.fsel.clear();
        s.fanchor = None;
        s.folder_dl.clear();
        s.last_groups.clear();
        s.browsed.clear();
        s.art.clear();
        s.browse_req.clear();
        s.cover_pick.clear();
        s.expanded.clear();
        s.sel = None;
        s.sel_files.clear();
        s.scroll[0] = 0;
        s.tab = Tab::Search;
        s.note.clear();
        s.rows.clear();
        s.row_y = vec![0];
    });
    save_cfg();
    // The last search's previews leave quarantine (except those a job or
    // the open picker still needs).
    prune_previews(true);
    view::set_search_text(&q);
    match conn::client() {
        Some(c) => {
            let t = c.search(&q);
            // Searched as well only when it sends different words.
            let net = |x: &str| lime_slsk::SearchQuery::parse(x).network.to_lowercase();
            let alt = symbol_variant(&q).filter(|v| net(v) != net(&q)).map(|v| c.search(&v));
            with(|s| {
                s.token = Some(t);
                s.alt_token = alt;
                s.started = Some(Instant::now());
                s.dirty = true;
            });
        }
        None => {
            with(|s| s.note = "Not connected. The search runs once Lime is connected.".into());
            let pend = with(|s| (s.query.clone(), s.wanted.clone(), s.wanted_label.clone()));
            with(|s| s.pending = pend);
        }
    }
    view::layout_rows();
    refresh();
}

/// Re-group, filter, score and sort the current results.
pub(crate) fn rebuild() {
    let Some((token, alt, browsed)) = with(|s| (s.token, s.alt_token, s.browsed.clone())) else { return };
    let mut groups = match (token, conn::client()) {
        (Some(t), Some(c)) => match alt {
            Some(a) => lime_slsk::search::group_by_folder(&[c.search_responses(t), c.search_responses(a)].concat()),
            None => c.grouped_results(t),
        },
        // Not searching any more: keep what we had.
        _ => with(|s| s.last_groups.clone()).unwrap_or_default(),
    };
    for g in &mut groups {
        if let Some(files) = browsed.get(&(g.user.clone(), g.dir.clone())) {
            g.files = files.clone();
        }
    }
    // wish: results for an album of the Missing view: a find?
    if let Some(q) = with(|s| s.query.clone()) {
        wish::on_search_groups(token, &q, &groups);
    }
    with(|s| {
        let anchor = if s.scroll[0] > 0 { view::top_key(s) } else { None };
        let sort = Sort::parse(&s.cfg.sort);
        s.last_groups = groups.clone();
        // Filters typed into the search box (bitrate>=320, ext:flac, ...).
        let typed = lime_slsk::SearchQuery::parse(&s.query).filter;
        let groups = typed.apply(groups, s.albums_mode());
        if s.albums_mode() {
            let f = config::FilterPrefs { complete: true, ..s.cfg.filter.clone() };
            s.cands = model::build(groups, &f, &s.wanted, sort);
            s.files.clear();
        } else {
            s.files = model::build_files(groups, &s.cfg.filter, &s.wanted, sort, s.cfg.cover_mode() != CoverMode::Never);
            s.cands.clear();
            // Selection survives live updates (keys, not indices).
            let keys: HashSet<(String, String)> = s.files.iter().map(|f| f.key()).collect();
            s.fsel.retain(|k| keys.contains(k));
        }
        s.dirty = false;
        s.last_build = Some(Instant::now());
        view::layout_rows_in(s);
        if let Some(k) = anchor {
            view::scroll_to_key(s, &k);
        }
    });
    demo_step();
    demo_cover_step();
    refresh();
}

/// Debug/screenshots: act on the first results (see `debug`).
fn demo_step() {
    demo_pills_step();
    let Some((demo, n, albums)) = with(|s| (s.demo, s.cands.len().max(s.files.len()), s.albums_mode())) else { return };
    // "Download all" also works for a search with only two folders.
    if demo == 0 || n < if demo == 3 { 2 } else { 3 } {
        return;
    }
    if !albums {
        with(|s| {
            s.demo = 0;
            s.fsel = s.files.iter().take(3).map(|f| f.key()).collect();
        });
        if demo == 2 {
            download_files_sel();
            with(|s| s.tab = Tab::Transfers);
        }
        return;
    }
    with(|s| {
        s.demo = 0;
        let k = s.cands[0].key();
        s.sel = Some(k.clone());
        s.expanded.insert(k);
        view::layout_rows_in(s);
    });
    if demo >= 2 {
        // 2: the two best folders; 3: every folder.
        for i in 0..if demo == 3 { n } else { 2 } {
            download_cand(i);
        }
        with(|s| s.tab = Tab::Transfers);
    }
}

/// Debug/screenshots ("slsk-demo-pills"): one made-up job per file row for
/// the first five rows — queued, transferring, checking, done, rejected —
/// so the in-place progress pills show every state at once. Nothing is
/// downloaded or moved (no client ids, already "delivered").
fn demo_pills_step() {
    with(|s| {
        if !s.demo_pills || s.files.iter().filter(|h| !h.cover).count() < 5 {
            return;
        }
        s.demo_pills = false;
        let hits: Vec<model::FileHit> = s.files.iter().filter(|h| !h.cover).take(5).cloned().collect();
        for (n, h) in hits.iter().enumerate() {
            let mut f = JobFile::new(h.file.path.clone(), h.file.size, None);
            f.attrs = h.file.attrs.clone();
            let st = |state, done| lime_slsk::DownloadInfo { id: 0, user: h.user.clone(), remote_path: h.file.path.clone(), size: Some(h.file.size), bytes_done: done, local_path: None, state, attempts: 1 };
            let size = h.file.size;
            match n {
                0 => f.update(st(lime_slsk::DownloadState::RemoteQueued { place: Some(4) }, 0), Duration::from_secs(10)),
                1 => f.update(st(lime_slsk::DownloadState::Transferring, size * 45 / 100), Duration::from_secs(10)),
                2 => {
                    f.update(st(lime_slsk::DownloadState::Completed, size), Duration::from_secs(10));
                    f.check = model::Check::Running;
                }
                3 => {
                    f.update(st(lime_slsk::DownloadState::Completed, size), Duration::from_secs(10));
                    f.check = model::Check::Passed("FLAC 16-bit / 44.1 kHz \u{b7} 0:18 \u{b7} MD5 OK".into());
                }
                _ => {
                    f.update(st(lime_slsk::DownloadState::Completed, size), Duration::from_secs(10));
                    f.check = model::Check::Rejected {
                        problem: lime_slsk::verify::Problem::Disguised,
                        reason: "rejected. The content is MP3 (MPEG-1 Layer III, 320 kbps CBR, 44.1 kHz, joint stereo).".into(),
                        short: "MP3 content, not lossless".into(),
                        details: String::new(),
                        held: None,
                    };
                }
            }
            s.job_seq += 1;
            let mut j = Job::new(model::file_title(&h.file), h.user.clone(), std::env::temp_dir().join("lime-demo-pills"), vec![f]);
            j.seq = s.job_seq;
            j.remote_dir = h.dir().to_string();
            j.notified = n >= 3;
            j.delivered = n >= 3;
            s.jobs.push(j);
        }
    });
}

pub(crate) fn cand(i: usize) -> Option<Cand> {
    with(|s| s.cands.get(i).cloned()).flatten()
}

/// A peer-supplied folder / user name as one path component: the shared
/// download sanitizer (device names, ADS `:`, bidi / zero-width / control
/// characters, trailing dots and spaces), "Download" if nothing is left.
fn sanitize(name: &str) -> String {
    let blank = name.chars().all(|c| c.is_whitespace() || c == '.' || c.is_control() || lime_slsk::cover::is_spoofing_char(c));
    if blank {
        "Download".into()
    } else {
        lime_slsk::cover::sanitize_component(name)
    }
}

/// Enabled watch folders (lime-db, configured in Preferences ▸ Library).
fn watch_folders() -> Vec<PathBuf> {
    app::with(|a| a.db.watch_folders().unwrap_or_default()).unwrap_or_default().into_iter().filter(|w| w.enabled).map(|w| PathBuf::from(w.path)).collect()
}

pub(crate) fn in_watch_folder(p: &Path) -> bool {
    watch_folders().iter().any(|w| lime_ops::import::within(w, p))
}

/// Watch folders offered as download targets in Preferences.
pub(crate) fn watch_folder_list() -> Vec<String> {
    watch_folders().into_iter().map(|p| p.to_string_lossy().into_owned()).collect()
}

fn staging_dir() -> PathBuf {
    lime_db::paths::local_dir().unwrap_or_else(std::env::temp_dir).join("Soulseek Staging")
}

/// Lime's private folder for untrusted images while they are checked
/// (never a watch or download folder).
fn quarantine_dir() -> PathBuf {
    lime_db::paths::local_dir().unwrap_or_else(std::env::temp_dir).join("Soulseek Quarantine")
}

/// Queue `files` of candidate `c` as one job. `inline_pick`: in "Let me
/// choose", open the cover picker for the folder right away (whole-folder
/// downloads; the Missing-tracks flow does so too). `art`: pictures of the
/// folder's artwork subfolders (whole-folder downloads; else empty).
fn queue_job(c: &lime_slsk::search::AlbumCandidate, files: Vec<FileEntry>, inline_pick: bool, art: &[FileEntry]) {
    let Some(client) = conn::client() else {
        with(|s| s.note = "Not connected.".into());
        refresh();
        return;
    };
    let Some(cfg) = with(|s| s.cfg.clone()) else { return };
    let base = cfg.download_dir();
    // Same folder name from two users (or downloaded before): keep apart.
    let mut name = sanitize(c.folder_name());
    let taken = |n: &str| base.join(n).exists() || with(|s| s.jobs.iter().any(|j| j.dest.ends_with(n) || j.deliver_to.as_ref().is_some_and(|d| d.ends_with(n)))).unwrap_or(false);
    if taken(&name) {
        name = format!("{name} ({})", sanitize(&c.user));
    }
    let final_dir = base.join(&name);
    let watch = in_watch_folder(&base);
    // Always into Lime's staging folder: files are checked there (see
    // `verify`) and only the album's checked files move on to the
    // downloads / watch folder.
    let mut dest = staging_dir().join(format!("{}-{}", sanitize(&c.user), name));
    if dest.exists() || with(|s| s.jobs.iter().any(|j| j.dest == dest)).unwrap_or(false) {
        dest = staging_dir().join(format!("{}-{}-{}", sanitize(&c.user), name, std::process::id() as u64 * 1000 + with(|s| s.job_seq).unwrap_or(0)));
    }
    // Music and small text sidecars download as they are, then the
    // pictures (the folder's own and its artwork subfolders' for a whole
    // folder, else the picture rows the user selected) into a private
    // quarantine folder: only their checked, re-encoded copies join the
    // album (`verify::check_image`). Everything else (programs, shortcuts,
    // documents, ...) is skipped.
    let plan = lime_slsk::cover::plan_download(&files, &c.dir, art);
    let mode = cfg.cover_mode();
    let key = (c.user.clone(), c.dir.clone());
    if !plan.iter().any(|p| p.class != FileClass::Image) && mode != CoverMode::Never && with(|s| s.cover_pick.contains_key(&key)).unwrap_or(false) {
        // Only a picture chosen: it is the cover of a job we already have.
        if let Some(i) = job_for_folder(&key) {
            let pick = with(|s| s.cover_pick.remove(&key)).flatten();
            if let Some((_, pick)) = pick {
                assign_cover(i, pick);
            }
            return;
        }
    }
    if plan.is_empty() {
        with(|s| s.note = "Nothing to download. Lime downloads music files, their .cue/.log sidecars and pictures.".into());
        refresh();
        return;
    }
    let seq = with(|s| {
        s.cover_seq += 1;
        s.cover_seq
    })
    .unwrap_or(0);
    let q = quarantine_dir().join(format!("{}-{seq}", std::process::id()));
    let img_q = quarantine_dir().join(format!("{}-i{seq}", std::process::id()));
    // A preview downloading one of these pictures would share its transfer
    // (the client queues a file once): the job's copy serves it instead.
    let pics: HashSet<String> = plan.iter().filter(|p| p.class == FileClass::Image).map(|p| p.file.path.to_lowercase()).collect();
    discard_previews(|p| p.user == c.user && p.download_id().is_some() && pics.contains(&p.remote.to_lowercase()));
    let jf: Vec<JobFile> = plan
        .iter()
        .map(|p| {
            let sub: PathBuf = p.sub.iter().map(|x| lime_slsk::cover::sanitize_component(x)).collect();
            let (dir, image) = if p.class == FileClass::Image {
                let dl = img_q.join(&sub);
                (dl.clone(), Some(model::ImageFile { dl_dir: dl, sub, clean: None }))
            } else {
                (dest.clone(), None)
            };
            let id = client.download(&c.user, &p.file.path, Some(p.file.size), Some(dir));
            let mut j = JobFile::new(p.file.path.clone(), p.file.size, Some(id));
            j.attrs = p.file.attrs.clone();
            j.image = image;
            j
        })
        .collect();
    let n = jf.len();
    // The job's pictures directly in the folder (cover candidates).
    let images: Vec<FileEntry> = plan.iter().filter(|p| p.class == FileClass::Image && p.sub.is_empty()).map(|p| p.file.clone()).collect();
    let online = app::settings().online.library;
    let t = cover::CoverTask::new(&c.user, &c.dir, cover::hints_for(c.folder_name()), dest.clone(), q, online);
    // A cover the user picked beforehand (checkbox, selected row, preview).
    let pick = with(|s| s.cover_pick.remove(&key).map(|(_, p)| p)).flatten();
    // A listing we already have, or the job's own files when they include
    // images (a whole-folder download); otherwise "auto" asks for it.
    let known = with(|s| s.browsed.get(&key).cloned()).flatten().or_else(|| lime_slsk::cover::has_image(&files).then(|| files.clone()));
    let (cover, asked) = if images.is_empty() {
        cover::plan(&*client, mode, pick, t, known.as_deref())
    } else {
        // The job brings the pictures: the cover is one of its copies.
        (cover::plan_with_images(&*client, mode, pick, t, &images), false)
    };
    if asked {
        with(|s| s.cover_req.insert(key.clone()));
    }
    let choose_now = cover.as_ref().is_some_and(|t| t.awaiting_choice()) && (inline_pick || with(|s| !s.wanted.is_empty()).unwrap_or(false));
    let filter = model::to_filter(&cfg.filter);
    let jf_has_images = !pics.is_empty();
    with(|s| {
        s.job_seq += 1;
        let mut j = Job::new(c.folder_name().to_string(), c.user.clone(), dest, jf);
        j.deliver_to = Some(final_dir);
        j.watch = watch;
        j.open = true;
        j.cover = cover;
        j.seq = s.job_seq;
        j.filter = filter;
        j.remote_dir = c.dir.clone();
        j.img_quarantine = jf_has_images.then_some(img_q);
        s.jobs.push(j);
        // Transient; the header then shows live activity (model::activity).
        s.note = format!("Queued {} ({} file{}) from {}", c.folder_name(), n, if n == 1 { "" } else { "s" }, c.user);
    });
    if choose_now {
        // Non-blocking: the downloads run while the user looks.
        open_picker(&key.0, &key.1, None);
    }
    sidebar_refresh();
    refresh();
}

/// Files view: download the selected files, one job per remote folder.
pub(crate) fn download_files_sel() {
    let Some((sel, hits)) = with(|s| (s.fsel.clone(), s.files.clone())) else { return };
    let picked: Vec<&model::FileHit> = hits.iter().filter(|h| sel.contains(&h.key())).collect();
    let mut groups: Vec<(lime_slsk::search::AlbumCandidate, Vec<FileEntry>)> = Vec::new();
    for h in picked {
        match groups.iter_mut().find(|(c, _)| c.user == h.user && c.dir == h.dir()) {
            Some((_, v)) => v.push(h.file.clone()),
            None => groups.push((
                lime_slsk::search::AlbumCandidate { user: h.user.clone(), dir: h.dir().to_string(), files: Vec::new(), free_slot: h.free_slot, avg_speed: h.avg_speed, queue_length: h.queue_length },
                vec![h.file.clone()],
            )),
        }
    }
    for (c, files) in groups {
        // Selected cover rows: the best-ranked one is the folder's pick.
        pick_from_selection(&c.user, &c.dir, &files);
        queue_job(&c, files, false, &[]);
    }
}

/// Files view: download one file (or the selection it belongs to).
pub(crate) fn download_file_row(i: usize) {
    let Some(ok) = with(|s| {
        let k = s.files.get(i)?.key();
        if !s.fsel.contains(&k) {
            s.fsel.clear();
            s.fsel.insert(k);
        }
        Some(())
    }) else {
        return;
    };
    if ok.is_some() {
        download_files_sel();
    }
}

/// The whole remote folder of a file: ask the user for the full listing
/// first (search hits are often only part of it), fall back to the hits.
pub(crate) fn download_whole_folder(user: &str, dir: &str) {
    fetch_folder(user, dir, true);
}

/// Download the entire remote folder (every song plus its allowed
/// sidecars, and every picture of the folder and its artwork subfolders,
/// each checked and re-encoded): with the full listing when we have it,
/// else ask the user for it first. `inline_pick` opens the cover picker
/// right away in "Let me choose" when the folder has no cover-like picture.
fn fetch_folder(user: &str, dir: &str, inline_pick: bool) {
    let key = (user.to_string(), dir.to_string());
    if let Some(files) = with(|s| s.browsed.get(&key).cloned()).flatten() {
        queue_folder(&key, files, inline_pick);
        return;
    }
    if with(|s| s.folder_dl.iter().any(|(k, _, _)| *k == key)).unwrap_or(false) {
        return;
    }
    let Some(client) = conn::client() else {
        with(|s| s.note = "Not connected.".into());
        refresh();
        return;
    };
    client.browse_folder(user, dir);
    with(|s| {
        s.browse_req.insert(key.clone());
        s.folder_dl.push((key, Instant::now(), inline_pick));
        s.note = format!("Asking {user} for the full folder\u{2026}");
    });
    refresh();
}

/// Queue a whole-folder download of `files` (the folder's listing) with the
/// pictures of its artwork subfolders when known.
fn queue_folder(key: &(String, String), files: Vec<FileEntry>, inline_pick: bool) {
    let art = with(|s| s.art.get(key).cloned()).flatten().unwrap_or_default();
    let c = folder_cand(key, files);
    queue_job(&c, c.files.clone(), inline_pick, &art);
}

/// A candidate for (user, dir) with `files`, user stats from the results.
fn folder_cand(key: &(String, String), files: Vec<FileEntry>) -> lime_slsk::search::AlbumCandidate {
    let stats = with(|s| s.last_groups.iter().find(|g| g.user == key.0).map(|g| (g.free_slot, g.avg_speed, g.queue_length)))
        .flatten()
        .or_else(|| wish::group(key).map(|g| (g.free_slot, g.avg_speed, g.queue_length))) // wish: a find's folder
        .unwrap_or((false, 0, 0));
    lime_slsk::search::AlbumCandidate { user: key.0.clone(), dir: key.1.clone(), files, free_slot: stats.0, avg_speed: stats.1, queue_length: stats.2 }
}

/// Folder downloads whose listing never came: use the search hits.
fn folder_dl_timeouts() {
    let due: Vec<((String, String), bool)> = with(|s| {
        let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut s.folder_dl).into_iter().partition(|(_, t, _)| t.elapsed() > Duration::from_secs(15));
        s.folder_dl = keep;
        due.into_iter().map(|(k, _, p)| (k, p)).collect()
    })
    .unwrap_or_default();
    for (key, pick) in due {
        folder_dl_fallback(key, pick);
    }
}

/// Queue a whole-folder download from the search hits we have.
fn folder_dl_fallback(key: (String, String), inline_pick: bool) {
    let files = with(|s| s.last_groups.iter().find(|g| g.user == key.0 && g.dir == key.1).map(|g| g.files.clone()))
        .flatten()
        .or_else(|| wish::group(&key).map(|g| g.files)) // wish: a find's folder
        .unwrap_or_default();
    if !files.is_empty() {
        queue_folder(&key, files, inline_pick);
    }
}

pub(crate) fn copy_file_paths() {
    let Some(t) = with(|s| s.files.iter().filter(|h| s.fsel.contains(&h.key())).map(|h| format!("{}\\{}", h.user, h.file.path)).collect::<Vec<_>>().join("\n")) else { return };
    if !t.is_empty() {
        lime_ui::sys::set_clipboard_text(&t);
        with(|s| s.note = "Copied the file path.".into());
        refresh();
    }
}

/// Albums view: download the album — the entire remote folder, not just
/// the files that matched the search (each file is checked afterwards).
pub(crate) fn download_cand(i: usize) {
    if let Some(c) = cand(i) {
        // Already on its way (double-click on the row): the pill shows it.
        if with(|s| model::folder_view(&s.jobs, &c.c.user, &c.c.dir).is_some_and(|v| v.active())).unwrap_or(false) {
            return;
        }
        fetch_folder(&c.c.user, &c.c.dir, false);
    }
}

pub(crate) fn download_selected(i: usize) {
    let Some(c) = cand(i) else { return };
    let sel = with(|s| s.sel_files.clone()).unwrap_or_default();
    let files: Vec<FileEntry> = c.c.files.iter().filter(|f| sel.contains(&f.path)).cloned().collect();
    if files.is_empty() {
        fetch_folder(&c.c.user, &c.c.dir, false);
    } else {
        queue_job(&c.c, files, false, &[]);
    }
}

/// "Browse User's Folder" on an album row: open the browse view.
pub(crate) fn browse_folder(i: usize) {
    if let Some(c) = cand(i) {
        browse::open(&c.c.user, &c.c.dir);
    }
}

/// The files of `dir` in a folder listing (any case / trailing separator),
/// with full remote paths.
fn listing_for(dir: &str, folders: &[lime_slsk::Folder]) -> Option<Vec<FileEntry>> {
    let k = lime_slsk::client::folder_key(dir);
    let f = folders.iter().find(|f| lime_slsk::client::folder_key(&f.path) == k)?;
    Some(f.files.iter().map(|x| FileEntry { path: f.file_path(x), ..x.clone() }).collect())
}

// ---------------------------------------------------------------- covers --

/// Everything known about a remote folder's files (full remote paths): a
/// full listing (folder request / browse view), else the search hits.
fn folder_files(s: &St, key: &(String, String)) -> Vec<FileEntry> {
    if let Some(v) = s.browsed.get(key) {
        return v.clone();
    }
    let k = lime_slsk::client::folder_key(&key.1);
    if let Some((_, v)) = s.browsed.iter().find(|((u, d), _)| *u == key.0 && lime_slsk::client::folder_key(d) == k) {
        return v.clone();
    }
    if let Some(b) = s.browse.as_ref().filter(|b| b.user == key.0) {
        if let Some(f) = b.folder(&key.1) {
            return f.files.iter().map(|x| FileEntry { path: f.file_path(x), ..x.clone() }).collect();
        }
    }
    s.last_groups.iter().find(|g| g.user == key.0 && lime_slsk::client::folder_key(&g.dir) == k).map(|g| g.files.clone()).unwrap_or_default()
}

/// The safe cover candidates (and the hidden count) of a remote folder.
pub(crate) fn choices_in(s: &St, user: &str, dir: &str) -> lime_slsk::cover::CoverChoices {
    let files = folder_files(s, &(user.to_string(), dir.to_string()));
    let k = lime_slsk::client::folder_key(dir);
    // The listing's own spelling of the folder.
    let d = files.iter().map(|f| f.dir()).find(|d| lime_slsk::client::folder_key(d) == k).unwrap_or(dir).to_string();
    let name = lime_slsk::model::base_name(&d).to_string();
    let hints = cover::hints_for(&name);
    let hints: Vec<&str> = hints.iter().map(String::as_str).collect();
    lime_slsk::cover::cover_choices(&files, &d, &hints)
}

pub(crate) fn cover_mode() -> CoverMode {
    with(|s| s.cfg.cover_mode()).unwrap_or_default()
}

/// The latest job of remote folder `key` that has a cover task.
fn job_for_folder(key: &(String, String)) -> Option<usize> {
    let k = lime_slsk::client::folder_key(&key.1);
    with(|s| s.jobs.iter().rposition(|j| j.cover.as_ref().is_some_and(|t| t.user == key.0 && lime_slsk::client::folder_key(&t.dir) == k))).flatten()
}

/// A preview of (user, remote) by state.
pub(crate) fn preview_in<'a>(s: &'a St, user: &str, remote: &str) -> Option<&'a cover::Preview> {
    s.previews.iter().find(|p| p.user == user && p.remote == remote)
}

/// The pick for a candidate: the clean preview when there is one.
fn make_pick(s: &St, user: &str, remote: &str, size: u64) -> cover::Pick {
    match preview_in(s, user, remote).and_then(|p| p.clean()) {
        Some(c) => cover::Pick::Clean(c),
        None => cover::Pick::Remote { path: remote.to_string(), size },
    }
}

/// Selected cover rows of a folder (files view / browse view): the best
/// ranked one becomes the folder's pick.
fn pick_from_selection(user: &str, dir: &str, files: &[FileEntry]) {
    if cover_mode() == CoverMode::Never {
        return;
    }
    with(|s| {
        let order = choices_in(s, user, dir).candidates;
        let best = order.iter().find(|c| files.iter().any(|f| f.path == c.path)).or_else(|| files.iter().find(|f| lime_slsk::cover::is_cover_candidate(&f.path, f.size)));
        if let Some(f) = best.cloned() {
            let pick = make_pick(s, user, &f.path, f.size);
            s.cover_pick.insert((user.to_string(), dir.to_string()), (f.path, pick));
        }
    });
}

/// Albums view checkbox: tick (or untick) a candidate as the folder's pick.
pub(crate) fn toggle_pick(user: &str, dir: &str, remote: &str, size: u64) {
    with(|s| {
        let key = (user.to_string(), dir.to_string());
        if s.cover_pick.get(&key).is_some_and(|(r, _)| r == remote) {
            s.cover_pick.remove(&key);
        } else {
            let pick = make_pick(s, user, remote, size);
            s.cover_pick.insert(key, (remote.to_string(), pick));
        }
    });
    refresh();
}

/// Download a candidate into its own quarantine folder and check it (the
/// full sanitize pipeline) for a look; the client's per-user queue applies.
pub(crate) fn start_preview(user: &str, remote: &str, size: u64) {
    let have = with(|s| match s.previews.iter_mut().find(|p| p.user == user && p.remote == remote && !matches!(p.state, cover::PState::Failed(_))) {
        Some(p) => {
            p.last_used = Instant::now();
            true
        }
        None => false,
    })
    .unwrap_or(false);
    if have {
        return;
    }
    // A picture an album download fetches anyway: preview its checked,
    // re-encoded copy (nothing more is downloaded).
    if let Some(state) = with(|s| job_image(s, user, remote)).flatten() {
        let seq = with(|s| {
            s.cover_seq += 1;
            s.cover_seq
        })
        .unwrap_or(0);
        let q = quarantine_dir().join(format!("{}-p{seq}", std::process::id()));
        let mut p = cover::Preview::waiting(user, remote, size, q, cover::sanitize_local);
        match state {
            JobImage::Clean(local) => p.resolve(Ok(local)),
            JobImage::Refused(why) => p.resolve(Err(why)),
            JobImage::Pending => {}
        }
        with(|s| {
            s.previews.retain(|o| !(o.user == user && o.remote == remote));
            s.previews.push(p);
        });
        refresh();
        return;
    }
    let Some(client) = conn::client() else {
        with(|s| s.note = "Not connected.".into());
        refresh();
        return;
    };
    let seq = with(|s| {
        s.cover_seq += 1;
        s.cover_seq
    })
    .unwrap_or(0);
    let q = quarantine_dir().join(format!("{}-p{seq}", std::process::id()));
    match cover::Preview::start(&*client, user, remote, size, q, cover::sanitize_quarantined) {
        Some(p) => with(|s| {
            s.previews.retain(|o| !(o.user == user && o.remote == remote));
            s.previews.push(p);
        })
        .unwrap_or(()),
        None => with(|s| s.note = "Lime only previews plain JPEG, PNG and WebP pictures.".into()).unwrap_or(()),
    }
    refresh();
}

/// Open the cover picker for a folder (fetching its listing when unknown),
/// optionally previewing one candidate.
pub(crate) fn open_picker(user: &str, dir: &str, focus: Option<(String, u64)>) {
    let key = (user.to_string(), dir.to_string());
    let need_listing = with(|s| {
        s.picker = Some(Picker { user: user.to_string(), dir: dir.to_string(), focus: focus.as_ref().map(|f| f.0.clone()) });
        !s.browsed.contains_key(&key) && !s.browse_req.contains(&key)
    })
    .unwrap_or(false);
    if need_listing {
        if let Some(c) = conn::client() {
            c.browse_folder(user, dir);
            with(|s| s.browse_req.insert(key));
        }
    }
    if let Some((remote, size)) = focus {
        start_preview(user, &remote, size);
    }
    refresh();
}

pub(crate) fn close_picker() {
    with(|s| {
        s.picker = None;
        s.picker_rect = None;
        s.picker_hits.clear();
    });
    refresh();
}

/// Picker: preview candidate `remote`.
pub(crate) fn picker_focus(remote: String, size: u64) {
    let Some(user) = with(|s| s.picker.as_mut().map(|p| {
        p.focus = Some(remote.clone());
        p.user.clone()
    }))
    .flatten() else {
        return;
    };
    start_preview(&user, &remote, size);
}

/// Picker: "Use this cover" — the clean preview becomes the folder's cover:
/// written into the job's folder now (or once its songs are in), or kept
/// as the pick for a download still to come.
pub(crate) fn picker_use() {
    let Some((user, dir, remote, clean)) = with(|s| {
        let p = s.picker.as_ref()?;
        let remote = p.focus.clone()?;
        let clean = preview_in(s, &p.user, &remote)?.clean()?;
        Some((p.user.clone(), p.dir.clone(), remote, clean))
    })
    .flatten() else {
        return;
    };
    let key = (user.clone(), dir.clone());
    let name = lime_slsk::model::base_name(&dir).to_string();
    match job_for_folder(&key) {
        Some(i) => assign_cover(i, cover::Pick::Clean(clean)),
        None => {
            with(|s| s.cover_pick.insert(key.clone(), (remote, cover::Pick::Clean(clean))));
        }
    }
    // The pick holds the clean image; the folder's previews leave quarantine.
    let k = lime_slsk::client::folder_key(&dir);
    discard_previews(|p| p.user == user && lime_slsk::client::folder_key(p.dir()) == k);
    with(|s| s.note = format!("Cover chosen for {name}"));
    close_picker();
}

/// Give job `i` the user's pick. A job already handed off (moved to the
/// watch folder / offered for import) gets it in the album's current
/// places: its library folder once imported, else the folder itself.
pub(crate) fn assign_cover(i: usize, pick: cover::Pick) {
    let client = conn::client();
    if client.is_none() && matches!(pick, cover::Pick::Remote { .. }) {
        with(|s| s.note = "Not connected.".into());
        refresh();
        return;
    }
    let late = with(|s| s.jobs.get(i).is_some_and(|j| j.notified)).unwrap_or(false);
    let (targets, lib) = if late { late_targets(i) } else { (Vec::new(), Vec::new()) };
    if late && targets.is_empty() {
        with(|s| s.note = "The album folder is gone, so the cover has nowhere to go.".into());
        refresh();
        return;
    }
    with(|s| {
        let Some(t) = s.jobs.get_mut(i).and_then(|j| j.cover.as_mut()) else { return };
        if late {
            t.set_late_targets(targets, lib);
        }
        let net: &dyn cover::Net = match &client {
            Some(c) => &**c,
            None => &NoNet,
        };
        match pick {
            cover::Pick::Clean(c) => t.choose_clean(net, c),
            cover::Pick::Remote { path, size } => {
                t.choose_remote(net, &path, size);
            }
        }
    });
    tick_covers();
    refresh();
}

/// Where a late pick for job `i` goes: the library folders of the tracks
/// imported from the album's folder (watch-folder or "Import"), plus the
/// album's folder while it still holds the songs. Second: the library
/// folders (their tracks pick the cover up).
fn late_targets(i: usize) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Some((dest, to)) = with(|s| s.jobs.get(i).map(|j| (j.dest.clone(), j.deliver_to.clone()))).flatten() else { return (Vec::new(), Vec::new()) };
    let here = to.unwrap_or_else(|| dest.clone());
    let same = |a: &str, b: &Path| a.trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'));
    let mut lib: Vec<PathBuf> = app::with(|a| {
        let batches = a.db.import_batches(200).unwrap_or_default();
        batches
            .into_iter()
            .filter(|b| !b.undone && (same(&b.source, &here) || same(&b.source, &dest)))
            .flat_map(|b| b.track_ids)
            .filter_map(|id| a.db.path_of(id).ok().flatten())
            .filter_map(|p| Path::new(&p).parent().map(Path::to_path_buf))
            .collect()
    })
    .unwrap_or_default();
    lib.sort();
    lib.dedup();
    let mut targets = lib.clone();
    let has_audio = |d: &Path| std::fs::read_dir(d).map(|rd| rd.flatten().any(|e| classify(&e.file_name().to_string_lossy(), 1) == FileClass::Audio)).unwrap_or(false);
    for d in [here, dest] {
        if has_audio(&d) && !targets.iter().any(|t| same(&t.to_string_lossy(), &d)) {
            targets.push(d);
        }
    }
    (targets, lib)
}

/// A cover went into library folders: re-read those tracks' artwork.
fn refresh_library(dirs: Vec<PathBuf>) {
    let paths: Vec<PathBuf> = app::with(|a| a.db.file_index().map(|ix| ix.into_keys().map(PathBuf::from).filter(|p| p.parent().is_some_and(|d| dirs.iter().any(|x| x == d))).collect()).unwrap_or_default()).unwrap_or_default();
    if paths.is_empty() {
        return;
    }
    if crate::jobs::busy() || app::is_scanning() {
        with(|s| s.note = "Cover saved. The library shows it after the next rescan.".into());
        return;
    }
    crate::jobs::run("Updating album artwork\u{2026}", move |db| {
        let _ = lime_scan::refresh_files(db, &paths, &lime_scan::ScanOptions { artwork: true, import_rating: false });
        Box::new(crate::jobs::refresh_all)
    });
}

/// Delete matching previews (cancel + remove their quarantine folders).
fn discard_previews(f: impl Fn(&cover::Preview) -> bool) {
    let gone: Vec<cover::Preview> = with(|s| {
        let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut s.previews).into_iter().partition(|p| f(p));
        s.previews = keep;
        gone
    })
    .unwrap_or_default();
    let client = conn::client();
    for p in gone {
        match &client {
            Some(c) => p.discard(&**c),
            None => p.discard(&NoNet),
        }
    }
}

/// Folders whose previews must stay: the open picker's and those of jobs
/// still waiting for a choice.
fn kept_folders(s: &St) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = s.jobs.iter().filter_map(|j| j.cover.as_ref().filter(|t| t.awaiting_choice() || !t.settled()).map(|t| (t.user.clone(), lime_slsk::client::folder_key(&t.dir)))).collect();
    if let Some(p) = &s.picker {
        v.push((p.user.clone(), lime_slsk::client::folder_key(&p.dir)));
    }
    v
}

/// Drop previews of closed searches / finished jobs, and stale ones.
fn prune_previews(search_closed: bool) {
    let keep = with(|s| (kept_folders(s), s.picker.as_ref().and_then(|p| p.focus.clone()))).unwrap_or_default();
    discard_previews(|p| {
        let kept = keep.0.iter().any(|(u, d)| *u == p.user && *d == lime_slsk::client::folder_key(p.dir()));
        let focused = keep.1.as_deref() == Some(p.remote.as_str());
        (search_closed && !kept) || (p.expired() && !focused)
    });
}

/// A folder picture as a job has it.
enum JobImage {
    /// Its checked, re-encoded copy.
    Clean(PathBuf),
    /// Still downloading / being checked.
    Pending,
    /// Turned away (the reason).
    Refused(String),
}

/// The latest job of `user` that downloads picture `remote` (`None` if no
/// job has it, or its download failed: a preview may fetch it itself).
fn job_image(s: &St, user: &str, remote: &str) -> Option<JobImage> {
    s.jobs.iter().rev().filter(|j| j.user == user).find_map(|j| {
        let f = j.files.iter().find(|f| f.is_image() && f.remote.eq_ignore_ascii_case(remote))?;
        if let Some(p) = j.clean_image(remote) {
            return Some(JobImage::Clean(p));
        }
        match &f.check {
            model::Check::Rejected { short, .. } => Some(JobImage::Refused(format!("not used: {short}"))),
            model::Check::Deleted => Some(JobImage::Refused("not used: rejected".into())),
            _ if f.terminal() && !f.completed() => None,
            model::Check::Pending | model::Check::Running => Some(JobImage::Pending),
            // Checked, but its copy is gone (moved or imported elsewhere).
            _ => None,
        }
    })
}

/// Previews: collect checks, follow downloads.
fn tick_previews() {
    // Previews waiting for a job's copy of their picture.
    with(|s| {
        let waiting: Vec<usize> = (0..s.previews.len()).filter(|&i| s.previews[i].is_waiting()).collect();
        for i in waiting {
            let (user, remote) = (s.previews[i].user.clone(), s.previews[i].remote.clone());
            match job_image(s, &user, &remote) {
                Some(JobImage::Clean(p)) => s.previews[i].resolve(Ok(p)),
                Some(JobImage::Refused(why)) => s.previews[i].resolve(Err(why)),
                Some(JobImage::Pending) => {}
                None => s.previews[i].resolve(Err("not downloaded".into())),
            }
        }
    });
    let changed = with(|s| s.previews.iter_mut().fold(false, |acc, p| p.tick() || acc)).unwrap_or(false);
    if changed {
        demo_cover_step();
        refresh();
    }
}

/// Startup: quarantine folders left by an earlier run (a day old).
fn sweep_quarantine() {
    std::thread::spawn(|| {
        let Ok(rd) = std::fs::read_dir(quarantine_dir()) else { return };
        let me = format!("{}-", std::process::id());
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= Duration::from_secs(24 * 3600));
            if old && !e.file_name().to_string_lossy().starts_with(&me) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
}

/// Debug: the late-pick path, driven like a user would (see `demo_late`).
fn demo_late_step() {
    if !with(|s| s.demo_late).unwrap_or(false) {
        return;
    }
    let open = with(|s| s.picker.clone()).flatten();
    match open {
        None => {
            // A finished job whose folder has pictures (per the results).
            let pick = with(|s| s.jobs.iter().rposition(|j| j.notified && j.cover_choice_open() && j.cover.as_ref().is_some_and(|t| !choices_in(s, &t.user, &t.dir).candidates.is_empty()))).flatten();
            if let Some(i) = pick {
                job_choose_cover(i);
            }
        }
        Some(p) if p.focus.is_none() => {
            if let Some(f) = with(|s| choices_in(s, &p.user, &p.dir).candidates.first().cloned()).flatten() {
                picker_focus(f.path, f.size);
            }
        }
        Some(p) => {
            let ready = with(|s| p.focus.as_deref().and_then(|f| preview_in(s, &p.user, f)).is_some_and(|x| x.clean().is_some())).unwrap_or(false);
            if ready {
                with(|s| s.demo_late = false);
                picker_use();
            }
        }
    }
}

/// Debug/screenshots: open the picker on the first candidate shown.
fn demo_cover_step() {
    demo_late_step();
    let Some((user, dir, remote, size)) = with(|s| {
        if !s.demo_cover || s.picker.is_some() {
            return None;
        }
        let first = s.files.iter().find(|h| h.cover).map(|h| (h.user.clone(), h.dir().to_string(), h.file.path.clone(), h.file.size)).or_else(|| {
            s.cands.iter().find_map(|c| choices_in(s, &c.c.user, &c.c.dir).candidates.first().map(|f| (c.c.user.clone(), c.c.dir.clone(), f.path.clone(), f.size)))
        })?;
        s.demo_cover = false;
        Some(first)
    })
    .flatten() else {
        return;
    };
    open_picker(&user, &dir, Some((remote, size)));
}

pub(crate) fn copy_path(i: usize) {
    if let Some(c) = cand(i) {
        lime_ui::sys::set_clipboard_text(&format!("{}\\{}", c.c.user, c.c.dir));
        with(|s| s.note = "Copied the folder path.".into());
        refresh();
    }
}

// ------------------------------------------------------------- transfers --

fn retry_base() -> Duration {
    if mock::enabled() {
        Duration::from_secs(3)
    } else {
        Duration::from_secs(10)
    }
}

fn on_download(info: lime_slsk::DownloadInfo) {
    let rb = retry_base();
    // Every job holding this id (a file queued twice shares one id).
    with(|s| {
        model::apply_download(&mut s.jobs, &info, rb);
        for p in &mut s.previews {
            p.on_download(&info);
        }
    });
}

/// Poll progress (bytes) while something is moving.
fn poll_downloads() {
    let active = with(|s| s.jobs.iter().any(|j| !j.finished() || j.cover.as_ref().is_some_and(|t| t.holds_album())) || s.previews.iter().any(|p| p.download_id().is_some())).unwrap_or(false);
    let Some(c) = conn::client() else { return };
    if active {
        for d in c.downloads() {
            on_download(d);
        }
    }
    let sharing = with(|s| s.cfg.share.enabled).unwrap_or(false);
    if sharing {
        let ups = c.uploads();
        with(|s| s.uploads = ups);
    }
}

/// Finished jobs: deliver to the watch folder, notify.
fn check_jobs() {
    let done: Vec<Job> = with(|s| {
        let mut v = Vec::new();
        for j in &mut s.jobs {
            if j.finished() && !j.notified {
                j.notified = true;
                v.push(j.clone());
            }
        }
        v
    })
    .unwrap_or_default();
    for j in done {
        // The pictures' quarantine: originals were deleted (or held as
        // rejected); nothing in it is needed any more.
        if let Some(q) = &j.img_quarantine {
            let _ = std::fs::remove_dir_all(q);
        }
        let bad = j.failed_count();
        let rej = j.rejected_count();
        with(|s| {
            s.note = match (j.ok_count(), bad, rej) {
                (0, _, 0) => format!("{}: nothing downloaded", j.name),
                (0, _, _) => format!("{}: every file was rejected", j.name),
                (_, 0, 0) => format!("Downloaded {}", j.name),
                (_, _, 0) => format!("Downloaded {} files of {}, {bad} failed", j.ok_count(), j.name),
                _ => format!("Downloaded {} ({})", j.name, j.state_text()),
            }
        });
        refresh();
        if j.ok_count() == 0 {
            continue;
        }
        match &j.deliver_to {
            Some(to) => {
                // Only checked files are in staging now (rejected ones were
                // moved out): hand the folder over.
                let (from, to, seq) = (j.dest.clone(), to.clone(), j.seq);
                std::thread::spawn(move || {
                    let r = move_dir(&from, &to).map_err(|e| e.to_string());
                    DELIVERED.lock().unwrap_or_else(|e| e.into_inner()).push((seq, r));
                    conn::post(3);
                });
            }
            None => announce(&j, j.dest.clone()),
        }
    }
    sidebar_refresh();
    // Debug: Details of the first rejected song (after a repaint).
    let demo = with(|s| {
        if !s.demo_details {
            return None;
        }
        let at = s.jobs.iter().enumerate().find_map(|(i, j)| (j.notified).then(|| j.files.iter().position(|f| matches!(f.check, model::Check::Rejected { .. }) && model::is_audio_name(&f.remote)).map(|k| (i, k))).flatten())?;
        s.demo_details = false;
        for j in &mut s.jobs {
            j.open = j.rejected_count() > 0;
        }
        Some(at)
    })
    .flatten();
    if let Some((i, k)) = demo {
        file_details(i, k);
    }
}

/// Folders moved out of staging: (job seq, where it went or the error).
static DELIVERED: Mutex<Vec<(u64, Result<PathBuf, String>)>> = Mutex::new(Vec::new());

/// UI thread: finished hand-overs → notifications. True if any.
fn on_delivered() -> bool {
    let done: Vec<(u64, Result<PathBuf, String>)> = std::mem::take(&mut *DELIVERED.lock().unwrap_or_else(|e| e.into_inner()));
    let any = !done.is_empty();
    for (seq, r) in done {
        let job = with(|s| {
            let j = s.jobs.iter_mut().find(|j| j.seq == seq)?;
            if let Ok(p) = &r {
                cover::folder_moved(&j.dest, p);
                j.deliver_to = Some(p.clone());
                j.delivered = true;
            }
            Some(j.clone())
        })
        .flatten();
        let Some(j) = job else { continue };
        match r {
            Ok(p) => announce(&j, p),
            Err(e) => with(|s| s.note = format!("Could not move {} out of Lime\u{2019}s staging folder: {e}", j.name)).unwrap_or(()),
        }
    }
    any
}

/// Artist and album of a downloaded folder: from the first song's tags,
/// else from the folder name without its bracketed year / format noise.
fn album_of(dir: &Path, folder_name: &str) -> (Option<String>, String) {
    let mut songs: Vec<PathBuf> = std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && lime_tags::is_audio_path(p)).collect()).unwrap_or_default();
    songs.sort();
    let tags = songs.first().and_then(|p| lime_tags::read(p).ok());
    let (fa, falbum) = model::album_from_folder(folder_name);
    let clean = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match tags.and_then(|t| clean(t.album.clone()).map(|al| (clean(t.album_artist).or(clean(t.artist)), al))) {
        Some((artist, album)) => (artist.or(fa), album),
        None => (fa, falbum),
    }
}

/// "Downloaded: <album>" notification for a delivered folder.
fn announce(j: &Job, at: PathBuf) {
    let rej = j.rejected_count();
    let (artist, album) = album_of(&at, &j.name);
    let title = format!("Downloaded: {album}");
    // Second line: the artist, and what was turned away.
    let mut detail = artist.unwrap_or_default();
    if rej > 0 {
        let note = format!("{} rejected, see Transfers", model::files_n(rej));
        detail = if detail.is_empty() { note } else { format!("{detail} \u{b7} {note}") };
    }
    if j.watch {
        crate::toast::notify(&title, &detail, "Moved to your watch folder. Lime imports it automatically.", None);
        return;
    }
    let sub = format!("{} from {}. Add to your library?", model::files_n(j.ok_count()), j.user);
    crate::toast::notify(&title, &detail, &sub, Some(at.clone()));
    if with(|s| std::mem::take(&mut s.demo_import)).unwrap_or(false) {
        import_folder(at);
    }
}

/// Send newly downloaded files to the checker.
fn start_checks() {
    let Some((tasks, md5, filter_on)) = with(|s| {
        let (md5, on) = (s.cfg.verify_flac, s.cfg.check_files);
        let mut v = Vec::new();
        for j in &mut s.jobs {
            for (k, f) in j.files.iter_mut().enumerate() {
                if !f.completed() || f.check != model::Check::Pending {
                    continue;
                }
                let Some(path) = f.info.as_ref().and_then(|i| i.local_path.clone()) else { continue };
                f.check = model::Check::Running;
                let out = f.image.as_ref().map(|i| j.dest.join(&i.sub));
                v.push((j.seq, k, path, f.advertised(), j.filter.clone(), out));
            }
        }
        (v, md5, on)
    }) else {
        return;
    };
    for (job, file, path, adv, filter, out_dir) in tasks {
        verify::submit(verify::Task { job, file, path, adv, filter, check_filter: filter_on, md5, out_dir });
    }
}

/// Apply finished checks: rejected files leave staging for the holding
/// area. True if anything changed.
fn apply_checks() -> bool {
    let done = verify::drain();
    if done.is_empty() {
        return false;
    }
    for d in done {
        let check = match d.result {
            Ok(summary) => model::Check::Passed(summary),
            Err(r) => {
                let dir = verify::rejected_dir().join(format!("{}-{}", std::process::id(), d.job));
                let held = if d.path.exists() { verify::hold(&d.path, &dir) } else { None };
                model::Check::Rejected { problem: r.problem, reason: r.reason, short: r.short, details: r.details, held }
            }
        };
        with(|s| {
            let Some(j) = s.jobs.iter_mut().find(|j| j.seq == d.job) else { return };
            let dest = j.dest.clone();
            if let Some(f) = j.files.get_mut(d.file) {
                f.check = check;
                if let (Some(img), Some(c)) = (f.image.as_mut(), &d.clean) {
                    img.clean = c.strip_prefix(&dest).ok().map(Path::to_path_buf);
                    // The folder's own cover, re-encoded by Lime: a cover the
                    // user picks later may replace it.
                    let stem = c.file_stem().map(|x| x.to_string_lossy().to_lowercase());
                    if stem.as_deref() == Some("cover") && c.parent() == Some(dest.as_path()) {
                        cover::mark_written(c);
                    }
                }
            }
        });
    }
    true
}

/// A file of job `i` by index, with the job's seq.
fn job_file(i: usize, k: usize) -> Option<(Job, model::JobFile)> {
    with(|s| s.jobs.get(i).and_then(|j| j.files.get(k).map(|f| (j.clone(), f.clone())))).flatten()
}

/// Transfers ▸ rejected file ▸ "Keep anyway": back next to the album
/// (into staging while the job runs, else the delivered folder; a watch
/// folder imports it).
pub(crate) fn file_keep(i: usize, k: usize) {
    let Some((j, f)) = job_file(i, k) else { return };
    if matches!(&f.check, model::Check::Rejected { problem: lime_slsk::verify::Problem::NotText | lime_slsk::verify::Problem::NotImage, .. }) {
        // Not text / not a picture despite its name (possibly a program),
        // or a picture Lime won't decode: never released.
        return;
    }
    let model::Check::Rejected { held: Some(held), .. } = &f.check else {
        with(|s| s.note = "The file is gone from Lime\u{2019}s holding folder.".into());
        refresh();
        return;
    };
    let dir = if j.delivered { j.deliver_to.clone().unwrap_or(j.dest.clone()) } else { f.info.as_ref().and_then(|i| i.local_path.as_ref()).and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or(j.dest.clone()) };
    match verify::release(held, &dir, f.name()) {
        Ok(_) => with(|s| {
            if let Some(x) = s.jobs.get_mut(i).and_then(|j| j.files.get_mut(k)) {
                x.check = model::Check::Kept;
            }
            s.note = format!("Kept {}", f.name());
        })
        .unwrap_or(()),
        Err(e) => with(|s| s.note = format!("Could not move {} back: {e}", f.name())).unwrap_or(()),
    }
    crate::status::kick(); // status:
    refresh();
}

/// "Delete": remove the held file.
pub(crate) fn file_delete(i: usize, k: usize) {
    let Some((_, f)) = job_file(i, k) else { return };
    if let model::Check::Rejected { held: Some(h), .. } = &f.check {
        let _ = std::fs::remove_file(h);
    }
    with(|s| {
        if let Some(x) = s.jobs.get_mut(i).and_then(|j| j.files.get_mut(k)) {
            x.check = model::Check::Deleted;
        }
    });
    crate::status::kick(); // status:
    refresh();
}

/// "Find another copy": search the network for this song, ranking
/// alternatives by title and length (files view).
pub(crate) fn file_find_other(i: usize, k: usize) {
    let Some((j, f)) = job_file(i, k) else { return };
    let (q, title) = another_copy_query(&f.remote);
    let wanted = vec![WantedTrack { title: title.clone(), duration_secs: f.advertised().duration() }];
    with(|s| s.complete_override = Some(false));
    start_search(&q, wanted, format!("Another copy of \u{201C}{title}\u{201D} ({})", j.name));
}

/// Query + title for another copy of remote file `remote`:
/// "Artist Album Title" words without brackets, track numbers or
/// extensions.
pub fn another_copy_query(remote: &str) -> (String, String) {
    let parts: Vec<&str> = remote.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let file = parts.last().copied().unwrap_or("");
    let stem = file.rsplit_once('.').map(|(a, _)| a).unwrap_or(file);
    // "02 - Song", "1-02. Song", "02 Song" → "Song".
    let title = stem.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '-' | '.' | '_' | ' ' | '\u{2013}')).trim().to_string();
    let title = if title.is_empty() { stem.to_string() } else { title };
    let clean = |s: &str| {
        let mut out = String::new();
        let mut depth = 0;
        for c in s.chars() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = (depth - 1).max(0),
                c if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let n = parts.len();
    let album = if n >= 2 { clean(parts[n - 2]) } else { String::new() };
    let artist = if n >= 3 && !parts[n - 3].starts_with("@@") { clean(parts[n - 3]) } else { String::new() };
    let q = [artist, album, title.clone()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
    (q, title)
}

/// "Details": the technical data behind a rejection.
/// Shown in place under the rejected file (Transfers).
pub(crate) fn file_details(i: usize, k: usize) {
    with(|s| {
        s.tab = Tab::Transfers;
        if let Some(j) = s.jobs.get_mut(i) {
            j.open = true;
            if let Some(f) = j.files.get_mut(k) {
                f.show_details = !f.show_details;
            }
        }
    });
    view::sync_children();
    refresh();
}

/// The text of a rejected file's Details: the raw data, the source, and
/// where the file is held.
pub(crate) fn details_text(j: &Job, f: &model::JobFile) -> Option<String> {
    let model::Check::Rejected { details, held, .. } = &f.check else { return None };
    let place = match held {
        Some(h) => format!("\nHeld in Lime\u{2019}s private folder (removed after 7 days): {}", h.display()),
        None => String::new(),
    };
    Some(format!("From {}: {}\n{details}{place}", j.user, j.name))
}

/// Move a finished folder (rename, or copy + verify + delete across
/// volumes).
fn move_dir(from: &Path, to: &Path) -> std::io::Result<PathBuf> {
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p)?;
    }
    let target = if to.exists() {
        // Never merge into an existing folder.
        (2..100).map(|i| PathBuf::from(format!("{} ({i})", to.display()))).find(|p| !p.exists()).unwrap_or_else(|| to.to_path_buf())
    } else {
        to.to_path_buf()
    };
    if std::fs::rename(from, &target).is_ok() {
        return Ok(target);
    }
    copy_move_dir(from, &target).map(|_| target)
}

/// A link (never followed or copied).
fn is_reparse(md: &std::fs::Metadata) -> bool {
    md.file_type().is_symlink()
}

/// Byte-for-byte comparison of two files (after a copy).
fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(fb.read(&mut bb[..1])? == 0);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// Copy the tree `from` into `to` (recursively). Reparse points (junctions,
/// symlinks) are neither followed nor copied. Every copied file is
/// verified (size + contents). Returns the source files and folders that
/// were copied, deepest folders last.
fn copy_tree_verified(from: &Path, to: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let src = e.path();
        let md = std::fs::symlink_metadata(&src)?;
        if is_reparse(&md) {
            continue;
        }
        let dst = to.join(e.file_name());
        if md.is_dir() {
            copy_tree_verified(&src, &dst, files, dirs)?;
            dirs.push(src);
        } else if md.is_file() {
            std::fs::copy(&src, &dst)?;
            if !same_contents(&src, &dst)? {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("copy of {} does not match", src.display())));
            }
            files.push(src);
        }
    }
    Ok(())
}

/// Cross-volume move: copy everything (subfolders too) into a hidden temp
/// folder next to `target`, verify, reveal it with one rename, then delete
/// only the source files and folders that were copied and verified
/// (folders only once empty). Anything else (reparse points, files that
/// appeared meanwhile) stays in `from`.
fn copy_move_dir(from: &Path, target: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(from)?;
    if is_reparse(&md) || !md.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a plain folder"));
    }
    let tmp = target.with_file_name(format!(".lime-{}", target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    if let Err(e) = copy_tree_verified(from, &tmp, &mut files, &mut dirs) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, target)?;
    for f in &files {
        std::fs::remove_file(f)?;
    }
    // Children were pushed before their parents.
    for d in &dirs {
        let _ = std::fs::remove_dir(d);
    }
    let _ = std::fs::remove_dir(from);
    Ok(())
}

/// Notification ▸ Import: add a downloaded folder with lime-ops' importer.
pub(crate) fn import_folder(dir: PathBuf) {
    if crate::jobs::busy() {
        crate::ui::message("Lime is busy with another task; try Import again in a moment.");
        return;
    }
    let mode = with(|s| lime_ops::import::Mode::parse(&s.cfg.import_mode)).flatten().unwrap_or(lime_ops::import::Mode::Copy);
    let online = app::settings().online.library;
    let label = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let allowed = with(|s| s.cfg.download_dir()).unwrap_or_default();
    crate::jobs::run(&format!("Importing {label}\u{2026}"), move |db| {
        use lime_ops::import::{self, ImportOptions, Mode};
        let root = db.folders().ok().and_then(|f| f.first().map(PathBuf::from));
        let mode = if root.is_none() { Mode::InPlace } else { mode };
        let mut o = ImportOptions::new(mode, crate::importer::journal_dir(), std::env::temp_dir().join("Lime Import"));
        o.library_root = root;
        o.allowed_roots = vec![allowed];
        let client = lime_rip::online::HttpClient::new(Duration::from_secs(20));
        let get = |u: &str| client.get(u);
        let f = lime_ops::mb::Fetcher::online(&get, false);
        let res = import::import_path(db, &dir, &o, online.then_some(&f));
        Box::new(move || {
            crate::jobs::refresh_all();
            match res {
                Ok(r) if r.summary.is_empty() => crate::toast::show("Nothing new to import", &format!("{label} is already in your library"), None, false),
                Ok(r) => {
                    let mut sub = mode.label().to_string();
                    if !r.failed.is_empty() {
                        sub.push_str(&format!(" \u{b7} {} files failed", r.failed.len()));
                    }
                    crate::toast::show(&r.summary, &sub, r.batch_id, !r.reviews.is_empty());
                }
                Err(e) => crate::toast::show_problem("Import failed", &e.to_string()),
            }
        })
    });
}

pub(crate) fn job_cancel(i: usize) {
    let (Some(c), Some(ids)) = (conn::client(), with(|s| s.jobs.get(i).map(|j| j.files.iter().filter(|f| !f.terminal()).filter_map(|f| f.id).collect::<Vec<_>>())).flatten()) else { return };
    for id in ids {
        c.cancel_download(id, true);
    }
    let key = with(|s| {
        let t = s.jobs.get_mut(i).and_then(|j| j.cover.as_mut())?;
        t.cancel(&*c);
        Some((t.user.clone(), lime_slsk::client::folder_key(&t.dir)))
    })
    .flatten();
    if let Some((u, k)) = key {
        discard_previews(|p| p.user == u && lime_slsk::client::folder_key(p.dir()) == k);
    }
}

/// Drive every job's cover fetch (timeouts, validation workers). While
/// disconnected nothing is sent (`NoNet`); workers still finish.
fn tick_covers() {
    let client = conn::client();
    let lib = with(|s| {
        let mut lib = Vec::new();
        for j in &mut s.jobs {
            let (done, paths) = (j.files_finished(), j.completed_paths());
            // A cover from the job's own pictures: once every file is in
            // and checked.
            let from_job = j.cover.as_ref().and_then(|t| t.job_image()).map(str::to_string);
            if let (Some(remote), true) = (from_job, done && j.checks_done()) {
                let clean = j.clean_image(&remote);
                if let Some(t) = j.cover.as_mut() {
                    t.job_image_done(clean, &paths);
                }
            }
            if let Some(t) = j.cover.as_mut().filter(|t| !t.settled()) {
                match &client {
                    Some(c) => t.tick(&**c, done, &paths),
                    None => t.tick(&NoNet, done, &paths),
                }
                // A late pick landed in library folders: refresh them.
                if t.settled() {
                    lib.append(&mut t.lib_refresh);
                }
            }
        }
        lib
    })
    .unwrap_or_default();
    if !lib.is_empty() {
        refresh_library(lib);
    }
}

/// Stand-in network while disconnected.
struct NoNet;

impl cover::Net for NoNet {
    fn browse_folder(&self, _: &str, _: &str) {}
    fn download(&self, _: &str, _: &str, _: u64, _: &Path) -> u64 {
        0
    }
    fn cancel(&self, _: u64) {}
}

pub(crate) fn job_retry(i: usize) {
    let Some(c) = conn::client() else { return };
    let ids = with(|s| {
        let j = s.jobs.get_mut(i)?;
        j.notified = false;
        Some(j.files.iter().filter(|f| f.terminal() && !f.completed()).filter_map(|f| f.id).collect::<Vec<_>>())
    })
    .flatten()
    .unwrap_or_default();
    for id in ids {
        c.retry_download(id);
    }
}

pub(crate) fn file_cancel(i: usize, k: usize) {
    if let (Some(c), Some(Some(id))) = (conn::client(), with(|s| s.jobs.get(i).and_then(|j| j.files.get(k)).map(|f| f.id)).flatten()) {
        c.cancel_download(id, true);
    }
}

pub(crate) fn file_retry(i: usize, k: usize) {
    if let (Some(c), Some(Some(id))) = (conn::client(), with(|s| s.jobs.get(i).and_then(|j| j.files.get(k)).map(|f| f.id)).flatten()) {
        with(|s| s.jobs[i].notified = false);
        c.retry_download(id);
    }
}

pub(crate) fn job_open_folder(i: usize) {
    let Some(p) = with(|s| s.jobs.get(i).map(|j| if j.delivered { j.deliver_to.clone().unwrap_or(j.dest.clone()) } else { j.dest.clone() })).flatten() else { return };
    open_path(&p);
}

/// Transfers ▸ "Choose…": the cover picker for job `i`'s remote folder
/// (the listing is asked for again when needed), also after the songs are
/// done or imported.
pub(crate) fn job_choose_cover(i: usize) {
    let Some((u, d)) = with(|s| s.jobs.get(i).and_then(|j| j.cover.as_ref()).map(|t| (t.user.clone(), t.dir.clone()))).flatten() else { return };
    open_picker(&u, &d, None);
}

pub(crate) fn open_path(p: &Path) {
    let _ = std::fs::create_dir_all(p);
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(p).spawn();
}

pub(crate) fn clear_finished() {
    if let Some(c) = conn::client() {
        c.clear_finished_downloads();
    }
    with(|s| s.jobs.retain(|j| !j.finished()));
    // Previews of cleared jobs leave quarantine (unless still in view).
    let keep = with(|s| {
        let mut v = kept_folders(s);
        v.extend(s.last_groups.iter().map(|g| (g.user.clone(), lime_slsk::client::folder_key(&g.dir))));
        v
    })
    .unwrap_or_default();
    discard_previews(|p| !keep.iter().any(|(u, d)| *u == p.user && *d == lime_slsk::client::folder_key(p.dir())));
    sidebar_refresh();
    refresh();
}

/// After a reconnect the new client knows nothing: queue unfinished files
/// again (the `.part` files resume).
fn requeue_jobs() {
    let Some(c) = conn::client() else { return };
    with(|s| {
        for p in &mut s.previews {
            p.requeue(&*c);
        }
        for j in &mut s.jobs {
            if let Some(t) = j.cover.as_mut() {
                if t.waiting_for_listing() {
                    s.cover_req.insert((t.user.clone(), t.dir.clone()));
                }
                t.requeue(&*c);
            }
            for f in &mut j.files {
                if !f.terminal() {
                    let dir = f.image.as_ref().map(|i| i.dl_dir.clone()).unwrap_or_else(|| j.dest.clone());
                    f.id = Some(c.download(&j.user, &f.remote, Some(f.size), Some(dir)));
                    f.info = None;
                }
            }
        }
    });
}

// ---------------------------------------------------------------- events --

/// UI thread: `Msg::Slsk` (see [`conn::post`]).
pub fn on_app(wp: usize) {
    if wp == 0 {
        conn::woke();
    }
    if wp == 1 {
        provider::take_pending();
        return;
    }
    let st = conn::status();
    let prev = with(|s| s.last_status.replace(st.clone())).flatten();
    if prev.as_ref() != Some(&st) {
        if st.is_connected() && !prev.as_ref().is_some_and(|p| p.is_connected()) {
            requeue_jobs();
            sync_wishlist();
            if let Some((q, wanted, label)) = with(|s| s.pending.take()).flatten() {
                start_search(&q, wanted, label);
            }
            if let Some((u, d)) = with(|s| s.pending_browse.take()).flatten() {
                browse::open_demo(&u, &d);
            }
        }
        if !st.is_connected() {
            with(|s| {
                s.alt_token = None;
                if s.token.take().is_some() {
                    s.started = None;
                }
            });
        }
        view::sync_children();
        // The Missing view's "Search Soulseek" button follows the connection.
        crate::missing_view::refresh();
    }
    let mut repaint = false;
    if wp == 2 {
        repaint |= apply_checks();
    }
    repaint |= on_delivered();
    let mut ready: Vec<((String, String), bool)> = Vec::new();
    let mut covers: Vec<((String, String), Vec<FileEntry>)> = Vec::new();
    let mut progress = false;
    let mut wish_tokens: Vec<u32> = Vec::new(); // wish
    for e in conn::drain() {
        match e {
            Event::SearchResponse { token, .. } => with(|s| {
                if s.token == Some(token) || s.alt_token == Some(token) {
                    s.dirty = true;
                } else if s.wishes.contains_key(&token) {
                    // wish: matched against the album once the results settle.
                    wish_tokens.push(token);
                }
            })
            .unwrap_or(()),
            // wish: the server searched a wish / sent its interval.
            Event::WishlistSearched { token, .. } => wish::on_searched(token),
            Event::WishlistInterval { .. } => wish::sync(),
            Event::SearchQueued { token, wait } => with(|s| {
                if s.token == Some(token) {
                    s.note = format!("The search starts in {} s. Soulseek limits how often you can search.", wait.as_secs().max(1));
                    repaint = true;
                }
            })
            .unwrap_or(()),
            Event::FolderContents { user, token, folders, .. } => {
                let mine = browse::on_contents(&user, token, &folders);
                with(|s| {
                    // Waiting requests match the listing by path in any case.
                    let waiting: Vec<(String, String)> = s.cover_req.iter().chain(s.browse_req.iter()).filter(|(u, _)| *u == user).cloned().collect();
                    for key in waiting {
                        let Some(files) = listing_for(&key.1, &folders) else { continue };
                        s.art.insert(key.clone(), lime_slsk::cover::artwork_images(&key.1, &folders));
                        if s.cover_req.remove(&key) {
                            covers.push((key.clone(), files.clone()));
                            s.browsed.entry(key.clone()).or_insert(files.clone());
                        }
                        if s.browse_req.remove(&key) {
                            s.browsed.insert(key.clone(), files);
                            if let Some(i) = s.folder_dl.iter().position(|(k, _, _)| *k == key) {
                                let (_, _, pick) = s.folder_dl.remove(i);
                                ready.push((key, pick));
                            }
                        }
                    }
                    if mine {
                        // Browse view listings also complete the search rows.
                        for f in &folders {
                            if let Some(files) = listing_for(&f.path, std::slice::from_ref(f)) {
                                s.browsed.insert((user.clone(), f.path.clone()), files);
                                s.art.insert((user.clone(), f.path.clone()), lime_slsk::cover::artwork_images(&f.path, &folders));
                            }
                        }
                    }
                    s.dirty = true;
                });
                repaint = true;
            }
            Event::BrowseFailed { user, token, folder, error } => {
                browse::on_failed(&user, token, error);
                if let Some(dir) = folder {
                    let key = (user.clone(), dir);
                    // "Download whole folder": use the search hits now.
                    let fell_back = with(|s| {
                        s.browse_req.remove(&key);
                        s.folder_dl.iter().position(|(k, _, _)| *k == key).map(|i| s.folder_dl.remove(i).2)
                    })
                    .flatten();
                    if let Some(pick) = fell_back {
                        folder_dl_fallback(key, pick);
                    }
                }
                repaint = true;
            }
            Event::Download(info) => {
                // Byte progress of a running transfer only moves bars:
                // coalesced below (state changes repaint at once).
                if info.state == lime_slsk::DownloadState::Transferring && is_running(info.id) {
                    progress = true;
                } else {
                    repaint = true;
                }
                on_download(info);
            }
            Event::Upload(_) => repaint = true,
            Event::ShareRescanned { dirs, files } => {
                with(|s| s.share_counts = Some((dirs, files)));
                prefs::on_rescanned(dirs, files);
                repaint = true;
            }
            Event::PortMapping { port, mapped, detail } => with(|s| {
                s.note = if mapped { format!("Port {port} mapped with UPnP.") } else { format!("UPnP could not map port {port}: {detail}") };
            })
            .unwrap_or(()),
            Event::PeerUnreachable { user } => with(|s| s.note = format!("Could not reach {user}.")).unwrap_or(()),
            Event::Disconnected { .. } => repaint = true,
            _ => {}
        }
    }
    for t in wish_tokens {
        wish::on_results(t); // wish
    }
    for (key, pick) in ready {
        if let Some(files) = with(|s| s.browsed.get(&key).cloned()).flatten() {
            queue_folder(&key, files, pick);
        }
    }
    if let (false, Some(client)) = (covers.is_empty(), conn::client()) {
        with(|s| {
            for (key, files) in &covers {
                for t in s.jobs.iter_mut().filter_map(|j| j.cover.as_mut()) {
                    if t.user == key.0 && t.dir == key.1 {
                        t.on_listing(&*client, files);
                    }
                }
            }
        });
        repaint = true;
    }
    start_checks();
    check_jobs();
    if repaint {
        tick_previews();
        demo_cover_step();
    }
    if repaint || prev.as_ref() != Some(&st) {
        refresh();
        crate::status::kick(); // status: sidebar dot / badge
    } else if progress && LAST_PROGRESS_PAINT.with(|t| t.get().is_none_or(|t| t.elapsed() >= PROGRESS_PAINT_EVERY)) {
        // At most ~8 progress repaints a second however many transfers run
        // (the 500 ms poll repaints the last state).
        LAST_PROGRESS_PAINT.with(|t| t.set(Some(Instant::now())));
        refresh();
    }
}

const PROGRESS_PAINT_EVERY: Duration = Duration::from_millis(120);

thread_local! {
    static LAST_PROGRESS_PAINT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// A job file with this download id is already transferring.
fn is_running(id: u64) -> bool {
    with(|s| s.jobs.iter().any(|j| j.files.iter().any(|f| f.id == Some(id) && matches!(f.state(), Some(lime_slsk::DownloadState::Transferring))))).unwrap_or(false)
}

/// Notes are transient on the main screen: clear one a few seconds after
/// it last changed. True if it was cleared.
fn expire_note() -> bool {
    let main = with(|s| s.page() == Page::Main).unwrap_or(false);
    with(|s| {
        if s.note != s.note_seen {
            s.note_seen = s.note.clone();
            s.note_at = Some(Instant::now());
            return false;
        }
        if main && !s.note.is_empty() && s.note_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(8)) {
            s.note.clear();
            s.note_seen.clear();
            return true;
        }
        false
    })
    .unwrap_or(false)
}

/// UI timer (100 ms).
pub fn poll() {
    if !unlocked() {
        return;
    }
    let (dirty, due) = with(|s| (s.dirty, s.last_build.is_none_or(|t| t.elapsed() >= Duration::from_millis(400)))).unwrap_or((false, false));
    if dirty && due {
        rebuild();
    }
    let poll_due = with(|s| {
        let due = s.last_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if due {
            s.last_poll = Some(Instant::now());
        }
        due
    })
    .unwrap_or(false);
    if poll_due {
        poll_downloads();
        folder_dl_timeouts();
        tick_covers();
        tick_previews();
        prune_previews(false);
        demo_late_step();
        start_checks();
        check_jobs();
        wish::tick(); // wish: finds, delivered downloads, demo
        expire_note();
        if shown() {
            // Status countdowns, speeds, "searching…".
            refresh();
        }
    }
}

// ------------------------------------------------------------ preferences --

pub fn open_prefs() {
    prefs::open(false);
}

/// Settings changed in the dialog: apply sharing to the live client.
pub(crate) fn apply_prefs(old: &SlskSettings) {
    let new = with(|s| s.cfg.clone()).unwrap_or_default();
    save_cfg();
    if new.cover_mode() != old.cover_mode() {
        // Cover rows / the Covers line follow the setting.
        rebuild();
    }
    if let Some(c) = conn::client() {
        if new.share != old.share {
            c.set_share_config(new.share.to_config());
        }
        if new.wishlist_missing != old.wishlist_missing || new.wishlist_albums != old.wishlist_albums {
            sync_wishlist(); // wish: also the size
        }
        let net = new.listen_port != old.listen_port || new.upnp != old.upnp || new.download_dir != old.download_dir || new.incomplete_dir != old.incomplete_dir;
        if net || new.username != old.username {
            with(|s| s.note = "Reconnect to use the new account / network settings.".into());
        }
    }
    sidebar_refresh();
    refresh();
}

// ------------------------------------------------------------------ debug --

/// Close the "Downloaded" notification (debug / screenshots).
pub fn hide_notify() {
    crate::toast::hide_notify();
}

/// `--open-dialog slsk[...]` (debug/screenshots).
pub fn debug(name: &str) {
    match name {
        "slsk" => app::set_source(Source::Soulseek),
        "slsk-agree" => {
            with(|s| s.agree = true);
            refresh();
        }
        "slsk-accept" => accept_terms(),
        "slsk-login" => {
            let user = std::env::var("LIME_SLSK_DEMO_USER").unwrap_or_else(|_| "lime_tester".into());
            login(user, "mock-password".into(), true);
        }
        "slsk-login-form" => view::demo_login_form(),
        "slsk-prefs" => prefs::open(false),
        "slsk-prefs-sharing" => prefs::open(true),
        "slsk-transfers" => {
            with(|s| s.tab = Tab::Transfers);
            refresh();
        }
        "slsk-expand" => {
            with(|s| {
                let keys: Vec<_> = s.cands.iter().take(1).map(|c| c.key()).collect();
                s.sel = keys.first().cloned();
                s.expanded.extend(keys);
                view::layout_rows_in(s);
            });
            refresh();
        }
        "slsk-albums" | "slsk-files" => {
            with(|s| {
                s.cfg.filter.complete = name == "slsk-albums";
                s.complete_override = None;
                view::layout_rows_in(s);
            });
            rebuild();
        }
        "slsk-demo-expand" => with(|s| s.demo = 1).unwrap_or(()),
        "slsk-demo-download" => with(|s| s.demo = 2).unwrap_or(()),
        "slsk-demo-download-all" => with(|s| s.demo = 3).unwrap_or(()),
        "slsk-demo-import" => with(|s| s.demo_import = true).unwrap_or(()),
        // status: sidebar dot states without a server.
        "slsk-status-retry" => conn::debug_status(conn::Status::Waiting { reason: "server closed the connection".into(), retry_at: Instant::now() + Duration::from_secs(12) }),
        "slsk-status-error" => conn::debug_status(conn::Status::Error("Login failed: wrong password for this username.".into())),
        // The in-place pills in five states on the first file rows.
        "slsk-demo-pills" => with(|s| s.demo_pills = true).unwrap_or(()),
        // Open "Details" of the first rejected song once its job is done.
        "slsk-demo-details" => with(|s| s.demo_details = true).unwrap_or(()),
        // Preview the first cover candidate shown (picker with thumbnail).
        "slsk-demo-cover" => with(|s| s.demo_cover = true).unwrap_or(()),
        "slsk-demo-late" => with(|s| s.demo_late = true).unwrap_or(()),
        // Open the picker for the first job waiting for a cover choice.
        "slsk-demo-choose" => {
            if let Some(i) = with(|s| s.jobs.iter().position(|j| j.cover_choice_open())).flatten() {
                job_choose_cover(i);
            }
        }
        "slsk-cover-auto" | "slsk-cover-ask" | "slsk-cover-never" => {
            with(|s| s.cfg.cover_mode = Some(match name { "slsk-cover-auto" => CoverMode::Auto, "slsk-cover-never" => CoverMode::Never, _ => CoverMode::Ask }));
            rebuild();
        }
        "slsk-download" => download_cand(0),
        // The wishlist end to end (mock + scratch profile).
        "wish-demo" => wish::start_demo(),
        // "slsk-browse:USER|FOLDER": open the browse view once connected.
        n if n.starts_with("slsk-browse:") => {
            let (u, d) = n[12..].split_once('|').unwrap_or((&n[12..], ""));
            let (u, d) = (u.to_string(), d.to_string());
            if conn::client().is_some() {
                browse::open_demo(&u, &d);
            } else {
                with(|s| s.pending_browse = Some((u, d)));
            }
        }
        "slsk-download2" => download_cand(1),
        "slsk-notify" => {
            let name = "Ken Carson - A Great Chaos (Deluxe) (2024) [FLAC] {WEB 24-44.1}";
            let (artist, album) = model::album_from_folder(name);
            crate::toast::notify(&format!("Downloaded: {album}"), &artist.unwrap_or_default(), &format!("{} from seymourkitty. Add to your library?", model::files_n(9)), Some(config::default_download_dir().join(name)));
        }
        n if n.starts_with("slsk-search:") => start_search(&n[12..], Vec::new(), String::new()),
        n if n.starts_with("slsk-missing:") => {
            // "slsk-missing:Artist|Album|t1;t2" — a missing-tracks request.
            let p: Vec<&str> = n[13..].split('|').collect();
            let items: Vec<lime_ops::missing::MissingItem> = p
                .get(2)
                .map(|t| t.split(';').collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|t| lime_ops::missing::MissingItem { artist: p.first().unwrap_or(&"").to_string(), album: p.get(1).unwrap_or(&"").to_string(), title: Some(t.to_string()), ..Default::default() })
                .collect();
            provider::request(items);
            provider::take_pending();
        }
        _ => {}
    }
}

#[cfg(test)]
mod secfix_tests {
    use super::*;

    /// N-7: the folder sanitizer is the shared one.
    #[test]
    fn folder_sanitizer_blocks_device_names() {
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("COM\u{b9}"), "_COM\u{b9}");
        assert_eq!(sanitize("CONOUT$"), "_CONOUT$");
        assert_eq!(sanitize("lpt0 . "), "_lpt0");
        assert_eq!(sanitize("Album\u{202e}3pm.exe"), "Album3pm.exe");
        assert_eq!(sanitize("a:b\\c"), "a_b_c");
        assert_eq!(sanitize(" . "), "Download");
        assert_eq!(sanitize(""), "Download");
        assert_eq!(sanitize("Quiet Harbour (2019) [FLAC]"), "Quiet Harbour (2019) [FLAC]");
    }

    /// status: the Soulseek row's dot, badge and tooltip per state.
    #[test]
    fn sidebar_indicator_states() {
        use crate::status::Dot;
        assert!(status_indicator(true, &Link::Connected { user: "me".into() }, 3, 0, 0).is_none(), "locked: padlock only");
        let ok = status_indicator(false, &Link::Connected { user: "lime_tester".into() }, 3, 1, 1).unwrap();
        assert_eq!(ok.dot, Some(Dot::Ok));
        assert_eq!(ok.badge.as_deref(), Some("3"));
        assert_eq!(ok.tip, "Connected as lime_tester\n3 downloads in progress\nChecking 1 downloaded file\u{2026}\n1 file rejected (see Transfers)");
        let r = status_indicator(false, &Link::Retrying { reason: "server closed the connection".into(), secs: 12 }, 0, 0, 0).unwrap();
        assert_eq!((r.dot, r.badge.clone(), r.tip.as_str()), (Some(Dot::Busy), None, "Reconnecting in 12 s (connection lost: server closed the connection)"));
        assert!(r.animated());
        let off = status_indicator(false, &Link::Off, 0, 0, 0).unwrap();
        assert_eq!((off.dot, off.tip.as_str()), (Some(Dot::Off), "Disconnected"));
        let e = status_indicator(false, &Link::Error("Login failed: wrong password for this username.".into()), 0, 0, 0).unwrap();
        assert_eq!((e.dot, e.tip.as_str()), (Some(Dot::Error), "Disconnected: login rejected (wrong password)"));
        let e = status_indicator(false, &Link::Error("Your account logged in from another place; disconnected.".into()), 0, 0, 0).unwrap();
        assert_eq!(e.tip, "Disconnected: your account logged in from another place");
        assert_eq!(status_indicator(false, &Link::Connecting, 0, 0, 0).unwrap().dot, Some(Dot::Busy));
    }

    #[test]
    fn another_copy_queries() {
        assert_eq!(another_copy_query("@@flac_bazaar\\Juniper Row\\Paper Lanterns (2020) [FLAC]\\02 - Paper Boats.flac"), ("Juniper Row Paper Lanterns Paper Boats".to_string(), "Paper Boats".to_string()));
        assert_eq!(another_copy_query("@@u\\Album\\1-03. Song.mp3").1, "Song");
        assert_eq!(another_copy_query("Song.flac"), ("Song".to_string(), "Song".to_string()));
    }

    #[test]
    fn missing_row_indicator() {
        assert!(crate::missing_view::indicator(None, None).is_none());
        let i = crate::missing_view::indicator(Some(4), Some((10, 40))).unwrap();
        assert_eq!((i.badge.as_deref(), i.spin, i.pct), (Some("4"), true, Some(25)));
        assert_eq!(i.tip, "4 albums with missing songs\nChecking your albums\u{2026} 10 of 40");
        assert_eq!(crate::missing_view::indicator(Some(0), None).unwrap().badge, None);
    }

    /// Cross-volume fallback keeps sub folders and deletes only verified
    /// copies.
    #[test]
    fn copy_move_keeps_subfolders() {
        let base = std::env::temp_dir().join(format!("lime-movedir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let from = base.join("src");
        std::fs::create_dir_all(from.join("CD1")).unwrap();
        std::fs::create_dir_all(from.join("CD2").join("Scans")).unwrap();
        std::fs::write(from.join("cover.jpg"), b"img").unwrap();
        std::fs::write(from.join("CD1").join("01.flac"), vec![7u8; 300_000]).unwrap();
        std::fs::write(from.join("CD2").join("01.flac"), b"two").unwrap();
        std::fs::write(from.join("CD2").join("Scans").join("back.png"), b"png").unwrap();
        let target = base.join("dst").join("Album");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        copy_move_dir(&from, &target).unwrap();
        assert_eq!(std::fs::read(target.join("CD1").join("01.flac")).unwrap(), vec![7u8; 300_000]);
        assert_eq!(std::fs::read(target.join("CD2").join("Scans").join("back.png")).unwrap(), b"png");
        assert_eq!(std::fs::read(target.join("cover.jpg")).unwrap(), b"img");
        assert!(!from.exists());
        assert!(same_contents(&target.join("cover.jpg"), &target.join("cover.jpg")).unwrap());
        assert!(!same_contents(&target.join("cover.jpg"), &target.join("CD2").join("01.flac")).unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }
}
