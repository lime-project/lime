//! Manual, smart and folder playlists (spec 02), with nesting and ordering.

use crate::{fts_query, now_unix, Db, Error, Result, SortBy};
use lime_smart::{
    compile_filter, compile_select, Ctx, Field, Limit, LimitUnit, Op, PlaylistRef, Rule, RuleSet,
    SelectBy, SmartPlaylist, SqlValue, Value,
};
use rusqlite::types::Value as SqlParam;
use rusqlite::{params, params_from_iter, OptionalExtension};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistKind {
    Manual,
    Smart,
    Folder,
}

impl PlaylistKind {
    fn code(self) -> i64 {
        match self {
            PlaylistKind::Manual => 0,
            PlaylistKind::Smart => 1,
            PlaylistKind::Folder => 2,
        }
    }

    fn from_code(c: i64) -> Self {
        match c {
            1 => PlaylistKind::Smart,
            2 => PlaylistKind::Folder,
            _ => PlaylistKind::Manual,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playlist {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub kind: PlaylistKind,
    /// Order among siblings.
    pub position: i64,
    /// Key of a seeded built-in list ("recently_added", …), if any.
    pub builtin: Option<String>,
    /// Rules of a smart playlist (None for others, or unreadable JSON).
    pub smart: Option<SmartPlaylist>,
    /// Remembered view sort (column, descending); `None` = natural order.
    pub view_sort: Option<(SortBy, bool)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistNode {
    pub playlist: Playlist,
    pub children: Vec<PlaylistNode>,
}

const COLS: &str = "id, parent_id, name, kind, position, builtin, rules_json, view_sort, view_desc";

fn row_to_playlist(r: &rusqlite::Row<'_>) -> rusqlite::Result<Playlist> {
    let kind = PlaylistKind::from_code(r.get(3)?);
    let rules: Option<String> = r.get(6)?;
    let sort: Option<String> = r.get(7)?;
    Ok(Playlist {
        id: r.get(0)?,
        parent_id: r.get(1)?,
        name: r.get(2)?,
        kind,
        position: r.get(4)?,
        builtin: r.get(5)?,
        smart: if kind == PlaylistKind::Smart {
            rules.and_then(|j| SmartPlaylist::from_json(&j).ok())
        } else {
            None
        },
        view_sort: sort
            .as_deref()
            .and_then(SortBy::from_name)
            .map(|s| Ok::<_, rusqlite::Error>((s, r.get::<_, bool>(8)?)))
            .transpose()?,
    })
}

fn to_params(v: &[SqlValue]) -> Vec<SqlParam> {
    v.iter()
        .map(|p| match p {
            SqlValue::Int(i) => SqlParam::Integer(*i),
            SqlValue::Text(s) => SqlParam::Text(s.clone()),
        })
        .collect()
}

impl Db {
    // ------------------------------------------------------------ create --

    /// New manual playlist at the end of `parent` (a folder, or top level).
    pub fn create_playlist(&self, name: &str, parent: Option<i64>) -> Result<i64> {
        self.insert_playlist(name, parent, PlaylistKind::Manual, None)
    }

    pub fn create_folder(&self, name: &str, parent: Option<i64>) -> Result<i64> {
        self.insert_playlist(name, parent, PlaylistKind::Folder, None)
    }

    /// New smart playlist. Rules are validated (including playlist-reference
    /// cycles); a non-live playlist gets its snapshot computed now.
    pub fn create_smart_playlist(
        &self,
        name: &str,
        parent: Option<i64>,
        rules: &SmartPlaylist,
    ) -> Result<i64> {
        rules.validate()?;
        self.atomic(|| {
            let id =
                self.insert_playlist(name, parent, PlaylistKind::Smart, Some(&rules.to_json()))?;
            self.check_and_snapshot(id, rules)?;
            Ok(id)
        })
    }

    fn insert_playlist(
        &self,
        name: &str,
        parent: Option<i64>,
        kind: PlaylistKind,
        rules: Option<&str>,
    ) -> Result<i64> {
        self.check_parent(parent)?;
        let pos: i64 = self.conn.query_row(
            "SELECT coalesce(max(position) + 1, 0) FROM playlists WHERE parent_id IS ?",
            [parent],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO playlists (parent_id, name, kind, rules_json, position) VALUES (?, ?, ?, ?, ?)",
            params![parent, name, kind.code(), rules, pos],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn check_parent(&self, parent: Option<i64>) -> Result<()> {
        if let Some(p) = parent {
            match self.playlist(p)? {
                Some(pl) if pl.kind == PlaylistKind::Folder => {}
                Some(_) => return Err(Error::Invalid(format!("playlist {p} is not a folder"))),
                None => return Err(Error::NotFound(p)),
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------- read --

    pub fn playlist(&self, id: i64) -> Result<Option<Playlist>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLS} FROM playlists WHERE id = ?"),
                [id],
                row_to_playlist,
            )
            .optional()?)
    }

    /// Id of a seeded built-in playlist by key (see [`crate::View::builtin_key`]).
    pub fn builtin_playlist(&self, key: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT id FROM playlists WHERE builtin = ?", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Direct children of `parent` (None = top level), in order.
    pub fn playlist_children(&self, parent: Option<i64>) -> Result<Vec<Playlist>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {COLS} FROM playlists WHERE parent_id IS ? ORDER BY position, id"
        ))?;
        let rows = st.query_map([parent], row_to_playlist)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The whole sidebar tree.
    pub fn playlist_tree(&self) -> Result<Vec<PlaylistNode>> {
        let mut all = {
            let mut st = self.conn.prepare(&format!(
                "SELECT {COLS} FROM playlists ORDER BY position, id"
            ))?;
            let rows = st.query_map([], row_to_playlist)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        fn build(parent: Option<i64>, all: &mut Vec<Playlist>) -> Vec<PlaylistNode> {
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(all)
                .into_iter()
                .partition(|p| p.parent_id == parent);
            *all = rest;
            mine.into_iter()
                .map(|p| {
                    let children = if p.kind == PlaylistKind::Folder {
                        build(Some(p.id), all)
                    } else {
                        Vec::new()
                    };
                    PlaylistNode {
                        playlist: p,
                        children,
                    }
                })
                .collect()
        }
        Ok(build(None, &mut all))
    }

    /// All playlists flattened depth-first in sidebar order, with depth.
    pub fn playlists(&self) -> Result<Vec<(usize, Playlist)>> {
        fn walk(nodes: Vec<PlaylistNode>, depth: usize, out: &mut Vec<(usize, Playlist)>) {
            for n in nodes {
                out.push((depth, n.playlist));
                walk(n.children, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(self.playlist_tree()?, 0, &mut out);
        Ok(out)
    }

    /// Manual playlists that contain `track`.
    pub fn playlists_containing(&self, track: i64) -> Result<Vec<i64>> {
        let mut st = self.conn.prepare_cached(
            "SELECT DISTINCT pi.playlist_id FROM playlist_items pi JOIN playlists p ON p.id = pi.playlist_id
             WHERE pi.track_id = ? AND p.kind = 0 ORDER BY pi.playlist_id",
        )?;
        let rows = st.query_map([track], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ------------------------------------------------------------ modify --

    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        if self.conn.execute(
            "UPDATE playlists SET name = ? WHERE id = ?",
            params![name, id],
        )? == 0
        {
            return Err(Error::NotFound(id));
        }
        Ok(())
    }

    /// Delete a playlist; a folder takes its contents with it. Smart rules
    /// that referenced it then match nothing for that rule.
    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        self.atomic(|| {
            // Explicit recursion (does not rely on PRAGMA foreign_keys).
            for c in self.playlist_children(Some(id))? {
                self.delete_playlist(c.id)?;
            }
            self.conn
                .execute("DELETE FROM playlist_items WHERE playlist_id = ?", [id])?;
            self.conn
                .execute("DELETE FROM playlists WHERE id = ?", [id])?;
            Ok(())
        })
    }

    /// Move a playlist into `parent` (a folder or top level) at sibling
    /// index `index` (clamped). Moving a folder into itself or a descendant
    /// is an error.
    pub fn move_playlist(&self, id: i64, parent: Option<i64>, index: usize) -> Result<()> {
        self.playlist(id)?.ok_or(Error::NotFound(id))?;
        self.check_parent(parent)?;
        let mut p = parent;
        while let Some(pid) = p {
            if pid == id {
                return Err(Error::Invalid("cannot move a folder into itself".into()));
            }
            p = self.playlist(pid)?.and_then(|x| x.parent_id);
        }
        self.atomic(|| {
            let mut sib: Vec<i64> = self
                .playlist_children(parent)?
                .into_iter()
                .map(|p| p.id)
                .filter(|&x| x != id)
                .collect();
            sib.insert(index.min(sib.len()), id);
            self.conn.execute(
                "UPDATE playlists SET parent_id = ? WHERE id = ?",
                params![parent, id],
            )?;
            let mut st = self
                .conn
                .prepare_cached("UPDATE playlists SET position = ? WHERE id = ?")?;
            for (i, s) in sib.iter().enumerate() {
                st.execute(params![i as i64, s])?;
            }
            Ok(())
        })
    }

    /// Remember the view sort for a playlist (`None` = natural order).
    pub fn set_playlist_sort(&self, id: i64, sort: Option<(SortBy, bool)>) -> Result<()> {
        self.conn.execute(
            "UPDATE playlists SET view_sort = ?, view_desc = ? WHERE id = ?",
            params![sort.map(|s| s.0.as_str()), sort.is_some_and(|s| s.1), id],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------- smart --

    pub fn smart_rules(&self, id: i64) -> Result<Option<SmartPlaylist>> {
        Ok(self.playlist(id)?.and_then(|p| p.smart))
    }

    /// Replace a smart playlist's rules (validated; snapshot refreshed when
    /// not live).
    pub fn set_smart_rules(&self, id: i64, rules: &SmartPlaylist) -> Result<()> {
        rules.validate()?;
        match self.playlist(id)? {
            Some(p) if p.kind == PlaylistKind::Smart => {}
            Some(_) => {
                return Err(Error::Invalid(format!(
                    "playlist {id} is not a smart playlist"
                )))
            }
            None => return Err(Error::NotFound(id)),
        }
        self.atomic(|| {
            self.conn.execute(
                "UPDATE playlists SET rules_json = ? WHERE id = ?",
                params![rules.to_json(), id],
            )?;
            self.check_and_snapshot(id, rules)
        })
    }

    /// Re-evaluate a smart playlist: a new random selection when
    /// `reshuffle` (random "selected by"), and a fresh snapshot when it is
    /// not live.
    pub fn refresh_smart(&self, id: i64, reshuffle: bool) -> Result<()> {
        let Some(mut rules) = self.smart_rules(id)? else {
            return Err(Error::NotFound(id));
        };
        if reshuffle {
            // Mix the old seed with the current time in nanoseconds
            // (splitmix64) so every reshuffle — even several within one
            // second — gives a new selection. Kept below 2^44 as before.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let mut z = rules.random_seed ^ nanos ^ 0x9E37_79B9_7F4A_7C15;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let mut seed = z >> 20;
            if seed == rules.random_seed {
                seed ^= 1;
            }
            rules.random_seed = seed;
        }
        self.set_smart_rules(id, &rules)
    }

    fn check_and_snapshot(&self, id: i64, rules: &SmartPlaylist) -> Result<()> {
        let resolve = |pid| self.playlist_ref(pid);
        let ctx = self.smart_ctx(&resolve).for_playlist(id);
        let q = compile_select(rules, &ctx)?; // also detects cycles
        if !rules.live {
            let ids = self.query_param_ids(&q.sql, to_params(&q.params))?;
            self.write_items(id, &ids)?;
        } else {
            self.conn
                .execute("DELETE FROM playlist_items WHERE playlist_id = ?", [id])?;
        }
        Ok(())
    }

    fn smart_ctx<'a>(&self, resolve: &'a dyn Fn(i64) -> PlaylistRef) -> Ctx<'a> {
        Ctx::new(now_unix(), self.utc_offset).with_resolver(resolve)
    }

    /// How a "Playlist is" rule sees playlist `id`.
    fn playlist_ref(&self, id: i64) -> PlaylistRef {
        match self.playlist(id) {
            Ok(Some(p)) => match p.kind {
                PlaylistKind::Manual => PlaylistRef::Manual,
                PlaylistKind::Smart => match p.smart {
                    Some(sp) if sp.live => PlaylistRef::Smart(Box::new(sp)),
                    Some(_) => PlaylistRef::Manual, // snapshot
                    None => PlaylistRef::Missing,
                },
                PlaylistKind::Folder => PlaylistRef::Folder(
                    self.playlist_children(Some(id))
                        .map(|c| c.into_iter().map(|p| p.id).collect())
                        .unwrap_or_default(),
                ),
            },
            _ => PlaylistRef::Missing,
        }
    }

    // ------------------------------------------------------------- items --

    /// Raw item list (track ids in playlist order, duplicates included) of a
    /// manual playlist or the snapshot of a non-live smart playlist.
    pub fn playlist_items(&self, id: i64) -> Result<Vec<i64>> {
        let mut st = self.conn.prepare_cached(
            "SELECT track_id FROM playlist_items WHERE playlist_id = ? ORDER BY pos",
        )?;
        let rows = st.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn manual(&self, id: i64) -> Result<()> {
        match self.playlist(id)? {
            Some(p) if p.kind == PlaylistKind::Manual => Ok(()),
            Some(_) => Err(Error::Invalid(format!(
                "playlist {id} is not a manual playlist"
            ))),
            None => Err(Error::NotFound(id)),
        }
    }

    fn write_items(&self, id: i64, items: &[i64]) -> Result<()> {
        self.conn
            .execute("DELETE FROM playlist_items WHERE playlist_id = ?", [id])?;
        let mut st = self.conn.prepare_cached(
            "INSERT INTO playlist_items (playlist_id, pos, track_id) VALUES (?, ?, ?)",
        )?;
        for (i, t) in items.iter().enumerate() {
            st.execute(params![id, i as i64, t])?;
        }
        Ok(())
    }

    fn edit_items(&self, id: i64, f: impl FnOnce(&mut Vec<i64>)) -> Result<()> {
        self.manual(id)?;
        self.atomic(|| {
            let mut items = self.playlist_items(id)?;
            f(&mut items);
            self.write_items(id, &items)
        })
    }

    /// Replace the whole item list (importers).
    pub fn playlist_set_items(&self, id: i64, tracks: &[i64]) -> Result<()> {
        self.edit_items(id, |v| *v = tracks.to_vec())
    }

    /// Insert tracks at position `at` (None = append). Duplicates allowed.
    pub fn playlist_add(&self, id: i64, tracks: &[i64], at: Option<usize>) -> Result<()> {
        self.edit_items(id, |v| {
            let at = at.unwrap_or(v.len()).min(v.len());
            v.splice(at..at, tracks.iter().copied());
        })
    }

    /// Remove the items at the given positions (indices into
    /// [`Db::playlist_items`]).
    pub fn playlist_remove_at(&self, id: i64, positions: &[usize]) -> Result<()> {
        let drop: HashSet<usize> = positions.iter().copied().collect();
        self.edit_items(id, |v| {
            let mut i = 0;
            v.retain(|_| {
                i += 1;
                !drop.contains(&(i - 1))
            });
        })
    }

    /// Remove every occurrence of the given tracks.
    pub fn playlist_remove_tracks(&self, id: i64, tracks: &[i64]) -> Result<()> {
        let drop: HashSet<i64> = tracks.iter().copied().collect();
        self.edit_items(id, |v| v.retain(|t| !drop.contains(t)))
    }

    /// Move the items at `positions` (keeping their relative order) so they
    /// land before the item that was at index `to` (`to` = len → end).
    pub fn playlist_move(&self, id: i64, positions: &[usize], to: usize) -> Result<()> {
        let sel: HashSet<usize> = positions.iter().copied().collect();
        self.edit_items(id, |v| {
            let (mut moved, mut rest) = (Vec::new(), Vec::new());
            for (i, t) in v.iter().enumerate() {
                if sel.contains(&i) {
                    moved.push(*t)
                } else {
                    rest.push(*t)
                }
            }
            let before = (0..to.min(v.len())).filter(|i| sel.contains(i)).count();
            let at = (to.min(v.len()) - before).min(rest.len());
            rest.splice(at..at, moved);
            *v = rest;
        })
    }

    // ------------------------------------------------------------ query --

    /// Track ids shown for a playlist, optionally narrowed by a search.
    ///
    /// `sort = None` uses the playlist's remembered sort, else its natural
    /// order: playlist order for manual lists (and snapshots), "selected by"
    /// order for limited smart lists, album order otherwise. Folders show
    /// the union of their contents.
    pub fn playlist_ids(
        &self,
        id: i64,
        search: Option<&str>,
        sort: Option<SortBy>,
        desc: bool,
    ) -> Result<Vec<i64>> {
        let pl = self.playlist(id)?.ok_or(Error::NotFound(id))?;
        let sort = sort.map(|s| (s, desc)).or(pl.view_sort);
        let fts = search.map(fts_query).filter(|q| !q.is_empty());
        let fts_cond = " AND t.id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?)";

        let snapshot = match pl.kind {
            PlaylistKind::Manual => true,
            PlaylistKind::Smart => !pl.smart.as_ref().is_some_and(|s| s.live),
            PlaylistKind::Folder => false,
        };
        if snapshot {
            let mut params = vec![SqlParam::Integer(id)];
            let mut sql = String::from("SELECT t.id FROM playlist_items pi JOIN tracks t ON t.id = pi.track_id WHERE pi.playlist_id = ?");
            if let Some(q) = fts {
                sql.push_str(fts_cond);
                params.push(SqlParam::Text(q));
            }
            match sort {
                Some((s, d)) => sql.push_str(&format!(" ORDER BY {}, pi.pos", s.order_sql(d))),
                None => sql.push_str(" ORDER BY pi.pos"),
            }
            return self.query_param_ids(&sql, params);
        }

        let rules = match pl.kind {
            PlaylistKind::Smart => pl.smart.unwrap_or_default(),
            _ => SmartPlaylist::new(RuleSet::all([Rule::new(
                Field::Playlist,
                Op::Is,
                Value::Playlist(id),
            )
            .into()])),
        };
        let resolve = |pid| self.playlist_ref(pid);
        let ctx = self.smart_ctx(&resolve);
        let ctx = if pl.kind == PlaylistKind::Smart {
            ctx.for_playlist(id)
        } else {
            ctx
        };

        if sort.is_none() && rules.limit.is_some() {
            // Selection order, then filter by the search.
            let q = compile_select(&rules, &ctx)?;
            let ids = self.query_param_ids(&q.sql, to_params(&q.params))?;
            return match fts {
                None => Ok(ids),
                Some(f) => {
                    let hits: HashSet<i64> = self
                        .query_param_ids(
                            "SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?",
                            vec![SqlParam::Text(f)],
                        )?
                        .into_iter()
                        .collect();
                    Ok(ids.into_iter().filter(|i| hits.contains(i)).collect())
                }
            };
        }
        let q = compile_filter(&rules, &ctx)?;
        let mut params = to_params(&q.params);
        let mut sql = format!("SELECT t.id FROM tracks t WHERE {}", q.sql);
        if let Some(f) = fts {
            sql.push_str(fts_cond);
            params.push(SqlParam::Text(f));
        }
        let (s, d) = sort.unwrap_or((SortBy::Album, false));
        sql.push_str(&format!(" ORDER BY {}", s.order_sql(d)));
        self.query_param_ids(&sql, params)
    }

    fn query_param_ids(&self, sql: &str, params: Vec<SqlParam>) -> Result<Vec<i64>> {
        let mut st = self.conn.prepare_cached(sql)?;
        let rows = st.query_map(params_from_iter(params), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---------------------------------------------------------- builtins --

    /// Create the default smart playlists once (equivalents of the built-in
    /// [`crate::View`]s). Deleting one later does not bring it back.
    pub(crate) fn seed_builtin_playlists(&self) -> Result<()> {
        if self.meta_get("builtins_seeded")?.is_some() {
            return Ok(());
        }
        let rule = |f, op, v| -> lime_smart::Node { Rule::new(f, op, v).into() };
        type Def = (
            &'static str,
            &'static str,
            SmartPlaylist,
            Option<(SortBy, bool)>,
        );
        let defs: [Def; 4] = [
            (
                "recently_added",
                "Recently Added",
                SmartPlaylist::new(RuleSet::all([rule(
                    Field::DateAdded,
                    Op::InLast,
                    Value::Relative {
                        n: 30,
                        unit: lime_smart::DateUnit::Days,
                    },
                )])),
                Some((SortBy::DateAdded, true)),
            ),
            (
                "recently_played",
                "Recently Played",
                SmartPlaylist::new(RuleSet::all([rule(
                    Field::Plays,
                    Op::Greater,
                    Value::Int(0),
                )]))
                .with_limit(Limit::new(
                    250,
                    LimitUnit::Items,
                    SelectBy::MostRecentlyPlayed,
                )),
                None,
            ),
            (
                "top_rated",
                "Top Rated",
                SmartPlaylist::new(RuleSet::all([rule(
                    Field::Rating,
                    Op::InRange,
                    Value::Range(80, 100),
                )])),
                None,
            ),
            (
                "most_played",
                "Most Played",
                SmartPlaylist::new(RuleSet::all([rule(
                    Field::Plays,
                    Op::Greater,
                    Value::Int(0),
                )]))
                .with_limit(Limit::new(
                    250,
                    LimitUnit::Items,
                    SelectBy::MostPlayed,
                )),
                None,
            ),
        ];
        self.atomic(|| {
            for (key, name, rules, sort) in defs {
                if self.builtin_playlist(key)?.is_some() {
                    continue;
                }
                let id =
                    self.insert_playlist(name, None, PlaylistKind::Smart, Some(&rules.to_json()))?;
                self.conn.execute(
                    "UPDATE playlists SET builtin = ? WHERE id = ?",
                    params![key, id],
                )?;
                self.set_playlist_sort(id, sort)?;
            }
            self.meta_set("builtins_seeded", 1)
        })
    }
}
