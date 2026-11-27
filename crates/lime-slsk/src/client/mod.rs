//! The Soulseek client runtime.
//!
//! [`Client::connect`] logs in and starts three long-lived threads (server
//! reader, listener, ticker) plus one short-lived thread per peer
//! connection. Everything observable is reported as [`Event`]s that the UI
//! polls with [`Client::try_event`] / [`Client::next_event`].

mod browse;
mod engine;
mod transfer;

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::error::Result;
use crate::model::{FileEntry, Folder, SearchResponse, UserInfo, UserStats, UserStatus};
use crate::search::{group_by_folder, AlbumCandidate};
use crate::share::ShareConfig;

pub use browse::{cut_folder, folder_key, within as folder_within};
use engine::Inner;

/// Path of the `.part` file used for `remote_path` from `user` inside
/// `incomplete_dir` (deterministic, so downloads resume across sessions).
pub fn partial_file_path(
    incomplete_dir: &std::path::Path,
    user: &str,
    remote_path: &str,
) -> PathBuf {
    transfer::part_path(incomplete_dir, user, remote_path)
}

/// Default Soulseek server.
pub const DEFAULT_SERVER: &str = "server.slsknet.org:2242";

/// Lime's login minor version, sent with the experimental-client major
/// version 177 (see the crate README, "Login version"). 19533 = 0x4C4D,
/// "LM" in ASCII: an arbitrary value picked to be unique to Lime.
pub const LIME_MINOR_VERSION: u32 = 19533;

/// A password that never shows up in `Debug` output or logs, and whose
/// memory is wiped when it is dropped (every clone wipes its own copy).
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Password(zeroize::Zeroizing<String>);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Self(zeroize::Zeroizing::new(s.into()))
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"********\"")
    }
}

/// Client configuration.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `host:port` of the server.
    pub server: String,
    pub username: String,
    pub password: Password,
    /// Port to listen on for peers; 0 = any free port.
    pub listen_port: u16,
    /// How many consecutive ports to try if `listen_port` is taken.
    pub listen_port_tries: u16,
    /// Address to bind the listener to.
    pub listen_addr: IpAddr,
    /// Try to map the listen port with UPnP-IGD.
    pub upnp: bool,
    /// Where finished downloads go (per-download override possible).
    pub download_dir: PathBuf,
    /// Where `.part` files live while downloading.
    pub incomplete_dir: PathBuf,
    /// Sharing (off by default).
    pub share: ShareConfig,
    /// Join the distributed search network. `None` = only when sharing.
    pub join_distributed: Option<bool>,
    /// Accept distributed children (forward searches to them).
    pub accept_children: bool,
    pub max_children: usize,
    /// Max downloads requested from peers at once (all users).
    pub max_active_downloads: usize,
    /// Max downloads requested from a single user at once (hard cap).
    pub max_active_downloads_per_user: usize,
    /// Per-user request window: at most this many files requested from one
    /// user at a time (the rest wait in our local queue). Grows while the
    /// user accepts (up to 24 files / 2 GiB); shrinks for the session when
    /// the user answers "Too many files".
    pub user_window_files: usize,
    /// Per-user request window in bytes (a single file is always allowed).
    /// Shrinks for the session on "Too many megabytes".
    pub user_window_bytes: u64,
    /// Give up on files held back by a user's queue limit after this long
    /// without any progress from that user.
    pub queue_limit_timeout: Duration,
    /// Retries for a failed download before giving up.
    pub max_retries: u32,
    /// First retry delay; doubles per attempt (capped at 10 minutes).
    pub retry_base: Duration,
    /// Text returned in `UserInfoResponse`.
    pub description: String,
    /// Login major version. 177 is the value the protocol documentation
    /// sets aside for experimental clients.
    pub client_version: u32,
    pub client_minor_version: u32,
    /// Direct TCP connect timeout.
    pub connect_timeout: Duration,
    /// How long to wait for an indirect (firewall-pierce) connection.
    pub indirect_timeout: Duration,
    /// Close idle peer connections after this long.
    pub idle_timeout: Duration,
    /// Browsing: how long to wait for a peer's answer to a
    /// `FolderContentsRequest` once the `P` connection is up before falling
    /// back to its full share list.
    pub browse_timeout: Duration,
    /// Browsing: how long to wait for a full share list once the `P`
    /// connection is up (big lists take a while to arrive).
    pub share_list_timeout: Duration,
    /// Server keep-alive interval.
    pub ping_interval: Duration,
    /// Re-ask queue positions this often.
    pub queue_poll_interval: Duration,
    /// Most peer connections handled at once (inbound plus server-relayed
    /// firewall pierces); more are refused.
    pub max_peer_connections: usize,
    /// Most inbound connections from one IP address at once.
    pub max_connections_per_ip: usize,
    /// Most server-relayed `ConnectToPeer` (pierce) attempts in flight.
    pub max_pierce_attempts: usize,
    /// An inbound connection must send its init message within this time.
    pub handshake_timeout: Duration,
    /// How long to wait for the server to confirm a peer's address when a
    /// direct inbound connection claims a user name.
    pub verify_timeout: Duration,
    /// Most files kept per search; later answers are ignored.
    pub max_search_results: usize,
    /// Search rate limit: at most `search_limit` searches in any
    /// `search_window`, and `search_gap` between two. Searches over the
    /// limit wait their turn ([`Event::SearchQueued`]).
    pub search_limit: usize,
    pub search_window: Duration,
    pub search_gap: Duration,
    /// A connection a peer opened only to deliver search results is closed
    /// this long after the results arrive (frees the connection slot).
    pub search_linger: Duration,
}

