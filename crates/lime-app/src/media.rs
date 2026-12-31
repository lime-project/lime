//! The system's media controls: macOS Now Playing (Control Center, the
//! menu bar's Now Playing item, the lock screen, the keyboard's media keys
//! and headphone buttons) and MPRIS on Linux (desktop media widgets,
//! `playerctl`, media keys), through the `souvlaki` crate. The Win32
//! build's `smtc.rs` does the same for Windows.
//!
//! The UI's 100 ms poll pushes what changed ([`tick`]): the track (title,
//! artist, album, length, and its cover once the art cache has it), the
//! play state and the position (after a seek, and every few seconds while
//! playing). Commands arrive on other threads and are posted to the UI
//! thread as `Msg::Media`.

use crate::app;
use crate::ui::{self, Msg};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Position refresh while playing (the system extrapolates in between).
const TIMELINE_EVERY: Duration = Duration::from_secs(5);
/// "Skip forward / back" without an amount.
const SEEK_STEP: f64 = 10.0;

#[derive(Clone, PartialEq, Default)]
struct Meta {
    id: i64,
    path: String,
    title: String,
    artist: String,
    album: String,
    length: f64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Stopped,
    Paused,
    Playing,
}

struct St {
    controls: MediaControls,
    meta: Option<Meta>,
    /// The cover file shown for `meta` (a cached 320 px JPEG).
    cover: Option<(i64, PathBuf)>,
    status: Status,
    /// Last position pushed: (when, position).
    timeline: Option<(Instant, f64)>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

/// Register with the system (UI thread, once the window exists).
pub fn init() {
    let config = PlatformConfig { display_name: "Lime", dbus_name: "lime", hwnd: None };
    let mut controls = match MediaControls::new(config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Lime: media controls unavailable: {e:?}");
            return;
        }
    };
    let Some(proxy) = lime_ui::proxy() else { return };
    if let Err(e) = controls.attach(move |ev| {
        proxy.post(Box::new(Msg::Media(ev)));
    }) {
        eprintln!("Lime: media controls unavailable: {e:?}");
        return;
    }
    ST.with(|s| *s.borrow_mut() = Some(St { controls, meta: None, cover: None, status: Status::Stopped, timeline: None }));
}

/// Leave the system's media controls (on quit).
pub fn shutdown() {
    ST.with(|s| s.borrow_mut().take());
}

fn file_url(p: &Path) -> String {
    // NSURL rejects unescaped spaces; MPRIS wants a proper URI too.
    let mut out = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn push_metadata(s: &mut St) {
    let Some(m) = s.meta.clone() else { return };
    let cover = s.cover.as_ref().filter(|(id, _)| *id == m.id).map(|(_, p)| file_url(p));
    let md = MediaMetadata {
        title: Some(&m.title),
        artist: (!m.artist.is_empty()).then_some(m.artist.as_str()),
        album: (!m.album.is_empty()).then_some(m.album.as_str()),
        cover_url: cover.as_deref(),
        duration: (m.length > 0.0).then(|| Duration::from_secs_f64(m.length)),
    };
    let _ = s.controls.set_metadata(md);
}

fn push_playback(s: &mut St, pos: f64) {
    let progress = Some(MediaPosition(Duration::from_secs_f64(pos.max(0.0))));
    let pb = match s.status {
        Status::Stopped => MediaPlayback::Stopped,
        Status::Paused => MediaPlayback::Paused { progress },
        Status::Playing => MediaPlayback::Playing { progress },
    };
    let _ = s.controls.set_playback(pb);
    s.timeline = Some((Instant::now(), pos));
}

/// The cover of `path` from the art cache, on a worker thread (decoding
/// can take a moment); the UI hears back through `Msg::MediaCover`.
fn fetch_cover(id: i64, path: String) {
    let Some(proxy) = lime_ui::proxy() else { return };
    std::thread::Builder::new()
        .name("lime media cover".into())
        .spawn(move || {
            let size = lime_art::ThumbSize::S320;
            let file = lime_art::ArtCache::default_dir().and_then(|d| lime_art::ArtCache::new(d).ok()).and_then(|c| {
                let t = c.get_or_create(Path::new(&path), size).ok()?;
                let p = c.thumb_path(t.id, size);
                p.exists().then_some(p)
            });
            if let Some(p) = file {
                proxy.post(Box::new(Msg::MediaCover(id, p)));
            }
        })
        .ok();
}

/// UI thread: a cover arrived for track `id`.
pub fn on_cover(id: i64, path: PathBuf) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        if s.meta.as_ref().is_some_and(|m| m.id == id) {
            s.cover = Some((id, path));
            push_metadata(s);
        }
    });
}

