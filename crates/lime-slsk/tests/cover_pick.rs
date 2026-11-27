//! Cover picking against a sharing mock peer (loopback only): the folder
//! listing a user browses is filtered down to safe cover candidates (unsafe
//! names never offered), and only the image the user picks is requested.

mod common;

use std::fs;
use std::time::Duration;

use common::*;
use lime_slsk::cover::{cover_choices, is_cover_candidate};
use lime_slsk::{DownloadState, Event, FileEntry, ShareConfig, SharedFolder};

const T: Duration = Duration::from_secs(20);

#[test]
fn browsed_folder_offers_only_safe_covers_and_fetches_only_the_pick() {
    let server = MockServer::start();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("bob-share");
    let album = root.join("Artist").join("Album (2020)");
    fs::create_dir_all(&album).unwrap();
    fs::write(album.join("01 - One.flac"), vec![1u8; 4000]).unwrap();
    fs::write(album.join("02 - Two.flac"), vec![2u8; 4000]).unwrap();
    fs::write(album.join("cover.jpg"), b"\xFF\xD8\xFF pretend jpeg cover").unwrap();
    fs::write(album.join("back.png"), b"\x89PNG\r\n\x1a\n pretend png").unwrap();
    fs::write(album.join("cover.jpg.exe"), b"MZ\x90\0 program").unwrap();
    fs::write(album.join("front.exe.jpg"), b"MZ\x90\0 program").unwrap();
    fs::write(album.join("folder.gif"), b"GIF89a").unwrap();
    fs::write(album.join("empty.jpg"), b"").unwrap();
    let mut bcfg = config(&server, "bob", tmp.path());
    bcfg.share = ShareConfig {
        enabled: true,
        folders: vec![SharedFolder {
            path: root.clone(),
            virtual_name: Some("@@bob".into()),
        }],
        ..Default::default()
    };
    let bob = connect(&server, bcfg);
    wait_event(&bob, T, |e| {
        matches!(e, Event::ShareRescanned { files: 8, .. }).then_some(())
    });
    let alice = connect(&server, config(&server, "alice", tmp.path()));

    let dir = "@@bob\\Artist\\Album (2020)";
    let t = alice.browse_folder("bob", dir);
    let folders = wait_event(&alice, T, |e| match e {
        Event::FolderContents { user, token, folders, .. } if user == "bob" && *token == t => {
            Some(folders.clone())
        }
        Event::BrowseFailed { token, error, .. } if *token == t => panic!("{error}"),
        _ => None,
    });
    let f = folders.iter().find(|f| f.path == dir).expect("folder");
    let listing: Vec<FileEntry> = f
        .files
        .iter()
        .map(|x| FileEntry {
            path: f.file_path(x),
            ..x.clone()
        })
        .collect();
    assert_eq!(listing.len(), 8);
    let c = cover_choices(&listing, dir, &["Album (2020)"]);
    let names: Vec<&str> = c.candidates.iter().map(|x| x.file_name()).collect();
    assert_eq!(names, ["cover.jpg", "back.png"]);
    assert_eq!(c.hidden, 4, "exe in disguise x2, gif, empty");

    // The user picks back.png: only that one is requested.
    let pick = &c.candidates[1];
    assert!(is_cover_candidate(&pick.path, pick.size));
    let q = tmp.path().join("quarantine");
    let id = alice.download("bob", &pick.path, Some(pick.size), Some(q.clone()));
    wait_until(T, || {
        alice
            .downloads()
            .iter()
            .any(|d| d.id == id && d.state == DownloadState::Completed)
    });
    let asked: Vec<String> = alice.downloads().into_iter().map(|d| d.remote_path).collect();
    assert_eq!(asked, vec![pick.path.clone()]);
    let got: Vec<String> = fs::read_dir(&q)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(got, ["back.png"]);
}
