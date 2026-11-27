//! Dry-run tests of [`super::RipSession`] on the simulated drive.

use super::*;
use crate::cdtext;
use crate::checksum::crc32;
use crate::encode::{FlacFormat, WavFormat};
use crate::engine::ErrorRecovery;
use crate::sim::{SectorFault, SimConfig, SimDisc, SimulatedDrive};
use crate::toc::TocTrack;
use crate::verify::accuraterip::{ArChunk, ArTrackEntry};
use crate::verify::ctdb::{CtdbEntry, CtdbResponse};

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lime-rip-session-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// 4 tracks, HTOA (track 1 at LBA 40), gap before track 3, an index in
/// track 2, ISRC, MCN, CD-Text. Tracks are long enough for the AccurateRip
/// edge exclusion.
fn disc() -> SimDisc {
    let toc = Toc::new(
        vec![TocTrack::audio(1, 40), TocTrack::audio(2, 160), TocTrack::audio(3, 300), TocTrack::audio(4, 420)],
        600,
    )
    .unwrap();
    let mut d = SimDisc::generated(toc, 2024).with_noisy_pads(9);
    d.pregaps.insert(3, 260);
    d.extra_indices.insert(2, vec![(2, 200)]);
    d.isrc.insert(4, "GBAYE0601498".into());
    d.mcn = Some("5099902987729".into());
    d.cd_text = Some(cdtext::build(&[
        (0x80, vec!["Sim Album", "One", "Two", "Three", "Four"]),
        (0x81, vec!["Sim Artist", "Sim Artist", "\t", "\t", "Guest"]),
    ]));
    d
}

fn drive(offset: i32) -> SimulatedDrive {
    let mut faults = BTreeMap::new();
    faults.insert(350, SectorFault::Flaky { error_probability: 0.3, c2: true });
    SimulatedDrive::new(
        disc(),
        SimConfig {
            read_offset: offset,
            cache_sectors: 64,
            faults,
            seed: 5,
            can_overread_leadout: true,
            ..Default::default()
        },
    )
}

fn expected_sums(d: &SimDisc, n: u8) -> TrackChecksums {
    let toc = &d.toc;
    let (a, b) = (toc.track(n).unwrap().start as i64 * 588, toc.track_end(n).unwrap() as i64 * 588);
    let mut c = TrackChecksummer::new((b - a) as u64, toc.is_first_audio(n), toc.is_last_audio(n));
    c.update(&d.true_samples(a, b));
    c.finish()
}

#[test]
fn inspect_reads_everything() {
    let s = RipSession::inspect(drive(0), &InspectOptions::default()).unwrap();
    let i = s.info();
    assert_eq!(i.layout.htoa_sectors(), 40);
    assert_eq!(i.layout.track(3).unwrap().pregap_start, Some(260));
    assert_eq!(i.layout.track(2).unwrap().extra, vec![(2, 200)]);
    assert_eq!(i.layout.mcn.as_deref(), Some("5099902987729"));
    let m = s.metadata_placeholder();
    assert_eq!(m.artist, "Sim Artist");
    assert_eq!(m.title, "Sim Album");
    assert_eq!(m.tracks[&3].title, "Three");
    assert_eq!(m.tracks[&4].artist.as_deref(), Some("Guest"));
    assert_eq!(m.tracks[&2].artist, None);
    assert_eq!(i.ids.accuraterip, ArDiscId::from_toc(&i.toc));
}

