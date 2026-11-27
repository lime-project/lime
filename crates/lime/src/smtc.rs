//! smtc: System Media Transport Controls — Lime in Windows' now-playing UI
//! (the media flyout of the volume / quick-settings overlay, the lock
//! screen, the media-key overlay) and the route hardware media keys take.
//!
//! All WinRT work runs on one worker thread (MTA): the UI thread only
//! sends it small messages from [`tick`] (100 ms poll timer) and never
//! waits on it. SMTC events arrive on WinRT thread-pool threads and are
//! posted to the main window as [`WM_APP_SMTC`], handled by [`on_app`].
//!
//! The controls belong to the main window, which stays alive (hidden)
//! while the mini player is shown. When SMTC is unavailable (older
//! Windows, activation failure), the global media hot keys of `win.rs`
//! are the fallback.

use crate::app;
use lime_audio::PlaybackOrder;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::HSTRING;
use windows::Foundation::{EventRegistrationToken, TimeSpan, TypedEventHandler};
use windows::Media::*;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference};
use windows::Win32::System::WinRT::{ISystemMediaTransportControlsInterop, RoGetActivationFactory, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Worker → main window: `wParam` = one of the codes below.
pub const WM_APP_SMTC: u32 = 0x8000 + 70;

const READY: usize = 1;
const FAILED: usize = 2;
const PLAY: usize = 3;
const PAUSE: usize = 4;
const STOP: usize = 5;
const NEXT: usize = 6;
const PREV: usize = 7;
/// `lParam` = requested position in ms.
const SEEK: usize = 8;
/// `lParam` = 0 / 1.
const SHUFFLE: usize = 9;
/// `lParam` = `MediaPlaybackAutoRepeatMode` value.
const REPEAT: usize = 10;

/// Timeline refresh while playing (the flyout extrapolates in between).
const TIMELINE_EVERY: Duration = Duration::from_secs(5);

// ------------------------------------------------------------- app id ---

/// Explicit AppUserModelID for installed copies (their Start Menu shortcut
/// carries the same id, so the flyout shows "Lime" with Lime's icon).
/// Portable copies keep the default identity: Windows then names the
/// session after the executable (its version-info description and icon);
/// an explicit id without a shortcut would leave the flyout nameless.
/// Call before any window is created.
pub fn set_app_id() {
    if lime_update::install::InstallInfo::for_current_exe().is_none() {
        return;
    }
    let id = HSTRING::from(lime_update::APP_USER_MODEL_ID);
    if let Err(e) = unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&id) } {
        log(&format!("SetCurrentProcessExplicitAppUserModelID: {e}"));
    }
}

// ------------------------------------------------------------ UI side ---

/// Now-playing metadata as shown in the flyout.
#[derive(Clone, PartialEq, Default)]
struct Meta {
    id: i64,
    path: String,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    track_no: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Closed,
    Stopped,
    Playing,
    Paused,
}

enum Msg {
    Track(Meta),
    Status(Status),
    /// Position, length (seconds).
    Timeline(f64, f64),
    /// Shuffle, repeat mode.
    Order(bool, MediaPlaybackAutoRepeatMode),
    Quit,
}