impl ClientConfig {
    pub fn new(username: impl Into<String>, password: Password) -> Self {
        let base = std::env::temp_dir().join("lime-slsk");
        Self {
            server: DEFAULT_SERVER.into(),
            username: username.into(),
            password,
            listen_port: 2234,
            listen_port_tries: 10,
            listen_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            upnp: true,
            download_dir: base.join("complete"),
            incomplete_dir: base.join("incomplete"),
            share: ShareConfig::default(),
            join_distributed: None,
            accept_children: false,
            max_children: 5,
            max_active_downloads: 200,
            max_active_downloads_per_user: 100,
            user_window_files: 6,
            user_window_bytes: 300 * 1024 * 1024,
            queue_limit_timeout: Duration::from_secs(60 * 60),
            max_retries: 5,
            retry_base: Duration::from_secs(10),
            description: "Lime".into(),
            client_version: 177,
            client_minor_version: LIME_MINOR_VERSION,
            connect_timeout: Duration::from_secs(8),
            indirect_timeout: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(120),
            browse_timeout: Duration::from_secs(15),
            share_list_timeout: Duration::from_secs(90),
            ping_interval: Duration::from_secs(30),
            queue_poll_interval: Duration::from_secs(180),
            max_peer_connections: 200,
            max_connections_per_ip: 10,
            max_pierce_attempts: 32,
            handshake_timeout: Duration::from_secs(15),
            verify_timeout: Duration::from_secs(10),
            max_search_results: 5000,
            search_limit: 12,
            search_window: Duration::from_secs(60),
            search_gap: Duration::from_secs(1),
            search_linger: Duration::from_secs(3),
        }
    }

    pub(crate) fn distributed(&self) -> bool {
        self.join_distributed.unwrap_or(self.share.enabled)
    }
}

/// State of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    /// Waiting locally for a free request slot.
    Queued,
    /// `QueueUpload` sent; waiting for the peer.
    Requested,
    /// The peer has us in its upload queue.
    RemoteQueued {
        place: Option<u32>,
    },
    /// Peer announced the upload; waiting for its file connection.
    Connecting,
    Transferring,
    /// Waiting in our local queue because the user's upload queue limit
    /// ("Too many files" / "Too many megabytes") is reached; requested as
    /// soon as earlier files from that user finish. Not an error.
    QueueLimited,
    /// Will retry after a back-off.
    Retrying {
        reason: String,
    },
    Completed,
    Failed {
        reason: String,
    },
    Cancelled,
}

impl DownloadState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            DownloadState::Completed | DownloadState::Failed { .. } | DownloadState::Cancelled
        )
    }
    pub(crate) fn is_active(&self) -> bool {
        matches!(
            self,
            DownloadState::Requested
                | DownloadState::RemoteQueued { .. }
                | DownloadState::Connecting
                | DownloadState::Transferring
        )
    }
}

/// Snapshot of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadInfo {
    pub id: u64,
    pub user: String,
    pub remote_path: String,
    pub size: Option<u64>,
    pub bytes_done: u64,
    /// Final path once completed.
    pub local_path: Option<PathBuf>,
    pub state: DownloadState,
    pub attempts: u32,
}

