//! Batch ripping: rip → eject → wait for the next disc → lookup → (auto)
//! rip, with a session summary.
//!
//! The loop is generic: a [`DiscSource`] supplies drives with a disc in
//! them (the simulated [`crate::sim::DiscChanger`], or [`WinDiscSource`]
//! polling a real drive) and a [`BatchHandler`] decides per disc (lookup,
//! metadata, options — or skip) and post-processes the result (copies,
//! library import). Events go to one callback, including every
//! [`RipEvent`] of the current disc.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::drive::CdDrive;
use crate::encode::EncoderFactory;
use crate::engine::CancelToken;
use crate::quality::QualityScore;
use crate::session::{AlbumMetadata, DiscInfo, InspectOptions, RipEvent, RipOptions, RipOutcome, RipSession};
use crate::RipError;

/// Supplies discs.
pub trait DiscSource {
    type Drive: CdDrive;
    /// Block until a disc is ready. `Ok(None)` ends the batch.
    fn next_disc(&mut self, cancel: &CancelToken) -> Result<Option<Self::Drive>, RipError>;
    /// Eject the disc (and wait until it is out, if the source needs to).
    fn eject(&mut self, drive: Self::Drive) -> Result<(), RipError>;
}

/// What to do with a disc.
pub enum BatchDecision {
    Rip(Box<PreparedRip>),
    /// Leave it (e.g. no metadata match and confirmation required).
    Skip(String),
    /// End the batch after this disc.
    Stop,
}

/// Everything needed to rip one disc.
pub struct PreparedRip {
    pub meta: AlbumMetadata,
    pub opts: RipOptions,
    /// Tracks to rip (empty = all).
    pub tracks: Vec<u8>,
}

/// Per-disc decisions and post-processing.
pub trait BatchHandler<D: CdDrive> {
    /// Look the disc up and decide.
    fn prepare(&mut self, session: &mut RipSession<D>, index: usize, events: &mut dyn FnMut(BatchEvent)) -> BatchDecision;
    /// Encoder for the rip.
    fn encoder(&self) -> &dyn EncoderFactory;
    /// After a successful rip: copies, library import, ... Returns notes
    /// for the summary; an `Err` marks the disc as failed.
    fn finished(
        &mut self,
        _session: &mut RipSession<D>,
        _outcome: &RipOutcome,
        _events: &mut dyn FnMut(BatchEvent),
    ) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

/// Batch settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchOptions {
    pub eject_after: bool,
    /// Stop after this many discs.
    pub max_discs: Option<usize>,
    /// Stop the batch on the first failed disc.
    pub stop_on_error: bool,
    pub inspect: InspectOptions,
}

impl Default for BatchOptions {
    fn default() -> Self {
        BatchOptions { eject_after: true, max_discs: None, stop_on_error: false, inspect: InspectOptions::default() }
    }
}

/// Outcome of one disc.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BatchDiscStatus {
    Ripped,
    Skipped(String),
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatchDiscResult {
    /// 1-based position in the batch.
    pub index: usize,
    pub artist: String,
    pub album: String,
    pub musicbrainz_disc_id: String,
    pub status: BatchDiscStatus,
    pub quality: Option<QualityScore>,
    pub tracks: usize,
    pub ar_accurate: u32,
    pub problem_tracks: Vec<u8>,
    pub album_dir: Option<PathBuf>,
    pub elapsed_secs: f64,
    pub notes: Vec<String>,
}

/// Session summary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatchSummary {
    pub discs: Vec<BatchDiscResult>,
    pub elapsed_secs: f64,
    pub cancelled: bool,
}

impl BatchSummary {
    pub fn ripped(&self) -> usize {
        self.discs.iter().filter(|d| d.status == BatchDiscStatus::Ripped).count()
    }
    pub fn skipped(&self) -> usize {
        self.discs.iter().filter(|d| matches!(d.status, BatchDiscStatus::Skipped(_))).count()
    }
    pub fn failed(&self) -> usize {
        self.discs.iter().filter(|d| matches!(d.status, BatchDiscStatus::Failed(_))).count()
    }

