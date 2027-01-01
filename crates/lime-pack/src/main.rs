//! lime-pack — Lime's release tool (an `xtask`; nothing third-party needed).
//!
//! ```text
//! cargo run -p lime-pack --release -- build [--key FILE] [--base-url URL] [--page-url URL] [--notes FILE]
//!                                         [--min-supported V] [--out DIR] [--target-dir DIR]
//!                                         [--version-override V] [--skip-build] [--allow-dev-key]
//! cargo run -p lime-pack -- keygen [--out FILE] [--force] [--install-pub] [--dev] [--plaintext]
//! cargo run -p lime-pack -- export-key --key FILE --out FILE     (plaintext copy for an offline backup)
//! cargo run -p lime-pack -- pubkey --key FILE
//! cargo run -p lime-pack -- sign --key FILE --setup FILE --url URL [--version V] [--channel C]
//!                                [--notes FILE] [--page-url URL] [--min-supported V] [--date D] [--out FILE]
//! cargo run -p lime-pack -- verify --manifest FILE [--setup FILE]
//! cargo run -p lime-pack --release -- e2e --key FILE [--work DIR] [--keep]
//! ```
//!
//! `build` compiles Lime.exe and the setup stub in release
//! mode, assembles the payload, and writes to `dist/<version>/`:
//! `LimeSetup-<v>.exe`, `Lime-<v>-portable.zip`, `SHA256SUMS.txt` and, with
//! `--key`, the signed feed `alpha.json` (named after the channel). It
//! refuses to package while Lime embeds the DEV update key unless
//! `--allow-dev-key` is given (local test builds only). See RELEASING.md.
//!
//! Private keys are written create-new with an owner-only DACL and, unless
//! `--plaintext`, DPAPI-encrypted for the current Windows user. On macOS and
//! Linux (releasing from a Mac, see RELEASING-FROM-MAC.md) only plaintext key
//! files exist: they are created with mode 0600, and `sign`, `verify`,
//! `pubkey` and `export-key` work; `build` and `e2e` need Windows.
#![deny(unsafe_code)]

mod e2e;
mod http;
mod pecheck;
#[cfg(windows)]
mod winsec;

use ed25519_dalek::SigningKey;
use lime_update::manifest::{self, Manifest, SetupFile};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Trailer magic at the very end of LimeSetup.exe (see lime-setup `payload`).
pub const PAYLOAD_MAGIC: &[u8; 8] = b"LIMEPAY1";

pub struct Args {
    pub pos: Vec<String>,
    pub vals: HashMap<String, String>,
    pub flags: Vec<String>,
}

const VALUE_FLAGS: &[&str] = &[
    "--key", "--out", "--base-url", "--page-url", "--notes", "--min-supported", "--target-dir", "--version-override", "--setup", "--url",
    "--version", "--channel", "--date", "--manifest", "--work", "--version-b",
];

impl Args {
    fn parse() -> Res<Args> {
        let mut a = Args { pos: Vec::new(), vals: HashMap::new(), flags: Vec::new() };
        let mut it = std::env::args().skip(1);
        while let Some(s) = it.next() {
            if VALUE_FLAGS.contains(&s.as_str()) {
                let v = it.next().ok_or_else(|| format!("{s} needs a value"))?;
                a.vals.insert(s, v);
            } else if s.starts_with("--") {
                a.flags.push(s);
            } else {
                a.pos.push(s);
            }
        }
        Ok(a)
    }
    pub fn val(&self, k: &str) -> Option<&str> {
        self.vals.get(k).map(String::as_str)
    }
    pub fn on(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
}

pub fn workspace_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    p.canonicalize().map(strip_verbatim).unwrap_or(p)
}

