//! AAC-LC encoding through Apple's AAC encoder (AudioToolbox
//! `AudioConverter`, part of macOS). Same interface as the Windows module
//! (`aac.rs`): raw access units out, muxed by us, so priming and padding are
//! known exactly and written as `iTunSMPB`.
//!
//! Unlike Media Foundation, Apple's encoder primes the stream itself: the
//! decoded output starts with [`ENCODER_DELAY`] frames of priming
//! (`kAudioConverterPrimeInfo`), so no silence is prepended here.

#![allow(non_upper_case_globals, non_snake_case)]

use crate::Error;
use std::ffi::c_void;
use std::ptr::{null_mut, NonNull};

/// Samples per AAC access unit.
pub const AAC_FRAME: u32 = 1024;

/// Priming frames before the first real sample in the decoded stream
/// (Apple's `leadingFrames`, checked in [`AacEncoder::new`]).
pub const ENCODER_DELAY: u32 = 2112;

// ------------------------------------------------------------------ FFI ---

type OSStatus = i32;
type AudioConverterRef = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct AudioStreamBasicDescription {
    mSampleRate: f64,
    mFormatID: u32,
    mFormatFlags: u32,
    mBytesPerPacket: u32,
    mFramesPerPacket: u32,
    mBytesPerFrame: u32,
    mChannelsPerFrame: u32,
    mBitsPerChannel: u32,
    mReserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    mNumberChannels: u32,
    mDataByteSize: u32,
    mData: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    mNumberBuffers: u32,
    mBuffers: [AudioBuffer; 1],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AudioStreamPacketDescription {
    mStartOffset: i64,
    mVariableFramesInPacket: u32,
    mDataByteSize: u32,
}

#[repr(C)]
#[derive(Default)]
struct AudioConverterPrimeInfo {
    leadingFrames: u32,
    trailingFrames: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AudioValueRange {
    mMinimum: f64,
    mMaximum: f64,
}

type InputProc = unsafe extern "C" fn(AudioConverterRef, *mut u32, *mut AudioBufferList, *mut *mut AudioStreamPacketDescription, *mut c_void) -> OSStatus;

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioConverterNew(src: *const AudioStreamBasicDescription, dst: *const AudioStreamBasicDescription, out: *mut AudioConverterRef) -> OSStatus;
    fn AudioConverterDispose(c: AudioConverterRef) -> OSStatus;
    fn AudioConverterSetProperty(c: AudioConverterRef, id: u32, size: u32, data: *const c_void) -> OSStatus;
    fn AudioConverterGetProperty(c: AudioConverterRef, id: u32, size: *mut u32, data: *mut c_void) -> OSStatus;
    fn AudioConverterGetPropertyInfo(c: AudioConverterRef, id: u32, size: *mut u32, writable: *mut u8) -> OSStatus;
    fn AudioConverterFillComplexBuffer(
        c: AudioConverterRef,
        input: InputProc,
        user: *mut c_void,
        packets: *mut u32,
        out: *mut AudioBufferList,
        descs: *mut AudioStreamPacketDescription,
    ) -> OSStatus;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const kAudioFormatLinearPCM: u32 = fourcc(b"lpcm");
const kAudioFormatMPEG4AAC: u32 = fourcc(b"aac ");
const kAudioFormatFlagIsSignedInteger: u32 = 1 << 2;
const kAudioFormatFlagIsPacked: u32 = 1 << 3;
const kMPEG4Object_AAC_LC: u32 = 2;
const kAudioConverterEncodeBitRate: u32 = fourcc(b"brat");
const kAudioConverterApplicableEncodeBitRates: u32 = fourcc(b"aebr");
const kAudioConverterCompressionMagicCookie: u32 = fourcc(b"cmgc");
const kAudioConverterPrimeInfo: u32 = fourcc(b"prim");
const kAudioConverterPropertyMaximumOutputPacketSize: u32 = fourcc(b"xops");
const kAudioConverterCodecQuality: u32 = fourcc(b"cdqu");
const kAudioConverterQuality_Max: u32 = 0x7F;
const kAudioCodecPropertyBitRateControlMode: u32 = fourcc(b"acbf");
/// Constant bitrate, like the Windows encoder: the space planner counts on
/// files being exactly bitrate × duration (average mode undershoots on easy
/// material, 76 kbps for a 96 kbps target in the tests).
const kAudioCodecBitRateControlMode_Constant: u32 = 0;

/// Returned by our input callback when the buffered PCM runs out mid-stream:
/// the converter hands back what it has and keeps its state for the next call.
const NEED_MORE: OSStatus = fourcc(b"lmor") as OSStatus;

fn oserr(ctx: &str, st: OSStatus) -> Error {
    let b = (st as u32).to_be_bytes();
    let code = if b.iter().all(|c| c.is_ascii_graphic()) { format!("'{}'", String::from_utf8_lossy(&b)) } else { st.to_string() };
    Error::Encode(format!("Apple AAC encoder: {ctx} failed ({code})"))
}

fn check(ctx: &str, st: OSStatus) -> Result<(), Error> {
    if st == 0 {
        Ok(())
    } else {
        Err(oserr(ctx, st))
    }
}

fn pcm_format(rate: u32, ch: u32) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate as f64,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 2 * ch,
        mFramesPerPacket: 1,
        mBytesPerFrame: 2 * ch,
        mChannelsPerFrame: ch,
        mBitsPerChannel: 16,
        mReserved: 0,
    }
}

