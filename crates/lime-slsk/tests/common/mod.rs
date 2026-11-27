//! In-process mock Soulseek server and helpers. Loopback only; never
//! touches the real network.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lime_slsk::proto::server::md5_hex;
use lime_slsk::proto::{DistribMessage, FromServer, ToServer};
use lime_slsk::wire::read_frame;
use lime_slsk::{Client, ClientConfig, ConnType, Password};

struct MockUser {
    writer: TcpStream,
    wait_port: u32,
}

#[derive(Default)]
struct MockState {
    users: HashMap<String, MockUser>,
    virtual_peers: HashMap<String, SocketAddr>,
    block_direct: HashSet<String>,
    /// GetPeerAddress answers this IP for the user (identity tests).
    peer_ip: HashMap<String, Ipv4Addr>,
    passwords: HashMap<String, String>,
    log: Vec<(String, ToServer)>,
}

#[derive(Clone)]
pub struct MockServer {
    pub addr: SocketAddr,
    state: Arc<Mutex<MockState>>,
}

fn closed_port() -> u32 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    drop(l);
    u32::from(p)
}

impl MockServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockState::default()));
        let s = MockServer { addr, state };
        let me = s.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let me = me.clone();
                thread::spawn(move || me.session(stream));
            }
        });
        s
    }

    pub fn set_password(&self, user: &str, pass: &str) {
        self.state
            .lock()
            .unwrap()
            .passwords
            .insert(user.into(), pass.into());
    }

    /// GetPeerAddress for `user` returns an unreachable port.
    pub fn block_direct(&self, user: &str) {
        self.state.lock().unwrap().block_direct.insert(user.into());
    }

    /// Register a raw (test-driven) peer listening at `addr`.
    pub fn add_virtual_peer(&self, user: &str, addr: SocketAddr) {
        self.state
            .lock()
            .unwrap()
            .virtual_peers
            .insert(user.into(), addr);
    }

    /// Report `ip` as `user`'s address (e.g. to make a loopback peer that
    /// claims to be `user` look like an impersonator).
    pub fn set_peer_ip(&self, user: &str, ip: Ipv4Addr) {
        self.state.lock().unwrap().peer_ip.insert(user.into(), ip);
    }

    pub fn send_to(&self, user: &str, m: &FromServer) {
        let mut st = self.state.lock().unwrap();
        if let Some(u) = st.users.get_mut(user) {
            let _ = u.writer.write_all(&m.encode());
        }
    }

    pub fn log(&self) -> Vec<(String, ToServer)> {
        self.state.lock().unwrap().log.clone()
    }

    pub fn logged_in(&self, user: &str) -> bool {
        self.state.lock().unwrap().users.contains_key(user)
    }

    pub fn wait_port(&self, user: &str) -> Option<u32> {
        self.state
            .lock()
            .unwrap()
            .users
            .get(user)
            .map(|u| u.wait_port)
    }

    fn session(&self, mut stream: TcpStream) {
        let mut me = String::new();
        while let Ok(content) = read_frame(&mut stream, 1 << 24) {
            let Ok(msg) = ToServer::decode(&content) else {
                continue;
            };
            let mut st = self.state.lock().unwrap();
            st.log.push((me.clone(), msg.clone()));
            match msg {
                ToServer::Login {
                    username, password, ..
                } => {
                    if st.passwords.get(&username).is_some_and(|p| *p != password) {
                        let _ = stream.write_all(
                            &FromServer::LoginFailure {
                                reason: "INVALIDPASS".into(),
                                detail: None,
                            }
                            .encode(),
                        );
                        return;
                    }
                    me = username.clone();
                    let _ = stream.write_all(
                        &FromServer::LoginSuccess {
                            greeting: "welcome to the mock".into(),
                            own_ip: Ipv4Addr::LOCALHOST,
                            password_md5: md5_hex(password.as_bytes()),
                            supporter: false,
                        }
                        .encode(),
                    );
                    st.users.insert(
                        username,
                        MockUser {
                            writer: stream.try_clone().unwrap(),
                            wait_port: 0,
                        },
                    );
                }
                ToServer::SetWaitPort { port } => {
                    if let Some(u) = st.users.get_mut(&me) {
                        u.wait_port = port;
                    }
                }
                ToServer::GetPeerAddress { username } => {
                    let (ip, mut port) = if let Some(u) = st.users.get(&username) {
                        (Ipv4Addr::LOCALHOST, u.wait_port)
                    } else if let Some(a) = st.virtual_peers.get(&username) {
                        (Ipv4Addr::LOCALHOST, u32::from(a.port()))
                    } else {
                        (Ipv4Addr::UNSPECIFIED, 0)
                    };
                    if st.block_direct.contains(&username) {
                        port = closed_port();
                    }
                    let ip = st.peer_ip.get(&username).copied().unwrap_or(ip);
                    let _ = stream.write_all(
                        &FromServer::GetPeerAddress {
                            username,
                            ip,
                            port,
                            obfuscation_type: 0,
                            obfuscated_port: 0,
                        }
                        .encode(),
                    );
                }
                ToServer::ConnectToPeer {
                    token,
                    username,
                    conn_type,
                } => {
                    let my_port = st.users.get(&me).map(|u| u.wait_port).unwrap_or(0);
                    let is_virtual = st.virtual_peers.contains_key(&username);
                    match st.users.get_mut(&username) {
                        Some(target) => {
                            let _ = target.writer.write_all(
                                &FromServer::ConnectToPeer {
                                    username: me.clone(),
                                    conn_type,
                                    ip: Ipv4Addr::LOCALHOST,
                                    port: my_port,
                                    token,
                                    privileged: false,
                                    obfuscation_type: 0,
                                    obfuscated_port: 0,
                                }
                                .encode(),
                            );
                        }
                        None if is_virtual => {
                            // Raw peers only accept direct connections.
                        }
                        None => {
                            let _ =
                                stream.write_all(&FromServer::CantConnectToPeer { token }.encode());
                        }
                    }
                }
                ToServer::FileSearch { token, query }
                | ToServer::WishlistSearch { token, query } => {
                    // Deliver to everyone else as if we were their parent.
                    let d = DistribMessage::Search {
                        unknown: 49,
                        username: me.clone(),
                        token,
                        query,
                    }
                    .encode();
                    let embedded = FromServer::EmbeddedMessage {
                        code: d[4],
                        message: d[5..].to_vec(),
                    }
                    .encode();
                    for (name, u) in st.users.iter_mut() {
                        if *name != me {
                            let _ = u.writer.write_all(&embedded);
                        }
                    }
                }
                _ => {}
            }
        }
        if !me.is_empty() {
            self.state.lock().unwrap().users.remove(&me);
        }
    }
}