/// State of an upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadState {
    Queued,
    /// `TransferRequest` sent, waiting for the peer to accept.
    Requested,
    Transferring,
    Completed,
    Failed {
        reason: String,
    },
    Cancelled,
}

impl UploadState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            UploadState::Completed | UploadState::Failed { .. } | UploadState::Cancelled
        )
    }
}

/// Snapshot of an upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadInfo {
    pub id: u64,
    pub user: String,
    pub remote_path: String,
    pub size: u64,
    pub bytes_done: u64,
    pub state: UploadState,
}

/// Everything the client reports to the UI.
#[derive(Debug, Clone)]
pub enum Event {
    LoggedIn {
        greeting: String,
        own_ip: Ipv4Addr,
        supporter: bool,
    },
    /// The server connection is gone; create a new client to reconnect.
    Disconnected {
        reason: String,
    },
    /// Someone logged in with our account elsewhere.
    Relogged,
    /// Result of the UPnP attempt for our listen port.
    PortMapping {
        port: u16,
        mapped: bool,
        detail: String,
    },
    /// New results for a search: only files that match the query and
    /// that this user hadn't sent for it yet.
    SearchResponse {
        token: u32,
        response: SearchResponse,
    },
    /// The search waits for the search rate limit; it goes out in `wait`.
    SearchQueued {
        token: u32,
        wait: Duration,
    },
    /// The server's wishlist interval (0 = off).
    WishlistInterval {
        secs: u32,
    },
    /// A wish was just searched (its results come as `SearchResponse`
    /// with this token).
    WishlistSearched {
        term: String,
        token: u32,
    },
    /// A folder listing. For an answer to [`Client::browse_folder`],
    /// `token` and `folder` are the request's (even when the peer answered
    /// with another token, or the listing was cut out of the user's full
    /// share list); `folders` holds the folder and its subfolders with the
    /// paths exactly as the peer reported them.
    FolderContents {
        user: String,
        token: u32,
        folder: String,
        folders: Vec<Folder>,
    },
    SharedFileList {
        user: String,
        folders: Vec<Folder>,
    },
    /// A [`Client::browse_folder`] / [`Client::browse_user`] request gave up.
    BrowseFailed {
        user: String,
        token: u32,
        /// `None` for a whole-share browse.
        folder: Option<String>,
        error: BrowseError,
    },
    UserInfo {
        user: String,
        info: UserInfo,
    },
    UserStatus {
        user: String,
        status: UserStatus,
        privileged: bool,
    },
    UserStats {
        user: String,
        stats: UserStats,
    },
    PrivateMessage {
        user: String,
        message: String,
        timestamp: u32,
    },
    Download(DownloadInfo),
    Upload(UploadInfo),
    /// We could not connect to a peer (directly nor indirectly).
    PeerUnreachable {
        user: String,
    },
    /// Share index rebuilt.
    ShareRescanned {
        dirs: usize,
        files: usize,
    },
    Privileges {
        seconds: u32,
    },
    /// Joined the distributed network under this parent.
    DistributedParent {
        user: String,
        level: i32,
        root: String,
    },
    Warning(String),
}

/// Why a browse request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowseError {
    /// The server says the user is not logged in.
    Offline,
    /// Neither a direct nor an indirect (firewall-pierce) connection worked.
    Unreachable,
    /// Connected, but the peer never answered (nor sent its share list).
    NoResponse,
    /// The peer's share list does not contain the folder (or it shares
    /// nothing with us).
    NotShared,
    /// The peer's answer could not be decoded.
    BadResponse,
}

impl fmt::Display for BrowseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BrowseError::Offline => "user offline",
            BrowseError::Unreachable => "couldn't connect",
            BrowseError::NoResponse => "no response",
            BrowseError::NotShared => "folder not shared",
            BrowseError::BadResponse => "unreadable answer",
        })
    }
}

/// Handle to a running client. Cheap methods; all I/O happens on
/// background threads. Dropping the handle shuts the client down.
pub struct Client {
    inner: Arc<Inner>,
    events: Mutex<Receiver<Event>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("username", &self.inner.own_name)
            .field("listen_port", &self.inner.listen_port)
            .finish()
    }
}

impl Client {
    /// Connect, log in and start the background threads.
    pub fn connect(cfg: ClientConfig) -> Result<Client> {
        let (inner, rx, threads) = engine::start(cfg)?;
        Ok(Client {
            inner,
            events: Mutex::new(rx),
            threads: Mutex::new(threads),
        })
    }

