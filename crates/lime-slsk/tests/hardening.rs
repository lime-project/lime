//! Network hardening regressions (loopback only): unsolicited answers
//! (N-1), connection caps and handshake timeout (N-2), uploader-declared
//! sizes (N-3) and peer identity checks (N-4).

mod common;

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use lime_slsk::proto::{PeerInit, PeerMessage};
use lime_slsk::wire::read_frame;
use lime_slsk::{Client, ConnType, Direction, DownloadState, Event, FileEntry, Folder};

const PATH: &str = "@@x\\Music\\Album\\01 - A.flac";

fn alice(server: &MockServer, tmp: &std::path::Path, tweak: impl FnOnce(&mut lime_slsk::ClientConfig)) -> Client {
    let mut cfg = config(server, "alice", tmp);
    cfg.connect_timeout = Duration::from_secs(1);
    cfg.indirect_timeout = Duration::from_secs(2);
    cfg.verify_timeout = Duration::from_secs(3);
    tweak(&mut cfg);
    connect(server, cfg)
}

/// A listener posing as `user`'s address that accepts and holds connections.
fn sink_peer(server: &MockServer, user: &str) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    server.add_virtual_peer(user, l.local_addr().unwrap());
    thread::spawn(move || {
        let mut held = Vec::new();
        for s in l.incoming().flatten() {
            held.push(s);
        }
    });
}

/// Connect to alice directly, claiming to be `user`.
fn claim(c: &Client, user: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", c.listen_port())).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(
        &PeerInit::PeerInit {
            username: user.into(),
            conn_type: ConnType::Peer,
            token: 0,
        }
        .encode(),
    )
    .unwrap();
    s
}

fn transfer_request(token: u32, size: u64) -> Vec<u8> {
    PeerMessage::TransferRequest {
        direction: Direction::Upload,
        token,
        filename: PATH.into(),
        size: Some(size),
    }
    .encode()
}

/// Next peer message on `s`, or `None` once alice closed the connection.
fn next_msg(s: &mut TcpStream) -> Option<PeerMessage> {
    read_frame(s, 1 << 20).ok().map(|f| PeerMessage::decode(&f).unwrap())
}

/// Next `TransferResponse`, skipping requests alice sends meanwhile.
fn next_transfer_response(s: &mut TcpStream) -> Option<PeerMessage> {
    loop {
        match next_msg(s)? {
            m @ PeerMessage::TransferResponse { .. } => return Some(m),
            _ => continue,
        }
    }
}

fn state_of(c: &Client, id: u64) -> DownloadState {
    c.downloads().into_iter().find(|d| d.id == id).unwrap().state
}

/// Queue a download from `user` and wait until it was requested.
fn requested(c: &Client, user: &str, size: u64) -> u64 {
    let id = c.download(user, PATH, Some(size), None);
    wait_until(Duration::from_secs(10), || {
        matches!(
            state_of(c, id),
            DownloadState::Requested | DownloadState::RemoteQueued { .. } | DownloadState::Retrying { .. }
        )
    });
    id
}

/// N-4 + N-3: a peer at the server-reported address is believed; the
/// uploader can't change the size we got from the listing.
#[test]
fn verified_peer_transfer_and_size_mismatch() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    sink_peer(&server, "bob");
    let c = alice(&server, tmp.path(), |_| {});
    let id = requested(&c, "bob", 100);

    // Different size than the listing: refused, download failed.
    let mut s = claim(&c, "bob");
    s.write_all(&transfer_request(11, 1_000_000)).unwrap();
    match next_transfer_response(&mut s) {
        Some(PeerMessage::TransferResponse { token: 11, allowed, .. }) => assert!(!allowed),
        o => panic!("{o:?}"),
    }
    wait_until(Duration::from_secs(5), || matches!(state_of(&c, id), DownloadState::Failed { .. }));

    // Same size: accepted.
    c.retry_download(id);
    wait_until(Duration::from_secs(10), || {
        matches!(state_of(&c, id), DownloadState::Requested | DownloadState::RemoteQueued { .. } | DownloadState::Retrying { .. })
    });
    s.write_all(&transfer_request(12, 100)).unwrap();
    match next_transfer_response(&mut s) {
        Some(PeerMessage::TransferResponse { token: 12, allowed, .. }) => assert!(allowed),
        o => panic!("{o:?}"),
    }
    assert_eq!(state_of(&c, id), DownloadState::Connecting);
    let d = c.downloads().into_iter().find(|d| d.id == id).unwrap();
    assert_eq!(d.size, Some(100));
}