pub fn config(server: &MockServer, user: &str, root: &Path) -> ClientConfig {
    let mut c = ClientConfig::new(user, Password::new(format!("pw-{user}")));
    c.server = server.addr.to_string();
    c.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    c.listen_port = 0;
    c.upnp = false;
    c.download_dir = root.join(user).join("complete");
    c.incomplete_dir = root.join(user).join("incomplete");
    c.retry_base = Duration::from_millis(200);
    c.connect_timeout = Duration::from_secs(2);
    c.indirect_timeout = Duration::from_secs(5);
    c
}

pub fn connect(server: &MockServer, cfg: ClientConfig) -> Client {
    let name = cfg.username.clone();
    let c = Client::connect(cfg).expect("login");
    wait_until(Duration::from_secs(5), || {
        server.wait_port(&name).is_some_and(|p| p != 0)
    });
    c
}

/// Poll `f` until true or panic after `timeout`.
pub fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("condition not met within {timeout:?}");
}

/// Wait for an event matching `f`, discarding others.
pub fn wait_event<T>(
    c: &Client,
    timeout: Duration,
    mut f: impl FnMut(&lime_slsk::Event) -> Option<T>,
) -> T {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Some(e) = c.next_event(Duration::from_millis(50)) {
            if let Some(t) = f(&e) {
                return t;
            }
        }
    }
    panic!("event not received within {timeout:?}");
}

/// Accept one connection on a raw peer listener and read its PeerInit.
pub fn accept_init(l: &TcpListener) -> (TcpStream, lime_slsk::proto::PeerInit) {
    let (mut s, _) = l.accept().unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let c = read_frame(&mut s, 4096).unwrap();
    (s, lime_slsk::proto::PeerInit::decode(&c).unwrap())
}

pub fn conn_type_of(i: &lime_slsk::proto::PeerInit) -> Option<ConnType> {
    match i {
        lime_slsk::proto::PeerInit::PeerInit { conn_type, .. } => Some(*conn_type),
        _ => None,
    }
}

