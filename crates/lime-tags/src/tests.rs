use super::*;
use crate::fixtures::{self, Kind};
use std::path::PathBuf;

#[test]
fn db_parse() {
    assert_eq!(parse_db("-6.52 dB"), Some(-6.52));
    assert_eq!(parse_db("+1.00 dB"), Some(1.0));
    assert_eq!(parse_db("bad"), None);
}

#[test]
fn filename_fallback() {
    let mut m = TrackMeta::default();
    fill_from_filename(&mut m, Path::new("x/03 - Ladies And Gentlemen - Hemachandra.wav"));
    assert_eq!((m.track_no, m.title.as_deref(), m.artist.as_deref()), (Some(3), Some("Ladies And Gentlemen"), Some("Hemachandra")));
    let mut m = TrackMeta::default();
    fill_from_filename(&mut m, Path::new("x/1999.mp3"));
    assert_eq!((m.track_no, m.title.as_deref()), (None, Some("1999")));
}

#[test]
fn extensions() {
    assert!(is_audio_path(Path::new("a/b/C.FLAC")));
    assert!(!is_audio_path(Path::new("cover.jpg")));
}

#[test]
fn rating_scales() {
    use crate::native::{popm_to_rating, rating_to_popm};
    for stars in 0..=5u8 {
        assert_eq!(popm_to_rating(rating_to_popm(stars * 20)), stars * 20);
    }
    assert_eq!(rating_to_popm(50), 128); // half stars round up
    assert_eq!(parse_rating_text("80"), Some(80));
    assert_eq!(parse_rating_text("4"), Some(80));
    assert_eq!(parse_rating_text("x"), None);
    assert_eq!(parse_rating_text("101"), None);
}

#[test]
fn mime_sniffing() {
    assert_eq!(art::sniff_mime(&fixtures::png()), Some("image/png"));
    assert_eq!(art::sniff_mime(&fixtures::jpeg()), Some("image/jpeg"));
    assert_eq!(Artwork::front_cover(fixtures::png()).extension(), "png");
}

fn setup(kind: Kind) -> (tempfile::TempDir, PathBuf, fixtures::Fixture) {
    let dir = tempfile::tempdir().unwrap();
    let fx = fixtures::make(kind);
    let p = fx.write_to(dir.path(), "05 fixture");
    (dir, p, fx)
}

fn s(v: &str) -> Option<Option<String>> {
    Some(Some(v.to_string()))
}

fn full_edit() -> TagEdit {
    TagEdit {
        title: s("Title Ä"),
        artist: s("Artist"),
        album_artist: s("Album Artist"),
        album: s("Album"),
        composer: s("Composer"),
        genre: s("Genre"),
        year: Some(Some(1999)),
        track_no: Some(Some(3)),
        track_total: Some(Some(12)),
        disc_no: Some(Some(1)),
        disc_total: Some(Some(2)),
        compilation: Some(true),
        sort_title: s("Sort Title"),
        sort_artist: s("Sort Artist"),
        sort_album_artist: s("Sort Album Artist"),
        sort_album: s("Sort Album"),
        sort_composer: s("Sort Composer"),
        comment: s("A comment"),
        lyrics: s("line one\nline two"),
        grouping: s("Grouping"),
        bpm: Some(Some(128)),
        rating: Some(Some(80)),
        rg_track_gain: Some(Some(-6.52)),
        rg_track_peak: Some(Some(0.988_525)),
        rg_album_gain: Some(Some(-7.1)),
        rg_album_peak: Some(Some(1.0)),
        front_cover: None,
    }
}

