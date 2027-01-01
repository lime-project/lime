//! LICENSE and THIRD-PARTY-NOTICES text: one generator shared by the
//! packager (`lime-pack` ships both files next to Lime.exe) and Lime's own
//! build script (`crates/lime/build.rs` includes this file and embeds the
//! same text for the About box's Licenses viewer), so the two never drift.
//!
//! Dependency-light on purpose (std + serde_json) because a build script
//! pulls it in with `#[path]`.

use std::path::Path;
use std::process::Command;

/// Target the Windows package's notices are generated for.
pub const TARGET: &str = "x86_64-pc-windows-msvc";

/// Targets the cross-platform app ships for (notices are checked for each).
pub const TARGETS: [&str; 5] = [TARGET, "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];

/// Header line of [`third_party_notices`].
pub const HEADER: &str = "Lime includes the following open-source components (Rust crates).\r\nEach is used under the license shown. The full license texts and notices follow this list in THIRD-PARTY-NOTICES.txt.\r\n\r\n";

/// First line of the full-text part of THIRD-PARTY-NOTICES.txt
/// ([`third_party_notices_full`]); [`parse`] stops there.
pub const TEXTS_MARKER: &str = "==================== FULL LICENSE TEXTS AND NOTICES ====================";

/// Trademark and non-affiliation notice (LICENSE.txt, README, About box,
/// website legal page say the same).
pub const TRADEMARK_NOTICE: &str = "Lime is an independent project. It is not affiliated with, endorsed by or sponsored by Apple Inc., \
Microsoft Corporation, the Soulseek project, the MetaBrainz Foundation, AccurateRip or CUETools. iPod and Apple Lossless are \
trademarks of Apple Inc., registered in the U.S. and other countries. Windows is a trademark of the Microsoft group of companies. \
Soulseek is a trademark of its respective owner. Other names are the property of their respective owners and are used only to \
describe compatibility.";

/// Mozilla Public License 2.0 text, for MPL crates that do not ship it.
const MPL_2_0: &str = include_str!("../licenses/MPL-2.0.txt");

/// Apache License 2.0 text, for Apache crates that do not ship it.
const APACHE_2_0: &str = include_str!("../licenses/Apache-2.0.txt");

/// Boost Software License 1.0 text, for BSL crates that do not ship it.
const BSL_1_0: &str = include_str!("../licenses/BSL-1.0.txt");

/// MIT license text (after the copyright line), for MIT-licensed crates
/// that do not ship a license file.
const MIT_BODY: &str = "Permission is hereby granted, free of charge, to any person obtaining a copy of this software and \
associated documentation files (the \"Software\"), to deal in the Software without restriction, including without limitation the \
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to \
whom the Software is furnished to do so, subject to the following conditions:\n\nThe above copyright notice and this permission \
notice shall be included in all copies or substantial portions of the Software.\n\nTHE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT \
WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR \
PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, \
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER \
DEALINGS IN THE SOFTWARE.";

/// Files at the workspace root that can hold Lime's own license (the
/// GNU GPL v3 text; the repository ships `LICENSE`).
pub const LICENSE_FILES: [&str; 4] = ["LICENSE", "LICENSE.txt", "LICENSE.md", "COPYING"];

/// SPDX id of Lime's own license (`[workspace.package] license`).
pub const LIME_LICENSE: &str = "GPL-3.0-only";

/// Copyright line of Lime itself.
pub const COPYRIGHT: &str = "Copyright (C) 2026 The Lime project";

/// Where Lime's source code is published (shown in LICENSE.txt).
const SOURCE_URL: &str = match option_env!("CARGO_PKG_REPOSITORY") {
    Some(r) if !r.is_empty() => r,
    _ => "https://github.com/lime-project/lime",
};

/// Short header above the GPL text in LICENSE.txt (installer license page,
/// portable zip, About box Licenses viewer).
fn license_header(version: &str) -> String {
    format!(
        "Lime {version}\n{COPYRIGHT}\n\n\
Lime is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License, \
version 3 only (SPDX: {LIME_LICENSE}), as published by the Free Software Foundation.\n\n\
Lime is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of \
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License below for more details.\n\n\
Source code: {SOURCE_URL}\n\n\
Third-party components and their licenses are listed in THIRD-PARTY-NOTICES.txt.\n\n{TRADEMARK_NOTICE}\n\n"
    )
}

/// Lime's own license text: [`license_header`] plus the GPL text from the
/// first of [`LICENSE_FILES`] found at `root`.
pub fn license_text(root: &Path, version: &str) -> String {
    let mut t = license_header(version);
    match LICENSE_FILES.iter().find_map(|n| std::fs::read_to_string(root.join(n)).ok()) {
        Some(gpl) => {
            t.push_str("-------------------------------------------------------------------------------\n\n");
            t.push_str(gpl.trim_end());
            t.push('\n');
        }
        None => t.push_str("The full license text is at https://www.gnu.org/licenses/gpl-3.0.txt\n"),
    }
    t
}

/// License ids that may be combined with GPL-3.0-only code in one program
/// (permissive licenses, file-level copyleft MPL-2.0, GPL-3.0 compatible
/// copyleft). Anything else, including GPL-2.0-only, AGPL, SSPL, unknown or
/// proprietary terms, needs a human decision before it ships.
const GPL3_COMPATIBLE: &[&str] = &[
    "MIT", "MIT-0", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "ISC", "Zlib", "MPL-2.0", "Unicode-3.0",
    "Unicode-DFS-2016", "CC0-1.0", "BSL-1.0", "CDLA-Permissive-2.0", "Unlicense", "LGPL-2.1-or-later", "LGPL-3.0-only",
    "LGPL-3.0-or-later", "GPL-2.0-or-later", "GPL-3.0-only", "GPL-3.0-or-later",
];

/// Can a dependency under the SPDX expression `expr` ship inside Lime
/// (GPL-3.0-only)? `A OR B` needs one usable side, `A AND B` both;
/// `WITH` exceptions only add permissions, so the base license decides.
/// The legacy `MIT/Apache-2.0` form counts as OR. Empty or unparsable
/// expressions are not compatible (they need a look).
pub fn gpl3_compatible(expr: &str) -> bool {
    let spaced = expr.replace('(', " ( ").replace(')', " ) ").replace('/', " OR ");
    let toks: Vec<&str> = spaced.split_whitespace().collect();
    let mut i = 0;
    let ok = spdx_or(&toks, &mut i);
    ok == Some(true) && i == toks.len()
}

fn spdx_or(t: &[&str], i: &mut usize) -> Option<bool> {
    let mut v = spdx_and(t, i)?;
    while t.get(*i).is_some_and(|w| w.eq_ignore_ascii_case("OR")) {
        *i += 1;
        v |= spdx_and(t, i)?;
    }
    Some(v)
}

fn spdx_and(t: &[&str], i: &mut usize) -> Option<bool> {
    let mut v = spdx_atom(t, i)?;
    while t.get(*i).is_some_and(|w| w.eq_ignore_ascii_case("AND")) {
        *i += 1;
        v &= spdx_atom(t, i)?;
    }
    Some(v)
}

fn spdx_atom(t: &[&str], i: &mut usize) -> Option<bool> {
    let w = *t.get(*i)?;
    *i += 1;
    if w == "(" {
        let v = spdx_or(t, i)?;
        if t.get(*i) != Some(&")") {
            return None;
        }
        *i += 1;
        return Some(v);
    }
    if w == ")" || ["AND", "OR", "WITH"].iter().any(|k| w.eq_ignore_ascii_case(k)) {
        return None;
    }
    if t.get(*i).is_some_and(|x| x.eq_ignore_ascii_case("WITH")) {
        t.get(*i + 1)?;
        *i += 2;
    }
    // Deprecated "X+" means "X or later".
    let later = w.strip_suffix('+').map(|b| format!("{b}-or-later"));
    Some(GPL3_COMPATIBLE.contains(&later.as_deref().unwrap_or(w)))
}

/// Crate name / version / license / repository of everything we link
/// (`cargo metadata` for [`TARGET`], registry and git packages only).
/// `cargo` is the cargo binary (`$CARGO` in build scripts).
pub fn third_party_notices(root: &Path, cargo: &str) -> String {
    third_party_notices_for(root, cargo, TARGET)
}

/// [`third_party_notices`] for another target triple.
pub fn third_party_notices_for(root: &Path, cargo: &str, target: &str) -> String {
    let o = Command::new(cargo)
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--offline", "--filter-platform", target])
        .output();
    match o {
        Ok(o) if o.status.success() => notices_from_metadata(&o.stdout),
        _ => HEADER.to_string(),
    }
}

/// Is package `p` of `cargo metadata` output `v` one of the vendored crates
/// (`vendor/` at the workspace root, wired in with `[patch.crates-io]`)?
/// Like Lime's own crates they have no registry source, but they are
/// third-party code under their own license.
fn is_vendored(v: &serde_json::Value, p: &serde_json::Value) -> bool {
    let norm = |s: &str| s.replace('\\', "/");
    let (Some(root), Some(manifest)) = (v["workspace_root"].as_str(), p["manifest_path"].as_str()) else { return false };
    p["source"].is_null() && norm(manifest).starts_with(&format!("{}/vendor/", norm(root).trim_end_matches('/')))
}

/// Is package `p` third-party code (a registry or git package, or a
/// vendored crate), as opposed to one of Lime's own workspace crates?
fn is_third_party(v: &serde_json::Value, p: &serde_json::Value) -> bool {
    !p["source"].is_null() || is_vendored(v, p)
}

/// [`third_party_notices`] from `cargo metadata` JSON.
pub fn notices_from_metadata(json: &[u8]) -> String {
    let mut out = String::from(HEADER);
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(json) else { return out };
    let mut rows: Vec<(String, String, String, String)> = v["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| is_third_party(&v, p))
        .map(|p| {
            let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
            (s("name"), s("version"), s("license"), s("repository"))
        })
        .collect();
    rows.sort();
    rows.dedup();
    for (n, v, l, r) in rows {
        out.push_str(&format!(
            "{n} {v}\r\n    License: {}\r\n{}",
            if l.is_empty() { "see repository" } else { &l },
            if r.is_empty() { String::new() } else { format!("    {r}\r\n") }
        ));
    }
    out
}

/// The complete THIRD-PARTY-NOTICES.txt shipped next to Lime.exe: the
/// [`third_party_notices`] list, then every crate's own license / notice
/// files ([`license_texts_from_metadata`]). The permissive licenses (MIT,
/// BSD, ISC, Zlib, Unicode, CDLA, BSL) require their copyright and license
/// text to accompany binary copies, Apache-2.0 also any NOTICE file, and
/// MPL-2.0 a statement of where the source code is available.
pub fn third_party_notices_full(root: &Path, cargo: &str) -> String {
    third_party_notices_full_for(root, cargo, TARGET)
}

/// [`third_party_notices_full`] for another target triple (the macOS and
/// Linux builds link different crates).
pub fn third_party_notices_full_for(root: &Path, cargo: &str, target: &str) -> String {
    let o = Command::new(cargo)
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--offline", "--filter-platform", target])
        .output();
    match o {
        Ok(o) if o.status.success() => {
            let mut t = notices_from_metadata(&o.stdout);
            t.push_str(&license_texts_from_metadata(&o.stdout));
            t
        }
        _ => HEADER.to_string(),
    }
}

/// Is `name` a license / notice file a crate ships (LICENSE*, LICENCE*,
/// COPYING*, NOTICE*, COPYRIGHT*, UNLICENSE*)?
fn is_license_file(name: &str) -> bool {
    let u = name.to_ascii_uppercase();
    ["LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"].iter().any(|p| u.starts_with(p))
}

/// Full license / notice texts of the third-party packages in `cargo
/// metadata` JSON (read from each package's source folder), identical texts
/// printed once with the list of packages they belong to. Packages that ship
/// no license file get the standard text of their license (MPL-2.0, or MIT
/// with the package authors as copyright holders). Starts with
/// [`TEXTS_MARKER`]; CRLF line endings.
pub fn license_texts_from_metadata(json: &[u8]) -> String {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(json) else { return String::new() };
    let mut pkgs: Vec<&serde_json::Value> = v["packages"].as_array().into_iter().flatten().filter(|p| is_third_party(&v, p)).collect();
    pkgs.sort_by_key(|p| (p["name"].as_str().unwrap_or("").to_string(), p["version"].as_str().unwrap_or("").to_string()));
    // (text, [“crate version (file)”]) in first-seen order.
    let mut texts: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |text: String, who: String| {
        let text = text.replace("\r\n", "\n").replace('\r', "\n").trim().to_string();
        if text.is_empty() {
            return;
        }
        match texts.iter_mut().find(|(t, _)| *t == text) {
            Some((_, w)) => w.push(who),
            None => texts.push((text, vec![who])),
        }
    };
    let mut mpl: Vec<String> = Vec::new();
    let mut mpl_modified: Vec<String> = Vec::new();
    for p in pkgs {
        let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
        let (name, version, license, repo) = (s("name"), s("version"), s("license"), s("repository"));
        let dir = Path::new(p["manifest_path"].as_str().unwrap_or("")).parent().map(Path::to_path_buf);
        let mut files: Vec<(String, String)> = dir
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                if !is_license_file(&n) {
                    return None;
                }
                let b = std::fs::read(e.path()).ok()?;
                Some((n, String::from_utf8_lossy(&b).to_string()))
            })
            .collect();
        files.sort();
        if files.is_empty() {
            if license.contains("MPL-2.0") {
                add(MPL_2_0.to_string(), format!("{name} {version} (MPL-2.0, standard text)"));
            } else if license.contains("MIT") {
                let authors: Vec<&str> = p["authors"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).collect();
                let holder = if authors.is_empty() { format!("the {name} authors") } else { authors.join(", ") };
                add(format!("MIT License\n\nCopyright (c) {holder}\n\n{MIT_BODY}"), format!("{name} {version} (MIT, standard text)"));
            } else if license.contains("Apache-2.0") {
                add(APACHE_2_0.to_string(), format!("{name} {version} (Apache-2.0, standard text)"));
            } else if license.contains("BSL-1.0") {
                add(BSL_1_0.to_string(), format!("{name} {version} (BSL-1.0, standard text)"));
            } else {
                add(format!("License: {license}. See {repo}"), format!("{name} {version}"));
            }
        }
        for (n, t) in files {
            add(t, format!("{name} {version} ({n})"));
        }
        if license.contains("MPL-2.0") && is_vendored(&v, p) {
            mpl_modified.push(format!("  {name} {version}: vendor/{name}"));
        } else if license.contains("MPL-2.0") {
            mpl.push(format!(
                "  {name} {version}: https://crates.io/crates/{name}/{version}{}",
                if repo.is_empty() { String::new() } else { format!(" and {repo}") }
            ));
        }
    }
    let mut out = format!("\n\n{TEXTS_MARKER}\n\n");
    if !mpl.is_empty() {
        out.push_str(
            "Source code of the MPL-2.0 components. Lime uses the following crates unmodified, under the Mozilla \
Public License 2.0 (text below). Their source code is available from:\n",
        );
        for l in &mpl {
            out.push_str(l);
            out.push('\n');
        }
        out.push('\n');
    }
    if !mpl_modified.is_empty() {
        out.push_str(&format!(
            "Modified MPL-2.0 components. Lime uses the following crates with modifications, under the Mozilla Public \
License 2.0 (text below). Their source code as used in Lime, modifications included, is in these folders of Lime's own \
source code, {SOURCE_URL}:\n"
        ));
        for l in &mpl_modified {
            out.push_str(l);
            out.push('\n');
        }
        out.push('\n');
    }
    for (text, who) in texts {
        out.push_str(&format!("-------------------------------------------------------------------------------\nApplies to: {}\n\n{text}\n\n", who.join(", ")));
    }
    out.replace('\n', "\r\n")
}

