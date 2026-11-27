//! Loudness analysis (EBU R128, ReplayGain 2.0 reference −18 LUFS) stored
//! as ReplayGain values in the library (files are not modified).
//!
//! Tracks of the same album analysed together also get album gain/peak.

use crate::Result;
use lime_db::Db;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Tracks without a stored track gain.
pub fn missing_ids(db: &Db) -> Result<Vec<i64>> {
    let mut st = db.conn().prepare("SELECT id FROM tracks WHERE rg_track_gain IS NULL ORDER BY id")?;
    let ids = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackResult {
    pub id: i64,
    /// [track gain, track peak, album gain, album peak] as stored, or the error.
    pub result: std::result::Result<[Option<f32>; 4], String>,
}

/// Analyse `ids` (grouped by album, groups in parallel) and store the
/// results. `progress(done, total)` is called after each group.
pub fn analyze_and_store(
    db: &mut Db,
    ids: &[i64],
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<Vec<TrackResult>> {
    // Group by album (album artist or "compilation" + album title).
    let mut groups: BTreeMap<(String, String), Vec<(i64, PathBuf)>> = BTreeMap::new();
    let mut singles = Vec::new();
    for &id in ids {
        let Some(d) = db.track(id)? else { continue };
        let album = d.album.clone().unwrap_or_default();
        if album.trim().is_empty() {
            singles.push(vec![(id, PathBuf::from(&d.path))]);
            continue;
        }
        let who = if d.compilation {
            "\u{1}compilation".to_string()
        } else {
            d.album_artist.clone().or(d.artist.clone()).unwrap_or_default().to_lowercase()
        };
        groups.entry((who, album.to_lowercase())).or_default().push((id, PathBuf::from(&d.path)));
    }
    let mut jobs: Vec<Vec<(i64, PathBuf)>> = groups.into_values().collect();
    jobs.extend(singles);
    let total = jobs.len();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<TrackResult> = jobs
        .par_iter()
        .flat_map_iter(|job| {
            let out = analyze_group(job);
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            progress(n, total);
            out
        })
        .collect();
    db.batch(|db| {
        for r in &results {
            if let Ok(rg) = r.result {
                db.set_replaygain(r.id, rg)?;
            }
        }
        Ok(())
    })?;
    Ok(results)
}

/// Background measuring (Lime's own ReplayGain 2.0 values, kept apart from
/// the tags in the `loudness` table): measure the album of the next
/// unmeasured track and store it. Returns the number of tracks measured,
/// 0 when everything is done. Resumable: progress is the table itself.
pub fn measure_next(db: &Db) -> Result<usize> {
    let Some(id) = db.loudness_next()? else { return Ok(0) };
    let mut group: Vec<(i64, PathBuf)> = db.loudness_group(id)?.into_iter().map(|(i, p)| (i, PathBuf::from(p))).collect();
    if group.is_empty() {
        group.push((id, PathBuf::new()));
    }
    let results = analyze_group(&group);
    let n = results.len();
    for r in results {
        // Failures are stored as empty rows: not retried until the file changes.
        db.set_loudness(r.id, r.result.unwrap_or([None; 4]))?;
    }
    Ok(n)
}

fn analyze_group(job: &[(i64, PathBuf)]) -> Vec<TrackResult> {
    if job.len() == 1 {
        let (id, p) = &job[0];
        let result = lime_audio::analyze(p).map(|l| [Some(l.gain_db as f32), Some(l.true_peak as f32), None, None]);
        return vec![TrackResult { id: *id, result }];
    }
    let paths: Vec<PathBuf> = job.iter().map(|(_, p)| p.clone()).collect();
    let a = lime_audio::analyze_album(&paths);
    let album_ok = a.tracks.iter().any(|t| t.is_ok());
    job.iter()
        .zip(a.tracks)
        .map(|((id, _), t)| TrackResult {
            id: *id,
            result: t.map(|l| {
                [
                    Some(l.gain_db as f32),
                    Some(l.true_peak as f32),
                    album_ok.then_some(a.album_gain_db as f32),
                    album_ok.then_some(a.album_peak as f32),
                ]
            }),
        })
        .collect()
}