/// `\\?\C:\x` → `C:\x` (cargo and the shell dislike verbatim paths).
pub fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.display().to_string();
    match s.strip_prefix(r"\\?\") {
        Some(r) if !r.starts_with("UNC") => PathBuf::from(r),
        _ => p,
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("lime-pack: error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Res {
    let a = Args::parse()?;
    let cmd = a.pos.first().map(String::as_str).unwrap_or("build");
    if !cfg!(windows) && matches!(cmd, "build" | "e2e") {
        return Err(format!(
            "`{cmd}` builds and runs the Windows binaries, so it needs Windows. From macOS or Linux, build with the \
\"Release (Windows build)\" GitHub Actions workflow and sign here with `sign` / `verify` (see RELEASING-FROM-MAC.md)."
        )
        .into());
    }
    match cmd {
        "build" => build(&a).map(|_| ()),
        "keygen" => keygen(&a),
        "pubkey" => {
            let k = load_key(Path::new(a.val("--key").ok_or("--key FILE")?))?;
            println!("{}", manifest::encode_key(&k.verifying_key()));
            println!("key id: {}", manifest::key_id(&k.verifying_key()));
            Ok(())
        }
        "export-key" => export_key(&a),
        "sign" => sign_cmd(&a),
        "verify" => verify_cmd(&a),
        "e2e" => e2e::run(&a),
        other => Err(format!("unknown command {other:?} (build | keygen | export-key | pubkey | sign | verify | e2e)").into()),
    }
}

// ---------------------------------------------------------------- keys ---

fn default_key_path() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".lime-signing").join("lime_ed25519.key")
}

/// `p` made absolute with every existing part resolved (junctions,
/// symlinks, 8.3 names, case): the nearest existing ancestor is
/// canonicalized and the not-yet-existing rest appended. A `..` in the rest
/// is refused rather than guessed at.
fn resolve(p: &Path) -> Res<PathBuf> {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir()?.join(p) };
    let mut existing = abs.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        let name = existing.file_name().ok_or_else(|| format!("{}: cannot resolve", p.display()))?;
        if name == ".." {
            return Err(format!("{}: '..' in a path that does not exist yet", p.display()).into());
        }
        rest.push(name.to_os_string());
        existing = existing.parent().ok_or_else(|| format!("{}: cannot resolve", p.display()))?;
    }
}

/// Is `p` inside the folder `dir` once both are fully resolved?
fn inside(p: &Path, dir: &Path) -> Res<bool> {
    // Case-insensitive everywhere: on a case-sensitive file system this can
    // only refuse more, never less.
    let sep = std::path::MAIN_SEPARATOR;
    let n = |p: PathBuf| p.display().to_string().to_lowercase().trim_end_matches(sep).to_string() + &sep.to_string();
    Ok(n(resolve(p)?).starts_with(&n(resolve(dir)?)))
}

/// Write a secret file: never inside the source tree, created new (an
/// existing file is replaced only with `force`) and owner-only before any
/// secret byte is written.
fn write_secret(out: &Path, text: &str, force: bool) -> Res {
    if inside(out, &workspace_root())? {
        return Err(format!("refusing to write a private key inside the source tree ({}); pick a path outside it", out.display()).into());
    }
    if let Ok(m) = std::fs::symlink_metadata(out) {
        if !force {
            return Err(format!("{} already exists (use --force to replace it; the old key can then no longer sign updates)", out.display()).into());
        }
        if !m.is_file() {
            return Err(format!("{} is not a plain file", out.display()).into());
        }
        std::fs::remove_file(out)?;
    }
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = open_secret(out)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// Create `out` new with an owner-only DACL.
#[cfg(windows)]
fn open_secret(out: &Path) -> Res<std::fs::File> {
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    winsec::owner_only(out).map_err(|e| format!("{}: restricting access: {e}", out.display()))?;
    Ok(f)
}

/// Create `out` new with mode 0600 (owner read/write only).
#[cfg(unix)]
fn open_secret(out: &Path) -> Res<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out)?;
    // The umask can only remove bits; set it explicitly anyway.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

const DPAPI_PREFIX: &str = "dpapi:";

#[cfg(windows)]
fn dpapi_protect(data: &[u8]) -> Res<Vec<u8>> {
    Ok(winsec::protect(data)?)
}

#[cfg(not(windows))]
fn dpapi_protect(_: &[u8]) -> Res<Vec<u8>> {
    Err("DPAPI-encrypted key files exist only on Windows; on this system pass --plaintext and keep the file in an encrypted place".into())
}

#[cfg(windows)]
fn dpapi_unprotect(p: &Path, blob: &[u8]) -> Res<Vec<u8>> {
    winsec::unprotect(blob).map_err(|e| format!("{}: cannot decrypt (DPAPI: {e}); a DPAPI key only works for the Windows account that created it", p.display()).into())
}

