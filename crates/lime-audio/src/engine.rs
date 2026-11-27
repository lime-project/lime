//! Playback control + decode thread.
//!
//! The decode thread keeps up to `buffer_ms` of device-format audio ahead of
//! the play head. Track boundaries are written as [`Mark`]s; the render path
//! turns them into audible-item changes and [`Event`]s. Because the decoder
//! commits to the next item early (gapless / crossfade), changes to what
//! comes next (queue edits, order, stop-after-current) *roll back* the
//! not-yet-audible part of the buffer to the last boundary and re-decide, so
//! edits never restart the current track and joins stay gapless.

use crate::decode::{Converter, GaplessInfo, Source};
use crate::dsp::{crossfade_mix, EqSettings, Ramp};
use crate::events::{EndReason, Event, PlayItem};
use crate::order::{PlaybackOrder, Sequencer};
use crate::output::{Common, Mark, MarkKind, Output, Shared};
use crate::replaygain::{self, RgInfo, RgSettings};
use crate::{PlaybackError, TrackSource};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Crossfade between consecutive tracks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossfade {
    /// Fade length in seconds, 0 = off (gapless), max 12.
    pub seconds: f32,
    /// Play consecutive tracks of the same album gapless instead.
    pub skip_same_album: bool,
}

impl Default for Crossfade {
    fn default() -> Self {
        Self { seconds: 0.0, skip_same_album: true }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Output buffer length (spec default 1000 ms, range 50..30000).
    pub buffer_ms: u32,
    pub replaygain: RgSettings,
    pub order: PlaybackOrder,
    /// Volume in dB (0 = full, −100 = mute).
    pub volume_db: f32,
    pub stop_after_current: bool,
    pub crossfade: Crossfade,
    pub eq: EqSettings,
    /// Soft peak limiter after EQ/volume (prevents clipping from RG boosts
    /// and EQ). On by default.
    pub limiter: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            buffer_ms: 1000,
            replaygain: RgSettings::default(),
            order: PlaybackOrder::Default,
            volume_db: 0.0,
            stop_after_current: false,
            crossfade: Crossfade::default(),
            eq: EqSettings::default(),
            limiter: true,
        }
    }
}

/// A play-list or queue item with optional extra metadata.
#[derive(Debug, Clone)]
pub struct QueueEntry {
    pub source: TrackSource,
    /// Album grouping key (e.g. album artist + album); equal keys on
    /// consecutive tracks = "same album" for crossfade skipping.
    pub album_key: Option<String>,
    /// "Part Of Gapless Album" flag: never crossfade inside such an album.
    pub gapless_album: bool,
    /// Encoder delay/padding from the library, used when the file has none.
    pub gapless: Option<GaplessInfo>,
}

impl From<TrackSource> for QueueEntry {
    fn from(source: TrackSource) -> Self {
        Self { source, album_key: None, gapless_album: false, gapless: None }
    }
}

/// A queue entry as listed by [`Engine::up_next`].
#[derive(Debug, Clone, PartialEq)]
pub struct UpNextEntry {
    pub id: u64,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    /// Index (into the play list) of the track currently audible; `None`
    /// while a queue item plays (see `item`).
    pub track: Option<usize>,
    /// Audible position within that track, seconds.
    pub position: f64,
    pub length: Option<f64>,
    /// The audible item (list index or queue id).
    pub item: Option<PlayItem>,
}

enum UpNextOp {
    Insert(Option<usize>, u64, Box<QueueEntry>),
    Remove(u64),
    Move(u64, usize),
    Clear,
}

enum Cmd {
    SetQueue(Vec<QueueEntry>),
    Play(usize),
    Next,
    Prev,
    Seek(f64),
    Stop,
    SetOrder(PlaybackOrder),
    SetStopAfterCurrent(bool),
    SetReplayGain(RgSettings),
    SetTrackReplayGain(HashMap<PathBuf, RgInfo>),
    SetCrossfade(Crossfade),
    UpNext(UpNextOp),
    Rebind(Arc<Shared>),
    #[cfg(test)]
    Sync(Sender<()>),
    Quit,
}

pub struct Engine {
    out: Output,
    tx: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
    ctl: Arc<Mutex<Ctl>>,
    common: Arc<Common>,
    next_id: AtomicU64,
}

/// State shared between control side and decode thread.
#[derive(Default)]
struct Ctl {
    decoding: bool,
    errors: Vec<PlaybackError>,
    up_next: Vec<UpNextEntry>,
}

impl Engine {
    /// Open the system default output device.
    pub fn new(tracks: Vec<TrackSource>, settings: Settings) -> Result<Self, crate::Error> {
        Self::with_device(tracks, settings, None)
    }

    /// Open a named output device (see [`crate::output_devices`]); falls back
    /// to the default device if it is not available.
    pub fn with_device(tracks: Vec<TrackSource>, settings: Settings, device: Option<&str>) -> Result<Self, crate::Error> {
        let common = Arc::new(Common::new());
        let (tx, rx) = mpsc::channel();
        let tx2 = Mutex::new(tx.clone());
        let rebind = Box::new(move |sh: Arc<Shared>| {
            let _ = tx2.lock().unwrap().send(Cmd::Rebind(sh));
        });
        let out = Output::open(device.map(str::to_owned), common.clone(), rebind).map_err(crate::Error::Output)?;
        Ok(Self::start(out, common, tx, rx, tracks, settings))
    }