struct St {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
    /// SMTC is up (READY received); until then nothing is sent.
    active: bool,
    meta: Option<Meta>,
    status: Status,
    order: Option<PlaybackOrder>,
    /// Last timeline sent: when, position, length.
    tl: Option<(Instant, f64, f64)>,
    /// Position asked for by a seek while paused: the engine reports it
    /// only once audio resumes, so show it meanwhile.
    seek: Option<f64>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

/// Start the SMTC worker for the main window `main`. The answer arrives
/// later as `WM_APP_SMTC` READY (media keys handled by SMTC) or FAILED
/// (the caller's fallback: global hot keys).
pub fn init(main: HWND) {
    let (tx, rx) = channel();
    let target = main as isize;
    let thread = std::thread::Builder::new().name("lime-smtc".into()).spawn(move || worker(target, rx));
    let thread = match thread {
        Ok(t) => Some(t),
        Err(e) => {
            log(&format!("worker thread: {e}"));
            unsafe { PostMessageW(main, WM_APP_SMTC, FAILED, 0) };
            None
        }
    };
    ST.with(|s| *s.borrow_mut() = Some(St { tx, thread, active: false, meta: None, status: Status::Closed, order: None, tl: None, seek: None }));
}

/// Stop the worker (window closing): the session is removed right away.
/// Waits at most half a second for it.
pub fn shutdown() {
    let Some(mut st) = ST.with(|s| s.borrow_mut().take()) else { return };
    let _ = st.tx.send(Msg::Quit);
    if let Some(t) = st.thread.take() {
        let until = Instant::now() + Duration::from_millis(500);
        while !t.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
}

/// `WM_APP_SMTC` on the main window.
pub fn on_app(wp: usize, lp: isize) {
    match wp {
        READY => {
            ST.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.active = true;
                }
            });
            tick();
            return;
        }
        FAILED => {
            ST.with(|s| s.borrow_mut().take());
            crate::win::register_media_hotkeys(); // smtc: fallback
            return;
        }
        PLAY => {
            if !app::is_playing() {
                app::play_pause();
            }
        }
        PAUSE => {
            if app::is_playing() {
                app::play_pause();
            }
        }
        STOP => app::stop(),
        NEXT => app::next(),
        PREV => app::prev(),
        SEEK => {
            if let Some(np) = app::now_playing().filter(|np| np.length_s > 0.0) {
                let to = (lp.max(0) as f64 / 1000.0).min(np.length_s);
                app::seek_fraction(to / np.length_s);
                ST.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        s.seek = Some(to);
                    }
                });
            }
        }
        SHUFFLE | REPEAT => {
            let cur = app::order();
            let o = if wp == SHUFFLE { order_for_shuffle(cur, lp != 0) } else { order_for_repeat(cur, MediaPlaybackAutoRepeatMode(lp as i32)) };
            if o != cur {
                app::set_order(o);
                crate::win::update_order_checks();
            }
            // Echo the (possibly unchanged) state so the flyout's toggle
            // reflects what Lime actually does.
            ST.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.order = None;
                }
            });
        }
        _ => return,
    }
    crate::win::ui(|u| unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(u.transport, std::ptr::null(), 0) });
    tick();
}

/// Lime's play order for a shuffle toggle from the flyout.
fn order_for_shuffle(cur: PlaybackOrder, on: bool) -> PlaybackOrder {
    match (on, shuffle_of(cur)) {
        (true, false) => PlaybackOrder::ShuffleTracks,
        (false, true) => PlaybackOrder::Default,
        _ => cur,
    }
}

/// Lime's play order for a repeat-mode change from the flyout (Lime has
/// no shuffle + repeat combination: repeat replaces shuffle).
fn order_for_repeat(cur: PlaybackOrder, mode: MediaPlaybackAutoRepeatMode) -> PlaybackOrder {
    if mode == MediaPlaybackAutoRepeatMode::Track {
        PlaybackOrder::RepeatTrack
    } else if mode == MediaPlaybackAutoRepeatMode::List {
        PlaybackOrder::RepeatPlaylist
    } else if repeat_of(cur) != MediaPlaybackAutoRepeatMode::None {
        PlaybackOrder::Default
    } else {
        cur
    }
}

fn shuffle_of(o: PlaybackOrder) -> bool {
    matches!(o, PlaybackOrder::Random | PlaybackOrder::ShuffleTracks)
}

fn repeat_of(o: PlaybackOrder) -> MediaPlaybackAutoRepeatMode {
    match o {
        PlaybackOrder::RepeatPlaylist => MediaPlaybackAutoRepeatMode::List,
        PlaybackOrder::RepeatTrack => MediaPlaybackAutoRepeatMode::Track,
        _ => MediaPlaybackAutoRepeatMode::None,
    }
}