fn aac_format(rate: u32, ch: u32) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate as f64,
        mFormatID: kAudioFormatMPEG4AAC,
        mFormatFlags: kMPEG4Object_AAC_LC,
        mFramesPerPacket: AAC_FRAME,
        mChannelsPerFrame: ch,
        ..Default::default()
    }
}

/// An `AudioConverter`, disposed on drop.
struct Converter(NonNull<c_void>);

// The converter is used from one thread at a time (moved, never shared).
unsafe impl Send for Converter {}

impl Converter {
    fn new(rate: u32, ch: u32) -> Result<Self, Error> {
        let (src, dst) = (pcm_format(rate, ch), aac_format(rate, ch));
        let mut c = null_mut();
        check(&format!("opening {rate} Hz/{ch} ch"), unsafe { AudioConverterNew(&src, &dst, &mut c) })?;
        NonNull::new(c).map(Self).ok_or_else(|| Error::Encode("Apple AAC encoder: no converter".into()))
    }

    fn raw(&self) -> AudioConverterRef {
        self.0.as_ptr()
    }

    fn set_u32(&self, id: u32, v: u32) -> OSStatus {
        unsafe { AudioConverterSetProperty(self.raw(), id, 4, &v as *const u32 as *const c_void) }
    }

    fn get<T: Default>(&self, id: u32) -> Result<T, OSStatus> {
        let mut v = T::default();
        let mut size = std::mem::size_of::<T>() as u32;
        let st = unsafe { AudioConverterGetProperty(self.raw(), id, &mut size, &mut v as *mut T as *mut c_void) };
        if st == 0 {
            Ok(v)
        } else {
            Err(st)
        }
    }

    fn get_bytes(&self, id: u32) -> Result<Vec<u8>, OSStatus> {
        let mut size = 0u32;
        let st = unsafe { AudioConverterGetPropertyInfo(self.raw(), id, &mut size, null_mut()) };
        if st != 0 {
            return Err(st);
        }
        let mut buf = vec![0u8; size as usize];
        let st = unsafe { AudioConverterGetProperty(self.raw(), id, &mut size, buf.as_mut_ptr() as *mut c_void) };
        if st != 0 {
            return Err(st);
        }
        buf.truncate(size as usize);
        Ok(buf)
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        unsafe { AudioConverterDispose(self.raw()) };
    }
}

/// Bitrates (kbps) the encoder accepts for 44.1 kHz stereo.
pub fn probe_bitrates() -> Result<Vec<u32>, Error> {
    let c = Converter::new(44100, 2)?;
    let raw = c.get_bytes(kAudioConverterApplicableEncodeBitRates).map_err(|st| oserr("listing bitrates", st))?;
    let ranges: Vec<AudioValueRange> = raw
        .chunks_exact(16)
        .map(|b| AudioValueRange { mMinimum: f64::from_ne_bytes(b[..8].try_into().unwrap()), mMaximum: f64::from_ne_bytes(b[8..].try_into().unwrap()) })
        .collect();
    Ok((8..=320).step_by(8).filter(|k| ranges.iter().any(|r| (r.mMinimum..=r.mMaximum).contains(&(*k as f64 * 1000.0)))).collect())
}

// -------------------------------------------------------------- encoder ---

/// PCM waiting for the converter, read by [`input_proc`].
struct Feed {
    ch: usize,
    pending: Vec<i16>,
    /// Read position in `pending` (compacted now and then).
    pos: usize,
    /// The block handed to the converter; must stay valid until the next
    /// callback, so it lives here.
    inflight: Vec<i16>,
    eof: bool,
}

