//! Whole-folder downloads with pictures against a sharing mock peer
//! (loopback only): the listing's pictures, including an artwork
//! subfolder, are fetched after the songs into a separate (quarantine)
//! folder; programs and the second disc's folder are never requested; the
//! content check tells real pictures from disguised programs and archives
//! (decoding and re-encoding are `lime_art::sanitize`'s, tested in Lime).

mod common;

use std::fs;
use std::time::Duration;

use common::*;
use lime_slsk::cover::{artwork_images, plan_download, FileClass, MAX_IMAGE_BYTES};
use lime_slsk::verify::{judge_image, ImageType, Problem};
use lime_slsk::{DownloadState, Event, FileEntry, ShareConfig, SharedFolder};

const T: Duration = Duration::from_secs(20);

fn png_head() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x10\0\0\0\x10\x08\x02\0\0\0".to_vec();
    v.extend_from_slice(&[0x90, 0x91, 0x68, 0x36]);
    v
}

fn jpeg_head() -> Vec<u8> {
    let mut v = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0".to_vec();
    v.extend_from_slice(&[0xAB; 64]);
    v
}

#[test]
fn whole_folder_fetches_every_picture_into_quarantine_and_checks_content() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("bob-share");
    let album = root.join("Artist").join("Album (2020)");
    fs::create_dir_all(album.join("Scans")).unwrap();
    fs::create_dir_all(album.join("CD2").join("Scans")).unwrap();
    fs::write(album.join("01 - One.flac"), vec![1u8; 5000]).unwrap();
    fs::write(album.join("02 - Two.flac"), vec![2u8; 5000]).unwrap();
    fs::write(album.join("album.cue"), b"FILE \"01 - One.flac\" WAVE\r\n").unwrap();
    fs::write(album.join("front.jpg"), jpeg_head()).unwrap();
    fs::write(album.join("back.png"), png_head()).unwrap();
    fs::write(album.join("fake.jpg"), png_head()).unwrap();
    fs::write(album.join("cover.jpg"), b"MZ\x90\0\x03\0\0\0\x04\0\0\0 program").unwrap();
    fs::write(album.join("art.jpg"), b"PK\x03\x04\x14\0\0\0\x08\0 zip").unwrap();
    fs::write(album.join("cover.jpg.exe"), b"MZ\x90\0 program").unwrap();
    fs::write(album.join("setup.exe"), b"MZ\x90\0 program").unwrap();
    fs::write(album.join("Scans").join("inlay.jpg"), jpeg_head()).unwrap();
    fs::write(album.join("Scans").join("disc.png"), png_head()).unwrap();
    fs::write(album.join("CD2").join("01 - Three.flac"), vec![3u8; 5000]).unwrap();
    fs::write(album.join("CD2").join("Scans").join("cd2.jpg"), jpeg_head()).unwrap();
    let mut bcfg = config(&server, "bob", tmp.path());
    bcfg.share = ShareConfig {
        enabled: true,
        folders: vec![SharedFolder { path: root.clone(), virtual_name: Some("@@bob".into()) }],
        ..Default::default()
    };
    let bob = connect(&server, bcfg);
    wait_event(&bob, T, |e| matches!(e, Event::ShareRescanned { .. }).then_some(()));
    let alice = connect(&server, config(&server, "alice", tmp.path()));

    let dir = "@@bob\\Artist\\Album (2020)";
    let t = alice.browse_folder("bob", dir);
    let folders = wait_event(&alice, T, |e| match e {
        Event::FolderContents { user, token, folders, .. } if user == "bob" && *token == t => Some(folders.clone()),
        Event::BrowseFailed { token, error, .. } if *token == t => panic!("{error}"),
        _ => None,
    });
    let f = folders.iter().find(|f| f.path == dir).expect("folder");
    let listing: Vec<FileEntry> = f.files.iter().map(|x| FileEntry { path: f.file_path(x), ..x.clone() }).collect();
    let art = artwork_images(dir, &folders);
    let art_names: Vec<&str> = art.iter().map(|x| x.path.as_str()).collect();
    assert_eq!(art_names, [format!("{dir}\\Scans\\disc.png"), format!("{dir}\\Scans\\inlay.jpg")], "CD2's scans stay with CD2");
    let plan = plan_download(&listing, dir, &art);
    let classes: Vec<FileClass> = plan.iter().map(|p| p.class).collect();
    assert_eq!(&classes[..3], &[FileClass::Audio, FileClass::Audio, FileClass::Sidecar], "songs first, pictures last");
    assert!(classes[3..].iter().all(|c| *c == FileClass::Image));
    assert_eq!(plan.len(), 3 + 5 + 2, "{plan:?}");
    assert!(plan.iter().all(|p| !p.file.path.ends_with(".exe")));

    // Pictures into quarantine (keeping the subfolder apart), the rest
    // into the album's staging folder.
    let (staging, q) = (tmp.path().join("staging"), tmp.path().join("quarantine"));
    let ids: Vec<(u64, usize)> = plan
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let sub: std::path::PathBuf = p.sub.iter().collect();
            let to = if p.class == FileClass::Image { q.join(sub) } else { staging.clone() };
            (alice.download("bob", &p.file.path, Some(p.file.size), Some(to)), i)
        })
        .collect();
    wait_until(T, || {
        let d = alice.downloads();
        ids.iter().all(|(id, _)| d.iter().any(|x| x.id == *id && x.state == DownloadState::Completed))
    });
    let asked: Vec<String> = alice.downloads().into_iter().map(|d| d.remote_path).collect();
    assert_eq!(asked.len(), plan.len());
    assert!(asked.iter().all(|p| !p.ends_with(".exe") && !p.contains("CD2")), "{asked:?}");
    // Nothing that is (or claims to be) a picture landed in staging.
    let staged: Vec<String> = fs::read_dir(&staging).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    let mut staged = staged;
    staged.sort();
    assert_eq!(staged, ["01 - One.flac", "02 - Two.flac", "album.cue"]);
    assert!(q.join("Scans").join("inlay.jpg").is_file() && q.join("front.jpg").is_file());

    // The content check on what arrived.
    let downloads = alice.downloads();
    let judge = |name: &str| {
        let (id, i) = ids.iter().find(|(_, i)| plan[*i].file.path.ends_with(&format!("\\{name}"))).copied().unwrap();
        let local = downloads.iter().find(|d| d.id == id).and_then(|d| d.local_path.clone()).unwrap();
        assert!(local.starts_with(&q), "{name} downloaded into quarantine");
        let bytes = fs::read(&local).unwrap();
        judge_image(&plan[i].file, bytes.len() as u64, &bytes, MAX_IMAGE_BYTES)
    };
    assert_eq!(judge("front.jpg"), Ok(ImageType::Jpeg));
    assert_eq!(judge("back.png"), Ok(ImageType::Png));
    assert_eq!(judge("inlay.jpg"), Ok(ImageType::Jpeg));
    assert_eq!(judge("fake.jpg"), Ok(ImageType::Png), "a PNG named .jpg is what it is");
    let exe = judge("cover.jpg").unwrap_err();
    assert_eq!(exe.problem, Problem::NotImage);
    assert!(exe.reason.contains("Windows program"), "{}", exe.reason);
    let zip = judge("art.jpg").unwrap_err();
    assert!(zip.reason.contains("ZIP archive"), "{}", zip.reason);
}

/// Picture size caps: scans up to 50 MiB are fetched, anything larger is
/// skipped by name and size before any request.
#[test]
fn picture_caps() {
    let big = FileEntry { path: "@@x\\A\\scan.png".into(), size: MAX_IMAGE_BYTES + 1, ..Default::default() };
    let ok = FileEntry { path: "@@x\\A\\scan.jpg".into(), size: MAX_IMAGE_BYTES, ..Default::default() };
    let plan = plan_download(&[big, ok], "@@x\\A", &[]);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].file.path, "@@x\\A\\scan.jpg");
}
