//! Browsing against mock peers (loopback only): folder contents, token and
//! path-case quirks, the share-list fallback, stale connections, offline /
//! unreachable / silent users.

mod common;

use std::fs;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use lime_slsk::proto::{PeerInit, PeerMessage};
use lime_slsk::wire::read_frame;
use lime_slsk::{BrowseError, Client, ConnType, Event, FileEntry, Folder, ShareConfig, SharedFolder};

const T: Duration = Duration::from_secs(20);

fn fe(name: &str, size: u64) -> FileEntry {
    FileEntry {
        path: name.into(),
        size,
        extension: String::new(),
        attrs: vec![(1, 200), (4, 44_100), (5, 16)],
    }
}

/// What a raw peer shares: an album with a CD2 subfolder plus another album.
fn raw_share() -> Vec<Folder> {
    vec![
        Folder {
            path: "@@raw\\Music\\Artist\\Album".into(),
            files: vec![fe("01 - A.flac", 1000), fe("02 - B.flac", 2000)],
        },
        Folder {
            path: "@@raw\\Music\\Artist\\Album\\CD2".into(),
            files: vec![fe("01 - C.flac", 3000)],
        },
        Folder {
            path: "@@raw\\Music\\Other\\Album".into(),
            files: vec![fe("x.flac", 10)],
        },
    ]
}

/// A test-driven peer: for the `n`-th incoming `P` connection and each
/// message it receives, `answer` returns frames to send, or `None` to drop
/// the connection.
type Answer = dyn Fn(usize, &PeerMessage) -> Option<Vec<Vec<u8>>> + Send + Sync;

struct RawPeer {
    received: Arc<Mutex<Vec<PeerMessage>>>,
}

impl RawPeer {
    fn start(server: &MockServer, user: &str, answer: Box<Answer>) -> RawPeer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        server.add_virtual_peer(user, listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let answer: Arc<Answer> = Arc::from(answer);
        let rec = received.clone();
        thread::spawn(move || {
            for (n, s) in listener.incoming().flatten().enumerate() {
                let (answer, rec) = (answer.clone(), rec.clone());
                thread::spawn(move || raw_session(s, n, &*answer, &rec));
            }
        });
        RawPeer { received }
    }

    fn got(&self) -> Vec<PeerMessage> {
        self.received.lock().unwrap().clone()
    }
}

fn raw_session(mut s: TcpStream, n: usize, answer: &Answer, rec: &Mutex<Vec<PeerMessage>>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    let Ok(c) = read_frame(&mut s, 4096) else {
        return;
    };
    if !matches!(
        PeerInit::decode(&c),
        Ok(PeerInit::PeerInit {
            conn_type: ConnType::Peer,
            ..
        })
    ) {
        return;
    }
    while let Ok(frame) = read_frame(&mut s, 1 << 20) {
        let Ok(m) = PeerMessage::decode(&frame) else {
            continue;
        };
        rec.lock().unwrap().push(m.clone());
        match answer(n, &m) {
            Some(frames) => {
                for f in frames {
                    let _ = s.write_all(&f);
                }
            }
            None => {
                let _ = s.shutdown(std::net::Shutdown::Both);
                return;
            }
        }
    }
}

fn share_list_frame() -> Vec<u8> {
    PeerMessage::SharedFileListResponse {
        folders: raw_share(),
        private_folders: vec![],
    }
    .encode()
}

fn alice(server: &MockServer, tmp: &std::path::Path) -> Client {
    let mut cfg = config(server, "alice", tmp);
    cfg.connect_timeout = Duration::from_secs(1);
    cfg.indirect_timeout = Duration::from_secs(2);
    cfg.browse_timeout = Duration::from_secs(1);
    cfg.share_list_timeout = Duration::from_secs(2);
    connect(server, cfg)
}

enum Outcome {
    Contents { folder: String, folders: Vec<Folder> },
    Failed(BrowseError),
}

fn outcome(c: &Client, user: &str, token: u32) -> Outcome {
    wait_event(c, T, |e| match e {
        Event::FolderContents {
            user: u,
            token: t,
            folder,
            folders,
        } if u == user && *t == token => Some(Outcome::Contents {
            folder: folder.clone(),
            folders: folders.clone(),
        }),
        Event::BrowseFailed {
            user: u,
            token: t,
            error,
            ..
        } if u == user && *t == token => Some(Outcome::Failed(*error)),
        _ => None,
    })
}

