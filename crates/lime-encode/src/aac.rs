//! AAC-LC encoding through the Windows Media Foundation AAC encoder MFT
//! (ships with Windows; licensed by Microsoft). We drive the transform
//! directly and mux the raw access units ourselves, so priming/padding are
//! known exactly and written as `iTunSMPB`.
//!
//! Encoder constraints (Microsoft docs, verified by `probe_bitrates`):
//! 16-bit PCM input, 44.1 or 48 kHz, 1 or 2 channels, 96/128/160/192 kbps.

#![allow(non_upper_case_globals)]

use crate::Error;
use std::mem::ManuallyDrop;
use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// CLSID_AACMFTEncoder {93AF0C51-2275-45d2-A35B-F2BA21CAED00}.
const CLSID_AACMFTEncoder: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);
const MFT_SET_TYPE_TEST_ONLY: u32 = 1;

/// Samples per AAC access unit.
pub const AAC_FRAME: u32 = 1024;

fn werr(ctx: &str, e: windows::core::Error) -> Error {
    Error::Encode(format!("Media Foundation {ctx}: {e}"))
}

/// Per-thread COM + Media Foundation lifetime.
struct MfGuard {
    co: bool,
}

impl MfGuard {
    fn new() -> Result<Self, Error> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let co = hr.is_ok(); // S_OK / S_FALSE need a matching uninit
            MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| werr("startup", e))?;
            Ok(Self { co })
        }
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.co {
                CoUninitialize();
            }
        }
    }
}

fn output_type(rate: u32, ch: u32, kbps: u32) -> Result<IMFMediaType, windows::core::Error> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, kbps * 1000 / 8)?;
        t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // raw access units
        t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        Ok(t)
    }
}

fn input_type(rate: u32, ch: u32) -> Result<IMFMediaType, windows::core::Error> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2 * ch)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 2 * ch * rate)?;
        Ok(t)
    }
}

fn create_mft() -> Result<IMFTransform, Error> {
    unsafe { CoCreateInstance(&CLSID_AACMFTEncoder, None, CLSCTX_INPROC_SERVER).map_err(|e| werr("AAC encoder unavailable", e)) }
}

/// Bitrates (kbps) the installed encoder accepts for 44.1 kHz stereo.
pub fn probe_bitrates() -> Result<Vec<u32>, Error> {
    let _g = MfGuard::new()?;
    let mft = create_mft()?;
    let mut ok = Vec::new();
    for kbps in (8..=320).step_by(8) {
        let t = output_type(44100, 2, kbps).map_err(|e| werr("media type", e))?;
        if unsafe { mft.SetOutputType(0, &t, MFT_SET_TYPE_TEST_ONLY) }.is_ok() {
            ok.push(kbps);
        }
    }
    Ok(ok)
}

pub struct AacEncoder {
    mft: IMFTransform,
    out_info: MFT_OUTPUT_STREAM_INFO,
    asc: Vec<u8>,
    rate: u32,
    ch: u32,
    frames_in: u64,
    primed: bool,
    bytes: Vec<u8>,
    // Declared last: dropped after the MFT is released.
    _mf: MfGuard,
}

