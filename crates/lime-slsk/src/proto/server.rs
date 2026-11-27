//! Server messages (`uint32` length, `uint32` code).

use std::net::Ipv4Addr;

use md5::{Digest, Md5};

use crate::error::ProtoError;
use crate::model::{ConnType, UserStats, UserStatus};
use crate::wire::{frame_u32, split_u32, Reader, Writer};

pub mod code {
    pub const LOGIN: u32 = 1;
    pub const SET_WAIT_PORT: u32 = 2;
    pub const GET_PEER_ADDRESS: u32 = 3;
    pub const WATCH_USER: u32 = 5;
    pub const UNWATCH_USER: u32 = 6;
    pub const GET_USER_STATUS: u32 = 7;
    pub const CONNECT_TO_PEER: u32 = 18;
    pub const MESSAGE_USER: u32 = 22;
    pub const MESSAGE_ACKED: u32 = 23;
    pub const FILE_SEARCH: u32 = 26;
    pub const SET_STATUS: u32 = 28;
    pub const SERVER_PING: u32 = 32;
    pub const SHARED_FOLDERS_FILES: u32 = 35;
    pub const GET_USER_STATS: u32 = 36;
    pub const RELOGGED: u32 = 41;
    pub const USER_SEARCH: u32 = 42;
    pub const HAVE_NO_PARENT: u32 = 71;
    pub const PARENT_MIN_SPEED: u32 = 83;
    pub const PARENT_SPEED_RATIO: u32 = 84;
    pub const CHECK_PRIVILEGES: u32 = 92;
    pub const EMBEDDED_MESSAGE: u32 = 93;
    pub const ACCEPT_CHILDREN: u32 = 100;
    pub const POSSIBLE_PARENTS: u32 = 102;
    pub const WISHLIST_SEARCH: u32 = 103;
    pub const WISHLIST_INTERVAL: u32 = 104;
    pub const ROOM_SEARCH: u32 = 120;
    pub const SEND_UPLOAD_SPEED: u32 = 121;
    pub const BRANCH_LEVEL: u32 = 126;
    pub const BRANCH_ROOT: u32 = 127;
    pub const RESET_DISTRIBUTED: u32 = 130;
    pub const EXCLUDED_SEARCH_PHRASES: u32 = 160;
    pub const CANT_CONNECT_TO_PEER: u32 = 1001;
}

/// The login checksum: hex MD5 of `username + password`.
pub fn login_hash(username: &str, password: &str) -> String {
    md5_hex(format!("{username}{password}").as_bytes())
}

pub fn md5_hex(data: &[u8]) -> String {
    let d = Md5::digest(data);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// IPv4 addresses are sent as a little-endian `uint32` of the big-endian
/// octets, i.e. the first octet is the most significant byte.
pub fn ip_from_u32(v: u32) -> Ipv4Addr {
    Ipv4Addr::from(v)
}

pub fn ip_to_u32(ip: Ipv4Addr) -> u32 {
    u32::from(ip)
}

/// Messages a client sends to the server.
#[derive(Clone, PartialEq, Eq)]
pub enum ToServer {
    Login {
        username: String,
        password: String,
        version: u32,
        minor_version: u32,
    },
    SetWaitPort {
        port: u32,
    },
    GetPeerAddress {
        username: String,
    },
    WatchUser {
        username: String,
    },
    UnwatchUser {
        username: String,
    },
    GetUserStatus {
        username: String,
    },
    ConnectToPeer {
        token: u32,
        username: String,
        conn_type: ConnType,
    },
    MessageUser {
        username: String,
        message: String,
    },
    MessageAcked {
        id: u32,
    },
    FileSearch {
        token: u32,
        query: String,
    },
    SetStatus {
        status: UserStatus,
    },
    ServerPing,
    SharedFoldersFiles {
        dirs: u32,
        files: u32,
    },
    GetUserStats {
        username: String,
    },
    UserSearch {
        username: String,
        token: u32,
        query: String,
    },
    HaveNoParent(bool),
    CheckPrivileges,
    AcceptChildren(bool),
    WishlistSearch {
        token: u32,
        query: String,
    },
    RoomSearch {
        room: String,
        token: u32,
        query: String,
    },
    SendUploadSpeed(u32),
    BranchLevel(u32),
    BranchRoot(String),
    CantConnectToPeer {
        token: u32,
        username: String,
    },
}

impl std::fmt::Debug for ToServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Never print the password.
            ToServer::Login {
                username,
                version,
                minor_version,
                ..
            } => f
                .debug_struct("Login")
                .field("username", username)
                .field("password", &"********")
                .field("version", version)
                .field("minor_version", minor_version)
                .finish(),
            other => {
                let mut w = Writer::new();
                let c = other.encode_body(&mut w);
                write!(f, "ToServer(code {c}, {} bytes)", w.len())
            }
        }
    }
}