fn contents(c: &Client, user: &str, token: u32) -> (String, Vec<Folder>) {
    match outcome(c, user, token) {
        Outcome::Contents { folder, folders } => (folder, folders),
        Outcome::Failed(e) => panic!("browse failed: {e}"),
    }
}

fn failure(c: &Client, user: &str, token: u32) -> BrowseError {
    match outcome(c, user, token) {
        Outcome::Failed(e) => e,
        Outcome::Contents { .. } => panic!("expected a failure"),
    }
}

#[test]
fn folder_contents_from_a_sharing_client() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("bob-share");
    let album = root.join("Artist").join("Album");
    fs::create_dir_all(album.join("CD2")).unwrap();
    fs::write(album.join("01.flac"), vec![1u8; 100]).unwrap();
    fs::write(album.join("CD2").join("02.flac"), vec![2u8; 200]).unwrap();
    let mut bcfg = config(&server, "bob", tmp.path());
    bcfg.share = ShareConfig {
        enabled: true,
        folders: vec![SharedFolder {
            path: root.clone(),
            virtual_name: Some("Lime".into()),
        }],
        ..Default::default()
    };
    let b = connect(&server, bcfg);
    wait_event(&b, T, |e| {
        matches!(e, Event::ShareRescanned { files: 2, .. }).then_some(())
    });
    let a = alice(&server, tmp.path());

    let t = a.browse_folder("bob", "Lime\\Artist\\Album");
    let (folder, folders) = contents(&a, "bob", t);
    assert_eq!(folder, "Lime\\Artist\\Album");
    let paths: Vec<&str> = folders.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["Lime\\Artist\\Album", "Lime\\Artist\\Album\\CD2"]);
    assert_eq!(folders[1].files[0].path, "02.flac");

    // Another case: still found (our own client matches case-insensitively).
    let t = a.browse_folder("bob", "lime\\artist\\ALBUM\\cd2");
    let (folder, folders) = contents(&a, "bob", t);
    assert_eq!(folder, "lime\\artist\\ALBUM\\cd2");
    assert_eq!(folders.len(), 1);

    // Whole share.
    let t = a.browse_user("bob");
    let list = wait_event(&a, T, |e| match e {
        Event::SharedFileList { user, folders } if user == "bob" => Some(folders.clone()),
        Event::BrowseFailed { token, error, .. } if *token == t => panic!("{error}"),
        _ => None,
    });
    assert_eq!(list.len(), 2);
}

#[test]
fn answer_with_other_token_and_case_is_routed_to_the_request() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let peer = RawPeer::start(
        &server,
        "quirky",
        Box::new(|_, m| match m {
            PeerMessage::FolderContentsRequest { folder, .. } => Some(vec![
                // Token 0 and the folder in upper case.
                PeerMessage::FolderContentsResponse {
                    token: 0,
                    folder: folder.to_uppercase(),
                    folders: raw_share()[..2].to_vec(),
                }
                .encode(),
            ]),
            _ => Some(vec![]),
        }),
    );
    let a = alice(&server, tmp.path());
    let dir = "@@raw\\Music\\Artist\\Album";
    let t = a.browse_folder("quirky", dir);
    let (folder, folders) = contents(&a, "quirky", t);
    assert_eq!(folder, dir);
    assert_eq!(folders.len(), 2);
    // The folder went out exactly as given.
    assert!(peer.got().contains(&PeerMessage::FolderContentsRequest {
        token: t,
        folder: dir.into()
    }));
}