#[cfg(not(windows))]
fn dpapi_unprotect(p: &Path, _: &[u8]) -> Res<Vec<u8>> {
    Err(format!(
        "{}: this key file is DPAPI-encrypted and only the Windows account that created it can open it. \
Use the plaintext backup (`lime-pack export-key --key FILE --out PLAINTEXT_FILE` on that PC) instead.",
        p.display()
    )
    .into())
}

fn key_file_text(key: &SigningKey, kind: &str, plaintext: bool) -> Res<String> {
    let pubkey = manifest::encode_key(&key.verifying_key());
    let id = manifest::key_id(&key.verifying_key());
    let secret = manifest::encode_signing_key(key);
    let (note, body) = if plaintext {
        ("# PLAINTEXT: store offline (e.g. an encrypted USB stick), never on a shared or synced drive.\n".to_string(), secret)
    } else {
        let blob = dpapi_protect(secret.as_bytes())?;
        (
            "# DPAPI-encrypted: only this Windows account on this PC can use it. Make an offline backup with\n#   lime-pack export-key --key THIS_FILE --out BACKUP_FILE\n".to_string(),
            format!("{DPAPI_PREFIX}{}", blob.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        )
    };
    Ok(format!("# Lime update-signing PRIVATE key ({kind}). Keep secret, keep a backup, never commit.\n{note}# public key: {pubkey}\n# key id: {id}\n{body}\n"))
}

fn keygen(a: &Args) -> Res {
    let out = a.val("--out").map(PathBuf::from).unwrap_or_else(default_key_path);
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| format!("random: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    let pubkey = manifest::encode_key(&key.verifying_key());
    let id = manifest::key_id(&key.verifying_key());
    let text = key_file_text(&key, if a.on("--dev") { "DEV/TEST ONLY" } else { "release" }, a.on("--plaintext"))?;
    write_secret(&out, &text, a.on("--force"))?;
    println!("private key written to {}{}", out.display(), if a.on("--plaintext") { " (plaintext)" } else { " (DPAPI-encrypted for this Windows user)" });
    println!("public key (base64): {pubkey}");
    println!("key id: {id}");
    if a.on("--install-pub") {
        let f = workspace_root().join("crates/lime-update/keys/release_ed25519.pub");
        let header = if a.on("--dev") {
            "# DEV KEY: development/test signing key. Replace before a public release:\n#   cargo run -p lime-pack -- keygen --install-pub\n"
        } else {
            "# Lime release signing key(s): one base64 Ed25519 public key per line.\n# Generated with `lime-pack keygen`; the private key stays with the release manager.\n"
        };
        std::fs::write(&f, format!("{header}# key id: {id}\n{pubkey}\n"))?;
        println!("embedded public key updated: {}", f.display());
    } else {
        println!("embed it: put the public key line into crates/lime-update/keys/release_ed25519.pub (or rerun with --install-pub)");
    }
    Ok(())
}

/// Plaintext copy of a (DPAPI-protected) key for an offline backup.
fn export_key(a: &Args) -> Res {
    let key = load_key(Path::new(a.val("--key").ok_or("--key FILE")?))?;
    let out = PathBuf::from(a.val("--out").ok_or("--out FILE")?);
    write_secret(&out, &key_file_text(&key, "backup", true)?, a.on("--force"))?;
    println!("plaintext backup written to {}; keep it offline", out.display());
    Ok(())
}

pub fn load_key(p: &Path) -> Res<SigningKey> {
    let t = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let line = t.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    let plain = match line.strip_prefix(DPAPI_PREFIX) {
        Some(h) => {
            let blob = (0..h.len() / 2).map(|i| u8::from_str_radix(h.get(2 * i..2 * i + 2).unwrap_or("zz"), 16)).collect::<Result<Vec<u8>, _>>().map_err(|_| format!("{}: damaged key file", p.display()))?;
            let b = dpapi_unprotect(p, &blob)?;
            String::from_utf8(b).map_err(|_| format!("{}: damaged key file", p.display()))?
        }
        None => t,
    };
    manifest::decode_signing_key(&plain).ok_or_else(|| format!("{}: not a Lime signing key", p.display()).into())
}

// ---------------------------------------------------------------- sign ---

pub fn sha256_file(p: &Path) -> Res<(u64, String)> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok((b.len() as u64, manifest::sha256_hex(&b)))
}

pub struct SignSpec<'a> {
    pub key: &'a SigningKey,
    pub setup: &'a Path,
    pub url: String,
    pub version: String,
    pub channel: String,
    pub notes: String,
    pub page_url: String,
    pub min_supported: String,
    pub date: String,
}

