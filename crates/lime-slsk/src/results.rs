//! The results collected for one search: checked against the query, one
//! entry per user (later answers from the same user only add files not
//! seen yet), and capped so a very broad search can't grow without end.

use std::collections::{HashMap, HashSet};

use crate::model::SearchResponse;
use crate::query::SearchQuery;

/// Counters for one search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchStats {
    /// Users who sent at least one accepted file.
    pub users: usize,
    /// Accepted files.
    pub files: usize,
    /// Files dropped because their path doesn't match the query (peers
    /// that answer loosely or wrongly) or contains an excluded word.
    pub mismatched: usize,
    /// The result cap was reached: further answers are ignored.
    pub capped: bool,
    /// Still waiting for its turn to be sent (search rate limit).
    pub queued: bool,
}

#[derive(Debug, Clone)]
pub struct ResultSet {
    pub query: SearchQuery,
    responses: Vec<SearchResponse>,
    by_user: HashMap<String, usize>,
    seen: HashSet<(String, String)>,
    stats: SearchStats,
    max_files: usize,
}

impl ResultSet {
    pub fn new(query: SearchQuery, max_files: usize) -> ResultSet {
        ResultSet {
            query,
            responses: Vec::new(),
            by_user: HashMap::new(),
            seen: HashSet::new(),
            stats: SearchStats::default(),
            max_files: max_files.max(1),
        }
    }

    pub fn responses(&self) -> &[SearchResponse] {
        &self.responses
    }

    pub fn stats(&self) -> SearchStats {
        self.stats
    }

    pub fn set_queued(&mut self, q: bool) {
        self.stats.queued = q;
    }

    /// More answers are welcome.
    pub fn open(&self) -> bool {
        !self.stats.capped
    }

    /// Add an answer (its `username` already set from the connection).
    /// Returns the part that is new — matching files not seen before from
    /// this user — or `None` if nothing was added.
    pub fn add(&mut self, mut r: SearchResponse) -> Option<SearchResponse> {
        if self.stats.capped {
            return None;
        }
        let user = r.username.clone();
        let room = self.max_files.saturating_sub(self.stats.files);
        let mut keep = |files: Vec<crate::model::FileEntry>, room: &mut usize, st: &mut SearchStats| {
            let mut out = Vec::new();
            for f in files {
                if !self.query.matches_path(&f.path) {
                    st.mismatched += 1;
                    continue;
                }
                if *room == 0 {
                    st.capped = true;
                    break;
                }
                if self.seen.insert((user.clone(), f.path.clone())) {
                    *room -= 1;
                    out.push(f);
                }
            }
            out
        };
        let mut room_left = room;
        let mut st = self.stats;
        let files = keep(std::mem::take(&mut r.files), &mut room_left, &mut st);
        let private = keep(std::mem::take(&mut r.private_files), &mut room_left, &mut st);
        let added = files.len() + private.len();
        st.files += added;
        if st.files >= self.max_files {
            st.capped = true;
        }
        self.stats = st;
        if added == 0 {
            return None;
        }
        r.files = files;
        r.private_files = private;
        match self.by_user.get(&user) {
            Some(&i) => {
                let e = &mut self.responses[i];
                // Fresher availability figures.
                e.free_slot = r.free_slot;
                e.avg_speed = r.avg_speed;
                e.queue_length = r.queue_length;
                e.files.extend(r.files.iter().cloned());
                e.private_files.extend(r.private_files.iter().cloned());
            }
            None => {
                self.by_user.insert(user, self.responses.len());
                self.responses.push(r.clone());
                self.stats.users += 1;
            }
        }
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileEntry;

    fn resp(user: &str, paths: &[&str]) -> SearchResponse {
        SearchResponse {
            username: user.into(),
            token: 1,
            files: paths
                .iter()
                .map(|p| FileEntry { path: (*p).into(), size: 1, extension: String::new(), attrs: vec![] })
                .collect(),
            free_slot: true,
            avg_speed: 10,
            queue_length: 0,
            private_files: vec![],
        }
    }

    #[test]
    fn checks_dedups_and_caps() {
        let mut rs = ResultSet::new(SearchQuery::parse("quiet harbour -live"), 4);
        let a = rs.add(resp("bob", &["M\\Quiet Harbour\\01.flac", "M\\Other\\01.flac", "M\\Quiet Harbour Live\\01.flac"]));
        assert_eq!(a.unwrap().files.len(), 1);
        assert_eq!(rs.stats().mismatched, 2);
        // Same user again: only new files, merged into one entry.
        let b = rs.add(resp("bob", &["M\\Quiet Harbour\\01.flac", "M\\Quiet Harbour\\02.flac"]));
        assert_eq!(b.unwrap().files.len(), 1);
        assert!(rs.add(resp("bob", &["M\\Quiet Harbour\\01.flac"])).is_none());
        assert_eq!(rs.responses().len(), 1);
        assert_eq!(rs.responses()[0].files.len(), 2);
        // The cap.
        rs.add(resp("eve", &["Quiet Harbour\\1.mp3", "Quiet Harbour\\2.mp3", "Quiet Harbour\\3.mp3"]));
        let s = rs.stats();
        assert_eq!((s.users, s.files, s.capped), (2, 4, true));
        assert!(!rs.open());
        assert!(rs.add(resp("zed", &["Quiet Harbour\\x.mp3"])).is_none());
    }
}