    /// An engine without an audio device: audio is pulled with
    /// [`Engine::render`]. For tests and offline rendering.
    pub fn headless(rate: u32, channels: usize, settings: Settings) -> Self {
        let common = Arc::new(Common::new());
        let (tx, rx) = mpsc::channel();
        let out = Output::headless(rate, channels, common.clone());
        Self::start(out, common, tx, rx, Vec::new(), settings)
    }

    fn start(out: Output, common: Arc<Common>, tx: Sender<Cmd>, rx: Receiver<Cmd>, tracks: Vec<TrackSource>, settings: Settings) -> Self {
        let ctl = Arc::new(Mutex::new(Ctl::default()));
        let shared = out.shared();
        let c2 = ctl.clone();
        let list = tracks.into_iter().map(QueueEntry::from).collect();
        let thread = std::thread::Builder::new()
            .name("rb playback decoding".into())
            .spawn(move || Worker::new(list, settings, shared, c2, rx).run())
            .expect("spawn decode thread");
        common.set_eq(settings.eq);
        common.limiter.store(settings.limiter, Ordering::Relaxed);
        let e = Self { out, tx, thread: Some(thread), ctl, common, next_id: AtomicU64::new(1) };
        e.set_volume_db(settings.volume_db);
        e
    }

    /// Lock-free tap of the most recently rendered samples (mono, post-EQ,
    /// pre-volume) for visualizers; survives device switches.
    pub fn sample_tap(&self) -> Arc<crate::SampleTap> {
        self.common.tap.clone()
    }

    /// (sample rate, channels) of the output.
    pub fn device_format(&self) -> (u32, usize) {
        let s = self.out.shared();
        (s.rate, s.channels)
    }

    /// Pull audio from a headless engine (no effect on device output).
    pub fn render(&self, out: &mut [f32]) {
        self.out.shared().render(out);
    }

    // ---- output devices ----

    /// Name of the device currently playing.
    pub fn current_device(&self) -> Option<String> {
        self.out.device_name.lock().unwrap().clone()
    }

    /// Switch output device live (None = follow the system default). The
    /// buffered audio continues seamlessly if the format is unchanged;
    /// otherwise playback resumes at the same position on the new device.
    pub fn select_device(&self, device: Option<&str>) -> Result<String, crate::Error> {
        self.out.select(device.map(str::to_owned)).map_err(crate::Error::Output)
    }

    // ---- queue ----

    /// Replace the list of playable items (stops playback; the queue is kept).
    pub fn set_queue(&self, tracks: Vec<TrackSource>) {
        self.set_queue_entries(tracks.into_iter().map(QueueEntry::from).collect());
    }

    /// [`Engine::set_queue`] with album / gapless metadata.
    pub fn set_queue_entries(&self, entries: Vec<QueueEntry>) {
        let _ = self.tx.send(Cmd::SetQueue(entries));
    }

