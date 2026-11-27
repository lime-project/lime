//! Client internals: server session, listener, peer connection
//! establishment (direct + indirect), peer/distributed message handling,
//! and the periodic ticker.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::transfer::{Download, RateLimiter, Upload, UserWindow};
use super::{ClientConfig, Event, UploadState};
use crate::error::{Error, Result};
use crate::model::{ConnType, Direction, SearchResponse, UserInfo, UserStatus};
use crate::query::SearchQuery;
use crate::results::{ResultSet, SearchStats};
use crate::throttle::SearchThrottle;
use crate::wishlist::Wishlist;
use crate::proto::peer::{code as pcode, reason};
use crate::proto::{DistribMessage, FromServer, PeerInit, PeerMessage, ToServer};
use crate::share::{ShareConfig, ShareIndex};
use crate::wire::{frame_u8, read_frame, read_frame_routed, Route, MAX_PEER_FRAME, MAX_SERVER_FRAME};

/// How long a server-reported peer address is trusted for identity checks.
const ADDR_TTL: Duration = Duration::from_secs(600);
/// A cached address that doesn't match is re-asked if older than this.
const ADDR_RECHECK: Duration = Duration::from_secs(30);
/// Most cached peer addresses.
const ADDR_CACHE_MAX: usize = 4096;

/// One registered, writable connection.
pub(crate) struct Conn {
    pub id: u64,
    pub user: String,
    stream: Mutex<TcpStream>,
}

impl Conn {
    pub fn send(&self, frame: &[u8]) -> io::Result<()> {
        let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        s.write_all(frame)?;
        s.flush()
    }
    pub fn close(&self) {
        let s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.shutdown(Shutdown::Both);
    }
}

/// What to do with a connection once it is established.
#[derive(Debug, Clone)]
pub(crate) enum Purpose {
    Peer,
    UploadFile { upload_id: u64 },
    Distrib,
}

#[derive(Debug)]
pub(crate) struct PendingConnect {
    user: String,
    kind: ConnType,
    purpose: Purpose,
    since: Instant,
    direct_failed: bool,
    indirect_failed: bool,
}

pub(crate) enum PeerSlot {
    Connecting { queue: Vec<Vec<u8>> },
    Connected(Arc<Conn>),
}

pub(crate) struct Parent {
    conn: Arc<Conn>,
}

pub(crate) enum SearchScope {
    Global,
    User(String),
    Room(String),
    Wishlist,
}

#[derive(Default)]
pub(crate) struct State {
    /// Results per search token (normal searches and wishes).
    pub searches: HashMap<u32, ResultSet>,
    /// Searches waiting for the rate limit (token, message).
    pub search_queue: VecDeque<(u32, ToServer)>,
    pub throttle: SearchThrottle,
    pub wishlist: Wishlist,
    /// Browse requests waiting for an answer (see `browse`).
    pub browses: HashMap<u32, super::browse::BrowseReq>,
    /// Users the server reported offline (address 0.0.0.0).
    pub offline: HashSet<String>,
    pub pending: HashMap<u32, PendingConnect>,
    pub addr_waiters: HashMap<String, Vec<u32>>,
    pub peers: HashMap<String, PeerSlot>,
    pub downloads: BTreeMap<u64, Download>,
    /// Per-user download request windows (see `transfer::UserWindow`).
    pub user_windows: HashMap<String, UserWindow>,
    pub uploads: BTreeMap<u64, Upload>,
    pub parent: Option<Parent>,
    pub parent_candidates: HashSet<String>,
    pub children: HashMap<u64, Arc<Conn>>,
    pub branch_level: i32,
    pub branch_root: String,
    pub excluded_phrases: Vec<String>,
    pub avg_upload_speed: u32,
    /// Server-reported addresses (`GetPeerAddress`), used to verify the user
    /// name a direct inbound connection claims.
    pub peer_addrs: HashMap<String, (Ipv4Addr, Instant)>,
}

/// May a response message (`code`) from `user` be read at all? Answers to
/// searches and browses are only buffered and inflated while a matching
/// request is outstanding; everything else is dropped unread.
pub(crate) fn response_wanted(st: &State, user: &str, msg_code: u32) -> bool {
    match msg_code {
        pcode::FILE_SEARCH_RESPONSE => st.searches.values().any(|s| s.open()),
        pcode::SHARED_FILE_LIST_RESPONSE => st.browses.values().any(|b| b.user == user),
        pcode::FOLDER_CONTENTS_RESPONSE => st
            .browses
            .values()
            .any(|b| b.user == user && b.folder.is_some()),
        _ => true,
    }
}

/// Connection accounting for N-2 (caps on threads peers can make us spawn).
#[derive(Default)]
pub(crate) struct ConnCounts {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
    pierces: usize,
}

/// One counted connection (or pierce attempt); released on drop.
pub(crate) struct ConnSlot {
    inner: Arc<Inner>,
    ip: Option<IpAddr>,
    pierce: bool,
}

impl ConnSlot {
    /// The pierce attempt connected: it now counts as a plain connection.
    fn pierce_done(&mut self) {
        if self.pierce {
            self.pierce = false;
            let mut c = self.inner.lock_counts();
            c.pierces = c.pierces.saturating_sub(1);
        }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut c = self.inner.lock_counts();
        c.total = c.total.saturating_sub(1);
        if self.pierce {
            c.pierces = c.pierces.saturating_sub(1);
        }
        if let Some(ip) = self.ip {
            if let Some(n) = c.per_ip.get_mut(&ip) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    c.per_ip.remove(&ip);
                }
            }
        }
    }
}

/// Reads with an overall deadline (a slow-drip handshake can't hold a
/// thread for long).
struct DeadlineReader<'a> {
    s: &'a TcpStream,
    until: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.s.set_read_timeout(Some(left))?;
        let mut s = self.s;
        s.read(buf)
    }
}

pub(crate) struct Inner {
    pub cfg: ClientConfig,
    pub own_name: String,
    pub listen_port: u16,
    pub share_cfg: RwLock<ShareConfig>,
    pub index: RwLock<Arc<ShareIndex>>,
    pub server_alive: AtomicBool,
    pub shutdown: AtomicBool,
    pub limiter: RateLimiter,
    server: Mutex<TcpStream>,
    events: Mutex<Sender<Event>>,
    state: Mutex<State>,
    next_token: AtomicU32,
    next_id: AtomicU64,
    sockets: Mutex<HashMap<u64, TcpStream>>,
    upnp: Mutex<Option<crate::nat::Gateway>>,
    /// Signalled when a `GetPeerAddress` answer arrives.
    addr_cv: Condvar,
    counts: Mutex<ConnCounts>,
}

/// Deregisters a socket from the shutdown registry when dropped.
pub(crate) struct SockGuard<'a> {
    inner: &'a Inner,
    id: u64,
}