#[test]
fn dry_run_multi_file_wav_bit_exact_with_accuraterip() {
    let offset = 667;
    let d = disc();
    let mut session = RipSession::inspect(drive(offset), &InspectOptions::default()).unwrap();
    let meta = session.metadata_placeholder();
    let out = tmpdir("multi");
    // AccurateRip DB: tracks 1-3 match (v1 / v2 / v1), track 4 has another CRC.
    let s: Vec<_> = (1..=4).map(|n| expected_sums(&d, n)).collect();
    let chunk = ArChunk {
        id1: 0,
        id2: 0,
        id3: 0,
        tracks: vec![
            ArTrackEntry { confidence: 10, crc: s[0].accuraterip_v1, offset_crc: 0 },
            ArTrackEntry { confidence: 10, crc: s[1].accuraterip_v2, offset_crc: 0 },
            ArTrackEntry { confidence: 10, crc: s[2].accuraterip_v1, offset_crc: 0 },
            ArTrackEntry { confidence: 4, crc: 0x1234_5678, offset_crc: 0 },
        ],
    };
    let opts = RipOptions {
        read: ReadOptions {
            read_offset: offset,
            use_c2: true,
            overread_leadin_leadout: true,
            error_recovery: ErrorRecovery::High,
            ..Default::default()
        },
        output_dir: out.clone(),
        verification: Verification { accuraterip: Some(ArLookup::Found(vec![chunk])), ctdb: None },
        ..Default::default()
    };
    let mut events = Vec::new();
    let outcome = session
        .rip(&[], &meta, &opts, &WavFormat::default(), &mut |e| events.push(e), &CancelToken::new())
        .unwrap();

    // Files: HTOA + 4 tracks, each bit-exact vs. the simulated source.
    assert_eq!(outcome.files.len(), 5);
    let layout = &session.info().layout;
    let toc = &session.info().toc;
    for f in &outcome.files {
        let (a, b) = if f.track == 0 {
            cue::htoa_extent(layout).unwrap()
        } else {
            cue::file_extent(toc, layout, opts.cue_style, f.track).unwrap()
        };
        let want = d.true_samples(a as i64 * 588, b as i64 * 588);
        let bytes = std::fs::read(f.path.as_ref().unwrap()).unwrap();
        assert!(bytes[44..] == want[..], "file for track {} not bit-exact", f.track);
        assert_eq!(f.copy.as_ref().unwrap().crc32, crc32(&want));
        assert_eq!(f.test.as_ref().unwrap().crc32, crc32(&want), "test & copy agree");
        assert!(f.report.suspicious.is_empty());
    }
    assert_eq!(outcome.files[0].path.as_ref().unwrap().file_name().unwrap(), "00 - Hidden Track.wav");
    assert_eq!(outcome.files[3].path.as_ref().unwrap().file_name().unwrap(), "03 - Three.wav");

    // AccurateRip.
    for (t, want) in outcome.tracks.iter().zip(&s) {
        assert_eq!(&t.sums, want);
    }
    let st: Vec<_> = outcome.tracks.iter().map(|t| t.accuraterip.as_ref().unwrap().status).collect();
    assert_eq!(st, vec![ArStatus::Accurate, ArStatus::Accurate, ArStatus::Accurate, ArStatus::NotAccurate]);
    assert!(outcome.tracks[1].accuraterip.as_ref().unwrap().matched_v2);

    // CTDB disc CRC over track 1 index 01 .. lead-out.
    let disc_audio = d.true_samples(40 * 588, 600 * 588);
    let mut c = CtdbDiscCrc::new((disc_audio.len() / 4) as u64);
    c.update(&disc_audio);
    assert_eq!(outcome.ctdb_crc, Some(c.finish()));

    // Cue.
    let cue = outcome.cue.as_ref().unwrap();
    assert!(cue::check(cue).is_empty(), "{:?}", cue::check(cue));
    assert!(cue.contains("CATALOG 5099902987729"));
    assert!(cue.contains("FILE \"00 - Hidden Track.wav\" WAVE\r\n  TRACK 01 AUDIO"));
    assert!(
        cue.contains("TRACK 03 AUDIO\r\n    TITLE \"Three\"\r\n    PERFORMER \"Sim Artist\"\r\n    INDEX 00 00:01:25\r\nFILE \"03 - Three.wav\" WAVE\r\n    INDEX 01 00:00:00"),
        "{cue}"
    );
    assert!(cue.contains("ISRC GBAYE0601498"));
    assert!(cue.contains("    INDEX 02 00:00:40"));
    assert!(outcome.cue_path.as_ref().unwrap().exists());

    // Log.
    let text = std::fs::read_to_string(outcome.log_path.as_ref().unwrap()).unwrap();
    assert_eq!(crate::log::verify_seal(&text), Some(true));
    assert!(text.contains("Read offset correction     : 667"));
    assert_eq!(outcome.log.summary.ar_accurate, 3);
    assert_eq!(outcome.log.summary.ar_not_accurate, 1);
    assert!(!outcome.log.summary.errors);
    assert_eq!(outcome.log.tracks.len(), 5);
    assert_eq!(outcome.log.tracks[3].pregap_sectors, 40);
    assert!(outcome.log.tracks.iter().all(|t| t.crcs.matches() == Some(true)));

    // Events.
    assert!(events.iter().any(|e| matches!(e, RipEvent::Progress { track: 2, pass: Pass::Copy, .. })));
    assert!(matches!(events.last(), Some(RipEvent::Finished)));
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn dry_run_single_file_flac_and_ctdb() {
    let offset = -1164;
    let d = disc();
    let mut session = RipSession::inspect(drive(offset), &InspectOptions::default()).unwrap();
    let meta = session.metadata_placeholder();
    let out = tmpdir("single");
    let disc_audio = d.true_samples(40 * 588, 600 * 588);
    let mut c = CtdbDiscCrc::new((disc_audio.len() / 4) as u64);
    c.update(&disc_audio);
    let ctdb_resp = CtdbResponse { entries: vec![CtdbEntry { crc32: c.finish(), confidence: 7, ..Default::default() }], ..Default::default() };
    let opts = RipOptions {
        read: ReadOptions { read_offset: offset, ..Default::default() },
        cue_style: CueStyle::SingleFile,
        output_dir: out.clone(),
        test_and_copy: false,
        verification: Verification { accuraterip: Some(ArLookup::NotInDatabase), ctdb: Some(CtdbLookup::Found(ctdb_resp)) },
        ..Default::default()
    };
    let outcome = session.rip(&[2], &meta, &opts, &FlacFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(outcome.files.len(), 1);
    let img = &outcome.files[0];
    // Image = HTOA + all tracks (selection is ignored for images). The drive
    // cannot read the lead-in, so the first 1164 samples are silence.
    let mut want = d.true_samples(0, 600 * 588);
    want[..1164 * 4].fill(0);
    assert_eq!(img.report.silence_filled_samples, 1164);
    assert_eq!(img.copy.as_ref().unwrap().crc32, crc32(&want));
    let mut reader = claxon::FlacReader::open(img.path.as_ref().unwrap()).unwrap();
    let mut decoded = Vec::new();
    for s in reader.samples() {
        decoded.extend_from_slice(&(s.unwrap() as i16).to_le_bytes());
    }
    assert!(decoded == want, "FLAC image not bit-exact");
    assert_eq!(outcome.tracks.len(), 4);
    assert!(outcome.tracks.iter().all(|t| t.accuraterip.as_ref().unwrap().status == ArStatus::NotPresent));
    assert_eq!(outcome.log.summary.ctdb, Some(CtdbStatus::Verified { confidence: 7, entries: 1 }));
    let cue = outcome.cue.unwrap();
    assert!(cue.contains("FILE \"Sim Artist - Sim Album.flac\" WAVE"));
    assert!(cue.contains(
        "TRACK 01 AUDIO\r\n    TITLE \"One\"\r\n    PERFORMER \"Sim Artist\"\r\n    INDEX 00 00:00:00\r\n    INDEX 01 00:00:40"
    ));
    assert!(cue::check(&cue).is_empty());
    assert!(outcome.log.image.is_some());
    assert!(outcome.log_text.contains("verified (confidence 7"));
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn suspicious_sector_reported_and_cancel_cleans_up() {
    let mut faults = BTreeMap::new();
    faults.insert(180, SectorFault::Unreadable);
    let sim = SimulatedDrive::new(disc(), SimConfig { faults, ..Default::default() });
    let mut session = RipSession::inspect(sim, &InspectOptions::default()).unwrap();
    let meta = session.metadata_placeholder();
    let out = tmpdir("errors");
    let opts = RipOptions {
        read: ReadOptions { error_recovery: ErrorRecovery::Low, ..Default::default() },
        output_dir: out.clone(),
        test_and_copy: false,
        ..Default::default()
    };
    let outcome = session.rip(&[2], &meta, &opts, &WavFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(outcome.files.len(), 1);
    let t = &outcome.log.tracks[0];
    assert_eq!(t.suspicious.len(), 1);
    assert_eq!(t.suspicious[0].start, 20 * 588);
    assert!(outcome.log.summary.errors);
    assert!(outcome.log_text.contains("Suspicious position"));
    assert!(outcome.log_text.contains("There were errors"));
    assert_eq!(outcome.tracks[0].accuraterip, None, "not checked without DB data");
    let _ = std::fs::remove_dir_all(&out);

    // Cancel during the first job: no files left behind.
    let tok = CancelToken::new();
    let t2 = tok.clone();
    let res = session.rip(
        &[],
        &meta,
        &opts,
        &FlacFormat::default(),
        &mut |e| {
            if let RipEvent::Progress { sectors_done, .. } = e {
                if sectors_done > 5 {
                    t2.cancel();
                }
            }
        },
        &tok,
    );
    assert!(matches!(res, Err(RipError::Cancelled)));
    let leftover = std::fs::read_dir(&out).map(|d| d.count()).unwrap_or(0);
    assert_eq!(leftover, 0);
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn template_sanitizes() {
    let mut m = AlbumMetadata { artist: "AC/DC".into(), title: "Back: In? Black".into(), ..Default::default() };
    m.tracks.insert(1, TrackMetadata { title: "Hells Bells...".into(), ..Default::default() });
    let p = render_template("%albumartist%/%album%/%tracknumber% %title%", &m, Some(1));
    assert_eq!(p, PathBuf::from("AC_DC").join("Back_ In_ Black").join("01 Hells Bells"));
}

#[test]
fn online_disabled_never_calls_http() {
    let session = RipSession::inspect(drive(0), &InspectOptions::default()).unwrap();
    let boom = |u: &str| -> Result<crate::verify::HttpResponse, String> { panic!("network used: {u}") };
    let r = session.lookup_online_with(&crate::online::OnlineOptions::default(), &boom);
    assert_eq!(r, crate::online::OnlineResults::default());
    let half = crate::online::OnlineOptions { accuraterip: true, ctdb: true, musicbrainz: true, ..Default::default() };
    assert_eq!(session.lookup_online_with(&half, &boom), crate::online::OnlineResults::default());
    // A rip with default options is offline too (it would panic otherwise
    // only via the injected path; the built-in client is never created).
    assert!(!RipOptions::default().online.any());
}

#[test]
fn online_lookups_feed_verification_and_log() {
    use crate::online::OnlineOptions;
    use crate::verify::accuraterip::{encode_response, AR_DRIVE_OFFSETS_URL};
    use crate::verify::musicbrainz::MbLookup;
    use crate::verify::HttpResponse;

    let d = disc();
    let mut session = RipSession::inspect(drive(30), &InspectOptions::default()).unwrap();
    let info = session.info().clone();
    let s: Vec<_> = (1..=4).map(|n| expected_sums(&d, n)).collect();
    let ar_body = encode_response(&[ArChunk {
        id1: info.ids.accuraterip.id1,
        id2: info.ids.accuraterip.id2,
        id3: info.ids.accuraterip.id3,
        tracks: s.iter().map(|x| ArTrackEntry { confidence: 12, crc: x.accuraterip_v1, offset_crc: 0 }).collect(),
    }]);
    let audio = d.true_samples(40 * 588, 600 * 588);
    let starts: Vec<u64> = [0u64, 120, 260, 380].iter().map(|x| x * 588).collect();
    let mut c = CtdbDiscCrc::with_tracks((audio.len() / 4) as u64, &starts);
    c.update(&audio);
    let tcrcs: Vec<String> = c.track_crcs().iter().map(|x| format!("{x:08x}")).collect();
    let ctdb_xml = format!(
        r#"<ctdb xmlns="http://db.cuetools.net/ns/mmd-1.0#"><entry confidence="5" crc32="{:08x}" id="1" npar="8" stride="5880" toc="{}" trackcrcs="{}" /><entry confidence="2" crc32="00000001" id="2" npar="8" stride="5880" toc="{}" trackcrcs="1 2 3 4" /></ctdb>"#,
        c.finish(),
        ctdb::toc_string(&info.toc),
        tcrcs.join(" "),
        ctdb::toc_string(&info.toc)
    );
    let mb_json = format!(
        r#"{{"releases":[{{"id":"11111111-2222-3333-4444-555555555555","title":"Real Album","date":"2001-02-03",
        "status":"Official","artist-credit":[{{"name":"Real Artist","joinphrase":""}}],
        "cover-art-archive":{{"front":true}},
        "media":[{{"position":1,"track-count":4,"discs":[{{"id":"{}"}}],"tracks":[
          {{"position":1,"title":"Uno"}},{{"position":2,"title":"Dos"}},{{"position":3,"title":"Tres"}},{{"position":4,"title":"Cuatro"}}]}}]}}]}}"#,
        info.ids.musicbrainz
    );
    let ar_url = info.ids.accuraterip.url();
    let ctdb_url = ctdb::lookup_url(&info.toc, "default", false);
    let mb_url = musicbrainz::lookup_url(&info.toc);
    let seen = std::cell::RefCell::new(Vec::<String>::new());
    let get = |u: &str| -> Result<HttpResponse, String> {
        seen.borrow_mut().push(u.to_string());
        let ok = |b: Vec<u8>| Ok(HttpResponse { status: 200, body: b });
        if u == ar_url {
            ok(ar_body.clone())
        } else if u == AR_DRIVE_OFFSETS_URL {
            ok(include_bytes!("verify/fixtures/DriveOffsets_excerpt.bin").to_vec())
        } else if u == ctdb_url {
            ok(ctdb_xml.clone().into_bytes())
        } else if u == mb_url {
            ok(mb_json.clone().into_bytes())
        } else if u.starts_with("https://coverartarchive.org/release/11111111-2222-3333-4444-555555555555/front") {
            // A translucent PNG stays PNG after sanitising.
            let img = image::RgbaImage::from_fn(8, 8, |x, _| image::Rgba([x as u8, 1, 2, 100]));
            let mut v = Vec::new();
            image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut v), img.as_raw(), 8, 8, image::ExtendedColorType::Rgba8).unwrap();
            ok(v)
        } else {
            Err(format!("unexpected URL {u}"))
        }
    };
    let res = session.lookup_online_with(&OnlineOptions::all(), &get);
    assert_eq!(seen.borrow().len(), 5, "{:?}", seen.borrow());
    assert!(matches!(res.accuraterip, Some(ArLookup::Found(ref c)) if c.len() == 1));
    assert_eq!(res.drive_offset, Some(crate::verify::accuraterip::DriveOffsetLookup::NotInTable));
    let Some(MbLookup::Found(rels)) = &res.musicbrainz else { panic!("{:?}", res.musicbrainz) };
    assert_eq!(rels[0].summary(), "Real Artist - Real Album (2001)");
    assert_eq!(res.cover_art.as_ref().unwrap().mime, "image/png");
    let meta = rels[0].to_metadata(&info.toc);
    assert_eq!(meta.tracks[&3].title, "Tres");

    let out = tmpdir("online");
    let opts = RipOptions {
        read: ReadOptions { read_offset: 30, overread_leadin_leadout: true, ..Default::default() },
        output_dir: out.clone(),
        test_and_copy: false,
        verification: res.verification(),
        metadata_source: Some(format!("MusicBrainz release {}", rels[0].id)),
        ..Default::default()
    };
    let outcome = session.rip(&[], &meta, &opts, &WavFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    assert!(outcome.tracks.iter().all(|t| t.accuraterip.as_ref().unwrap().status == ArStatus::Accurate));
    assert!(outcome.tracks.iter().all(|t| t.ctdb == Some(CtdbTrackStatus::Accurate { confidence: 5 })));
    assert_eq!(outcome.log.summary.ctdb, Some(CtdbStatus::Verified { confidence: 5, entries: 1 }));
    assert_eq!(outcome.log.summary.ctdb_entries, Some(2));
    assert_eq!(outcome.log.summary.ctdb_total_confidence, Some(7));
    let text = &outcome.log_text;
    assert!(text.contains("Metadata source            : MusicBrainz release 11111111-2222-3333-4444-555555555555"));
    assert!(text.contains("AccurateRip              : accurately ripped (confidence 12) [v1 12]"), "{text}");
    assert!(text.contains("CTDB                     : accurate (confidence 5)"));
    assert!(text.contains("Database : found (1 pressing, max confidence 12)"));
    assert!(text.contains("All tracks accurately ripped"));
    assert!(text.contains("Tracks   : 4 accurate / 0 differ"));
    assert_eq!(crate::log::verify_seal(text), Some(true));
    let mut back = crate::log::RipLog::from_json(&outcome.log.to_json()).unwrap();
    // `speed` is a wall-clock-derived f64; the JSON round trip may differ in
    // the last ULP, so compare it with a tolerance and the rest exactly.
    let mut expected = outcome.log.clone();
    for (b, e) in back.tracks.iter_mut().zip(expected.tracks.iter_mut()) {
        assert!((b.speed - e.speed).abs() <= e.speed.abs() * 1e-12);
        b.speed = 0.0;
        e.speed = 0.0;
    }
    assert_eq!(back, expected);
    let _ = std::fs::remove_dir_all(out);
}