    fn up_next_insert(&self, at: Option<usize>, entry: QueueEntry) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::UpNext(UpNextOp::Insert(at, id, Box::new(entry))));
        id
    }

    /// Play `entry` right after the current track. Returns its queue id.
    pub fn up_next_insert_next(&self, entry: impl Into<QueueEntry>) -> u64 {
        self.up_next_insert(Some(0), entry.into())
    }

    /// Add `entry` at the end of the queue.
    pub fn up_next_append(&self, entry: impl Into<QueueEntry>) -> u64 {
        self.up_next_insert(None, entry.into())
    }

    /// Insert at `index` within the queue (clamped).
    pub fn up_next_insert_at(&self, index: usize, entry: impl Into<QueueEntry>) -> u64 {
        self.up_next_insert(Some(index), entry.into())
    }

    pub fn up_next_remove(&self, id: u64) {
        let _ = self.tx.send(Cmd::UpNext(UpNextOp::Remove(id)));
    }

    /// Move a queue entry to `index` (clamped).
    pub fn up_next_move(&self, id: u64, index: usize) {
        let _ = self.tx.send(Cmd::UpNext(UpNextOp::Move(id, index)));
    }

    pub fn up_next_clear(&self) {
        let _ = self.tx.send(Cmd::UpNext(UpNextOp::Clear));
    }

    /// Upcoming queue entries (in play order, excluding the playing one).
    pub fn up_next(&self) -> Vec<UpNextEntry> {
        self.ctl.lock().unwrap().up_next.clone()
    }

    // ---- transport ----

    pub fn is_paused(&self) -> bool {
        self.common.paused.load(Ordering::Relaxed)
    }

    pub fn play(&self, index: usize) {
        self.common.paused.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Play(index));
    }
    pub fn next(&self) {
        let _ = self.tx.send(Cmd::Next);
    }
    pub fn prev(&self) {
        let _ = self.tx.send(Cmd::Prev);
    }
    /// Sample-accurate seek within the audible track (with a short fade).
    pub fn seek(&self, secs: f64) {
        let _ = self.tx.send(Cmd::Seek(secs));
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }
    pub fn set_order(&self, o: PlaybackOrder) {
        let _ = self.tx.send(Cmd::SetOrder(o));
    }
    pub fn set_stop_after_current(&self, on: bool) {
        let _ = self.tx.send(Cmd::SetStopAfterCurrent(on));
    }
    /// Pause/resume (with a short fade, no click).
    pub fn toggle_pause(&self) {
        self.common.paused.fetch_xor(true, Ordering::Relaxed);
    }
    pub fn set_paused(&self, paused: bool) {
        self.common.paused.store(paused, Ordering::Relaxed);
    }
    pub fn set_volume_db(&self, db: f32) {
        let k = if db <= -100.0 { 0.0 } else { 10f32.powf(db.min(0.0) / 20.0) };
        self.common.volume.store(k.to_bits(), Ordering::Relaxed);
    }

    // ---- processing ----

    /// Equalizer settings; applied live and smoothly (also enable/disable).
    pub fn set_eq(&self, eq: EqSettings) {
        self.common.set_eq(eq);
    }
    pub fn eq(&self) -> EqSettings {
        self.common.eq()
    }
    pub fn set_limiter(&self, on: bool) {
        self.common.limiter.store(on, Ordering::Relaxed);
    }
    /// Volume leveling (ReplayGain) settings; take effect immediately for the
    /// playing track (after the already-buffered audio) and for later ones.
    pub fn set_replaygain(&self, rg: RgSettings) {
        let _ = self.tx.send(Cmd::SetReplayGain(rg));
    }
    /// New ReplayGain values for queued songs (by path), e.g. when the
    /// source of the values changes (tags vs. Lime's own measurement): the
    /// play list, the queue and the playing track(s) pick them up right away.
    pub fn set_track_replaygain(&self, updates: impl IntoIterator<Item = (PathBuf, RgInfo)>) {
        let _ = self.tx.send(Cmd::SetTrackReplayGain(updates.into_iter().collect()));
    }
    pub fn set_crossfade(&self, c: Crossfade) {
        let _ = self.tx.send(Cmd::SetCrossfade(c));
    }

    // ---- feedback ----

    /// Errors reported since the last call.
    pub fn take_errors(&self) -> Vec<PlaybackError> {
        std::mem::take(&mut self.ctl.lock().unwrap().errors)
    }

    /// Events since the last call, in order.
    pub fn take_events(&self) -> Vec<Event> {
        self.common.events.lock().unwrap().drain(..).collect()
    }

    /// Frames decoded and waiting in the output buffer (offline rendering:
    /// pull at most this many with [`Engine::render`] to avoid underruns).
    pub fn buffered_frames(&self) -> usize {
        let s = self.out.shared();
        let n = s.buf.lock().unwrap().samples.len();
        n / s.channels.max(1)
    }

    /// The decode thread still has a track open.
    pub fn is_decoding(&self) -> bool {
        self.ctl.lock().unwrap().decoding
    }

    /// Lowest limiter gain (linear, 1.0 = no reduction) applied since the
    /// last call; resets the statistic.
    pub fn take_limiter_min_gain(&self) -> f32 {
        f32::from_bits(self.common.limiter_min_gain.swap(1.0f32.to_bits(), Ordering::Relaxed))
    }

    /// Poll playback state; the reported track is the one *audible* now.
    pub fn status(&self) -> Status {
        let sh = self.out.shared();
        let b = sh.buf.lock().unwrap();
        let decoding = self.ctl.lock().unwrap().decoding;
        let ended = !decoding && b.samples.is_empty();
        let state = if ended {
            State::Stopped
        } else if self.common.paused.load(Ordering::Relaxed) {
            State::Paused
        } else {
            State::Playing
        };
        match (ended, Shared::audible_position(&b, sh.rate)) {
            (false, Some((m, pos))) => {
                Status { state, track: m.list_index(), position: pos, length: m.length, item: Some(m.item) }
            }
            _ => Status { state, track: None, position: 0.0, length: None, item: None },
        }
    }
}

