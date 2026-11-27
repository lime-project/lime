//! Audio device output (cpal), the shared sample buffer and the render path
//! (pause fades, EQ, volume, limiter, track marks → events).
//!
//! The cpal stream is `!Send`, so it lives on a dedicated output thread which
//! also handles device selection, hot switching, default-device changes and
//! device removal (fallback to the default device without crashing).
//!
//! Exclusive mode: cpal 0.15's WASAPI backend only opens shared-mode
//! streams, so exclusive (bit-perfect) output is not available; the stream
//! uses the device's mix format and the engine resamples to it.

use crate::dsp::{EqSettings, Equalizer, Ramp, SoftLimiter};
use crate::events::{EndReason, Event, PlayItem};
use crate::tap::SampleTap;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarkKind {
    /// A new item starts here; the previous one ended with `prev_end`.
    Start { prev_end: EndReason, prev_pos: Option<f64> },
    /// Same item continues from a new position (seek / device re-open).
    Seek,
    /// Playback ends here (queue exhausted / stop after current).
    End { prev_end: EndReason },
}

/// A point in the written stream where a track (re)starts or playback ends.
#[derive(Debug, Clone, Copy)]
pub struct Mark {
    pub frame: u64,
    pub kind: MarkKind,
    pub item: PlayItem,
    /// Track position (s) at that frame — non-zero after a seek.
    pub offset: f64,
    pub length: Option<f64>,
}

impl Mark {
    pub fn list_index(&self) -> Option<usize> {
        match self.item {
            PlayItem::List(i) => Some(i),
            PlayItem::UpNext(_) => None,
        }
    }
}

/// Render-side state owned by the callback (behind the buffer lock).
pub struct RenderState {
    pause: Ramp,
    volume: f32,
    eq: Equalizer,
    eq_gen: u64,
    limiter: SoftLimiter,
    last_pos_event: u64,
}

pub struct Buf {
    pub samples: VecDeque<f32>,
    pub written_frames: u64,
    pub played_frames: u64,
    pub marks: VecDeque<Mark>,
    /// Mark of the currently audible track.
    pub audible: Option<Mark>,
    render: RenderState,
}

/// State that survives device switches.
pub struct Common {
    pub paused: AtomicBool,
    /// Linear volume factor as f32 bits.
    pub volume: AtomicU32,
    pub limiter: AtomicBool,
    /// Lowest limiter gain since last read (f32 bits; diagnostics).
    pub limiter_min_gain: AtomicU32,
    eq: Mutex<EqSettings>,
    eq_gen: AtomicU64,
    pub events: Mutex<VecDeque<Event>>,
    /// Set by the stream error callback when the device disappears.
    pub device_lost: AtomicBool,
    /// Visualizer tap (written by the render callback).
    pub tap: Arc<SampleTap>,
}

const MAX_EVENTS: usize = 4096;

impl Common {
    pub fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            limiter: AtomicBool::new(true),
            limiter_min_gain: AtomicU32::new(1.0f32.to_bits()),
            eq: Mutex::new(EqSettings::default()),
            eq_gen: AtomicU64::new(1),
            events: Mutex::new(VecDeque::new()),
            device_lost: AtomicBool::new(false),
            tap: Arc::new(SampleTap::new()),
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn set_eq(&self, s: EqSettings) {
        *self.eq.lock().unwrap() = s.clamped();
        self.eq_gen.fetch_add(1, Ordering::Release);
    }

    pub fn eq(&self) -> EqSettings {
        *self.eq.lock().unwrap()
    }

    pub fn push_event(&self, e: Event) {
        let mut q = self.events.lock().unwrap();
        if q.len() >= MAX_EVENTS {
            // Drop the oldest position update first; else the oldest event.
            if let Some(i) = q.iter().position(|e| matches!(e, Event::Position { .. })) {
                q.remove(i);
            } else {
                q.pop_front();
            }
        }
        q.push_back(e);
    }
}