fn check_full(m: &TrackMeta, kind: Kind) {
    let k = format!("{kind:?}");
    assert_eq!(m.title.as_deref(), Some("Title Ä"), "{k}");
    assert_eq!(m.artist.as_deref(), Some("Artist"), "{k}");
    assert_eq!(m.album_artist.as_deref(), Some("Album Artist"), "{k}");
    assert_eq!(m.album.as_deref(), Some("Album"), "{k}");
    assert_eq!(m.composer.as_deref(), Some("Composer"), "{k}");
    assert_eq!(m.genre.as_deref(), Some("Genre"), "{k}");
    assert_eq!(m.year, Some(1999), "{k}");
    assert_eq!((m.track_no, m.track_total, m.disc_no, m.disc_total), (Some(3), Some(12), Some(1), Some(2)), "{k}");
    assert!(m.compilation, "{k}");
    assert_eq!(m.sort_title.as_deref(), Some("Sort Title"), "{k}");
    assert_eq!(m.sort_artist.as_deref(), Some("Sort Artist"), "{k}");
    assert_eq!(m.sort_album_artist.as_deref(), Some("Sort Album Artist"), "{k}");
    assert_eq!(m.sort_album.as_deref(), Some("Sort Album"), "{k}");
    assert_eq!(m.sort_composer.as_deref(), Some("Sort Composer"), "{k}");
    assert_eq!(m.comment.as_deref(), Some("A comment"), "{k}");
    assert_eq!(m.lyrics.as_deref(), Some("line one\nline two"), "{k}");
    assert_eq!(m.grouping.as_deref(), Some("Grouping"), "{k}");
    assert_eq!(m.bpm, Some(128), "{k}");
    assert_eq!(m.rating, Some(80), "{k}");
    assert!((m.rg_track_gain.unwrap() + 6.52).abs() < 0.001, "{k}");
    assert!((m.rg_track_peak.unwrap() - 0.988_525).abs() < 0.000_01, "{k}");
    assert!((m.rg_album_gain.unwrap() + 7.1).abs() < 0.001, "{k}");
    assert!((m.rg_album_peak.unwrap() - 1.0).abs() < 0.000_01, "{k}");
}

fn roundtrip(kind: Kind) {
    let (_d, p, fx) = setup(kind);
    let before = read(&p).unwrap_or_else(|e| panic!("{kind:?}: fixture unreadable: {e}"));
    assert!(before.duration_ms > 0, "{kind:?}: no duration");

    write(&p, &full_edit()).unwrap_or_else(|e| panic!("{kind:?}: write failed: {e}"));
    let m = read(&p).unwrap();
    check_full(&m, kind);
    assert_eq!(m.duration_ms, before.duration_ms, "{kind:?}");
    assert_eq!(m.sample_rate, before.sample_rate, "{kind:?}");
    let bytes = std::fs::read(&p).unwrap();
    assert!(fixtures::contains(&bytes, &fx.payload), "{kind:?}: audio payload not preserved");
    // No temp file left behind.
    assert_eq!(std::fs::read_dir(p.parent().unwrap()).unwrap().count(), 1, "{kind:?}");

    // Second write: change one field, clear others, leave the rest.
    let e = TagEdit {
        title: s("New"),
        comment: Some(None),
        rating: Some(None),
        compilation: Some(false),
        bpm: Some(None),
        year: Some(Some(2001)),
        rg_album_gain: Some(None),
        ..Default::default()
    };
    write(&p, &e).unwrap_or_else(|err| panic!("{kind:?}: second write failed: {err}"));
    let m = read(&p).unwrap();
    assert_eq!(m.title.as_deref(), Some("New"), "{kind:?}");
    assert_eq!(m.comment, None, "{kind:?}");
    assert_eq!(m.rating, None, "{kind:?}");
    assert!(!m.compilation, "{kind:?}");
    assert_eq!(m.bpm, None, "{kind:?}");
    assert_eq!(m.year, Some(2001), "{kind:?}");
    assert_eq!(m.rg_album_gain, None, "{kind:?}");
    assert_eq!(m.album.as_deref(), Some("Album"), "{kind:?}");
    assert_eq!(m.lyrics.as_deref(), Some("line one\nline two"), "{kind:?}");
    assert!(fixtures::contains(&std::fs::read(&p).unwrap(), &fx.payload), "{kind:?}");

    // Artwork: set, read back, extract, replace, remove.
    assert!(read_front_cover(&p).unwrap().is_none(), "{kind:?}");
    let png = fixtures::png();
    set_front_cover(&p, Artwork::front_cover(png.clone())).unwrap_or_else(|e| panic!("{kind:?}: set cover: {e}"));
    let a = read_front_cover(&p).unwrap().unwrap_or_else(|| panic!("{kind:?}: cover missing"));
    assert_eq!(a.data, png, "{kind:?}");
    assert_eq!(a.mime, "image/png", "{kind:?}");
    assert!(read(&p).unwrap().has_artwork, "{kind:?}");
    assert_eq!(read(&p).unwrap().title.as_deref(), Some("New"), "{kind:?}: tags lost by cover write");
    let out = extract_front_cover(&p, &p.with_file_name("cover")).unwrap().unwrap();
    assert_eq!(out.extension().unwrap(), "png");
    assert_eq!(std::fs::read(&out).unwrap(), png);
    std::fs::remove_file(&out).unwrap();

    let jpg = fixtures::jpeg();
    set_front_cover(&p, Artwork::front_cover(jpg.clone())).unwrap();
    let pics = read_pictures(&p).unwrap();
    assert_eq!(pics.len(), 1, "{kind:?}: cover not replaced");
    assert_eq!(pics[0].data, jpg, "{kind:?}");
    // A tag edit leaves the cover alone.
    write(&p, &TagEdit { genre: s("Other"), ..Default::default() }).unwrap();
    assert_eq!(read_pictures(&p).unwrap().len(), 1, "{kind:?}: cover lost by tag edit");

    remove_front_cover(&p).unwrap();
    assert!(read_pictures(&p).unwrap().is_empty(), "{kind:?}");
    assert!(!read(&p).unwrap().has_artwork, "{kind:?}");
    assert!(fixtures::contains(&std::fs::read(&p).unwrap(), &fx.payload), "{kind:?}");
}

