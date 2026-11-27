//! Search behaviour against the in-process mock server: what goes over
//! the wire, the search rate limit, the wishlist at the server's interval,
//! dropping results that don't match the query, and closing connections
//! that only delivered results.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use lime_slsk::proto::{FromServer, PeerInit, PeerMessage, ToServer};
use lime_slsk::{ConnType, Event, FileEntry, SearchResponse, ShareConfig, SharedFolder};

const T: Duration = Duration::from_secs(15);

fn share(root: &Path) -> ShareConfig {
    for (dir, files) in [
        ("Quiet Harbour", &["01 - Tidewater.flac", "02 - Undertow.flac"][..]),
        ("Quiet Harbour (Live)", &["01 - Tidewater.flac"][..]),
    ] {
        let d = root.join("Northern Lights").join(dir);
        fs::create_dir_all(&d).unwrap();
        for f in files {
            fs::write(d.join(f), vec![7u8; 1000]).unwrap();
        }
    }
    ShareConfig {
        enabled: true,
        folders: vec![SharedFolder { path: root.to_path_buf(), virtual_name: Some("Music".into()) }],
        ..Default::default()
    }
}

fn sent_searches(server: &MockServer, user: &str) -> Vec<String> {
    server
        .log()
        .into_iter()
        .filter(|(u, _)| u == user)
        .filter_map(|(_, m)| match m {
            ToServer::FileSearch { query, .. } => Some(query),
            _ => None,
        })
        .collect()
}

#[test]
fn query_goes_out_clean_and_filters_stay_local() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let a = connect(&server, config(&server, "alice", tmp.path()));
    let t = a.search("Northern-Lights: Quiet Harbour (2019) -live bitrate>=320 ext:flac");
    wait_until(T, || !sent_searches(&server, "alice").is_empty());
    assert_eq!(sent_searches(&server, "alice"), vec!["Northern Lights Quiet Harbour 2019 -live"]);
    assert!(a.search_stats(t).is_some());
    // Nothing to look for: not sent at all.
    a.search("-live ext:flac");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(sent_searches(&server, "alice").len(), 1);
}

#[test]
fn search_rate_limit_queues_instead_of_flooding() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.search_limit = 2;
    cfg.search_window = Duration::from_secs(2);
    cfg.search_gap = Duration::from_millis(0);
    let a = connect(&server, cfg);
    let start = Instant::now();
    a.search("one");
    a.search("two");
    let t3 = a.search("three");
    let t4 = a.search("four");
    let wait = wait_event(&a, T, |e| match e {
        Event::SearchQueued { token, wait } if *token == t3 => Some(*wait),
        _ => None,
    });
    assert!(wait > Duration::from_millis(1000), "{wait:?}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sent_searches(&server, "alice"), vec!["one", "two"]);
    assert!(a.search_stats(t3).unwrap().queued);
    // Ended while waiting: never sent.
    a.end_search(t4);
    wait_until(T, || sent_searches(&server, "alice").len() == 3);
    assert!(start.elapsed() >= Duration::from_millis(1900));
    assert_eq!(sent_searches(&server, "alice")[2], "three");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(sent_searches(&server, "alice").len(), 3);
}

