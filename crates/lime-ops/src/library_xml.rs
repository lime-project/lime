//! Library XML import / export (playlists, play counts and ratings).
//!
//! Import maps an [`lime_libxml::ImportPlan`] into the database in one
//! transaction:
//!
//! * tracks whose file exists are read from their tags (like a scan; blank
//!   tag fields are filled from the XML), missing files get a minimal record
//!   from the XML under their old path (they show up as dead tracks);
//! * play/skip counts and dates, Date Added, non-computed ratings and album
//!   ratings, and the checked state are copied;
//! * the persistent id is the stable key (side table
//!   [`crate::ext_ids`]), so importing again updates rather than duplicates;
//! * folders, manual and smart playlists (rules converted with
//!   [`crate::smart_map`]; lists whose rules cannot be stored fall back to
//!   the file's static snapshot).
//!
//! Export writes the whole library (tracks + playlist tree; smart lists as
//! static snapshots) as a library XML file.

use crate::ext_ids::{self, XML_PLAYLIST, XML_TRACK};
use crate::{all_track_ids, Error, Result};
use lime_db::{Db, FileRecord, PlaylistKind, TrackStats};
use lime_libxml::import::{PlannedKind, PlannedPlaylist, Resolution};
use lime_libxml::model::{Library, LibraryHeader, Playlist as ItPlaylist, PlaylistItem, Track as ItTrack, TrackType};
use lime_libxml::{ImportOptions, ImportReport, ParsedLibrary, PersistentId, PlistDate};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct LibraryXmlImportOptions {
    /// Remap paths under the library's Music Folder to this root.
    pub music_folder: Option<String>,
    /// Plan and report only; the database is not touched.
    pub dry_run: bool,
    /// Also import the file's built-in lists (Music, Movies, Purchased…).
    pub include_builtin: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LibraryXmlImportSummary {
    /// The planner's report (resolution counts, unmatched files, skipped lists, warnings).
    pub report: ImportReport,
    pub tracks_added: usize,
    pub tracks_updated: usize,
    /// Tracks whose metadata came from the file's tags.
    pub tracks_from_tags: usize,
    /// Tracks recorded from the XML only (file missing or unreadable).
    pub tracks_from_xml: usize,
    pub playlists_created: usize,
    pub playlists_updated: usize,
    pub smart_converted: usize,
    /// Smart lists stored as static lists because their rules were rejected.
    pub smart_as_static: usize,
    /// Rules kept unevaluated (media kind, masks, video fields, …).
    pub smart_rules_unsupported: usize,
    /// Conversion notes and import warnings beyond the planner's.
    pub notes: Vec<String>,
}

/// Parse `xml` and import it.
pub fn import_library_xml_file(db: &mut Db, xml: &Path, opts: &LibraryXmlImportOptions) -> Result<LibraryXmlImportSummary> {
    let parsed = lime_libxml::parse_library_file(xml)?;
    import_library_xml(db, &parsed, opts)
}

/// Library XML "Kind" → Lime codec name.
pub fn codec_for_kind(kind: Option<&str>, path: &str) -> String {
    let k = kind.unwrap_or("").to_ascii_lowercase();
    let c = if k.contains("mpeg") {
        "MP3"
    } else if k.contains("apple lossless") {
        "ALAC"
    } else if k.contains("aac") {
        "AAC"
    } else if k.contains("wav") {
        "WAV"
    } else if k.contains("aiff") {
        "AIFF"
    } else if k.contains("flac") {
        "FLAC"
    } else {
        ""
    };
    if c.is_empty() {
        Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase()
    } else {
        c.into()
    }
}

/// Lime codec → library XML "Kind" text.
pub fn kind_for_codec(codec: &str) -> String {
    match codec.to_ascii_uppercase().as_str() {
        "MP3" => "MPEG audio file".into(),
        "AAC" => "AAC audio file".into(),
        "ALAC" => "Apple Lossless audio file".into(),
        "WAV" => "WAV audio file".into(),
        "AIFF" => "AIFF audio file".into(),
        "" => "audio file".into(),
        c => format!("{c} audio file"),
    }
}

fn u16_of(v: Option<u32>) -> Option<u16> {
    v.and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0)
}

