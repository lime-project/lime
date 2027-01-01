//! Files that declare a size their few bytes cannot back: an MP4 sample table
//! or atom, a CAF chunk or packet table, a Matroska element, an ALAC frame
//! length, a Vorbis codebook. The decoder used to allocate the declared size
//! up front. A failed allocation aborts the whole process (it is not a panic,
//! so no catch_unwind stops it), and one that succeeds can eat gigabytes.
//! Every one of these must fail like any other broken file, without the
//! allocation.
//!
//! This is its own test binary because it needs to watch the allocator: a
//! request for gigabytes often "succeeds" untouched on macOS and Linux and
//! aborts on Windows, so its outcome alone does not show it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// The system allocator, noting the largest single request per thread.
struct Recording;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    let _ = LARGEST.try_with(|l| l.set(l.get().max(size)));
}

unsafe impl GlobalAlloc for Recording {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        System.alloc(layout)
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        System.alloc_zeroed(layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        System.realloc(ptr, layout, new_size)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Recording = Recording;

const FILES: [(&str, &[u8]); 11] = [
    ("mp4 stts", include_bytes!("../testdata/alloc_mp4_stts.bin")),
    ("mp4 stsc", include_bytes!("../testdata/alloc_mp4_stsc.bin")),
    ("mp4 stsz", include_bytes!("../testdata/alloc_mp4_stsz.bin")),
    ("mp4 stco", include_bytes!("../testdata/alloc_mp4_stco.bin")),
    ("mp4 hdlr", include_bytes!("../testdata/alloc_mp4_hdlr.bin")),
    ("caf kuki", include_bytes!("../testdata/alloc_caf_kuki.bin")),
    ("caf pakt", include_bytes!("../testdata/alloc_caf_pakt.bin")),
    ("mkv element", include_bytes!("../testdata/alloc_mkv_element.bin")),
    ("alac frame length", include_bytes!("../testdata/alloc_alac_frame_length.bin")),
    ("vorbis lookup table", include_bytes!("../testdata/alloc_vorbis_lookup.bin")),
    ("vorbis entries", include_bytes!("../testdata/alloc_vorbis_entries.bin")),
];

#[test]
fn oversized_length_fields_fail_without_the_allocation() {
    // The decoder goes by content, not by name: any audio extension reaches it.
    let path = std::env::temp_dir().join(format!("lime-audio-oversized-{}.m4a", std::process::id()));
    for (name, bytes) in FILES {
        std::fs::write(&path, bytes).unwrap();
        LARGEST.with(|l| l.set(0));
        let loudness = lime_audio::analyze(&path);
        let check = lime_audio::check::check_stream(&path, true, 60.0);
        let largest = LARGEST.with(|l| l.get());
        assert!(loudness.is_err(), "{name}: analyze {loudness:?}");
        assert!(check.is_err(), "{name}: check_stream {check:?}");
        assert!(largest < 16 << 20, "{name}: asked for {largest} bytes at once");
    }
    let _ = std::fs::remove_file(&path);
}
