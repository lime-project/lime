//! Browsing a user's shares: `FolderContentsRequest` with a fallback to the
//! full `SharedFileListResponse` (cut down to the folder) for peers that
//! ignore the request, answer with an empty listing (exact-case paths,
//! permissions), or send something we cannot decode.
//!
//! Every request is tracked by token until it is answered or fails with an
//! [`Event::BrowseFailed`]; nothing waits forever:
//! * connecting: the usual direct + indirect logic; a user the server
//!   reports offline (address `0.0.0.0`) fails at once, an unreachable one
//!   when both connection attempts are given up;
//! * connected: [`ClientConfig::browse_timeout`] for the folder answer, then
//!   [`ClientConfig::share_list_timeout`] for the share list;
//! * a connection that closes before answering is retried once on a fresh
//!   connection (a stale `P` connection accepts the write but never answers).
//!
//! [`ClientConfig::browse_timeout`]: super::ClientConfig::browse_timeout
//! [`ClientConfig::share_list_timeout`]: super::ClientConfig::share_list_timeout

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::engine::{Inner, PeerSlot};
use super::{BrowseError, Event};
use crate::model::Folder;
use crate::proto::peer::code;
use crate::proto::PeerMessage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// `FolderContentsRequest` sent.
    Folder,
    /// `GetShareFileList` sent (a whole-share browse, or the fallback).
    ShareList,
}

#[derive(Debug, Clone)]
pub(crate) struct BrowseReq {
    pub user: String,
    /// `None` = whole share.
    pub folder: Option<String>,
    pub stage: Stage,
    pub since: Instant,
    /// When the `P` connection was first seen up for this stage.
    pub connected_at: Option<Instant>,
    /// Re-sent once after the connection closed without an answer.
    pub resent: bool,
}

/// Comparison key for remote folder paths: case-insensitive, either
/// separator, no trailing separator. Only for matching; requests always
/// carry the path exactly as the peer reported it.
pub fn folder_key(p: &str) -> String {
    p.trim_end_matches(['\\', '/'])
        .chars()
        .map(|c| if c == '/' { '\\' } else { c })
        .flat_map(char::to_lowercase)
        .collect()
}

/// True if `path` is `folder` or inside it.
pub fn within(path: &str, folder: &str) -> bool {
    let (p, f) = (folder_key(path), folder_key(folder));
    p == f || (p.len() > f.len() && p.starts_with(&f) && p[f.len()..].starts_with('\\'))
}

/// The part of a share list at or below `folder`.
pub fn cut_folder(folders: &[Folder], folder: &str) -> Vec<Folder> {
    folders
        .iter()
        .filter(|d| within(&d.path, folder))
        .cloned()
        .collect()
}

fn file_count(folders: &[Folder]) -> usize {
    folders.iter().map(|f| f.files.len()).sum()
}

impl Inner {
    pub fn browse_folder(&self, user: &str, folder: &str) -> u32 {
        let token = self.token();
        self.lock().browses.insert(
            token,
            BrowseReq {
                user: user.to_string(),
                folder: Some(folder.to_string()),
                stage: Stage::Folder,
                since: Instant::now(),
                connected_at: None,
                resent: false,
            },
        );
        self.send_peer(
            user,
            PeerMessage::FolderContentsRequest {
                token,
                folder: folder.to_string(),
            },
        );
        token
    }

    pub fn browse_user(&self, user: &str) -> u32 {
        let token = self.token();
        let in_flight = {
            let mut st = self.lock();
            let busy = st
                .browses
                .values()
                .any(|b| b.user == user && b.stage == Stage::ShareList);
            st.browses.insert(
                token,
                BrowseReq {
                    user: user.to_string(),
                    folder: None,
                    stage: Stage::ShareList,
                    since: Instant::now(),
                    connected_at: None,
                    resent: false,
                },
            );
            busy
        };
        // One share list answers every waiting request.
        if !in_flight {
            self.send_peer(user, PeerMessage::GetShareFileList);
        }
        token
    }

    fn emit_failed(&self, token: u32, b: BrowseReq, error: BrowseError) {
        self.emit(Event::BrowseFailed {
            user: b.user,
            token,
            folder: b.folder,
            error,
        });
    }

