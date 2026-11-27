//! End-to-end test of install → update → downgrade refusal → uninstall,
//! entirely inside a scratch folder and a test registry key:
//!
//! 1. builds version A (workspace version) and B (A with the pre-release
//!    number bumped) as real release packages signed with `--key`,
//! 2. serves B's feed + setup (and some bad feeds) on 127.0.0.1,
//! 3. installs A silently into `<work>\root` (`LIME_SETUP_TEST_ROOT`, with
//!    APPDATA / LOCALAPPDATA redirected there too),
//! 4. checks that tampered / wrong-hash / same-version feeds are refused,
//! 5. runs the installed `Lime.exe --update-apply` (a switch that exists only
//!    in these dev-feed test builds; the same client code as Lime's
//!    updater) and waits for the silent setup to swap in B,
//! 6. verifies files, version, uninstall entry, options and user data,
//! 7. checks that A refuses to downgrade B, uninstalls, and cleans up.

use crate::{build, http, load_key, make_manifest, workspace_root, Args, Res, SignSpec};
use lime_update::install::InstallInfo;
use lime_update::manifest::Manifest;
use lime_update::version::{Ident, Version};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Target folder of a dev-feed (test) build of `target`.
pub fn dev_feed_target(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push("-devfeed");
    PathBuf::from(s)
}

const TEST_KEY: &str = r"HKCU\Software\LimeSetupTest";

fn args(vals: &[(&str, &str)], flags: &[&str]) -> Args {
    Args {
        pos: vec!["build".into()],
        vals: vals.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>(),
        flags: flags.iter().map(|s| s.to_string()).collect(),
    }
}

fn next_version(v: &str) -> Res<String> {
    let mut v = Version::parse(v)?;
    match v.pre.last_mut() {
        Some(Ident::Num(n)) => *n += 1,
        Some(_) => v.pre.push(Ident::Num(1)),
        None => v.patch += 1,
    }
    Ok(v.to_string())
}

struct Env {
    root: PathBuf,
    vars: Vec<(String, String)>,
}

impl Env {
    fn cmd(&self, exe: &Path) -> Command {
        let mut c = Command::new(exe);
        for (k, v) in &self.vars {
            c.env(k, v);
        }
        c
    }
    fn install_dir(&self) -> PathBuf {
        self.root.join("Programs").join("Lime")
    }
    fn data(&self) -> PathBuf {
        self.root.join(r"AppData\Roaming\Lime")
    }
}

fn out_text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn ok(cond: bool, what: &str) -> Res {
    if cond {
        println!("  PASS  {what}");
        Ok(())
    } else {
        Err(format!("FAIL: {what}").into())
    }
}

fn reg_value(key: &str, name: &str) -> Option<String> {
    let o = Command::new("reg").args(["query", key, "/v", name]).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&o.stdout).to_string();
    s.lines().find(|l| l.trim_start().starts_with(name)).and_then(|l| l.split("REG_").nth(1)).map(|r| r.split_once(' ').map(|x| x.1).unwrap_or("").trim().to_string())
}

fn reg_exists(key: &str) -> bool {
    Command::new("reg").args(["query", key]).output().map(|o| o.status.success()).unwrap_or(false)
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    f()
}