#[cfg(test)]
impl Engine {
    /// Wait until the decode thread has processed all earlier commands.
    pub(crate) fn sync(&self) {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(Cmd::Sync(tx));
        let _ = rx.recv_timeout(Duration::from_secs(10));
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------- worker ---

/// Anti-click fade for skip / seek / stop.
const CUT_FADE_MS: u32 = 15;
/// Consecutive open failures before playback gives up (spec leaves the exact
/// threshold unknown).
const MAX_FAILURES: usize = 5;

/// A decision about what plays next.
#[derive(Clone)]
struct Pick {
    item: PlayItem,
    entry: QueueEntry,
    from_upnext: bool,
    anchor_before: Option<usize>,
}

/// The item that preceded a boundary, to resume it on rollback.
#[derive(Clone)]
struct Prev {
    item: PlayItem,
    entry: QueueEntry,
    /// Its position at the boundary (s).
    pos: f64,
    /// It had reached its end (gapless join) — nothing to resume.
    ended: bool,
}

/// A boundary written to the buffer (mirrors a Start / End mark).
struct Decoded {
    frame: u64,
    /// None = End mark.
    pick: Option<Pick>,
    prev: Option<Prev>,
    prev_end: EndReason,
}

struct Track {
    item: PlayItem,
    entry: QueueEntry,
    src: Source,
    conv: Converter,
    gain: f32,
    /// Position in output frames (track timeline).
    pos: u64,
    len: Option<u64>,
    /// Crossfade decision already taken for this track.
    xfade_decided: bool,
}

struct Xfade {
    inc: Track,
    done: u64,
    total: u64,
    a: Vec<f32>,
    b: Vec<f32>,
    a_eof: bool,
    b_eof: bool,
}

struct Worker {
    list: Vec<QueueEntry>,
    upnext: VecDeque<(u64, QueueEntry)>,
    settings: Settings,
    seq: Sequencer,
    anchor: Option<usize>,
    shared: Arc<Shared>,
    ctl: Arc<Mutex<Ctl>>,
    rx: Receiver<Cmd>,
    cur: Option<Track>,
    xf: Option<Xfade>,
    preselected: Option<Pick>,
    history: VecDeque<Decoded>,
    fade_in: Option<Ramp>,
    consecutive_failures: usize,
    /// Re-choose the next item after a rollback past a gapless join.
    pending_advance: Option<(EndReason, Prev)>,
}

fn same_album(a: &QueueEntry, b: &QueueEntry) -> bool {
    a.album_key.is_some() && a.album_key == b.album_key
}

impl Worker {
    fn new(list: Vec<QueueEntry>, settings: Settings, shared: Arc<Shared>, ctl: Arc<Mutex<Ctl>>, rx: Receiver<Cmd>) -> Self {
        let seq = Sequencer::new(settings.order, list.len());
        Self {
            list,
            upnext: VecDeque::new(),
            settings,
            seq,
            anchor: None,
            shared,
            ctl,
            rx,
            cur: None,
            xf: None,
            preselected: None,
            history: VecDeque::new(),
            fade_in: None,
            consecutive_failures: 0,
            pending_advance: None,
        }
    }

    fn rate(&self) -> u32 {
        self.shared.rate
    }
    fn ch(&self) -> usize {
        self.shared.channels.max(1)
    }

    fn set_decoding(&self, on: bool) {
        self.ctl.lock().unwrap().decoding = on;
    }

    fn sync_upnext(&self) {
        self.ctl.lock().unwrap().up_next =
            self.upnext.iter().map(|(id, e)| UpNextEntry { id: *id, path: e.source.path.clone() }).collect();
    }

    fn report(&self, item: PlayItem, message: String) {
        eprintln!("Playback error: {message}");
        let track_index = match item {
            PlayItem::List(i) => i,
            PlayItem::UpNext(_) => usize::MAX,
        };
        self.ctl.lock().unwrap().errors.push(PlaybackError { track_index, message: message.clone() });
        self.shared.common.push_event(Event::TrackError { item, message });
    }

    fn push_mark(&self, frame: u64, kind: MarkKind, item: PlayItem, offset: f64, length: Option<f64>) {
        self.shared.buf.lock().unwrap().marks.push_back(Mark { frame, kind, item, offset, length });
    }

    fn written(&self) -> u64 {
        self.shared.buf.lock().unwrap().written_frames
    }

    // ---- choosing ----

    fn pick(&mut self, manual: bool) -> Option<Pick> {
        if let Some(p) = self.preselected.take() {
            return Some(p);
        }
        let anchor_before = self.anchor;
        if let Some((id, entry)) = self.upnext.pop_front() {
            self.sync_upnext();
            return Some(Pick { item: PlayItem::UpNext(id), entry, from_upnext: true, anchor_before });
        }
        let n = match self.anchor {
            Some(a) => self.seq.next(a, manual)?,
            None => self.seq.first()?,
        };
        let entry = self.list.get(n)?.clone();
        self.anchor = Some(n);
        Some(Pick { item: PlayItem::List(n), entry, from_upnext: false, anchor_before })
    }

    /// Undo picks (newest first).
    fn unpick(&mut self, p: Pick) {
        if p.from_upnext {
            if let PlayItem::UpNext(id) = p.item {
                self.upnext.push_front((id, p.entry));
            }
        }
        self.anchor = p.anchor_before;
    }

    fn open_track(&self, item: PlayItem, entry: QueueEntry, conv: Option<Converter>) -> Result<Track, String> {
        let src = Source::open_with(&entry.source.path, entry.gapless)?;
        let gain = replaygain::scale(&entry.source.replaygain, &self.settings.replaygain, self.seq.order);
        let len = src.length.map(|l| (l * self.rate() as f64).round() as u64);
        let conv = conv.unwrap_or_else(|| Converter::new(self.rate(), self.ch()));
        Ok(Track { item, entry, src, conv, gain, pos: 0, len, xfade_decided: false })
    }

    /// Pick and open the next item (skipping failures); writes the Start or
    /// End mark. `conv` continues the previous stream (gapless).
    fn advance(&mut self, manual: bool, prev_end: EndReason, prev: Option<Prev>, conv: Option<Converter>) -> bool {
        let mut conv = conv;
        let stop_here = !manual && self.settings.stop_after_current;
        loop {
            let pick = if stop_here { None } else { self.pick(manual || matches!(prev.as_ref().map(|p| p.item), Some(PlayItem::UpNext(_)))) };
            let Some(pick) = pick else { break };
            match self.open_track(pick.item, pick.entry.clone(), conv.take()) {
                Ok(t) => {
                    self.consecutive_failures = 0;
                    let frame = self.written() + t.conv.pending_out_frames();
                    let length = t.src.length;
                    self.push_mark(frame, MarkKind::Start { prev_end, prev_pos: None }, t.item, 0.0, length);
                    self.history.push_back(Decoded { frame, pick: Some(pick), prev, prev_end });
                    self.cur = Some(t);
                    self.set_decoding(true);
                    return true;
                }
                Err(e) => {
                    self.report(pick.item, format!("Unable to open item for playback ({e}):\n{}", pick.entry.source.path.display()));
                    self.consecutive_failures += 1;
                    if self.consecutive_failures >= MAX_FAILURES {
                        break;
                    }
                }
            }
        }
        // Nothing more: flush the converter tail and mark the end.
        if let Some(mut c) = conv {
            let mut out = Vec::new();
            c.drain(&mut out);
            self.write(&mut out);
        }
        let frame = self.written();
        let item = prev.as_ref().map_or(PlayItem::List(0), |p| p.item);
        self.push_mark(frame, MarkKind::End { prev_end }, item, 0.0, None);
        self.history.push_back(Decoded { frame, pick: None, prev, prev_end });
        self.cur = None;
        self.set_decoding(false);
        false
    }

    // ---- buffer surgery ----

    /// Cut buffered audio after a short fade (skip / seek / stop). Emits
    /// `TrackFinished(reason)` for the audible item unless seeking.
    fn flush(&mut self, reason: Option<EndReason>) {
        let ch = self.ch();
        let paused = self.shared.common.paused.load(Ordering::Relaxed);
        let fade = self.shared.frames_for_ms(CUT_FADE_MS);
        let mut b = self.shared.buf.lock().unwrap();
        if let Some(reason) = reason {
            if let Some((m, pos)) = Shared::audible_position(&b, self.shared.rate) {
                self.shared.common.push_event(Event::TrackFinished { item: m.item, position: pos, length: m.length, reason });
            }
            b.audible = None;
        }
        let tail = if paused { 0 } else { fade.min(b.samples.len() / ch) };
        b.samples.truncate(tail * ch);
        for (i, f) in b.samples.make_contiguous().chunks_exact_mut(ch).enumerate() {
            let g = 1.0 - (i + 1) as f32 / tail.max(1) as f32;
            for s in f {
                *s *= g;
            }
        }
        b.written_frames = b.played_frames + tail as u64;
        b.marks.clear();
        drop(b);
        self.pending_advance = None;
        if !paused && reason.is_none() {
            let mut r = Ramp::new(0.0);
            r.set_target(1.0, fade);
            self.fade_in = Some(r);
        }
        if let Some(p) = self.preselected.take() {
            self.unpick(p);
        }
        // Undo picks of items that never became audible.
        let played = self.shared.buf.lock().unwrap().played_frames;
        while let Some(d) = self.history.pop_back() {
            if d.frame <= played {
                break;
            }
            if let Some(p) = d.pick {
                self.unpick(p);
            }
        }
        self.history.clear();
        self.sync_upnext();
    }

    /// Drop history entries that are already audible (keep the latest).
    fn prune_history(&mut self) {
        let played = self.shared.buf.lock().unwrap().played_frames;
        while self.history.len() > 1 && self.history[1].frame <= played {
            self.history.pop_front();
        }
    }

    /// Roll back the not-yet-audible part of the buffer to the first pending
    /// boundary so the next item can be chosen again. With `resume_prev`, a
    /// finished previous item is reopened too (used before seeking).
    /// Returns false if nothing was pending.
    fn rollback(&mut self, resume_prev: bool) -> bool {
        if let Some(p) = self.preselected.take() {
            self.unpick(p);
        }
        if let Some(t) = self.cur.as_mut() {
            if self.xf.is_none() {
                t.xfade_decided = false;
            }
        }
        let played = self.shared.buf.lock().unwrap().played_frames;
        let Some(first) = self.history.iter().position(|d| d.frame > played && d.prev.is_some()) else {
            self.sync_upnext();
            return false;
        };
        let undone: Vec<Decoded> = self.history.drain(first..).collect();
        let cut = undone[0].frame;
        {
            let ch = self.ch();
            let mut b = self.shared.buf.lock().unwrap();
            let keep = cut.saturating_sub(b.played_frames) as usize * ch;
            b.samples.truncate(keep);
            b.written_frames = b.played_frames + (b.samples.len() / ch) as u64;
            b.marks.retain(|m| m.frame < cut);
        }
        for d in undone.iter().rev() {
            if let Some(p) = d.pick.clone() {
                self.unpick(p);
            }
        }
        self.sync_upnext();
        let d = &undone[0];
        let prev = d.prev.clone().expect("prev");
        let prev_end = d.prev_end;
        let xf = self.xf.take();
        let outgoing = self.cur.take();
        if prev.ended && !resume_prev {
            // Gapless join: the previous item was complete; choose again once
            // the caller has applied its change.
            self.pending_advance = Some((prev_end, prev));
            self.set_decoding(true);
            return true;
        }
        // Resume the previous item at the boundary (crossfade outgoing).
        let mut t = match outgoing {
            Some(t) if t.item == prev.item && xf.is_some() => t,
            _ => match self.open_track(prev.item, prev.entry.clone(), None) {
                Ok(t) => t,
                Err(e) => {
                    self.report(prev.item, e);
                    self.advance(false, EndReason::Error, None, None);
                    return true;
                }
            },
        };
        match t.src.seek(prev.pos) {
            Ok(p) => t.pos = (p * self.rate() as f64).round() as u64,
            Err(e) => self.report(prev.item, e),
        }
        t.conv.reset();
        t.xfade_decided = false;
        self.cur = Some(t);
        self.set_decoding(true);
        true
    }

    /// Make `cur` the audible item (finishing a running crossfade or rolling
    /// back pending boundaries). Returns the audible mark and position.
    fn settle_on_audible(&mut self) -> Option<(Mark, f64)> {
        self.rollback(true);
        if let Some(xf) = self.xf.take() {
            self.cur = Some(xf.inc);
        }
        let b = self.shared.buf.lock().unwrap();
        Shared::audible_position(&b, self.shared.rate)
    }

    // ---- commands ----

    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Quit => return false,
            Cmd::SetQueue(entries) => {
                self.flush(Some(EndReason::Skipped));
                self.cur = None;
                self.xf = None;
                self.set_decoding(false);
                self.seq = Sequencer::new(self.seq.order, entries.len());
                self.list = entries;
                self.anchor = None;
            }
            Cmd::Play(i) if i < self.list.len() => {
                self.flush(Some(EndReason::Skipped));
                self.cur = None;
                self.xf = None;
                let entry = self.list[i].clone();
                self.anchor = Some(i);
                let pick = Pick { item: PlayItem::List(i), entry: entry.clone(), from_upnext: false, anchor_before: Some(i) };
                match self.open_track(pick.item, entry, None) {
                    Ok(t) => {
                        self.consecutive_failures = 0;
                        let frame = self.written();
                        self.push_mark(frame, MarkKind::Start { prev_end: EndReason::Skipped, prev_pos: None }, t.item, 0.0, t.src.length);
                        self.history.push_back(Decoded { frame, pick: Some(pick), prev: None, prev_end: EndReason::Skipped });
                        self.cur = Some(t);
                        self.set_decoding(true);
                    }
                    Err(e) => {
                        self.report(pick.item, format!("Unable to open item for playback ({e}):\n{}", pick.entry.source.path.display()));
                        self.consecutive_failures = 1;
                        self.advance(true, EndReason::Error, None, None);
                    }
                }
            }
            Cmd::Play(_) => {}
            Cmd::Next => {
                if self.settle_on_audible().is_some() || self.cur.is_some() {
                    self.flush(Some(EndReason::Skipped));
                    self.cur = None;
                    self.advance(true, EndReason::Skipped, None, None);
                }
            }
            Cmd::Prev => {
                if let Some((m, _)) = self.settle_on_audible() {
                    let target = match m.item {
                        PlayItem::List(i) => self.seq.prev(i),
                        PlayItem::UpNext(_) => self.anchor,
                    };
                    if let Some(t) = target.filter(|t| *t < self.list.len()) {
                        // Re-enter through Play so anchor/marks are consistent.
                        return self.handle(Cmd::Play(t));
                    }
                }
            }
            Cmd::Seek(secs) => {
                let audible = self.settle_on_audible();
                let Some(t) = self.cur.as_mut() else { return true };
                if audible.is_some_and(|(m, _)| m.item != t.item) {
                    return true;
                }
                match t.src.seek(secs) {
                    Ok(actual) => {
                        t.pos = (actual * self.shared.rate as f64).round() as u64;
                        t.xfade_decided = false;
                        t.conv.reset();
                        let (item, length) = (t.item, t.src.length);
                        self.flush(None);
                        let frame = self.written();
                        let kind = if audible.is_some() { MarkKind::Seek } else { MarkKind::Start { prev_end: EndReason::Natural, prev_pos: None } };
                        self.push_mark(frame, kind, item, actual, length);
                        self.set_decoding(true);
                    }
                    Err(e) => {
                        let item = t.item;
                        self.report(item, e);
                    }
                }
            }
            Cmd::Stop => {
                self.flush(Some(EndReason::Stopped));
                self.cur = None;
                self.xf = None;
                self.set_decoding(false);
            }
            Cmd::SetOrder(o) => {
                self.seq = Sequencer::new(o, self.list.len());
                self.rollback(false);
            }
            Cmd::SetStopAfterCurrent(on) => {
                self.settings.stop_after_current = on;
                self.rollback(false);
            }
            Cmd::SetReplayGain(rg) => {
                // Applies to the open track(s) right away (audio already in
                // the output buffer keeps the old gain), not only from the
                // next track on.
                self.settings.replaygain = rg;
                let order = self.seq.order;
                let tracks = self.cur.iter_mut().chain(self.xf.as_mut().map(|x| &mut x.inc));
                for t in tracks {
                    t.gain = replaygain::scale(&t.entry.source.replaygain, &rg, order);
                }
            }
            Cmd::SetTrackReplayGain(map) => {
                let fix = |e: &mut QueueEntry| {
                    if let Some(i) = map.get(&e.source.path) {
                        e.source.replaygain = *i;
                    }
                };
                self.list.iter_mut().for_each(fix);
                self.upnext.iter_mut().for_each(|(_, e)| fix(e));
                if let Some(p) = &mut self.preselected {
                    fix(&mut p.entry);
                }
                for d in &mut self.history {
                    if let Some(p) = &mut d.pick {
                        fix(&mut p.entry);
                    }
                    if let Some(p) = &mut d.prev {
                        fix(&mut p.entry);
                    }
                }
                let (rg, order) = (self.settings.replaygain, self.seq.order);
                let tracks = self.cur.iter_mut().chain(self.xf.as_mut().map(|x| &mut x.inc));
                for t in tracks {
                    fix(&mut t.entry);
                    t.gain = replaygain::scale(&t.entry.source.replaygain, &rg, order);
                }
            }
            Cmd::SetCrossfade(c) => {
                self.settings.crossfade = c;
                if self.xf.is_none() {
                    self.rollback(false);
                }
            }
            Cmd::UpNext(op) => {
                self.rollback(false);
                match op {
                    UpNextOp::Insert(at, id, entry) => {
                        let at = at.unwrap_or(self.upnext.len()).min(self.upnext.len());
                        self.upnext.insert(at, (id, *entry));
                    }
                    UpNextOp::Remove(id) => self.upnext.retain(|(i, _)| *i != id),
                    UpNextOp::Move(id, to) => {
                        if let Some(p) = self.upnext.iter().position(|(i, _)| *i == id) {
                            let e = self.upnext.remove(p).expect("present");
                            let to = to.min(self.upnext.len());
                            self.upnext.insert(to, e);
                        }
                    }
                    UpNextOp::Clear => self.upnext.clear(),
                }
                self.sync_upnext();
                // Queue had ended (End mark pending) → rollback reopened
                // nothing; resume if something new is available.
            }
            Cmd::Rebind(sh) => self.rebind(sh),
            #[cfg(test)]
            Cmd::Sync(tx) => {
                let _ = tx.send(());
            }
        }
        true
    }