#[test]
fn peer_ignoring_folder_request_falls_back_to_share_list() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let peer = RawPeer::start(
        &server,
        "oldclient",
        Box::new(|_, m| match m {
            PeerMessage::GetShareFileList => Some(vec![share_list_frame()]),
            _ => Some(vec![]), // FolderContentsRequest: silence
        }),
    );
    let a = alice(&server, tmp.path());
    let started = Instant::now();
    // Different case than the share: cut out of the list anyway.
    let t = a.browse_folder("oldclient", "@@raw\\music\\artist\\album");
    let (folder, folders) = contents(&a, "oldclient", t);
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert_eq!(folder, "@@raw\\music\\artist\\album");
    let paths: Vec<&str> = folders.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        ["@@raw\\Music\\Artist\\Album", "@@raw\\Music\\Artist\\Album\\CD2"]
    );
    let got = peer.got();
    assert!(matches!(got[0], PeerMessage::FolderContentsRequest { .. }));
    assert!(got.contains(&PeerMessage::GetShareFileList));

    // A folder the share list does not have: a clear failure.
    let t = a.browse_folder("oldclient", "@@raw\\Nope");
    assert_eq!(failure(&a, "oldclient", t), BrowseError::NotShared);
}

#[test]
fn empty_folder_answer_falls_back_at_once() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    RawPeer::start(
        &server,
        "strict",
        Box::new(|_, m| match m {
            PeerMessage::FolderContentsRequest { token, folder } => Some(vec![
                PeerMessage::FolderContentsResponse {
                    token: *token,
                    folder: folder.clone(),
                    folders: vec![],
                }
                .encode(),
            ]),
            PeerMessage::GetShareFileList => Some(vec![share_list_frame()]),
            _ => Some(vec![]),
        }),
    );
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.browse_timeout = Duration::from_secs(30);
    let a = connect(&server, cfg);
    let started = Instant::now();
    let t = a.browse_folder("strict", "@@raw\\Music\\Other\\Album");
    let (_, folders) = contents(&a, "strict", t);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].files[0].path, "x.flac");
}

#[test]
fn stale_connection_is_retried_on_a_fresh_one() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let peer = RawPeer::start(
        &server,
        "flaky",
        Box::new(|n, m| match (n, m) {
            // First connection: takes the request and hangs up.
            (0, _) => None,
            (_, PeerMessage::FolderContentsRequest { token, folder }) => Some(vec![
                PeerMessage::FolderContentsResponse {
                    token: *token,
                    folder: folder.clone(),
                    folders: raw_share()[..1].to_vec(),
                }
                .encode(),
            ]),
            _ => Some(vec![]),
        }),
    );
    let mut cfg = config(&server, "alice", tmp.path());
    cfg.browse_timeout = Duration::from_secs(30);
    let a = connect(&server, cfg);
    let t = a.browse_folder("flaky", "@@raw\\Music\\Artist\\Album");
    let (_, folders) = contents(&a, "flaky", t);
    assert_eq!(folders[0].files.len(), 2);
    let requests = peer
        .got()
        .iter()
        .filter(|m| matches!(m, PeerMessage::FolderContentsRequest { .. }))
        .count();
    assert_eq!(requests, 2);
}

#[test]
fn offline_user_fails_at_once() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let a = alice(&server, tmp.path());
    let started = Instant::now();
    let t = a.browse_folder("nobody", "@@x\\Music");
    assert_eq!(failure(&a, "nobody", t), BrowseError::Offline);
    assert!(started.elapsed() < Duration::from_secs(2));
    let t = a.browse_user("nobody");
    assert_eq!(failure(&a, "nobody", t), BrowseError::Offline);
    // The server session is unaffected.
    thread::sleep(Duration::from_secs(6));
    assert!(a.is_connected());
}

#[test]
fn unreachable_user_times_out() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    // Registered, but nothing listens there and the indirect request is
    // never answered.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    server.add_virtual_peer("firewalled", l.local_addr().unwrap());
    drop(l);
    let a = alice(&server, tmp.path());
    let started = Instant::now();
    let t = a.browse_folder("firewalled", "@@x\\Music");
    assert_eq!(failure(&a, "firewalled", t), BrowseError::Unreachable);
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn silent_peer_gives_no_response() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let peer = RawPeer::start(&server, "silent", Box::new(|_, _| Some(vec![])));
    let a = alice(&server, tmp.path());
    let started = Instant::now();
    let t = a.browse_folder("silent", "@@x\\Music");
    assert_eq!(failure(&a, "silent", t), BrowseError::NoResponse);
    // browse_timeout (1 s) + share_list_timeout (2 s).
    assert!(started.elapsed() >= Duration::from_secs(3));
    assert!(peer.got().contains(&PeerMessage::GetShareFileList));
}