// ---------------------------------------------------------------- new API --

/// Vorbis comments of a FLAC file (parsed directly, upper-cased keys).
fn flac_comments(p: &Path) -> BTreeMap<String, String> {
    let b = std::fs::read(p).unwrap();
    assert_eq!(&b[..4], b"fLaC");
    let mut pos = 4;
    let mut out = BTreeMap::new();
    loop {
        let last = b[pos] & 0x80 != 0;
        let ty = b[pos] & 0x7F;
        let len = u32::from_be_bytes([0, b[pos + 1], b[pos + 2], b[pos + 3]]) as usize;
        let d = &b[pos + 4..pos + 4 + len];
        if ty == 4 {
            let le = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
            let vl = le(0);
            let n = le(4 + vl);
            let mut o = 8 + vl;
            for _ in 0..n {
                let l = le(o);
                let s = String::from_utf8_lossy(&d[o + 4..o + 4 + l]).into_owned();
                let (k, v) = s.split_once('=').unwrap();
                out.insert(k.to_ascii_uppercase(), v.to_string());
                o += 4 + l;
            }
        }
        pos += 4 + len;
        if last {
            break;
        }
    }
    out
}

fn decode_flac(p: &Path) -> Vec<u8> {
    let mut r = claxon::FlacReader::open(p).unwrap();
    let mut v = Vec::new();
    for s in r.samples() {
        v.extend_from_slice(&(s.unwrap() as i16).to_le_bytes());
    }
    v
}

