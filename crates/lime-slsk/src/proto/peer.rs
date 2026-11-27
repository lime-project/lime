//! Peer-init (`uint8` code), peer (`uint32` code) and file-connection messages.

use crate::error::ProtoError;
use crate::model::{
    decode_files, decode_folders, encode_files, encode_folders, ConnType, Direction, Folder,
    SearchResponse, UserInfo,
};
use crate::wire::{
    frame_u32, frame_u8, split_u32, split_u8, zlib_compress, zlib_decompress_metered,
    InflateLimits, Meter, Reader, Writer,
};
#[cfg(test)]
use crate::wire::zlib_decompress;

/// First message on every new peer connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerInit {
    /// Code 0: answer to an indirect connection request.
    PierceFirewall { token: u32 },
    /// Code 1: direct connection.
    PeerInit {
        username: String,
        conn_type: ConnType,
        token: u32,
    },
}

impl PeerInit {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            PeerInit::PierceFirewall { token } => {
                w.u32(*token);
                frame_u8(0, &w.into_inner())
            }
            PeerInit::PeerInit {
                username,
                conn_type,
                token,
            } => {
                w.str(username).str(conn_type.as_str()).u32(*token);
                frame_u8(1, &w.into_inner())
            }
        }
    }

    pub fn decode(content: &[u8]) -> Result<Self, ProtoError> {
        let (c, body) = split_u8(content)?;
        let mut r = Reader::new(body);
        match c {
            0 => Ok(PeerInit::PierceFirewall { token: r.u32()? }),
            1 => Ok(PeerInit::PeerInit {
                username: r.string()?,
                conn_type: ConnType::parse(&r.string()?)?,
                token: r.opt_u32()?.unwrap_or(0),
            }),
            o => Err(ProtoError::Invalid(format!("unknown peer init code {o}"))),
        }
    }
}

pub mod code {
    pub const GET_SHARE_FILE_LIST: u32 = 4;
    pub const SHARED_FILE_LIST_RESPONSE: u32 = 5;
    pub const FILE_SEARCH_RESPONSE: u32 = 9;
    pub const USER_INFO_REQUEST: u32 = 15;
    pub const USER_INFO_RESPONSE: u32 = 16;
    pub const FOLDER_CONTENTS_REQUEST: u32 = 36;
    pub const FOLDER_CONTENTS_RESPONSE: u32 = 37;
    pub const TRANSFER_REQUEST: u32 = 40;
    pub const TRANSFER_RESPONSE: u32 = 41;
    pub const QUEUE_UPLOAD: u32 = 43;
    pub const PLACE_IN_QUEUE_RESPONSE: u32 = 44;
    pub const UPLOAD_FAILED: u32 = 46;
    pub const UPLOAD_DENIED: u32 = 50;
    pub const PLACE_IN_QUEUE_REQUEST: u32 = 51;
}

/// Well-known transfer rejection reasons.
pub mod reason {
    pub const BANNED: &str = "Banned";
    pub const CANCELLED: &str = "Cancelled";
    pub const COMPLETE: &str = "Complete";
    pub const FILE_NOT_SHARED: &str = "File not shared.";
    pub const FILE_READ_ERROR: &str = "File read error.";
    pub const PENDING_SHUTDOWN: &str = "Pending shutdown.";
    pub const QUEUED: &str = "Queued";
    pub const TOO_MANY_FILES: &str = "Too many files";
    pub const TOO_MANY_MEGABYTES: &str = "Too many megabytes";
}

/// Messages exchanged over `P` connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerMessage {
    GetShareFileList,
    SharedFileListResponse {
        folders: Vec<Folder>,
        private_folders: Vec<Folder>,
    },
    FileSearchResponse(SearchResponse),
    UserInfoRequest,
    UserInfoResponse(UserInfo),
    FolderContentsRequest {
        token: u32,
        folder: String,
    },
    FolderContentsResponse {
        token: u32,
        folder: String,
        folders: Vec<Folder>,
    },
    TransferRequest {
        direction: Direction,
        token: u32,
        filename: String,
        /// Present when `direction` is `Upload`.
        size: Option<u64>,
    },
    TransferResponse {
        token: u32,
        allowed: bool,
        /// Only in the deprecated answer to a download request.
        size: Option<u64>,
        /// Only when not allowed.
        reason: Option<String>,
    },
    QueueUpload {
        filename: String,
    },
    PlaceInQueueResponse {
        filename: String,
        place: u32,
    },
    UploadFailed {
        filename: String,
    },
    UploadDenied {
        filename: String,
        reason: String,
    },
    PlaceInQueueRequest {
        filename: String,
    },
    Unknown {
        code: u32,
        payload: Vec<u8>,
    },
}