impl Drop for SockGuard<'_> {
    fn drop(&mut self) {
        self.inner.lock_sockets().remove(&self.id);
    }
}

pub(crate) type Started = (Arc<Inner>, Receiver<Event>, Vec<JoinHandle<()>>);

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(f).ok()
}

/// Log in and start background threads.
pub(crate) fn start(mut cfg: ClientConfig) -> Result<Started> {
    // 1. Listener.
    let (listener, listen_port) = bind_listener(&cfg)?;
    listener.set_nonblocking(true)?;

    // 2. Server + login.
    let addr = cfg
        .server
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| Error::Other(format!("cannot resolve {}", cfg.server)))?;
    let mut server = TcpStream::connect_timeout(&addr, Duration::from_secs(15))?;
    server.set_nodelay(true)?;
    {
        use zeroize::Zeroize;
        let mut login = ToServer::Login {
            username: cfg.username.clone(),
            password: cfg.password.expose().to_string(),
            version: cfg.client_version,
            minor_version: cfg.client_minor_version,
        };
        let mut frame = login.encode();
        let sent = server.write_all(&frame);
        frame.zeroize();
        if let ToServer::Login { password, .. } = &mut login {
            password.zeroize();
        }
        // The session never needs the password again: don't keep it.
        cfg.password = super::Password::default();
        sent?;
    }
    server.set_read_timeout(Some(Duration::from_secs(30)))?;
    let (greeting, own_ip, supporter) = loop {
        let content = read_frame(&mut server, MAX_SERVER_FRAME)?;
        match FromServer::decode(&content)? {
            FromServer::LoginSuccess {
                greeting,
                own_ip,
                supporter,
                ..
            } => break (greeting, own_ip, supporter),
            FromServer::LoginFailure { reason, detail } => {
                let msg = match detail {
                    Some(d) => format!("{reason}: {d}"),
                    None => reason,
                };
                return Err(Error::LoginRejected(msg));
            }
            _ => continue,
        }
    };
    server.set_read_timeout(None)?;
    let reader = server.try_clone()?;

    let (tx, rx) = mpsc::channel();
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(1)
        & 0x3fff_ffff;
    let inner = Arc::new(Inner {
        own_name: cfg.username.clone(),
        listen_port,
        share_cfg: RwLock::new(cfg.share.clone()),
        index: RwLock::new(Arc::new(ShareIndex::empty())),
        server_alive: AtomicBool::new(true),
        shutdown: AtomicBool::new(false),
        limiter: RateLimiter::new(),
        server: Mutex::new(server),
        events: Mutex::new(tx),
        state: Mutex::new(State {
            branch_root: cfg.username.clone(),
            throttle: SearchThrottle::new(cfg.search_limit, cfg.search_window, cfg.search_gap),
            ..Default::default()
        }),
        next_token: AtomicU32::new(seed.max(1)),
        next_id: AtomicU64::new(1),
        sockets: Mutex::new(HashMap::new()),
        upnp: Mutex::new(None),
        addr_cv: Condvar::new(),
        counts: Mutex::new(ConnCounts::default()),
        cfg,
    });
    inner.emit(Event::LoggedIn {
        greeting,
        own_ip,
        supporter,
    });

    // 3. Session setup.
    inner.send_server(&ToServer::SetWaitPort {
        port: u32::from(listen_port),
    });
    inner.send_server(&ToServer::SetStatus {
        status: UserStatus::Online,
    });
    inner.send_server(&ToServer::SharedFoldersFiles { dirs: 0, files: 0 });
    if inner.cfg.distributed() {
        inner.send_server(&ToServer::HaveNoParent(true));
        inner.send_server(&ToServer::BranchRoot(inner.own_name.clone()));
        inner.send_server(&ToServer::BranchLevel(0));
    }
    inner.send_server(&ToServer::AcceptChildren(
        inner.cfg.distributed() && inner.cfg.accept_children,
    ));
    inner.send_server(&ToServer::CheckPrivileges);

    // 4. Threads.
    let mut threads = Vec::new();
    let i = inner.clone();
    threads.extend(spawn("slsk-server", move || i.server_loop(reader)));
    let i = inner.clone();
    threads.extend(spawn("slsk-listen", move || i.listen_loop(listener)));
    let i = inner.clone();
    threads.extend(spawn("slsk-tick", move || i.tick_loop()));
    if inner.cfg.share.enabled {
        inner.rescan_shares();
    }
    if inner.cfg.upnp {
        let i = inner.clone();
        spawn("slsk-upnp", move || i.map_port());
    }
    Ok((inner, rx, threads))
}

fn bind_listener(cfg: &ClientConfig) -> Result<(TcpListener, u16)> {
    if cfg.listen_port == 0 {
        let l = TcpListener::bind(SocketAddr::new(cfg.listen_addr, 0))?;
        let p = l.local_addr()?.port();
        return Ok((l, p));
    }
    let mut last = None;
    for k in 0..cfg.listen_port_tries.max(1) {
        let port = cfg.listen_port.saturating_add(k);
        match TcpListener::bind(SocketAddr::new(cfg.listen_addr, port)) {
            Ok(l) => return Ok((l, port)),
            Err(e) => last = Some(e),
        }
    }
    Err(last.map(Error::Io).unwrap_or(Error::NotConnected))
}

impl Inner {
    // ---------------------------------------------------------------- basics