#[test]
fn rich_event_stream_extras_and_quality() {
    let offset = 6;
    let d = disc();
    let mut session = RipSession::inspect(drive(offset), &InspectOptions::default()).unwrap();
    let meta = session.metadata_placeholder();
    let out = tmpdir("rich");
    let s: Vec<_> = (1..=4).map(|n| expected_sums(&d, n)).collect();
    let chunk = ArChunk {
        id1: 0,
        id2: 0,
        id3: 0,
        tracks: s.iter().map(|x| ArTrackEntry { confidence: 9, crc: x.accuraterip_v1, offset_crc: 0 }).collect(),
    };
    let opts = RipOptions {
        read: ReadOptions { read_offset: offset, overread_leadin_leadout: true, ..Default::default() },
        output_dir: out.clone(),
        verification: Verification { accuraterip: Some(ArLookup::Found(vec![chunk])), ctdb: None },
        extras: crate::extras::ExtraFiles { md5: true, sha256: true, ..Default::default() },
        cover: Some(CoverArt { release_id: "x".into(), mime: "image/jpeg".into(), data: vec![0xFF, 0xD8, 0xFF, 0xD9] }),
        ..Default::default()
    };
    let mut events = Vec::new();
    let outcome = session.rip(&[], &meta, &opts, &FlacFormat::default(), &mut |e| events.push(e), &CancelToken::new()).unwrap();

    // Plan first, with every job and both passes.
    let RipEvent::Plan(plan) = &events[0] else { panic!("first event {:?}", events[0]) };
    assert_eq!(plan.jobs.iter().map(|j| j.track).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
    assert_eq!(plan.total_sectors, plan.jobs.iter().map(|j| (j.end_lba - j.first_lba) as u64 * 2).sum::<u64>());
    // Sector blocks of each pass tile the read range.
    for j in &plan.jobs {
        for pass in [Pass::Test, Pass::Copy] {
            let mut blocks: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    RipEvent::Sectors(b) if b.track == j.track && b.pass == pass => Some(b.clone()),
                    _ => None,
                })
                .collect();
            blocks.sort_by_key(|b| b.lba);
            let covered: u32 = blocks.iter().map(|b| b.count).sum();
            assert!(covered as i32 >= j.end_lba - j.first_lba, "track {} {pass:?}: {covered}", j.track);
            assert!(blocks.iter().all(|b| b.count <= CLEAN_BLOCK_SECTORS && b.radius_mm >= 25.0));
        }
    }
    // The flaky sector at 350 shows up as a re-read (track 3 file).
    assert!(events.iter().any(|e| matches!(e, RipEvent::Sectors(b) if matches!(b.status, SectorStatus::Recovered { .. }))));
    // Track states in order for track 2.
    let st: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RipEvent::TrackState { track: 2, state } => Some(state.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        st,
        vec![
            TrackState::Queued,
            TrackState::Reading { pass: Pass::Test },
            TrackState::Reading { pass: Pass::Copy },
            TrackState::Verifying,
            TrackState::Done(TrackVerdict::Accurate)
        ]
    );
    let status: Vec<_> = events.iter().filter_map(|e| if let RipEvent::Status(s) = e { Some(s.clone()) } else { None }).collect();
    assert!(!status.is_empty());
    let last = status.last().unwrap();
    assert_eq!(last.run_done, last.run_total);
    assert!(last.rereads > 0);
    assert_eq!(last.read_mode, ReadMode::Secure);
    assert!(events.iter().any(|e| matches!(e, RipEvent::TrackResult(r) if r.track == 4
        && r.accuraterip.as_ref().is_some_and(|a| a.status == ArStatus::Accurate) && r.gain_db.is_some())));
    assert!(events.iter().any(|e| matches!(e, RipEvent::Quality(q) if q.score == outcome.quality.score)));
    assert!(matches!(events.last(), Some(RipEvent::Finished)));

    // Quality score and log.
    assert!(outcome.quality.score >= 95, "{:#?}", outcome.quality);
    assert!(outcome.log_text.contains("Rip quality score          : "), "{}", outcome.log_text);
    assert!(outcome.log_text.contains("ReplayGain                 : track + album"));
    assert!(outcome.log_text.contains("Hidden track one audio     : 0:00.40 (ripped as track 00)"));
    assert_eq!(crate::log::verify_seal(&outcome.log_text), Some(true));

    // ReplayGain + extra tags in the files.
    let t4 = outcome.files.iter().find(|f| f.track == 4).unwrap().path.clone().unwrap();
    let c = flac_comments(&t4);
    assert!(c["REPLAYGAIN_TRACK_GAIN"].ends_with(" dB"), "{c:?}");
    assert_eq!(c["REPLAYGAIN_ALBUM_GAIN"], format!("{:+.2} dB", outcome.album_gain.unwrap().gain_db));
    assert_eq!(c["ISRC"], "GBAYE0601498");
    assert_eq!(c["BARCODE"], "5099902987729");
    assert_eq!(c["ARTIST"], "Guest");
    assert_eq!(decode_flac(&t4), d.true_samples(420 * 588, 600 * 588), "retagging keeps the audio");

    // Extra files: cue, log, cover, nfo, sfv, md5, sha256, state.
    let kinds: Vec<ExtraKind> = outcome.extra_files.iter().map(|x| x.0).collect();
    for k in [ExtraKind::Cue, ExtraKind::Log, ExtraKind::Cover, ExtraKind::Nfo, ExtraKind::Sfv, ExtraKind::Md5, ExtraKind::Sha256, ExtraKind::State] {
        assert!(kinds.contains(&k), "{k:?} missing: {kinds:?}");
    }
    assert!(outcome.album_dir.join("cover.jpg").is_file());
    let nfo_path = &outcome.extra_files.iter().find(|x| x.0 == ExtraKind::Nfo).unwrap().1;
    let nfo = crate::extras::from_cp437(&std::fs::read(nfo_path).unwrap());
    assert!(nfo.contains("▀▀▀████▀▀▀"), "logo");
    assert!(nfo.contains("Artist ..........: Sim Artist"));
    assert!(nfo.contains("   04. Guest - Four "), "{nfo}");
    assert!(nfo.contains("AR 9"));
    assert!(nfo.contains("Quality score ...: "));
    assert!(!nfo.contains("Label ..."), "empty fields dropped");
    std::fs::write(std::env::temp_dir().join("lime-sample.nfo.txt"), &nfo).unwrap();
    let rep = crate::extras::verify_folder(&outcome.album_dir, &mut |_, _, _| {}).unwrap();
    assert!(rep.all_ok(), "{}", rep.render());
    assert_eq!(rep.entries.iter().filter(|e| e.kind == crate::extras::CheckKind::FlacMd5).count(), 5);
    // State round trip.
    let back = RipOutcome::load_state(outcome.state_path().unwrap()).unwrap();
    assert_eq!(back.files.len(), outcome.files.len());
    assert_eq!(back.quality, outcome.quality);
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn scratched_disc_then_rerip_merges() {
    let d = disc();
    // A severe scratch in track 2 (LBA 230 +- 3) and a mild one in track 4.
    let cfg = SimConfig { seed: 9, ..Default::default() }.scratch(230, 6, true).scratch(500, 4, false);
    let mut session = RipSession::inspect(SimulatedDrive::new(d.clone(), cfg), &InspectOptions::default()).unwrap();
    let meta = session.metadata_placeholder();
    let out = tmpdir("rerip");
    let opts = RipOptions {
        read: ReadOptions { error_recovery: ErrorRecovery::Low, ..Default::default() },
        output_dir: out.clone(),
        ..Default::default()
    };
    let mut events = Vec::new();
    let first = session.rip(&[], &meta, &opts, &FlacFormat::default(), &mut |e| events.push(e), &CancelToken::new()).unwrap();
    let bad: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RipEvent::Sectors(b) if b.status.is_bad() => Some((b.lba, b.status)),
            _ => None,
        })
        .collect();
    assert!(bad.iter().any(|(l, s)| (228..=232).contains(l) && *s == SectorStatus::Unreadable), "{bad:?}");
    let t2 = first.tracks.iter().find(|t| t.track == 2).unwrap();
    assert_eq!(t2.verdict, TrackVerdict::Unreadable);
    assert!(first.problem_tracks().contains(&2));
    assert!(first.quality.score < 80, "{:#?}", first.quality);

    // The disc gets cleaned: re-rip only the problem tracks.
    session.drive_mut().config.faults.clear();
    let prev = RipOutcome::load_state(first.state_path().unwrap()).unwrap();
    let mut ev2 = Vec::new();
    let merged = session.rerip(&prev, None, None, &meta, &opts, &FlacFormat::default(), &mut |e| ev2.push(e), &CancelToken::new()).unwrap();
    let rr = &merged.log.rerips[0];
    assert!(rr.tracks.contains(&2) && rr.changed.contains(&2), "{rr:?}");
    assert!(rr.read_mode.starts_with("Paranoid, +4 retry batches"), "{rr:?}");
    assert!(!ev2.iter().any(|e| matches!(e, RipEvent::TrackState { track: 1, state: TrackState::Reading { .. } })), "track 1 not re-read");
    assert!(merged.problem_tracks().is_empty(), "{:?}", merged.problem_tracks());
    assert!(!merged.log.summary.errors);
    assert!(merged.quality.score > first.quality.score);
    assert!(merged.log_text.contains("Re-rip "));
    assert_eq!(crate::log::verify_seal(&std::fs::read_to_string(merged.log_path.as_ref().unwrap()).unwrap()), Some(true));
    let f2 = merged.files.iter().find(|f| f.track == 2).unwrap();
    let (a, b) = cue::file_extent(&session.info().toc, &session.info().layout, opts.cue_style, 2).unwrap();
    assert_eq!(decode_flac(f2.path.as_ref().unwrap()), d.true_samples(a as i64 * 588, b as i64 * 588));
    let rep = crate::extras::verify_folder(&merged.album_dir, &mut |_, _, _| {}).unwrap();
    assert!(rep.all_ok(), "{}", rep.render());
    // Nothing left to do.
    let again = session.rerip(&merged, None, None, &meta, &opts, &FlacFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(again.log.rerips.len(), 1);
    let _ = std::fs::remove_dir_all(out);
}