impl PeerMessage {
    pub fn code(&self) -> u32 {
        use code::*;
        match self {
            PeerMessage::GetShareFileList => GET_SHARE_FILE_LIST,
            PeerMessage::SharedFileListResponse { .. } => SHARED_FILE_LIST_RESPONSE,
            PeerMessage::FileSearchResponse(_) => FILE_SEARCH_RESPONSE,
            PeerMessage::UserInfoRequest => USER_INFO_REQUEST,
            PeerMessage::UserInfoResponse(_) => USER_INFO_RESPONSE,
            PeerMessage::FolderContentsRequest { .. } => FOLDER_CONTENTS_REQUEST,
            PeerMessage::FolderContentsResponse { .. } => FOLDER_CONTENTS_RESPONSE,
            PeerMessage::TransferRequest { .. } => TRANSFER_REQUEST,
            PeerMessage::TransferResponse { .. } => TRANSFER_RESPONSE,
            PeerMessage::QueueUpload { .. } => QUEUE_UPLOAD,
            PeerMessage::PlaceInQueueResponse { .. } => PLACE_IN_QUEUE_RESPONSE,
            PeerMessage::UploadFailed { .. } => UPLOAD_FAILED,
            PeerMessage::UploadDenied { .. } => UPLOAD_DENIED,
            PeerMessage::PlaceInQueueRequest { .. } => PLACE_IN_QUEUE_REQUEST,
            PeerMessage::Unknown { code, .. } => *code,
        }
    }

