#![allow(dead_code)]
//! Hand-built fixtures: a sample library XML and smart blobs laid out per spec 02 §5,
//! constructed byte-by-byte (independently of the crate's encoder).

use lime_libxml::value::base64_encode;

pub const MAC_OFFSET: i64 = 2_082_844_800;

pub fn criteria_header(count: u32, any: bool) -> Vec<u8> {
    let mut h = vec![0u8; 136];
    h[0..4].copy_from_slice(b"SLst");
    h[4..6].copy_from_slice(&1u16.to_be_bytes());
    h[6..8].copy_from_slice(&1u16.to_be_bytes());
    h[8..12].copy_from_slice(&count.to_be_bytes());
    h[15] = any as u8;
    h
}

pub fn rule_record(field: u32, op: u32, group: bool, value: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; 56];
    r[0..4].copy_from_slice(&field.to_be_bytes());
    r[4..8].copy_from_slice(&op.to_be_bytes());
    r[8] = group as u8;
    r[9] = 1;
    r[52..56].copy_from_slice(&(value.len() as u32).to_be_bytes());
    r.extend_from_slice(value);
    if value.len() % 2 == 1 {
        r.push(0);
    }
    r
}

pub fn text(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
}

pub fn numeric(slots: [i64; 6]) -> Vec<u8> {
    let mut v: Vec<u8> = slots.iter().flat_map(|s| s.to_be_bytes()).collect();
    v.extend_from_slice(&[0u8; 20]);
    assert_eq!(v.len(), 68);
    v
}

pub fn smart_info(live: bool, limit: Option<(u8, u32, u32, bool)>, only_checked: bool) -> Vec<u8> {
    let mut b = vec![0u8; 112];
    b[0] = live as u8;
    b[1] = 1;
    if let Some((unit, sort, value, reverse)) = limit {
        b[2] = 1;
        b[3] = unit;
        b[4..8].copy_from_slice(&sort.to_be_bytes());
        b[8..12].copy_from_slice(&value.to_be_bytes());
        b[13] = reverse as u8;
    }
    b[12] = only_checked as u8;
    b
}

/// Criteria: (Artist contains "Beatles" OR Genre is "Rock") AND Last Played in the last 2 weeks
/// AND Rating > 60, plus an unknown field 0x99 and a nested group (Year in 1990..1999 any of).
pub fn sample_criteria() -> Vec<u8> {
    let mut nested = criteria_header(2, true);
    nested.extend(rule_record(0x07, 0x100, false, &numeric([1990, 0, 1, 1999, 0, 1])));
    nested.extend(rule_record(0x1f, 0x001 | 0x0200_0000, false, &numeric([1, 0, 1, 1, 0, 1])));

    let mut c = criteria_header(6, false);
    c.extend(rule_record(0x04, 0x0100_0002, false, &text("Beatles")));
    c.extend(rule_record(0x08, 0x0300_0001, false, &text("Rock")));
    c.extend(rule_record(
        0x17,
        0x200,
        false,
        &numeric([0x2DAE_2DAE_2DAE_2DAE, -2, 604_800, 0x2DAE_2DAE_2DAE_2DAE, 0, 604_800]),
    ));
    c.extend(rule_record(0x19, 0x010, false, &numeric([60, 0, 1, 60, 0, 1])));
    c.extend(rule_record(0x99, 0x001, false, &numeric([7, 0, 1, 7, 0, 1])));
    c.extend(rule_record(0, 0, true, &nested));
    c
}