impl Default for Common {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Shared {
    pub buf: Mutex<Buf>,
    pub channels: usize,
    pub rate: u32,
    pub common: Arc<Common>,
}

/// Limiter ceiling: full scale. The limiter only catches real overs (EQ
/// boosts, positive preamp without clipping prevention, resampler
/// inter-sample overs); audio that ReplayGain clipping prevention already
/// brought to peak ≤ 1.0 passes untouched. (It was 0.98,
/// which pulled down every full-scale peak of loud masters.)
pub const LIMITER_CEILING: f32 = 1.0;

/// Pause / resume fade length.
const PAUSE_FADE_MS: u32 = 30;
/// Position event interval.
const POSITION_EVERY_MS: u64 = 250;

impl Shared {
    pub fn new(rate: u32, channels: usize, common: Arc<Common>) -> Self {
        let paused = common.paused.load(Ordering::Relaxed);
        let mut eq = Equalizer::new(rate, channels);
        eq.set(&common.eq());
        eq.snap();
        common.tap.set_rate(rate);
        Self {
            buf: Mutex::new(Buf {
                samples: VecDeque::new(),
                written_frames: 0,
                played_frames: 0,
                marks: VecDeque::new(),
                audible: None,
                render: RenderState {
                    pause: Ramp::new(if paused { 0.0 } else { 1.0 }),
                    volume: common.volume(),
                    eq,
                    eq_gen: common.eq_gen.load(Ordering::Acquire),
                    limiter: SoftLimiter::new(rate, LIMITER_CEILING, 120.0),
                    last_pos_event: 0,
                },
            }),
            channels,
            rate,
            common,
        }
    }

    pub fn frames_for_ms(&self, ms: u32) -> usize {
        (self.rate as u64 * ms as u64 / 1000) as usize
    }

    /// Audible position (seconds) of the audible mark at the current play head.
    pub fn audible_position(b: &Buf, rate: u32) -> Option<(Mark, f64)> {
        b.audible.map(|m| (m, m.offset + b.played_frames.saturating_sub(m.frame) as f64 / rate as f64))
    }

    /// Render `data.len()` interleaved samples. Called by the device callback
    /// (or directly, for the headless engine and tests).
    pub fn render(&self, data: &mut [f32]) {
        let ch = self.channels;
        let c = &self.common;
        let mut guard = self.buf.lock().unwrap();
        let b = &mut *guard;
        let r = &mut b.render;
        let paused = c.paused.load(Ordering::Relaxed);
        let fade = self.frames_for_ms(PAUSE_FADE_MS);
        r.pause.set_target(if paused { 0.0 } else { 1.0 }, fade);
        if paused && r.pause.cur == 0.0 {
            data.fill(0.0);
            return;
        }
        // Pull samples (stops consuming once a pause fade reaches zero).
        let frames = data.len() / ch;
        let mut n = 0;
        while n < frames && b.samples.len() >= ch {
            if r.pause.cur == 0.0 && r.pause.target == 0.0 {
                break;
            }
            let g = r.pause.tick();
            for s in &mut data[n * ch..(n + 1) * ch] {
                *s = b.samples.pop_front().unwrap_or(0.0) * g;
            }
            n += 1;
        }
        data[n * ch..].fill(0.0);
        if n == 0 {
            // Nothing playing — still let the pause ramp settle.
            for _ in 0..frames {
                r.pause.tick();
            }
        }
        // DSP chain: EQ → volume (smoothed) → limiter → hard clamp.
        let gen = c.eq_gen.load(Ordering::Acquire);
        if gen != r.eq_gen {
            r.eq_gen = gen;
            r.eq.set(&c.eq());
        }
        r.eq.process(data);
        c.tap.push_interleaved(data, ch);
        let target = c.volume();
        let k = 1.0 - (-1.0 / (self.rate as f32 * 0.01)).exp();
        for f in data.chunks_exact_mut(ch) {
            r.volume += (target - r.volume) * k;
            if (r.volume - target).abs() < 1e-5 {
                r.volume = target;
            }
            for s in f {
                *s *= r.volume;
            }
        }
        if c.limiter.load(Ordering::Relaxed) {
            let g = r.limiter.process(data, ch);
            // Single writer (this callback); a racing reset only loses a block.
            if g < f32::from_bits(c.limiter_min_gain.load(Ordering::Relaxed)) {
                c.limiter_min_gain.store(g.to_bits(), Ordering::Relaxed);
            }
        }
        for s in data.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
        // Marks → audible item + events.
        b.played_frames += n as u64;
        let played = b.played_frames;
        while b.marks.front().is_some_and(|m| m.frame <= played) {
            let m = b.marks.pop_front().unwrap();
            let prev = Self::audible_position_at(b, m.frame, self.rate);
            match m.kind {
                MarkKind::Seek => b.audible = Some(m),
                MarkKind::Start { prev_end, prev_pos } => {
                    if let Some((p, pos)) = prev {
                        c.push_event(Event::TrackFinished { item: p.item, position: prev_pos.unwrap_or(pos), length: p.length, reason: prev_end });
                    }
                    c.push_event(Event::TrackStarted { item: m.item, length: m.length });
                    b.audible = Some(m);
                    b.render.last_pos_event = m.frame;
                }
                MarkKind::End { prev_end } => {
                    if let Some((p, pos)) = prev {
                        c.push_event(Event::TrackFinished { item: p.item, position: pos, length: p.length, reason: prev_end });
                    }
                    c.push_event(Event::QueueEnded);
                    b.audible = None;
                }
            }
        }
        let audible = Self::audible_position(b, self.rate);
        c.tap.set_position(audible.map(|a| a.1));
        if let Some((m, pos)) = audible {
            let every = self.rate as u64 * POSITION_EVERY_MS / 1000;
            if played.saturating_sub(b.render.last_pos_event) >= every {
                b.render.last_pos_event = played;
                c.push_event(Event::Position { item: m.item, position: pos });
            }
        }
    }

