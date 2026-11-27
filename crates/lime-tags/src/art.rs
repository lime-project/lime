//! Embedded artwork: read, set/replace/remove the front cover, extract.

use crate::write::{write, TagEdit};
use crate::Error;
use lofty::ape::{ApeItem, ApeTag};
use lofty::file::TaggedFileExt;
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::prelude::ItemKey;
use lofty::tag::{ItemValue, Tag};
use std::path::{Path, PathBuf};

const APE_FRONT: &str = "Cover Art (Front)";

/// An embedded picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artwork {
    pub data: Vec<u8>,
    /// e.g. `image/jpeg`; sniffed from the bytes when the tag doesn't say.
    pub mime: String,
    /// ID3/FLAC picture type (3 = front cover, 0 = other).
    pub pic_type: u8,
    pub description: Option<String>,
}

impl Artwork {
    /// A front cover from raw image bytes (type sniffed from the content).
    pub fn front_cover(data: Vec<u8>) -> Self {
        let mime = sniff_mime(&data).unwrap_or("application/octet-stream").to_string();
        Artwork { data, mime, pic_type: 3, description: None }
    }

    pub fn is_front(&self) -> bool {
        self.pic_type == 3
    }

    /// File extension for the image type (`jpg`, `png`, …).
    pub fn extension(&self) -> &'static str {
        match self.mime.as_str() {
            "image/png" => "png",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            "image/tiff" => "tif",
            "image/webp" => "webp",
            _ => "jpg",
        }
    }

    fn from_picture(p: &Picture) -> Self {
        let data = p.data().to_vec();
        let mime = p
            .mime_type()
            .map(|m| m.as_str().to_string())
            .filter(|m| m.starts_with("image/"))
            .or_else(|| sniff_mime(&data).map(str::to_string))
            .unwrap_or_else(|| "image/jpeg".into());
        Artwork { data, mime, pic_type: p.pic_type().as_u8(), description: p.description().map(str::to_string) }
    }

    pub(crate) fn to_picture(&self, pic_type: PictureType) -> Picture {
        let mime = sniff_mime(&self.data).unwrap_or(self.mime.as_str());
        Picture::new_unchecked(pic_type, Some(MimeType::from_str(mime)), self.description.clone(), self.data.clone())
    }
}

/// Image type from magic bytes.
pub fn sniff_mime(d: &[u8]) -> Option<&'static str> {
    Some(match d {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'B', b'M', ..] => "image/bmp",
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => "image/tiff",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        _ => return None,
    })
}

/// APEv2 cover items still in generic form (lofty leaves them as binary
/// items keyed `Cover Art (…)`).
pub(crate) fn ape_cover_items(t: &Tag) -> impl Iterator<Item = (&str, &[u8])> {
    t.items().filter_map(|i| match (i.key(), i.value()) {
        (ItemKey::Unknown(k), ItemValue::Binary(b)) if k.to_ascii_lowercase().starts_with("cover art") => {
            Some((k.as_str(), b.as_slice()))
        }
        _ => None,
    })
}

/// All embedded pictures, in tag order.
pub fn read_pictures(path: &Path) -> Result<Vec<Artwork>, Error> {
    let f = lofty::read_from_path(path)?;
    let mut out = Vec::new();
    for t in f.tags() {
        out.extend(t.pictures().iter().map(Artwork::from_picture));
        for (k, b) in ape_cover_items(t) {
            if let Ok(p) = Picture::from_ape_bytes(k, b) {
                out.push(Artwork::from_picture(&p));
            }
        }
    }
    Ok(out)
}

/// The front cover if there is one, else the first picture.
pub fn read_front_cover(path: &Path) -> Result<Option<Artwork>, Error> {
    let mut pics = read_pictures(path)?;
    let i = pics.iter().position(Artwork::is_front).unwrap_or(0);
    Ok((i < pics.len()).then(|| pics.swap_remove(i)))
}

/// Save the front cover to `dest`. If `dest` has no extension one is added
/// from the image type. Returns the written path, or `None` if the file has
/// no artwork.
pub fn extract_front_cover(path: &Path, dest: &Path) -> Result<Option<PathBuf>, Error> {
    let Some(a) = read_front_cover(path)? else { return Ok(None) };
    let dest = if dest.extension().is_none() { dest.with_extension(a.extension()) } else { dest.to_path_buf() };
    if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&dest, &a.data)?;
    Ok(Some(dest))
}

/// Embed `art` as the front cover, replacing any existing front cover.
pub fn set_front_cover(path: &Path, art: Artwork) -> Result<(), Error> {
    write(path, &TagEdit { front_cover: Some(Some(art)), ..Default::default() })
}

/// Remove the embedded front cover (all `covr` images for MP4).
pub fn remove_front_cover(path: &Path) -> Result<(), Error> {
    write(path, &TagEdit { front_cover: Some(None), ..Default::default() })
}

/// Front-cover edit on a generic tag (ID3v2, MP4). `all` = the format has
/// no picture types, so every picture counts as the cover.
pub(crate) fn apply_generic_front(g: &mut Tag, edit: &Option<Option<Artwork>>, all: bool) {
    let Some(edit) = edit else { return };
    if all {
        while !g.pictures().is_empty() {
            g.remove_picture(0);
        }
    } else {
        g.remove_picture_type(PictureType::CoverFront);
    }
    if let Some(a) = edit {
        g.push_picture(a.to_picture(PictureType::CoverFront));
    }
}

pub(crate) fn apply_vorbis_front(pics: &mut Vec<(Picture, PictureInformation)>, edit: &Option<Option<Artwork>>) {
    let Some(edit) = edit else { return };
    pics.retain(|(p, _)| p.pic_type() != PictureType::CoverFront);
    if let Some(a) = edit {
        let p = a.to_picture(PictureType::CoverFront);
        let info = crate::native::pic_info(&p);
        pics.insert(0, (p, info));
    }
}

pub(crate) fn remove_ape_front_generic(g: &mut Tag) {
    g.retain(|i| !matches!(i.key(), ItemKey::Unknown(k) if k.eq_ignore_ascii_case(APE_FRONT)));
}

pub(crate) fn insert_ape_front(t: &mut ApeTag, a: &Artwork) -> Result<(), Error> {
    let p = a.to_picture(PictureType::CoverFront);
    let item = ApeItem::new(APE_FRONT.to_string(), ItemValue::Binary(p.as_ape_bytes()))?;
    t.insert(item);
    Ok(())
}