    /// Text table.
    pub fn render(&self) -> String {
        let mut s = format!(
            "Batch: {} disc(s), {} ripped, {} skipped, {} failed in {:.0} s{}\n",
            self.discs.len(),
            self.ripped(),
            self.skipped(),
            self.failed(),
            self.elapsed_secs,
            if self.cancelled { " (cancelled)" } else { "" }
        );
        for d in &self.discs {
            let st = match &d.status {
                BatchDiscStatus::Ripped => match &d.quality {
                    Some(q) => format!("ripped, quality {}", q.label()),
                    None => "ripped".into(),
                },
                BatchDiscStatus::Skipped(w) => format!("skipped ({w})"),
                BatchDiscStatus::Failed(w) => format!("FAILED ({w})"),
                BatchDiscStatus::Cancelled => "cancelled".into(),
            };
            s.push_str(&format!("  {:>2}. {} - {}: {st}", d.index, d.artist, d.album));
            if d.status == BatchDiscStatus::Ripped {
                s.push_str(&format!(", AR {}/{}", d.ar_accurate, d.tracks));
                if !d.problem_tracks.is_empty() {
                    let p: Vec<String> = d.problem_tracks.iter().map(|n| format!("{n:02}")).collect();
                    s.push_str(&format!(", re-rip candidates {}", p.join(" ")));
                }
            }
            s.push('\n');
            for n in &d.notes {
                s.push_str(&format!("      {n}\n"));
            }
        }
        s
    }
}

/// Batch progress.
#[derive(Clone, Debug, PartialEq)]
pub enum BatchEvent {
    WaitingForDisc { index: usize },
    DiscInserted { index: usize, info: Box<DiscInfo> },
    /// Lookup progress / result text from the handler.
    Lookup { index: usize, text: String },
    Ripping { index: usize, artist: String, album: String },
    Rip { index: usize, event: RipEvent },
    DiscDone(BatchDiscResult),
    Ejecting { index: usize },
    Finished(BatchSummary),
}