    fn audible_position_at(b: &Buf, frame: u64, rate: u32) -> Option<(Mark, f64)> {
        b.audible.map(|m| (m, m.offset + frame.saturating_sub(m.frame) as f64 / rate as f64))
    }
}

// ------------------------------------------------------------- devices ---

/// An output device as reported by the OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Display / selection name.
    pub name: String,
    pub is_default: bool,
    /// Default mix format (rate, channels) if it could be queried.
    pub format: Option<(u32, u16)>,
}

/// Enumerate output devices of the default host (WASAPI on Windows).
pub fn output_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default = host.default_output_device().and_then(|d| d.name().ok());
    let Ok(devs) = host.output_devices() else { return Vec::new() };
    devs.filter_map(|d| {
        let name = d.name().ok()?;
        let format = d.default_output_config().ok().map(|c| (c.sample_rate().0, c.channels()));
        Some(DeviceInfo { is_default: default.as_deref() == Some(name.as_str()), name, format })
    })
    .collect()
}

fn find_device(host: &cpal::Host, name: Option<&str>) -> Option<cpal::Device> {
    match name {
        Some(n) => host.output_devices().ok()?.find(|d| d.name().is_ok_and(|x| x == n)),
        None => host.default_output_device(),
    }
}

struct Opened {
    stream: cpal::Stream,
    name: String,
    rate: u32,
    channels: usize,
}