#[test]
fn roundtrip_wav() {
    roundtrip(Kind::Wav);
}
#[test]
fn roundtrip_aiff() {
    roundtrip(Kind::Aiff);
}
#[test]
fn roundtrip_mp3() {
    roundtrip(Kind::Mp3);
}
#[test]
fn roundtrip_flac() {
    roundtrip(Kind::Flac);
}
#[test]
fn roundtrip_opus() {
    roundtrip(Kind::Opus);
}
#[test]
fn roundtrip_m4a() {
    roundtrip(Kind::M4a);
}
#[test]
fn roundtrip_wavpack() {
    roundtrip(Kind::WavPack);
}

#[test]
fn id3_version_preserved_and_forced() {
    let (_d, p, _) = setup(Kind::Mp3);
    let opts = WriteOptions { id3_version: Id3Version::V23, ..Default::default() };
    write_with(&p, &full_edit(), &opts).unwrap();
    let b = std::fs::read(&p).unwrap();
    assert_eq!(&b[..4], b"ID3\x03");
    let mut m = read(&p).unwrap();
    // v2.3 has no TSOT/TSOP/TSOA frames; lofty drops them.
    assert_eq!((m.sort_title.take(), m.sort_artist.take(), m.sort_album.take()), (None, None, None));
    m.sort_title = Some("Sort Title".into());
    m.sort_artist = Some("Sort Artist".into());
    m.sort_album = Some("Sort Album".into());
    check_full(&m, Kind::Mp3);
    // Preserve keeps 2.3.
    write(&p, &TagEdit { title: s("Again"), ..Default::default() }).unwrap();
    assert_eq!(&std::fs::read(&p).unwrap()[..4], b"ID3\x03");
    write_with(&p, &TagEdit { title: s("Four"), ..Default::default() }, &WriteOptions { id3_version: Id3Version::V24, ..Default::default() }).unwrap();
    assert_eq!(&std::fs::read(&p).unwrap()[..4], b"ID3\x04");
    assert_eq!(read(&p).unwrap().title.as_deref(), Some("Four"));
}

#[test]
fn year_keeps_full_date() {
    let (_d, p, _) = setup(Kind::Flac);
    // Seed a full date via a raw Vorbis comment.
    let mut vc = lofty::ogg::VorbisComments::default();
    vc.insert("DATE".into(), "1987-06-05".into());
    lofty::prelude::TagExt::save_to_path(&vc, &p, Default::default()).unwrap();
    write(&p, &TagEdit { year: Some(Some(1990)), ..Default::default() }).unwrap();
    let f = lofty::read_from_path(&p).unwrap();
    let t = f.primary_tag().unwrap();
    assert_eq!(t.get_string(&ItemKey::RecordingDate), Some("1990-06-05"));
}

#[test]
fn unknown_fields_survive() {
    let (_d, p, _) = setup(Kind::Mp3);
    let mut t = lofty::id3::v2::Id3v2Tag::new();
    t.insert_user_text("MY_CUSTOM".into(), "keep me".into());
    lofty::prelude::TagExt::save_to_path(&t, &p, Default::default()).unwrap();
    write(&p, &full_edit()).unwrap();
    let f = lofty::mpeg::MpegFile::read_from(&mut std::fs::File::open(&p).unwrap(), Default::default()).unwrap();
    assert_eq!(f.id3v2().unwrap().get_user_text("MY_CUSTOM"), Some("keep me"));
}

