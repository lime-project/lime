use super::*;
use crate::color::{art_colors, average_color, contrast_ratio, dominant_color};
use crate::lru::ByteLru;
use crate::source::{find_embedded, find_folder_image};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "lime-art-test-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    fn join(&self, s: &str) -> PathBuf {
        self.0.join(s)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rgb_image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> image::RgbImage {
    image::RgbImage::from_fn(w, h, |x, y| image::Rgb(f(x, y)))
}

fn jpeg(w: u32, h: u32, c: [u8; 3]) -> Vec<u8> {
    let img = rgb_image(w, h, |x, y| if (x / 8 + y / 8) % 2 == 0 { c } else { [c[0] / 2, c[1] / 2, c[2] / 2] });
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90)
        .encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    buf
}

fn png_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba(px));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn wav_bytes() -> Vec<u8> {
    let data = vec![0u8; 400];
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&1u16.to_le_bytes()); // mono
    v.extend_from_slice(&44100u32.to_le_bytes());
    v.extend_from_slice(&88200u32.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&data);
    v
}

fn flac_bytes() -> Vec<u8> {
    let mut v = b"fLaC".to_vec();
    v.extend_from_slice(&[0x00, 0, 0, 34]); // STREAMINFO, 34 bytes
    v.extend_from_slice(&4096u16.to_be_bytes());
    v.extend_from_slice(&4096u16.to_be_bytes());
    v.extend_from_slice(&[0; 6]); // min/max frame size
    let packed: u64 = (44100u64 << 44) | (1 << 41) | (15 << 36); // 2 ch, 16 bit, 0 samples
    v.extend_from_slice(&packed.to_be_bytes());
    v.extend_from_slice(&[0; 16]); // MD5
    v.extend_from_slice(&[0x81, 0, 0, 64]); // last block: PADDING, 64 bytes
    v.extend_from_slice(&[0; 64]);
    v.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x08, 0x00, 0x00]); // start of a frame
    v
}

fn mp3_bytes() -> Vec<u8> {
    // MPEG-1 Layer III, 128 kbps, 44.1 kHz, no padding: 417-byte frames.
    let mut v = Vec::new();
    for _ in 0..6 {
        v.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        v.extend_from_slice(&[0u8; 413]);
    }
    v
}

fn embed(path: &Path, pics: &[(lofty::picture::PictureType, Vec<u8>)]) {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture};
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    let mut tf = lofty::read_from_path(path).expect("lofty reads fixture");
    let tt = if tf.file_type() == lofty::file::FileType::Flac { TagType::VorbisComments } else { TagType::Id3v2 };
    let mut tag = Tag::new(tt);
    for (ty, data) in pics {
        tag.push_picture(Picture::new_unchecked(*ty, Some(MimeType::Jpeg), None, data.clone()));
    }
    tf.insert_tag(tag);
    tf.save_to_path(path, WriteOptions::default()).expect("lofty writes fixture");
}

#[test]
fn art_id_hex_roundtrip_and_stability() {
    let a = ArtId::of_bytes(b"hello");
    assert_eq!(a, ArtId::of_bytes(b"hello"));
    assert_ne!(a, ArtId::of_bytes(b"hello!"));
    let h = a.to_hex();
    assert_eq!(h.len(), 32);
    assert_eq!(ArtId::from_hex(&h), Some(a));
    assert_eq!(a.to_string(), h);
    assert_eq!(ArtId::from_hex("xyz"), None);
}

#[test]
fn fit_and_sizes() {
    use crate::thumb::fit;
    assert_eq!(fit(1000, 1000, 320), (320, 320));
    assert_eq!(fit(1000, 500, 320), (320, 160));
    assert_eq!(fit(500, 1000, 160), (80, 160));
    assert_eq!(fit(100, 50, 320), (100, 50)); // no upscale
    assert_eq!(fit(10000, 1, 64), (64, 1));
    assert_eq!(ThumbSize::for_px(1), ThumbSize::S64);
    assert_eq!(ThumbSize::for_px(64), ThumbSize::S64);
    assert_eq!(ThumbSize::for_px(100), ThumbSize::S160);
    assert_eq!(ThumbSize::for_px(240), ThumbSize::S320);
    assert_eq!(ThumbSize::for_px(999), ThumbSize::S320);
}