/// Poll timer: push what changed.
pub fn tick() {
    let np = app::now_playing();
    let playing = app::is_playing();
    let meta = np.as_ref().map(|n| {
        let r = &n.row;
        Meta {
            id: r.id,
            path: r.path.clone(),
            title: if r.title.is_empty() { Path::new(&r.path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { r.title.clone() },
            artist: if r.artist.is_empty() { r.album_artist.clone() } else { r.artist.clone() },
            album: r.album.clone(),
            length: n.length_s,
        }
    });
    let pos = np.as_ref().map_or(0.0, |n| n.position_s);
    let mut want_cover = None;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        let mut timeline = false;
        // Keep the last track shown once playback stops (Play resumes).
        if meta.is_some() && meta != s.meta {
            let new_track = s.meta.as_ref().map(|m| m.id) != meta.as_ref().map(|m| m.id);
            s.meta = meta.clone();
            if new_track {
                if let Some(m) = &meta {
                    want_cover = Some((m.id, m.path.clone()));
                }
            }
            push_metadata(s);
            timeline = true;
        }
        let status = match (&meta, playing) {
            (None, _) => Status::Stopped,
            (Some(_), false) => Status::Paused,
            (Some(_), true) => Status::Playing,
        };
        if status != s.status {
            s.status = status;
            timeline = true;
        }
        match s.timeline {
            None => timeline = true,
            Some((at, p0)) => {
                let expected = if status == Status::Playing { p0 + at.elapsed().as_secs_f64() } else { p0 };
                // A seek, or the periodic refresh while playing.
                if (pos - expected).abs() > 1.5 || (status == Status::Playing && at.elapsed() >= TIMELINE_EVERY) {
                    timeline = true;
                }
            }
        }
        if timeline {
            push_playback(s, pos);
        }
    });
    if let Some((id, path)) = want_cover {
        fetch_cover(id, path);
    }
}

/// UI thread: a command from the system's media controls.
pub fn on_event(ev: MediaControlEvent) {
    let seek_to = |secs: f64| {
        if let Some(n) = app::now_playing().filter(|n| n.length_s > 0.0) {
            app::seek_fraction(secs.clamp(0.0, n.length_s) / n.length_s);
        }
    };
    let pos = app::now_playing().map_or(0.0, |n| n.position_s);
    match ev {
        MediaControlEvent::Toggle => app::play_pause(),
        MediaControlEvent::Play if !app::is_playing() => app::play_pause(),
        MediaControlEvent::Pause if app::is_playing() => app::play_pause(),
        MediaControlEvent::Next => app::next(),
        MediaControlEvent::Previous => app::prev(),
        MediaControlEvent::Stop => app::stop(),
        MediaControlEvent::SetPosition(MediaPosition(p)) => seek_to(p.as_secs_f64()),
        MediaControlEvent::Seek(d) => seek_to(pos + if d == SeekDirection::Forward { SEEK_STEP } else { -SEEK_STEP }),
        MediaControlEvent::SeekBy(d, by) => seek_to(pos + if d == SeekDirection::Forward { by.as_secs_f64() } else { -by.as_secs_f64() }),
        MediaControlEvent::SetVolume(v) => app::set_volume(v.clamp(0.0, 1.0) as f32),
        MediaControlEvent::Raise => {
            if let Some(w) = ui::win() {
                lime_ui::set_window_visible(w, true);
                lime_ui::focus_window(w);
            }
        }
        MediaControlEvent::Quit => ui::request_close(),
        _ => return,
    }
    ui::now_playing_changed();
    // Show the change at once (not at the next poll).
    tick();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_urls_are_escaped() {
        assert_eq!(file_url(Path::new("/tmp/Lime Art/ab c.jpg")), "file:///tmp/Lime%20Art/ab%20c.jpg");
        assert_eq!(file_url(Path::new("/a/é.jpg")), "file:///a/%C3%A9.jpg");
    }
}