/// N-4: a direct connection from an address the server doesn't report for
/// the claimed user is dropped before anything it says is acted on.
#[test]
fn impersonator_is_ignored() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    sink_peer(&server, "victim");
    // The real "victim" is elsewhere; our loopback socket is an impostor.
    server.set_peer_ip("victim", Ipv4Addr::new(10, 123, 45, 67));
    let c = alice(&server, tmp.path(), |_| {});
    let id = c.download("victim", PATH, Some(100), None);
    wait_until(Duration::from_secs(10), || state_of(&c, id) != DownloadState::Queued);

    let mut s = claim(&c, "victim");
    s.write_all(&transfer_request(5, 100)).unwrap();
    s.write_all(
        &PeerMessage::UploadDenied {
            filename: PATH.into(),
            reason: "File not shared.".into(),
        }
        .encode(),
    )
    .unwrap();
    // Alice closes the connection without answering.
    assert!(next_msg(&mut s).is_none(), "impostor must get no answer");
    thread::sleep(Duration::from_millis(300));
    let st = state_of(&c, id);
    assert!(
        !matches!(st, DownloadState::Connecting | DownloadState::Transferring | DownloadState::Failed { .. }),
        "{st:?}"
    );
}

/// N-4: a transfer for a file we never asked the user for is refused.
#[test]
fn transfer_for_unrequested_file_refused() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    sink_peer(&server, "bob");
    let c = alice(&server, tmp.path(), |_| {});
    let mut s = claim(&c, "bob");
    s.write_all(&transfer_request(9, 100)).unwrap();
    match next_transfer_response(&mut s) {
        Some(PeerMessage::TransferResponse { token: 9, allowed, .. }) => assert!(!allowed),
        o => panic!("{o:?}"),
    }
    assert!(c.downloads().is_empty());
}

/// N-1: share lists / folder contents nobody asked for never reach the UI
/// (and a compressed bomb is skipped without being inflated).
#[test]
fn unsolicited_share_list_is_dropped() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    sink_peer(&server, "bob");
    let c = alice(&server, tmp.path(), |_| {});
    let mut s = claim(&c, "bob");
    // ~1 GiB of zeros behind a tiny frame.
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(&(u32::MAX / 16).to_le_bytes()).unwrap();
    let zeros = vec![0u8; 1 << 20];
    for _ in 0..1024 {
        e.write_all(&zeros).unwrap();
    }
    let z = e.finish().unwrap();
    let mut bomb = ((z.len() + 4) as u32).to_le_bytes().to_vec();
    bomb.extend_from_slice(&5u32.to_le_bytes());
    bomb.extend_from_slice(&z);
    let t = Instant::now();
    s.write_all(&bomb).unwrap();
    let list = PeerMessage::SharedFileListResponse {
        folders: vec![Folder {
            path: "@@x\\Music\\Album".into(),
            files: vec![FileEntry {
                path: "01.flac".into(),
                size: 1,
                ..Default::default()
            }],
        }],
        private_folders: vec![],
    };
    s.write_all(&list.encode()).unwrap();
    s.write_all(
        &PeerMessage::FolderContentsResponse {
            token: 1,
            folder: "@@x\\Music\\Album".into(),
            folders: vec![],
        }
        .encode(),
    )
    .unwrap();
    // The connection stays usable: a request still gets an answer.
    s.write_all(&PeerMessage::UserInfoRequest.encode()).unwrap();
    match next_msg(&mut s) {
        Some(PeerMessage::UserInfoResponse(_)) => {}
        o => panic!("{o:?}"),
    }
    assert!(t.elapsed() < Duration::from_secs(5));
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if let Some(e) = c.next_event(Duration::from_millis(50)) {
            assert!(
                !matches!(e, Event::SharedFileList { .. } | Event::FolderContents { .. }),
                "unsolicited listing reached the UI: {e:?}"
            );
        }
    }
}

fn closed_within(s: &mut TcpStream, limit: Duration) -> bool {
    s.set_read_timeout(Some(limit)).unwrap();
    let mut b = [0u8; 16];
    match s.read(&mut b) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
    }
}

/// N-2: per-IP cap and handshake timeout.
#[test]
fn connection_caps_and_handshake_timeout() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let c = alice(&server, tmp.path(), |cfg| {
        cfg.max_connections_per_ip = 2;
        cfg.handshake_timeout = Duration::from_secs(2);
    });
    let port = c.listen_port();
    let mut a = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut b = TcpStream::connect(("127.0.0.1", port)).unwrap();
    thread::sleep(Duration::from_millis(200));
    // Third one from the same address: closed at once.
    let mut x = TcpStream::connect(("127.0.0.1", port)).unwrap();
    assert!(closed_within(&mut x, Duration::from_millis(1500)), "over the per-IP cap");
    // The silent ones: alive for now, closed after the handshake timeout.
    assert!(!closed_within(&mut a, Duration::from_millis(300)));
    assert!(closed_within(&mut a, Duration::from_secs(5)), "handshake timeout");
    assert!(closed_within(&mut b, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(200));
    // Slots are released again.
    let mut y = TcpStream::connect(("127.0.0.1", port)).unwrap();
    assert!(!closed_within(&mut y, Duration::from_millis(500)));
}