/// Poll timer: push what changed (track, status, order, a seek, and the
/// timeline every few seconds while playing).
pub fn tick() {
    let Some(now) = app::with(|a| {
        let meta = a.cur_row.as_ref().map(|r| Meta {
            id: r.id,
            path: r.path.clone(),
            title: if r.title.is_empty() { Path::new(&r.path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { r.title.clone() },
            artist: r.artist.clone(),
            album: r.album.clone(),
            album_artist: r.album_artist.clone(),
            track_no: r.track_no.unwrap_or(0) as u32,
        });
        (meta, a.paused, a.position_s, a.length_s, a.order)
    }) else {
        return;
    };
    let (meta, paused, pos, len, order) = now;
    let mut playing_changed = None;
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut().filter(|s| s.active) else { return };
        let mut timeline = false;
        if meta.is_some() && meta != s.meta {
            // Keep the last track shown once playback stops (Play resumes).
            let _ = s.tx.send(Msg::Track(meta.clone().unwrap_or_default()));
            s.meta = meta.clone();
            s.seek = None;
            timeline = true;
        }
        let status = match (&meta, paused) {
            (None, _) if s.meta.is_none() => Status::Closed,
            (None, _) => Status::Stopped,
            (Some(_), true) => Status::Paused,
            (Some(_), false) => Status::Playing,
        };
        if status != s.status {
            let _ = s.tx.send(Msg::Status(status));
            playing_changed = Some(status == Status::Playing);
            s.status = status;
            timeline = true;
        }
        if s.order != Some(order) {
            let _ = s.tx.send(Msg::Order(shuffle_of(order), repeat_of(order)));
            s.order = Some(order);
        }
        if s.status == Status::Playing || meta.is_none() {
            s.seek = None;
        }
        let pos = s.seek.unwrap_or(pos);
        let (pos, len) = if meta.is_some() { (pos, len) } else { (0.0, s.tl.map_or(0.0, |t| t.2)) };
        match s.tl {
            None => timeline = true,
            Some((at, p0, l0)) => {
                let expected = if status == Status::Playing { p0 + at.elapsed().as_secs_f64() } else { p0 };
                // A seek (from Lime or the flyout), a new length, or the periodic refresh.
                if (pos - expected).abs() > 1.5 || (len - l0).abs() > 0.5 || (status == Status::Playing && at.elapsed() >= TIMELINE_EVERY) {
                    timeline = true;
                }
            }
        }
        if timeline {
            let _ = s.tx.send(Msg::Timeline(pos, len));
            s.tl = Some((Instant::now(), pos, len));
        }
    });
    if let Some(p) = playing_changed {
        crate::taskbar::set_playing(p); // smtc: thumbnail toolbar play/pause glyph
    }
}

// -------------------------------------------------------------- worker ---

struct Ctl {
    smtc: SystemMediaTransportControls,
    tokens: [EventRegistrationToken; 4],
}

fn worker(main: isize, rx: Receiver<Msg>) {
    let post = move |w: usize, l: isize| unsafe {
        PostMessageW(main as HWND, WM_APP_SMTC, w, l);
    };
    // S_FALSE (already initialised) is fine; a different apartment is not.
    let inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
    let ctl = match setup(main) {
        Ok(c) => c,
        Err(e) => {
            log(&format!("SMTC unavailable: {e}"));
            post(FAILED, 0);
            if inited {
                unsafe { RoUninitialize() };
            }
            return;
        }
    };
    post(READY, 0);
    let mut art = Art::default();
    while let Ok(m) = rx.recv() {
        let r = match m {
            Msg::Quit => break,
            Msg::Track(meta) => show_track(&ctl.smtc, &mut art, &meta),
            Msg::Status(s) => ctl.smtc.SetPlaybackStatus(match s {
                Status::Closed => MediaPlaybackStatus::Closed,
                Status::Stopped => MediaPlaybackStatus::Stopped,
                Status::Playing => MediaPlaybackStatus::Playing,
                Status::Paused => MediaPlaybackStatus::Paused,
            }),
            Msg::Timeline(pos, len) => timeline(&ctl.smtc, pos, len),
            Msg::Order(shuffle, repeat) => ctl.smtc.SetShuffleEnabled(shuffle).and_then(|_| ctl.smtc.SetAutoRepeatMode(repeat)),
        };
        if let Err(e) = r {
            log(&format!("update: {e}"));
        }
    }
    // Release: unhook, hide the session, drop the controls.
    let s = &ctl.smtc;
    let [a, b, c, d] = ctl.tokens;
    let _ = s.RemoveButtonPressed(a);
    let _ = s.RemovePlaybackPositionChangeRequested(b);
    let _ = s.RemoveShuffleEnabledChangeRequested(c);
    let _ = s.RemoveAutoRepeatModeChangeRequested(d);
    let _ = s.SetPlaybackStatus(MediaPlaybackStatus::Closed);
    let _ = s.DisplayUpdater().and_then(|u| u.ClearAll().and_then(|_| u.Update()));
    let _ = s.SetIsEnabled(false);
    drop(ctl);
    drop(art);
    if inited {
        unsafe { RoUninitialize() };
    }
}