impl ToServer {
    fn encode_body(&self, w: &mut Writer) -> u32 {
        use code::*;
        match self {
            ToServer::Login {
                username,
                password,
                version,
                minor_version,
            } => {
                w.str(username)
                    .str(password)
                    .u32(*version)
                    .str(&login_hash(username, password))
                    .u32(*minor_version);
                LOGIN
            }
            ToServer::SetWaitPort { port } => {
                w.u32(*port);
                SET_WAIT_PORT
            }
            ToServer::GetPeerAddress { username } => {
                w.str(username);
                GET_PEER_ADDRESS
            }
            ToServer::WatchUser { username } => {
                w.str(username);
                WATCH_USER
            }
            ToServer::UnwatchUser { username } => {
                w.str(username);
                UNWATCH_USER
            }
            ToServer::GetUserStatus { username } => {
                w.str(username);
                GET_USER_STATUS
            }
            ToServer::ConnectToPeer {
                token,
                username,
                conn_type,
            } => {
                w.u32(*token).str(username).str(conn_type.as_str());
                CONNECT_TO_PEER
            }
            ToServer::MessageUser { username, message } => {
                w.str(username).str(message);
                MESSAGE_USER
            }
            ToServer::MessageAcked { id } => {
                w.u32(*id);
                MESSAGE_ACKED
            }
            ToServer::FileSearch { token, query } => {
                w.u32(*token).str(query);
                FILE_SEARCH
            }
            ToServer::SetStatus { status } => {
                w.i32(status.code() as i32);
                SET_STATUS
            }
            ToServer::ServerPing => SERVER_PING,
            ToServer::SharedFoldersFiles { dirs, files } => {
                w.u32(*dirs).u32(*files);
                SHARED_FOLDERS_FILES
            }
            ToServer::GetUserStats { username } => {
                w.str(username);
                GET_USER_STATS
            }
            ToServer::UserSearch {
                username,
                token,
                query,
            } => {
                w.str(username).u32(*token).str(query);
                USER_SEARCH
            }
            ToServer::HaveNoParent(b) => {
                w.bool(*b);
                HAVE_NO_PARENT
            }
            ToServer::CheckPrivileges => CHECK_PRIVILEGES,
            ToServer::AcceptChildren(b) => {
                w.bool(*b);
                ACCEPT_CHILDREN
            }
            ToServer::WishlistSearch { token, query } => {
                w.u32(*token).str(query);
                WISHLIST_SEARCH
            }
            ToServer::RoomSearch { room, token, query } => {
                w.str(room).u32(*token).str(query);
                ROOM_SEARCH
            }
            ToServer::SendUploadSpeed(s) => {
                w.u32(*s);
                SEND_UPLOAD_SPEED
            }
            ToServer::BranchLevel(l) => {
                w.u32(*l);
                BRANCH_LEVEL
            }
            ToServer::BranchRoot(r) => {
                w.str(r);
                BRANCH_ROOT
            }
            ToServer::CantConnectToPeer { token, username } => {
                w.u32(*token).str(username);
                CANT_CONNECT_TO_PEER
            }
        }
    }