#[test]
fn pre_emphasis_isrc_mcn_from_q_and_deemphasis() {
    let toc = Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 150), TocTrack::audio(3, 300)], 450).unwrap();
    let mut d = SimDisc::generated(toc, 77).scale_track(2, 0.2).emphasize_track(2);
    d.q_pre_emphasis.insert(3);
    d.isrc.insert(3, "NLA509912345".into());
    d.mcn = Some("0724384260927".into());
    let original2 = SimDisc::generated(d.toc.clone(), 77).scale_track(2, 0.2);
    let cfg = SimConfig { subchannel_commands: false, q_code_frames: true, ..Default::default() };
    let mut session = RipSession::inspect(SimulatedDrive::new(d.clone(), cfg), &InspectOptions::default()).unwrap();
    let info = session.info().clone();
    assert_eq!(info.layout.pre_emphasis_tracks(), vec![2, 3], "TOC flag and Q-only flag");
    assert_eq!(info.layout.track(3).unwrap().isrc.as_deref(), Some("NLA509912345"));
    assert_eq!(info.layout.mcn.as_deref(), Some("0724384260927"));
    assert!(info.htoa().is_none());
    let meta = session.metadata_placeholder();
    assert_eq!(meta.barcode.as_deref(), Some("0724384260927"));

    // Kept: flagged in tags and cue.
    let out = tmpdir("emph");
    let opts = RipOptions { output_dir: out.clone(), test_and_copy: false, ..Default::default() };
    let o = session.rip(&[], &meta, &opts, &FlacFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    let p2 = o.files.iter().find(|f| f.track == 2).unwrap().path.clone().unwrap();
    assert_eq!(flac_comments(&p2)["PRE_EMPHASIS"], "1");
    assert!(o.cue.as_ref().unwrap().contains("FLAGS PRE"));
    assert!(o.log.tracks.iter().find(|t| t.track == 3).unwrap().pre_emphasis);
    assert_eq!(decode_flac(&p2), d.true_samples(150 * 588, 300 * 588));
    let _ = std::fs::remove_dir_all(&out);

    // De-emphasised: audio close to the un-emphasised master, checksums
    // still of the disc audio.
    let opts = RipOptions { deemphasis: true, ..opts };
    let o2 = session.rip(&[2], &meta, &opts, &FlacFormat::default(), &mut |_| {}, &CancelToken::new()).unwrap();
    let p2 = o2.files[0].path.clone().unwrap();
    let c = flac_comments(&p2);
    assert_eq!(c["DEEMPHASIS"], "applied");
    assert!(!c.contains_key("PRE_EMPHASIS"));
    assert!(!o2.cue.as_ref().unwrap().contains("FLAGS PRE"));
    assert!(o2.log.output.deemphasized && o2.log_text.contains("De-emphasis"));
    assert_eq!(o2.files[0].copy.as_ref().unwrap().crc32, crc32(&d.true_samples(150 * 588, 300 * 588)));
    let got = decode_flac(&p2);
    let want = original2.true_samples(150 * 588, 300 * 588);
    let max_err = got
        .chunks_exact(2)
        .zip(want.chunks_exact(2))
        .map(|(a, b)| (i16::from_le_bytes([a[0], a[1]]) as i32 - i16::from_le_bytes([b[0], b[1]]) as i32).abs())
        .max()
        .unwrap();
    assert!(max_err <= 2, "de-emphasis error {max_err}");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn silent_htoa_skipped_compilation_tags_and_replaygain() {
    let toc = Toc::new(vec![TocTrack::audio(1, 60), TocTrack::audio(2, 300), TocTrack::audio(3, 540)], 800).unwrap();
    let d = SimDisc::generated(toc, 5).silence(0, 60).scale_track(3, 0.1);
    let mut session = RipSession::inspect(SimulatedDrive::new(d, SimConfig::default()), &InspectOptions::default()).unwrap();
    assert_eq!(session.probe_htoa().unwrap().unwrap().silent, Some(true));
    let mut meta = session.metadata_placeholder();
    meta.set_track_artist(1, Some("Alpha"));
    meta.set_track_artist(2, Some("Beta"));
    meta.make_compilation(VARIOUS_ARTISTS);
    assert_eq!(meta.track_artist(3), "Unknown Artist");
    let out = tmpdir("va");
    let opts = RipOptions { output_dir: out.clone(), test_and_copy: false, ..Default::default() };
    let mut notes = Vec::new();
    let o = session
        .rip(&[], &meta, &opts, &FlacFormat::default(), &mut |e| if let RipEvent::Note(n) = e { notes.push(n) }, &CancelToken::new())
        .unwrap();
    assert!(notes.iter().any(|n| n.contains("digital silence")), "{notes:?}");
    assert!(o.files.iter().all(|f| f.track != 0));
    assert!(o.log_text.contains("(not ripped)"));
    let c1 = flac_comments(o.files[0].path.as_ref().unwrap());
    assert_eq!(c1["COMPILATION"], "1");
    assert_eq!(c1["ALBUMARTIST"], "Various Artists");
    assert_eq!(c1["ARTIST"], "Alpha");
    let g = |n: u8| o.track_gains[&n].gain_db;
    assert!(g(3) - g(2) > 15.0, "quiet track gets ~20 dB more gain: {} vs {}", g(3), g(2));
    let a = o.album_gain.unwrap();
    assert!(a.gain_db < g(3) && a.gain_db >= g(2) - 0.5);
    let _ = std::fs::remove_dir_all(&out);

    // CD-Text style "Artist / Title" titles.
    let mut m = AlbumMetadata { artist: "VA".into(), ..Default::default() };
    m.tracks.insert(1, TrackMetadata { title: "Foo / Bar".into(), ..Default::default() });
    assert_eq!(m.split_artist_from_titles(" / "), 1);
    assert_eq!((m.tracks[&1].artist.as_deref(), m.tracks[&1].title.as_str()), (Some("Foo"), "Bar"));
}