fn setup(main: isize) -> windows::core::Result<Ctl> {
    let interop: ISystemMediaTransportControlsInterop = unsafe { RoGetActivationFactory(&HSTRING::from("Windows.Media.SystemMediaTransportControls"))? };
    let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(windows::Win32::Foundation::HWND(main))? };
    smtc.SetIsEnabled(true)?;
    smtc.SetIsPlayEnabled(true)?;
    smtc.SetIsPauseEnabled(true)?;
    smtc.SetIsStopEnabled(true)?;
    smtc.SetIsNextEnabled(true)?;
    smtc.SetIsPreviousEnabled(true)?;
    smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
    let post = move |w: usize, l: isize| unsafe {
        PostMessageW(main as HWND, WM_APP_SMTC, w, l);
    };
    let buttons = smtc.ButtonPressed(&TypedEventHandler::new(move |_, args: &Option<SystemMediaTransportControlsButtonPressedEventArgs>| {
        if let Some(a) = args {
            let b = a.Button()?;
            let code = if b == SystemMediaTransportControlsButton::Play {
                PLAY
            } else if b == SystemMediaTransportControlsButton::Pause {
                PAUSE
            } else if b == SystemMediaTransportControlsButton::Stop {
                STOP
            } else if b == SystemMediaTransportControlsButton::Next {
                NEXT
            } else if b == SystemMediaTransportControlsButton::Previous {
                PREV
            } else {
                return Ok(());
            };
            post(code, 0);
        }
        Ok(())
    }))?;
    let seek = smtc.PlaybackPositionChangeRequested(&TypedEventHandler::new(move |_, args: &Option<PlaybackPositionChangeRequestedEventArgs>| {
        if let Some(a) = args {
            let t = a.RequestedPlaybackPosition()?;
            post(SEEK, (t.Duration / 10_000).clamp(0, i32::MAX as i64) as isize);
        }
        Ok(())
    }))?;
    let shuffle = smtc.ShuffleEnabledChangeRequested(&TypedEventHandler::new(move |_, args: &Option<ShuffleEnabledChangeRequestedEventArgs>| {
        if let Some(a) = args {
            post(SHUFFLE, a.RequestedShuffleEnabled()? as isize);
        }
        Ok(())
    }))?;
    let repeat = smtc.AutoRepeatModeChangeRequested(&TypedEventHandler::new(move |_, args: &Option<AutoRepeatModeChangeRequestedEventArgs>| {
        if let Some(a) = args {
            post(REPEAT, a.RequestedAutoRepeatMode()?.0 as isize);
        }
        Ok(())
    }))?;
    Ok(Ctl { smtc, tokens: [buttons, seek, shuffle, repeat] })
}

fn span(secs: f64) -> TimeSpan {
    TimeSpan { Duration: (secs.max(0.0) * 10_000_000.0) as i64 }
}

fn timeline(smtc: &SystemMediaTransportControls, pos: f64, len: f64) -> windows::core::Result<()> {
    let t = SystemMediaTransportControlsTimelineProperties::new()?;
    t.SetStartTime(span(0.0))?;
    t.SetEndTime(span(len))?;
    t.SetMinSeekTime(span(0.0))?;
    t.SetMaxSeekTime(span(len))?;
    t.SetPosition(span(pos.min(len.max(0.0))))?;
    smtc.UpdateTimelineProperties(&t)
}