    /// Folder stage → ask for the whole share list instead.
    fn browse_fall_back(&self, token: u32) {
        let send_to = {
            let mut st = self.lock();
            let Some(b) = st.browses.get_mut(&token) else {
                return;
            };
            if b.stage != Stage::Folder {
                return;
            }
            let now = Instant::now();
            b.stage = Stage::ShareList;
            b.since = now;
            b.resent = false;
            if b.connected_at.is_some() {
                b.connected_at = Some(now);
            }
            let user = b.user.clone();
            let dup = st
                .browses
                .iter()
                .any(|(t, o)| *t != token && o.user == user && o.stage == Stage::ShareList);
            (!dup).then_some(user)
        };
        if let Some(u) = send_to {
            self.send_peer(&u, PeerMessage::GetShareFileList);
        }
    }

    /// A `FolderContentsResponse` arrived from `user`.
    pub fn browse_folder_response(
        &self,
        user: &str,
        token: u32,
        folder: String,
        folders: Vec<Folder>,
    ) {
        // By token first; many clients echo it, some send another one (or
        // zero), so fall back to the folder path (any case).
        let found = {
            let st = self.lock();
            let mine = |b: &BrowseReq| b.user == user && b.folder.is_some();
            if st.browses.get(&token).is_some_and(mine) {
                Some(token)
            } else {
                let key = folder_key(&folder);
                st.browses
                    .iter()
                    .filter(|(_, b)| mine(b))
                    .find(|(_, b)| b.folder.as_deref().map(folder_key) == Some(key.clone()))
                    .map(|(t, _)| *t)
            }
        };
        match found {
            // An empty answer: the peer wants the exact path, refuses
            // folder requests, or the folder is gone. The share list tells.
            Some(t) if file_count(&folders) == 0 => self.browse_fall_back(t),
            Some(t) => {
                let b = self.lock().browses.remove(&t);
                if let Some(b) = b {
                    self.emit(Event::FolderContents {
                        user: user.to_string(),
                        token: t,
                        folder: b.folder.unwrap_or(folder),
                        folders,
                    });
                }
            }
            // Unsolicited: never reaches the UI.
            None => {}
        }
    }

    /// A `SharedFileListResponse` arrived from `user`.
    pub fn browse_share_list(&self, user: &str, folders: Vec<Folder>) {
        let reqs: Vec<(u32, BrowseReq)> = {
            let st = self.lock();
            st.browses
                .iter()
                .filter(|(_, b)| b.user == user)
                .map(|(t, b)| (*t, b.clone()))
                .collect()
        };
        // Only a whole-share request gets the whole list; an unsolicited
        // list never reaches the UI.
        let mut whole = false;
        for (t, b) in reqs {
            match (&b.folder, b.stage) {
                (None, _) => {
                    self.lock().browses.remove(&t);
                    whole = true;
                }
                (Some(f), stage) => {
                    let cut = cut_folder(&folders, f);
                    if !cut.is_empty() {
                        if self.lock().browses.remove(&t).is_some() {
                            self.emit(Event::FolderContents {
                                user: user.to_string(),
                                token: t,
                                folder: f.clone(),
                                folders: cut,
                            });
                        }
                    } else if stage == Stage::ShareList {
                        // Still waiting for the folder answer otherwise.
                        if let Some(b) = self.lock().browses.remove(&t) {
                            self.emit_failed(t, b, BrowseError::NotShared);
                        }
                    }
                }
            }
        }
        if whole {
            self.emit(Event::SharedFileList {
                user: user.to_string(),
                folders,
            });
        }
    }

    /// A browse answer from `user` (message `code`) could not be decoded.
    pub fn browse_bad_response(&self, user: &str, msg_code: u32) {
        let (folder_stage, list_stage): (Vec<u32>, Vec<u32>) = {
            let st = self.lock();
            let of = |s: Stage| -> Vec<u32> {
                st.browses
                    .iter()
                    .filter(|(_, b)| b.user == user && b.stage == s)
                    .map(|(t, _)| *t)
                    .collect()
            };
            (of(Stage::Folder), of(Stage::ShareList))
        };
        match msg_code {
            code::FOLDER_CONTENTS_RESPONSE => {
                for t in folder_stage {
                    self.browse_fall_back(t);
                }
            }
            code::SHARED_FILE_LIST_RESPONSE => {
                for t in list_stage {
                    let b = self.lock().browses.remove(&t);
                    if let Some(b) = b {
                        self.emit_failed(t, b, BrowseError::BadResponse);
                    }
                }
            }
            _ => {}
        }
    }