unsafe extern "C" fn input_proc(
    _c: AudioConverterRef,
    packets: *mut u32,
    data: *mut AudioBufferList,
    _descs: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY: `user` is the `Feed` boxed by the encoder that called
    // `AudioConverterFillComplexBuffer`; `data` has one buffer (interleaved).
    let feed = unsafe { &mut *(user as *mut Feed) };
    let buf = unsafe { &mut (*data).mBuffers[0] };
    let avail = feed.pending.len() - feed.pos;
    if avail == 0 {
        unsafe { *packets = 0 };
        buf.mDataByteSize = 0;
        buf.mData = null_mut();
        return if feed.eof { 0 } else { NEED_MORE };
    }
    let want = (unsafe { *packets } as usize).max(1) * feed.ch;
    let take = want.min(avail) / feed.ch * feed.ch;
    feed.inflight.clear();
    feed.inflight.extend_from_slice(&feed.pending[feed.pos..feed.pos + take]);
    feed.pos += take;
    if feed.pos == feed.pending.len() {
        feed.pending.clear();
        feed.pos = 0;
    }
    buf.mNumberChannels = feed.ch as u32;
    buf.mDataByteSize = (take * 2) as u32;
    buf.mData = feed.inflight.as_mut_ptr() as *mut c_void;
    unsafe { *packets = (take / feed.ch) as u32 };
    0
}

/// Access units fetched per `AudioConverterFillComplexBuffer` call.
const BATCH: usize = 16;

pub struct AacEncoder {
    conv: Converter,
    feed: Box<Feed>,
    asc: Vec<u8>,
    out: Vec<u8>,
    descs: Vec<AudioStreamPacketDescription>,
}

impl AacEncoder {
    pub fn new(rate: u32, ch: u32, kbps: u32) -> Result<Self, Error> {
        let conv = Converter::new(rate, ch)?;
        // Quality and rate mode are preferences: keep the defaults if refused.
        let _ = conv.set_u32(kAudioConverterCodecQuality, kAudioConverterQuality_Max);
        let _ = conv.set_u32(kAudioCodecPropertyBitRateControlMode, kAudioCodecBitRateControlMode_Constant);
        let st = conv.set_u32(kAudioConverterEncodeBitRate, kbps * 1000);
        if st != 0 {
            return Err(Error::Encode(format!("AAC encoder rejected {rate} Hz/{ch} ch/{kbps} kbps ({st})")));
        }
        let prime: AudioConverterPrimeInfo = conv.get(kAudioConverterPrimeInfo).map_err(|st| oserr("reading priming", st))?;
        if prime.leadingFrames != ENCODER_DELAY {
            // The gapless info written to the file would be wrong.
            return Err(Error::Encode(format!("Apple AAC encoder primes {} frames, expected {ENCODER_DELAY}", prime.leadingFrames)));
        }
        let cookie = conv.get_bytes(kAudioConverterCompressionMagicCookie).map_err(|st| oserr("reading the stream header", st))?;
        let asc = asc_from_esds(&cookie).ok_or_else(|| Error::Encode("Apple AAC encoder returned no AudioSpecificConfig".into()))?;
        let max_packet: u32 = conv.get(kAudioConverterPropertyMaximumOutputPacketSize).unwrap_or(6144 / 8 * ch).max(1);
        Ok(Self {
            conv,
            feed: Box::new(Feed { ch: ch as usize, pending: Vec::new(), pos: 0, inflight: Vec::new(), eof: false }),
            asc,
            out: vec![0; max_packet as usize * BATCH],
            descs: vec![AudioStreamPacketDescription::default(); BATCH],
        })
    }

    pub fn asc(&self) -> &[u8] {
        &self.asc
    }

    /// Feed interleaved 16-bit samples; `sink` gets each access unit.
    pub fn push(&mut self, pcm: &[i32], sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        if self.feed.pos > 0 && self.feed.pos * 2 > self.feed.pending.len() {
            let pos = self.feed.pos;
            self.feed.pending.drain(..pos);
            self.feed.pos = 0;
        }
        self.feed.pending.extend(pcm.iter().map(|&s| s as i16));
        // Let the converter work once a few frames are queued.
        if self.feed.pending.len() - self.feed.pos >= AAC_FRAME as usize * 4 * self.feed.ch {
            self.pump(sink)?;
        }
        Ok(())
    }

    /// Flush the encoder's tail.
    pub fn finish(&mut self, sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        self.feed.eof = true;
        self.pump(sink)
    }

