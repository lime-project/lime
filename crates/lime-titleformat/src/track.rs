//! A [`Context`] for a single track: tags, technical info, location and
//! the core-computed fields of spec 09 §4.2.

use crate::Context;

#[derive(Debug, Clone, Default)]
pub struct Track {
    /// Canonical location, e.g. `file://C:\Music\a.flac`.
    pub path: String,
    pub subsong: u32,
    pub length: Option<f64>,
    pub meta: Vec<(String, Vec<String>)>,
    pub tech: Vec<(String, String)>,
    pub filesize: Option<u64>,
    /// album gain, track gain, album peak, track peak (None = unset).
    pub replaygain: [Option<f32>; 4],
}

impl Track {
    fn tag(&self, name: &str) -> Option<&[String]> {
        self.meta
            .iter()
            .find(|(n, v)| n.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(_, v)| v.as_slice())
    }
    fn tag_joined(&self, name: &str) -> Option<String> {
        self.tag(name).map(|v| v.join(", "))
    }
    fn first_of(&self, names: &[&str]) -> Option<String> {
        names.iter().find_map(|n| self.tag_joined(n))
    }
    fn tech(&self, name: &str) -> Option<String> {
        self.tech
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
    fn file_name(&self) -> &str {
        let p = crate::funcs::strip_scheme(&self.path);
        p.rsplit(['\\', '/']).next().unwrap_or(p)
    }
    fn stem(&self) -> &str {
        let f = self.file_name();
        f.rfind('.').map_or(f, |i| &f[..i])
    }
    fn ext(&self) -> &str {
        let f = self.file_name();
        f.rfind('.').map_or("", |i| &f[i + 1..])
    }
    fn dir_name(&self) -> Option<String> {
        let p = crate::funcs::strip_scheme(&self.path);
        let mut it = p.rsplit(['\\', '/']);
        it.next();
        it.next().map(str::to_string)
    }
}

/// `m:ss` below one hour, `h:mm:ss` above; optional `.mmm`.
pub fn format_length(secs: f64, millis: bool) -> String {
    let total_ms = (secs.max(0.0) * 1000.0).round() as u64;
    let (whole, ms) = if millis { (total_ms / 1000, total_ms % 1000) } else { (((total_ms + 500) / 1000), 0) };
    let (h, m, s) = (whole / 3600, whole / 60 % 60, whole % 60);
    let mut out = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") };
    if millis {
        out.push_str(&format!(".{ms:03}"));
    }
    out
}

fn pad2(v: String) -> String {
    let head = v.split('/').next().unwrap_or("").trim().to_string();
    if !head.is_empty() && head.len() < 2 && head.bytes().all(|b| b.is_ascii_digit()) {
        format!("0{head}")
    } else {
        head
    }
}

impl Context for Track {
    fn field(&self, name: &str) -> Option<String> {
        // Underscore aliases of computed fields.
        let name = match name {
            "_length" | "_length_ex" | "_length_seconds" | "_length_seconds_fp" | "_filename"
            | "_filename_ext" | "_directoryname" | "_subsong" | "_path" => &name[1..],
            n => n,
        };
        if let Some(t) = name.strip_prefix("__") {
            return self.tech(t);
        }
        let rg = |i: usize| self.replaygain[i];
        match name {
            "title" => self.tag_joined("title").or_else(|| Some(self.stem().to_string())),
            "artist" => self.first_of(&["artist", "album artist", "composer", "performer"]),
            "album artist" => self.first_of(&["album artist", "artist", "composer", "performer"]),
            "track artist" => {
                let a = self.field("artist")?;
                (Some(&a) != self.field("album artist").as_ref()).then_some(a)
            }
            "album" => self.first_of(&["album", "venue"]),
            "tracknumber" => self.first_of(&["tracknumber", "track number"]).map(pad2),
            "totaltracks" => self.tag_joined("totaltracks").map(pad2),
            "discnumber" => self.first_of(&["discnumber", "disc", "disc number"]),
            "codec" => self.tech("codec").or_else(|| Some(self.ext().to_ascii_uppercase())),
            "channels" => self.tech("channels").map(|c| match c.as_str() {
                "1" => "mono".into(),
                "2" => "stereo".into(),
                n => format!("{n}ch"),
            }),
            "length" => self.length.map(|l| format_length(l, false)),
            "length_ex" => self.length.map(|l| format_length(l, true)),
            "length_seconds" => self.length.map(|l| (l.round() as i64).to_string()),
            "length_seconds_fp" => self.length.map(|l| format!("{l:.6}")),
            "filename" => Some(self.stem().to_string()),
            "filename_ext" => Some(self.file_name().to_string()),
            "directory" | "directoryname" => self.dir_name(),
            "path" => Some(crate::funcs::strip_scheme(&self.path).to_string()),
            "path_raw" | "_path_raw" => Some(self.path.clone()),
            "subsong" => Some(self.subsong.to_string()),
            "filesize" => self.filesize.map(|s| s.to_string()),
            "replaygain_album_gain" => rg(0).map(|g| format!("{g:+.2} dB")),
            "replaygain_track_gain" => rg(1).map(|g| format!("{g:+.2} dB")),
            "replaygain_album_peak" => rg(2).map(|p| format!("{p:.6}")),
            "replaygain_track_peak" => rg(3).map(|p| format!("{p:.6}")),
            "bitrate" | "samplerate" | "bitspersample" | "codec_profile" => self.tech(name),
            _ => self.tag_joined(name),
        }
    }

    fn meta(&self, name: &str) -> Option<Vec<String>> {
        self.tag(name).map(<[String]>::to_vec)
    }

    fn info(&self, name: &str) -> Option<String> {
        self.tech(name)
    }
}