#[test]
fn folder_image_priority() {
    let d = TempDir::new("folder");
    let img = jpeg(16, 16, [200, 0, 0]);
    assert_eq!(find_folder_image(&d.0), None);
    std::fs::write(d.join("random.jpg"), jpeg(64, 64, [1, 2, 3])).unwrap();
    std::fs::write(d.join("Back.JPG"), jpeg(128, 128, [1, 2, 3])).unwrap();
    std::fs::write(d.join("notes.txt"), b"hi").unwrap();
    assert_eq!(find_folder_image(&d.0), Some(d.join("random.jpg")), "largest non-back image");
    std::fs::write(d.join("Artist - Album - Front.png"), &img).unwrap();
    assert_eq!(find_folder_image(&d.0), Some(d.join("Artist - Album - Front.png")));
    std::fs::write(d.join("Folder.PNG"), &img).unwrap();
    assert_eq!(find_folder_image(&d.0), Some(d.join("Folder.PNG")));
    std::fs::write(d.join("COVER.Jpeg"), &img).unwrap();
    assert_eq!(find_folder_image(&d.0), Some(d.join("COVER.Jpeg")));

    let only_back = TempDir::new("folder2");
    std::fs::write(only_back.join("back.jpg"), &img).unwrap();
    assert_eq!(find_folder_image(&only_back.0), Some(only_back.join("back.jpg")), "last resort");
}

#[test]
fn embedded_art_in_wav_flac_mp3() {
    use lofty::picture::PictureType;
    let d = TempDir::new("embed");
    let front = jpeg(40, 40, [0, 200, 0]);
    let back = jpeg(40, 40, [0, 0, 200]);
    for (name, bytes) in [("a.wav", wav_bytes()), ("b.flac", flac_bytes()), ("c.mp3", mp3_bytes())] {
        let p = d.join(name);
        std::fs::write(&p, bytes).unwrap();
        assert_eq!(find_embedded(&p), None, "{name}: no art yet");
        embed(&p, &[(PictureType::CoverBack, back.clone()), (PictureType::CoverFront, front.clone())]);
        assert_eq!(find_embedded(&p).as_deref(), Some(&front[..]), "{name}: front cover preferred");
    }
    // Embedded beats folder images.
    std::fs::write(d.join("cover.jpg"), jpeg(30, 30, [9, 9, 9])).unwrap();
    let s = find_cover_source(&d.join("b.flac")).unwrap();
    assert_eq!(s.origin, ArtOrigin::Embedded);
    assert_eq!(s.bytes, front);
    // A track without art falls back to the folder image.
    std::fs::write(d.join("plain.wav"), wav_bytes()).unwrap();
    let s = find_cover_source(&d.join("plain.wav")).unwrap();
    assert_eq!(s.origin, ArtOrigin::Folder(d.join("cover.jpg")));
    // An image path is its own source.
    assert_eq!(find_cover_source(&d.join("cover.jpg")).unwrap().origin, ArtOrigin::File);
    assert_eq!(find_cover(&d.join("missing.wav")), None);
}