    /// The output format changed: continue the audible item at its position
    /// in the new buffer.
    fn rebind(&mut self, sh: Arc<Shared>) {
        let audible = self.settle_on_audible();
        self.history.clear();
        self.shared = sh;
        self.fade_in = None;
        let (rate, ch) = (self.rate(), self.ch());
        let Some(t) = self.cur.as_mut() else { return };
        t.conv = Converter::new(rate, ch);
        let pos = audible.map_or(0.0, |(_, p)| p);
        if let Ok(actual) = t.src.seek(pos) {
            t.pos = (actual * rate as f64).round() as u64;
            t.len = t.src.length.map(|l| (l * rate as f64).round() as u64);
            t.xfade_decided = false;
            let kind = if audible.is_some() { MarkKind::Seek } else { MarkKind::Start { prev_end: EndReason::Natural, prev_pos: None } };
            let (item, length) = (t.item, t.src.length);
            self.push_mark(0, kind, item, actual, length);
        }
    }

    fn buffered_frames(&self) -> usize {
        self.shared.buf.lock().unwrap().samples.len() / self.ch()
    }

    fn write(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let ch = self.ch();
        if let Some(r) = self.fade_in.as_mut() {
            r.apply(samples, ch);
            if r.is_settled() {
                self.fade_in = None;
            }
        }
        let mut b = self.shared.buf.lock().unwrap();
        b.samples.extend(samples.iter());
        b.written_frames += (samples.len() / ch) as u64;
    }

