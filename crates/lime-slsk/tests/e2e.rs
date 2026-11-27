//! End-to-end tests against an in-process mock server and mock peers.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use common::*;
use lime_slsk::client::partial_file_path;
use lime_slsk::proto::{
    DistribMessage, FromServer, PeerInit, PeerMessage, PossibleParent, ToServer,
};
use lime_slsk::wire::read_frame;
use lime_slsk::{
    Client, ConnType, Direction, DownloadState, Error, Event, Password, ShareConfig, SharedFolder,
    UploadState,
};

const T: Duration = Duration::from_secs(15);

fn payload(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| ((i * 31 + seed as usize) % 251) as u8)
        .collect()
}

fn make_share(root: &Path) -> ShareConfig {
    let album = root.join("Artist").join("Album");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01 - Intro.flac"), payload(200_000, 1)).unwrap();
    fs::write(album.join("02 - Song Two.flac"), payload(300_123, 2)).unwrap();
    fs::write(album.join("cover.jpg"), payload(5_000, 3)).unwrap();
    ShareConfig {
        enabled: true,
        folders: vec![SharedFolder {
            path: root.to_path_buf(),
            virtual_name: Some("Lime".into()),
        }],
        ..Default::default()
    }
}

fn wait_share(c: &Client, files: usize) {
    wait_event(c, T, |e| match e {
        Event::ShareRescanned { files: f, .. } if *f == files => Some(()),
        _ => None,
    });
}

fn state_of(c: &Client, id: u64) -> DownloadState {
    c.downloads()
        .into_iter()
        .find(|d| d.id == id)
        .unwrap()
        .state
}

#[test]
fn login_rejected_with_wrong_password() {
    let server = MockServer::start();
    server.set_password("alice", "right");
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.password = Password::new("wrong");
    // Password never shows up in debug output.
    assert!(!format!("{cfg:?}").contains("wrong"));
    match Client::connect(cfg) {
        Err(Error::LoginRejected(r)) => assert_eq!(r, "INVALIDPASS"),
        other => panic!("expected rejection, got {other:?}"),
    }
}

#[test]
fn login_session_setup() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let a = connect(&server, config(&server, "alice", tmp.path()));
    wait_event(&a, T, |e| matches!(e, Event::LoggedIn { .. }).then_some(()));
    let port = a.listen_port();
    wait_until(T, || {
        let log = server.log();
        log.iter().any(|(_, m)| {
            *m == ToServer::SetWaitPort {
                port: u32::from(port),
            }
        }) && log
            .iter()
            .any(|(_, m)| matches!(m, ToServer::SetStatus { .. }))
            && log
                .iter()
                .any(|(_, m)| *m == ToServer::SharedFoldersFiles { dirs: 0, files: 0 })
            && log
                .iter()
                .any(|(_, m)| *m == ToServer::AcceptChildren(false))
    });
    // Not sharing -> not joining the distributed network by default.
    assert!(!server
        .log()
        .iter()
        .any(|(_, m)| matches!(m, ToServer::HaveNoParent(_))));
    a.shutdown();
    assert!(!a.is_connected());
}