#[test]
fn cache_creates_all_sizes_keeps_aspect_and_hits() {
    let music = TempDir::new("music");
    let cdir = TempDir::new("cache");
    let track = music.join("01.wav");
    std::fs::write(&track, wav_bytes()).unwrap();
    let art = jpeg(800, 400, [220, 40, 40]);
    std::fs::write(music.join("cover.jpg"), &art).unwrap();
    let id = ArtId::of_bytes(&art);

    let cache = ArtCache::new(&cdir.0).unwrap();
    let t = cache.get_or_create(&track, ThumbSize::S160).unwrap();
    assert_eq!((t.id, t.width, t.height), (id, 160, 80));
    assert_eq!(t.bgra.len(), 160 * 80 * 4);
    assert!(t.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    for s in ThumbSize::ALL {
        let p = cache.thumb_path(id, s);
        assert!(p.is_file(), "{p:?}");
        assert!(p.starts_with(cdir.join(&id.to_hex()[..2])));
    }
    let big = cache.get_or_create(&track, ThumbSize::S320).unwrap();
    assert_eq!((big.width, big.height), (320, 160));
    let small = cache.get_by_id(id, ThumbSize::S64).unwrap().unwrap();
    assert_eq!((small.width, small.height), (64, 32));
    // Rough colour fidelity through resize + JPEG.
    let avg = average_color(&big);
    assert!(avg.r > 120 && avg.g < 60, "{avg:?}");
    assert_eq!(cache.resolve_id(&track).unwrap(), Some(id));

    // The source index persists: a fresh instance resolves without change.
    drop(cache);
    let cache = ArtCache::new(&cdir.0).unwrap();
    assert_eq!(cache.stats().unwrap().indexed_sources, 1);
    assert_eq!(cache.get_or_create(&track, ThumbSize::S64).unwrap().id, id);
    // Another track sharing the folder shares the art id and files.
    let t2 = music.join("02.wav");
    std::fs::write(&t2, wav_bytes()).unwrap();
    assert_eq!(cache.get_or_create(&t2, ThumbSize::S64).unwrap().id, id);
    assert_eq!(cache.stats().unwrap().thumb_files, 3);
}

#[test]
fn no_art_is_negative_cached_until_folder_changes() {
    let music = TempDir::new("noart");
    let cdir = TempDir::new("noart-cache");
    let track = music.join("x.wav");
    std::fs::write(&track, wav_bytes()).unwrap();
    let cache = ArtCache::new(&cdir.0).unwrap();
    assert_eq!(cache.get_or_create(&track, ThumbSize::S64), Err(ArtError::NoArt));
    assert_eq!(cache.resolve_id(&track).unwrap(), None);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(music.join("folder.png"), png_rgba(50, 50, [0, 0, 255, 255])).unwrap();
    let t = cache.get_or_create(&track, ThumbSize::S64).unwrap();
    assert_eq!((t.width, t.height), (50, 50));
    // Missing source → Io error.
    assert!(matches!(cache.get_or_create(&music.join("nope.wav"), ThumbSize::S64), Err(ArtError::Io(_))));
    // Garbage image → Decode error.
    std::fs::write(music.join("bad.jpg"), b"\xFF\xD8\xFFnot really a jpeg").unwrap();
    assert!(matches!(cache.get_or_create(&music.join("bad.jpg"), ThumbSize::S64), Err(ArtError::Decode(_))));
}

#[test]
fn alpha_flattened_and_letterbox_is_premultiplied_transparent() {
    let cdir = TempDir::new("alpha");
    let cache = ArtCache::new(&cdir.0).unwrap();
    // Half-transparent pure red, 200x100 → flattened onto white = (255,128,128).
    let t = cache.create_from_bytes(&png_rgba(200, 100, [255, 0, 0, 128]), ThumbSize::S64).unwrap();
    assert_eq!((t.width, t.height), (64, 32));
    let [b, g, r, a] = t.pixel(10, 10);
    assert_eq!(a, 255);
    assert!(r > 245 && (115..=140).contains(&g) && (115..=140).contains(&b), "{:?}", (r, g, b));
    let lb = t.letterboxed();
    assert_eq!((lb.width, lb.height), (64, 64));
    assert_eq!(lb.pixel(0, 0), [0, 0, 0, 0]);
    assert_eq!(lb.pixel(32, 63), [0, 0, 0, 0]);
    assert_eq!(lb.pixel(32, 32)[3], 255);
    assert_eq!(lb.pixel(0, 16), t.pixel(0, 0));
}

#[test]
fn stats_prune_clear() {
    let cdir = TempDir::new("prune");
    let cache = ArtCache::new(&cdir.0).unwrap();
    for i in 0..5u8 {
        cache.create_from_bytes(&jpeg(300, 300, [i * 40, 100, 50]), ThumbSize::S64).unwrap();
    }
    let st = cache.stats().unwrap();
    assert_eq!(st.thumb_files, 15);
    assert!(st.thumb_bytes > 0 && st.oldest.is_some());
    let rep = cache.prune(&PrunePolicy { max_age: Some(Duration::from_secs(3600)), max_bytes: None }).unwrap();
    assert_eq!(rep.removed_files, 0);
    let target = st.thumb_bytes / 2;
    let rep = cache.prune(&PrunePolicy { max_age: None, max_bytes: Some(target) }).unwrap();
    assert!(rep.removed_files > 0 && rep.remaining_bytes <= target);
    assert_eq!(cache.stats().unwrap().thumb_bytes, rep.remaining_bytes);
    std::fs::write(cdir.join("keep.txt"), b"not ours").unwrap();
    cache.clear().unwrap();
    let st = cache.stats().unwrap();
    assert_eq!((st.thumb_files, st.indexed_sources), (0, 0));
    assert!(cdir.join("keep.txt").exists(), "clear only removes cache files");
    // Still usable after clear.
    cache.create_from_bytes(&jpeg(10, 10, [1, 1, 1]), ThumbSize::S64).unwrap();
}

#[test]
fn index_invalidate_and_compact() {
    let music = TempDir::new("inv");
    let cdir = TempDir::new("inv-cache");
    let track = music.join("t.wav");
    std::fs::write(&track, wav_bytes()).unwrap();
    std::fs::write(music.join("cover.jpg"), jpeg(20, 20, [5, 5, 5])).unwrap();
    let cache = ArtCache::new(&cdir.0).unwrap();
    cache.resolve_id(&track).unwrap().unwrap();
    cache.invalidate(&track);
    assert_eq!(cache.stats().unwrap().indexed_sources, 0);
    cache.resolve_id(&track).unwrap().unwrap();
    cache.compact_index().unwrap();
    drop(cache);
    let cache = ArtCache::new(&cdir.0).unwrap();
    assert_eq!(cache.stats().unwrap().indexed_sources, 1);
}

#[test]
fn byte_lru_evicts_least_recent() {
    let mut l: ByteLru<u32, u32> = ByteLru::new(100);
    l.insert(1, 1, 40);
    l.insert(2, 2, 40);
    assert_eq!(l.get(&1), Some(1)); // 1 is now most recent
    l.insert(3, 3, 40); // evicts 2
    assert_eq!(l.get(&2), None);
    assert_eq!(l.get(&1), Some(1));
    assert_eq!(l.used(), 80);
    l.insert(4, 4, 1000); // over budget: not stored
    assert_eq!(l.get(&4), None);
    l.insert(1, 9, 10); // replace updates cost
    assert_eq!((l.get(&1), l.used(), l.len()), (Some(9), 50, 2));
}

fn setup_tracks(n: usize, dir: &TempDir) -> Vec<PathBuf> {
    (0..n)
        .map(|i| {
            let album = dir.join(&format!("album{i}"));
            std::fs::create_dir_all(&album).unwrap();
            std::fs::write(album.join("cover.jpg"), jpeg(120, 120, [(i * 20) as u8, 80, 160])).unwrap();
            let t = album.join("01.wav");
            std::fs::write(&t, wav_bytes()).unwrap();
            t
        })
        .collect()
}

#[test]
fn loader_delivers_and_memory_caches() {
    let music = TempDir::new("loader");
    let cdir = TempDir::new("loader-cache");
    let tracks = setup_tracks(6, &music);
    std::fs::create_dir_all(music.join("x")).unwrap();
    let noart_in_dir = music.join("x").join("lonely.wav");
    std::fs::write(&noart_in_dir, wav_bytes()).unwrap();
    let cache = Arc::new(ArtCache::new(&cdir.0).unwrap());
    let (tx, rx) = mpsc::channel();
    let loader = ArtLoader::new(cache, LoaderConfig { threads: 3, memory_budget: 8 << 20 }, move |k: usize, r| {
        tx.send((k, r)).unwrap();
    });
    for (i, t) in tracks.iter().enumerate() {
        assert!(matches!(loader.request(i, t, ThumbSize::S64, 1), RequestStatus::Queued));
    }
    assert!(matches!(loader.request(99, &noart_in_dir, ThumbSize::S64, 1), RequestStatus::Queued));
    let mut got: Vec<(usize, Result<Arc<Thumb>, ArtError>)> =
        (0..7).map(|_| rx.recv_timeout(Duration::from_secs(20)).unwrap()).collect();
    got.sort_by_key(|g| g.0);
    for (i, r) in &got[..6] {
        let t = r.as_ref().unwrap();
        assert_eq!((t.width, t.height), (64, 64), "{i}");
    }
    assert_eq!(got[6].0, 99);
    assert_eq!(got[6].1, Err(ArtError::NoArt));
    // Now served from memory, no callback.
    assert!(matches!(loader.request(0, &tracks[0], ThumbSize::S64, 1), RequestStatus::Ready(_)));
    assert!(matches!(loader.request(99, &noart_in_dir, ThumbSize::S64, 1), RequestStatus::NoArt));
    assert!(loader.cached(&tracks[1], ThumbSize::S64).unwrap().is_some());
    assert!(loader.memory_used() > 0);
    loader.forget(&tracks[1]);
    assert!(loader.cached(&tracks[1], ThumbSize::S64).is_none());
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn loader_cancels_stale_generations_and_dedupes() {
    let music = TempDir::new("gen");
    let cdir = TempDir::new("gen-cache");
    let tracks = setup_tracks(8, &music);
    let cache = Arc::new(ArtCache::new(&cdir.0).unwrap());
    let (tx, rx) = mpsc::channel();
    let loader = ArtLoader::new(cache, LoaderConfig { threads: 2, memory_budget: 8 << 20 }, move |k: (u64, usize), r| {
        tx.send((k, r.is_ok())).unwrap();
    });
    loader.pause(true);
    for (i, t) in tracks.iter().enumerate() {
        loader.request((1, i), t, ThumbSize::S160, 1);
        loader.request((1, i), t, ThumbSize::S160, 1); // duplicate
    }
    assert_eq!(loader.pending(), 8, "duplicates collapse");
    // Scroll: new generation with two visible items.
    assert!(matches!(loader.request((2, 0), &tracks[6], ThumbSize::S160, 2), RequestStatus::Queued));
    assert!(matches!(loader.request((2, 1), &tracks[7], ThumbSize::S160, 2), RequestStatus::Queued));
    assert_eq!(loader.pending(), 2);
    assert!(matches!(loader.request((1, 0), &tracks[0], ThumbSize::S160, 1), RequestStatus::Stale));
    assert_eq!(loader.generation(), 2);
    loader.pause(false);
    let mut got: Vec<_> = (0..2).map(|_| rx.recv_timeout(Duration::from_secs(20)).unwrap()).collect();
    got.sort();
    assert_eq!(got, vec![((2, 0), true), ((2, 1), true)]);
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "stale requests never reported");
    loader.set_generation(3);
    loader.cancel_all();
    assert_eq!(loader.pending(), 0);
}

#[test]
fn colors_have_contrast() {
    let id = ArtId(1);
    let mk = |w: u32, h: u32, f: &dyn Fn(u32, u32) -> [u8; 3]| {
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = f(x, y);
                bgra.extend_from_slice(&[b, g, r, 255]);
            }
        }
        Thumb { id, size: ThumbSize::S64, width: w, height: h, bgra }
    };
    // Dark navy border with a yellow and a light-blue block inside.
    let t = mk(64, 64, &|x, y| {
        if (16..48).contains(&x) && (16..36).contains(&y) {
            [250, 220, 40]
        } else if (16..48).contains(&x) && (36..48).contains(&y) {
            [120, 170, 255]
        } else {
            [10, 20, 60]
        }
    });
    let c = art_colors(&t);
    assert_eq!(c.background, Rgb::new(10, 20, 60));
    assert_eq!(c.primary, Rgb::new(250, 220, 40));
    assert!(contrast_ratio(c.primary, c.background) >= 4.5);
    assert!(contrast_ratio(c.secondary, c.background) >= 3.0);
    assert_ne!(c.primary, c.secondary);
    assert_eq!(dominant_color(&t), Rgb::new(10, 20, 60));

    // Flat mid-grey: text colours are synthesised but still readable.
    let g = mk(32, 32, &|_, _| [128, 128, 128]);
    let c = art_colors(&g);
    assert_eq!(c.background, Rgb::new(128, 128, 128));
    assert!(contrast_ratio(c.primary, c.background) >= 4.5, "{c:?}");
    assert!(contrast_ratio(c.secondary, c.background) >= 3.0, "{c:?}");
    assert_eq!(average_color(&g), Rgb::new(128, 128, 128));
    assert_eq!(Rgb::new(1, 2, 3).colorref(), 0x030201);
}