    fn xfade_frames(&self) -> u64 {
        (self.settings.crossfade.seconds.clamp(0.0, 12.0) as f64 * self.rate() as f64) as u64
    }

    /// Decode one block of `t` into `out` (device format). Ok(false) = EOF.
    fn decode_into(t: &mut Track, out: &mut Vec<f32>, ch: usize) -> Result<bool, String> {
        let before = out.len();
        match t.src.next_block()? {
            Some((pcm, rate, c)) => {
                t.conv.push(&pcm, rate, c, t.gain, out);
                t.pos += ((out.len() - before) / ch) as u64;
                Ok(true)
            }
            None => {
                t.conv.drain(out);
                t.pos += ((out.len() - before) / ch) as u64;
                Ok(false)
            }
        }
    }

    /// Possibly start a crossfade into the next item.
    /// `carried` = frames of the outgoing track decoded but not yet written
    /// (they become the start of the fade).
    fn maybe_start_crossfade(&mut self, carried: u64) {
        let xfade = self.xfade_frames();
        let Some(t) = self.cur.as_mut() else { return };
        if xfade == 0 || t.xfade_decided || self.xf.is_some() {
            return;
        }
        let Some(len) = t.len else { return };
        let pos = t.pos.saturating_sub(carried);
        let remaining = len.saturating_sub(pos);
        if remaining > xfade {
            return;
        }
        t.xfade_decided = true;
        if self.settings.stop_after_current {
            return;
        }
        let cur_upnext = matches!(t.item, PlayItem::UpNext(_));
        let (a_item, a_entry, a_pos) = (t.item, t.entry.clone(), pos);
        let Some(pick) = self.pick(cur_upnext) else { return };
        let skip = same_album(&a_entry, &pick.entry)
            && (self.settings.crossfade.skip_same_album || (a_entry.gapless_album && pick.entry.gapless_album));
        if skip || remaining == 0 {
            self.preselected = Some(pick);
            return;
        }
        match self.open_track(pick.item, pick.entry.clone(), None) {
            Ok(inc) => {
                let frame = self.written();
                let total = remaining.min(xfade);
                // The outgoing item plays on to its end under the fade.
                let end_pos = (a_pos + total) as f64 / self.rate() as f64;
                self.push_mark(frame, MarkKind::Start { prev_end: EndReason::Natural, prev_pos: Some(end_pos) }, inc.item, 0.0, inc.src.length);
                let prev = Prev { item: a_item, entry: a_entry, pos: a_pos as f64 / self.rate() as f64, ended: false };
                self.history.push_back(Decoded { frame, pick: Some(pick), prev: Some(prev), prev_end: EndReason::Natural });
                self.xf = Some(Xfade { inc, done: 0, total, a: Vec::new(), b: Vec::new(), a_eof: false, b_eof: false });
            }
            Err(e) => {
                // Unplayable: report and let the normal EOF path continue.
                self.report(pick.item, format!("Unable to open item for playback ({e}):\n{}", pick.entry.source.path.display()));
            }
        }
    }