pub fn sample_xml() -> String {
    let info = base64_encode(&smart_info(true, Some((3, 0x19, 25, false)), true));
    let crit = base64_encode(&sample_criteria());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple Computer//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Major Version</key><integer>1</integer>
	<key>Minor Version</key><integer>1</integer>
	<key>Date</key><date>2012-05-06T07:08:09Z</date>
	<key>Application Version</key><string>10.6.3</string>
	<key>Features</key><integer>5</integer>
	<key>Show Content Ratings</key><true/>
	<key>Music Folder</key><string>file://localhost/C:/Users/old/Music/Archive/Old%20Media/</string>
	<key>Library Persistent ID</key><string>0123456789ABCDEF</string>
	<key>Some Future Key</key><dict><key>Nested</key><array><integer>1</integer><string>x</string></array></dict>
	<key>Tracks</key>
	<dict>
		<key>101</key>
		<dict>
			<key>Track ID</key><integer>101</integer>
			<key>Name</key><string>Tom &amp; Jerry &lt;Live&gt; &#233;&#x1F3B5;</string>
			<key>Artist</key><string>The Beatles</string>
			<key>Album Artist</key><string>Beatles</string>
			<key>Composer</key><string>Lennon/McCartney</string>
			<key>Album</key><string>Abbey Road</string>
			<key>Genre</key><string>Rock</string>
			<key>Kind</key><string>MPEG audio file</string>
			<key>Size</key><integer>5242880</integer>
			<key>Total Time</key><integer>259000</integer>
			<key>Disc Number</key><integer>1</integer>
			<key>Disc Count</key><integer>1</integer>
			<key>Track Number</key><integer>5</integer>
			<key>Track Count</key><integer>17</integer>
			<key>Year</key><integer>1969</integer>
			<key>Date Modified</key><date>2010-01-02T03:04:05Z</date>
			<key>Date Added</key><date>2009-12-31T23:59:59Z</date>
			<key>Bit Rate</key><integer>320</integer>
			<key>Sample Rate</key><integer>44100</integer>
			<key>Play Count</key><integer>42</integer>
			<key>Play Date</key><integer>3376000000</integer>
			<key>Play Date UTC</key><date>2010-12-24T10:00:00Z</date>
			<key>Skip Count</key><integer>3</integer>
			<key>Skip Date</key><date>2011-01-01T00:00:00Z</date>
			<key>Rating</key><integer>80</integer>
			<key>Album Rating</key><integer>60</integer>
			<key>Album Rating Computed</key><true/>
			<key>Loved</key><true/>
			<key>Compilation</key><false/>
			<key>Sort Artist</key><string>Beatles</string>
			<key>Persistent ID</key><string>A1B2C3D4E5F60718</string>
			<key>Disabled</key><true/>
			<key>Track Type</key><string>File</string>
			<key>Store URL</key><string>itms://example</string>
			<key>Location</key><string>file://localhost/C:/Users/old/Music/Archive/Old%20Media/Music/The%20Beatles/Abbey%20Road/05%20Something.mp3</string>
			<key>File Folder Count</key><integer>5</integer>
			<key>Library Folder Count</key><integer>1</integer>
		</dict>
		<key>102</key>
		<dict>
			<key>Track ID</key><integer>102</integer>
			<key>Name</key><string>  spaced  </string>
			<key>Artist</key><string/>
			<key>Size</key><integer>1000</integer>
			<key>Total Time</key><integer>60000</integer>
			<key>Compilation</key><true/>
			<key>Podcast</key><true/>
			<key>Persistent ID</key><string>00000000000000FF</string>
			<key>Track Type</key><string>File</string>
			<key>Location</key><string>file://localhost//nas/share/pod%20cast.m4a</string>
		</dict>
		<key>103</key>
		<dict>
			<key>Track ID</key><integer>103</integer>
			<key>Name</key><string>Radio</string>
			<key>Track Type</key><string>URL</string>
			<key>Location</key><string>http://radio.example/stream</string>
		</dict>
	</dict>
	<key>Playlists</key>
	<array>
		<dict>
			<key>Name</key><string>Library</string>
			<key>Master</key><true/>
			<key>Playlist ID</key><integer>1</integer>
			<key>Playlist Persistent ID</key><string>1000000000000001</string>
			<key>Visible</key><false/>
			<key>All Items</key><true/>
			<key>Playlist Items</key>
			<array>
				<dict><key>Track ID</key><integer>101</integer></dict>
				<dict><key>Track ID</key><integer>102</integer></dict>
				<dict><key>Track ID</key><integer>103</integer></dict>
			</array>
		</dict>
		<dict>
			<key>Name</key><string>Music</string>
			<key>Playlist ID</key><integer>2</integer>
			<key>Playlist Persistent ID</key><string>1000000000000002</string>
			<key>Distinguished Kind</key><integer>4</integer>
			<key>Music</key><true/>
			<key>All Items</key><true/>
		</dict>
		<dict>
			<key>Name</key><string>Child list</string>
			<key>Playlist ID</key><integer>5</integer>
			<key>Playlist Persistent ID</key><string>1000000000000005</string>
			<key>Parent Persistent ID</key><string>1000000000000003</string>
			<key>All Items</key><true/>
			<key>Playlist Items</key>
			<array>
				<dict><key>Track ID</key><integer>102</integer></dict>
				<dict><key>Track ID</key><integer>999</integer></dict>
				<dict><key>Persistent ID</key><string>A1B2C3D4E5F60718</string></dict>
			</array>
		</dict>
		<dict>
			<key>Name</key><string>My Folder</string>
			<key>Playlist ID</key><integer>3</integer>
			<key>Playlist Persistent ID</key><string>1000000000000003</string>
			<key>Folder</key><true/>
			<key>All Items</key><true/>
		</dict>
		<dict>
			<key>Name</key><string>Smart one</string>
			<key>Playlist ID</key><integer>4</integer>
			<key>Playlist Persistent ID</key><string>1000000000000004</string>
			<key>Parent Persistent ID</key><string>1000000000000003</string>
			<key>All Items</key><true/>
			<key>Smart Info</key>
			<data>
			{info}
			</data>
			<key>Smart Criteria</key>
			<data>
			{crit}
			</data>
			<key>Playlist Items</key>
			<array>
				<dict><key>Track ID</key><integer>101</integer></dict>
			</array>
		</dict>
		<dict>
			<key>Name</key><string>Broken smart</string>
			<key>Playlist Persistent ID</key><string>1000000000000006</string>
			<key>Smart Info</key><data>AAAA</data>
			<key>Smart Criteria</key><data>AAAA</data>
			<key>Playlist Items</key><array><dict><key>Track ID</key><integer>103</integer></dict></array>
		</dict>
		<dict>
			<key>Name</key><string>Empty</string>
			<key>Playlist Persistent ID</key><string>1000000000000007</string>
			<key>Playlist Items</key><array/>
		</dict>
	</array>
</dict>
</plist>
"#
    )
}