fn full_flow(indirect: bool) {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let share_root = tmp.path().join("bob-share");
    let mut bcfg = config(&server, "bob", tmp.path());
    bcfg.share = make_share(&share_root);
    bcfg.share.banned_users = vec!["dave".into()];
    if indirect {
        server.block_direct("alice");
        server.block_direct("bob");
    }
    let b = connect(&server, bcfg);
    wait_share(&b, 3);
    let a = connect(&server, config(&server, "alice", tmp.path()));
    let c = connect(&server, config(&server, "carol", tmp.path())); // not sharing

    // Search -> results from bob only.
    let token = a.search("artist album");
    wait_until(T, || !a.search_responses(token).is_empty());
    let r = &a.search_responses(token)[0];
    assert_eq!(r.username, "bob");
    assert_eq!(r.token, token);
    assert_eq!(r.files.len(), 3);
    assert!(r.free_slot);
    assert!(r
        .files
        .iter()
        .all(|f| f.path.starts_with("Lime\\Artist\\Album\\")));
    let groups = a.grouped_results(token);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].track_count(), 2);

    // Browse the folder.
    let bt = a.browse_folder("bob", &groups[0].dir);
    let folders = wait_event(&a, T, |e| match e {
        Event::FolderContents {
            user,
            token,
            folders,
            ..
        } if user == "bob" && *token == bt => Some(folders.clone()),
        _ => None,
    });
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].files.len(), 3);

    // Download the whole folder.
    let ids = a.download_folder("bob", &folders[0], None);
    assert_eq!(ids.len(), 3);
    wait_until(Duration::from_secs(30), || {
        ids.iter()
            .all(|id| state_of(&a, *id) == DownloadState::Completed)
    });
    let dest = tmp.path().join("alice").join("complete").join("Album");
    for name in ["01 - Intro.flac", "02 - Song Two.flac", "cover.jpg"] {
        let got = fs::read(dest.join(name)).unwrap();
        let want = fs::read(share_root.join("Artist").join("Album").join(name)).unwrap();
        assert_eq!(got, want, "{name}");
    }
    for d in a.downloads() {
        assert_eq!(Some(d.bytes_done), d.size);
        assert!(d.local_path.unwrap().exists());
    }
    wait_until(T, || {
        let u = b.uploads();
        u.len() == 3 && u.iter().all(|u| u.state == UploadState::Completed)
    });
    // Incomplete dir holds no leftovers.
    let inc = tmp.path().join("alice").join("incomplete");
    assert_eq!(fs::read_dir(inc).unwrap().count(), 0);

    // Server bookkeeping from the sharer.
    let log = server.log();
    assert!(log
        .iter()
        .any(|(u, m)| u == "bob" && *m == ToServer::SharedFoldersFiles { dirs: 1, files: 3 }));
    assert!(log
        .iter()
        .any(|(u, m)| u == "bob" && matches!(m, ToServer::SendUploadSpeed(_))));
    assert!(log
        .iter()
        .any(|(u, m)| u == "bob" && *m == ToServer::HaveNoParent(true)));
    if indirect {
        // Direct addresses were unreachable, so the file connection must
        // have come through the server-relayed ConnectToPeer + PierceFirewall.
        assert!(log.iter().any(|(u, m)| u == "bob"
            && matches!(
                m,
                ToServer::ConnectToPeer {
                    conn_type: ConnType::File,
                    ..
                }
            )));
    }

    // Carol does not share: no search response, empty browse, denial.
    assert!(a
        .search_responses(token)
        .iter()
        .all(|r| r.username == "bob"));
    a.browse_user("carol");
    let list = wait_event(&a, T, |e| match e {
        Event::SharedFileList { user, folders } if user == "carol" => Some(folders.clone()),
        _ => None,
    });
    assert!(list.is_empty());
    let id = a.download("carol", "Anything\\x.flac", Some(10), None);
    wait_until(T, || {
        state_of(&a, id)
            == DownloadState::Failed {
                reason: "File not shared.".into(),
            }
    });
    assert!(c.uploads().is_empty());

    // Requests for files outside the share are denied too.
    let id = a.download("bob", "Lime\\..\\..\\secret.txt", Some(10), None);
    wait_until(T, || {
        matches!(state_of(&a, id), DownloadState::Failed { .. })
    });

    // A banned user is refused.
    let d = connect(&server, config(&server, "dave", tmp.path()));
    let id = d.download("bob", "Lime\\Artist\\Album\\cover.jpg", Some(5000), None);
    wait_until(T, || {
        state_of(&d, id)
            == DownloadState::Failed {
                reason: "Banned".into(),
            }
    });
    d.browse_user("bob");
    let list = wait_event(&d, T, |e| match e {
        Event::SharedFileList { user, folders } if user == "bob" => Some(folders.clone()),
        _ => None,
    });
    assert!(list.is_empty());

    // Turning sharing off at runtime stops answering.
    b.set_share_config(ShareConfig::default());
    wait_share(&b, 0);
    let t2 = a.search("artist album");
    std::thread::sleep(Duration::from_millis(800));
    assert!(a.search_responses(t2).is_empty());
}