#[test]
fn other_popm_frames_kept_and_zeroed_on_clear() {
    use lofty::id3::v2::{Frame, Id3v2Tag, PopularimeterFrame};
    let (_d, p, _) = setup(Kind::Mp3);
    let mut t = Id3v2Tag::new();
    t.insert(Frame::Popularimeter(PopularimeterFrame::new("other@app".into(), 255, 42)));
    lofty::prelude::TagExt::save_to_path(&t, &p, Default::default()).unwrap();
    assert_eq!(read(&p).unwrap().rating, Some(100));
    write(&p, &TagEdit { rating: Some(Some(40)), ..Default::default() }).unwrap();
    assert_eq!(read(&p).unwrap().rating, Some(40));
    write(&p, &TagEdit { rating: Some(None), ..Default::default() }).unwrap();
    assert_eq!(read(&p).unwrap().rating, None);
    let f = lofty::mpeg::MpegFile::read_from(&mut std::fs::File::open(&p).unwrap(), Default::default()).unwrap();
    let counters: Vec<u64> = f
        .id3v2()
        .unwrap()
        .into_iter()
        .filter_map(|f| match f {
            Frame::Popularimeter(p) => Some(p.counter),
            _ => None,
        })
        .collect();
    assert_eq!(counters, vec![42]);
}

#[test]
fn first_write_migrates_existing_riff_info() {
    // A WAV with only a RIFF INFO tag: editing one field must not hide the
    // others behind a new, mostly-empty ID3v2 tag.
    let (_d, p, _) = setup(Kind::Wav);
    let mut info = lofty::iff::wav::RiffInfoList::default();
    info.insert("INAM".into(), "Info Title".into());
    info.insert("IART".into(), "Info Artist".into());
    lofty::prelude::TagExt::save_to_path(&info, &p, Default::default()).unwrap();
    assert_eq!(read(&p).unwrap().title.as_deref(), Some("Info Title"));
    write(&p, &TagEdit { genre: s("Jazz"), ..Default::default() }).unwrap();
    let m = read(&p).unwrap();
    assert_eq!((m.title.as_deref(), m.artist.as_deref(), m.genre.as_deref()), (Some("Info Title"), Some("Info Artist"), Some("Jazz")));
}

#[test]
fn batch_reports_per_file() {
    let dir = tempfile::tempdir().unwrap();
    let a = fixtures::wav().write_to(dir.path(), "a");
    let b = dir.path().join("missing.wav");
    let c = fixtures::flac().write_to(dir.path(), "c");
    let e = TagEdit { album: s("Batch"), ..Default::default() };
    let r = write_batch([(a.as_path(), &e), (b.as_path(), &e), (c.as_path(), &e)], &WriteOptions::default());
    assert_eq!(r.len(), 3);
    assert!(r[0].result.is_ok() && r[1].result.is_err() && r[2].result.is_ok());
    assert_eq!(read(&c).unwrap().album.as_deref(), Some("Batch"));
}

#[test]
fn failed_write_leaves_original() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("junk.mp3");
    std::fs::write(&p, b"not audio at all").unwrap();
    assert!(write(&p, &TagEdit { title: s("x"), ..Default::default() }).is_err());
    assert_eq!(std::fs::read(&p).unwrap(), b"not audio at all");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn empty_edit_is_noop() {
    let (_d, p, fx) = setup(Kind::Wav);
    write(&p, &TagEdit::default()).unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), fx.bytes);
}

#[test]
fn edit_from_meta_roundtrips() {
    let (_d, p, _) = setup(Kind::Flac);
    write(&p, &full_edit()).unwrap();
    let m = read(&p).unwrap();
    let (_d2, p2, _) = setup(Kind::Mp3);
    write(&p2, &TagEdit::from(&m)).unwrap();
    check_full(&read(&p2).unwrap(), Kind::Mp3);
}

#[test]
fn musicbrainz_ids_read() {
    let (_d, p, _) = setup(Kind::Flac);
    let mut vc = lofty::ogg::VorbisComments::default();
    vc.insert("MUSICBRAINZ_TRACKID".into(), "11111111-1111-1111-1111-111111111111".into());
    vc.insert("MUSICBRAINZ_ALBUMID".into(), "22222222-2222-2222-2222-222222222222".into());
    vc.insert("MUSICBRAINZ_ARTISTID".into(), "33333333-3333-3333-3333-333333333333".into());
    lofty::prelude::TagExt::save_to_path(&vc, &p, Default::default()).unwrap();
    let m = read(&p).unwrap();
    assert_eq!(m.musicbrainz.recording.as_deref(), Some("11111111-1111-1111-1111-111111111111"));
    assert_eq!(m.musicbrainz.release.as_deref(), Some("22222222-2222-2222-2222-222222222222"));
    assert_eq!(m.musicbrainz.artist.as_deref(), Some("33333333-3333-3333-3333-333333333333"));
}