pub fn make_manifest(s: &SignSpec) -> Res<Manifest> {
    let (size, sha256) = sha256_file(s.setup)?;
    let mut m = Manifest {
        format: manifest::FORMAT,
        product: manifest::PRODUCT.into(),
        channel: s.channel.clone(),
        version: s.version.clone(),
        release_date: s.date.clone(),
        min_supported_version: s.min_supported.clone(),
        notes: s.notes.clone(),
        page_url: s.page_url.clone(),
        setup: SetupFile { url: s.url.clone(), size, sha256 },
        // Signed: clients refuse the feed after this (anti-freeze).
        expires: lime_update::unix_now() + manifest::DEFAULT_VALIDITY,
        key_id: String::new(),
        signature: String::new(),
    };
    m.sign(s.key)?;
    Ok(m)
}

fn default_notes(v: &str) -> String {
    format!("Lime {v}\n\nAn alpha build: new features may be unfinished. Lime backs up your library database automatically before upgrading it.")
}

fn sign_cmd(a: &Args) -> Res {
    let key = load_key(Path::new(a.val("--key").ok_or("--key FILE")?))?;
    let setup = PathBuf::from(a.val("--setup").ok_or("--setup FILE")?);
    let version = a.val("--version").map(String::from).unwrap_or_else(|| lime_update::VERSION.to_string());
    let notes = match a.val("--notes") {
        Some(f) => std::fs::read_to_string(f)?,
        None => default_notes(&version),
    };
    let m = make_manifest(&SignSpec {
        key: &key,
        setup: &setup,
        url: a.val("--url").ok_or("--url URL (where LimeSetup will be downloaded from)")?.to_string(),
        channel: a.val("--channel").unwrap_or(lime_update::CHANNEL).to_string(),
        notes,
        page_url: a.val("--page-url").unwrap_or("").to_string(),
        min_supported: a.val("--min-supported").map(String::from).unwrap_or_else(|| lime_update::VERSION.to_string()),
        date: a.val("--date").map(String::from).unwrap_or_else(lime_update::today),
        version,
    })?;
    let out = a.val("--out").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("{}.json", m.channel)));
    std::fs::write(&out, m.to_json())?;
    println!("signed manifest written to {} (key id {})", out.display(), m.key_id);
    Ok(())
}

fn verify_cmd(a: &Args) -> Res {
    let p = a.val("--manifest").ok_or("--manifest FILE")?;
    let m = Manifest::parse(&std::fs::read_to_string(p)?)?;
    m.verify(&lime_update::trusted_keys())?;
    println!("signature OK (key id {}), version {}, channel {}", m.key_id, m.version, m.channel);
    if let Some(s) = a.val("--setup") {
        let (n, h) = sha256_file(Path::new(s))?;
        if n != m.setup.size || h != m.setup.sha256 {
            return Err(format!("{s} does not match the manifest (size {n} vs {}, sha256 {h} vs {})", m.setup.size, m.setup.sha256).into());
        }
        println!("{s}: size and SHA-256 match");
    }
    Ok(())
}

// --------------------------------------------------------------- build ---

pub struct Built {
    pub version: String,
    pub out: PathBuf,
    pub setup: PathBuf,
    pub portable: PathBuf,
    pub feed: Option<PathBuf>,
}