impl AacEncoder {
    pub fn new(rate: u32, ch: u32, kbps: u32) -> Result<Self, Error> {
        let mf = MfGuard::new()?;
        let mft = create_mft()?;
        unsafe {
            let ot = output_type(rate, ch, kbps).map_err(|e| werr("media type", e))?;
            mft.SetOutputType(0, &ot, 0).map_err(|e| Error::Encode(format!("AAC encoder rejected {rate} Hz/{ch} ch/{kbps} kbps: {e}")))?;
            let it = input_type(rate, ch).map_err(|e| werr("media type", e))?;
            mft.SetInputType(0, &it, 0).map_err(|e| werr("input type", e))?;
            let cur = mft.GetOutputCurrentType(0).map_err(|e| werr("output type", e))?;
            let n = cur.GetBlobSize(&MF_MT_USER_DATA).map_err(|e| werr("user data", e))? as usize;
            let mut ud = vec![0u8; n];
            cur.GetBlob(&MF_MT_USER_DATA, &mut ud, None).map_err(|e| werr("user data", e))?;
            // HEAACWAVEINFO tail (12 bytes) then AudioSpecificConfig.
            if ud.len() < 14 {
                return Err(Error::Encode("AAC encoder returned no AudioSpecificConfig".into()));
            }
            let asc = ud[12..].to_vec();
            let out_info = mft.GetOutputStreamInfo(0).map_err(|e| werr("stream info", e))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| werr("begin", e))?;
            Ok(Self { mft, out_info, asc, rate, ch, frames_in: 0, primed: false, bytes: Vec::new(), _mf: mf })
        }
    }

    pub fn asc(&self) -> &[u8] {
        &self.asc
    }

    /// Feed interleaved 16-bit samples; `sink` gets each access unit.
    pub fn push(&mut self, pcm: &[i32], sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        if !self.primed {
            self.primed = true;
            let zeros = vec![0i32; ENCODER_DELAY as usize * self.ch as usize];
            self.push_raw(&zeros, sink)?;
        }
        self.push_raw(pcm, sink)
    }

    fn push_raw(&mut self, pcm: &[i32], sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        for chunk in pcm.chunks(AAC_FRAME as usize * 8 * self.ch as usize) {
            self.bytes.clear();
            for &s in chunk {
                self.bytes.extend_from_slice(&(s as i16).to_le_bytes());
            }
            let frames = (chunk.len() / self.ch as usize) as u64;
            unsafe {
                let buf = MFCreateMemoryBuffer(self.bytes.len() as u32).map_err(|e| werr("buffer", e))?;
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None).map_err(|e| werr("lock", e))?;
                std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), p, self.bytes.len());
                buf.Unlock().map_err(|e| werr("unlock", e))?;
                buf.SetCurrentLength(self.bytes.len() as u32).map_err(|e| werr("length", e))?;
                let sample = MFCreateSample().map_err(|e| werr("sample", e))?;
                sample.AddBuffer(&buf).map_err(|e| werr("sample", e))?;
                sample.SetSampleTime((self.frames_in as i64 * 10_000_000) / self.rate as i64).map_err(|e| werr("time", e))?;
                sample.SetSampleDuration((frames as i64 * 10_000_000) / self.rate as i64).map_err(|e| werr("time", e))?;
                loop {
                    match self.mft.ProcessInput(0, &sample, 0) {
                        Ok(()) => break,
                        Err(e) if e.code() == MF_E_NOTACCEPTING => self.drain(sink)?,
                        Err(e) => return Err(werr("encode", e)),
                    }
                }
            }
            self.frames_in += frames;
            self.drain(sink)?;
        }
        Ok(())
    }

    /// Flush the encoder's tail.
    pub fn finish(&mut self, sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        let zeros = vec![0i32; TAIL_FLUSH * self.ch as usize];
        self.push(&zeros, sink)?;
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0).map_err(|e| werr("eos", e))?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| werr("drain", e))?;
        }
        self.drain(sink)
    }

    fn drain(&mut self, sink: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
        let provides = self.out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
        loop {
            unsafe {
                let own = if provides {
                    None
                } else {
                    let s = MFCreateSample().map_err(|e| werr("sample", e))?;
                    let b = MFCreateMemoryBuffer(self.out_info.cbSize.max(8192)).map_err(|e| werr("buffer", e))?;
                    s.AddBuffer(&b).map_err(|e| werr("sample", e))?;
                    Some(s)
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut out, &mut status);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(werr("encode output", e)),
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer().map_err(|e| werr("buffer", e))?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len)).map_err(|e| werr("lock", e))?;
                let data = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock().map_err(|e| werr("unlock", e))?;
                if !data.is_empty() {
                    sink(&data)?;
                }
            }
        }
    }
}

/// Priming frames before the first real sample in the decoded stream.
///
/// The Media Foundation encoder itself adds no priming (decoder output k ==
/// input k), so its first ~700 decoded samples are an MDCT fade-in. We
/// prepend this much silence instead — Apple's conventional 2112 — so every
/// real sample decodes cleanly and gapless joins stay seamless. Verified by
/// the `aac_encoder_delay` and `aac_head_and_tail_clean` tests.
pub const ENCODER_DELAY: u32 = 2112;

/// Silence appended before draining so the last real samples get their
/// overlapping successor frame (clean tail).
const TAIL_FLUSH: usize = 1024;