    pub fn username(&self) -> &str {
        &self.inner.own_name
    }

    /// The port we actually listen on.
    pub fn listen_port(&self) -> u16 {
        self.inner.listen_port
    }

    /// False once the server connection dropped.
    pub fn is_connected(&self) -> bool {
        self.inner.server_alive.load(Ordering::SeqCst)
    }

    /// Next event, if any, without blocking.
    pub fn try_event(&self) -> Option<Event> {
        self.events.lock().ok()?.try_recv().ok()
    }

    /// Next event, waiting up to `timeout`.
    pub fn next_event(&self, timeout: Duration) -> Option<Event> {
        self.events.lock().ok()?.recv_timeout(timeout).ok()
    }

    /// Network-wide search. Returns the token results are tagged with.
    /// `query` is search-box text ([`crate::query::SearchQuery`]): words,
    /// `-excluded`, `*partial`, `"phrases"` and filters; only the words go
    /// to the network, and results whose path doesn't match are dropped.
    /// Searches are rate limited ([`ClientConfig::search_limit`]).
    pub fn search(&self, query: &str) -> u32 {
        self.inner.search(query, engine::SearchScope::Global)
    }

    /// Search one user's shares.
    pub fn user_search(&self, user: &str, query: &str) -> u32 {
        self.inner
            .search(query, engine::SearchScope::User(user.to_string()))
    }

    /// Search users in a chat room.
    pub fn room_search(&self, room: &str, query: &str) -> u32 {
        self.inner
            .search(query, engine::SearchScope::Room(room.to_string()))
    }

    /// One wishlist search right now (the server rate-limits these; prefer
    /// [`Client::add_wish`], which follows the server's interval).
    pub fn wishlist_search(&self, query: &str) -> u32 {
        self.inner.search(query, engine::SearchScope::Wishlist)
    }

    /// Add a wish: searched in the background, one wish per server
    /// wishlist interval in turn. Results come as [`Event::SearchResponse`]
    /// with the returned token (the same token for every run).
    pub fn add_wish(&self, term: &str) -> u32 {
        self.inner.add_wish(term)
    }

    pub fn remove_wish(&self, term: &str) {
        self.inner.remove_wish(term)
    }

    /// Replace the wishlist; returns (term, token) of every wish.
    pub fn set_wishlist(&self, terms: &[String]) -> Vec<(String, u32)> {
        self.inner.set_wishlist(terms)
    }

    pub fn wishlist(&self) -> Vec<(String, u32)> {
        self.inner.wishlist()
    }

    /// The server's wishlist interval, once it was sent (`None` = off or
    /// not known yet).
    pub fn wishlist_interval(&self) -> Option<Duration> {
        self.inner.wishlist_interval()
    }

    /// Replace the wishlist with `plan` in its order (most wanted first),
    /// each wish held back until its time (`None` = any time). The next
    /// turn goes to the first wish that isn't held.
    pub fn set_wishlist_plan(&self, plan: &[(String, Option<std::time::Instant>)]) -> Vec<(String, u32)> {
        self.inner.set_wishlist_plan(plan)
    }

    /// When the next wish is searched (`None`: off, empty, or the server
    /// hasn't sent its interval yet).
    pub fn wishlist_next_due(&self) -> Option<std::time::Instant> {
        self.inner.wishlist_next_due()
    }

    /// Stop collecting results for a search and drop stored results (a
    /// search still waiting for the rate limit is not sent).
    pub fn end_search(&self, token: u32) {
        self.inner.end_search(token)
    }

    /// Counters of a search (`None` once ended).
    pub fn search_stats(&self, token: u32) -> Option<crate::results::SearchStats> {
        self.inner.search_stats(token)
    }

    /// All responses collected so far for a search.
    pub fn search_responses(&self, token: u32) -> Vec<SearchResponse> {
        self.inner.search_responses(token)
    }

    /// Responses grouped into album folders (user + directory).
    pub fn grouped_results(&self, token: u32) -> Vec<AlbumCandidate> {
        group_by_folder(&self.search_responses(token))
    }

    /// Ask a user for one folder's contents. `folder` is sent exactly as
    /// given (use the directory as the peer reported it). Answer:
    /// [`Event::FolderContents`] with the returned token, or
    /// [`Event::BrowseFailed`]. Peers that ignore the request (or answer
    /// with an empty listing) are asked for their full share list instead,
    /// cut down to the folder.
    pub fn browse_folder(&self, user: &str, folder: &str) -> u32 {
        self.inner.browse_folder(user, folder)
    }