/// `--config` value adding `--remap-path-prefix` for the cargo home and the
/// workspace root (audit F11: no build-machine paths in released binaries).
/// Merged with the rustflags of .cargo/config.toml (cargo joins arrays).
fn remap_config(root: &Path) -> Option<String> {
    let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".cargo")))?;
    let mut flags = Vec::new();
    for (from, to) in [(cargo_home, "/cargo"), (root.to_path_buf(), "/lime")] {
        let from = from.canonicalize().map(strip_verbatim).unwrap_or(from).display().to_string();
        // TOML literal strings cannot hold a single quote.
        if from.contains('\'') {
            return None;
        }
        flags.push(format!("'--remap-path-prefix={from}={to}'"));
    }
    Some(format!("target.x86_64-pc-windows-msvc.rustflags=[{}]", flags.join(", ")))
}

/// Compile the release binaries (with an optional version override).
/// `dev_feed`: build the `dev-feed` features (LIME_UPDATE_FEED and
/// http://localhost honoured, Lime.exe's hidden `--update-check` /
/// `--update-apply` switches) — for the e2e test only, never for shipping.
pub fn cargo_build(target_dir: &Path, version_override: Option<&str>, dev_feed: bool) -> Res {
    let root = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // The license notices (Lime's build script, and THIRD-PARTY-NOTICES.txt
    // here) come from `cargo metadata --offline`, which needs every package
    // of the workspace on disk, not only the ones this build compiles.
    // Without this they silently came out empty.
    if !Command::new(&cargo).current_dir(&root).args(["fetch", "--locked"]).status()?.success() {
        return Err("cargo fetch --locked failed".into());
    }
    let mut c = Command::new(cargo);
    c.current_dir(&root).args(["build", "--profile", "dist", "-p", "lime", "-p", "lime-setup"]);
    if dev_feed {
        c.args(["--features", "lime/dev-feed,lime-update/dev-feed"]);
    }
    match remap_config(&root) {
        Some(cfg) => c.arg("--config").arg(cfg),
        None => return Err("cannot express the path remapping for this cargo home / workspace path".into()),
    };
    c.env("CARGO_TARGET_DIR", target_dir).env("LIME_BUILD_DATE", lime_update::today());
    match version_override {
        Some(v) => c.env("LIME_VERSION_OVERRIDE", v),
        None => c.env_remove("LIME_VERSION_OVERRIDE"),
    };
    println!("building release binaries into {}{}", target_dir.display(), version_override.map(|v| format!(" (version {v})")).unwrap_or_default());
    let st = c.status()?;
    if !st.success() {
        return Err("cargo build failed".into());
    }
    Ok(())
}

/// Ask the built Lime.exe for its version (the single source of truth).
fn built_version(bin: &Path) -> Res<String> {
    let o = Command::new(bin.join("Lime.exe")).arg("--version").output()?;
    let s = String::from_utf8_lossy(&o.stdout);
    // "Lime 0.1.0-alpha.1 (2026-11-25)"
    let v = s.split_whitespace().nth(1).ok_or_else(|| format!("unexpected --version output {s:?}"))?;
    lime_update::version::Version::parse(v)?;
    Ok(v.to_string())
}

fn license_text(root: &Path) -> String {
    lime_update::notices::license_text(root, lime_update::VERSION)
}

/// Crate name / version / license / repository of everything we link
/// (same generator Lime's build script embeds for its Licenses viewer).
fn third_party_notices(root: &Path) -> Res<String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let text = lime_update::notices::third_party_notices_full(root, &cargo);
    check_notices(&text)?;
    Ok(text)
}

/// Shipping Lime without its components' license notices breaks their
/// licenses. The generator returns just its header when `cargo metadata
/// --offline` fails (a package of the workspace was never downloaded), so
/// an empty or near-empty list is an error here, never a result.
fn check_notices(text: &str) -> Res {
    let listed = lime_update::notices::parse(text).len();
    if listed < 50 || !text.contains(lime_update::notices::TEXTS_MARKER) {
        return Err(format!(
            "THIRD-PARTY-NOTICES.txt lists only {listed} components: `cargo metadata --offline` could not read the workspace. \
Run `cargo fetch --locked`, rebuild, and package again."
        )
        .into());
    }
    Ok(())
}

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Files of the payload: (name in the install folder, bytes).
fn payload_files(bin: &Path, root: &Path) -> Res<Vec<(String, Vec<u8>)>> {
    let mut v = Vec::new();
    v.push(("Lime.exe".into(), std::fs::read(bin.join("Lime.exe")).map_err(|e| format!("Lime.exe: {e}"))?));
    v.push(("LICENSE.txt".into(), crlf(&license_text(root)).into_bytes()));
    v.push(("THIRD-PARTY-NOTICES.txt".into(), third_party_notices(root)?.into_bytes()));
    Ok(v)
}

