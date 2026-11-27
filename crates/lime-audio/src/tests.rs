//! Engine integration tests on a headless engine (no audio device): real
//! decode thread, synthetic WAV files whose samples encode their frame index.

use crate::decode::{GaplessInfo, Source};
use crate::testutil::{index_of, write_index_wav, write_wav, TempDir};
use crate::{Crossfade, EndReason, Engine, Event, PlayItem, QueueEntry, RgInfo, Settings, TrackSource};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const RATE: u32 = 44100;

fn settings() -> Settings {
    Settings { limiter: false, ..Settings::default() }
}

fn src(p: &Path) -> TrackSource {
    TrackSource { path: p.to_path_buf(), replaygain: RgInfo::default() }
}

/// Pull up to `frames` frames, only rendering what is buffered (no underrun
/// zeros); stops at end of playback.
fn pull(e: &Engine, frames: usize) -> Vec<f32> {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while out.len() < frames * 2 && Instant::now() < deadline {
        let avail = e.buffered_frames();
        if avail == 0 {
            e.sync();
            if e.buffered_frames() == 0 && !e.is_decoding() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let n = avail.min(frames - out.len() / 2).min(1024);
        let mut buf = vec![0.0; n * 2];
        e.render(&mut buf);
        out.extend(buf);
    }
    // Let trailing marks (End) fire.
    let mut z = [0.0f32; 2];
    if e.buffered_frames() == 0 {
        e.render(&mut z);
    }
    out
}

fn pull_all(e: &Engine) -> Vec<f32> {
    pull(e, usize::MAX / 4)
}

fn indices(x: &[f32]) -> Vec<i32> {
    x.chunks_exact(2).map(|f| index_of(f[0])).collect()
}

fn expect_seq(got: &[i32], parts: &[(i32, usize)]) {
    let want: Vec<i32> = parts.iter().flat_map(|(b, n)| (0..*n as i32).map(move |i| (b + i) % 32768)).collect();
    assert_eq!(got.len(), want.len(), "length");
    if let Some(i) = got.iter().zip(&want).position(|(a, b)| a != b) {
        panic!("mismatch at frame {i}: got {} want {}", got[i], want[i]);
    }
}

fn boundaries(ev: &[Event]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            Event::TrackStarted { item, .. } => Some(format!("start {item:?}")),
            Event::TrackFinished { item, reason, .. } => Some(format!("end {item:?} {reason:?}")),
            Event::TrackError { item, .. } => Some(format!("error {item:?}")),
            Event::QueueEnded => Some("ended".into()),
            _ => None,
        })
        .collect()
}

struct Fixture {
    _dir: TempDir,
    paths: Vec<PathBuf>,
}

/// Index WAVs with the given (base, frames).
fn fixture(specs: &[(i32, usize)]) -> Fixture {
    let dir = TempDir::new("engine");
    let paths = specs
        .iter()
        .enumerate()
        .map(|(i, (base, n))| {
            let p = dir.path().join(format!("t{i}.wav"));
            write_index_wav(&p, RATE, *n, *base);
            p
        })
        .collect();
    Fixture { _dir: dir, paths }
}

