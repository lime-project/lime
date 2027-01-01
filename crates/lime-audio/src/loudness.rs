//! Loudness analysis (EBU R128 via the `ebur128` crate) producing
//! ReplayGain-2.0–style gains for tracks without tags.
//!
//! Reference level is −18 LUFS (ReplayGain 2.0), so
//! `gain_db = −18 − integrated_lufs`. Store the results as RG track/album
//! gain + peak and pass them back in [`crate::RgInfo`] at play time.

use crate::decode::Source;
use ebur128::{EbuR128, Mode};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// ReplayGain 2.0 reference loudness.
pub const REFERENCE_LUFS: f64 = -18.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Integrated loudness (LUFS); −∞ for digital silence.
    pub integrated_lufs: f64,
    /// Suggested gain to reach −18 LUFS (dB). 0 for silence.
    pub gain_db: f64,
    /// Maximum sample peak over all channels (linear, 1.0 = full scale).
    pub sample_peak: f64,
    /// Maximum true (inter-sample) peak (linear).
    pub true_peak: f64,
    /// Analysed duration (s).
    pub duration: f64,
}

impl Loudness {
    /// As ReplayGain values (track gain/peak), using the true peak.
    pub fn as_track_rg(&self) -> crate::RgInfo {
        crate::RgInfo {
            track_gain: Some(self.gain_db as f32),
            track_peak: Some(self.true_peak as f32),
            album_gain: None,
            album_peak: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlbumLoudness {
    pub tracks: Vec<Result<Loudness, String>>,
    pub album_lufs: f64,
    pub album_gain_db: f64,
    pub album_peak: f64,
}

fn gain_for(lufs: f64) -> f64 {
    if lufs.is_finite() {
        REFERENCE_LUFS - lufs
    } else {
        0.0
    }
}

/// Incremental analyser for interleaved f32 blocks.
pub struct Meter {
    st: EbuR128,
    channels: u32,
    rate: u32,
    frames: u64,
}

impl Meter {
    pub fn new(rate: u32, channels: usize) -> Result<Self, String> {
        let mut st = EbuR128::new(channels as u32, rate, Mode::I | Mode::SAMPLE_PEAK | Mode::TRUE_PEAK).map_err(|e| e.to_string())?;
        if channels == 1 {
            // ReplayGain 2.0 analysers (e.g. rsgain) measure mono as dual mono:
            // it plays from both speakers, so it is as loud as the same
            // signal on two channels (+3 dB over a single-channel BS.1770
            // reading — without this mono songs played 3 dB too loud).
            st.set_channel(0, ebur128::Channel::DualMono).map_err(|e| e.to_string())?;
        }
        Ok(Self { st, channels: channels as u32, rate, frames: 0 })
    }

    pub fn add(&mut self, interleaved: &[f32]) -> Result<(), String> {
        self.frames += interleaved.len() as u64 / self.channels.max(1) as u64;
        self.st.add_frames_f32(interleaved).map_err(|e| e.to_string())
    }

    pub fn result(&self) -> Result<Loudness, String> {
        let lufs = self.st.loudness_global().map_err(|e| e.to_string())?;
        let mut sp = 0f64;
        let mut tp = 0f64;
        for c in 0..self.channels {
            sp = sp.max(self.st.sample_peak(c).map_err(|e| e.to_string())?);
            tp = tp.max(self.st.true_peak(c).map_err(|e| e.to_string())?);
        }
        Ok(Loudness {
            integrated_lufs: lufs,
            gain_db: gain_for(lufs),
            sample_peak: sp,
            true_peak: tp.max(sp),
            duration: self.frames as f64 / self.rate.max(1) as f64,
        })
    }
}

/// Analyse an in-memory signal.
pub fn analyze_samples(interleaved: &[f32], rate: u32, channels: usize) -> Result<Loudness, String> {
    let mut m = Meter::new(rate, channels)?;
    m.add(interleaved)?;
    m.result()
}

fn analyze_meter(path: &Path, cancel: Option<&AtomicBool>) -> Result<Meter, String> {
    let mut src = Source::open(path)?;
    let mut meter: Option<Meter> = None;
    let mut fmt = (0u32, 0usize);
    while let Some((pcm, rate, ch)) = src.next_block()? {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("cancelled".into());
        }
        if meter.is_none() {
            meter = Some(Meter::new(rate, ch)?);
            fmt = (rate, ch);
        }
        if (rate, ch) != fmt {
            continue; // mid-stream format change: ignore the odd part
        }
        meter.as_mut().expect("meter").add(&pcm)?;
    }
    meter.ok_or_else(|| "no audio".to_string())
}

/// Decode `path` completely and measure it.
pub fn analyze(path: &Path) -> Result<Loudness, String> {
    analyze_meter(path, None)?.result()
}

/// Measure an album: per-track results plus album gain/peak (gating over
/// all tracks together, as ReplayGain album gain requires).
pub fn analyze_album(paths: &[PathBuf]) -> AlbumLoudness {
    analyze_album_cancellable(paths, None)
}

fn analyze_album_cancellable(paths: &[PathBuf], cancel: Option<&AtomicBool>) -> AlbumLoudness {
    let mut meters = Vec::new();
    let mut tracks = Vec::new();
    for p in paths {
        match analyze_meter(p, cancel).and_then(|m| m.result().map(|r| (m, r))) {
            Ok((m, r)) => {
                tracks.push(Ok(r));
                meters.push(m);
            }
            Err(e) => tracks.push(Err(e)),
        }
    }
    let album_lufs = EbuR128::loudness_global_multiple(meters.iter().map(|m| &m.st)).unwrap_or(f64::NEG_INFINITY);
    let album_peak = tracks.iter().filter_map(|t| t.as_ref().ok()).fold(0f64, |a, t| a.max(t.true_peak));
    AlbumLoudness { tracks, album_lufs, album_gain_db: gain_for(album_lufs), album_peak }
}

/// A job for the background analyser.
#[derive(Debug, Clone)]
pub enum AnalysisJob {
    Track { id: u64, path: PathBuf },
    Album { id: u64, paths: Vec<PathBuf> },
}

#[derive(Debug, Clone)]
pub enum AnalysisResult {
    Track { id: u64, result: Result<Loudness, String> },
    Album { id: u64, result: AlbumLoudness },
}

/// Background loudness analyser: a small pool of low-priority worker
/// threads fed through a queue. Poll results with [`Analyzer::try_recv`].
/// Dropping it cancels outstanding work.
pub struct Analyzer {
    jobs: Option<Sender<AnalysisJob>>,
    results: Receiver<AnalysisResult>,
    cancel: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Analyzer {
    pub fn new(threads: usize) -> Self {
        let (jtx, jrx) = mpsc::channel::<AnalysisJob>();
        let (rtx, rrx) = mpsc::channel();
        let jrx = Arc::new(Mutex::new(jrx));
        let cancel = Arc::new(AtomicBool::new(false));
        let threads = (0..threads.max(1))
            .map(|i| {
                let (jrx, rtx, cancel) = (jrx.clone(), rtx.clone(), cancel.clone());
                std::thread::Builder::new()
                    .name(format!("lime loudness {i}"))
                    .spawn(move || loop {
                        let job = jrx.lock().unwrap().recv();
                        let Ok(job) = job else { return };
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let res = match job {
                            AnalysisJob::Track { id, path } => AnalysisResult::Track {
                                id,
                                result: analyze_meter(&path, Some(&cancel)).and_then(|m| m.result()),
                            },
                            AnalysisJob::Album { id, paths } => {
                                AnalysisResult::Album { id, result: analyze_album_cancellable(&paths, Some(&cancel)) }
                            }
                        };
                        if cancel.load(Ordering::Relaxed) || rtx.send(res).is_err() {
                            return;
                        }
                    })
                    .expect("spawn analyser")
            })
            .collect();
        Self { jobs: Some(jtx), results: rrx, cancel, threads }
    }

    pub fn submit(&self, job: AnalysisJob) {
        if let Some(j) = &self.jobs {
            let _ = j.send(job);
        }
    }

    pub fn submit_track(&self, id: u64, path: impl Into<PathBuf>) {
        self.submit(AnalysisJob::Track { id, path: path.into() });
    }

    pub fn try_recv(&self) -> Option<AnalysisResult> {
        self.results.try_recv().ok()
    }

    pub fn recv_timeout(&self, d: std::time::Duration) -> Option<AnalysisResult> {
        self.results.recv_timeout(d).ok()
    }

    /// Abort current and queued work.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Analyzer {
    fn drop(&mut self) {
        self.cancel();
        self.jobs = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::sine;

    #[test]
    fn sine_loudness() {
        // EBU Tech 3341: 1 kHz sine at 0 dBFS in both channels ≈ 0 LUFS (−3 LUFS per channel), so −20 dBFS ≈ −20 LUFS.
        let rate = 48000;
        let x = sine(1000.0, 0.1, rate, 2, rate as usize * 10);
        let l = analyze_samples(&x, rate, 2).unwrap();
        assert!((l.integrated_lufs + 20.0).abs() < 0.3, "{}", l.integrated_lufs);
        assert!((l.gain_db - 2.0).abs() < 0.3);
        assert!((l.sample_peak - 0.1).abs() < 1e-3);
        assert!(l.true_peak >= l.sample_peak && l.true_peak < 0.11);
        assert!((l.duration - 10.0).abs() < 1e-9);
        let rg = l.as_track_rg();
        assert!(rg.track_gain.is_some());
    }

    #[test]
    fn mono_is_measured_as_dual_mono() {
        // Regression: a mono song plays on both speakers, so it must read as
        // loud as the same signal duplicated to stereo (it read 3 dB quieter,
        // so its ReplayGain played it 3 dB too loud).
        let rate = 48000;
        let m = sine(1000.0, 0.1, rate, 1, rate as usize * 5);
        let st: Vec<f32> = m.iter().flat_map(|x| [*x, *x]).collect();
        let lm = analyze_samples(&m, rate, 1).unwrap();
        let ls = analyze_samples(&st, rate, 2).unwrap();
        assert!((lm.integrated_lufs - ls.integrated_lufs).abs() < 0.01, "{} vs {}", lm.integrated_lufs, ls.integrated_lufs);
    }

    /// Found by fuzzing: these AAC files make the decoder panic. They must
    /// fail on their own and leave the worker alive for the next song.
    #[test]
    fn malformed_aac_fails_without_killing_the_worker() {
        let dir = crate::testutil::TempDir::new("badaac");
        let an = Analyzer::new(1);
        for (i, b) in [&include_bytes!("../testdata/aac_window_groups.bin")[..], &include_bytes!("../testdata/aac_step_zero.bin")[..]].iter().enumerate() {
            let p = dir.path().join(format!("bad{i}.aac"));
            std::fs::write(&p, b).unwrap();
            assert!(analyze(&p).is_err());
            let _ = crate::check::check_stream(&p, false, 60.0); // must return
            an.submit_track(i as u64, &p);
        }
        let good = dir.path().join("good.wav");
        crate::testutil::write_wav(&good, 44100, 2, &sine(1000.0, 0.1, 44100, 2, 44100));
        an.submit_track(9, &good);
        let mut got = Vec::new();
        while let Some(AnalysisResult::Track { id, result }) = an.recv_timeout(std::time::Duration::from_secs(20)) {
            got.push((id, result.is_ok()));
            if id == 9 {
                break;
            }
        }
        assert_eq!(got, vec![(0, false), (1, false), (9, true)]);
    }

    /// A header with an absurd sample rate is refused, not resampled.
    #[test]
    fn absurd_sample_rate_is_refused() {
        let dir = crate::testutil::TempDir::new("badrate");
        let p = dir.path().join("a.wav");
        crate::testutil::write_wav(&p, 4_000_000_000 / 8, 1, &[0.0; 64]);
        assert!(analyze(&p).is_err());
    }

    #[test]
    fn silence_has_zero_gain() {
        let l = analyze_samples(&vec![0.0; 48000 * 2], 48000, 2).unwrap();
        assert!(!l.integrated_lufs.is_finite());
        assert_eq!(l.gain_db, 0.0);
    }

    #[test]
    fn file_and_album_analysis() {
        let dir = crate::testutil::TempDir::new("loud");
        let a = dir.path().join("a.wav");
        let b = dir.path().join("b.wav");
        crate::testutil::write_wav(&a, 44100, 2, &sine(1000.0, 0.1, 44100, 2, 44100 * 5));
        crate::testutil::write_wav(&b, 44100, 2, &sine(1000.0, 0.4, 44100, 2, 44100 * 5));
        let la = analyze(&a).unwrap();
        let lb = analyze(&b).unwrap();
        assert!((la.integrated_lufs + 20.0).abs() < 0.4, "{}", la.integrated_lufs);
        assert!((lb.integrated_lufs - la.integrated_lufs - 12.04).abs() < 0.2);
        let album = analyze_album(&[a.clone(), b.clone()]);
        assert!(album.album_lufs > la.integrated_lufs && album.album_lufs < lb.integrated_lufs);
        assert!((album.album_peak - lb.true_peak).abs() < 1e-9);
        assert!(analyze(&dir.path().join("missing.wav")).is_err());

        let an = Analyzer::new(2);
        an.submit_track(1, &a);
        an.submit(AnalysisJob::Album { id: 2, paths: vec![a, b] });
        let mut got = 0;
        while got < 2 {
            match an.recv_timeout(std::time::Duration::from_secs(20)).expect("result") {
                AnalysisResult::Track { id, result } => {
                    assert_eq!(id, 1);
                    assert!((result.unwrap().integrated_lufs - la.integrated_lufs).abs() < 1e-9);
                }
                AnalysisResult::Album { id, result } => {
                    assert_eq!(id, 2);
                    assert_eq!(result.tracks.len(), 2);
                }
            }
            got += 1;
        }
    }
}