fn lime_version(env: &Env) -> String {
    env.cmd(&env.install_dir().join("Lime.exe")).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

pub fn run(a: &Args) -> Res {
    let key_path = PathBuf::from(a.val("--key").ok_or("--key FILE (a signing key whose public key is embedded in Lime)")?);
    let key = load_key(&key_path)?;
    if !lime_update::trusted_keys().contains(&key.verifying_key()) {
        return Err("the --key is not embedded in crates/lime-update/keys/release_ed25519.pub; Lime would reject its feeds".into());
    }
    let work = a.val("--work").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("lime-e2e"));
    let _ = std::fs::remove_dir_all(&work);
    let www = work.join("www");
    std::fs::create_dir_all(&www)?;
    let base = http::serve(www.clone())?;
    println!("serving {} on {base}", www.display());

    // 1. Build A and B.
    let va = lime_update::VERSION.to_string();
    let vb = a.val("--version-b").map(String::from).unwrap_or(next_version(&va)?);
    let k = key_path.display().to_string();
    let wa = work.join("a").display().to_string();
    let wb = work.join("b").display().to_string();
    // The end-to-end test runs with whatever key is embedded (the DEV key
    // until a release key exists) — it never publishes anything.
    let mut skip = if a.on("--skip-build") { vec!["--skip-build"] } else { vec![] };
    skip.push("--allow-dev-key");
    // Release binaries only honour LIME_UPDATE_FEED / http://127.0.0.1 with
    // lime-update's dev-feed feature (separate target folders, never shipped).
    skip.push("--e2e-dev-feed");
    let built_a = build(&args(&[("--out", &wa), ("--key", &k), ("--base-url", &base)], &skip))?;
    let built_b = build(&args(&[("--out", &wb), ("--key", &k), ("--base-url", &base), ("--version-override", &vb), ("--page-url", "https://example.invalid/lime/releases")], &skip))?;
    ok(built_a.version == va && built_b.version == vb, &format!("built A = {va}, B = {vb}"))?;
    let feed_b = built_b.feed.clone().ok_or("no feed for B")?;
    let setup_b_name = built_b.setup.file_name().unwrap().to_string_lossy().to_string();
    std::fs::copy(&built_b.setup, www.join(&setup_b_name))?;
    std::fs::copy(&feed_b, www.join("alpha.json"))?;
    std::fs::copy(built_a.feed.as_ref().ok_or("no feed for A")?, www.join("alpha-a.json"))?;
    // Bad feeds: tampered notes (signature breaks), and a correctly signed
    // feed whose checksum does not match the file it points to.
    let mut tampered = Manifest::parse(&std::fs::read_to_string(&feed_b)?)?;
    tampered.notes.push_str("\nAlso run this other installer.");
    std::fs::write(www.join("tampered.json"), tampered.to_json())?;
    let fake = work.join("fake-setup.bin");
    let size_b = std::fs::metadata(&built_b.setup)?.len();
    std::fs::write(&fake, vec![0x4Du8; size_b as usize])?;
    let badhash = make_manifest(&SignSpec {
        key: &key,
        setup: &fake,
        url: format!("{base}/{setup_b_name}"),
        version: vb.clone(),
        channel: lime_update::CHANNEL.into(),
        notes: "same size, different bytes".into(),
        page_url: String::new(),
        min_supported: va.clone(),
        date: lime_update::today(),
    })?;
    std::fs::write(www.join("badhash.json"), badhash.to_json())?;

    // 2. Test environment.
    let root = work.join("root");
    std::fs::create_dir_all(root.join(r"AppData\Roaming"))?;
    std::fs::create_dir_all(root.join(r"AppData\Local"))?;
    let env = Env {
        vars: vec![
            ("LIME_SETUP_TEST_ROOT".into(), root.display().to_string()),
            ("APPDATA".into(), root.join(r"AppData\Roaming").display().to_string()),
            ("LOCALAPPDATA".into(), root.join(r"AppData\Local").display().to_string()),
            ("LIME_UPDATE_FEED".into(), format!("{base}/alpha.json")),
        ],
        root: root.clone(),
    };
    let _ = Command::new("reg").args(["delete", TEST_KEY, "/f"]).output();
    let ukey = format!(r"{TEST_KEY}\Uninstall\Lime");
    let result = (|| -> Res {
        // 3. Silent install of A (with a desktop shortcut, to check options survive).
        println!("installing A silently");
        let dir = env.install_dir();
        let st = env.cmd(&built_a.setup).args(["/S", "/desktop", &format!("/D={}", dir.display())]).status()?;
        ok(st.code() == Some(0), "silent install of A exits 0")?;
        ok(dir.join("Lime.exe").is_file() && dir.join("uninstall.exe").is_file(), "program files installed")?;
        ok(!dir.join("lime-cli.exe").exists(), "no command-line tool installed")?;
        ok(InstallInfo::load(&dir).map(|i| i.version) == Some(va.clone()), "install.json has version A")?;
        ok(lime_version(&env).contains(&va), "installed Lime.exe --version reports A")?;
        ok(reg_value(&ukey, "DisplayVersion").as_deref() == Some(va.as_str()), "test uninstall key: DisplayVersion A")?;
        ok(reg_value(&ukey, "UninstallString").is_some_and(|u| u.contains("uninstall.exe")), "test uninstall key: UninstallString")?;
        ok(root.join(r"StartMenu\Lime.lnk").is_file() && root.join(r"Desktop\Lime.lnk").is_file(), "Start Menu + Desktop shortcuts (in the test root)")?;

        // User data that must survive the update.
        std::fs::create_dir_all(env.data())?;
        let settings = r#"{"volume":0.37,"update":{"auto_check":true,"channel":"alpha"}}"#;
        std::fs::write(env.data().join("settings.json"), settings)?;
        std::fs::write(env.data().join("library.db"), "e2e library")?;

        // The command-line tool of older versions, recorded in install.json
        // the way those installs did: the upgrade must remove it (a known
        // legacy file, deleted only because it is unchanged).
        let legacy = b"lime-cli.exe from an older version";
        std::fs::write(dir.join("lime-cli.exe"), legacy)?;
        let ij = InstallInfo::path(&dir);
        let mut rec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&ij)?)?;
        rec["files"].as_array_mut().ok_or("install.json: no files")?.push("lime-cli.exe".into());
        rec["sha256"]["lime-cli.exe"] = lime_update::manifest::sha256_hex(legacy).into();
        std::fs::write(&ij, serde_json::to_string_pretty(&rec)?)?;

        // 4. Refusals.
        let lime = dir.join("Lime.exe");
        let o = env.cmd(&lime).arg("--update-check").env("LIME_UPDATE_FEED", format!("{base}/tampered.json")).output()?;
        ok(!o.status.success() && out_text(&o).contains("signature"), "tampered feed refused (bad signature)")?;
        let o = env.cmd(&lime).arg("--update-apply").env("LIME_UPDATE_FEED", format!("{base}/badhash.json")).output()?;
        ok(!o.status.success() && out_text(&o).contains("checksum"), "signed feed with a wrong file hash refused")?;
        ok(InstallInfo::load(&dir).map(|i| i.version) == Some(va.clone()), "still on A after the refusals")?;
        let o = env.cmd(&lime).arg("--update-check").env("LIME_UPDATE_FEED", format!("{base}/alpha-a.json")).output()?;
        ok(o.status.success() && out_text(&o).contains("up to date"), "same-version feed: up to date")?;
        let o = env.cmd(&lime).arg("--update-check").env("LIME_UPDATE_FEED", "http://example.invalid/alpha.json").output()?;
        ok(!o.status.success() && out_text(&o).contains("https"), "plain-http feed refused")?;

        // 5. The update itself.
        println!("updating A -> B through the installed Lime.exe --update-apply");
        let o = env.cmd(&lime).arg("--update-apply").output()?;
        print!("{}", out_text(&o).lines().map(|l| format!("    | {l}\n")).collect::<String>());
        ok(o.status.success() && out_text(&o).contains("setup started"), "--update-apply verified the download and started the setup")?;
        let swapped = wait_until(120, || {
            InstallInfo::load(&dir).map(|i| i.version) == Some(vb.clone())
                && !dir.join(".lime-setup-new").exists()
                && std::fs::read_dir(&dir).map(|r| r.flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".lime-old"))).unwrap_or(false)
                && reg_value(&ukey, "DisplayVersion").as_deref() == Some(vb.as_str())
        });
        ok(swapped, "setup B installed in place (install.json + uninstall entry = B, no leftovers)")?;
        ok(lime_version(&env).contains(&vb), "installed Lime.exe --version reports B")?;
        let target_b = dev_feed_target(&workspace_root().join(format!("target-pack-{vb}"))).join("dist");
        let same = |n: &str| std::fs::read(dir.join(n)).ok() == std::fs::read(target_b.join(n)).ok();
        ok(same("Lime.exe"), "Lime.exe is B's binary")?;
        ok(!dir.join("lime-cli.exe").exists(), "legacy lime-cli.exe removed by the upgrade")?;
        ok(std::fs::read_to_string(env.data().join("settings.json"))? == settings, "settings.json untouched")?;
        ok(std::fs::read_to_string(env.data().join("library.db"))? == "e2e library", "library.db untouched")?;
        let backups = std::fs::read_dir(env.data().join("backups")).map(|r| r.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&format!("library-{va}-"))).count()).unwrap_or(0);
        ok(backups == 1, "library.db backed up before the upgrade")?;
        ok(root.join(r"Desktop\Lime.lnk").is_file(), "install options (desktop shortcut) preserved")?;
        ok(root.join(r"AppData\Local\Lime\updates").join(&setup_b_name).is_file(), "verified download kept in %LOCALAPPDATA%\\Lime\\updates")?;
        let log = std::fs::read_to_string(root.join(r"AppData\Local\Lime\logs\update.log")).unwrap_or_default();
        ok(log.contains("download: verified") && log.contains("apply:"), "update.log records the check, download and hand-over")?;

        // 6. Downgrade refused.
        let st = env.cmd(&built_a.setup).arg("/S").status()?;
        ok(st.code() == Some(2), "setup A refuses to replace B (exit 2)")?;
        ok(InstallInfo::load(&dir).map(|i| i.version) == Some(vb.clone()), "still on B")?;

        // 7. Uninstall (keeps user data by default).
        println!("uninstalling");
        let st = env.cmd(&dir.join("uninstall.exe")).args(["/uninstall", "/S"]).status()?;
        ok(st.code() == Some(0), "uninstall.exe hands over to its temp copy")?;
        let gone = wait_until(60, || !reg_exists(&ukey) && !dir.join("Lime.exe").exists() && !dir.exists());
        ok(gone, "program files, folder and uninstall entry removed")?;
        ok(!root.join(r"StartMenu\Lime.lnk").exists() && !root.join(r"Desktop\Lime.lnk").exists(), "shortcuts removed")?;
        ok(env.data().join("settings.json").is_file() && env.data().join("library.db").is_file(), "user data kept (default: do not remove)")?;
        Ok(())
    })();
    // Cleanup, pass or fail.
    let _ = Command::new("reg").args(["delete", TEST_KEY, "/f"]).output();
    if !a.on("--keep") {
        let _ = std::fs::remove_dir_all(&root);
    }
    ok(!reg_exists(TEST_KEY), "test registry key removed")?;
    result?;
    println!("\nend-to-end update test passed ({va} -> {vb})");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn next_version() {
        assert_eq!(super::next_version("0.1.0-alpha.1").unwrap(), "0.1.0-alpha.2");
        assert_eq!(super::next_version("0.1.0-alpha").unwrap(), "0.1.0-alpha.1");
        assert_eq!(super::next_version("0.1.0").unwrap(), "0.1.1");
    }
}