#[test]
fn gapless_and_natural_end_events() {
    let f = fixture(&[(1, 1000), (5000, 1500)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(f.paths.iter().map(|p| src(p)).collect());
    e.play(0);
    let out = pull_all(&e);
    expect_seq(&indices(&out), &[(1, 1000), (5000, 1500)]);
    let ev = e.take_events();
    assert_eq!(
        boundaries(&ev),
        ["start List(0)", "end List(0) Natural", "start List(1)", "end List(1) Natural", "ended"]
    );
    let pos = ev.iter().find_map(|e| match e {
        Event::TrackFinished { item: PlayItem::List(0), position, .. } => Some(*position),
        _ => None,
    });
    assert!((pos.unwrap() - 1000.0 / RATE as f64).abs() < 1e-9);
    assert_eq!(e.status().state, crate::State::Stopped);
}

#[test]
fn unplayable_items_are_skipped() {
    let f = fixture(&[(1, 800), (3000, 700)]);
    let bad = f.paths[0].with_file_name("bad.wav");
    std::fs::write(&bad, b"not audio at all").unwrap();
    let missing = f.paths[0].with_file_name("missing.wav");
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&missing), src(&f.paths[0]), src(&bad), src(&f.paths[1])]);
    e.play(0);
    let out = pull_all(&e);
    expect_seq(&indices(&out), &[(1, 800), (3000, 700)]);
    let b = boundaries(&e.take_events());
    let (errs, rest): (Vec<_>, Vec<_>) = b.into_iter().partition(|s| s.starts_with("error"));
    assert_eq!(errs, ["error List(0)", "error List(2)"]);
    assert_eq!(rest, ["start List(1)", "end List(1) Natural", "start List(3)", "end List(3) Natural", "ended"]);
    assert_eq!(e.take_errors().len(), 2);
}

#[test]
fn up_next_insert_after_decoder_ran_ahead() {
    let f = fixture(&[(1, 1000), (5000, 1000), (9000, 1000)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&f.paths[0]), src(&f.paths[1])]);
    e.play(0);
    // Let the decoder write A, B and the end mark (all within the buffer).
    let t = Instant::now();
    while (e.is_decoding() || e.buffered_frames() < 2000) && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(2));
    }
    // Play a little of A, then insert C next: A continues, C, then B.
    let head = pull(&e, 300);
    let id = e.up_next_insert_next(src(&f.paths[2]));
    e.sync();
    let mut out = head;
    out.extend(pull_all(&e));
    expect_seq(&indices(&out), &[(1, 1000), (9000, 1000), (5000, 1000)]);
    let b = boundaries(&e.take_events());
    assert_eq!(
        b,
        [
            "start List(0)".to_string(),
            "end List(0) Natural".into(),
            format!("start UpNext({id})"),
            format!("end UpNext({id}) Natural"),
            "start List(1)".into(),
            "end List(1) Natural".into(),
            "ended".into()
        ]
    );
}

#[test]
fn up_next_append_after_queue_end_was_decoded() {
    let f = fixture(&[(1, 1000), (9000, 500)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&f.paths[0])]);
    e.play(0);
    let t = Instant::now();
    while e.is_decoding() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(2));
    }
    e.up_next_append(src(&f.paths[1]));
    e.sync();
    let out = pull_all(&e);
    expect_seq(&indices(&out), &[(1, 1000), (9000, 500)]);
}

#[test]
fn up_next_reorder_and_remove() {
    let f = fixture(&[(1, 500), (3000, 500), (6000, 500), (9000, 500)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&f.paths[0])]);
    let c = e.up_next_append(src(&f.paths[1]));
    let d = e.up_next_append(src(&f.paths[2]));
    let g = e.up_next_append(src(&f.paths[3]));
    e.up_next_move(g, 0);
    e.up_next_remove(c);
    e.sync();
    let listed: Vec<u64> = e.up_next().iter().map(|u| u.id).collect();
    assert_eq!(listed, [g, d]);
    e.play(0);
    let out = pull_all(&e);
    expect_seq(&indices(&out), &[(1, 500), (9000, 500), (6000, 500)]);
    e.up_next_clear();
    e.sync();
    assert!(e.up_next().is_empty());
}