/// File record from the XML alone.
fn xml_record(t: &ItTrack, path: &str) -> FileRecord {
    FileRecord {
        path: path.to_string(),
        size: t.size.unwrap_or(0) as i64,
        mtime: 0,
        title: t.name.clone(),
        artist: t.artist.clone(),
        album_artist: t.album_artist.clone(),
        album: t.album.clone(),
        composer: t.composer.clone(),
        genre: t.genre.clone(),
        year: t.year.and_then(|y| u32::try_from(y).ok()).filter(|&y| y > 0),
        track_no: u16_of(t.track_number),
        track_total: u16_of(t.track_count),
        disc_no: u16_of(t.disc_number),
        disc_total: u16_of(t.disc_count),
        compilation: t.compilation,
        duration_ms: t.total_time.unwrap_or(0),
        bitrate: t.bit_rate,
        sample_rate: t.sample_rate,
        codec: codec_for_kind(t.kind.as_deref(), path),
        has_artwork: t.artwork_count.unwrap_or(0) > 0,
        sort_title: t.sort_name.clone(),
        sort_artist: t.sort_artist.clone(),
        sort_album_artist: t.sort_album_artist.clone(),
        sort_album: t.sort_album.clone(),
        sort_composer: t.sort_composer.clone(),
        grouping: t.grouping.clone(),
        comments: t.comments.clone(),
        bpm: u16_of(t.bpm),
        ..Default::default()
    }
}

/// Fill blank tag fields from the XML (e.g. untagged WAVs edited in another player).
fn fill_blanks(r: &mut FileRecord, x: FileRecord) {
    macro_rules! fill {
        ($($f:ident),*) => {$( if r.$f.is_none() { r.$f = x.$f; } )*};
    }
    fill!(title, artist, album_artist, album, composer, genre, year, track_no, track_total, disc_no, disc_total,
        sort_title, sort_artist, sort_album_artist, sort_album, sort_composer, grouping, comments, bpm);
    r.compilation |= x.compilation;
    if r.duration_ms == 0 {
        r.duration_ms = x.duration_ms;
    }
}