    /// Pull access units until the converter needs more input (or, at the
    /// end of the stream, until it has nothing left).
    fn pump(&mut self, sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        let ch = self.feed.ch as u32;
        loop {
            let mut n = BATCH as u32;
            let mut list = AudioBufferList {
                mNumberBuffers: 1,
                mBuffers: [AudioBuffer { mNumberChannels: ch, mDataByteSize: self.out.len() as u32, mData: self.out.as_mut_ptr() as *mut c_void }],
            };
            let feed: *mut Feed = &mut *self.feed;
            // SAFETY: `feed`, `out` and `descs` outlive the call; the callback
            // only touches `feed`.
            let st = unsafe { AudioConverterFillComplexBuffer(self.conv.raw(), input_proc, feed as *mut c_void, &mut n, &mut list, self.descs.as_mut_ptr()) };
            if st != 0 && st != NEED_MORE {
                return Err(oserr("encoding", st));
            }
            for d in &self.descs[..n as usize] {
                let start = d.mStartOffset as usize;
                let end = start + d.mDataByteSize as usize;
                if end > self.out.len() {
                    return Err(Error::Encode("Apple AAC encoder: packet out of range".into()));
                }
                sink(&self.out[start..end])?;
            }
            if st == NEED_MORE || n == 0 {
                return Ok(());
            }
        }
    }
}

/// The AudioSpecificConfig out of an MPEG-4 ES descriptor (the magic cookie
/// Apple's encoder returns): ES_Descriptor (tag 3) > DecoderConfigDescriptor
/// (tag 4) > DecoderSpecificInfo (tag 5).
fn asc_from_esds(b: &[u8]) -> Option<Vec<u8>> {
    // Some encoders return the bare AudioSpecificConfig.
    if !b.is_empty() && b[0] != 0x03 && b.len() <= 8 {
        return Some(b.to_vec());
    }
    let mut i = 0;
    let read_len = |i: &mut usize| -> Option<usize> {
        let mut len = 0usize;
        for _ in 0..4 {
            let c = *b.get(*i)?;
            *i += 1;
            len = len << 7 | (c & 0x7f) as usize;
            if c & 0x80 == 0 {
                return Some(len);
            }
        }
        Some(len)
    };
    while i < b.len() {
        let tag = b[i];
        i += 1;
        let len = read_len(&mut i)?;
        match tag {
            0x03 => {
                // ES_ID (2 bytes), flags, then optional fields.
                let flags = *b.get(i + 2)?;
                i += 3;
                if flags & 0x80 != 0 {
                    i += 2; // dependsOn_ES_ID
                }
                if flags & 0x40 != 0 {
                    i += 1 + *b.get(i)? as usize; // URL
                }
                if flags & 0x20 != 0 {
                    i += 2; // OCR_ES_Id
                }
            }
            // objectTypeIndication, streamType, bufferSize (3), maxBitrate, avgBitrate.
            0x04 => i += 13,
            0x05 => return b.get(i..i + len).map(<[u8]>::to_vec),
            _ => i += len,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esds_parsing() {
        // ES_Descriptor > DecoderConfig > DecoderSpecificInfo "12 10" (LC, 44.1 kHz, stereo).
        let esds = [0x03, 0x19, 0x00, 0x00, 0x00, 0x04, 0x11, 0x40, 0x15, 0x00, 0x18, 0x00, 0x00, 0x02, 0xee, 0x00, 0x00, 0x02, 0xee, 0x00, 0x05, 0x02, 0x12, 0x10, 0x06, 0x01, 0x02];
        assert_eq!(asc_from_esds(&esds), Some(vec![0x12, 0x10]));
        // Long-form lengths (0x80 0x80 0x80 n).
        let long = [0x03, 0x80, 0x80, 0x80, 0x22, 0x00, 0x00, 0x00, 0x04, 0x80, 0x80, 0x80, 0x14, 0x40, 0x15, 0, 0x18, 0, 0, 2, 0xee, 0, 0, 2, 0xee, 0, 0x05, 0x80, 0x80, 0x80, 0x02, 0x11, 0x90];
        assert_eq!(asc_from_esds(&long), Some(vec![0x11, 0x90]));
        assert_eq!(asc_from_esds(&[0x12, 0x10]), Some(vec![0x12, 0x10]));
        assert_eq!(asc_from_esds(&[0x03, 0x05, 0, 0, 0]), None);
    }

    #[test]
    fn encoder_opens_with_lc_config() {
        let enc = AacEncoder::new(44100, 2, 192).unwrap();
        // AAC-LC (object type 2), 44.1 kHz (index 4), 2 channels.
        assert_eq!(&enc.asc()[..2], &[0x12, 0x10]);
    }
}