fn write_zip(path: &Path, prefix: &str, files: &[(String, Vec<u8>)]) -> Res {
    let f = std::fs::File::create(path)?;
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).compression_level(Some(9));
    for (name, data) in files {
        z.start_file(format!("{prefix}{name}"), opts)?;
        z.write_all(data)?;
    }
    z.finish()?;
    Ok(())
}

/// LimeSetup.exe = setup stub ‖ payload zip ‖ trailer
/// (SHA-256 of the payload, payload length u64 LE, magic).
pub fn assemble_setup(stub: &Path, payload_zip: &Path, out: &Path) -> Res {
    let mut exe = std::fs::read(stub)?;
    let payload = std::fs::read(payload_zip)?;
    let digest = Sha256::digest(&payload);
    exe.extend_from_slice(&payload);
    exe.extend_from_slice(&digest);
    exe.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    exe.extend_from_slice(PAYLOAD_MAGIC);
    std::fs::write(out, exe)?;
    Ok(())
}

pub fn build(a: &Args) -> Res<Built> {
    if lime_update::is_dev_key() && !a.on("--allow-dev-key") {
        return Err("Lime embeds the DEV update key (crates/lime-update/keys/release_ed25519.pub). Generate the release key first \
(lime-pack keygen --install-pub, see RELEASING.md), or pass --allow-dev-key for a local test build."
            .into());
    }
    if lime_update::links::is_placeholder() && !a.on("--allow-dev-key") {
        return Err("The project addresses are still the OWNER/REPO placeholders ([workspace.package] repository / homepage in \
the root Cargo.toml: update feed, release links, User-Agent contact). Set them first (see RELEASING.md), or pass \
--allow-dev-key for a local test build."
            .into());
    }
    let root = workspace_root();
    let override_v = a.val("--version-override");
    // Internal (e2e): test-feed builds live in their own target folders so
    // a later `build --skip-build` can never package one.
    let dev_feed = a.on("--e2e-dev-feed");
    let target = a.val("--target-dir").map(PathBuf::from).unwrap_or_else(|| match override_v {
        Some(v) => root.join(format!("target-pack-{v}")),
        None => std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).filter(|_| a.on("--use-env-target")).unwrap_or_else(|| root.join("target-pack")),
    });
    let target = if dev_feed { e2e::dev_feed_target(&target) } else { target };
    if !a.on("--skip-build") {
        cargo_build(&target, override_v, dev_feed)?;
    }
    let bin = target.join("dist");
    // DLL-planting hardening is a release requirement, not a hope.
    for exe in ["Lime.exe", "lime-setup.exe"] {
        let bytes = std::fs::read(bin.join(exe)).map_err(|e| format!("{exe}: {e}"))?;
        let p = pecheck::problems(&bytes);
        if !p.is_empty() {
            return Err(format!("{exe}: {}", p.join("; ")).into());
        }
        if let Some(i) = pecheck::parse(&bytes) {
            println!("{exe}: hardened (delay-loads {})", i.delay.join(", "));
        }
    }
    let version = built_version(&bin)?;
    if let Some(v) = override_v {
        if v != version {
            return Err(format!("built version {version} but asked for {v}").into());
        }
    }
    let out = a.val("--out").map(PathBuf::from).unwrap_or_else(|| root.join("dist").join(&version));
    std::fs::create_dir_all(&out)?;
    println!("packaging Lime {version} into {}", out.display());

    let files = payload_files(&bin, &root)?;
    // Payload manifest: what the installer will lay down.
    let list: Vec<serde_json::Value> = files.iter().map(|(n, d)| serde_json::json!({"path": n, "size": d.len(), "sha256": manifest::sha256_hex(d)})).collect();
    let pj = serde_json::json!({"product": "Lime", "version": version, "channel": lime_update::CHANNEL, "build_date": lime_update::today(), "files": list});
    let mut payload = files.clone();
    payload.push(("payload.json".into(), serde_json::to_vec_pretty(&pj)?));
    let payload_zip = target.join(format!("payload-{version}.zip"));
    write_zip(&payload_zip, "", &payload)?;

    let setup = out.join(format!("LimeSetup-{version}.exe"));
    assemble_setup(&bin.join("lime-setup.exe"), &payload_zip, &setup)?;
    let portable = out.join(format!("Lime-{version}-portable.zip"));
    write_zip(&portable, &format!("Lime-{version}/"), &files)?;

    let mut sums = String::new();
    for p in [&setup, &portable] {
        let (_, h) = sha256_file(p)?;
        sums.push_str(&format!("{h}  {}\n", p.file_name().unwrap().to_string_lossy()));
    }

    let mut feed = None;
    if let Some(k) = a.val("--key") {
        let key = load_key(Path::new(k))?;
        let base = a.val("--base-url").map(String::from).unwrap_or_else(|| lime_update::links::release_download_base(&version));
        let base = base.trim_end_matches('/').to_string();
        let notes = match a.val("--notes") {
            Some(f) => std::fs::read_to_string(f)?,
            None => default_notes(&version),
        };
        let m = make_manifest(&SignSpec {
            key: &key,
            setup: &setup,
            url: format!("{base}/{}", setup.file_name().unwrap().to_string_lossy()),
            version: version.clone(),
            channel: lime_update::CHANNEL.into(),
            notes,
            page_url: a.val("--page-url").map(String::from).unwrap_or_else(|| lime_update::links::release_page(&version)),
            min_supported: a.val("--min-supported").unwrap_or("0.1.0-alpha.1").to_string(),
            date: lime_update::today(),
        })?;
        let embedded = lime_update::trusted_keys();
        if !embedded.iter().any(|k| *k == key.verifying_key()) {
            println!("WARNING: the signing key is not in crates/lime-update/keys/release_ed25519.pub, so Lime will reject this feed");
        }
        let f = out.join(format!("{}.json", m.channel));
        std::fs::write(&f, m.to_json())?;
        sums.push_str(&format!("{}  {}\n", sha256_file(&f)?.1, f.file_name().unwrap().to_string_lossy()));
        feed = Some(f);
    } else {
        println!("no --key: skipping the signed feed");
    }
    std::fs::write(out.join("SHA256SUMS.txt"), &sums)?;
    if lime_update::is_dev_key() {
        println!("WARNING: --allow-dev-key: Lime embeds the DEV update key, NOT for publishing (lime-pack keygen --install-pub first).");
    }
    println!("\n{}", sums.trim_end());
    Ok(Built { version, out, setup, portable, feed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-pack-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Audit F7: the in-tree guard sees through junctions, `..` and case.
    #[cfg(windows)]
    #[test]
    fn keys_are_never_written_into_the_source_tree() {
        let root = workspace_root();
        let d = scratch("tree");
        let link = d.join("innocent");
        let st = Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(&link).arg(&root).output().unwrap();
        assert!(st.status.success());
        let text = "# test\nAAAA\n";
        for p in [
            link.join("crates").join("new-dir").join("k.key"),
            link.join("k.key"),
            root.join("crates").join("..").join("k.key"),
            PathBuf::from(root.display().to_string().to_uppercase()).join("k.key"),
        ] {
            let r = write_secret(&p, text, true);
            assert!(r.is_err(), "{} accepted", p.display());
        }
        assert!(!root.join("k.key").exists() && !root.join("crates").join("new-dir").exists());
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn keys_are_owner_only_create_new_and_dpapi_wrapped() {
        let d = scratch("key");
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let p = d.join("k.key");
        write_secret(&p, &key_file_text(&key, "test", false).unwrap(), false).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains(&manifest::encode_signing_key(&key)), "secret not stored in plaintext");
        assert_eq!(load_key(&p).unwrap().to_bytes(), key.to_bytes(), "DPAPI round trip");
        let dacl = winsec::dacl(&p).unwrap();
        // Protected ("P"), exactly one ACE: the current user.
        // SDDL shows well-known accounts by alias: the built-in Administrator
        // (RID 500, as on CI runners) reads back as "LA".
        let sid = winsec::user_sid().unwrap();
        let me = if sid.starts_with("S-1-5-21-") && sid.ends_with("-500") { "LA".to_string() } else { sid };
        assert!(dacl.starts_with("D:P") && dacl.matches('(').count() == 1 && dacl.ends_with(&format!("(A;;FA;;;{me})")), "{dacl}");
        // create-new: no silent overwrite.
        assert!(write_secret(&p, "x", false).is_err());
        // Plaintext export still loads.
        let b = d.join("backup.key");
        write_secret(&b, &key_file_text(&key, "backup", true).unwrap(), false).unwrap();
        assert_eq!(load_key(&b).unwrap().to_bytes(), key.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The Mac release path: a plaintext key file (as `export-key` or
    /// `keygen --plaintext` write it, or just the secret line) loads on
    /// every OS and signs a feed that verifies.
    #[test]
    fn plaintext_key_file_loads_and_signs() {
        let d = scratch("plain");
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let p = d.join("plain.key");
        write_secret(&p, &key_file_text(&key, "backup", true).unwrap(), false).unwrap();
        assert_eq!(load_key(&p).unwrap().to_bytes(), key.to_bytes());
        // create-new: no silent overwrite.
        assert!(write_secret(&p, "x", false).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Only the secret line, with CRLFs and blank lines around it.
        let bare = d.join("bare.key");
        std::fs::write(&bare, format!("\r\n{}\r\n\r\n", manifest::encode_signing_key(&key))).unwrap();
        assert_eq!(load_key(&bare).unwrap().to_bytes(), key.to_bytes());
        let bad = d.join("bad.key");
        std::fs::write(&bad, "# nothing here\nnot-a-key\n").unwrap();
        assert!(load_key(&bad).unwrap_err().to_string().contains("not a Lime signing key"));
        // The key signs a feed for a setup file, and the feed verifies.
        let setup = d.join("LimeSetup-test.exe");
        std::fs::write(&setup, b"MZ not really a setup").unwrap();
        let m = make_manifest(&SignSpec {
            key: &key,
            setup: &setup,
            url: "https://github.com/lime-project/lime/releases/download/v0.1.0-alpha.9/LimeSetup-test.exe".into(),
            version: "0.1.0-alpha.9".into(),
            channel: lime_update::CHANNEL.into(),
            notes: "notes".into(),
            page_url: String::new(),
            min_supported: "0.1.0-alpha.1".into(),
            date: "2026-11-28".into(),
        })
        .unwrap();
        assert_eq!(m.setup.sha256, sha256_file(&setup).unwrap().1);
        Manifest::parse(&m.to_json()).unwrap().verify(&[key.verifying_key()]).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Off Windows a DPAPI key file gets a clear error, not "not a key".
    #[cfg(not(windows))]
    #[test]
    fn dpapi_key_file_is_refused_clearly_off_windows() {
        let d = scratch("dpapi");
        let p = d.join("dpapi.key");
        std::fs::write(&p, "# Lime update-signing PRIVATE key (release).\ndpapi:01000000d08c9ddf\n").unwrap();
        let e = load_key(&p).unwrap_err().to_string();
        assert!(e.contains("DPAPI") && e.contains("export-key"), "{e}");
        assert!(key_file_text(&SigningKey::from_bytes(&[1u8; 32]), "x", false).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The notices generator returns only its header when `cargo metadata
    /// --offline` fails; that must stop the packaging, not ship.
    #[test]
    fn empty_notices_are_refused() {
        let e = check_notices(lime_update::notices::HEADER).unwrap_err().to_string();
        assert!(e.contains("lists only 0 components") && e.contains("cargo fetch --locked"), "{e}");
        // The real tree (when cargo can read it offline) passes.
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let real = lime_update::notices::third_party_notices_full(&workspace_root(), &cargo);
        if real.len() > lime_update::notices::HEADER.len() {
            check_notices(&real).unwrap();
        }
    }

    #[test]
    fn dev_key_needs_explicit_opt_in() {
        if !lime_update::is_dev_key() {
            return;
        }
        let a = Args { pos: vec!["build".into()], vals: HashMap::new(), flags: vec!["--skip-build".into()] };
        let e = build(&a).err().unwrap().to_string();
        assert!(e.contains("DEV update key") && e.contains("--allow-dev-key"), "{e}");
    }
}