#[test]
fn search_browse_download_direct() {
    full_flow(false);
}

#[test]
fn search_browse_download_indirect() {
    full_flow(true);
}

/// Raw peer: queue position, resume offset, denial + retry paths.
#[test]
fn raw_peer_queue_resume_and_denials() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let peer = TcpListener::bind("127.0.0.1:0").unwrap();
    server.add_virtual_peer("raw", peer.local_addr().unwrap());
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.max_retries = 1;
    let incomplete = cfg.incomplete_dir.clone();
    let a = connect(&server, cfg);

    let content = payload(150_000, 9);
    let path = "Share\\Album\\song.flac";
    // Pre-existing partial file -> resume from 1000.
    fs::create_dir_all(&incomplete).unwrap();
    fs::write(
        partial_file_path(&incomplete, "raw", path),
        &content[..1000],
    )
    .unwrap();

    let id = a.download("raw", path, Some(content.len() as u64), None);
    let denied = a.download("raw", "Share\\Album\\denied.flac", Some(10), None);
    let busy = a.download("raw", "Share\\Album\\busy.flac", Some(10), None);

    let (mut p, init) = accept_init(&peer);
    assert_eq!(conn_type_of(&init), Some(ConnType::Peer));
    let mut queued = Vec::new();
    while queued.len() < 3 {
        let m = PeerMessage::decode(&read_frame(&mut p, 1 << 20).unwrap()).unwrap();
        if let PeerMessage::QueueUpload { filename } = m {
            queued.push(filename);
        }
    }
    assert!(queued.contains(&path.to_string()));

    // Denials.
    p.write_all(
        &PeerMessage::UploadDenied {
            filename: "Share\\Album\\denied.flac".into(),
            reason: "Banned".into(),
        }
        .encode(),
    )
    .unwrap();
    p.write_all(
        &PeerMessage::UploadDenied {
            filename: "Share\\Album\\busy.flac".into(),
            reason: "Pending shutdown.".into(),
        }
        .encode(),
    )
    .unwrap();
    wait_until(T, || {
        state_of(&a, denied)
            == DownloadState::Failed {
                reason: "Banned".into(),
            }
    });

    // Queue place.
    p.write_all(
        &PeerMessage::PlaceInQueueResponse {
            filename: path.into(),
            place: 3,
        }
        .encode(),
    )
    .unwrap();
    wait_until(T, || {
        state_of(&a, id) == DownloadState::RemoteQueued { place: Some(3) }
    });

    // The retried "busy" request comes back; deny it for good this time.
    loop {
        let m = PeerMessage::decode(&read_frame(&mut p, 1 << 20).unwrap()).unwrap();
        if let PeerMessage::QueueUpload { filename } = m {
            if filename == "Share\\Album\\busy.flac" {
                break;
            }
        }
    }
    let busy_info = a.downloads().into_iter().find(|d| d.id == busy).unwrap();
    assert_eq!(busy_info.attempts, 1);
    p.write_all(
        &PeerMessage::UploadDenied {
            filename: "Share\\Album\\busy.flac".into(),
            reason: "File not shared.".into(),
        }
        .encode(),
    )
    .unwrap();
    wait_until(T, || {
        matches!(state_of(&a, busy), DownloadState::Failed { .. })
    });

    // Upload: TransferRequest -> TransferResponse(allowed).
    p.write_all(
        &PeerMessage::TransferRequest {
            direction: Direction::Upload,
            token: 555,
            filename: path.into(),
            size: Some(content.len() as u64),
        }
        .encode(),
    )
    .unwrap();
    loop {
        let m = PeerMessage::decode(&read_frame(&mut p, 1 << 20).unwrap()).unwrap();
        if let PeerMessage::TransferResponse { token, allowed, .. } = m {
            assert_eq!(token, 555);
            assert!(allowed);
            break;
        }
    }
    // Unknown transfer is refused.
    p.write_all(
        &PeerMessage::TransferRequest {
            direction: Direction::Upload,
            token: 556,
            filename: "Share\\never-asked.flac".into(),
            size: Some(1),
        }
        .encode(),
    )
    .unwrap();
    loop {
        let m = PeerMessage::decode(&read_frame(&mut p, 1 << 20).unwrap()).unwrap();
        if let PeerMessage::TransferResponse {
            token: 556,
            allowed,
            reason,
            ..
        } = m
        {
            assert!(!allowed);
            assert_eq!(reason.as_deref(), Some("Cancelled"));
            break;
        }
    }

    // F connection: first attempt drops mid-way.
    let port = a.listen_port();
    let mut f = TcpStream::connect(("127.0.0.1", port)).unwrap();
    f.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    f.write_all(
        &PeerInit::PeerInit {
            username: "raw".into(),
            conn_type: ConnType::File,
            token: 0,
        }
        .encode(),
    )
    .unwrap();
    f.write_all(&555u32.to_le_bytes()).unwrap();
    let mut off = [0u8; 8];
    f.read_exact(&mut off).unwrap();
    assert_eq!(u64::from_le_bytes(off), 1000, "resumed from the .part file");
    f.write_all(&content[1000..50_000]).unwrap();
    drop(f);
    wait_until(T, || {
        matches!(
            state_of(&a, id),
            DownloadState::Retrying { .. }
                | DownloadState::Queued
                | DownloadState::Requested
                | DownloadState::RemoteQueued { .. }
        )
    });

    // Second attempt: peer re-requests the transfer and resumes at 50000.
    p.write_all(
        &PeerMessage::TransferRequest {
            direction: Direction::Upload,
            token: 600,
            filename: path.into(),
            size: Some(content.len() as u64),
        }
        .encode(),
    )
    .unwrap();
    wait_until(T, || state_of(&a, id) == DownloadState::Connecting);
    let mut f = TcpStream::connect(("127.0.0.1", port)).unwrap();
    f.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    f.write_all(
        &PeerInit::PeerInit {
            username: "raw".into(),
            conn_type: ConnType::File,
            token: 0,
        }
        .encode(),
    )
    .unwrap();
    f.write_all(&600u32.to_le_bytes()).unwrap();
    f.read_exact(&mut off).unwrap();
    assert_eq!(u64::from_le_bytes(off), 50_000);
    f.write_all(&content[50_000..]).unwrap();
    // Downloader closes once complete.
    let mut rest = Vec::new();
    let _ = f.read_to_end(&mut rest);
    wait_until(T, || state_of(&a, id) == DownloadState::Completed);
    let info = a.downloads().into_iter().find(|d| d.id == id).unwrap();
    assert_eq!(fs::read(info.local_path.unwrap()).unwrap(), content);

    // Cancel a queued download and delete its partial.
    let x = a.download("raw", "Share\\Album\\x.flac", Some(10), None);
    let part = partial_file_path(&incomplete, "raw", "Share\\Album\\x.flac");
    fs::write(&part, b"12").unwrap();
    a.cancel_download(x, true);
    assert_eq!(state_of(&a, x), DownloadState::Cancelled);
    assert!(!part.exists());
    a.retry_download(x);
    assert_eq!(state_of(&a, x), DownloadState::Queued);
}