#[test]
fn decode_compat() {
    let r = decode(&png_rgba(3, 2, [1, 2, 3, 4])).unwrap();
    assert_eq!((r.width, r.height, r.pixels.len()), (3, 2, 24));
    assert!(decode(b"nope").is_none());
}

/// `cargo test -p lime-art --release -- --ignored --nocapture bench`
#[test]
#[ignore]
fn bench_thumbnail_many() {
    let n: usize = std::env::var("LIME_ART_BENCH_N").ok().and_then(|s| s.parse().ok()).unwrap_or(200);
    let src = TempDir::new("bench-src");
    let cdir = TempDir::new("bench-cache");
    let t0 = std::time::Instant::now();
    let files: Vec<PathBuf> = (0..n)
        .map(|i| {
            let p = src.join(&format!("img{i}.jpg"));
            let img = rgb_image(1200, 1200, |x, y| [(x ^ y) as u8, (x + i as u32) as u8, y as u8]);
            let mut buf = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90)
                .encode(img.as_raw(), 1200, 1200, image::ExtendedColorType::Rgb8)
                .unwrap();
            std::fs::write(&p, buf).unwrap();
            p
        })
        .collect();
    eprintln!("generated {n} 1200x1200 JPEGs in {:?}", t0.elapsed());
    let cache = Arc::new(ArtCache::new(&cdir.0).unwrap());

    let t = std::time::Instant::now();
    for f in &files[..n / 4] {
        cache.get_or_create(f, ThumbSize::S160).unwrap();
    }
    let single = t.elapsed();
    eprintln!("cold, 1 thread: {:?}/image", single / (n / 4) as u32);

    let (tx, rx) = mpsc::channel();
    let loader = ArtLoader::new(Arc::clone(&cache), LoaderConfig::default(), move |_: usize, r| {
        tx.send(r.is_ok()).unwrap();
    });
    let t = std::time::Instant::now();
    for (i, f) in files[n / 4..].iter().enumerate() {
        loader.request(i, f, ThumbSize::S160, 1);
    }
    let m = n - n / 4;
    assert!((0..m).all(|_| rx.recv().unwrap()));
    let el = t.elapsed();
    eprintln!("cold, loader ({:?}): {m} in {el:?} = {:?}/image", LoaderConfig::default().threads, el / m as u32);

    loader.clear_memory();
    let t = std::time::Instant::now();
    for (i, f) in files.iter().enumerate() {
        loader.request(i, f, ThumbSize::S160, 2);
    }
    assert!((0..n).all(|_| rx.recv().unwrap()));
    eprintln!("warm disk, loader: {:?}/image", t.elapsed() / n as u32);
    let t = std::time::Instant::now();
    for (i, f) in files.iter().enumerate() {
        assert!(matches!(loader.request(i, f, ThumbSize::S160, 2), RequestStatus::Ready(_)));
    }
    eprintln!("memory hits: {:?}/image", t.elapsed() / n as u32);
    eprintln!("{:?}", cache.stats().unwrap());
}