    /// Ask a user for their full share list (answer: [`Event::SharedFileList`]
    /// or [`Event::BrowseFailed`] with the returned token).
    pub fn browse_user(&self, user: &str) -> u32 {
        self.inner.browse_user(user)
    }

    pub fn request_user_info(&self, user: &str) {
        self.inner
            .send_peer(user, crate::proto::PeerMessage::UserInfoRequest)
    }

    pub fn request_user_status(&self, user: &str) {
        self.inner
            .send_server(&crate::proto::ToServer::GetUserStatus {
                username: user.into(),
            })
    }

    pub fn request_user_stats(&self, user: &str) {
        self.inner
            .send_server(&crate::proto::ToServer::GetUserStats {
                username: user.into(),
            })
    }

    pub fn send_private_message(&self, user: &str, message: &str) {
        self.inner
            .send_server(&crate::proto::ToServer::MessageUser {
                username: user.into(),
                message: message.into(),
            })
    }

    pub fn set_away(&self, away: bool) {
        let status = if away {
            UserStatus::Away
        } else {
            UserStatus::Online
        };
        self.inner
            .send_server(&crate::proto::ToServer::SetStatus { status })
    }

    /// Queue a download. `dest_dir` defaults to the configured download dir.
    pub fn download(
        &self,
        user: &str,
        remote_path: &str,
        size: Option<u64>,
        dest_dir: Option<PathBuf>,
    ) -> u64 {
        self.inner.add_download(user, remote_path, size, dest_dir)
    }

    /// Queue every file of a folder listing into `<dest>/<folder name>/`.
    pub fn download_folder(
        &self,
        user: &str,
        folder: &Folder,
        dest_dir: Option<PathBuf>,
    ) -> Vec<u64> {
        let base = dest_dir.unwrap_or_else(|| self.inner.cfg.download_dir.clone());
        let dir = base.join(transfer::sanitize_component(crate::model::base_name(
            &folder.path,
        )));
        folder
            .files
            .iter()
            .map(|f| self.download(user, &folder.file_path(f), Some(f.size), Some(dir.clone())))
            .collect()
    }

    /// Queue the files of a grouped search candidate (all files, including
    /// artwork) into `<dest>/<folder name>/`.
    pub fn download_candidate(&self, c: &AlbumCandidate, dest_dir: Option<PathBuf>) -> Vec<u64> {
        let folder = Folder {
            path: c.dir.clone(),
            files: c.files.clone(),
        };
        self.download_folder(&c.user, &folder, dest_dir)
    }

    /// Download only selected files of a candidate.
    pub fn download_files(
        &self,
        user: &str,
        files: &[FileEntry],
        dest_dir: Option<PathBuf>,
    ) -> Vec<u64> {
        files
            .iter()
            .map(|f| self.download(user, &f.path, Some(f.size), dest_dir.clone()))
            .collect()
    }

    pub fn cancel_download(&self, id: u64, delete_partial: bool) {
        self.inner.cancel_download(id, delete_partial)
    }

    /// Re-queue a failed or cancelled download.
    pub fn retry_download(&self, id: u64) {
        self.inner.retry_download(id)
    }

    /// Forget finished (completed/failed/cancelled) downloads.
    pub fn clear_finished_downloads(&self) {
        self.inner.clear_finished_downloads()
    }

    pub fn downloads(&self) -> Vec<DownloadInfo> {
        self.inner.downloads()
    }

    pub fn uploads(&self) -> Vec<UploadInfo> {
        self.inner.uploads()
    }

    pub fn cancel_upload(&self, id: u64) {
        self.inner.cancel_upload(id)
    }

    pub fn share_config(&self) -> ShareConfig {
        self.inner
            .share_cfg
            .read()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// Replace the share configuration and rescan in the background
    /// ([`Event::ShareRescanned`] when done).
    pub fn set_share_config(&self, cfg: ShareConfig) {
        self.inner.set_share_config(cfg)
    }

    pub fn rescan_shares(&self) {
        self.inner.rescan_shares()
    }

    /// Stop everything: close connections, remove the UPnP mapping, join
    /// background threads. Also done on drop.
    pub fn shutdown(&self) {
        self.inner.shutdown();
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for t in threads {
            let _ = t.join();
        }
        self.inner.unmap_port();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}