/// Distributed network: adopt a parent, answer its searches, forward to a child.
#[test]
fn distributed_parent_and_child() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let parent = TcpListener::bind("127.0.0.1:0").unwrap();
    let searcher = TcpListener::bind("127.0.0.1:0").unwrap();
    server.add_virtual_peer("searcher", searcher.local_addr().unwrap());

    let mut cfg = config(&server, "bob", tmp.path());
    cfg.share = make_share(&tmp.path().join("share"));
    cfg.accept_children = true;
    let b = connect(&server, cfg);
    wait_share(&b, 3);
    wait_until(T, || {
        server
            .log()
            .iter()
            .any(|(u, m)| u == "bob" && *m == ToServer::AcceptChildren(true))
    });

    server.send_to(
        "bob",
        &FromServer::PossibleParents(vec![PossibleParent {
            username: "papa".into(),
            ip: std::net::Ipv4Addr::LOCALHOST,
            port: u32::from(parent.local_addr().unwrap().port()),
        }]),
    );
    let (mut pc, init) = accept_init(&parent);
    assert_eq!(conn_type_of(&init), Some(ConnType::Distributed));
    pc.write_all(&DistribMessage::BranchLevel(2).encode())
        .unwrap();
    pc.write_all(&DistribMessage::BranchRoot("root".into()).encode())
        .unwrap();
    let search = DistribMessage::Search {
        unknown: 49,
        username: "searcher".into(),
        token: 4242,
        query: "song two".into(),
    };
    pc.write_all(&search.encode()).unwrap();
    wait_event(&b, T, |e| match e {
        Event::DistributedParent { user, level, root } if user == "papa" => {
            assert_eq!(*level, 2);
            assert_eq!(root, "root");
            Some(())
        }
        _ => None,
    });
    wait_until(T, || {
        let log = server.log();
        log.iter()
            .any(|(u, m)| u == "bob" && *m == ToServer::HaveNoParent(false))
            && log
                .iter()
                .any(|(u, m)| u == "bob" && *m == ToServer::BranchLevel(3))
            && log
                .iter()
                .any(|(u, m)| u == "bob" && *m == ToServer::BranchRoot("root".into()))
    });

    // Bob answers the searcher over a P connection.
    let (mut sc, init) = accept_init(&searcher);
    assert_eq!(conn_type_of(&init), Some(ConnType::Peer));
    let m = PeerMessage::decode(&read_frame(&mut sc, 1 << 20).unwrap()).unwrap();
    match m {
        PeerMessage::FileSearchResponse(r) => {
            assert_eq!(r.token, 4242);
            assert_eq!(r.username, "bob");
            assert_eq!(r.files.len(), 1);
            assert!(r.files[0].path.ends_with("02 - Song Two.flac"));
        }
        other => panic!("unexpected {other:?}"),
    }

    // A child connects; it gets level/root and forwarded searches.
    let mut child = TcpStream::connect(("127.0.0.1", b.listen_port())).unwrap();
    child
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    child
        .write_all(
            &PeerInit::PeerInit {
                username: "kid".into(),
                conn_type: ConnType::Distributed,
                token: 0,
            }
            .encode(),
        )
        .unwrap();
    let lvl = DistribMessage::decode(&read_frame(&mut child, 4096).unwrap()).unwrap();
    assert_eq!(lvl, DistribMessage::BranchLevel(3));
    let root = DistribMessage::decode(&read_frame(&mut child, 4096).unwrap()).unwrap();
    assert_eq!(root, DistribMessage::BranchRoot("root".into()));
    // Give the child registration a moment, then send another search.
    std::thread::sleep(Duration::from_millis(200));
    let s2 = DistribMessage::Search {
        unknown: 49,
        username: "someone".into(),
        token: 7,
        query: "nothing matches this".into(),
    };
    pc.write_all(&s2.encode()).unwrap();
    let fwd = read_frame(&mut child, 4096).unwrap();
    assert_eq!(DistribMessage::decode(&fwd).unwrap(), s2);

    // Losing the parent: tell the server we need a new one.
    drop(pc);
    wait_until(T, || {
        server
            .log()
            .iter()
            .filter(|(u, m)| u == "bob" && *m == ToServer::HaveNoParent(true))
            .count()
            >= 2
    });
}