#[test]
fn crossfade_equal_power() {
    let f = fixture(&[(1, 44100), (20000, 44100)]);
    let mut s = settings();
    s.crossfade = Crossfade { seconds: 0.5, skip_same_album: false };
    let e = Engine::headless(RATE, 2, s);
    e.set_queue(f.paths.iter().map(|p| src(p)).collect());
    e.play(0);
    let out = pull_all(&e);
    let n = 44100 + 44100 - 22050;
    assert_eq!(out.len() / 2, n);
    let fs = 22050usize;
    for i in [0usize, 100, 22049] {
        assert_eq!(index_of(out[i * 2]), (1 + i as i32) % 32768);
    }
    for k in [0usize, 5000, 11025, 22049] {
        let a = ((1 + 22050 + k as i32) % 32768) as f32 / 32768.0;
        let b = ((20000 + k as i32) % 32768) as f32 / 32768.0;
        let (ga, gb) = crate::dsp::equal_power(k as f32 / fs as f32);
        let v = out[(fs + k) * 2];
        assert!((v - (a * ga + b * gb).clamp(-1.0, 1.0)).abs() < 2e-4, "k={k}: {v}");
    }
    for i in [44100usize, 50000, n - 1] {
        assert_eq!(index_of(out[i * 2]), (20000 + (i - 22050) as i32) % 32768);
    }
    let ev = e.take_events();
    assert_eq!(boundaries(&ev), ["start List(0)", "end List(0) Natural", "start List(1)", "end List(1) Natural", "ended"]);
    let pos = ev.iter().find_map(|e| match e {
        Event::TrackFinished { item: PlayItem::List(0), position, .. } => Some(*position),
        _ => None,
    });
    assert!((pos.unwrap() - 1.0).abs() < 1e-3, "outgoing reported as played to its end");
}

#[test]
fn crossfade_skips_same_album() {
    let f = fixture(&[(1, 30000), (20000, 30000)]);
    let mut s = settings();
    s.crossfade = Crossfade { seconds: 0.5, skip_same_album: true };
    let e = Engine::headless(RATE, 2, s);
    let entry = |p: &Path| QueueEntry { album_key: Some("Artist|Album".into()), ..QueueEntry::from(src(p)) };
    e.set_queue_entries(f.paths.iter().map(|p| entry(p)).collect());
    e.play(0);
    expect_seq(&indices(&pull_all(&e)), &[(1, 30000), (20000, 30000)]);
}

#[test]
fn skip_and_stop_events() {
    let f = fixture(&[(1, 30000), (5000, 1000)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(f.paths.iter().map(|p| src(p)).collect());
    e.play(0);
    let head = pull(&e, 4410);
    assert_eq!(head.len(), 4410 * 2);
    e.next();
    e.sync();
    let rest = pull_all(&e);
    // 15 ms fade tail of the old track, then the new one from its start.
    let tail = RATE as usize * 15 / 1000;
    let idx = indices(&rest);
    assert_eq!(idx.len(), tail + 1000);
    expect_seq(&idx[tail..], &[(5000, 1000)]);
    let tail_amp: Vec<f32> = rest.chunks_exact(2).take(tail).map(|f| f[0]).collect();
    assert!(tail_amp.windows(2).all(|w| w[1].abs() <= w[0].abs() + 1e-6), "fade-out is monotonic");
    let ev = e.take_events();
    let skipped = ev.iter().find_map(|e| match e {
        Event::TrackFinished { item: PlayItem::List(0), position, reason: EndReason::Skipped, .. } => Some(*position),
        _ => None,
    });
    assert!((skipped.expect("skip event") - 0.1).abs() < 1e-9);

    e.play(0);
    pull(&e, 1000);
    e.stop();
    e.sync();
    pull_all(&e);
    let b = boundaries(&e.take_events());
    assert_eq!(b, ["start List(0)", "end List(0) Stopped"]);
    assert_eq!(e.status().state, crate::State::Stopped);
}

#[test]
fn seek_is_sample_accurate() {
    let f = fixture(&[(1, RATE as usize * 3)]);
    // Decoder level: first frame after seek is exactly the target.
    let mut s = Source::open(&f.paths[0]).unwrap();
    let got = s.seek(1.2345).unwrap();
    let target = (1.2345f64 * RATE as f64).round() as i32;
    assert!((got - target as f64 / RATE as f64).abs() < 1e-12);
    let (pcm, ..) = s.next_block().unwrap().unwrap();
    assert_eq!(index_of(pcm[0]), (1 + target) % 32768);

    // Engine level: continuous after the fades, positions follow.
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&f.paths[0])]);
    e.play(0);
    pull(&e, 2000);
    e.seek(2.0);
    e.sync();
    let out = pull(&e, 6000);
    let tail = RATE as i32 * 15 / 1000;
    let idx = indices(&out);
    let t2 = 2 * RATE as i32;
    for i in (2 * tail as usize)..6000 {
        assert_eq!(idx[i], (1 + t2 + i as i32 - tail) % 32768, "frame {i}");
    }
    let st = e.status();
    assert_eq!(st.track, Some(0));
    assert!((st.position - (2.0 + (6000 - tail) as f64 / RATE as f64)).abs() < 1e-6, "{}", st.position);
}