// ------------------------------------------------------------------
// A raw uploading peer with a per-user queue limit (like real clients).

/// Upload queue limit of a [`LimitedPeer`].
#[derive(Debug, Clone, Copy)]
pub struct QueueLimit {
    /// Reject with "Too many files" above this many queued/active files.
    pub max_files: Option<usize>,
    /// Reject with "Too many megabytes" above this many queued/active bytes.
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Default)]
pub struct LimitedStats {
    pub too_many_files: usize,
    pub too_many_megabytes: usize,
    pub delivered: Vec<String>,
    /// Most files we ever had queued/active for the downloader at once.
    pub max_outstanding: usize,
}

#[derive(Default)]
struct LimitedState {
    /// Accepted (queued or transferring) file names, in order.
    outstanding: Vec<String>,
    queue: std::collections::VecDeque<String>,
    /// Uploads to the downloader running right now.
    active: usize,
    tokens: HashMap<u32, String>,
    next_token: u32,
    writer: Option<TcpStream>,
}

/// A peer sharing `files` that enforces `limit` per downloader and
/// uploads one file at a time to the client listening on `client_port`.
pub struct LimitedPeer {
    pub stats: Arc<Mutex<LimitedStats>>,
}

/// Upload behaviour of a [`LimitedPeer`].
#[derive(Debug, Clone, Copy)]
pub struct PeerOpts {
    /// Parallel uploads granted to one downloader (most clients: 1).
    pub slots: usize,
    /// Simulated network round trip before each upload starts (the
    /// `TransferRequest` and the `F` connection each take half of it).
    pub rtt: Duration,
    /// Per-upload speed cap in bytes/s (0 = none), like an uploader's
    /// per-transfer limit or a slow line.
    pub rate: u64,
}

impl Default for PeerOpts {
    fn default() -> Self {
        Self {
            slots: 1,
            rtt: Duration::ZERO,
            rate: 0,
        }
    }
}

impl LimitedPeer {
    pub fn start(
        server: &MockServer,
        user: &str,
        files: HashMap<String, Vec<u8>>,
        limit: QueueLimit,
        client_port: u16,
    ) -> LimitedPeer {
        Self::start_with(server, user, files, limit, client_port, PeerOpts::default())
    }

    pub fn start_with(
        server: &MockServer,
        user: &str,
        files: HashMap<String, Vec<u8>>,
        limit: QueueLimit,
        client_port: u16,
        opts: PeerOpts,
    ) -> LimitedPeer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        server.add_virtual_peer(user, listener.local_addr().unwrap());
        let stats = Arc::new(Mutex::new(LimitedStats::default()));
        let state = Arc::new(Mutex::new(LimitedState {
            next_token: 1000,
            ..Default::default()
        }));
        let files = Arc::new(files);
        let user = user.to_string();
        // Uploader: `opts.slots` files at a time.
        {
            let (state, files) = (state.clone(), files.clone());
            thread::spawn(move || loop {
                thread::sleep(Duration::from_millis(10));
                let mut st = state.lock().unwrap();
                if st.active >= opts.slots.max(1) {
                    continue;
                }
                let Some(name) = st.queue.pop_front() else {
                    continue;
                };
                st.active += 1;
                if !opts.rtt.is_zero() {
                    drop(st);
                    thread::sleep(opts.rtt / 2);
                    st = state.lock().unwrap();
                }
                st.next_token += 1;
                let token = st.next_token;
                st.tokens.insert(token, name.clone());
                let size = files[&name].len() as u64;
                let msg = lime_slsk::proto::PeerMessage::TransferRequest {
                    direction: lime_slsk::Direction::Upload,
                    token,
                    filename: name,
                    size: Some(size),
                }
                .encode();
                if let Some(w) = st.writer.as_mut() {
                    let _ = w.write_all(&msg);
                }
            });
        }
        let (st2, stats2) = (state.clone(), stats.clone());
        thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (state, stats, files, user) =
                    (st2.clone(), stats2.clone(), files.clone(), user.clone());
                thread::spawn(move || {
                    limited_session(s, state, stats, files, limit, &user, client_port, opts)
                });
            }
        });
        LimitedPeer { stats }
    }
}