/// Run the batch until the source ends, `max_discs`, a `Stop` decision or
/// cancellation.
pub fn run_batch<S: DiscSource, H: BatchHandler<S::Drive>>(
    source: &mut S,
    handler: &mut H,
    opts: &BatchOptions,
    events: &mut dyn FnMut(BatchEvent),
    cancel: &CancelToken,
) -> BatchSummary {
    let started = Instant::now();
    let mut summary = BatchSummary::default();
    let mut index = 0;
    loop {
        if opts.max_discs.is_some_and(|m| index >= m) {
            break;
        }
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        events(BatchEvent::WaitingForDisc { index: index + 1 });
        let drive = match source.next_disc(cancel) {
            Ok(Some(d)) => d,
            Ok(None) => break,
            Err(RipError::Cancelled) => {
                summary.cancelled = true;
                break;
            }
            Err(e) => {
                index += 1;
                summary.discs.push(failed(index, String::new(), e.to_string(), started.elapsed()));
                if opts.stop_on_error {
                    break;
                }
                continue;
            }
        };
        index += 1;
        let t0 = Instant::now();
        let mut session = match RipSession::inspect(drive, &opts.inspect) {
            Ok(s) => s,
            Err(e) => {
                let r = failed(index, String::new(), format!("cannot read the disc: {e}"), t0.elapsed());
                events(BatchEvent::DiscDone(r.clone()));
                summary.discs.push(r);
                if opts.stop_on_error {
                    break;
                }
                continue;
            }
        };
        events(BatchEvent::DiscInserted { index, info: Box::new(session.info().clone()) });
        let decision = handler.prepare(&mut session, index, events);
        let mut stop = false;
        let mut result = BatchDiscResult {
            index,
            artist: String::new(),
            album: String::new(),
            musicbrainz_disc_id: session.info().ids.musicbrainz.clone(),
            status: BatchDiscStatus::Skipped(String::new()),
            quality: None,
            tracks: session.info().toc.audio_track_count(),
            ar_accurate: 0,
            problem_tracks: Vec::new(),
            album_dir: None,
            elapsed_secs: 0.0,
            notes: Vec::new(),
        };
        match decision {
            BatchDecision::Stop => {
                result.status = BatchDiscStatus::Skipped("batch stopped".into());
                stop = true;
            }
            BatchDecision::Skip(why) => result.status = BatchDiscStatus::Skipped(why),
            BatchDecision::Rip(p) => {
                result.artist = p.meta.artist.clone();
                result.album = p.meta.title.clone();
                events(BatchEvent::Ripping { index, artist: p.meta.artist.clone(), album: p.meta.title.clone() });
                let enc = handler.encoder();
                let r = session.rip(&p.tracks, &p.meta, &p.opts, enc, &mut |e| events(BatchEvent::Rip { index, event: e }), cancel);
                match r {
                    Ok(o) => {
                        result.status = BatchDiscStatus::Ripped;
                        result.quality = Some(o.quality.clone());
                        result.ar_accurate = o.log.summary.ar_accurate;
                        result.tracks = o.tracks.len();
                        result.problem_tracks = o.problem_tracks();
                        result.album_dir = Some(o.album_dir.clone());
                        match handler.finished(&mut session, &o, events) {
                            Ok(notes) => result.notes = notes,
                            Err(e) => result.status = BatchDiscStatus::Failed(e),
                        }
                    }
                    Err(RipError::Cancelled) => {
                        result.status = BatchDiscStatus::Cancelled;
                        summary.cancelled = true;
                        stop = true;
                    }
                    Err(e) => result.status = BatchDiscStatus::Failed(e.to_string()),
                }
            }
        }
        if result.artist.is_empty() {
            let m = session.metadata_placeholder();
            result.artist = m.artist;
            result.album = m.title;
        }
        result.elapsed_secs = t0.elapsed().as_secs_f64();
        let failed_now = matches!(result.status, BatchDiscStatus::Failed(_));
        events(BatchEvent::DiscDone(result.clone()));
        summary.discs.push(result);
        if opts.eject_after && !summary.cancelled {
            events(BatchEvent::Ejecting { index });
            if let Err(e) = source.eject(session.into_drive()) {
                if let Some(last) = summary.discs.last_mut() {
                    last.notes.push(format!("eject failed: {e}"));
                }
            }
        }
        if stop || (failed_now && opts.stop_on_error) {
            break;
        }
    }
    summary.elapsed_secs = started.elapsed().as_secs_f64();
    events(BatchEvent::Finished(summary.clone()));
    summary
}

fn failed(index: usize, album: String, why: String, t: Duration) -> BatchDiscResult {
    BatchDiscResult {
        index,
        artist: String::new(),
        album,
        musicbrainz_disc_id: String::new(),
        status: BatchDiscStatus::Failed(why),
        quality: None,
        tracks: 0,
        ar_accurate: 0,
        problem_tracks: Vec::new(),
        album_dir: None,
        elapsed_secs: t.as_secs_f64(),
        notes: Vec::new(),
    }
}

impl DiscSource for crate::sim::DiscChanger {
    type Drive = crate::sim::SimulatedDrive;
    fn next_disc(&mut self, cancel: &CancelToken) -> Result<Option<Self::Drive>, RipError> {
        if cancel.is_cancelled() {
            return Err(RipError::Cancelled);
        }
        Ok(crate::sim::DiscChanger::next_disc(self))
    }
    fn eject(&mut self, drive: Self::Drive) -> Result<(), RipError> {
        crate::sim::DiscChanger::eject(self, drive);
        Ok(())
    }
}

/// A real drive: waits (polling TEST UNIT READY) for a disc, ejects with
/// START STOP UNIT and waits for the tray to be empty again.
#[cfg(windows)]
pub struct WinDiscSource {
    pub letter: char,
    pub poll: Duration,
    /// Give up waiting for a disc after this long (`None` = forever).
    pub timeout: Option<Duration>,
}