    /// Encode as a complete frame.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        let c = self.encode_body(&mut w);
        frame_u32(c, &w.into_inner())
    }

    /// Decode frame content (code + body). Used by the mock server in tests
    /// and by tools; the client itself only encodes these.
    pub fn decode(content: &[u8]) -> Result<Self, ProtoError> {
        use code::*;
        let (c, body) = split_u32(content)?;
        let mut r = Reader::new(body);
        Ok(match c {
            LOGIN => {
                let username = r.string()?;
                let password = r.string()?;
                let version = r.u32()?;
                let hash = r.string()?;
                let minor_version = r.opt_u32()?.unwrap_or(0);
                if hash != login_hash(&username, &password) {
                    return Err(ProtoError::Invalid("login checksum mismatch".into()));
                }
                ToServer::Login {
                    username,
                    password,
                    version,
                    minor_version,
                }
            }
            SET_WAIT_PORT => ToServer::SetWaitPort { port: r.u32()? },
            GET_PEER_ADDRESS => ToServer::GetPeerAddress {
                username: r.string()?,
            },
            WATCH_USER => ToServer::WatchUser {
                username: r.string()?,
            },
            UNWATCH_USER => ToServer::UnwatchUser {
                username: r.string()?,
            },
            GET_USER_STATUS => ToServer::GetUserStatus {
                username: r.string()?,
            },
            CONNECT_TO_PEER => ToServer::ConnectToPeer {
                token: r.u32()?,
                username: r.string()?,
                conn_type: ConnType::parse(&r.string()?)?,
            },
            MESSAGE_USER => ToServer::MessageUser {
                username: r.string()?,
                message: r.string()?,
            },
            MESSAGE_ACKED => ToServer::MessageAcked { id: r.u32()? },
            FILE_SEARCH => ToServer::FileSearch {
                token: r.u32()?,
                query: r.string()?,
            },
            SET_STATUS => ToServer::SetStatus {
                status: UserStatus::from_code(r.i32()? as u32),
            },
            SERVER_PING => ToServer::ServerPing,
            SHARED_FOLDERS_FILES => ToServer::SharedFoldersFiles {
                dirs: r.u32()?,
                files: r.u32()?,
            },
            GET_USER_STATS => ToServer::GetUserStats {
                username: r.string()?,
            },
            USER_SEARCH => ToServer::UserSearch {
                username: r.string()?,
                token: r.u32()?,
                query: r.string()?,
            },
            HAVE_NO_PARENT => ToServer::HaveNoParent(r.bool()?),
            CHECK_PRIVILEGES => ToServer::CheckPrivileges,
            ACCEPT_CHILDREN => ToServer::AcceptChildren(r.bool()?),
            WISHLIST_SEARCH => ToServer::WishlistSearch {
                token: r.u32()?,
                query: r.string()?,
            },
            ROOM_SEARCH => ToServer::RoomSearch {
                room: r.string()?,
                token: r.u32()?,
                query: r.string()?,
            },
            SEND_UPLOAD_SPEED => ToServer::SendUploadSpeed(r.u32()?),
            BRANCH_LEVEL => ToServer::BranchLevel(r.u32()?),
            BRANCH_ROOT => ToServer::BranchRoot(r.string()?),
            CANT_CONNECT_TO_PEER => ToServer::CantConnectToPeer {
                token: r.u32()?,
                username: r.string()?,
            },
            other => {
                return Err(ProtoError::Invalid(format!(
                    "unknown client message {other}"
                )))
            }
        })
    }
}

/// A candidate parent in the distributed network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PossibleParent {
    pub username: String,
    pub ip: Ipv4Addr,
    pub port: u32,
}