#[test]
fn manual_gapless_trimming() {
    let f = fixture(&[(1, 1000)]);
    let g = GaplessInfo { delay: 100, padding: 50, frames: 850 };
    let mut s = Source::open_with(&f.paths[0], Some(g)).unwrap();
    assert!((s.length.unwrap() - 850.0 / RATE as f64).abs() < 1e-12);
    let mut all = Vec::new();
    while let Some((pcm, ..)) = s.next_block().unwrap() {
        all.extend(pcm);
    }
    expect_seq(&indices(&all), &[(101, 850)]);
    s.seek(0.01).unwrap();
    let (pcm, ..) = s.next_block().unwrap().unwrap();
    assert_eq!(index_of(pcm[0]), 101 + 441);
}

#[test]
fn resampled_gapless_length_is_exact() {
    let dir = TempDir::new("rs");
    let a = dir.path().join("a.wav");
    let b = dir.path().join("b.wav");
    write_wav(&a, 48000, 2, &crate::dsp::sine(440.0, 0.3, 48000, 2, 48000));
    write_wav(&b, 48000, 2, &crate::dsp::sine(440.0, 0.3, 48000, 2, 24000));
    let e = Engine::headless(RATE, 2, settings());
    e.set_queue(vec![src(&a), src(&b)]);
    e.play(0);
    let out = pull_all(&e);
    assert_eq!(out.len() / 2, 72000 * 441 / 480);
    // The join is continuous (same phase-continuous sine across files).
    let max_step = out.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
    assert!(max_step < 0.03, "{max_step}");
}

#[test]
fn eq_and_volume_apply_in_render() {
    let f = fixture(&[(1000, 20000)]);
    let e = Engine::headless(RATE, 2, settings());
    e.set_volume_db(-6.0);
    e.set_queue(vec![src(&f.paths[0])]);
    e.play(0);
    let out = pull(&e, 4000);
    let k = 10f32.powf(-6.0 / 20.0);
    let v = out[3000 * 2];
    assert!((v - (1000.0 + 3000.0) / 32768.0 * k).abs() < 1e-4, "{v}");
    e.set_eq(crate::EqSettings::from_preset(crate::eq_preset("Rock").unwrap()));
    assert_eq!(e.eq().gains_db, crate::eq_preset("Rock").unwrap().gains_db);
}

// ------------------------------------------------------------ ReplayGain --

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0f32, |m, v| m.max(v.abs()))
}

fn rg_tone(dir: &TempDir, amp: f32, secs: usize) -> PathBuf {
    let p = dir.path().join(format!("tone{amp}.wav"));
    write_wav(&p, RATE, 2, &crate::dsp::sine(441.0, amp, RATE, 2, RATE as usize * secs));
    p
}

fn rg_src(p: &Path, gain: f32, peak: f32) -> TrackSource {
    TrackSource { path: p.to_path_buf(), replaygain: RgInfo { track_gain: Some(gain), track_peak: Some(peak), album_gain: None, album_peak: None } }
}