/// Import a parsed library.
pub fn import_library_xml(db: &mut Db, parsed: &ParsedLibrary, opts: &LibraryXmlImportOptions) -> Result<LibraryXmlImportSummary> {
    let lib = &parsed.library;
    let iopts = ImportOptions {
        new_music_folder: opts.music_folder.clone(),
        include_builtin: opts.include_builtin,
        ..Default::default()
    };
    let plan = lime_libxml::plan_import(lib, &iopts, &parsed.warnings.messages);
    let mut sum = LibraryXmlImportSummary { report: plan.report.clone(), ..Default::default() };
    if parsed.warnings.count > parsed.warnings.messages.len() {
        sum.notes.push(format!("{} parser warnings (first {} listed)", parsed.warnings.count, parsed.warnings.messages.len()));
    }
    if opts.dry_run {
        return Ok(sum);
    }

    // ---- read files (parallel, outside the transaction) ----
    struct Rec {
        index: usize,
        rec: FileRecord,
        from_tags: bool,
        art: Option<std::sync::Arc<lime_scan::ArtRef>>,
    }
    let resolver = lime_scan::ArtResolver::default();
    let recs: Vec<Rec> = plan
        .tracks
        .par_iter()
        .filter(|pt| pt.resolution != Resolution::NotAFile)
        .filter_map(|pt| {
            let path = pt.path.clone()?;
            let t = &lib.tracks[pt.index];
            let x = xml_record(t, &path);
            if pt.resolution != Resolution::Missing {
                if let Ok(mut r) = lime_scan::file_record(Path::new(&path)) {
                    let art = resolver.resolve(Path::new(&path), r.has_artwork);
                    fill_blanks(&mut r, x);
                    return Some(Rec { index: pt.index, rec: r, from_tags: true, art });
                }
            }
            Some(Rec { index: pt.index, rec: x, from_tags: false, art: None })
        })
        .collect();
    let existing = db.file_index()?;

    db.batch(|db| {
        ext_ids::ensure(db)?;
        // ---- tracks ----
        let mut local: HashMap<u32, i64> = HashMap::with_capacity(recs.len());
        // Re-import: a known persistent id whose file moved keeps its row.
        for r in &recs {
            let t = &lib.tracks[r.index];
            if let Some(pid) = t.persistent_id {
                if let Some(id) = ext_ids::get_local(db, XML_TRACK, &ext_ids::pid_hex(pid.0))? {
                    if let Some(old) = db.path_of(id)? {
                        if old != r.rec.path && db.id_for_path(&r.rec.path)?.is_none() {
                            db.set_track_path(id, &r.rec.path)?;
                        }
                    }
                }
            }
        }
        let files: Vec<FileRecord> = recs.iter().map(|r| r.rec.clone()).collect();
        db.upsert_files(&files)?;
        let mut checked = Vec::new();
        let mut unchecked = Vec::new();
        for r in &recs {
            let t = &lib.tracks[r.index];
            let Some(id) = db.id_for_path(&r.rec.path)? else { continue };
            if existing.contains_key(&r.rec.path) {
                sum.tracks_updated += 1;
            } else {
                sum.tracks_added += 1;
            }
            if r.from_tags {
                sum.tracks_from_tags += 1;
            } else {
                sum.tracks_from_xml += 1;
            }
            local.insert(t.track_id, id);
            if let Some(a) = &r.art {
                db.set_track_artwork(id, &a.hash, &a.mime, a.width, a.height)?;
            }
            if let Some(pid) = t.persistent_id {
                ext_ids::set(db, XML_TRACK, &ext_ids::pid_hex(pid.0), id)?;
            }
            db.set_stats(
                id,
                &TrackStats {
                    play_count: t.play_count.unwrap_or(0),
                    skip_count: t.skip_count.unwrap_or(0),
                    last_played: t.last_played_unix(),
                    last_skipped: t.skip_date.map(PlistDate::unix),
                    date_added: t.date_added.map(PlistDate::unix),
                },
            )?;
            // Computed (album-derived) ratings are never stored.
            if let Some(r) = t.user_rating() {
                db.set_rating(id, r)?;
            }
            if let (Some(r), false) = (t.album_rating, t.album_rating_computed) {
                db.set_album_rating(&[id], r)?;
            }
            if t.checked() {
                checked.push(id);
            } else {
                unchecked.push(id);
            }
        }
        db.set_checked(&checked, true)?;
        db.set_checked(&unchecked, false)?;

        // ---- playlists (parents first) ----
        let mut pl_map: HashMap<PersistentId, i64> = HashMap::new();
        let mut pending: Vec<(i64, &PlannedPlaylist)> = Vec::new();
        for pp in &plan.playlists {
            let parent = pp.parent.and_then(|p| pl_map.get(&p).copied());
            let want = match pp.kind {
                PlannedKind::Folder => PlaylistKind::Folder,
                PlannedKind::Static => PlaylistKind::Manual,
                PlannedKind::Smart { .. } => PlaylistKind::Smart,
            };
            let existing = match pp.persistent_id {
                Some(pid) => match ext_ids::get_local(db, XML_PLAYLIST, &ext_ids::pid_hex(pid.0))? {
                    Some(id) => db.playlist(id)?.filter(|p| p.kind == want && p.builtin.is_none()),
                    None => None,
                },
                None => None,
            };
            let id = match existing {
                Some(p) => {
                    if p.name != pp.name {
                        db.rename_playlist(p.id, &pp.name)?;
                    }
                    if p.parent_id != parent {
                        db.move_playlist(p.id, parent, usize::MAX)?;
                    }
                    sum.playlists_updated += 1;
                    p.id
                }
                None => {
                    sum.playlists_created += 1;
                    match want {
                        PlaylistKind::Folder => db.create_folder(&pp.name, parent)?,
                        PlaylistKind::Manual => db.create_playlist(&pp.name, parent)?,
                        PlaylistKind::Smart => {
                            db.create_smart_playlist(&pp.name, parent, &lime_smart::SmartPlaylist::default())?
                        }
                    }
                }
            };
            match want {
                PlaylistKind::Manual => {
                    let items: Vec<i64> = pp.track_ids.iter().filter_map(|t| local.get(t).copied()).collect();
                    db.playlist_set_items(id, &items)?;
                }
                PlaylistKind::Smart => pending.push((id, pp)),
                PlaylistKind::Folder => {}
            }
            if let Some(pid) = pp.persistent_id {
                pl_map.insert(pid, id);
                ext_ids::set(db, XML_PLAYLIST, &ext_ids::pid_hex(pid.0), id)?;
            }
        }

        // ---- smart rules (all lists exist now, so "Playlist is" resolves) ----
        let offset = db.utc_offset();
        let mut snapshots = Vec::new();
        for (id, pp) in pending {
            let PlannedKind::Smart { smart } = &pp.kind else { continue };
            let conv = crate::smart_map::convert(smart, &|pid| pl_map.get(&pid).copied(), offset);
            sum.smart_rules_unsupported += conv.unsupported;
            sum.notes.extend(conv.notes.iter().map(|n| format!("smart playlist {:?}: {n}", pp.name)));
            match db.set_smart_rules(id, &conv.smart) {
                Ok(()) => {
                    sum.smart_converted += 1;
                    if !conv.smart.live {
                        snapshots.push(id);
                    }
                }
                Err(e) => {
                    sum.smart_as_static += 1;
                    sum.notes.push(format!("smart playlist {:?}: rules rejected ({e}); imported as static list", pp.name));
                    let parent = db.playlist(id)?.and_then(|p| p.parent_id);
                    db.delete_playlist(id)?;
                    let nid = db.create_playlist(&pp.name, parent)?;
                    let items: Vec<i64> = pp.track_ids.iter().filter_map(|t| local.get(t).copied()).collect();
                    db.playlist_set_items(nid, &items)?;
                    if let Some(pid) = pp.persistent_id {
                        pl_map.insert(pid, nid);
                        ext_ids::set(db, XML_PLAYLIST, &ext_ids::pid_hex(pid.0), nid)?;
                    }
                }
            }
        }
        // Snapshots may depend on lists converted after them.
        for id in snapshots {
            db.refresh_smart(id, false)?;
        }
        Ok(())
    })?;
    Ok(sum)
}