    /// Frames just decoded past the crossfade start point.
    fn crossfade_overshoot(&self, pos_before: u64) -> u64 {
        let xfade = self.xfade_frames();
        let Some(t) = self.cur.as_ref() else { return 0 };
        let Some(len) = t.len else { return 0 };
        if xfade == 0 || t.xfade_decided {
            return 0;
        }
        let th = len.saturating_sub(xfade);
        if t.pos > th && pos_before < th {
            t.pos - th
        } else {
            0
        }
    }

    /// One crossfade step.
    fn step_crossfade(&mut self, out: &mut Vec<f32>) {
        let ch = self.ch();
        let mut xf = self.xf.take().expect("xfade");
        let a = self.cur.as_mut().expect("outgoing");
        if !xf.a_eof && xf.a.len() < 4096 * ch {
            match Self::decode_into(a, &mut xf.a, ch) {
                Ok(true) => {}
                Ok(false) => xf.a_eof = true,
                Err(_) => xf.a_eof = true,
            }
        }
        while !xf.b_eof && xf.b.len() < xf.a.len().max(if xf.a_eof { 4096 * ch } else { 0 }) {
            match Self::decode_into(&mut xf.inc, &mut xf.b, ch) {
                Ok(true) => {}
                Ok(false) | Err(_) => xf.b_eof = true,
            }
        }
        // Frames that can be mixed now (missing side = silence once at EOF).
        let n = match (xf.a_eof, xf.b_eof) {
            (false, false) => xf.a.len().min(xf.b.len()),
            (true, false) => xf.b.len(),
            (false, true) => xf.a.len(),
            (true, true) => xf.a.len().max(xf.b.len()),
        } / ch;
        xf.a.resize(xf.a.len().max(n * ch), 0.0);
        xf.b.resize(xf.b.len().max(n * ch), 0.0);
        out.clear();
        let a_part: Vec<f32> = xf.a.drain(..n * ch).collect();
        let b_part: Vec<f32> = xf.b.drain(..n * ch).collect();
        xf.done = crossfade_mix(&a_part, &b_part, ch, xf.done, xf.total, out);
        let finished = xf.done >= xf.total || (xf.a_eof && xf.a.is_empty() && xf.b_eof && xf.b.is_empty());
        if finished {
            // Incoming takes over; any leftover of the outgoing is at gain 0.
            out.append(&mut xf.b);
            self.cur = Some(xf.inc);
        } else {
            self.xf = Some(xf);
        }
    }

