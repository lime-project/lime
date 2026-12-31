//! System services: clipboard, file and folder pickers, message boxes.
//! The pickers and boxes are the system's own (sheets on macOS, the
//! desktop portal on Linux, common dialogs on Windows), shown over `parent`.

use crate::host::WinId;
use std::path::PathBuf;

/// Text on the clipboard (None when empty or not text).
pub fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

/// Put text on the clipboard. False when the clipboard is unavailable.
pub fn set_clipboard_text(text: &str) -> bool {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())).is_ok()
}

/// A file type filter: label and extensions without dots (`("Music", &["flac", "mp3"])`).
pub type Filter<'a> = (&'a str, &'a [&'a str]);

fn dialog(parent: Option<WinId>, title: &str, filters: &[Filter]) -> rfd::FileDialog {
    let mut d = rfd::FileDialog::new().set_title(title);
    for (name, exts) in filters {
        d = d.add_filter(*name, exts);
    }
    if let Some(w) = parent.and_then(crate::host::os_window_pub) {
        d = d.set_parent(&*w);
    }
    d
}

/// Choose one file to open.
pub fn open_file(parent: Option<WinId>, title: &str, filters: &[Filter]) -> Option<PathBuf> {
    dialog(parent, title, filters).pick_file()
}

/// Choose files to open.
pub fn open_files(parent: Option<WinId>, title: &str, filters: &[Filter]) -> Vec<PathBuf> {
    dialog(parent, title, filters).pick_files().unwrap_or_default()
}

/// Choose a folder.
pub fn pick_folder(parent: Option<WinId>, title: &str) -> Option<PathBuf> {
    dialog(parent, title, &[]).pick_folder()
}

/// Choose where to save, starting with `name`.
pub fn save_file(parent: Option<WinId>, title: &str, name: &str, filters: &[Filter]) -> Option<PathBuf> {
    dialog(parent, title, filters).set_file_name(name).save_file()
}

/// Scripted UI tests (`LIME_UI_NO_MODAL=1`): message boxes print to
/// stderr and questions answer Yes, so a run never waits for a click.
fn no_modal() -> bool {
    std::env::var_os("LIME_UI_NO_MODAL").is_some()
}

fn message(parent: Option<WinId>, text: &str, level: rfd::MessageLevel, buttons: rfd::MessageButtons) -> rfd::MessageDialogResult {
    if no_modal() {
        eprintln!("[message] {text}");
        return rfd::MessageDialogResult::Yes;
    }
    let mut d = rfd::MessageDialog::new().set_title("Lime").set_description(text).set_level(level).set_buttons(buttons);
    if let Some(w) = parent.and_then(crate::host::os_window_pub) {
        d = d.set_parent(&*w);
    }
    d.show()
}

/// Tell the user something (OK button).
pub fn message_box(parent: Option<WinId>, text: &str, error: bool) {
    let level = if error { rfd::MessageLevel::Error } else { rfd::MessageLevel::Info };
    message(parent, text, level, rfd::MessageButtons::Ok);
}

/// Ask a yes/no question; true = Yes.
pub fn confirm(parent: Option<WinId>, text: &str) -> bool {
    matches!(message(parent, text, rfd::MessageLevel::Warning, rfd::MessageButtons::YesNo), rfd::MessageDialogResult::Yes)
}