    pub fn emit(&self, e: Event) {
        let tx = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let _ = tx.send(e);
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_sockets(&self) -> MutexGuard<'_, HashMap<u64, TcpStream>> {
        self.sockets.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_counts(&self) -> MutexGuard<'_, ConnCounts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Count a new peer connection (`ip`: inbound, per-IP capped) or pierce
    /// attempt; `None` if a cap is reached.
    fn conn_slot(self: &Arc<Self>, ip: Option<IpAddr>, pierce: bool) -> Option<ConnSlot> {
        let mut c = self.lock_counts();
        if c.total >= self.cfg.max_peer_connections
            || (pierce && c.pierces >= self.cfg.max_pierce_attempts)
        {
            return None;
        }
        if let Some(ip) = ip {
            let n = c.per_ip.entry(ip).or_insert(0);
            if *n >= self.cfg.max_connections_per_ip {
                return None;
            }
            *n += 1;
        }
        c.total += 1;
        if pierce {
            c.pierces += 1;
        }
        Some(ConnSlot {
            inner: self.clone(),
            ip,
            pierce,
        })
    }

    /// Is `ip` the address the server reports for `user`? Asks the server
    /// (and waits up to `verify_timeout`) unless a fresh answer is cached.
    pub fn verify_identity(&self, user: &str, ip: IpAddr) -> bool {
        let ip = match ip.to_canonical() {
            IpAddr::V4(a) => a,
            IpAddr::V6(_) => return false,
        };
        {
            let st = self.lock();
            if let Some((a, t)) = st.peer_addrs.get(user) {
                if t.elapsed() < ADDR_TTL && (*a == ip || t.elapsed() < ADDR_RECHECK) {
                    return *a == ip;
                }
            }
        }
        let asked = Instant::now();
        self.send_server(&ToServer::GetPeerAddress {
            username: user.to_string(),
        });
        let deadline = asked + self.cfg.verify_timeout;
        let mut st = self.lock();
        loop {
            if let Some((a, t)) = st.peer_addrs.get(user) {
                if *t >= asked {
                    return *a == ip;
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.is_shutdown() {
                return false;
            }
            st = self
                .addr_cv
                .wait_timeout(st, left.min(Duration::from_millis(500)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn remember_addr(&self, user: &str, ip: Ipv4Addr) {
        {
            let mut st = self.lock();
            if st.peer_addrs.len() >= ADDR_CACHE_MAX {
                st.peer_addrs.retain(|_, (_, t)| t.elapsed() < ADDR_TTL);
                if st.peer_addrs.len() >= ADDR_CACHE_MAX {
                    st.peer_addrs.clear();
                }
            }
            st.peer_addrs.insert(user.to_string(), (ip, Instant::now()));
        }
        self.addr_cv.notify_all();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    pub fn token(&self) -> u32 {
        self.next_token.fetch_add(1, Ordering::SeqCst)
    }

    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    pub fn share_index(&self) -> Arc<ShareIndex> {
        self.index.read().map(|i| i.clone()).unwrap_or_default()
    }

    pub fn send_server(&self, m: &ToServer) {
        let mut s = self.server.lock().unwrap_or_else(|e| e.into_inner());
        if s.write_all(&m.encode()).and_then(|_| s.flush()).is_err() {
            self.server_alive.store(false, Ordering::SeqCst);
        }
    }

    /// Register a socket so shutdown can close it.
    pub fn register(&self, s: &TcpStream) -> Option<SockGuard<'_>> {
        if self.is_shutdown() {
            let _ = s.shutdown(Shutdown::Both);
            return None;
        }
        let id = self.new_id();
        let clone = s.try_clone().ok()?;
        self.lock_sockets().insert(id, clone);
        Some(SockGuard { inner: self, id })
    }

    pub fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(s) = self.server.lock() {
            let _ = s.shutdown(Shutdown::Both);
        }
        for (_, s) in self.lock_sockets().drain() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    // ---------------------------------------------------------------- NAT

    fn map_port(self: Arc<Self>) {
        let port = self.listen_port;
        let res = crate::nat::discover(Duration::from_secs(3))
            .and_then(|gw| crate::nat::add_port_mapping(&gw, port, 0, "Lime").map(|_| gw));
        match res {
            Ok(gw) => {
                *self.upnp.lock().unwrap_or_else(|e| e.into_inner()) = Some(gw);
                self.emit(Event::PortMapping {
                    port,
                    mapped: true,
                    detail: "UPnP mapping added".into(),
                });
            }
            Err(e) => self.emit(Event::PortMapping {
                port,
                mapped: false,
                detail: format!("UPnP unavailable ({e}); relying on indirect connections"),
            }),
        }
    }

    pub fn unmap_port(&self) {
        let gw = self.upnp.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(gw) = gw {
            let _ = crate::nat::delete_port_mapping(&gw, self.listen_port);
        }
    }

    // ---------------------------------------------------------------- server

    fn server_loop(self: Arc<Self>, mut reader: TcpStream) {
        let reason = loop {
            let content = match read_frame(&mut reader, MAX_SERVER_FRAME) {
                Ok(c) => c,
                Err(e) => break e.to_string(),
            };
            match FromServer::decode(&content) {
                Ok(m) => self.handle_server(m),
                Err(e) => self.emit(Event::Warning(format!("bad server message: {e}"))),
            }
        };
        self.server_alive.store(false, Ordering::SeqCst);
        if !self.is_shutdown() {
            self.emit(Event::Disconnected { reason });
        }
    }

    fn handle_server(self: &Arc<Self>, m: FromServer) {
        match m {
            FromServer::GetPeerAddress {
                username, ip, port, ..
            } => {
                self.remember_addr(&username, ip);
                let tokens = self
                    .lock()
                    .addr_waiters
                    .remove(&username)
                    .unwrap_or_default();
                if ip.is_unspecified() {
                    // The server's way of saying "offline": nobody will
                    // answer an indirect request either, so give up now.
                    self.lock().offline.insert(username.clone());
                    for token in tokens {
                        self.fail_pending(token);
                    }
                    return;
                }
                self.lock().offline.remove(&username);
                for token in tokens {
                    if port == 0 || port > 65535 {
                        self.direct_failed(token);
                        continue;
                    }
                    let me = self.clone();
                    let addr = SocketAddr::new(IpAddr::V4(ip), port as u16);
                    spawn("slsk-direct", move || me.direct_attempt(token, addr));
                }
            }
            FromServer::ConnectToPeer {
                username,
                conn_type,
                ip,
                port,
                token,
                ..
            } => {
                // Remote-triggered: capped (attempts in flight, connections).
                let Some(slot) = self.conn_slot(None, true) else {
                    self.send_server(&ToServer::CantConnectToPeer { token, username });
                    return;
                };
                let me = self.clone();
                spawn("slsk-pierce", move || {
                    me.pierce(username, conn_type, ip, port, token, slot)
                });
            }
            FromServer::CantConnectToPeer { token } => {
                let fail = {
                    let mut st = self.lock();
                    match st.pending.get_mut(&token) {
                        Some(p) => {
                            p.indirect_failed = true;
                            p.direct_failed
                        }
                        None => false,
                    }
                };
                if fail {
                    self.fail_pending(token);
                }
            }
            FromServer::FileSearch {
                username,
                token,
                query,
            } => self.handle_search_request(&username, token, &query),
            FromServer::EmbeddedMessage { code, message } => {
                if code == crate::proto::peer::dcode::SEARCH {
                    let mut content = vec![code];
                    content.extend_from_slice(&message);
                    self.handle_distrib_search(&content);
                }
            }
            FromServer::PossibleParents(parents) => {
                if !self.cfg.distributed() {
                    return;
                }
                for p in parents {
                    if p.username == self.own_name {
                        continue;
                    }
                    {
                        let mut st = self.lock();
                        if st.parent.is_some()
                            || st.parent_candidates.len() >= 10
                            || !st.parent_candidates.insert(p.username.clone())
                        {
                            continue;
                        }
                    }
                    let me = self.clone();
                    spawn("slsk-parent", move || {
                        me.parent_candidate(
                            p.username,
                            SocketAddr::new(IpAddr::V4(p.ip), p.port as u16),
                        )
                    });
                }
            }
            FromServer::ResetDistributed => self.drop_parent(),
            FromServer::ExcludedSearchPhrases(v) => self.lock().excluded_phrases = v,
            FromServer::WishlistInterval(secs) => {
                self.lock().wishlist.set_interval(secs, Instant::now());
                self.emit(Event::WishlistInterval { secs });
            }
            FromServer::MessageUser {
                id,
                timestamp,
                username,
                message,
                ..
            } => {
                self.send_server(&ToServer::MessageAcked { id });
                self.emit(Event::PrivateMessage {
                    user: username,
                    message,
                    timestamp,
                });
            }
            FromServer::GetUserStatus {
                username,
                status,
                privileged,
            } => self.emit(Event::UserStatus {
                user: username,
                status,
                privileged,
            }),
            FromServer::WatchUser {
                username,
                status: Some((st, stats, _)),
            } => {
                self.emit(Event::UserStatus {
                    user: username.clone(),
                    status: st,
                    privileged: false,
                });
                self.emit(Event::UserStats {
                    user: username,
                    stats,
                });
            }
            FromServer::GetUserStats { username, stats } => self.emit(Event::UserStats {
                user: username,
                stats,
            }),
            FromServer::CheckPrivileges { seconds } => self.emit(Event::Privileges { seconds }),
            FromServer::Relogged => {
                self.emit(Event::Relogged);
                self.server_alive.store(false, Ordering::SeqCst);
                if let Ok(s) = self.server.lock() {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------- connections

    /// Start connecting to `user` (modern flow: ask the server to relay an
    /// indirect request and look up the address for a direct attempt at
    /// the same time; whichever arrives first wins).
    pub fn initiate_connect(&self, user: &str, kind: ConnType, purpose: Purpose) {
        let token = self.token();
        {
            let mut st = self.lock();
            st.pending.insert(
                token,
                PendingConnect {
                    user: user.to_string(),
                    kind,
                    purpose,
                    since: Instant::now(),
                    direct_failed: false,
                    indirect_failed: false,
                },
            );
            st.addr_waiters
                .entry(user.to_string())
                .or_default()
                .push(token);
        }
        self.send_server(&ToServer::ConnectToPeer {
            token,
            username: user.to_string(),
            conn_type: kind,
        });
        self.send_server(&ToServer::GetPeerAddress {
            username: user.to_string(),
        });
    }

    fn direct_attempt(self: Arc<Self>, token: u32, addr: SocketAddr) {
        match TcpStream::connect_timeout(&addr, self.cfg.connect_timeout) {
            Ok(stream) => {
                let Some(p) = self.lock().pending.remove(&token) else {
                    return; // indirect connection won or request timed out
                };
                let init = PeerInit::PeerInit {
                    username: self.own_name.clone(),
                    conn_type: p.kind,
                    token: 0,
                };
                let mut s = stream;
                if s.write_all(&init.encode()).is_err() {
                    self.fail_purpose(&p);
                    return;
                }
                self.run_purpose(s, p);
            }
            Err(_) => self.direct_failed(token),
        }
    }

    fn direct_failed(&self, token: u32) {
        let fail = {
            let mut st = self.lock();
            match st.pending.get_mut(&token) {
                Some(p) => {
                    p.direct_failed = true;
                    p.indirect_failed
                }
                None => false,
            }
        };
        if fail {
            self.fail_pending(token);
        }
    }

    fn fail_pending(&self, token: u32) {
        let p = self.lock().pending.remove(&token);
        if let Some(p) = p {
            self.fail_purpose(&p);
        }
    }

    fn fail_purpose(&self, p: &PendingConnect) {
        match &p.purpose {
            Purpose::Peer => {
                let removed = {
                    let mut st = self.lock();
                    if matches!(st.peers.get(&p.user), Some(PeerSlot::Connecting { .. })) {
                        st.peers.remove(&p.user);
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    self.peer_unreachable(&p.user);
                }
            }
            Purpose::UploadFile { upload_id } => {
                self.finish_upload(
                    *upload_id,
                    UploadState::Failed {
                        reason: "could not connect to peer".into(),
                    },
                );
            }
            Purpose::Distrib => {
                self.lock().parent_candidates.remove(&p.user);
            }
        }
    }

    /// A connection we asked for (direct to the server-reported address, or
    /// pierced with our token): the user name is server-vouched.
    fn run_purpose(self: &Arc<Self>, stream: TcpStream, p: PendingConnect) {
        match p.purpose {
            Purpose::Peer => self.run_peer_conn(stream, p.user, true),
            Purpose::UploadFile { upload_id } => self.run_upload_file(stream, upload_id),
            Purpose::Distrib => self.run_distrib_conn(stream, p.user),
        }
    }

    /// Answer a server-relayed `ConnectToPeer`: connect and pierce. The
    /// server tells us who is at that address, so the name is vouched for.
    fn pierce(
        self: Arc<Self>,
        user: String,
        kind: ConnType,
        ip: Ipv4Addr,
        port: u32,
        token: u32,
        mut slot: ConnSlot,
    ) {
        let addr = SocketAddr::new(IpAddr::V4(ip), port.min(65535) as u16);
        let stream = match TcpStream::connect_timeout(&addr, self.cfg.connect_timeout) {
            Ok(mut s) => match s.write_all(&PeerInit::PierceFirewall { token }.encode()) {
                Ok(()) => s,
                Err(_) => {
                    self.send_server(&ToServer::CantConnectToPeer {
                        token,
                        username: user,
                    });
                    return;
                }
            },
            Err(_) => {
                self.send_server(&ToServer::CantConnectToPeer {
                    token,
                    username: user,
                });
                return;
            }
        };
        slot.pierce_done();
        self.dispatch_incoming(stream, user, kind, true);
        drop(slot);
    }

    /// `verified`: the user name is server-vouched (pierce); otherwise it is
    /// only what the peer claims and gets checked before it matters.
    fn dispatch_incoming(
        self: &Arc<Self>,
        stream: TcpStream,
        user: String,
        kind: ConnType,
        verified: bool,
    ) {
        match kind {
            ConnType::Peer => self.run_peer_conn(stream, user, verified),
            ConnType::File => self.run_download_file(stream, user, verified),
            ConnType::Distributed => self.run_child(stream, user),
        }
    }

    fn listen_loop(self: Arc<Self>, listener: TcpListener) {
        while !self.is_shutdown() {
            match listener.accept() {
                Ok((stream, from)) => {
                    // Caps on what peers can make us spawn (N-2).
                    let Some(slot) = self.conn_slot(Some(from.ip().to_canonical()), false) else {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    };
                    let me = self.clone();
                    spawn("slsk-incoming", move || {
                        me.handle_incoming(stream);
                        drop(slot);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    fn handle_incoming(self: Arc<Self>, stream: TcpStream) {
        // Accepted sockets inherit non-blocking mode on some platforms.
        if stream.set_nonblocking(false).is_err() {
            return;
        }
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        let init = {
            let mut r = DeadlineReader {
                s: &stream,
                until: Instant::now() + self.cfg.handshake_timeout,
            };
            match read_frame(&mut r, 4096)
                .ok()
                .and_then(|c| PeerInit::decode(&c).ok())
            {
                Some(i) => i,
                None => return,
            }
        };
        let _ = stream.set_read_timeout(Some(self.cfg.handshake_timeout));
        drop(_guard);
        match init {
            // A direct connection: the name is only a claim (N-4).
            PeerInit::PeerInit {
                username,
                conn_type,
                ..
            } => self.dispatch_incoming(stream, username, conn_type, false),
            PeerInit::PierceFirewall { token } => {
                let p = self.lock().pending.remove(&token);
                if let Some(p) = p {
                    self.run_purpose(stream, p);
                }
            }
        }
    }

    // ------------------------------------------------------- P connections

    /// Send a peer message, connecting first if needed.
    pub fn send_peer(&self, user: &str, msg: PeerMessage) {
        self.send_peer_frame(user, msg.encode());
    }

    fn send_peer_frame(&self, user: &str, frame: Vec<u8>) {
        let conn = {
            let mut st = self.lock();
            match st.peers.get_mut(user) {
                Some(PeerSlot::Connected(c)) => Some(c.clone()),
                Some(PeerSlot::Connecting { queue }) => {
                    queue.push(frame);
                    return;
                }
                None => {
                    st.peers.insert(
                        user.to_string(),
                        PeerSlot::Connecting {
                            queue: vec![frame.clone()],
                        },
                    );
                    None
                }
            }
        };
        match conn {
            Some(c) => {
                if c.send(&frame).is_err() {
                    c.close();
                    {
                        let mut st = self.lock();
                        if matches!(st.peers.get(user), Some(PeerSlot::Connected(x)) if x.id == c.id)
                        {
                            st.peers.remove(user);
                        }
                    }
                    self.send_peer_frame(user, frame);
                }
            }
            None => self.initiate_connect(user, ConnType::Peer, Purpose::Peer),
        }
    }

    /// Make `conn` the connection for its user and flush what was queued.
    fn adopt_peer_conn(&self, conn: &Arc<Conn>) {
        let queued = {
            let mut st = self.lock();
            st.offline.remove(&conn.user);
            let prev = st
                .peers
                .insert(conn.user.clone(), PeerSlot::Connected(conn.clone()));
            match prev {
                Some(PeerSlot::Connecting { queue }) => queue,
                _ => Vec::new(),
            }
        };
        for f in queued {
            if conn.send(&f).is_err() {
                break;
            }
        }
    }

    /// How to read the next frame from `user`: unsolicited search / browse
    /// answers are skipped unread (never inflated), others are size-capped
    /// per message type.
    fn peer_route(&self, user: &str, msg_code: u32) -> Route {
        if response_wanted(&self.lock(), user, msg_code) {
            Route::Accept(PeerMessage::max_frame(msg_code))
        } else {
            Route::Skip(MAX_PEER_FRAME)
        }
    }

    /// A `P` connection. `verified`: the user name is server-vouched (we
    /// connected to the reported address, or it came via a pierce). An
    /// unverified (direct inbound) connection may deliver search results
    /// only; before anything else is acted on, the server must confirm the
    /// remote address belongs to the claimed user, or the connection is
    /// dropped. Only verified connections become a user's connection.
    fn run_peer_conn(self: &Arc<Self>, mut stream: TcpStream, user: String, verified: bool) {
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(self.cfg.idle_timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
        let remote_ip = stream.peer_addr().ok().map(|a| a.ip());
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let conn = Arc::new(Conn {
            id: self.new_id(),
            user: user.clone(),
            stream: Mutex::new(writer),
        });
        let mut verified = verified;
        if verified {
            self.adopt_peer_conn(&conn);
        }
        // Only delivered search results so far: closed soon (see below).
        let mut lingering = false;
        loop {
            let content = match read_frame_routed(&mut stream, |c| self.peer_route(&user, c)) {
                Ok(Some(c)) => c,
                Ok(None) => continue,
                Err(_) => break,
            };
            let Ok((msg_code, _)) = crate::wire::split_u32(&content) else {
                continue;
            };
            let search_result = msg_code == pcode::FILE_SEARCH_RESPONSE;
            if lingering && !search_result {
                lingering = false;
                let _ = stream.set_read_timeout(Some(self.cfg.idle_timeout));
            }
            if !verified && msg_code != pcode::FILE_SEARCH_RESPONSE {
                verified = remote_ip.is_some_and(|ip| self.verify_identity(&user, ip));
                if !verified {
                    // Claims to be someone the server puts elsewhere.
                    break;
                }
                self.adopt_peer_conn(&conn);
            }
            match PeerMessage::decode(&content) {
                Ok(m) => self.handle_peer(&conn, m),
                Err(_) => self.browse_bad_response(&user, msg_code),
            }
            // A peer connects just to hand over search results; during a
            // popular search hundreds do. Close such a connection shortly
            // after (unless we have business with the user) so the slots
            // and threads are free for the next ones.
            if search_result && !lingering && (!verified || !self.peer_busy(&user)) {
                lingering = true;
                let _ = stream.set_read_timeout(Some(self.cfg.search_linger));
            }
        }
        let was_current = {
            let mut st = self.lock();
            let cur =
                matches!(st.peers.get(&user), Some(PeerSlot::Connected(c)) if c.id == conn.id);
            if cur {
                st.peers.remove(&user);
            }
            cur
        };
        if was_current {
            self.browse_conn_closed(&user);
        }
    }

    /// Downloads, uploads or browses in progress with `user`.
    fn peer_busy(&self, user: &str) -> bool {
        let st = self.lock();
        st.downloads
            .values()
            .any(|d| d.info.user == user && !d.info.state.is_terminal())
            || st
                .uploads
                .values()
                .any(|u| u.info.user == user && !u.info.state.is_terminal())
            || st.browses.values().any(|b| b.user == user)
    }

    fn peer_unreachable(&self, user: &str) {
        self.downloads_peer_unreachable(user);
        self.browse_unreachable(user);
        self.emit(Event::PeerUnreachable {
            user: user.to_string(),
        });
    }

    fn reply(&self, conn: &Conn, msg: PeerMessage) {
        if conn.send(&msg.encode()).is_err() {
            // Fall back to a fresh connection.
            self.send_peer(&conn.user, msg);
        }
    }

    fn handle_peer(self: &Arc<Self>, conn: &Arc<Conn>, m: PeerMessage) {
        let user = conn.user.clone();
        match m {
            PeerMessage::FileSearchResponse(mut r) => {
                r.username = user;
                let token = r.token;
                let added = self
                    .lock()
                    .searches
                    .get_mut(&token)
                    .and_then(|set| set.add(r));
                if let Some(response) = added {
                    self.emit(Event::SearchResponse { token, response });
                }
            }
            PeerMessage::FolderContentsResponse {
                token,
                folder,
                folders,
            } => self.browse_folder_response(&user, token, folder, folders),
            PeerMessage::SharedFileListResponse { folders, .. } => {
                self.browse_share_list(&user, folders)
            }
            PeerMessage::UserInfoResponse(info) => self.emit(Event::UserInfo { user, info }),
            PeerMessage::UserInfoRequest => {
                let info = self.user_info();
                self.reply(conn, PeerMessage::UserInfoResponse(info));
            }
            PeerMessage::GetShareFileList => {
                let folders = if self.may_serve(&user) {
                    self.share_index().all_folders()
                } else {
                    Vec::new()
                };
                self.reply(
                    conn,
                    PeerMessage::SharedFileListResponse {
                        folders,
                        private_folders: Vec::new(),
                    },
                );
            }
            PeerMessage::FolderContentsRequest { token, folder } => {
                let folders = if self.may_serve(&user) {
                    self.share_index().folder_contents(&folder)
                } else {
                    Vec::new()
                };
                self.reply(
                    conn,
                    PeerMessage::FolderContentsResponse {
                        token,
                        folder,
                        folders,
                    },
                );
            }
            PeerMessage::TransferRequest {
                direction: Direction::Upload,
                token,
                filename,
                size,
            } => {
                let ok = self.accept_incoming_transfer(&user, &filename, token, size);
                let resp = if ok {
                    PeerMessage::TransferResponse {
                        token,
                        allowed: true,
                        size: None,
                        reason: None,
                    }
                } else {
                    PeerMessage::TransferResponse {
                        token,
                        allowed: false,
                        size: None,
                        reason: Some(reason::CANCELLED.into()),
                    }
                };
                self.reply(conn, resp);
            }
            PeerMessage::TransferRequest {
                direction: Direction::Download,
                token,
                filename,
                ..
            } => {
                // Legacy download request: queue it like QueueUpload.
                let reason = match self.queue_upload(&user, &filename) {
                    Ok(()) => reason::QUEUED.to_string(),
                    Err(r) => r,
                };
                self.reply(
                    conn,
                    PeerMessage::TransferResponse {
                        token,
                        allowed: false,
                        size: None,
                        reason: Some(reason),
                    },
                );
            }
            PeerMessage::TransferResponse {
                token,
                allowed,
                reason,
                ..
            } => self.upload_transfer_response(&user, token, allowed, reason),
            PeerMessage::QueueUpload { filename } => {
                if let Err(reason) = self.queue_upload(&user, &filename) {
                    self.reply(conn, PeerMessage::UploadDenied { filename, reason });
                }
            }
            PeerMessage::PlaceInQueueRequest { filename } => {
                if let Some(place) = self.upload_place(&user, &filename) {
                    self.reply(conn, PeerMessage::PlaceInQueueResponse { filename, place });
                }
            }
            PeerMessage::PlaceInQueueResponse { filename, place } => {
                self.download_place(&user, &filename, place)
            }
            PeerMessage::UploadFailed { filename } => {
                self.download_remote_failed(&user, &filename, "upload failed on peer".into())
            }
            PeerMessage::UploadDenied { filename, reason } => {
                self.download_denied(&user, &filename, reason)
            }
            PeerMessage::Unknown { .. } => {}
        }
    }

    fn may_serve(&self, user: &str) -> bool {
        match self.share_cfg.read() {
            Ok(c) => c.enabled && !c.is_banned(user),
            Err(_) => false,
        }
    }

    fn user_info(&self) -> UserInfo {
        let (slots, enabled) = self
            .share_cfg
            .read()
            .map(|c| (c.upload_slots, c.enabled))
            .unwrap_or((0, false));
        let (queued, active) = self.upload_counts();
        UserInfo {
            description: self.cfg.description.clone(),
            picture: None,
            upload_slots: if enabled { slots } else { 0 },
            queue_size: queued as u32,
            slots_free: enabled && (active as u32) < slots,
            upload_permission: Some(u32::from(enabled)),
        }
    }

    // ------------------------------------------------------------ search

    pub fn search(&self, query: &str, scope: SearchScope) -> u32 {
        let token = self.token();
        let q = SearchQuery::parse(query);
        let net = q.network.clone();
        let searchable = q.is_searchable();
        self.lock()
            .searches
            .insert(token, ResultSet::new(q, self.cfg.max_search_results));
        if !searchable {
            // Peers answer nothing without a word to look for.
            return token;
        }
        let m = match scope {
            SearchScope::Global => ToServer::FileSearch { token, query: net },
            SearchScope::User(username) => ToServer::UserSearch {
                username,
                token,
                query: net,
            },
            SearchScope::Room(room) => ToServer::RoomSearch {
                room,
                token,
                query: net,
            },
            SearchScope::Wishlist => {
                // The server limits these itself (wishlist interval).
                self.send_server(&ToServer::WishlistSearch { token, query: net });
                return token;
            }
        };
        self.lock().search_queue.push_back((token, m));
        self.pump_searches();
        token
    }

    /// Send the queued searches the rate limit allows; tell the UI about
    /// ones that have to wait.
    pub(crate) fn pump_searches(&self) {
        let now = Instant::now();
        let mut send = Vec::new();
        let mut waiting = Vec::new();
        {
            let mut st = self.lock();
            while !st.search_queue.is_empty() && st.throttle.ready(now) {
                if let Some((token, m)) = st.search_queue.pop_front() {
                    st.throttle.record(now);
                    if let Some(set) = st.searches.get_mut(&token) {
                        set.set_queued(false);
                    }
                    send.push(m);
                }
            }
            if !st.search_queue.is_empty() {
                let mut at = st.throttle.next_slot(now);
                let tokens: Vec<u32> = st.search_queue.iter().map(|(t, _)| *t).collect();
                for t in tokens {
                    if let Some(set) = st.searches.get_mut(&t) {
                        if !set.stats().queued {
                            set.set_queued(true);
                            waiting.push((t, at.saturating_duration_since(now)));
                        }
                    }
                    at += self.cfg.search_gap;
                }
            }
        }
        for m in send {
            self.send_server(&m);
        }
        for (token, wait) in waiting {
            self.emit(Event::SearchQueued { token, wait });
        }
    }

    pub fn end_search(&self, token: u32) {
        let mut st = self.lock();
        st.searches.remove(&token);
        st.search_queue.retain(|(t, _)| *t != token);
    }

    pub fn search_responses(&self, token: u32) -> Vec<SearchResponse> {
        self.lock()
            .searches
            .get(&token)
            .map(|s| s.responses().to_vec())
            .unwrap_or_default()
    }

    pub fn search_stats(&self, token: u32) -> Option<SearchStats> {
        self.lock().searches.get(&token).map(|s| s.stats())
    }

    // ------------------------------------------------------------ wishlist

    /// Add a wish (or find it); its results carry the returned token.
    pub fn add_wish(&self, term: &str) -> u32 {
        let mut st = self.lock();
        if let Some(t) = st.wishlist.token_of(term) {
            return t;
        }
        let token = self.token();
        if st.wishlist.add(term, token) {
            let q = SearchQuery::parse(term);
            st.searches
                .insert(token, ResultSet::new(q, self.cfg.max_search_results));
        }
        token
    }

    pub fn remove_wish(&self, term: &str) {
        let mut st = self.lock();
        if let Some(t) = st.wishlist.remove(term) {
            st.searches.remove(&t);
        }
    }

    /// Make the wishlist exactly `terms` (kept wishes keep their tokens;
    /// terms without a word to search for are skipped).
    pub fn set_wishlist(&self, terms: &[String]) -> Vec<(String, u32)> {
        let old: Vec<String> = self
            .lock()
            .wishlist
            .wishes()
            .iter()
            .map(|w| w.term.clone())
            .collect();
        for o in old {
            if !terms.iter().any(|t| t.trim().eq_ignore_ascii_case(&o)) {
                self.remove_wish(&o);
            }
        }
        for t in terms {
            if SearchQuery::parse(t).is_searchable() {
                self.add_wish(t);
            }
        }
        self.wishlist()
    }

    pub fn wishlist(&self) -> Vec<(String, u32)> {
        self.lock()
            .wishlist
            .wishes()
            .iter()
            .map(|w| (w.term.clone(), w.token))
            .collect()
    }

    pub fn wishlist_interval(&self) -> Option<Duration> {
        self.lock().wishlist.interval()
    }

    /// Make the wishlist exactly the plan's terms, in its order (most
    /// wanted first), each held back until its time.
    pub fn set_wishlist_plan(&self, plan: &[(String, Option<Instant>)]) -> Vec<(String, u32)> {
        let terms: Vec<String> = plan.iter().map(|(t, _)| t.clone()).collect();
        self.set_wishlist(&terms);
        self.lock().wishlist.set_order(plan);
        self.wishlist()
    }

    /// When the next wish goes out (`None`: off, empty or no interval yet).
    pub fn wishlist_next_due(&self) -> Option<Instant> {
        self.lock().wishlist.next_due()
    }

    /// Ticker: search the next wish when its turn has come.
    fn tick_wishlist(&self) {
        let due = {
            let mut st = self.lock();
            let w = st.wishlist.due(Instant::now());
            w.map(|w| {
                let q = st
                    .searches
                    .get(&w.token)
                    .map(|s| s.query.network.clone())
                    .unwrap_or_else(|| SearchQuery::parse(&w.term).network);
                (w, q)
            })
        };
        if let Some((w, query)) = due {
            self.send_server(&ToServer::WishlistSearch {
                token: w.token,
                query,
            });
            self.emit(Event::WishlistSearched {
                term: w.term,
                token: w.token,
            });
        }
    }

    /// Someone searched; answer from our share index if sharing is on.
    fn handle_search_request(&self, user: &str, token: u32, query: &str) {
        if user == self.own_name || !self.may_serve(user) {
            return;
        }
        let max = self
            .share_cfg
            .read()
            .map(|c| c.max_search_results)
            .unwrap_or(0);
        let excluded = self.lock().excluded_phrases.clone();
        let files = self.share_index().search(query, max, &excluded);
        if files.is_empty() {
            return;
        }
        let slots = self.share_cfg.read().map(|c| c.upload_slots).unwrap_or(0);
        let (queued, active) = self.upload_counts();
        let avg_speed = self.lock().avg_upload_speed;
        self.send_peer(
            user,
            PeerMessage::FileSearchResponse(SearchResponse {
                username: self.own_name.clone(),
                token,
                files,
                free_slot: (active as u32) < slots,
                avg_speed,
                queue_length: queued as u32,
                private_files: Vec::new(),
            }),
        );
    }

    // ------------------------------------------------------- distributed

    /// Handle a raw `DistribSearch` (content = code + body): answer it and
    /// forward it unchanged to our children.
    fn handle_distrib_search(&self, content: &[u8]) {
        if let Ok(DistribMessage::Search {
            username,
            token,
            query,
            ..
        }) = DistribMessage::decode(content)
        {
            self.handle_search_request(&username, token, &query);
        }
        let children: Vec<Arc<Conn>> = self.lock().children.values().cloned().collect();
        if children.is_empty() {
            return;
        }
        let frame = frame_u8(content[0], &content[1..]);
        for c in children {
            if c.send(&frame).is_err() {
                c.close();
            }
        }
    }

    fn parent_candidate(self: Arc<Self>, user: String, addr: SocketAddr) {
        let stream = match TcpStream::connect_timeout(&addr, self.cfg.connect_timeout) {
            Ok(mut s) => {
                let init = PeerInit::PeerInit {
                    username: self.own_name.clone(),
                    conn_type: ConnType::Distributed,
                    token: 0,
                };
                if s.write_all(&init.encode()).is_err() {
                    self.lock().parent_candidates.remove(&user);
                    return;
                }
                s
            }
            Err(_) => {
                // Unreachable directly: ask it to connect to us instead.
                self.initiate_connect(&user, ConnType::Distributed, Purpose::Distrib);
                return;
            }
        };
        self.run_distrib_conn(stream, user);
    }

    /// Read loop of a connection to a (candidate) parent.
    fn run_distrib_conn(self: &Arc<Self>, mut stream: TcpStream, user: String) {
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let conn = Arc::new(Conn {
            id: self.new_id(),
            user: user.clone(),
            stream: Mutex::new(writer),
        });
        let started = Instant::now();
        let mut level: i32 = 0;
        let mut root = user.clone();
        let mut is_parent = false;
        loop {
            let content = match read_frame(&mut stream, MAX_SERVER_FRAME) {
                Ok(c) => c,
                Err(e)
                    if is_parent
                        && matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                {
                    continue
                }
                Err(_) => break,
            };
            if !is_parent && started.elapsed() > Duration::from_secs(120) {
                break;
            }
            let Ok(msg) = DistribMessage::decode(&content) else {
                continue;
            };
            match msg {
                DistribMessage::BranchLevel(l) => {
                    level = l;
                    if is_parent {
                        self.set_branch(level + 1, root.clone());
                    }
                }
                DistribMessage::BranchRoot(r) => {
                    root = r;
                    if is_parent {
                        self.set_branch(level + 1, root.clone());
                    }
                }
                DistribMessage::Search { .. } => {
                    if !is_parent {
                        let adopted = {
                            let mut st = self.lock();
                            if st.parent.is_none() {
                                st.parent = Some(Parent { conn: conn.clone() });
                                true
                            } else {
                                false
                            }
                        };
                        if !adopted {
                            break;
                        }
                        is_parent = true;
                        self.send_server(&ToServer::HaveNoParent(false));
                        self.set_branch(level + 1, root.clone());
                        self.emit(Event::DistributedParent {
                            user: user.clone(),
                            level,
                            root: root.clone(),
                        });
                    }
                    self.handle_distrib_search(&content);
                }
                DistribMessage::EmbeddedMessage { code, message } if is_parent => {
                    let mut c = vec![code];
                    c.extend_from_slice(&message);
                    if code == crate::proto::peer::dcode::SEARCH {
                        self.handle_distrib_search(&c);
                    }
                }
                _ => {}
            }
        }
        let lost = {
            let mut st = self.lock();
            st.parent_candidates.remove(&user);
            if st.parent.as_ref().is_some_and(|p| p.conn.id == conn.id) {
                st.parent = None;
                true
            } else {
                false
            }
        };
        if lost {
            self.parent_lost();
        }
    }

    fn set_branch(&self, level: i32, root: String) {
        let children: Vec<Arc<Conn>> = {
            let mut st = self.lock();
            st.branch_level = level;
            st.branch_root = root.clone();
            st.children.values().cloned().collect()
        };
        self.send_server(&ToServer::BranchLevel(level.max(0) as u32));
        self.send_server(&ToServer::BranchRoot(root.clone()));
        let lf = DistribMessage::BranchLevel(level).encode();
        let rf = DistribMessage::BranchRoot(root).encode();
        for c in children {
            let _ = c.send(&lf);
            let _ = c.send(&rf);
        }
    }

    fn parent_lost(&self) {
        let children: Vec<Arc<Conn>> = {
            let mut st = self.lock();
            st.branch_level = 0;
            st.branch_root = self.own_name.clone();
            st.children.drain().map(|(_, c)| c).collect()
        };
        for c in children {
            c.close();
        }
        if !self.is_shutdown() && self.cfg.distributed() {
            self.send_server(&ToServer::HaveNoParent(true));
            self.send_server(&ToServer::BranchRoot(self.own_name.clone()));
            self.send_server(&ToServer::BranchLevel(0));
        }
    }

    fn drop_parent(&self) {
        let p = self.lock().parent.take();
        if let Some(p) = p {
            p.conn.close();
        }
        self.parent_lost();
    }

    /// A peer wants us as its distributed parent.
    fn run_child(self: &Arc<Self>, mut stream: TcpStream, user: String) {
        let accept = self.cfg.distributed()
            && self.cfg.accept_children
            && self.lock().children.len() < self.cfg.max_children;
        if !accept {
            return;
        }
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        let _ = stream.set_read_timeout(None);
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let conn = Arc::new(Conn {
            id: self.new_id(),
            user,
            stream: Mutex::new(writer),
        });
        let (level, root) = {
            let mut st = self.lock();
            st.children.insert(conn.id, conn.clone());
            (st.branch_level, st.branch_root.clone())
        };
        let _ = conn.send(&DistribMessage::BranchLevel(level).encode());
        let _ = conn.send(&DistribMessage::BranchRoot(root).encode());
        // Children don't send us anything meaningful; wait for close.
        while read_frame(&mut stream, 64 * 1024).is_ok() {}
        self.lock().children.remove(&conn.id);
    }

    // ------------------------------------------------------------ shares

    pub fn set_share_config(self: &Arc<Self>, cfg: ShareConfig) {
        if let Ok(mut c) = self.share_cfg.write() {
            *c = cfg;
        }
        self.limiter.reset();
        self.rescan_shares();
    }

    pub fn rescan_shares(self: &Arc<Self>) {
        let me = self.clone();
        spawn("slsk-scan", move || {
            let cfg = me.share_cfg.read().map(|c| c.clone()).unwrap_or_default();
            let idx = match ShareIndex::scan(&cfg) {
                Ok(i) => i,
                Err(e) => {
                    me.emit(Event::Warning(format!("share scan failed: {e}")));
                    ShareIndex::empty()
                }
            };
            let (dirs, files) = (idx.dir_count(), idx.file_count());
            if let Ok(mut i) = me.index.write() {
                *i = Arc::new(idx);
            }
            me.send_server(&ToServer::SharedFoldersFiles {
                dirs: dirs as u32,
                files: files as u32,
            });
            me.emit(Event::ShareRescanned { dirs, files });
        });
    }

    // ------------------------------------------------------------ ticker

    fn tick_loop(self: Arc<Self>) {
        let mut last_ping = Instant::now();
        while !self.is_shutdown() {
            thread::sleep(Duration::from_millis(100));
            if self.is_shutdown() {
                break;
            }
            if last_ping.elapsed() >= self.cfg.ping_interval {
                last_ping = Instant::now();
                self.send_server(&ToServer::ServerPing);
            }
            // Expire connection attempts.
            let expired: Vec<u32> = {
                let st = self.lock();
                st.pending
                    .iter()
                    .filter(|(_, p)| p.since.elapsed() > self.cfg.indirect_timeout)
                    .map(|(t, _)| *t)
                    .collect()
            };
            for t in expired {
                self.fail_pending(t);
            }
            self.pump_searches();
            self.tick_wishlist();
            self.tick_browses();
            self.tick_downloads();
            self.tick_uploads();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// N-1: unsolicited answers are dropped before they are buffered or
    /// inflated (routing by code + pending-request table).
    #[test]
    fn unsolicited_responses_are_not_wanted() {
        use super::super::browse::{BrowseReq, Stage};
        let mut st = State::default();
        for c in [
            pcode::FILE_SEARCH_RESPONSE,
            pcode::SHARED_FILE_LIST_RESPONSE,
            pcode::FOLDER_CONTENTS_RESPONSE,
        ] {
            assert!(!response_wanted(&st, "bob", c), "{c}");
        }
        assert!(response_wanted(&st, "bob", pcode::TRANSFER_REQUEST));
        st.searches.insert(7, ResultSet::new(SearchQuery::default(), 10));
        assert!(response_wanted(&st, "bob", pcode::FILE_SEARCH_RESPONSE));
        let req = |user: &str, folder: Option<&str>| BrowseReq {
            user: user.into(),
            folder: folder.map(Into::into),
            stage: Stage::ShareList,
            since: Instant::now(),
            connected_at: None,
            resent: false,
        };
        st.browses.insert(1, req("bob", None));
        assert!(response_wanted(&st, "bob", pcode::SHARED_FILE_LIST_RESPONSE));
        assert!(!response_wanted(&st, "eve", pcode::SHARED_FILE_LIST_RESPONSE));
        assert!(!response_wanted(&st, "bob", pcode::FOLDER_CONTENTS_RESPONSE));
        st.browses.insert(2, req("bob", Some("x")));
        assert!(response_wanted(&st, "bob", pcode::FOLDER_CONTENTS_RESPONSE));
    }

    #[test]
    fn listener_binds_next_free_port() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let mut cfg = ClientConfig::new("u", super::super::Password::new("p"));
        cfg.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
        cfg.listen_port = port;
        cfg.listen_port_tries = 50;
        let (_l, got) = bind_listener(&cfg).unwrap();
        assert_ne!(got, port);
        assert!(got > port);
    }
}
