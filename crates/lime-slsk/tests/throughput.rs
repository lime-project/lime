//! Download throughput over loopback: a ten-file album of large files
//! from a mock uploader, no throttling. Ignored by default (it moves
//! ~400 MB); run with
//! `cargo test -p lime-slsk --release --test throughput -- --ignored --nocapture`.
//! Loopback only; never touches the real network.

mod common;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use common::*;
use lime_slsk::{DownloadState, Event};

const FILE_MB: usize = 40;

fn payload(n: usize, seed: u8) -> Vec<u8> {
    let mut v = vec![0u8; n];
    let mut x = 0x9E37_79B9u32 ^ seed as u32;
    for b in v.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    v
}

/// Returns (seconds, MB/s, progress events seen).
fn album(files_n: u8, opts: PeerOpts) -> (f64, f64, usize) {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&server, "alice", tmp.path());
    let a = connect(&server, cfg);
    let mut files = HashMap::new();
    let mut entries = Vec::new();
    let mut total = 0u64;
    for i in 1..=files_n {
        let name = format!("Music\\Album\\{i:02} - Track {i}.flac");
        let data = payload(FILE_MB * 1024 * 1024 + i as usize * 4099, i);
        total += data.len() as u64;
        entries.push(lime_slsk::FileEntry {
            path: name.clone(),
            size: data.len() as u64,
            extension: "flac".into(),
            attrs: Vec::new(),
        });
        files.insert(name, data);
    }
    let limit = QueueLimit {
        max_files: None,
        max_bytes: None,
    };
    let _peer = LimitedPeer::start_with(&server, "up", files.clone(), limit, a.listen_port(), opts);
    let t0 = Instant::now();
    let ids = a.download_files("up", &entries, None);
    let mut events = 0usize;
    let end = t0 + Duration::from_secs(300);
    loop {
        while let Some(e) = a.try_event() {
            if let Event::Download(d) = e {
                events += 1;
                assert!(!matches!(d.state, DownloadState::Failed { .. }), "{d:?}");
            }
        }
        let ds = a.downloads();
        if ids
            .iter()
            .all(|id| ds.iter().any(|d| d.id == *id && d.state == DownloadState::Completed))
        {
            break;
        }
        assert!(Instant::now() < end, "album did not finish: {ds:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
    let secs = t0.elapsed().as_secs_f64();
    for d in a.downloads() {
        let got = std::fs::read(d.local_path.unwrap()).unwrap();
        assert!(got == files[&d.remote_path], "{} corrupted", d.remote_path);
    }
    (secs, total as f64 / 1e6 / secs, events)
}

/// The pipeline alone: receive -> write -> rename, nothing throttled.
#[test]
#[ignore]
fn album_throughput_loopback() {
    let (secs, mbs, ev) = album(10, PeerOpts::default());
    println!("THROUGHPUT loopback, 1 slot: 10 x {FILE_MB} MB in {secs:.2} s = {mbs:.0} MB/s ({ev} events)");
}

/// Internet-like uploaders: round trips between files and a per-upload
/// speed cap; what our request window lets the uploader run in parallel.
#[test]
#[ignore]
fn album_throughput_wan() {
    for (label, opts) in [
        (
            "150 ms RTT, 1 slot, 16 MB/s per upload",
            PeerOpts {
                slots: 1,
                rtt: Duration::from_millis(150),
                rate: 16 << 20,
            },
        ),
        (
            "150 ms RTT, 4 slots, 8 MB/s per upload",
            PeerOpts {
                slots: 4,
                rtt: Duration::from_millis(150),
                rate: 8 << 20,
            },
        ),
    ] {
        let (secs, mbs, ev) = album(10, opts);
        println!("THROUGHPUT {label}: 10 x {FILE_MB} MB in {secs:.2} s = {mbs:.0} MB/s ({ev} events)");
    }
}