/// Messages the server sends to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromServer {
    LoginSuccess {
        greeting: String,
        own_ip: Ipv4Addr,
        password_md5: String,
        supporter: bool,
    },
    LoginFailure {
        reason: String,
        detail: Option<String>,
    },
    GetPeerAddress {
        username: String,
        ip: Ipv4Addr,
        port: u32,
        obfuscation_type: u32,
        obfuscated_port: u16,
    },
    WatchUser {
        username: String,
        /// `None` if the user does not exist.
        status: Option<(UserStatus, UserStats, Option<String>)>,
    },
    GetUserStatus {
        username: String,
        status: UserStatus,
        privileged: bool,
    },
    ConnectToPeer {
        username: String,
        conn_type: ConnType,
        ip: Ipv4Addr,
        port: u32,
        token: u32,
        privileged: bool,
        obfuscation_type: u32,
        obfuscated_port: u32,
    },
    MessageUser {
        id: u32,
        timestamp: u32,
        username: String,
        message: String,
        is_new: bool,
    },
    FileSearch {
        username: String,
        token: u32,
        query: String,
    },
    ServerPing,
    GetUserStats {
        username: String,
        stats: UserStats,
    },
    Relogged,
    ParentMinSpeed(u32),
    ParentSpeedRatio(u32),
    CheckPrivileges {
        seconds: u32,
    },
    EmbeddedMessage {
        code: u8,
        message: Vec<u8>,
    },
    PossibleParents(Vec<PossibleParent>),
    WishlistInterval(u32),
    ResetDistributed,
    ExcludedSearchPhrases(Vec<String>),
    CantConnectToPeer {
        token: u32,
    },
    /// Anything we don't model (chat rooms, recommendations, ...).
    Unknown {
        code: u32,
        payload: Vec<u8>,
    },
}

fn decode_stats(r: &mut Reader) -> Result<UserStats, ProtoError> {
    let avg_speed = r.u32()?;
    let upload_num = r.u32()?;
    let _unknown = r.u32()?;
    let files = r.u32()?;
    let dirs = r.u32()?;
    Ok(UserStats {
        avg_speed,
        upload_num,
        files,
        dirs,
    })
}

fn encode_stats(w: &mut Writer, s: &UserStats) {
    w.u32(s.avg_speed)
        .u32(s.upload_num)
        .u32(0)
        .u32(s.files)
        .u32(s.dirs);
}

