//! Library maintenance: duplicate finder and dead (missing-file) tracks.

use crate::{Db, Result};
use lime_smart::fold;
use std::collections::HashMap;
use std::path::Path;

/// How strict "duplicate" is. Title and artist must always match
/// (case- and diacritic-insensitive, surrounding whitespace ignored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DupOptions {
    /// Album must match too.
    pub same_album: bool,
    /// Durations must be within this many ms of a neighbour in the group
    /// (e.g. `Some(2000)`); `None` ignores duration.
    pub duration_tolerance_ms: Option<u64>,
}

impl Db {
    /// Groups of duplicate track ids (each group ≥ 2, ids ascending; groups
    /// in artist/title order).
    pub fn find_duplicates(&self, opts: DupOptions) -> Result<Vec<Vec<i64>>> {
        let mut st = self.conn.prepare(
            "SELECT id, title, artist, album, duration_ms FROM tracks ORDER BY k_artist, k_title, id",
        )?;
        let mut rows = st.query([])?;
        let mut index: HashMap<(String, String, String), usize> = HashMap::new();
        let mut groups: Vec<Vec<(i64, u64)>> = Vec::new();
        let norm = |s: Option<String>| fold(s.as_deref().unwrap_or("").trim());
        while let Some(r) = rows.next()? {
            let title = norm(r.get(1)?);
            if title.is_empty() {
                continue;
            }
            let key = (
                title,
                norm(r.get(2)?),
                if opts.same_album {
                    norm(r.get(3)?)
                } else {
                    String::new()
                },
            );
            let item = (r.get::<_, i64>(0)?, r.get::<_, i64>(4)? as u64);
            match index.get(&key) {
                Some(&g) => groups[g].push(item),
                None => {
                    index.insert(key, groups.len());
                    groups.push(vec![item]);
                }
            }
        }
        let mut out = Vec::new();
        for mut g in groups.into_iter().filter(|g| g.len() > 1) {
            match opts.duration_tolerance_ms {
                None => out.push(sorted_ids(&g)),
                Some(tol) => {
                    // Split into clusters of durations chained within `tol`.
                    g.sort_by_key(|&(id, d)| (d, id));
                    let mut cur: Vec<(i64, u64)> = Vec::new();
                    for item in g {
                        if cur.last().is_some_and(|&(_, d)| item.1 - d > tol) {
                            if cur.len() > 1 {
                                out.push(sorted_ids(&cur));
                            }
                            cur.clear();
                        }
                        cur.push(item);
                    }
                    if cur.len() > 1 {
                        out.push(sorted_ids(&cur));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Tracks whose file no longer exists (checks the file system; may be
    /// slow on network drives — run off the UI thread).
    pub fn dead_tracks(&self) -> Result<Vec<i64>> {
        self.dead_tracks_by(|p| Path::new(p).exists())
    }

    /// [`Db::dead_tracks`] with a custom existence check.
    pub fn dead_tracks_by(&self, mut exists: impl FnMut(&str) -> bool) -> Result<Vec<i64>> {
        let mut st = self
            .conn
            .prepare("SELECT id, path FROM tracks ORDER BY id")?;
        let mut rows = st.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let path: String = r.get(1)?;
            if !exists(&path) {
                out.push(r.get(0)?);
            }
        }
        Ok(out)
    }
}

fn sorted_ids(g: &[(i64, u64)]) -> Vec<i64> {
    let mut v: Vec<i64> = g.iter().map(|x| x.0).collect();
    v.sort_unstable();
    v
}