    /// Encode as a complete frame (compressing where the protocol requires).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        let mut compress = false;
        match self {
            PeerMessage::GetShareFileList | PeerMessage::UserInfoRequest => {}
            PeerMessage::SharedFileListResponse {
                folders,
                private_folders,
            } => {
                encode_folders(&mut w, folders);
                w.u32(0);
                encode_folders(&mut w, private_folders);
                compress = true;
            }
            PeerMessage::FileSearchResponse(s) => {
                w.str(&s.username).u32(s.token);
                encode_files(&mut w, &s.files);
                w.bool(s.free_slot)
                    .u32(s.avg_speed)
                    .u32(s.queue_length)
                    .u32(0);
                encode_files(&mut w, &s.private_files);
                compress = true;
            }
            PeerMessage::UserInfoResponse(u) => {
                w.str(&u.description);
                match &u.picture {
                    Some(p) => {
                        w.bool(true).bytes(p);
                    }
                    None => {
                        w.bool(false);
                    }
                }
                w.u32(u.upload_slots).u32(u.queue_size).bool(u.slots_free);
                if let Some(p) = u.upload_permission {
                    w.u32(p);
                }
            }
            PeerMessage::FolderContentsRequest { token, folder } => {
                w.u32(*token).str(folder);
            }
            PeerMessage::FolderContentsResponse {
                token,
                folder,
                folders,
            } => {
                w.u32(*token).str(folder);
                encode_folders(&mut w, folders);
                compress = true;
            }
            PeerMessage::TransferRequest {
                direction,
                token,
                filename,
                size,
            } => {
                w.u32(direction.code()).u32(*token).str(filename);
                if *direction == Direction::Upload {
                    w.u64(size.unwrap_or(0));
                }
            }
            PeerMessage::TransferResponse {
                token,
                allowed,
                size,
                reason,
            } => {
                w.u32(*token).bool(*allowed);
                if *allowed {
                    if let Some(s) = size {
                        w.u64(*s);
                    }
                } else {
                    w.str(reason.as_deref().unwrap_or(reason::CANCELLED));
                }
            }
            PeerMessage::QueueUpload { filename }
            | PeerMessage::UploadFailed { filename }
            | PeerMessage::PlaceInQueueRequest { filename } => {
                w.str(filename);
            }
            PeerMessage::PlaceInQueueResponse { filename, place } => {
                w.str(filename).u32(*place);
            }
            PeerMessage::UploadDenied { filename, reason } => {
                w.str(filename).str(reason);
            }
            PeerMessage::Unknown { payload, .. } => {
                w.raw(payload);
            }
        }
        let body = w.into_inner();
        if compress {
            frame_u32(self.code(), &zlib_compress(&body))
        } else {
            frame_u32(self.code(), &body)
        }
    }

    /// Size/ratio caps of a compressed message type (`None`: not compressed).
    pub fn inflate_limits(msg_code: u32) -> Option<InflateLimits> {
        match msg_code {
            code::SHARED_FILE_LIST_RESPONSE => Some(InflateLimits::SHARE_LIST),
            code::FILE_SEARCH_RESPONSE => Some(InflateLimits::SEARCH_RESPONSE),
            code::FOLDER_CONTENTS_RESPONSE => Some(InflateLimits::FOLDER_CONTENTS),
            _ => None,
        }
    }

    /// Largest frame (code + body, as sent) accepted for a message code.
    pub fn max_frame(msg_code: u32) -> usize {
        match msg_code {
            code::SHARED_FILE_LIST_RESPONSE => crate::wire::MAX_PEER_FRAME,
            code::FOLDER_CONTENTS_RESPONSE => 16 * 1024 * 1024,
            code::FILE_SEARCH_RESPONSE => 4 * 1024 * 1024,
            // May carry a picture.
            code::USER_INFO_RESPONSE => 8 * 1024 * 1024,
            _ => 1024 * 1024,
        }
    }

    /// Decode frame content (code + body). Compressed messages are inflated
    /// with per-type caps (absolute, compression ratio, decoded-structure
    /// memory) and charged to the process-wide decode budget.
    pub fn decode(content: &[u8]) -> Result<Self, ProtoError> {
        use code::*;
        let (c, body) = split_u32(content)?;
        let inflated;
        // Inflated buffer + decoded structures, released when decode returns.
        let mut inflate_meter = Meter::unlimited();
        let mut m = Meter::unlimited();
        let mut r = match Self::inflate_limits(c) {
            Some(l) => {
                inflated = zlib_decompress_metered(body, l.inflate_cap(body.len()), &mut inflate_meter)?;
                m = Meter::new(l.decoded_cap(inflated.len()));
                Reader::new(&inflated)
            }
            None => Reader::new(body),
        };
        Ok(match c {
            GET_SHARE_FILE_LIST => PeerMessage::GetShareFileList,
            SHARED_FILE_LIST_RESPONSE => {
                let folders = decode_folders(&mut r, &mut m)?;
                let _unknown = r.opt_u32()?;
                let private_folders = if r.remaining() >= 4 {
                    decode_folders(&mut r, &mut m)?
                } else {
                    Vec::new()
                };
                PeerMessage::SharedFileListResponse {
                    folders,
                    private_folders,
                }
            }
            FILE_SEARCH_RESPONSE => {
                let username = r.string()?;
                let token = r.u32()?;
                let files = decode_files(&mut r, &mut m)?;
                let free_slot = r.bool()?;
                let avg_speed = r.u32()?;
                let queue_length = r.u32()?;
                let _unknown = r.opt_u32()?;
                let private_files = if r.remaining() >= 4 {
                    decode_files(&mut r, &mut m)?
                } else {
                    Vec::new()
                };
                PeerMessage::FileSearchResponse(SearchResponse {
                    username,
                    token,
                    files,
                    free_slot,
                    avg_speed,
                    queue_length,
                    private_files,
                })
            }
            USER_INFO_REQUEST => PeerMessage::UserInfoRequest,
            USER_INFO_RESPONSE => {
                let description = r.string()?;
                let picture = if r.bool()? {
                    Some(r.bytes()?.to_vec())
                } else {
                    None
                };
                PeerMessage::UserInfoResponse(UserInfo {
                    description,
                    picture,
                    upload_slots: r.u32()?,
                    queue_size: r.u32()?,
                    slots_free: r.bool()?,
                    upload_permission: r.opt_u32()?,
                })
            }
            FOLDER_CONTENTS_REQUEST => PeerMessage::FolderContentsRequest {
                token: r.u32()?,
                folder: r.string()?,
            },
            FOLDER_CONTENTS_RESPONSE => PeerMessage::FolderContentsResponse {
                token: r.u32()?,
                folder: r.string()?,
                folders: decode_folders(&mut r, &mut m)?,
            },
            TRANSFER_REQUEST => {
                let direction = match r.u32()? {
                    0 => Direction::Download,
                    1 => Direction::Upload,
                    o => return Err(ProtoError::Invalid(format!("transfer direction {o}"))),
                };
                let token = r.u32()?;
                let filename = r.string()?;
                let size = if direction == Direction::Upload {
                    Some(r.u64()?)
                } else {
                    None
                };
                PeerMessage::TransferRequest {
                    direction,
                    token,
                    filename,
                    size,
                }
            }
            TRANSFER_RESPONSE => {
                let token = r.u32()?;
                let allowed = r.bool()?;
                let (size, reason) = if allowed {
                    (
                        if r.remaining() >= 8 {
                            Some(r.u64()?)
                        } else {
                            None
                        },
                        None,
                    )
                } else {
                    (
                        None,
                        if r.is_empty() {
                            None
                        } else {
                            Some(r.string()?)
                        },
                    )
                };
                PeerMessage::TransferResponse {
                    token,
                    allowed,
                    size,
                    reason,
                }
            }
            QUEUE_UPLOAD => PeerMessage::QueueUpload {
                filename: r.string()?,
            },
            PLACE_IN_QUEUE_RESPONSE => PeerMessage::PlaceInQueueResponse {
                filename: r.string()?,
                place: r.u32()?,
            },
            UPLOAD_FAILED => PeerMessage::UploadFailed {
                filename: r.string()?,
            },
            UPLOAD_DENIED => PeerMessage::UploadDenied {
                filename: r.string()?,
                reason: r.string()?,
            },
            PLACE_IN_QUEUE_REQUEST => PeerMessage::PlaceInQueueRequest {
                filename: r.string()?,
            },
            other => PeerMessage::Unknown {
                code: other,
                payload: body.to_vec(),
            },
        })
    }
}