impl FromServer {
    /// Decode frame content (code + body).
    pub fn decode(content: &[u8]) -> Result<Self, ProtoError> {
        use code::*;
        let (c, body) = split_u32(content)?;
        let mut r = Reader::new(body);
        Ok(match c {
            LOGIN => {
                if r.bool()? {
                    let greeting = r.string()?;
                    let own_ip = ip_from_u32(r.u32()?);
                    let password_md5 = if r.is_empty() {
                        String::new()
                    } else {
                        r.string()?
                    };
                    let supporter = if r.is_empty() { false } else { r.bool()? };
                    FromServer::LoginSuccess {
                        greeting,
                        own_ip,
                        password_md5,
                        supporter,
                    }
                } else {
                    let reason = r.string()?;
                    let detail = if r.is_empty() {
                        None
                    } else {
                        Some(r.string()?)
                    };
                    FromServer::LoginFailure { reason, detail }
                }
            }
            GET_PEER_ADDRESS => {
                let username = r.string()?;
                let ip = ip_from_u32(r.u32()?);
                let port = r.u32()?;
                let obfuscation_type = r.opt_u32()?.unwrap_or(0);
                let obfuscated_port = if r.remaining() >= 2 { r.u16()? } else { 0 };
                FromServer::GetPeerAddress {
                    username,
                    ip,
                    port,
                    obfuscation_type,
                    obfuscated_port,
                }
            }
            WATCH_USER => {
                let username = r.string()?;
                let status = if r.bool()? {
                    let st = UserStatus::from_code(r.u32()?);
                    let stats = decode_stats(&mut r)?;
                    let country = if st != UserStatus::Offline && !r.is_empty() {
                        Some(r.string()?)
                    } else {
                        None
                    };
                    Some((st, stats, country))
                } else {
                    None
                };
                FromServer::WatchUser { username, status }
            }
            GET_USER_STATUS => FromServer::GetUserStatus {
                username: r.string()?,
                status: UserStatus::from_code(r.u32()?),
                privileged: if r.is_empty() { false } else { r.bool()? },
            },
            CONNECT_TO_PEER => FromServer::ConnectToPeer {
                username: r.string()?,
                conn_type: ConnType::parse(&r.string()?)?,
                ip: ip_from_u32(r.u32()?),
                port: r.u32()?,
                token: r.u32()?,
                privileged: if r.is_empty() { false } else { r.bool()? },
                obfuscation_type: r.opt_u32()?.unwrap_or(0),
                obfuscated_port: r.opt_u32()?.unwrap_or(0),
            },
            MESSAGE_USER => FromServer::MessageUser {
                id: r.u32()?,
                timestamp: r.u32()?,
                username: r.string()?,
                message: r.string()?,
                is_new: if r.is_empty() { true } else { r.bool()? },
            },
            FILE_SEARCH => FromServer::FileSearch {
                username: r.string()?,
                token: r.u32()?,
                query: r.string()?,
            },
            SERVER_PING => FromServer::ServerPing,
            GET_USER_STATS => FromServer::GetUserStats {
                username: r.string()?,
                stats: decode_stats(&mut r)?,
            },
            RELOGGED => FromServer::Relogged,
            PARENT_MIN_SPEED => FromServer::ParentMinSpeed(r.u32()?),
            PARENT_SPEED_RATIO => FromServer::ParentSpeedRatio(r.u32()?),
            CHECK_PRIVILEGES => FromServer::CheckPrivileges { seconds: r.u32()? },
            EMBEDDED_MESSAGE => FromServer::EmbeddedMessage {
                code: r.u8()?,
                message: r.rest().to_vec(),
            },
            POSSIBLE_PARENTS => {
                let n = r.count(12)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(PossibleParent {
                        username: r.string()?,
                        ip: ip_from_u32(r.u32()?),
                        port: r.u32()?,
                    });
                }
                FromServer::PossibleParents(v)
            }
            WISHLIST_INTERVAL => FromServer::WishlistInterval(r.u32()?),
            RESET_DISTRIBUTED => FromServer::ResetDistributed,
            EXCLUDED_SEARCH_PHRASES => {
                let n = r.count(4)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(r.string()?);
                }
                FromServer::ExcludedSearchPhrases(v)
            }
            CANT_CONNECT_TO_PEER => FromServer::CantConnectToPeer { token: r.u32()? },
            other => FromServer::Unknown {
                code: other,
                payload: body.to_vec(),
            },
        })
    }

    /// Encode as a complete frame (used by the mock server in tests).
    pub fn encode(&self) -> Vec<u8> {
        use code::*;
        let mut w = Writer::new();
        let c = match self {
            FromServer::LoginSuccess {
                greeting,
                own_ip,
                password_md5,
                supporter,
            } => {
                w.bool(true)
                    .str(greeting)
                    .u32(ip_to_u32(*own_ip))
                    .str(password_md5)
                    .bool(*supporter);
                LOGIN
            }
            FromServer::LoginFailure { reason, detail } => {
                w.bool(false).str(reason);
                if let Some(d) = detail {
                    w.str(d);
                }
                LOGIN
            }
            FromServer::GetPeerAddress {
                username,
                ip,
                port,
                obfuscation_type,
                obfuscated_port,
            } => {
                w.str(username)
                    .u32(ip_to_u32(*ip))
                    .u32(*port)
                    .u32(*obfuscation_type)
                    .u16(*obfuscated_port);
                GET_PEER_ADDRESS
            }
            FromServer::WatchUser { username, status } => {
                w.str(username).bool(status.is_some());
                if let Some((st, stats, country)) = status {
                    w.u32(st.code());
                    encode_stats(&mut w, stats);
                    if let Some(c) = country {
                        w.str(c);
                    }
                }
                WATCH_USER
            }
            FromServer::GetUserStatus {
                username,
                status,
                privileged,
            } => {
                w.str(username).u32(status.code()).bool(*privileged);
                GET_USER_STATUS
            }
            FromServer::ConnectToPeer {
                username,
                conn_type,
                ip,
                port,
                token,
                privileged,
                obfuscation_type,
                obfuscated_port,
            } => {
                w.str(username)
                    .str(conn_type.as_str())
                    .u32(ip_to_u32(*ip))
                    .u32(*port)
                    .u32(*token)
                    .bool(*privileged)
                    .u32(*obfuscation_type)
                    .u32(*obfuscated_port);
                CONNECT_TO_PEER
            }
            FromServer::MessageUser {
                id,
                timestamp,
                username,
                message,
                is_new,
            } => {
                w.u32(*id)
                    .u32(*timestamp)
                    .str(username)
                    .str(message)
                    .bool(*is_new);
                MESSAGE_USER
            }
            FromServer::FileSearch {
                username,
                token,
                query,
            } => {
                w.str(username).u32(*token).str(query);
                FILE_SEARCH
            }
            FromServer::ServerPing => SERVER_PING,
            FromServer::GetUserStats { username, stats } => {
                w.str(username);
                encode_stats(&mut w, stats);
                GET_USER_STATS
            }
            FromServer::Relogged => RELOGGED,
            FromServer::ParentMinSpeed(v) => {
                w.u32(*v);
                PARENT_MIN_SPEED
            }
            FromServer::ParentSpeedRatio(v) => {
                w.u32(*v);
                PARENT_SPEED_RATIO
            }
            FromServer::CheckPrivileges { seconds } => {
                w.u32(*seconds);
                CHECK_PRIVILEGES
            }
            FromServer::EmbeddedMessage { code, message } => {
                w.u8(*code).raw(message);
                EMBEDDED_MESSAGE
            }
            FromServer::PossibleParents(v) => {
                w.u32(v.len() as u32);
                for p in v {
                    w.str(&p.username).u32(ip_to_u32(p.ip)).u32(p.port);
                }
                POSSIBLE_PARENTS
            }
            FromServer::WishlistInterval(v) => {
                w.u32(*v);
                WISHLIST_INTERVAL
            }
            FromServer::ResetDistributed => RESET_DISTRIBUTED,
            FromServer::ExcludedSearchPhrases(v) => {
                w.u32(v.len() as u32);
                for s in v {
                    w.str(s);
                }
                EXCLUDED_SEARCH_PHRASES
            }
            FromServer::CantConnectToPeer { token } => {
                w.u32(*token);
                CANT_CONNECT_TO_PEER
            }
            FromServer::Unknown { code, payload } => {
                w.raw(payload);
                *code
            }
        };
        frame_u32(c, &w.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(frame: &[u8]) -> &[u8] {
        let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        assert_eq!(len, frame.len() - 4, "length prefix excludes itself");
        &frame[4..]
    }

    #[test]
    fn login_hash_is_md5_of_user_plus_pass() {
        // md5("") and md5("abc") are well-known vectors.
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(login_hash("a", "bc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn login_golden() {
        let m = ToServer::Login {
            username: "u".into(),
            password: "p".into(),
            version: 177,
            minor_version: 1,
        };
        let f = m.encode();
        let hash = login_hash("u", "p");
        let mut want = Vec::new();
        let body_len = 4 + (4 + 1) + (4 + 1) + 4 + (4 + 32) + 4;
        want.extend_from_slice(&(body_len as u32).to_le_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        want.extend_from_slice(&[1, 0, 0, 0, b'u', 1, 0, 0, 0, b'p']);
        want.extend_from_slice(&177u32.to_le_bytes());
        want.extend_from_slice(&32u32.to_le_bytes());
        want.extend_from_slice(hash.as_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        assert_eq!(f, want);
        assert_eq!(ToServer::decode(content(&f)).unwrap(), m);
        // Debug output must not leak the password.
        let dbg = format!("{m:?}");
        assert!(dbg.contains("********") && !dbg.contains("\"p\""));
    }

    #[test]
    fn small_requests_golden() {
        assert_eq!(
            ToServer::SetWaitPort { port: 2234 }.encode(),
            vec![8, 0, 0, 0, 2, 0, 0, 0, 0xBA, 0x08, 0, 0]
        );
        assert_eq!(ToServer::ServerPing.encode(), vec![4, 0, 0, 0, 32, 0, 0, 0]);
        assert_eq!(
            ToServer::SetStatus {
                status: UserStatus::Online
            }
            .encode(),
            vec![8, 0, 0, 0, 28, 0, 0, 0, 2, 0, 0, 0]
        );
        assert_eq!(
            ToServer::FileSearch {
                token: 0x0102_0304,
                query: "ab".into()
            }
            .encode(),
            vec![14, 0, 0, 0, 26, 0, 0, 0, 4, 3, 2, 1, 2, 0, 0, 0, b'a', b'b']
        );
        assert_eq!(
            ToServer::ConnectToPeer {
                token: 7,
                username: "x".into(),
                conn_type: ConnType::Peer
            }
            .encode(),
            vec![18, 0, 0, 0, 18, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0, b'x', 1, 0, 0, 0, b'P']
        );
        assert_eq!(
            ToServer::HaveNoParent(true).encode(),
            vec![5, 0, 0, 0, 71, 0, 0, 0, 1]
        );
    }

    #[test]
    fn all_to_server_roundtrip() {
        let all = vec![
            ToServer::SetWaitPort { port: 1 },
            ToServer::GetPeerAddress {
                username: "a".into(),
            },
            ToServer::WatchUser {
                username: "a".into(),
            },
            ToServer::UnwatchUser {
                username: "a".into(),
            },
            ToServer::GetUserStatus {
                username: "a".into(),
            },
            ToServer::ConnectToPeer {
                token: 1,
                username: "a".into(),
                conn_type: ConnType::File,
            },
            ToServer::MessageUser {
                username: "a".into(),
                message: "hi".into(),
            },
            ToServer::MessageAcked { id: 3 },
            ToServer::FileSearch {
                token: 1,
                query: "q".into(),
            },
            ToServer::SetStatus {
                status: UserStatus::Away,
            },
            ToServer::ServerPing,
            ToServer::SharedFoldersFiles { dirs: 2, files: 3 },
            ToServer::GetUserStats {
                username: "a".into(),
            },
            ToServer::UserSearch {
                username: "a".into(),
                token: 4,
                query: "q".into(),
            },
            ToServer::HaveNoParent(false),
            ToServer::CheckPrivileges,
            ToServer::AcceptChildren(true),
            ToServer::WishlistSearch {
                token: 5,
                query: "w".into(),
            },
            ToServer::RoomSearch {
                room: "r".into(),
                token: 6,
                query: "q".into(),
            },
            ToServer::SendUploadSpeed(1000),
            ToServer::BranchLevel(2),
            ToServer::BranchRoot("root".into()),
            ToServer::CantConnectToPeer {
                token: 9,
                username: "a".into(),
            },
        ];
        for m in all {
            let f = m.encode();
            assert_eq!(ToServer::decode(content(&f)).unwrap(), m);
        }
    }

    #[test]
    fn login_response_golden() {
        // success, "hi", 1.2.3.4, "md5", supporter=false
        #[rustfmt::skip]
        let body: Vec<u8> = vec![
            1, 0, 0, 0,
            1,
            2, 0, 0, 0, b'h', b'i',
            4, 3, 2, 1,
            3, 0, 0, 0, b'm', b'd', b'5',
            0,
        ];
        let m = FromServer::decode(&body).unwrap();
        assert_eq!(
            m,
            FromServer::LoginSuccess {
                greeting: "hi".into(),
                own_ip: Ipv4Addr::new(1, 2, 3, 4),
                password_md5: "md5".into(),
                supporter: false
            }
        );
        assert_eq!(&m.encode()[4..], &body[..]);
        let fail = [
            1u8, 0, 0, 0, 0, 7, 0, 0, 0, b'I', b'N', b'V', b'A', b'L', b'I', b'D',
        ];
        assert_eq!(
            FromServer::decode(&fail).unwrap(),
            FromServer::LoginFailure {
                reason: "INVALID".into(),
                detail: None
            }
        );
    }

    #[test]
    fn connect_to_peer_golden() {
        #[rustfmt::skip]
        let body: Vec<u8> = vec![
            18, 0, 0, 0,
            1, 0, 0, 0, b'b',
            1, 0, 0, 0, b'F',
            1, 0, 0, 127,
            0xBA, 0x08, 0, 0,
            42, 0, 0, 0,
            0,
            0, 0, 0, 0,
            0, 0, 0, 0,
        ];
        let m = FromServer::decode(&body).unwrap();
        assert_eq!(
            m,
            FromServer::ConnectToPeer {
                username: "b".into(),
                conn_type: ConnType::File,
                ip: Ipv4Addr::new(127, 0, 0, 1),
                port: 2234,
                token: 42,
                privileged: false,
                obfuscation_type: 0,
                obfuscated_port: 0
            }
        );
        assert_eq!(&m.encode()[4..], &body[..]);
    }

    #[test]
    fn peer_address_golden() {
        #[rustfmt::skip]
        let body: Vec<u8> = vec![
            3, 0, 0, 0,
            1, 0, 0, 0, b'b',
            4, 3, 2, 1,
            0xBA, 0x08, 0, 0,
            0, 0, 0, 0,
            0, 0,
        ];
        let m = FromServer::decode(&body).unwrap();
        assert_eq!(
            m,
            FromServer::GetPeerAddress {
                username: "b".into(),
                ip: Ipv4Addr::new(1, 2, 3, 4),
                port: 2234,
                obfuscation_type: 0,
                obfuscated_port: 0
            }
        );
        assert_eq!(&m.encode()[4..], &body[..]);
    }

    #[test]
    fn all_from_server_roundtrip() {
        let all = vec![
            FromServer::LoginFailure {
                reason: "INVALIDUSERNAME".into(),
                detail: Some("too long".into()),
            },
            FromServer::WatchUser {
                username: "a".into(),
                status: None,
            },
            FromServer::WatchUser {
                username: "a".into(),
                status: Some((
                    UserStatus::Online,
                    UserStats {
                        avg_speed: 1,
                        upload_num: 2,
                        files: 3,
                        dirs: 4,
                    },
                    Some("DE".into()),
                )),
            },
            FromServer::GetUserStatus {
                username: "a".into(),
                status: UserStatus::Away,
                privileged: true,
            },
            FromServer::MessageUser {
                id: 1,
                timestamp: 2,
                username: "a".into(),
                message: "m".into(),
                is_new: true,
            },
            FromServer::FileSearch {
                username: "a".into(),
                token: 3,
                query: "q".into(),
            },
            FromServer::ServerPing,
            FromServer::GetUserStats {
                username: "a".into(),
                stats: UserStats {
                    avg_speed: 5,
                    upload_num: 6,
                    files: 7,
                    dirs: 8,
                },
            },
            FromServer::Relogged,
            FromServer::ParentMinSpeed(1),
            FromServer::ParentSpeedRatio(50),
            FromServer::CheckPrivileges { seconds: 99 },
            FromServer::EmbeddedMessage {
                code: 3,
                message: vec![1, 2, 3],
            },
            FromServer::PossibleParents(vec![PossibleParent {
                username: "p".into(),
                ip: Ipv4Addr::new(10, 0, 0, 1),
                port: 2000,
            }]),
            FromServer::WishlistInterval(720),
            FromServer::ResetDistributed,
            FromServer::ExcludedSearchPhrases(vec!["bad".into()]),
            FromServer::CantConnectToPeer { token: 77 },
            FromServer::Unknown {
                code: 64,
                payload: vec![0, 0, 0, 0],
            },
        ];
        for m in all {
            let f = m.encode();
            assert_eq!(FromServer::decode(content(&f)).unwrap(), m, "{m:?}");
        }
    }
}
