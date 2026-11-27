//! Manual probe of the online services (not run by tests).
//!
//! `cargo run -p lime-rip --example online_probe -- F:` reads only the TOC,
//! CD-Text and drive identity (no audio, nothing written) and runs every
//! online lookup. Without an argument it uses the MusicBrainz documentation
//! disc TOC and a simulated drive.

use lime_rip::online::{lookup_all, OnlineOptions};
use lime_rip::session::{InspectOptions, RipSession};
use lime_rip::sim::{SimConfig, SimDisc, SimulatedDrive};
use lime_rip::verify::accuraterip::ArLookup;
use lime_rip::verify::ctdb::CtdbLookup;
use lime_rip::verify::musicbrainz::MbLookup;
use lime_rip::{CdDrive, Toc, TocTrack};

fn report<D: CdDrive>(drive: D) {
    let opts = InspectOptions { detect_gaps: false, ..Default::default() };
    let s = RipSession::inspect(drive, &opts).expect("inspect");
    let info = s.info();
    println!("drive       : {}", info.drive.display_name());
    println!("toc         : {}", lime_rip::verify::ctdb::toc_string(&info.toc));
    println!("AR id       : {}", info.ids.accuraterip.display());
    println!("MB disc id  : {}", info.ids.musicbrainz);
    let r = lookup_all(info, &OnlineOptions::all());
    match &r.accuraterip {
        Some(ArLookup::Found(c)) => {
            println!("AccurateRip : {} chunk(s)", c.len());
            for (i, ch) in c.iter().enumerate() {
                let t: Vec<String> =
                    ch.tracks.iter().map(|t| format!("{}:{:08x}/{:08x}", t.confidence, t.crc, t.offset_crc)).collect();
                println!("  #{i}: {}", t.join(" "));
            }
        }
        other => println!("AccurateRip : {other:?}"),
    }
    println!("drive offset: {:?}", r.drive_offset);
    match &r.ctdb {
        Some(CtdbLookup::Found(c)) => {
            for e in &c.entries {
                println!("CTDB entry  : crc {:08x} conf {} tracks {}", e.crc32, e.confidence, e.track_crcs.len());
            }
            for m in &c.metadata {
                println!("CTDB meta   : [{}] {} - {} ({:?})", m.source, m.artist, m.album, m.year);
            }
        }
        other => println!("CTDB        : {other:?}"),
    }
    match &r.musicbrainz {
        Some(MbLookup::Found(v)) => {
            for rel in v {
                println!("MusicBrainz : {} [{}] {} tracks", rel.summary(), rel.id, rel.tracks.len());
            }
        }
        other => println!("MusicBrainz : {other:?}"),
    }
    if let Some(c) = &r.cover_art {
        println!("cover       : {} {} bytes", c.mime, c.data.len());
    }
}

fn main() {
    let arg = std::env::args().nth(1);
    #[cfg(windows)]
    if let Some(path) = arg.as_deref() {
        let d = lime_rip::win::WinCdDrive::open(path).expect("open drive");
        report(d);
        return;
    }
    let _ = arg;
    let offsets = [150, 15363, 32314, 46592, 63414, 80489];
    let toc = Toc::new(
        offsets.iter().enumerate().map(|(i, &o)| TocTrack::audio(i as u8 + 1, o - 150)).collect(),
        95462 - 150,
    )
    .unwrap();
    report(SimulatedDrive::new(SimDisc::generated(toc, 1), SimConfig::default()));
}
