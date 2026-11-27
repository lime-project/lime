//! N-1 regression: small compressed peer messages must not turn into huge
//! allocations. Replays the audit harness inputs (zlib bombs of
//! `SharedFileListResponse` / `FileSearchResponse`) and measures the peak
//! heap of the decoding thread with a counting allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;
use std::time::{Duration, Instant};

use lime_slsk::proto::PeerMessage;
use lime_slsk::{FileEntry, Folder};

struct Counting;

thread_local! {
    static CUR: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn add(n: isize) {
    let _ = CUR.try_with(|c| {
        let v = c.get() + n;
        c.set(v);
        let _ = PEAK.try_with(|p| {
            if v > p.get() {
                p.set(v)
            }
        });
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            add(l.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
        add(-(l.size() as isize));
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = System.realloc(p, l, n);
        if !q.is_null() {
            add(n as isize - l.size() as isize);
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

const MIB: usize = 1024 * 1024;

/// Peak extra heap (bytes) of this thread while running `f`.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CUR.with(|c| c.get());
    PEAK.with(|p| p.set(base));
    let r = f();
    let peak = PEAK.with(|p| p.get()) - base;
    (r, peak.max(0) as usize)
}

/// `head` followed by zeros up to `total` bytes, zlib-compressed (as the
/// audit harness builds it).
fn zlib_stream(total: usize, head: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(head).unwrap();
    let zeros = vec![0u8; MIB];
    let mut left = total - head.len();
    while left > 0 {
        let k = left.min(zeros.len());
        e.write_all(&zeros[..k]).unwrap();
        left -= k;
    }
    e.finish().unwrap()
}

fn bomb(code: u32, inflated: usize, head: Vec<u8>) -> Vec<u8> {
    let mut content = code.to_le_bytes().to_vec();
    content.extend_from_slice(&zlib_stream(inflated, &head));
    content
}

/// SharedFileListResponse: N folders, each an empty name + 0 files (8 bytes).
fn share_list_bomb(inflated: usize) -> Vec<u8> {
    let n = ((inflated - 64) / 8) as u32;
    bomb(5, inflated, n.to_le_bytes().to_vec())
}

/// FileSearchResponse: user "", token, N files of 21 bytes.
fn search_bomb(inflated: usize) -> Vec<u8> {
    let n = ((inflated - 64) / 21) as u32;
    let mut head = vec![0, 0, 0, 0, 0, 0, 0, 0];
    head.extend_from_slice(&n.to_le_bytes());
    bomb(9, inflated, head)
}

/// FolderContentsResponse: token, folder "", N empty folders.
fn folder_bomb(inflated: usize) -> Vec<u8> {
    let n = ((inflated - 64) / 8) as u32;
    let mut head = vec![0, 0, 0, 0, 0, 0, 0, 0];
    head.extend_from_slice(&n.to_le_bytes());
    bomb(37, inflated, head)
}

fn assert_rejected_small(name: &str, content: &[u8]) {
    let t = Instant::now();
    let (r, peak) = peak_of(|| PeerMessage::decode(content).map(|_| ()));
    let el = t.elapsed();
    eprintln!(
        "{name}: frame {} KiB -> {:?}, peak {:.1} MiB, {el:?}",
        content.len() / 1024,
        r,
        peak as f64 / MIB as f64
    );
    assert!(r.is_err(), "{name} must be rejected");
    // Bounded by the ratio cap (64x the frame) and the per-type cap, plus
    // slack; never the claimed inflated size.
    let code = u32::from_le_bytes(content[..4].try_into().unwrap());
    let lim = PeerMessage::inflate_limits(code).unwrap();
    let bound = lim.inflate_cap(content.len() - 4) + 2 * MIB;
    assert!(peak <= bound, "{name}: peak heap {peak} bytes > {bound}");
    assert!(peak < 40 * MIB, "{name}: peak heap {peak} bytes");
    assert!(el < Duration::from_secs(5), "{name}: took {el:?}");
}

#[test]
fn share_list_bomb_rejected_with_bounded_memory() {
    for mib in [64, 512] {
        let c = share_list_bomb(mib * MIB);
        assert_rejected_small(&format!("share list {mib} MiB"), &c);
    }
}

#[test]
fn search_response_bomb_rejected_with_bounded_memory() {
    for mib in [64, 512] {
        let c = search_bomb(mib * MIB);
        assert_rejected_small(&format!("search {mib} MiB"), &c);
    }
}

#[test]
fn folder_contents_bomb_rejected_with_bounded_memory() {
    let c = folder_bomb(64 * MIB);
    assert_rejected_small("folder contents 64 MiB", &c);
}

/// The caps must not reject real data: a big, realistic share list still
/// decodes.
#[test]
fn realistic_large_share_list_still_decodes() {
    let folders: Vec<Folder> = (0..5_000)
        .map(|d| Folder {
            path: format!("@@music\\Artist {}\\Album {} (20{:02}) [FLAC]", d / 10, d, d % 100),
            files: (0..12)
                .map(|t| FileEntry {
                    path: format!("{:02} - Track number {t} of album {d}.flac", t + 1),
                    size: 20_000_000 + (d * 31 + t) as u64,
                    extension: String::new(),
                    attrs: vec![(1, 200 + t as u32), (4, 44_100), (5, 16)],
                })
                .collect(),
        })
        .collect();
    let frame = PeerMessage::SharedFileListResponse {
        folders: folders.clone(),
        private_folders: vec![],
    }
    .encode();
    match PeerMessage::decode(&frame[4..]).unwrap() {
        PeerMessage::SharedFileListResponse { folders: got, .. } => assert_eq!(got, folders),
        o => panic!("{o:?}"),
    }
}