/// One entry of the notices text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub name: String,
    pub version: String,
    pub license: String,
    pub repository: String,
}

/// Parse [`third_party_notices`] output back into entries.
pub fn parse(text: &str) -> Vec<Notice> {
    let mut out: Vec<Notice> = Vec::new();
    for line in text.lines() {
        let l = line.trim_end();
        if l == TEXTS_MARKER {
            break; // full license texts follow
        }
        if l.is_empty() {
            continue;
        }
        if let Some(rest) = l.strip_prefix("    ") {
            let Some(n) = out.last_mut() else { continue };
            if let Some(lic) = rest.strip_prefix("License: ") {
                n.license = lic.to_string();
            } else {
                n.repository = rest.to_string();
            }
        } else if let Some((name, ver)) = l.split_once(' ') {
            // Header lines have more than two words.
            if !ver.contains(' ') && ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                out.push(Notice { name: name.into(), version: ver.into(), license: String::new(), repository: String::new() });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let json = br#"{"packages":[
            {"name":"zeta","version":"1.0.0","license":"MIT","repository":"https://x/zeta","source":"registry+x"},
            {"name":"alpha","version":"0.2.1","license":null,"repository":null,"source":"registry+x"},
            {"name":"lime-db","version":"0.1.0","license":"MIT","repository":null,"source":null}]}"#;
        let t = notices_from_metadata(json);
        assert!(t.starts_with(HEADER));
        assert!(!t.contains("lime-db"), "workspace crates are not third-party");
        let p = parse(&t);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], Notice { name: "alpha".into(), version: "0.2.1".into(), license: "see repository".into(), repository: String::new() });
        assert_eq!(p[1].repository, "https://x/zeta");
        assert_eq!(p[1].license, "MIT");
    }

    #[test]
    fn full_texts_fallbacks_and_mpl_source_statement() {
        let json = br#"{"packages":[
            {"name":"mplcrate","version":"0.5.5","license":"MPL-2.0","repository":"https://x/mpl","source":"registry+x","manifest_path":"Z:/nonexistent/mplcrate/Cargo.toml","authors":[]},
            {"name":"mitcrate","version":"1.0.0","license":"MIT OR Apache-2.0","repository":null,"source":"registry+x","manifest_path":"Z:/nonexistent/mitcrate/Cargo.toml","authors":["Jane Doe <j@example.com>"]}]}"#;
        let mut t = notices_from_metadata(json);
        t.push_str(&license_texts_from_metadata(json));
        assert!(t.contains(TEXTS_MARKER));
        assert!(t.contains("Mozilla Public License Version 2.0"));
        assert!(t.contains("https://crates.io/crates/mplcrate/0.5.5 and https://x/mpl"));
        assert!(t.contains("Copyright (c) Jane Doe <j@example.com>"));
        assert!(!t.contains("\r\r") && !t.replace("\r\n", "").contains('\n'), "CRLF throughout");
        // The parser (About box) ignores everything after the marker.
        let p = parse(&t);
        assert_eq!(p.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["mitcrate", "mplcrate"]);
    }

    /// A vendored crate (no registry source, under `vendor/`) is third-party:
    /// it is listed, gets its license text, and the notices say it is
    /// modified and where that source is, as MPL-2.0 asks.
    #[test]
    fn vendored_crates_are_third_party_and_marked_modified() {
        let json = br#"{"workspace_root":"C:\\src\\lime","packages":[
            {"name":"mplvendored","version":"0.5.5","license":"MPL-2.0","repository":"https://x/mpl","source":null,"manifest_path":"C:\\src\\lime\\vendor\\mplvendored\\Cargo.toml","authors":[]},
            {"name":"mplcrate","version":"0.5.5","license":"MPL-2.0","repository":"https://x/mpl","source":"registry+x","manifest_path":"Z:/nonexistent/mplcrate/Cargo.toml","authors":[]},
            {"name":"lime-db","version":"0.1.0","license":"GPL-3.0-only","repository":null,"source":null,"manifest_path":"C:\\src\\lime\\crates\\lime-db\\Cargo.toml","authors":[]}]}"#;
        let mut t = notices_from_metadata(json);
        t.push_str(&license_texts_from_metadata(json));
        let p = parse(&t);
        assert_eq!(p.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["mplcrate", "mplvendored"]);
        assert!(t.contains("uses the following crates unmodified") && t.contains("https://crates.io/crates/mplcrate/0.5.5"));
        assert!(!t.contains("https://crates.io/crates/mplvendored"), "the registry copy is not the source Lime ships");
        assert!(t.contains("with modifications") && t.contains("  mplvendored 0.5.5: vendor/mplvendored"));
        assert!(t.contains("mplvendored 0.5.5 (MPL-2.0, standard text)"));
    }

    /// The real dependency tree: every third-party package ends up with a
    /// license text, every license is GPL-3.0 compatible ([`gpl3_compatible`])
    /// and every workspace crate is GPL-3.0-only.
    #[test]
    fn workspace_notices_are_complete() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut bad = Vec::new();
        for target in TARGETS {
            let o = Command::new(&cargo)
                .current_dir(&root)
                .args(["metadata", "--format-version", "1", "--offline", "--filter-platform", target])
                .output()
                .unwrap();
            if !o.status.success() {
                continue; // no offline metadata (fresh machine): nothing to check
            }
            let texts = license_texts_from_metadata(&o.stdout);
            let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            for p in v["packages"].as_array().unwrap() {
                let (n, ver, lic) = (p["name"].as_str().unwrap(), p["version"].as_str().unwrap(), p["license"].as_str().unwrap_or(""));
                if !is_third_party(&v, p) {
                    assert_eq!(lic, LIME_LICENSE, "workspace crate {n} must inherit license.workspace");
                    continue;
                }
                assert!(texts.contains(&format!("{n} {ver} (")) || texts.contains(&format!("{n} {ver},")), "{target}: no license text for {n} {ver}");
                if !gpl3_compatible(lic) {
                    bad.push(format!("{target}: {n} {ver}: {lic:?}"));
                }
            }
        }
        assert!(bad.is_empty(), "dependencies whose license is not known to be GPL-3.0 compatible: {bad:#?}");
    }

    #[test]
    fn gpl3_compatibility_of_spdx_expressions() {
        for ok in [
            "MIT", "MIT OR Apache-2.0", "MIT/Apache-2.0", "(MIT OR Apache-2.0) AND Unicode-3.0", "Apache-2.0 AND ISC",
            "(Apache-2.0 OR MIT) AND BSD-3-Clause", "0BSD OR MIT OR Apache-2.0", "MPL-2.0", "BSL-1.0", "CC0-1.0", "Zlib",
            "CDLA-Permissive-2.0", "Unlicense/MIT", "Apache-2.0 WITH LLVM-exception", "GPL-2.0-or-later", "LGPL-2.1+",
            "GPL-2.0-only OR MIT", "BSD-3-Clause OR Apache-2.0",
        ] {
            assert!(gpl3_compatible(ok), "{ok}");
        }
        for bad in [
            "", "GPL-2.0-only", "GPL-2.0", "AGPL-3.0-only", "AGPL-3.0-or-later", "SSPL-1.0", "LicenseRef-Proprietary",
            "MIT AND GPL-2.0-only", "BUSL-1.1", "CC-BY-NC-4.0", "(MIT", "MIT OR", "MIT AND AND ISC",
        ] {
            assert!(!gpl3_compatible(bad), "{bad}");
        }
    }

    #[test]
    fn lime_license_text_is_the_gpl() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let t = license_text(&root, "9.9.9");
        assert!(t.starts_with("Lime 9.9.9\nCopyright (C) 2026 The Lime project\n"), "{t}");
        assert!(t.contains("Lime is free software") && t.contains("SPDX: GPL-3.0-only"));
        assert!(t.contains(TRADEMARK_NOTICE) && t.contains("THIRD-PARTY-NOTICES.txt"));
        assert!(t.contains("GNU GENERAL PUBLIC LICENSE") && t.contains("Version 3, 29 June 2007"));
        assert!(t.contains("END OF TERMS AND CONDITIONS"));
        assert!(!t.contains("MIT OR") && !t.contains("Apache License"), "no traces of the old dual license");
        // Without a LICENSE file the header still names the license.
        let none = license_text(Path::new("Z:/nonexistent"), "1.0");
        assert!(none.contains("GPL-3.0-only") && none.contains("gnu.org/licenses/gpl-3.0.txt"));
    }
}
