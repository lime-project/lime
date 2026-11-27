use super::*;

fn junction(link: &Path, target: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn validate_rel_rules() {
    assert_eq!(validate_rel("Artist/Album/01 Song.mp3").unwrap(), vec!["Artist", "Album", "01 Song.mp3"]);
    for bad in [
        "",
        "/abs",
        "a//b",
        "a/",
        "../x",
        "a/../b",
        "./a",
        "C:/x",
        "C:\\x",
        "a\\b",
        "\\\\server\\share\\x",
        "a/b:stream",
        "a/b*",
        "a/b?",
        "a/\"b\"",
        "a/<b>",
        "a/b|c",
        "a/b\u{1}",
        "a/CON",
        "a/nul.txt",
        "com1.mp3",
        "LPT\u{b9}",
        "a/b.",
        "a/b ",
    ] {
        assert!(validate_rel(bad).is_err(), "{bad:?} accepted");
    }
    assert!(validate_rel(&"x".repeat(256)).is_err());
    assert!(validate_rel("CONSOLE/Concert.mp3").is_ok());
}

#[test]
fn check_refuses_outside_and_links() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    let outside = t.path().join("outside");
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("victim.txt"), b"precious").unwrap();
    let r = SafeRoot::open(&root).unwrap();
    assert!(r.check(&root.join("a").join("new.mp3")).is_ok());
    assert!(r.check(&outside.join("victim.txt")).is_err());
    assert!(r.check(&root.join("..").join("outside").join("victim.txt")).is_err());
    assert!(r.join_rel("../outside/victim.txt").is_err());
    assert!(r.remove_file(&outside.join("victim.txt")).is_err());
    if junction(&root.join("j"), &outside) {
        assert!(r.check(&root.join("j").join("victim.txt")).is_err());
        assert!(r.remove_file(&root.join("j").join("victim.txt")).is_err());
        assert!(r.remove_empty_dir(&root.join("j")).is_err());
        assert!(r.create_dir_all(&root.join("j").join("sub")).is_err());
        assert!(r.write_atomic(&root.join("j").join("victim.txt"), b"x").is_err());
        assert!(r.rename(&root.join("j").join("victim.txt"), &root.join("a").join("v.txt"), false).is_err());
        assert_eq!(std::fs::read(outside.join("victim.txt")).unwrap(), b"precious");
        assert!(!outside.join("sub").exists());
    }
}

#[test]
fn file_ops_inside_root() {
    let t = tempfile::tempdir().unwrap();
    let r = SafeRoot::open(t.path()).unwrap();
    let created = r.create_dir_all(&t.path().join("x").join("y")).unwrap();
    assert_eq!(created.len(), 2);
    let f = t.path().join("x").join("y").join("f.txt");
    r.write_atomic(&f, b"one").unwrap();
    r.write_atomic(&f, b"two").unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), b"two");
    let src = t.path().join("src.bin");
    std::fs::write(&src, vec![7u8; 3000]).unwrap();
    let dst = t.path().join("x").join("copy.bin");
    let mut n = 0;
    assert!(r.copy_into(&src, &dst, &mut |b| n += b, None).unwrap());
    assert_eq!(n, 3000);
    assert!(r.create_new(&dst).is_err());
    let moved = t.path().join("x").join("moved.bin");
    r.rename(&dst, &moved, false).unwrap();
    assert!(r.rename(&moved, &f, false).is_err());
    assert!(r.remove_empty_dir(&t.path().join("x")).is_err(), "not empty");
    r.remove_file(&moved).unwrap();
    r.remove_file(&f).unwrap();
    assert!(r.remove_file(&t.path().join("x").join("y")).is_err(), "a folder is not a file");
    r.remove_empty_dir(&t.path().join("x").join("y")).unwrap();
    r.remove_empty_dir(&t.path().join("x")).unwrap();
    assert!(r.remove_empty_dir(t.path()).is_err());
    // No temp files left behind.
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
    assert_eq!(target_id(t.path()).unwrap(), target_id(&t.path().join(".")).unwrap());
}