fn show_track(smtc: &SystemMediaTransportControls, art: &mut Art, m: &Meta) -> windows::core::Result<()> {
    let du = smtc.DisplayUpdater()?;
    du.ClearAll()?;
    du.SetType(MediaPlaybackType::Music)?;
    du.SetAppMediaId(&HSTRING::from(format!("lime:{}", m.id)))?;
    let mp = du.MusicProperties()?;
    mp.SetTitle(&HSTRING::from(m.title.as_str()))?;
    mp.SetArtist(&HSTRING::from(m.artist.as_str()))?;
    mp.SetAlbumTitle(&HSTRING::from(m.album.as_str()))?;
    mp.SetAlbumArtist(&HSTRING::from(m.album_artist.as_str()))?;
    if m.track_no > 0 {
        mp.SetTrackNumber(m.track_no)?;
    }
    match art.cover(&m.path).and_then(|b| stream_ref(&b)) {
        Ok(r) => du.SetThumbnail(&r)?,
        Err(e) => log(&format!("thumbnail: {e}")),
    }
    du.Update()
}

/// Thumbnail bytes: the cover from the art cache (sanitised, re-encoded
/// JPEG, 320 px) or the Lime icon as a PNG.
#[derive(Default)]
struct Art {
    cache: Option<lime_art::ArtCache>,
    icon: Option<Vec<u8>>,
}

impl Art {
    fn cover(&mut self, track: &str) -> windows::core::Result<Vec<u8>> {
        if self.cache.is_none() {
            self.cache = lime_art::ArtCache::default_dir().and_then(|d| lime_art::ArtCache::new(d).ok());
        }
        let size = lime_art::ThumbSize::S320;
        let jpeg = self.cache.as_ref().and_then(|c| {
            let t = c.get_or_create(Path::new(track), size).ok()?;
            std::fs::read(c.thumb_path(t.id, size)).ok()
        });
        if let Some(b) = jpeg {
            return Ok(b);
        }
        if self.icon.is_none() {
            self.icon = icon_png(256);
        }
        self.icon.clone().ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
    }
}

/// The app icon (see `icon.rs`) as a PNG.
fn icon_png(size: u32) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(size, size, crate::icon::render(size))?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

fn stream_ref(bytes: &[u8]) -> windows::core::Result<RandomAccessStreamReference> {
    let stream = InMemoryRandomAccessStream::new()?;
    let w = DataWriter::CreateDataWriter(&stream)?;
    w.WriteBytes(bytes)?;
    w.StoreAsync()?.get()?;
    w.FlushAsync()?.get()?;
    w.DetachStream()?;
    stream.Seek(0)?;
    RandomAccessStreamReference::CreateFromStream(&stream)
}

fn log(msg: &str) {
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        let p: PathBuf = PathBuf::from(d).join("Lime").join("logs").join("smtc.log");
        lime_update::log_to(&p, msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_mapping() {
        use PlaybackOrder::*;
        assert_eq!(order_for_shuffle(Default, true), ShuffleTracks);
        assert_eq!(order_for_shuffle(Random, true), Random);
        assert_eq!(order_for_shuffle(Random, false), Default);
        assert_eq!(order_for_shuffle(RepeatTrack, false), RepeatTrack);
        assert_eq!(order_for_repeat(ShuffleTracks, MediaPlaybackAutoRepeatMode::List), RepeatPlaylist);
        assert_eq!(order_for_repeat(Default, MediaPlaybackAutoRepeatMode::Track), RepeatTrack);
        assert_eq!(order_for_repeat(RepeatTrack, MediaPlaybackAutoRepeatMode::None), Default);
        assert_eq!(order_for_repeat(ShuffleTracks, MediaPlaybackAutoRepeatMode::None), ShuffleTracks);
        for o in [Default, RepeatPlaylist, RepeatTrack, Random, ShuffleTracks] {
            assert_eq!(order_for_shuffle(o, shuffle_of(o)), o);
            assert_eq!(order_for_repeat(o, repeat_of(o)), o);
        }
    }

    #[test]
    fn icon_png_encodes() {
        let b = icon_png(64).unwrap();
        assert_eq!(&b[..8], b"\x89PNG\r\n\x1a\n");
    }
}