fn open_stream(name: Option<&str>, current: &Arc<Mutex<Arc<Shared>>>, common: &Arc<Common>) -> Result<(Opened, Arc<Shared>), String> {
    let host = cpal::default_host();
    let device = find_device(&host, name).ok_or("Device not found")?;
    let dev_name = device.name().unwrap_or_else(|_| "Unknown device".into());
    let cfg = device.default_output_config().map_err(|e| e.to_string())?;
    let fmt = cfg.sample_format();
    let config: cpal::StreamConfig = cfg.into();
    let (rate, channels) = (config.sample_rate.0, config.channels as usize);
    // Same format → keep the buffer (seamless switch).
    let cur = current.lock().unwrap().clone();
    let shared = if cur.rate == rate && cur.channels == channels {
        cur
    } else {
        Arc::new(Shared::new(rate, channels, common.clone()))
    };
    let lost = common.clone();
    let err = move |e: cpal::StreamError| {
        eprintln!("Output error: {e}");
        if matches!(e, cpal::StreamError::DeviceNotAvailable) {
            lost.device_lost.store(true, Ordering::Relaxed);
        }
    };
    let s = shared.clone();
    let mut scratch: Vec<f32> = Vec::new();
    let stream = match fmt {
        cpal::SampleFormat::F32 => device.build_output_stream(&config, move |data: &mut [f32], _: &_| s.render(data), err, None),
        cpal::SampleFormat::I16 => device.build_output_stream(
            &config,
            move |data: &mut [i16], _: &_| {
                scratch.resize(data.len(), 0.0);
                s.render(&mut scratch);
                for (d, x) in data.iter_mut().zip(&scratch) {
                    *d = (x * 32767.0) as i16;
                }
            },
            err,
            None,
        ),
        cpal::SampleFormat::I32 => device.build_output_stream(
            &config,
            move |data: &mut [i32], _: &_| {
                scratch.resize(data.len(), 0.0);
                s.render(&mut scratch);
                for (d, x) in data.iter_mut().zip(&scratch) {
                    *d = (*x as f64 * i32::MAX as f64) as i32;
                }
            },
            err,
            None,
        ),
        other => return Err(format!("Unsupported format ({other:?})")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((Opened { stream, name: dev_name, rate, channels }, shared))
}

enum OutCmd {
    Select(Option<String>, Sender<Result<String, String>>),
    Quit,
}

/// Handle to the output thread. `current` always points at the buffer the
/// active stream drains.
pub struct Output {
    tx: Sender<OutCmd>,
    thread: Option<JoinHandle<()>>,
    pub current: Arc<Mutex<Arc<Shared>>>,
    pub device_name: Arc<Mutex<Option<String>>>,
}

/// Called when the device format changed and a new buffer replaced the old.
pub type RebindFn = Box<dyn Fn(Arc<Shared>) + Send>;

impl Output {
    /// Open `device` (None = follow the system default).
    pub fn open(device: Option<String>, common: Arc<Common>, rebind: RebindFn) -> Result<Self, String> {
        // Placeholder buffer until the first stream reports its format.
        let current = Arc::new(Mutex::new(Arc::new(Shared::new(0, 0, common.clone()))));
        let device_name = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::channel();
        let (cur2, name2) = (current.clone(), device_name.clone());
        let thread = std::thread::Builder::new()
            .name("lime output".into())
            .spawn(move || output_thread(device, common, cur2, name2, rx, init_tx, rebind))
            .map_err(|e| e.to_string())?;
        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self { tx, thread: Some(thread), current, device_name }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("output thread failed".into()),
        }
    }

    /// A headless output with no device (tests / offline rendering).
    pub fn headless(rate: u32, channels: usize, common: Arc<Common>) -> Self {
        let (tx, _rx) = mpsc::channel();
        Self {
            tx,
            thread: None,
            current: Arc::new(Mutex::new(Arc::new(Shared::new(rate, channels, common)))),
            device_name: Arc::new(Mutex::new(None)),
        }
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.current.lock().unwrap().clone()
    }

    /// Switch device (None = system default). Blocks until done.
    pub fn select(&self, device: Option<String>) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(OutCmd::Select(device, tx)).map_err(|_| "no output".to_string())?;
        rx.recv().map_err(|_| "no output".to_string())?
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.tx.send(OutCmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn default_name() -> Option<String> {
    cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

fn output_thread(
    mut selected: Option<String>,
    common: Arc<Common>,
    current: Arc<Mutex<Arc<Shared>>>,
    device_name: Arc<Mutex<Option<String>>>,
    rx: Receiver<OutCmd>,
    init: Sender<Result<(), String>>,
    rebind: RebindFn,
) {
    let install = |opened: Opened, shared: Arc<Shared>, stream: &mut Option<cpal::Stream>| {
        let changed = !Arc::ptr_eq(&current.lock().unwrap(), &shared);
        *stream = None; // stop the old stream before the new one drains
        *stream = Some(opened.stream);
        *device_name.lock().unwrap() = Some(opened.name.clone());
        if changed {
            *current.lock().unwrap() = shared.clone();
            rebind(shared);
        }
        let _ = (opened.rate, opened.channels);
        opened.name
    };
    // Initial open: requested device, else default.
    let first = open_stream(selected.as_deref(), &current, &common).or_else(|e| {
        if selected.is_some() {
            selected = None;
            open_stream(None, &current, &common)
        } else {
            Err(e)
        }
    });
    let mut stream: Option<cpal::Stream> = match first {
        Ok((o, sh)) => {
            *current.lock().unwrap() = sh;
            *device_name.lock().unwrap() = Some(o.name);
            let _ = init.send(Ok(()));
            Some(o.stream)
        }
        Err(e) => {
            let _ = init.send(Err(e));
            return;
        }
    };
    let mut last_default = default_name();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(OutCmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(OutCmd::Select(dev, reply)) => {
                let res = open_stream(dev.as_deref(), &current, &common);
                let _ = reply.send(match res {
                    Ok((o, sh)) => {
                        selected = dev;
                        common.device_lost.store(false, Ordering::Relaxed);
                        Ok(install(o, sh, &mut stream))
                    }
                    Err(e) => Err(e),
                });
            }
            Err(RecvTimeoutError::Timeout) => {
                let lost = common.device_lost.load(Ordering::Relaxed);
                let now_default = if selected.is_none() || lost { default_name() } else { None };
                let default_moved = selected.is_none() && now_default.is_some() && now_default != last_default;
                if !(lost || default_moved) {
                    continue;
                }
                if selected.is_none() && now_default.is_none() {
                    continue; // no device at all — retry later
                }
                // Lost the chosen device → try it again, else fall back to default.
                let mut res = open_stream(selected.as_deref(), &current, &common);
                let mut fell_back = false;
                if res.is_err() && selected.is_some() {
                    res = open_stream(None, &current, &common);
                    fell_back = true;
                }
                if let Ok((o, sh)) = res {
                    common.device_lost.store(false, Ordering::Relaxed);
                    last_default = now_default.or_else(default_name);
                    let name = install(o, sh, &mut stream);
                    common.push_event(Event::DeviceChanged { name, fallback: fell_back || lost });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        let c = Arc::new(Common::new());
        c.limiter.store(false, Ordering::Relaxed);
        Shared::new(1000, 1, c)
    }

    #[test]
    fn pause_fades_out_and_in() {
        let s = shared();
        {
            let mut b = s.buf.lock().unwrap();
            b.samples.extend(std::iter::repeat_n(0.5f32, 1000));
            b.written_frames = 1000;
        }
        let mut out = vec![0.0; 10];
        s.render(&mut out);
        assert!(out.iter().all(|x| (*x - 0.5).abs() < 1e-6));
        s.common.paused.store(true, Ordering::Relaxed);
        let mut out = vec![0.0; 100];
        s.render(&mut out);
        // 30 ms at 1 kHz = 30 frames of fade, monotonic, then silence.
        assert!(out.windows(2).all(|w| w[1] <= w[0] + 1e-6));
        assert!(out[0] > 0.45 && out[29] < 0.05 && out[40] == 0.0);
        let consumed = s.buf.lock().unwrap().played_frames;
        assert!((39..=41).contains(&consumed), "{consumed}");
        // While paused nothing is consumed.
        s.render(&mut out);
        assert_eq!(s.buf.lock().unwrap().played_frames, consumed);
        s.common.paused.store(false, Ordering::Relaxed);
        s.render(&mut out);
        assert!(out[0] < 0.05 && (out[50] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn render_feeds_the_tap_before_volume() {
        let s = shared();
        s.common.volume.store(0.0f32.to_bits(), Ordering::Relaxed);
        {
            let mut b = s.buf.lock().unwrap();
            b.samples.extend(std::iter::repeat_n(0.25f32, 64));
            b.written_frames = 64;
        }
        let mut out = vec![0.0; 64];
        s.render(&mut out);
        let mut v = [0.0f32; 8];
        assert_eq!(s.common.tap.read_latest(&mut v), 64);
        assert!(v.iter().all(|x| (*x - 0.25).abs() < 1e-6), "{v:?}");
        assert_eq!(s.common.tap.rate(), 1000);
    }

    #[test]
    fn marks_emit_events() {
        let s = shared();
        {
            let mut b = s.buf.lock().unwrap();
            b.samples.extend(std::iter::repeat_n(0.1f32, 300));
            b.written_frames = 300;
            b.marks.push_back(Mark { frame: 0, kind: MarkKind::Start { prev_end: EndReason::Natural, prev_pos: None }, item: PlayItem::List(0), offset: 0.0, length: Some(0.1) });
            b.marks.push_back(Mark { frame: 100, kind: MarkKind::Start { prev_end: EndReason::Natural, prev_pos: None }, item: PlayItem::UpNext(7), offset: 0.0, length: Some(0.2) });
            b.marks.push_back(Mark { frame: 300, kind: MarkKind::End { prev_end: EndReason::Natural }, item: PlayItem::UpNext(7), offset: 0.0, length: None });
        }
        let mut out = vec![0.0; 400];
        s.render(&mut out);
        let ev: Vec<Event> = s.common.events.lock().unwrap().drain(..).collect();
        let fin: Vec<_> = ev.iter().filter_map(|e| match e {
            Event::TrackFinished { item, position, reason, .. } => Some((*item, *position, *reason)),
            _ => None,
        }).collect();
        assert_eq!(fin.len(), 2);
        assert_eq!(fin[0].0, PlayItem::List(0));
        assert!((fin[0].1 - 0.1).abs() < 1e-9);
        assert_eq!(fin[1].0, PlayItem::UpNext(7));
        assert!((fin[1].1 - 0.2).abs() < 1e-9);
        assert!(matches!(ev.last(), Some(Event::QueueEnded)));
        assert!(s.buf.lock().unwrap().audible.is_none());
    }

    #[test]
    fn volume_is_smoothed() {
        let s = shared();
        {
            let mut b = s.buf.lock().unwrap();
            b.samples.extend(std::iter::repeat_n(0.5f32, 1000));
        }
        s.common.volume.store(0.0f32.to_bits(), Ordering::Relaxed);
        let mut out = vec![0.0; 100];
        s.render(&mut out);
        assert!(out[0] > 0.4, "no instant jump");
        assert!(out[99] < 0.01);
    }
}
