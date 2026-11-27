//! Generate a folder of small silent FLAC files with given durations and
//! tags (test libraries for the missing-tracks finder and auto-import).
//!
//! ```text
//! cargo run -p lime-ops --example fixture_album -- OUT_DIR ARTIST ALBUM [--untagged] [--disc N] [--year Y] "Title=SECONDS"...
//! ```
//! `--untagged` writes no tags (file names "NN Title.flac" only).

use std::path::{Path, PathBuf};

fn flac_silence(path: &Path, secs: f64) {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let rate = 8000usize;
    let n = (secs * rate as f64) as usize;
    // A faint ramp so the file is not pure digital silence.
    let samples: Vec<i32> = (0..n).map(|i| ((i % 64) as i32) - 32).collect();
    let cfg = flacenc::config::Encoder::default().into_verified().unwrap();
    let src = flacenc::source::MemSource::from_samples(&samples, 1, 16, rate);
    let stream = flacenc::encode_with_fixed_block_size(&cfg, src, 4096).unwrap();
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).unwrap();
    let mut b = lime_rip::encode::add_flac_padding(sink.as_slice(), 4096);
    lime_rip::encode::fix_flac_streaminfo(&mut b);
    std::fs::write(path, b).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: fixture_album OUT_DIR ARTIST ALBUM [--untagged] [--disc N] [--year Y] Title=SECONDS...");
        std::process::exit(2);
    }
    let out = PathBuf::from(&args[0]);
    let (artist, album) = (&args[1], &args[2]);
    std::fs::create_dir_all(&out).unwrap();
    let mut untagged = false;
    let mut disc: Option<u16> = None;
    let mut year: Option<u32> = None;
    let mut tracks = Vec::new();
    let mut it = args[3..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--untagged" => untagged = true,
            "--disc" => disc = it.next().and_then(|v| v.parse().ok()),
            "--year" => year = it.next().and_then(|v| v.parse().ok()),
            t => {
                let (title, secs) = t.rsplit_once('=').expect("Title=SECONDS");
                tracks.push((title.to_string(), secs.parse::<f64>().expect("seconds")));
            }
        }
    }
    let total = tracks.len() as u16;
    for (i, (title, secs)) in tracks.iter().enumerate() {
        let n = i as u16 + 1;
        let safe: String = title.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
        let p = out.join(format!("{n:02} {safe}.flac"));
        flac_silence(&p, *secs);
        if !untagged {
            let e = lime_tags::TagEdit {
                title: Some(Some(title.clone())),
                artist: Some(Some(artist.clone())),
                album_artist: Some(Some(artist.clone())),
                album: Some(Some(album.clone())),
                track_no: Some(Some(n)),
                track_total: Some(Some(total)),
                disc_no: Some(disc),
                year: Some(year),
                ..Default::default()
            };
            lime_tags::write(&p, &e).unwrap();
        }
        println!("{}", p.display());
    }
}