#[allow(clippy::too_many_arguments)]
fn limited_session(
    mut s: TcpStream,
    state: Arc<Mutex<LimitedState>>,
    stats: Arc<Mutex<LimitedStats>>,
    files: Arc<HashMap<String, Vec<u8>>>,
    limit: QueueLimit,
    user: &str,
    client_port: u16,
    opts: PeerOpts,
) {
    use lime_slsk::proto::{PeerInit, PeerMessage};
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
    state.lock().unwrap().writer = s.try_clone().ok();
    while let Ok(frame) = read_frame(&mut s, 1 << 20) {
        let Ok(m) = PeerMessage::decode(&frame) else {
            continue;
        };
        match m {
            PeerMessage::QueueUpload { filename } => {
                let mut st = state.lock().unwrap();
                if st.outstanding.contains(&filename) {
                    continue;
                }
                let Some(data) = files.get(&filename) else {
                    let _ = s.write_all(
                        &PeerMessage::UploadDenied {
                            filename,
                            reason: "File not shared.".into(),
                        }
                        .encode(),
                    );
                    continue;
                };
                let n = st.outstanding.len();
                let bytes: u64 = st.outstanding.iter().map(|f| files[f].len() as u64).sum();
                let reason = if limit.max_files.is_some_and(|m| n + 1 > m) {
                    stats.lock().unwrap().too_many_files += 1;
                    Some("Too many files")
                } else if limit
                    .max_bytes
                    .is_some_and(|m| bytes + data.len() as u64 > m)
                {
                    stats.lock().unwrap().too_many_megabytes += 1;
                    Some("Too many megabytes")
                } else {
                    None
                };
                match reason {
                    Some(r) => {
                        let _ = s.write_all(
                            &PeerMessage::UploadDenied {
                                filename,
                                reason: r.into(),
                            }
                            .encode(),
                        );
                    }
                    None => {
                        st.outstanding.push(filename.clone());
                        st.queue.push_back(filename);
                        let mut sx = stats.lock().unwrap();
                        sx.max_outstanding = sx.max_outstanding.max(st.outstanding.len());
                    }
                }
            }
            PeerMessage::TransferResponse { token, allowed, .. } => {
                let name = state.lock().unwrap().tokens.remove(&token);
                let Some(name) = name else {
                    continue;
                };
                if !allowed {
                    let mut st = state.lock().unwrap();
                    st.outstanding.retain(|f| *f != name);
                    st.active -= 1;
                    continue;
                }
                let (state, stats, files, user) =
                    (state.clone(), stats.clone(), files.clone(), user.to_string());
                thread::spawn(move || {
                    thread::sleep(opts.rtt / 2);
                    let ok = send_file(client_port, &user, token, &files[&name], opts.rate);
                    let mut st = state.lock().unwrap();
                    if ok {
                        st.outstanding.retain(|f| *f != name);
                        stats.lock().unwrap().delivered.push(name);
                    } else {
                        st.queue.push_back(name);
                    }
                    st.active -= 1;
                });
            }
            _ => {}
        }
    }
}

fn send_file(port: u16, user: &str, token: u32, data: &[u8], rate: u64) -> bool {
    use std::io::Read;
    let Ok(mut f) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = f.set_read_timeout(Some(Duration::from_secs(10)));
    let init = lime_slsk::proto::PeerInit::PeerInit {
        username: user.into(),
        conn_type: ConnType::File,
        token: 0,
    }
    .encode();
    if f.write_all(&init).is_err() || f.write_all(&token.to_le_bytes()).is_err() {
        return false;
    }
    let mut off = [0u8; 8];
    if f.read_exact(&mut off).is_err() {
        return false;
    }
    let off = u64::from_le_bytes(off) as usize;
    let rest = &data[off.min(data.len())..];
    if rate == 0 {
        if f.write_all(rest).is_err() {
            return false;
        }
    } else {
        let t0 = Instant::now();
        let mut sent = 0usize;
        for c in rest.chunks(64 * 1024) {
            if f.write_all(c).is_err() {
                return false;
            }
            sent += c.len();
            let due = Duration::from_secs_f64(sent as f64 / rate as f64);
            if let Some(w) = due.checked_sub(t0.elapsed()) {
                thread::sleep(w);
            }
        }
    }
    // The downloader closes once it has everything.
    let mut rest = Vec::new();
    let _ = f.read_to_end(&mut rest);
    true
}