    fn run(mut self) {
        let mut out = Vec::new();
        loop {
            let cap = (self.settings.buffer_ms.clamp(50, 30_000) as u64 * self.rate() as u64 / 1000) as usize;
            // Pacing (spec 06 §3.2): idle → 100 ms waits; buffer full → short waits.
            let full = self.buffered_frames() >= cap;
            let idle = self.cur.is_none() && self.pending_advance.is_none();
            let wait = if idle { Some(100) } else if full { Some(20) } else { None };
            let cmd = match wait {
                Some(ms) => match self.rx.recv_timeout(Duration::from_millis(ms)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => self.rx.try_recv().ok(),
            };
            if let Some(c) = cmd {
                if !self.handle(c) {
                    return;
                }
                continue;
            }
            if full || idle {
                continue;
            }
            if let Some((prev_end, prev)) = self.pending_advance.take() {
                if self.cur.is_none() {
                    self.advance(false, prev_end, Some(prev), None);
                }
                continue;
            }
            self.prune_history();
            self.maybe_start_crossfade(0);
            if self.xf.is_some() {
                self.step_crossfade(&mut out);
                self.write(&mut out);
                out.clear();
                continue;
            }
            let ch = self.ch();
            let t = self.cur.as_mut().expect("cur");
            let pos_before = t.pos;
            out.clear();
            match Self::decode_into(t, &mut out, ch) {
                Ok(true) => {
                    // Stop exactly at the crossfade start; the rest opens the fade.
                    let carry = self.crossfade_overshoot(pos_before);
                    let mut rest = out.split_off(out.len() - carry as usize * ch);
                    self.write(&mut out);
                    if carry > 0 {
                        self.maybe_start_crossfade(carry);
                        match self.xf.as_mut() {
                            Some(xf) => xf.a = rest,
                            None => self.write(&mut rest),
                        }
                    }
                }
                Ok(false) => {
                    // EOF: gapless advance — next track continues the same stream.
                    self.write(&mut out);
                    let t = self.cur.take().expect("cur");
                    let prev = Prev { item: t.item, entry: t.entry, pos: t.pos as f64 / self.rate() as f64, ended: true };
                    self.advance(false, EndReason::Natural, Some(prev), Some(t.conv));
                }
                Err(e) => {
                    let t = self.cur.take().expect("cur");
                    self.report(t.item, format!("Decoding failure ({e}):\n{}", t.entry.source.path.display()));
                    let prev = Prev { item: t.item, entry: t.entry, pos: t.pos as f64 / self.rate() as f64, ended: true };
                    self.advance(false, EndReason::Error, Some(prev), None);
                }
            }
            out.clear();
        }
    }
}