#[test]
fn replaygain_is_applied_exactly_once_through_the_whole_chain() {
    // -6 dB tag + 4 dB preamp = -2 dB, limiter on, flat EQ, 100% volume.
    let dir = TempDir::new("rg");
    let p = rg_tone(&dir, 0.5, 2);
    let rg = crate::RgSettings { preamp_with_rg: 4.0, ..Default::default() };
    let e = Engine::headless(RATE, 2, Settings { replaygain: rg, ..Settings::default() });
    e.set_queue(vec![rg_src(&p, -6.0, 0.5)]);
    e.play(0);
    let out = pull_all(&e);
    let want = 0.5 * 10f32.powf(-2.0 / 20.0);
    assert!((peak(&out) - want).abs() < 2e-4, "{} vs {want}", peak(&out));
    assert_eq!(e.take_limiter_min_gain(), 1.0, "limiter must stay out of the way");
}

#[test]
fn clipping_prevention_to_full_scale_passes_the_limiter_untouched() {
    // +12 dB asked, peak 0.5 → capped at 2× (peak exactly 1.0). The
    // limiter (on) must not reduce it further.
    let dir = TempDir::new("rgclip");
    let p = rg_tone(&dir, 0.5, 1);
    let e = Engine::headless(RATE, 2, Settings::default());
    e.set_queue(vec![rg_src(&p, 12.0, 0.5)]);
    e.play(0);
    let out = pull_all(&e);
    assert!((peak(&out) - 1.0).abs() < 1e-3, "{}", peak(&out));
    assert_eq!(e.take_limiter_min_gain(), 1.0);
}

#[test]
fn replaygain_change_applies_to_the_playing_track() {
    // Regression: new volume-leveling settings only took effect from the next
    // song, so changing the loudness level seemed to do nothing.
    let dir = TempDir::new("rglive");
    let p = rg_tone(&dir, 0.5, 4);
    let s = Settings { buffer_ms: 100, ..settings() };
    let e = Engine::headless(RATE, 2, s);
    e.set_queue(vec![rg_src(&p, -6.0, 0.5)]);
    e.play(0);
    let first = pull(&e, RATE as usize / 2);
    assert!((peak(&first) - 0.5 * 10f32.powf(-6.0 / 20.0)).abs() < 2e-3, "{}", peak(&first));
    e.set_replaygain(crate::RgSettings { preamp_with_rg: 6.0, ..Default::default() });
    e.sync();
    let _skip = pull(&e, RATE as usize / 2); // already-buffered audio
    let later = pull(&e, RATE as usize);
    assert!((peak(&later) - 0.5).abs() < 2e-3, "{}", peak(&later));
}

#[test]
fn new_track_values_apply_to_the_playing_and_queued_tracks() {
    // Switching between the files' tags and Lime's own measurement
    // (Preferences ▸ Volume) re-picks the songs' values: the playing song
    // changes level right away, and so do queued ones.
    let dir = TempDir::new("rgtrack");
    let p = rg_tone(&dir, 0.5, 4);
    let q = rg_tone(&dir, 0.25, 1);
    let s = Settings { buffer_ms: 100, ..settings() };
    let e = Engine::headless(RATE, 2, s);
    e.set_queue(vec![rg_src(&p, -6.0, 0.5), rg_src(&q, 0.0, 0.25)]);
    e.play(0);
    let first = pull(&e, RATE as usize / 2);
    assert!((peak(&first) - 0.5 * 10f32.powf(-6.0 / 20.0)).abs() < 2e-3, "{}", peak(&first));
    let info = |g: f32, pk: f32| RgInfo { track_gain: Some(g), track_peak: Some(pk), album_gain: None, album_peak: None };
    e.set_track_replaygain([(p.clone(), info(0.0, 0.5)), (q.clone(), info(6.0, 0.25))]);
    e.sync();
    let _skip = pull(&e, RATE as usize / 2); // already-buffered audio
    let later = pull(&e, RATE as usize);
    assert!((peak(&later) - 0.5).abs() < 2e-3, "playing song: {}", peak(&later));
    e.next();
    let _skip = pull(&e, RATE as usize / 4);
    let next = pull(&e, RATE as usize / 4);
    assert!((peak(&next) - 0.25 * 10f32.powf(6.0 / 20.0)).abs() < 2e-3, "queued song: {}", peak(&next));
}