#[cfg(windows)]
impl DiscSource for WinDiscSource {
    type Drive = crate::win::WinCdDrive;
    fn next_disc(&mut self, cancel: &CancelToken) -> Result<Option<Self::Drive>, RipError> {
        let letter = self.letter;
        let ok = crate::media::wait_for_media(&mut || crate::media::media_present(letter), true, self.poll, self.timeout, cancel)?;
        if !ok {
            return Ok(None);
        }
        Ok(Some(crate::win::WinCdDrive::open(&letter.to_string())?))
    }
    fn eject(&mut self, mut drive: Self::Drive) -> Result<(), RipError> {
        drive.eject()?;
        drop(drive);
        let letter = self.letter;
        crate::media::wait_for_media(
            &mut || crate::media::media_present(letter),
            false,
            self.poll,
            Some(Duration::from_secs(60)),
            &CancelToken::new(),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::WavFormat;
    use crate::engine::ReadMode;
    use crate::sim::{DiscChanger, SimConfig, SimDisc, SimulatedDrive};
    use crate::toc::{Toc, TocTrack};

    struct H {
        out: PathBuf,
        enc: WavFormat,
        finished: usize,
    }

    impl BatchHandler<SimulatedDrive> for H {
        fn prepare(&mut self, s: &mut RipSession<SimulatedDrive>, index: usize, events: &mut dyn FnMut(BatchEvent)) -> BatchDecision {
            events(BatchEvent::Lookup { index, text: "offline".into() });
            if index == 2 {
                return BatchDecision::Skip("no metadata match".into());
            }
            let mut meta = s.metadata_placeholder();
            meta.title = format!("Disc {index}");
            let mut opts = RipOptions { output_dir: self.out.clone(), test_and_copy: false, ..Default::default() };
            opts.read.mode = ReadMode::Burst;
            BatchDecision::Rip(Box::new(PreparedRip { meta, opts, tracks: vec![] }))
        }
        fn encoder(&self) -> &dyn EncoderFactory {
            &self.enc
        }
        fn finished(&mut self, _: &mut RipSession<SimulatedDrive>, o: &RipOutcome, _: &mut dyn FnMut(BatchEvent)) -> Result<Vec<String>, String> {
            self.finished += 1;
            Ok(vec![format!("{} files", o.files.len())])
        }
    }

    #[test]
    fn batch_rips_skips_and_summarises() {
        let out = std::env::temp_dir().join(format!("lime-rip-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let discs = (0..3).map(|i| {
            SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 200 + i * 10)], 400 + i * 20).unwrap(), i as u64 + 1)
        });
        let mut changer = DiscChanger::new(SimConfig::default(), discs);
        let mut h = H { out: out.clone(), enc: WavFormat::default(), finished: 0 };
        let mut evs = Vec::new();
        let s = run_batch(&mut changer, &mut h, &BatchOptions::default(), &mut |e| evs.push(e), &CancelToken::new());
        assert_eq!(s.discs.len(), 3);
        assert_eq!((s.ripped(), s.skipped(), s.failed()), (2, 1, 0));
        assert_eq!(changer.ejects, 3);
        assert_eq!(h.finished, 2);
        assert!(s.render().contains("2. Unknown Artist - Unknown Album: skipped (no metadata match)"), "{}", s.render());
        assert!(s.render().contains("1. Unknown Artist - Disc 1: ripped, quality"), "{}", s.render());
        assert!(evs.iter().any(|e| matches!(e, BatchEvent::Rip { index: 3, event: RipEvent::Finished })));
        assert!(matches!(evs.last(), Some(BatchEvent::Finished(_))));
        assert!(out.join("Unknown Artist - Disc 3").with_extension("log").is_file() || out.join("Unknown Artist - Disc 3.log").is_file());
        let _ = std::fs::remove_dir_all(&out);

        // max_discs and cancel.
        let mut changer = DiscChanger::new(SimConfig::default(), vec![]);
        let s = run_batch(&mut changer, &mut h, &BatchOptions { max_discs: Some(0), ..Default::default() }, &mut |_| {}, &CancelToken::new());
        assert!(s.discs.is_empty());
    }
}