/// `FileTransferInit`: raw `uint32` token sent by the uploader on an `F` connection.
pub fn encode_file_transfer_init(token: u32) -> [u8; 4] {
    token.to_le_bytes()
}

/// `FileOffset`: raw `uint64` sent by the downloader on an `F` connection.
pub fn encode_file_offset(offset: u64) -> [u8; 8] {
    offset.to_le_bytes()
}

/// Messages exchanged over `D` (distributed) connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistribMessage {
    Ping,
    Search {
        unknown: u32,
        username: String,
        token: u32,
        query: String,
    },
    BranchLevel(i32),
    BranchRoot(String),
    ChildDepth(u32),
    EmbeddedMessage {
        code: u8,
        message: Vec<u8>,
    },
    Unknown {
        code: u8,
        payload: Vec<u8>,
    },
}

pub mod dcode {
    pub const PING: u8 = 0;
    pub const SEARCH: u8 = 3;
    pub const BRANCH_LEVEL: u8 = 4;
    pub const BRANCH_ROOT: u8 = 5;
    pub const CHILD_DEPTH: u8 = 7;
    pub const EMBEDDED_MESSAGE: u8 = 93;
}

impl DistribMessage {
    pub fn encode(&self) -> Vec<u8> {
        use dcode::*;
        let mut w = Writer::new();
        let c = match self {
            DistribMessage::Ping => PING,
            DistribMessage::Search {
                unknown,
                username,
                token,
                query,
            } => {
                w.u32(*unknown).str(username).u32(*token).str(query);
                SEARCH
            }
            DistribMessage::BranchLevel(l) => {
                w.i32(*l);
                BRANCH_LEVEL
            }
            DistribMessage::BranchRoot(r) => {
                w.str(r);
                BRANCH_ROOT
            }
            DistribMessage::ChildDepth(d) => {
                w.u32(*d);
                CHILD_DEPTH
            }
            DistribMessage::EmbeddedMessage { code, message } => {
                w.u8(*code).raw(message);
                EMBEDDED_MESSAGE
            }
            DistribMessage::Unknown { code, payload } => {
                w.raw(payload);
                *code
            }
        };
        frame_u8(c, &w.into_inner())
    }