#[test]
fn wishlist_follows_server_interval() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let mut bcfg = config(&server, "bob", tmp.path());
    bcfg.share = share(&tmp.path().join("share"));
    let b = connect(&server, bcfg);
    wait_event(&b, T, |e| matches!(e, Event::ShareRescanned { files: 3, .. }).then_some(()));
    let a = connect(&server, config(&server, "alice", tmp.path()));
    let wish = a.add_wish("quiet harbour -live");
    assert_eq!(a.add_wish("Quiet Harbour -live"), wish);
    assert_eq!(a.wishlist().len(), 1);
    // No interval from the server yet: nothing is searched.
    std::thread::sleep(Duration::from_millis(1200));
    let wished = |s: &MockServer| {
        s.log()
            .into_iter()
            .filter(|(u, m)| u == "alice" && matches!(m, ToServer::WishlistSearch { .. }))
            .count()
    };
    assert_eq!(wished(&server), 0);
    server.send_to("alice", &FromServer::WishlistInterval(1));
    wait_event(&a, T, |e| matches!(e, Event::WishlistInterval { secs: 1 }).then_some(()));
    assert_eq!(a.wishlist_interval(), Some(Duration::from_secs(1)));
    let (term, tok) = wait_event(&a, T, |e| match e {
        Event::WishlistSearched { term, token } => Some((term.clone(), *token)),
        _ => None,
    });
    assert_eq!((term.as_str(), tok), ("quiet harbour -live", wish));
    let r = wait_event(&a, T, |e| match e {
        Event::SearchResponse { token, response } if *token == wish => Some(response.clone()),
        _ => None,
    });
    assert_eq!(r.username, "bob");
    assert!(r.files.iter().all(|f| !f.path.contains("Live")), "{:?}", r.files);
    // About one wish search per interval, not more.
    std::thread::sleep(Duration::from_millis(2500));
    let n = wished(&server);
    assert!((2..=5).contains(&n), "{n}");
    a.set_wishlist(&[]);
    assert!(a.wishlist().is_empty());
}

fn file(path: &str) -> FileEntry {
    FileEntry { path: path.into(), size: 1000, extension: String::new(), attrs: vec![(0, 320)] }
}

/// A peer that answers with whatever it likes, over a direct connection.
fn raw_answer(port: u16, user: &str, token: u32, paths: &[&str]) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(&PeerInit::PeerInit { username: user.into(), conn_type: ConnType::Peer, token: 0 }.encode()).unwrap();
    let r = SearchResponse {
        username: user.into(),
        token,
        files: paths.iter().map(|p| file(p)).collect(),
        free_slot: true,
        avg_speed: 1000,
        queue_length: 0,
        private_files: vec![],
    };
    s.write_all(&PeerMessage::FileSearchResponse(r).encode()).unwrap();
    s
}

#[test]
fn wrong_results_dropped_duplicates_merged_connection_closed() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.search_linger = Duration::from_millis(500);
    let a = connect(&server, cfg);
    let t = a.search("quiet harbour -live");
    let mut s = raw_answer(
        a.listen_port(),
        "sloppy",
        t,
        &["M\\Quiet Harbour\\01.mp3", "M\\Quiet Harbour Live\\01.mp3", "M\\Something Else\\01.mp3"],
    );
    let r = wait_event(&a, T, |e| match e {
        Event::SearchResponse { token, response } if *token == t => Some(response.clone()),
        _ => None,
    });
    assert_eq!(r.files.len(), 1);
    assert_eq!(r.files[0].path, "M\\Quiet Harbour\\01.mp3");
    let st = a.search_stats(t).unwrap();
    assert_eq!((st.users, st.files, st.mismatched), (1, 1, 2));
    // The connection only delivered results: closed shortly after.
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = [0u8; 16];
    let started = Instant::now();
    let n = s.read(&mut buf).unwrap_or(0);
    assert_eq!(n, 0);
    assert!(started.elapsed() < Duration::from_secs(4));
    // The same user again: only the new file is added, one entry per user.
    let _s2 = raw_answer(a.listen_port(), "sloppy", t, &["M\\Quiet Harbour\\01.mp3", "M\\Quiet Harbour\\02.mp3"]);
    wait_until(T, || a.search_stats(t).unwrap().files == 2);
    let rs = a.search_responses(t);
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].files.len(), 2);
}

#[test]
fn result_cap_stops_collecting() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.max_search_results = 3;
    let a = connect(&server, cfg);
    let t = a.search("harbour");
    let _s = raw_answer(a.listen_port(), "p1", t, &["harbour\\1.mp3", "harbour\\2.mp3"]);
    wait_until(T, || a.search_stats(t).unwrap().files == 2);
    let _s = raw_answer(a.listen_port(), "p2", t, &["harbour\\3.mp3", "harbour\\4.mp3"]);
    wait_until(T, || a.search_stats(t).unwrap().capped);
    assert_eq!(a.search_stats(t).unwrap().files, 3);
    let _s = raw_answer(a.listen_port(), "p3", t, &["harbour\\5.mp3"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(a.search_stats(t).unwrap().users, 2);
}
