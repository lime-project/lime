//! Format-native tag access. Edits go through lofty's split/merge so frames
//! and atoms Lime doesn't know about survive a rewrite untouched.

use crate::Error;
use lofty::ape::ApeTag;
use lofty::config::{ParseOptions, ParsingMode, WriteOptions as LoftyWriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::id3::v2::{Frame, Id3v2Tag, Id3v2Version, PopularimeterFrame};
use lofty::mp4::Ilst;
use lofty::ogg::{OggPictureStorage, VorbisComments};
use lofty::picture::{Picture, PictureInformation};
use lofty::prelude::TagExt;
use lofty::tag::{Tag, TagType};
use std::path::Path;

/// The tag Lime reads and writes for a file type.
pub(crate) enum Native {
    /// MP3, AAC (ADTS), WAV (`ID3 ` chunk), AIFF (`ID3 ` chunk).
    Id3(Id3v2Tag),
    /// FLAC, Ogg Vorbis, Opus, Speex. FLAC PICTURE blocks are carried in
    /// the comment's picture list (lofty writes them back as blocks).
    Vorbis(VorbisComments),
    /// MP4/M4A `ilst`.
    Ilst(Ilst),
    /// APEv2: Monkey's Audio, WavPack, Musepack.
    Ape(ApeTag),
}

impl Native {
    pub fn tag_type(&self) -> TagType {
        match self {
            Native::Id3(_) => TagType::Id3v2,
            Native::Vorbis(_) => TagType::VorbisComments,
            Native::Ilst(_) => TagType::Mp4Ilst,
            Native::Ape(_) => TagType::Ape,
        }
    }

    pub fn save(&self, path: &Path, opts: LoftyWriteOptions) -> Result<(), Error> {
        match self {
            Native::Id3(t) => t.save_to_path(path, opts)?,
            Native::Vorbis(t) => t.save_to_path(path, opts)?,
            Native::Ilst(t) => t.save_to_path(path, opts)?,
            Native::Ape(t) => t.save_to_path(path, opts)?,
        }
        Ok(())
    }
}

pub(crate) fn file_type(path: &Path) -> Result<FileType, Error> {
    lofty::probe::Probe::open(path)?
        .guess_file_type()?
        .file_type()
        .ok_or_else(|| Error::Unsupported(path.display().to_string()))
}

/// Load the native tag of `path`. When the file has no tag of the native
/// type yet, one is seeded from whatever other tag it has (ID3v1, RIFF INFO,
/// AIFF text chunks…) so a first edit doesn't hide existing metadata.
pub(crate) fn load(path: &Path) -> Result<Native, Error> {
    let ft = file_type(path)?;
    match load_with(path, ft, ParseOptions::new().read_properties(false)) {
        Ok(n) => Ok(n),
        Err(_) => load_with(path, ft, ParseOptions::new().read_properties(false).parsing_mode(ParsingMode::Relaxed)),
    }
}

fn load_with(path: &Path, ft: FileType, opts: ParseOptions) -> Result<Native, Error> {
    use lofty::{aac::AacFile, ape::ApeFile, flac::FlacFile, iff::aiff::AiffFile, iff::wav::WavFile};
    use lofty::{mp4::Mp4File, mpeg::MpegFile, musepack::MpcFile, ogg::OpusFile, ogg::SpeexFile, ogg::VorbisFile};
    use lofty::wavpack::WavPackFile;
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let seed = |tt: TagType| -> Result<Tag, Error> {
        let tf = lofty::probe::Probe::open(path)?.options(opts).guess_file_type()?.read()?;
        let mut t = tf.first_tag().cloned().unwrap_or_else(|| Tag::new(tt));
        t.re_map(tt);
        Ok(t)
    };
    macro_rules! id3 {
        ($t:ty) => {{
            let file = <$t>::read_from(&mut f, opts)?;
            match file.id3v2() {
                Some(t) => Native::Id3(t.clone()),
                None => Native::Id3(Id3v2Tag::from(seed(TagType::Id3v2)?)),
            }
        }};
    }
    macro_rules! ape {
        ($t:ty) => {{
            let file = <$t>::read_from(&mut f, opts)?;
            match file.ape() {
                Some(t) => Native::Ape(t.clone()),
                None => Native::Ape(ApeTag::from(seed(TagType::Ape)?)),
            }
        }};
    }
    Ok(match ft {
        FileType::Mpeg => id3!(MpegFile),
        FileType::Aac => id3!(AacFile),
        FileType::Wav => id3!(WavFile),
        FileType::Aiff => id3!(AiffFile),
        FileType::Ape => ape!(ApeFile),
        FileType::WavPack => ape!(WavPackFile),
        FileType::Mpc => ape!(MpcFile),
        FileType::Flac => {
            let file = FlacFile::read_from(&mut f, opts)?;
            let mut vc = match file.vorbis_comments() {
                Some(t) => t.clone(),
                None => VorbisComments::from(seed(TagType::VorbisComments)?),
            };
            for (pic, info) in file.pictures() {
                vc.insert_picture(pic.clone(), Some(*info))?;
            }
            Native::Vorbis(vc)
        }
        FileType::Opus => Native::Vorbis(OpusFile::read_from(&mut f, opts)?.vorbis_comments().clone()),
        FileType::Vorbis => Native::Vorbis(VorbisFile::read_from(&mut f, opts)?.vorbis_comments().clone()),
        FileType::Speex => Native::Vorbis(SpeexFile::read_from(&mut f, opts)?.vorbis_comments().clone()),
        FileType::Mp4 => {
            let file = Mp4File::read_from(&mut f, opts)?;
            match file.ilst() {
                Some(t) => Native::Ilst(t.clone()),
                None => Native::Ilst(Ilst::from(seed(TagType::Mp4Ilst)?)),
            }
        }
        other => return Err(Error::Unsupported(format!("{other:?}"))),
    })
}

pub(crate) fn original_id3_version(n: &Native) -> Option<Id3v2Version> {
    match n {
        Native::Id3(t) => Some(t.original_version()),
        _ => None,
    }
}

/// Email of the POPM frame Lime writes; Windows Explorer and WMP read it.
pub(crate) const POPM_EMAIL: &str = "Windows Media Player 9 Series";

/// 0–100 → POPM byte on the Windows Media Player scale (whole stars).
pub(crate) fn rating_to_popm(r: u8) -> u8 {
    match (r.min(100) as u32 + 10) / 20 {
        0 => 0,
        1 => 1,
        2 => 64,
        3 => 128,
        4 => 196,
        _ => 255,
    }
}

pub(crate) fn popm_to_rating(b: u8) -> u8 {
    match b {
        0 => 0,
        1..=31 => 20,
        32..=95 => 40,
        96..=159 => 60,
        160..=223 => 80,
        _ => 100,
    }
}

/// Rating from POPM frames, preferring Lime's/WMP's own frame.
pub(crate) fn popm_rating(t: &Id3v2Tag) -> Option<u8> {
    let frames: Vec<&PopularimeterFrame<'_>> = t
        .into_iter()
        .filter_map(|f| match f {
            Frame::Popularimeter(p) => Some(p),
            _ => None,
        })
        .collect();
    let pick = frames.iter().find(|p| p.email == POPM_EMAIL).or_else(|| frames.first())?;
    Some(popm_to_rating(pick.rating))
}

pub(crate) fn set_popm(t: &mut Id3v2Tag, rating: Option<u8>) {
    // Keep other applications' POPM frames (they may carry play counters)
    // and replace ours; clearing the rating zeroes theirs too so the file
    // reads back as unrated.
    let rating = rating.filter(|r| *r > 0);
    let mut counter = 0;
    let mut others = Vec::new();
    t.retain(|f| match f {
        Frame::Popularimeter(p) => {
            if p.email == POPM_EMAIL {
                counter = p.counter;
            } else {
                others.push(PopularimeterFrame::new(p.email.clone(), p.rating, p.counter));
            }
            false
        }
        _ => true,
    });
    for mut p in others {
        if rating.is_none() {
            p.rating = 0;
        }
        t.insert(Frame::Popularimeter(p));
    }
    if let Some(r) = rating {
        t.insert(Frame::Popularimeter(PopularimeterFrame::new(POPM_EMAIL.to_string(), rating_to_popm(r), counter)));
    }
}

/// Picture info for Vorbis/FLAC storage; falls back to zeroed info for
/// formats lofty can't measure (it then still embeds the bytes).
pub(crate) fn pic_info(p: &Picture) -> PictureInformation {
    PictureInformation::from_picture(p).unwrap_or_default()
}
