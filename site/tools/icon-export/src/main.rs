//! Renders the Lime app icon to PNG + ICO for the website.
//!
//! Reuses the exact procedural renderer the app embeds in Lime.exe
//! (`crates/lime/src/icon.rs`), so the site and the app always match.
//!
//! Usage: `cargo run --release -- <out-dir>` (see site/README.md).

#[path = "../../../../crates/lime/src/icon.rs"]
#[allow(dead_code)]
mod icon;

use std::{fs, path::PathBuf};

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Minimal PNG writer (RGBA8, stored deflate blocks). The site build
/// re-compresses images anyway; these files are small.
fn png(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgba.len() + size as usize);
    for row in rgba.chunks(size as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        z.push(if chunks.peek().is_none() { 1 } else { 0 });
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

/// .ico with the given sizes (same DIB images as the executable's icon).
fn small_ico(sizes: &[u32]) -> Vec<u8> {
    let imgs: Vec<Vec<u8>> = sizes.iter().map(|&s| icon::dib(s)).collect();
    let mut v = vec![0, 0, 1, 0];
    v.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut off = 6 + 16 * sizes.len() as u32;
    for (s, img) in sizes.iter().zip(&imgs) {
        v.extend_from_slice(&[*s as u8, *s as u8, 0, 0, 1, 0, 32, 0]);
        v.extend_from_slice(&(img.len() as u32).to_le_bytes());
        v.extend_from_slice(&off.to_le_bytes());
        off += img.len() as u32;
    }
    for img in imgs {
        v.extend_from_slice(&img);
    }
    v
}

fn main() {
    let out: PathBuf = std::env::args().nth(1).unwrap_or_else(|| "out".into()).into();
    fs::create_dir_all(&out).unwrap();
    for s in [16u32, 32, 48, 64, 128, 180, 192, 256, 512] {
        let p = out.join(format!("lime-{s}.png"));
        fs::write(&p, png(s, &icon::render(s))).unwrap();
        println!("{}", p.display());
    }
    // favicon.ico: 16/32/48 only (the full app .ico is ~0.5 MB).
    let p = out.join("favicon.ico");
    fs::write(&p, small_ico(&[16, 32, 48])).unwrap();
    println!("{}", p.display());
}