fn png_gray(w: u32, h: u32) -> Vec<u8> {
    let img = image::GrayImage::new(w, h);
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

/// Audit F8: display decodes are capped at 8192² / 256 MiB.
#[test]
fn decode_limits_reject_oversized_dimensions() {
    assert!(decode_limited(&png_gray(MAX_DECODE_DIM, 1)).is_some());
    assert!(decode_limited(&png_gray(MAX_DECODE_DIM + 1, 1)).is_none());
    assert!(decode(&png_gray(1, MAX_DECODE_DIM + 1)).is_none());
    // Header claiming 60000×60000 with no data must fail fast, not allocate.
    let mut bomb = png_gray(1, 1);
    bomb[16..20].copy_from_slice(&60_000u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&60_000u32.to_be_bytes());
    assert!(decode_limited(&bomb).is_none());
    assert_eq!(MAX_DECODE_ALLOC, 256 << 20);
}

/// Audit F8: folder images over 32 MiB are never read; moderate sizes win.
#[test]
fn folder_image_size_caps() {
    use crate::source::{read_image_capped, MAX_IMAGE_FILE_BYTES};
    let d = TempDir::new("folder-cap");
    let huge = vec![0u8; (MAX_IMAGE_FILE_BYTES + 1) as usize];
    std::fs::write(d.join("cover.jpg"), &huge).unwrap();
    assert_eq!(find_folder_image(&d.0), None, "oversized cover ignored");
    assert!(read_image_capped(&d.join("cover.jpg")).is_none());
    assert!(find_cover_source(&d.join("cover.jpg")).is_none());
    std::fs::write(d.join("a.jpg"), vec![1u8; 5 << 20]).unwrap();
    std::fs::write(d.join("b.jpg"), vec![1u8; 1 << 20]).unwrap();
    std::fs::write(d.join("c.jpg"), vec![1u8; 1000]).unwrap();
    assert_eq!(find_folder_image(&d.0), Some(d.join("b.jpg")), "largest reasonable size preferred");
}