    /// Connecting to `user` failed (both ways, or the user is offline).
    pub fn browse_unreachable(&self, user: &str) {
        let (failed, offline) = {
            let mut st = self.lock();
            let ts: Vec<u32> = st
                .browses
                .iter()
                .filter(|(_, b)| b.user == user)
                .map(|(t, _)| *t)
                .collect();
            let v: Vec<(u32, BrowseReq)> = ts
                .into_iter()
                .filter_map(|t| st.browses.remove(&t).map(|b| (t, b)))
                .collect();
            (v, st.offline.contains(user))
        };
        let error = if offline {
            BrowseError::Offline
        } else {
            BrowseError::Unreachable
        };
        for (t, b) in failed {
            self.emit_failed(t, b, error);
        }
    }

    /// The current `P` connection to `user` closed: every request of that
    /// user went out on it (or on an older one) and is still unanswered, so
    /// send it once more on a fresh connection.
    pub fn browse_conn_closed(&self, user: &str) {
        let resend: Vec<PeerMessage> = {
            let mut st = self.lock();
            let mut list_sent = false;
            let mut out = Vec::new();
            for (t, b) in st.browses.iter_mut() {
                if b.user != user || b.resent {
                    continue;
                }
                b.resent = true;
                b.connected_at = None;
                b.since = Instant::now();
                match (b.stage, &b.folder) {
                    (Stage::Folder, Some(f)) => out.push(PeerMessage::FolderContentsRequest {
                        token: *t,
                        folder: f.clone(),
                    }),
                    _ if !list_sent => {
                        list_sent = true;
                        out.push(PeerMessage::GetShareFileList);
                    }
                    _ => {}
                }
            }
            out
        };
        if self.is_shutdown() {
            return;
        }
        for m in resend {
            self.send_peer(user, m);
        }
    }

    /// Ticker: start the answer clocks once connected, fall back / time out.
    pub fn tick_browses(&self) {
        let now = Instant::now();
        let mut fall_back = Vec::new();
        let mut fail = Vec::new();
        {
            let mut guard = self.lock();
            let st = &mut *guard;
            if st.browses.is_empty() {
                return;
            }
            let connected: HashSet<&String> = st
                .peers
                .iter()
                .filter(|(_, s)| matches!(s, PeerSlot::Connected(_)))
                .map(|(u, _)| u)
                .collect();
            // Safety net if connection bookkeeping never reports back.
            let connect_limit =
                self.cfg.indirect_timeout + self.cfg.connect_timeout + Duration::from_secs(10);
            for (t, b) in st.browses.iter_mut() {
                if b.connected_at.is_none() && connected.contains(&b.user) {
                    b.connected_at = Some(now);
                }
                match b.connected_at {
                    Some(c) => {
                        let limit = match b.stage {
                            Stage::Folder => self.cfg.browse_timeout,
                            Stage::ShareList => self.cfg.share_list_timeout,
                        };
                        if now.duration_since(c) > limit {
                            match b.stage {
                                Stage::Folder => fall_back.push(*t),
                                Stage::ShareList => fail.push((*t, BrowseError::NoResponse)),
                            }
                        }
                    }
                    None if now.duration_since(b.since) > connect_limit => {
                        let e = if st.offline.contains(&b.user) {
                            BrowseError::Offline
                        } else {
                            BrowseError::Unreachable
                        };
                        fail.push((*t, e));
                    }
                    None => {}
                }
            }
        }
        for t in fall_back {
            self.browse_fall_back(t);
        }
        for (t, e) in fail {
            let b = self.lock().browses.remove(&t);
            if let Some(b) = b {
                self.emit_failed(t, b, e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_matching() {
        assert_eq!(folder_key("Music\\Album\\"), "music\\album");
        assert!(within("music\\ALBUM", "Music\\Album"));
        assert!(within("Music\\Album\\CD1", "Music\\Album\\"));
        assert!(within("Music/Album/CD1", "Music\\Album"));
        assert!(!within("Music\\Album 2", "Music\\Album"));
        assert!(!within("Music", "Music\\Album"));
        let fs = vec![
            Folder {
                path: "@@x\\Music\\Album".into(),
                files: vec![],
            },
            Folder {
                path: "@@x\\Music\\Album\\CD2".into(),
                files: vec![],
            },
            Folder {
                path: "@@x\\Music\\Albums".into(),
                files: vec![],
            },
        ];
        assert_eq!(cut_folder(&fs, "@@X\\music\\album").len(), 2);
    }
}
