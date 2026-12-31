//! Lime: the cross-platform app (macOS and Linux first; Windows once it
//! reaches the Win32 build's features). Library, playback and the Midnight
//! look, on lime-ui. See docs/plan-ui-move.md.

// Ported pieces not wired up yet (context menus, column picker, ...) are
// used as their views arrive.
#![allow(dead_code)]

mod actions;
mod app;
mod art;
mod caption;
mod chrome;
mod columns;
mod dlg;
mod edit;
mod flow;
mod grid;
mod importer;
mod jobs;
mod lcd;
mod list;
mod loudscan;
mod media;
mod menu;
mod mini;
mod missing_view;
mod popup;
mod rename;
mod script;
mod settings;
mod sidebar;
mod skin;
mod slsk;
mod status;
mod toast;
mod ui;
mod viz;

/// Debug / screenshot switches: `--add-folder DIR` adds a music folder,
/// `--play-row N` starts row N once the first scan is done, `--quit-after
/// SECONDS` closes Lime (with `LIME_UI_CAPTURE=f.png`: a screenshot).
pub fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// Tick the menu bar's checkmarks (macOS; Linux has no menu bar yet).
pub fn menu_refresh() {
    menu::refresh_checks();
}

/// Open a web page in the default browser.
pub fn open_url(url: &str) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(url).spawn();
}

fn main() {
    if let Err(e) = app::init() {
        lime_ui::sys::message_box(None, &e, true);
        std::process::exit(1);
    }
    if let Some(dir) = arg_value("--add-folder") {
        app::with(|a| a.db.add_folder(&dir).ok());
    }
    let r = lime_ui::run(ui::build, ui::on_user);
    slsk::shutdown();
    media::shutdown();
    if std::env::var_os("LIME_UI_CAPTURE").is_some() {
        let (frames, gpu) = lime_ui::host::stats();
        eprintln!("frames presented: {frames}; adapter: {gpu}");
    }
    flow::shutdown();
    grid::shutdown();
    mini::shutdown();
    art::shutdown();
    app::shutdown();
    if let Err(e) = r {
        eprintln!("Lime: {e}");
        lime_ui::sys::message_box(None, &format!("Lime could not start its window:\n\n{e}"), true);
        std::process::exit(1);
    }
}
