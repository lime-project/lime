//! Large generated library. The 100k-track run is `#[ignore]`d (run with
//! `cargo test -p lime-libxml --release -- --ignored --nocapture`); a 10k run is always on.

use lime_libxml::*;
use std::fmt::Write as _;
use std::time::Instant;

fn generate(n: u32) -> Vec<u8> {
    let mut s = String::with_capacity(n as usize * 1100);
    s.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple Computer//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Major Version</key><integer>1</integer>\n\t<key>Music Folder</key><string>file://localhost/C:/Music/</string>\n\t<key>Tracks</key>\n\t<dict>\n",
    );
    for i in 1..=n {
        let _ = write!(
            s,
            "\t\t<key>{i}</key>\n\t\t<dict>\n\t\t\t<key>Track ID</key><integer>{i}</integer>\n\
\t\t\t<key>Name</key><string>Track {i} &amp; friends</string>\n\
\t\t\t<key>Artist</key><string>Artist {a}</string>\n\
\t\t\t<key>Album</key><string>Album {b}</string>\n\
\t\t\t<key>Genre</key><string>Rock</string>\n\
\t\t\t<key>Kind</key><string>MPEG audio file</string>\n\
\t\t\t<key>Size</key><integer>{size}</integer>\n\
\t\t\t<key>Total Time</key><integer>{time}</integer>\n\
\t\t\t<key>Track Number</key><integer>{tn}</integer>\n\
\t\t\t<key>Year</key><integer>1999</integer>\n\
\t\t\t<key>Date Added</key><date>2010-01-01T00:00:00Z</date>\n\
\t\t\t<key>Bit Rate</key><integer>256</integer>\n\
\t\t\t<key>Play Count</key><integer>{pc}</integer>\n\
\t\t\t<key>Rating</key><integer>60</integer>\n\
\t\t\t<key>Persistent ID</key><string>{i:016X}</string>\n\
\t\t\t<key>Track Type</key><string>File</string>\n\
\t\t\t<key>Location</key><string>file://localhost/C:/Music/Artist%20{a}/Album%20{b}/{tn:02}%20Track%20{i}.mp3</string>\n\
\t\t</dict>\n",
            a = i % 997,
            b = i % 5003,
            size = 3_000_000 + i,
            time = 180_000 + i % 1000,
            tn = i % 20 + 1,
            pc = i % 50,
        );
    }
    s.push_str("\t</dict>\n\t<key>Playlists</key>\n\t<array>\n\t\t<dict>\n\t\t\t<key>Name</key><string>Library</string>\n\t\t\t<key>Master</key><true/>\n\t\t\t<key>Playlist Items</key>\n\t\t\t<array>\n");
    for i in 1..=n {
        let _ = writeln!(s, "\t\t\t\t<dict><key>Track ID</key><integer>{i}</integer></dict>");
    }
    s.push_str("\t\t\t</array>\n\t\t</dict>\n\t</array>\n</dict>\n</plist>\n");
    s.into_bytes()
}

fn run(n: u32) {
    let xml = generate(n);
    let t0 = Instant::now();
    let p = parse_library(&xml[..]).unwrap();
    let parse = t0.elapsed();
    assert_eq!(p.library.tracks.len(), n as usize);
    assert_eq!(p.library.playlists[0].items.len(), n as usize);
    assert_eq!(p.warnings.count, 0);
    let last = p.library.tracks.last().unwrap();
    assert_eq!(last.track_id, n);
    assert_eq!(last.name.as_deref(), Some(format!("Track {n} & friends").as_str()));

    let t1 = Instant::now();
    let mut out = Vec::with_capacity(xml.len());
    write_library(&p.library, &mut out).unwrap();
    let export = t1.elapsed();

    let t2 = Instant::now();
    let plan = plan_import(&p.library, &ImportOptions { exists: Box::new(|_: &str| true), ..Default::default() }, &[]);
    let planning = t2.elapsed();
    assert_eq!(plan.report.tracks_found, n as usize);
    eprintln!(
        "{n} tracks, {:.1} MB: parse {parse:?} ({:.1} MB/s), export {export:?}, plan {planning:?}",
        xml.len() as f64 / 1e6,
        xml.len() as f64 / 1e6 / parse.as_secs_f64()
    );
}

#[test]
fn parse_10k() {
    run(10_000);
}

#[test]
#[ignore]
fn parse_100k() {
    run(100_000);
}