// ------------------------------------------------------------- export --

fn date(t: i64) -> Option<PlistDate> {
    (t > 0).then_some(PlistDate(t))
}

fn nz<T: Default + PartialEq>(v: T) -> Option<T> {
    (v != T::default()).then_some(v)
}

/// Build a library XML model of the whole database.
pub fn export_library(db: &Db) -> Result<Library> {
    let ids = all_track_ids(db)?;
    let mut tracks = Vec::with_capacity(ids.len());
    for id in &ids {
        let Some(d) = db.track(*id)? else { continue };
        let tid = u32::try_from(*id).map_err(|_| Error::Other(format!("track id {id} too large for a library XML file")))?;
        tracks.push(ItTrack {
            track_id: tid,
            name: Some(d.title.clone()),
            artist: d.artist,
            album_artist: d.album_artist,
            composer: d.composer,
            album: d.album,
            grouping: d.grouping,
            genre: d.genre,
            kind: Some(kind_for_codec(&d.codec)),
            size: u64::try_from(d.size).ok(),
            total_time: nz(d.duration_ms),
            disc_number: d.disc_no.map(u32::from),
            disc_count: d.disc_total.map(u32::from),
            track_number: d.track_no.map(u32::from),
            track_count: d.track_total.map(u32::from),
            year: d.year.map(|y| y as i32),
            bpm: d.bpm.map(u32::from),
            date_modified: date(d.date_modified),
            date_added: date(d.date_added),
            bit_rate: d.bitrate,
            sample_rate: d.sample_rate,
            comments: d.comments,
            play_count: nz(d.play_count),
            play_date_utc: d.last_played.and_then(date),
            skip_count: nz(d.skip_count),
            skip_date: d.last_skipped.and_then(date),
            rating: nz(d.rating),
            album_rating: nz(d.album_rating),
            compilation: d.compilation,
            artwork_count: d.has_artwork.then_some(1),
            sort_album: d.sort_album,
            sort_album_artist: d.sort_album_artist,
            sort_artist: d.sort_artist,
            sort_composer: d.sort_composer,
            sort_name: d.sort_title,
            persistent_id: Some(PersistentId(ext_ids::track_key(db, *id)?)),
            disabled: !d.checked,
            track_type: Some(TrackType::File),
            location: Some(lime_libxml::path_to_url(&d.path)),
            ..ItTrack::new(tid)
        });
    }

    let mut playlists = vec![ItPlaylist {
        name: Some("Library".into()),
        master: true,
        visible: Some(false),
        all_items: true,
        playlist_id: Some(1),
        persistent_id: Some(PersistentId(ext_ids::LOCAL_KEY_PREFIX | 0x0000_F000_0000_0000)),
        items: tracks.iter().map(|t| PlaylistItem::TrackId(t.track_id)).collect(),
        ..Default::default()
    }];
    let pl_key = |db: &Db, id: i64| -> Result<PersistentId> {
        let k = ext_ids::get_ext(db, XML_PLAYLIST, id)?
            .and_then(|h| u64::from_str_radix(&h, 16).ok())
            .unwrap_or(ext_ids::LOCAL_KEY_PREFIX | 0x0000_E000_0000_0000 | id as u64);
        Ok(PersistentId(k))
    };
    for (_, p) in db.playlists()? {
        if p.builtin.is_some() {
            continue;
        }
        let items = match p.kind {
            PlaylistKind::Folder => Vec::new(),
            _ => db.playlist_ids(p.id, None, None, false)?.into_iter().map(|t| PlaylistItem::TrackId(t as u32)).collect(),
        };
        let parent = match p.parent_id {
            Some(pid) => Some(pl_key(db, pid)?),
            None => None,
        };
        playlists.push(ItPlaylist {
            name: Some(p.name.clone()),
            playlist_id: Some(p.id + 1),
            persistent_id: Some(pl_key(db, p.id)?),
            parent_persistent_id: parent,
            folder: p.kind == PlaylistKind::Folder,
            all_items: true,
            items,
            ..Default::default()
        });
    }

    let music_folder = db.folders()?.into_iter().next().map(|f| {
        let mut f = f.replace('/', "\\");
        if !f.ends_with('\\') {
            f.push('\\');
        }
        lime_libxml::path_to_url(&f)
    });
    Ok(Library {
        header: LibraryHeader {
            major_version: Some(1),
            minor_version: Some(1),
            date: date(lime_db::now_unix()),
            application_version: Some(format!("Lime {}", env!("CARGO_PKG_VERSION"))),
            features: Some(5),
            show_content_ratings: Some(true),
            music_folder,
            library_persistent_id: Some(PersistentId(ext_ids::LOCAL_KEY_PREFIX | 0x0000_A000_0000_0000)),
            extra: Vec::new(),
        },
        tracks,
        playlists,
    })
}

/// Export the library to `path`; returns (tracks, playlists) written.
pub fn export_library_xml_file(db: &Db, path: &Path) -> Result<(usize, usize)> {
    let lib = export_library(db)?;
    lime_libxml::write_library_file(&lib, path)?;
    Ok((lib.tracks.len(), lib.playlists.len()))
}