#[test]
fn private_messages_are_acked() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let a = connect(&server, config(&server, "alice", tmp.path()));
    server.send_to(
        "alice",
        &FromServer::MessageUser {
            id: 99,
            timestamp: 1,
            username: "bob".into(),
            message: "hi".into(),
            is_new: true,
        },
    );
    wait_event(&a, T, |e| match e {
        Event::PrivateMessage { user, message, .. } if user == "bob" && message == "hi" => Some(()),
        _ => None,
    });
    wait_until(T, || {
        server
            .log()
            .iter()
            .any(|(u, m)| u == "alice" && *m == ToServer::MessageAcked { id: 99 })
    });
}

/// Ten-file album from a peer with a per-user queue limit; returns the
/// peer's stats once every file arrived intact.
fn album_through_queue_limit(limit: QueueLimit) -> LimitedStats {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(&server, "alice", tmp.path());
    let a = connect(&server, cfg);
    let mut files = std::collections::HashMap::new();
    let mut entries = Vec::new();
    for i in 1..=10u8 {
        let name = format!("Music\\Album\\{i:02} - Track {i}.flac");
        let data = payload(200_000 + i as usize * 1000, i);
        entries.push(lime_slsk::FileEntry {
            path: name.clone(),
            size: data.len() as u64,
            extension: "flac".into(),
            attrs: Vec::new(),
        });
        files.insert(name, data);
    }
    let peer = LimitedPeer::start(&server, "limited", files.clone(), limit, a.listen_port());
    let ids = a.download_files("limited", &entries, None);
    assert_eq!(ids.len(), 10);
    let mut saw_limited = false;
    let end = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        while let Some(e) = a.try_event() {
            if let Event::Download(d) = e {
                assert!(
                    !matches!(d.state, DownloadState::Failed { .. }),
                    "a queue limit must not fail a download: {d:?}"
                );
                if d.state == DownloadState::QueueLimited {
                    saw_limited = true;
                }
            }
        }
        if ids.iter().all(|id| state_of(&a, *id) == DownloadState::Completed) {
            break;
        }
        assert!(std::time::Instant::now() < end, "album did not finish: {:?}", a.downloads());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_limited, "the UI should see the neutral queue-limit state");
    for d in a.downloads() {
        assert_eq!(fs::read(d.local_path.unwrap()).unwrap(), files[&d.remote_path]);
    }
    let st = std::mem::take(&mut *peer.stats.lock().unwrap());
    assert_eq!(st.delivered.len(), 10);
    st
}

#[test]
fn queue_limit_too_many_megabytes_still_delivers_album() {
    // ~0.5 MB per user: two ~200 KB files at a time.
    let st = album_through_queue_limit(QueueLimit {
        max_files: None,
        max_bytes: Some(500_000),
    });
    assert!(st.too_many_megabytes >= 1, "{st:?}");
    // The window shrank after the first rejections instead of hammering.
    assert!(st.too_many_megabytes <= 4, "{st:?}");
    assert_eq!(st.too_many_files, 0);
    assert!(st.max_outstanding <= 2);
}

#[test]
fn queue_limit_too_many_files_still_delivers_album() {
    let st = album_through_queue_limit(QueueLimit {
        max_files: Some(2),
        max_bytes: None,
    });
    assert!(st.too_many_files >= 1, "{st:?}");
    assert!(st.too_many_files <= 4, "{st:?}");
    assert!(st.max_outstanding <= 2);
}

#[test]
fn queue_limit_of_one_file_still_delivers_album() {
    let st = album_through_queue_limit(QueueLimit {
        max_files: Some(1),
        max_bytes: None,
    });
    assert!(st.too_many_files >= 1, "{st:?}");
    assert!(st.too_many_files <= 6, "{st:?}");
}