    /// Decode frame content (code + body).
    pub fn decode(content: &[u8]) -> Result<Self, ProtoError> {
        use dcode::*;
        let (c, body) = split_u8(content)?;
        let mut r = Reader::new(body);
        Ok(match c {
            PING => DistribMessage::Ping,
            SEARCH => DistribMessage::Search {
                unknown: r.u32()?,
                username: r.string()?,
                token: r.u32()?,
                query: r.string()?,
            },
            BRANCH_LEVEL => DistribMessage::BranchLevel(r.i32()?),
            BRANCH_ROOT => DistribMessage::BranchRoot(r.string()?),
            CHILD_DEPTH => DistribMessage::ChildDepth(r.u32()?),
            EMBEDDED_MESSAGE => DistribMessage::EmbeddedMessage {
                code: r.u8()?,
                message: r.rest().to_vec(),
            },
            other => DistribMessage::Unknown {
                code: other,
                payload: body.to_vec(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileEntry;

    fn content(frame: &[u8]) -> &[u8] {
        let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        assert_eq!(len, frame.len() - 4);
        &frame[4..]
    }

    #[test]
    fn peer_init_golden() {
        let pf = PeerInit::PierceFirewall { token: 0x0a0b0c0d };
        let f = pf.encode();
        assert_eq!(f, vec![5, 0, 0, 0, 0, 0x0d, 0x0c, 0x0b, 0x0a]);
        assert_eq!(PeerInit::decode(content(&f)).unwrap(), pf);

        let pi = PeerInit::PeerInit {
            username: "me".into(),
            conn_type: ConnType::Peer,
            token: 0,
        };
        let f = pi.encode();
        #[rustfmt::skip]
        let want = vec![
            16, 0, 0, 0,
            1,
            2, 0, 0, 0, b'm', b'e',
            1, 0, 0, 0, b'P',
            0, 0, 0, 0,
        ];
        assert_eq!(f, want);
        assert_eq!(PeerInit::decode(content(&f)).unwrap(), pi);
        assert!(PeerInit::decode(&[9]).is_err());
    }

    #[test]
    fn transfer_messages_golden() {
        let m = PeerMessage::TransferRequest {
            direction: Direction::Upload,
            token: 5,
            filename: "a\\b".into(),
            size: Some(1000),
        };
        let f = m.encode();
        #[rustfmt::skip]
        let want = vec![
            27, 0, 0, 0,
            40, 0, 0, 0,
            1, 0, 0, 0,
            5, 0, 0, 0,
            3, 0, 0, 0, b'a', b'\\', b'b',
            0xE8, 0x03, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(f, want);
        assert_eq!(PeerMessage::decode(content(&f)).unwrap(), m);

        let ok = PeerMessage::TransferResponse {
            token: 5,
            allowed: true,
            size: None,
            reason: None,
        };
        assert_eq!(ok.encode(), vec![9, 0, 0, 0, 41, 0, 0, 0, 5, 0, 0, 0, 1]);
        assert_eq!(PeerMessage::decode(content(&ok.encode())).unwrap(), ok);

        let deny = PeerMessage::TransferResponse {
            token: 5,
            allowed: false,
            size: None,
            reason: Some("Queued".into()),
        };
        assert_eq!(PeerMessage::decode(content(&deny.encode())).unwrap(), deny);

        let legacy = PeerMessage::TransferResponse {
            token: 1,
            allowed: true,
            size: Some(77),
            reason: None,
        };
        assert_eq!(
            PeerMessage::decode(content(&legacy.encode())).unwrap(),
            legacy
        );

        let q = PeerMessage::QueueUpload {
            filename: "x".into(),
        };
        assert_eq!(q.encode(), vec![9, 0, 0, 0, 43, 0, 0, 0, 1, 0, 0, 0, b'x']);
        let d = PeerMessage::UploadDenied {
            filename: "x".into(),
            reason: "Banned".into(),
        };
        assert_eq!(
            d.encode(),
            vec![
                19, 0, 0, 0, 50, 0, 0, 0, 1, 0, 0, 0, b'x', 6, 0, 0, 0, b'B', b'a', b'n', b'n',
                b'e', b'd'
            ]
        );
    }

    fn sample_files() -> Vec<FileEntry> {
        vec![
            FileEntry {
                path: "Music\\Album\\01.flac".into(),
                size: 30_000_000,
                extension: "flac".into(),
                attrs: vec![(1, 240), (4, 44100), (5, 16)],
            },
            FileEntry {
                path: "Music\\Album\\02.mp3".into(),
                size: 5_000_000,
                extension: String::new(),
                attrs: vec![(0, 320), (1, 200), (2, 0)],
            },
        ]
    }

    #[test]
    fn search_response_compressed_golden() {
        let s = SearchResponse {
            username: "u".into(),
            token: 9,
            files: sample_files(),
            free_slot: true,
            avg_speed: 100,
            queue_length: 2,
            private_files: vec![],
        };
        let f = PeerMessage::FileSearchResponse(s.clone()).encode();
        let c = content(&f);
        assert_eq!(&c[..4], &9u32.to_le_bytes());
        // The body after the code is a zlib stream.
        let raw = zlib_decompress(&c[4..]).unwrap();
        assert_eq!(&raw[..5], &[1, 0, 0, 0, b'u']);
        assert_eq!(&raw[5..9], &9u32.to_le_bytes());
        assert_eq!(&raw[9..13], &2u32.to_le_bytes());
        // Trailer: free slot, speed, queue, unknown, private count.
        let tail = &raw[raw.len() - 17..];
        assert_eq!(tail, &[1, 100, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            PeerMessage::decode(c).unwrap(),
            PeerMessage::FileSearchResponse(s.clone())
        );

        // Soulseek NS style: no unknown/private trailer.
        let mut w = Writer::new();
        w.str("u").u32(9);
        encode_files(&mut w, &s.files);
        w.bool(true).u32(100).u32(2);
        let mut content2 = 9u32.to_le_bytes().to_vec();
        content2.extend(zlib_compress(&w.into_inner()));
        assert_eq!(
            PeerMessage::decode(&content2).unwrap(),
            PeerMessage::FileSearchResponse(s)
        );
    }

    #[test]
    fn folder_and_list_roundtrip() {
        let folders = vec![Folder {
            path: "Music\\Album".into(),
            files: sample_files()
                .into_iter()
                .map(|mut f| {
                    f.path = crate::model::base_name(&f.path).to_string();
                    f
                })
                .collect(),
        }];
        for m in [
            PeerMessage::FolderContentsResponse {
                token: 3,
                folder: "Music\\Album".into(),
                folders: folders.clone(),
            },
            PeerMessage::SharedFileListResponse {
                folders: folders.clone(),
                private_folders: vec![],
            },
            PeerMessage::FolderContentsRequest {
                token: 3,
                folder: "Music\\Album".into(),
            },
            PeerMessage::GetShareFileList,
            PeerMessage::UserInfoRequest,
            PeerMessage::UserInfoResponse(UserInfo {
                description: "d".into(),
                picture: Some(vec![1, 2]),
                upload_slots: 2,
                queue_size: 0,
                slots_free: true,
                upload_permission: Some(1),
            }),
            PeerMessage::UserInfoResponse(UserInfo::default()),
            PeerMessage::PlaceInQueueRequest {
                filename: "f".into(),
            },
            PeerMessage::PlaceInQueueResponse {
                filename: "f".into(),
                place: 4,
            },
            PeerMessage::UploadFailed {
                filename: "f".into(),
            },
            PeerMessage::TransferRequest {
                direction: Direction::Download,
                token: 1,
                filename: "f".into(),
                size: None,
            },
            PeerMessage::Unknown {
                code: 1234,
                payload: vec![1],
            },
        ] {
            let f = m.encode();
            assert_eq!(PeerMessage::decode(content(&f)).unwrap(), m, "{m:?}");
        }
    }

    // ---- browse fixtures, built byte by byte from the documented layout
    // (Nicotine+ SLSKPROTOCOL.md, peer codes 4, 5, 36, 37; "File" and
    // "File Attribute" structures), independent of our Writer.

    fn le32(v: u32) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    fn pstr(s: &[u8]) -> Vec<u8> {
        let mut v = le32(s.len() as u32);
        v.extend_from_slice(s);
        v
    }

    /// File: uint8 code (1), string name, uint64 size, string ext,
    /// uint32 attr count, (uint32 code, uint32 value)*.
    fn file_bytes(name: &str, size: u64, attrs: &[(u32, u32)]) -> Vec<u8> {
        let mut v = vec![1u8];
        v.extend(pstr(name.as_bytes()));
        v.extend(size.to_le_bytes());
        v.extend(pstr(b""));
        v.extend(le32(attrs.len() as u32));
        for (c, x) in attrs {
            v.extend(le32(*c));
            v.extend(le32(*x));
        }
        v
    }

    /// uint32 dir count, (string dir, uint32 file count, file*)*.
    fn dirs_bytes(dirs: &[(&str, Vec<Vec<u8>>)]) -> Vec<u8> {
        let mut v = le32(dirs.len() as u32);
        for (d, files) in dirs {
            v.extend(pstr(d.as_bytes()));
            v.extend(le32(files.len() as u32));
            for f in files {
                v.extend_from_slice(f);
            }
        }
        v
    }

    fn album_dirs() -> (Vec<u8>, Vec<Folder>) {
        let flac = [(1, 245), (4, 96_000), (5, 24)];
        let mp3 = [(0, 320), (1, 201), (2, 1)];
        let raw = dirs_bytes(&[
            (
                "@@music\\Artist\\Album",
                vec![
                    file_bytes("01 - One.flac", 31_000_000, &flac),
                    file_bytes("folder.jpg", 120_000, &[]),
                ],
            ),
            (
                "@@music\\Artist\\Album\\CD2",
                vec![file_bytes("01 - Two.mp3", 8_000_000, &mp3)],
            ),
        ]);
        let fe = |p: &str, size: u64, attrs: &[(u32, u32)]| FileEntry {
            path: p.into(),
            size,
            extension: String::new(),
            attrs: attrs.to_vec(),
        };
        let folders = vec![
            Folder {
                path: "@@music\\Artist\\Album".into(),
                files: vec![
                    fe("01 - One.flac", 31_000_000, &flac),
                    fe("folder.jpg", 120_000, &[]),
                ],
            },
            Folder {
                path: "@@music\\Artist\\Album\\CD2".into(),
                files: vec![fe("01 - Two.mp3", 8_000_000, &mp3)],
            },
        ];
        (raw, folders)
    }

    #[test]
    fn browse_requests_golden() {
        // GetShareFileList (4): empty body.
        assert_eq!(
            PeerMessage::GetShareFileList.encode(),
            vec![4, 0, 0, 0, 4, 0, 0, 0]
        );
        assert_eq!(
            PeerMessage::decode(&[4, 0, 0, 0]).unwrap(),
            PeerMessage::GetShareFileList
        );
        // FolderContentsRequest (36): uint32 token, string folder; the
        // folder goes out byte for byte (backslashes, case, trailing \).
        let folder = "@@music\\Artist\\ALBUM (1999)\\";
        let m = PeerMessage::FolderContentsRequest {
            token: 0x0102_0304,
            folder: folder.into(),
        };
        let mut want = le32(4 + 4 + 4 + folder.len() as u32);
        want.extend(le32(36));
        want.extend([4, 3, 2, 1]);
        want.extend(pstr(folder.as_bytes()));
        assert_eq!(m.encode(), want);
        assert_eq!(PeerMessage::decode(&want[4..]).unwrap(), m);
    }

    #[test]
    fn folder_contents_response_golden() {
        let (dirs, folders) = album_dirs();
        // uint32 token, string folder, then the directory list; zlib.
        let mut raw = le32(77);
        raw.extend(pstr(b"@@music\\Artist\\Album"));
        raw.extend(&dirs);
        let m = PeerMessage::FolderContentsResponse {
            token: 77,
            folder: "@@music\\Artist\\Album".into(),
            folders: folders.clone(),
        };
        let f = m.encode();
        let c = content(&f);
        assert_eq!(&c[..4], &le32(37)[..]);
        assert_eq!(zlib_decompress(&c[4..]).unwrap(), raw);
        // Decode a frame built by "another client".
        let mut theirs = le32(37);
        theirs.extend(zlib_compress(&raw));
        assert_eq!(PeerMessage::decode(&theirs).unwrap(), m);
        let PeerMessage::FolderContentsResponse { folders: got, .. } =
            PeerMessage::decode(&theirs).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(got[0].files[0].sample_rate(), Some(96_000));
        assert_eq!(got[0].files[0].bit_depth(), Some(24));
        assert_eq!(got[1].files[0].bitrate(), Some(320));
        assert_eq!(got[1].files[0].vbr(), Some(true));
        assert_eq!(
            got[1].file_path(&got[1].files[0]),
            "@@music\\Artist\\Album\\CD2\\01 - Two.mp3"
        );
        // A file code of 0 is rejected (documented), and so is truncation.
        let mut bad = raw.clone();
        // token + folder + dir count + dir name + file count.
        let pos = 4 + (4 + 20) + 4 + (4 + 20) + 4;
        assert_eq!(bad[pos], 1);
        bad[pos] = 0;
        let mut z = le32(37);
        z.extend(zlib_compress(&bad));
        assert!(PeerMessage::decode(&z).is_err());
        let mut z = le32(37);
        z.extend(zlib_compress(&raw[..raw.len() - 3]));
        assert!(PeerMessage::decode(&z).is_err());
    }

    #[test]
    fn shared_file_list_response_golden() {
        let (dirs, folders) = album_dirs();
        let private = dirs_bytes(&[("@@music\\Private", vec![file_bytes("x.flac", 5, &[])])]);
        // Directories, uint32 unknown (0), private directories; zlib.
        let mut raw = dirs.clone();
        raw.extend(le32(0));
        raw.extend(&private);
        let m = PeerMessage::SharedFileListResponse {
            folders: folders.clone(),
            private_folders: vec![Folder {
                path: "@@music\\Private".into(),
                files: vec![FileEntry {
                    path: "x.flac".into(),
                    size: 5,
                    extension: String::new(),
                    attrs: vec![],
                }],
            }],
        };
        let f = m.encode();
        let c = content(&f);
        assert_eq!(&c[..4], &le32(5)[..]);
        assert_eq!(zlib_decompress(&c[4..]).unwrap(), raw);
        let mut theirs = le32(5);
        theirs.extend(zlib_compress(&raw));
        assert_eq!(PeerMessage::decode(&theirs).unwrap(), m);

        // Legacy (Soulseek NS / old clients): no unknown field and no
        // private list; "mp3" in the extension field; Latin-1 strings.
        let mut legacy = le32(1);
        legacy.extend(pstr(b"Music\\Bj\xF6rk"));
        legacy.extend(le32(1));
        legacy.push(1);
        legacy.extend(pstr(b"J\xF3ga.mp3"));
        legacy.extend(4_000_000u64.to_le_bytes());
        legacy.extend(pstr(b"mp3"));
        legacy.extend(le32(0));
        let mut z = le32(5);
        z.extend(zlib_compress(&legacy));
        let PeerMessage::SharedFileListResponse {
            folders,
            private_folders,
        } = PeerMessage::decode(&z).unwrap()
        else {
            panic!("not a share list")
        };
        assert!(private_folders.is_empty());
        assert_eq!(folders[0].path, "Music\\Bj\u{f6}rk");
        assert_eq!(folders[0].files[0].path, "J\u{f3}ga.mp3");
        assert_eq!(folders[0].files[0].extension, "mp3");
        assert_eq!(folders[0].files[0].ext(), "mp3");
        // Uncompressed bodies are not accepted.
        let mut plain = le32(5);
        plain.extend(&legacy);
        assert!(PeerMessage::decode(&plain).is_err());
    }

    #[test]
    fn bad_compressed_payload_is_error() {
        let mut c = 9u32.to_le_bytes().to_vec();
        c.extend_from_slice(b"garbage");
        assert!(PeerMessage::decode(&c).is_err());
    }

    #[test]
    fn distrib_golden() {
        let s = DistribMessage::Search {
            unknown: 49,
            username: "a".into(),
            token: 2,
            query: "q".into(),
        };
        let f = s.encode();
        #[rustfmt::skip]
        let want = vec![
            19, 0, 0, 0,
            3,
            49, 0, 0, 0,
            1, 0, 0, 0, b'a',
            2, 0, 0, 0,
            1, 0, 0, 0, b'q',
        ];
        assert_eq!(f, want);
        assert_eq!(DistribMessage::decode(content(&f)).unwrap(), s);
        for m in [
            DistribMessage::Ping,
            DistribMessage::BranchLevel(-1),
            DistribMessage::BranchRoot("r".into()),
            DistribMessage::ChildDepth(3),
            DistribMessage::EmbeddedMessage {
                code: 3,
                message: vec![1, 2],
            },
            DistribMessage::Unknown {
                code: 200,
                payload: vec![],
            },
        ] {
            assert_eq!(DistribMessage::decode(content(&m.encode())).unwrap(), m);
        }
        assert_eq!(
            DistribMessage::BranchLevel(2).encode(),
            vec![5, 0, 0, 0, 4, 2, 0, 0, 0]
        );
    }

    #[test]
    fn file_messages() {
        assert_eq!(encode_file_transfer_init(258), [2, 1, 0, 0]);
        assert_eq!(encode_file_offset(1 << 32), [0, 0, 0, 0, 1, 0, 0, 0]);
    }
}
