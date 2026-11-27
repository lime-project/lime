//! Windows drive implementation via `IOCTL_SCSI_PASS_THROUGH_DIRECT`.
//!
//! Only standard MMC commands are used (spec 01 §2 "Lime decision"):
//! INQUIRY, MODE SENSE(10) page 2Ah, READ TOC/PMA/ATIP (formats 0, 1, 5),
//! READ CD (BEh: CD-DA, user data, optional C2 error bits, optional raw
//! P-W sub-channel), READ SUB-CHANNEL (MCN / ISRC), READ(10) with FUA and
//! transfer length 0 (cache flush), SET CD SPEED, PREVENT/ALLOW MEDIUM
//! REMOVAL and START STOP UNIT.
//!
//! This module cannot be exercised by the test-suite (no drive); it is kept
//! small and every buffer size / offset is derived from the MMC layouts.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ffi::c_void;
use std::mem::{offset_of, size_of};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDrives, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::drive::{q_from_raw_pw, AudioRead, CdDrive, DriveCapabilities, DriveError, DriveFeatures, DriveInfo, ReadSpeed};
use crate::toc::{Toc, TocTrack, BYTES_PER_SECTOR, C2_BYTES_PER_SECTOR};

const IOCTL_SCSI_PASS_THROUGH_DIRECT: u32 = 0x0004_D014;
const SCSI_IOCTL_DATA_IN: u8 = 1;
const SCSI_IOCTL_DATA_UNSPECIFIED: u8 = 2;
const DRIVE_CDROM: u32 = 5;
/// Conservative per-command transfer limit (many adapters cap at 64 KiB).
const MAX_TRANSFER: usize = 65_536;
const TIMEOUT_SECS: u32 = 30;

/// Mirrors `SCSI_PASS_THROUGH_DIRECT` from ntddscsi.h (same field order, so
/// `repr(C)` yields the SDK layout on both x86 and x64).
#[repr(C)]
struct ScsiPassThroughDirect {
    length: u16,
    scsi_status: u8,
    path_id: u8,
    target_id: u8,
    lun: u8,
    cdb_length: u8,
    sense_info_length: u8,
    data_in: u8,
    data_transfer_length: u32,
    timeout_value: u32,
    data_buffer: *mut c_void,
    sense_info_offset: u32,
    cdb: [u8; 16],
}

#[repr(C)]
struct SptdWithSense {
    sptd: ScsiPassThroughDirect,
    sense: [u8; 32],
}

/// Page-aligned buffer (satisfies any adapter alignment mask).
struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl AlignedBuf {
    fn new(len: usize) -> AlignedBuf {
        let layout = Layout::from_size_align(len.max(1), 4096).expect("valid layout");
        // SAFETY: layout has non-zero size.
        let ptr = unsafe { alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "allocation failed");
        AlignedBuf { ptr, layout }
    }
    fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.layout.size());
        // SAFETY: ptr is valid for layout.size() bytes and uniquely borrowed.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated with the same layout.
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

enum Dir {
    In,
    None,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Device paths (`\\.\X:`) of all optical drives.
pub fn list_drives() -> Vec<String> {
    // SAFETY: plain Win32 calls with valid NUL-terminated strings.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = (b'A' + i) as char;
            let root = wide(&format!("{letter}:\\"));
            let ty = unsafe { GetDriveTypeW(root.as_ptr()) };
            (ty == DRIVE_CDROM).then(|| format!("\\\\.\\{letter}:"))
        })
        .collect()
}

/// A real optical drive.
pub struct WinCdDrive {
    handle: HANDLE,
    info: DriveInfo,
}

// The handle is only used through &mut self.
unsafe impl Send for WinCdDrive {}

impl Drop for WinCdDrive {
    fn drop(&mut self) {
        // SAFETY: handle came from CreateFileW and is closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn ascii(b: &[u8]) -> String {
    b.iter().map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { ' ' }).collect::<String>().trim().to_string()
}

impl WinCdDrive {
    /// Open a drive by path (`\\.\E:`, or `E:` / `E`).
    pub fn open(path: &str) -> Result<WinCdDrive, DriveError> {
        let path = match path.trim_end_matches(['\\', ':']) {
            p if p.len() == 1 => format!("\\\\.\\{p}:"),
            _ => path.to_string(),
        };
        let w = wide(&path);
        // SAFETY: valid NUL-terminated path; null security attributes/template.
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut d = WinCdDrive { handle, info: DriveInfo { path: path.clone(), ..Default::default() } };
        let mut inq = [0u8; 36];
        d.exec(&[0x12, 0, 0, 0, 36, 0], Dir::In, &mut inq)?;
        d.info.vendor = ascii(&inq[8..16]);
        d.info.product = ascii(&inq[16..32]);
        d.info.revision = ascii(&inq[32..36]);
        Ok(d)
    }

    /// Execute one data-in (or no-data) CDB through an aligned bounce buffer.
    /// Returns the number of bytes transferred.
    fn exec(&mut self, cdb: &[u8], dir: Dir, data: &mut [u8]) -> Result<usize, DriveError> {
        let len = data.len();
        let mut buf = AlignedBuf::new(len);
        let mut cdb16 = [0u8; 16];
        cdb16[..cdb.len()].copy_from_slice(cdb);
        let mut s = SptdWithSense {
            sptd: ScsiPassThroughDirect {
                length: size_of::<ScsiPassThroughDirect>() as u16,
                scsi_status: 0,
                path_id: 0,
                target_id: 0,
                lun: 0,
                cdb_length: cdb.len() as u8,
                sense_info_length: 32,
                data_in: match dir {
                    Dir::In => SCSI_IOCTL_DATA_IN,
                    Dir::None => SCSI_IOCTL_DATA_UNSPECIFIED,
                },
                data_transfer_length: len as u32,
                timeout_value: TIMEOUT_SECS,
                data_buffer: if len == 0 { std::ptr::null_mut() } else { buf.ptr as *mut c_void },
                sense_info_offset: offset_of!(SptdWithSense, sense) as u32,
                cdb: cdb16,
            },
            sense: [0; 32],
        };
        let mut returned = 0u32;
        let sz = size_of::<SptdWithSense>() as u32;
        let p = &mut s as *mut SptdWithSense as *mut c_void;
        // SAFETY: `s` and `buf` outlive the synchronous call; sizes are exact.
        let ok = unsafe { DeviceIoControl(self.handle, IOCTL_SCSI_PASS_THROUGH_DIRECT, p, sz, p, sz, &mut returned, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if s.sptd.scsi_status != 0 {
            let sense = &s.sense;
            let (key, asc, ascq) = if sense[0] & 0x7F == 0x72 || sense[0] & 0x7F == 0x73 {
                (sense[1] & 0x0F, sense[2], sense[3]) // descriptor format
            } else {
                (sense[2] & 0x0F, sense[12], sense[13]) // fixed format
            };
            return Err(match (key, asc) {
                (0x02, 0x3A) => DriveError::NoDisc,
                (0x05, 0x21) => DriveError::OutOfRange(i32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]])),
                (0x05, 0x20) | (0x05, 0x24) => DriveError::Unsupported("command or CDB field rejected by drive"),
                (0x03, _) => DriveError::Unreadable { lba: i32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]) },
                _ => DriveError::Sense { key, asc, ascq },
            });
        }
        let got = (s.sptd.data_transfer_length as usize).min(len);
        if matches!(dir, Dir::In) {
            data[..got].copy_from_slice(&buf.as_mut_slice(len)[..got]);
        }
        Ok(got)
    }

    /// READ CD (BEh) of `count` sectors with the given flag bytes.
    fn read_cd(&mut self, lba: i32, count: u32, byte9: u8, byte10: u8, out: &mut [u8]) -> Result<(), DriveError> {
        let l = lba.to_be_bytes();
        let n = count.to_be_bytes();
        let cdb = [0xBE, 0x04, l[0], l[1], l[2], l[3], n[1], n[2], n[3], byte9, byte10, 0];
        let got = self.exec(&cdb, Dir::In, out)?;
        if got < out.len() {
            return Err(DriveError::Other(format!("short READ CD transfer: {got} of {}", out.len())));
        }
        Ok(())
    }

    fn read_toc_raw(&mut self, format: u8, track: u8, alloc: u16) -> Result<Vec<u8>, DriveError> {
        let a = alloc.to_be_bytes();
        let mut buf = vec![0u8; alloc as usize];
        self.exec(&[0x43, 0, format, 0, 0, 0, track, a[0], a[1], 0], Dir::In, &mut buf)?;
        let len = (u16::from_be_bytes([buf[0], buf[1]]) as usize + 2).min(buf.len());
        buf.truncate(len);
        Ok(buf)
    }

    fn read_subchannel(&mut self, format: u8, track: u8) -> Result<Vec<u8>, DriveError> {
        let mut buf = vec![0u8; 24];
        self.exec(&[0x42, 0, 0x40, format, 0, 0, track, 0, 24, 0], Dir::In, &mut buf)?;
        Ok(buf)
    }
}

impl CdDrive for WinCdDrive {
    fn info(&self) -> DriveInfo {
        self.info.clone()
    }

    fn capabilities(&mut self) -> Result<DriveCapabilities, DriveError> {
        let mut buf = vec![0u8; 8 + 64];
        // MODE SENSE(10), DBD, page 2Ah (CD/DVD capabilities).
        self.exec(&[0x5A, 0x08, 0x2A, 0, 0, 0, 0, 0, buf.len() as u8, 0], Dir::In, &mut buf)?;
        let bd_len = u16::from_be_bytes([buf[6], buf[7]]) as usize;
        let p = &buf[(8 + bd_len).min(buf.len())..];
        if p.len() < 14 || p[0] & 0x3F != 0x2A {
            return Err(DriveError::Other("unexpected MODE SENSE page".into()));
        }
        let page_len = (p[1] as usize + 2).min(p.len());
        let speed = |at: usize| (page_len >= at + 2).then(|| u16::from_be_bytes([p[at], p[at + 1]])).filter(|&v| v > 0);
        Ok(DriveCapabilities {
            cdda_supported: p[5] & 0x01 != 0,
            accurate_stream: p[5] & 0x02 != 0,
            c2_pointers: p[5] & 0x10 != 0,
            isrc: p[5] & 0x20 != 0,
            upc: p[5] & 0x40 != 0,
            buffer_kib: Some(u16::from_be_bytes([p[12], p[13]]) as u32).filter(|&b| b > 0),
            max_read_kbs: speed(8),
            current_read_kbs: speed(14),
        })
    }

    fn features(&mut self) -> Result<DriveFeatures, DriveError> {
        // GET CONFIGURATION, RT = 0 (all features), starting at feature 0.
        let mut buf = vec![0u8; 2048];
        let n = buf.len() as u16;
        let a = n.to_be_bytes();
        let got = self.exec(&[0x46, 0x00, 0, 0, 0, 0, 0, a[0], a[1], 0], Dir::In, &mut buf)?;
        buf.truncate(got.max(8));
        Ok(DriveFeatures::parse(&buf))
    }

    fn media_ready(&mut self) -> Result<bool, DriveError> {
        // TEST UNIT READY.
        match self.exec(&[0x00, 0, 0, 0, 0, 0], Dir::None, &mut []) {
            Ok(_) => Ok(true),
            Err(DriveError::NoDisc) => Ok(false),
            // 02/04: becoming ready; 06/28: medium may have changed.
            Err(DriveError::Sense { key: 0x02, .. }) | Err(DriveError::Sense { key: 0x06, .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn read_toc(&mut self) -> Result<Toc, DriveError> {
        let t = self.read_toc_raw(0, 1, 804)?;
        if t.len() < 12 {
            return Err(DriveError::Other("TOC too short".into()));
        }
        // Session info (format 1): first track of the last session.
        let (last_session, first_track_last_session) = match self.read_toc_raw(1, 0, 12) {
            Ok(s) if s.len() >= 12 => (s[3], s[6]),
            _ => (1, 0),
        };
        let mut tracks = Vec::new();
        let mut leadout = None;
        for d in t[4..].chunks_exact(8) {
            let control = d[1] & 0x0F;
            let number = d[2];
            let lba = be32(&d[4..8]) as i32;
            if number == 0xAA {
                leadout = Some(lba);
            } else if (1..=99).contains(&number) {
                let session = if last_session > 1 && number >= first_track_last_session { last_session } else { 1 };
                tracks.push(TocTrack::from_control(number, lba, control, session));
            }
        }
        let leadout = leadout.ok_or_else(|| DriveError::Other("TOC without lead-out".into()))?;
        Toc::new(tracks, leadout).map_err(|e| DriveError::Other(e.to_string()))
    }

    fn read_audio(&mut self, lba: i32, count: u32, with_c2: bool) -> Result<AudioRead, DriveError> {
        let per = BYTES_PER_SECTOR + if with_c2 { C2_BYTES_PER_SECTOR } else { 0 };
        let max_sectors = (MAX_TRANSFER / per).max(1) as u32;
        let mut data = Vec::with_capacity(count as usize * BYTES_PER_SECTOR);
        let mut c2 = Vec::with_capacity(if with_c2 { count as usize * C2_BYTES_PER_SECTOR } else { 0 });
        let mut done = 0u32;
        while done < count {
            let n = (count - done).min(max_sectors);
            let mut buf = vec![0u8; n as usize * per];
            // byte 9: 0x10 user data; 0x12 = user data + C2 error bits (294 bytes).
            let r = self.read_cd(lba + done as i32, n, if with_c2 { 0x12 } else { 0x10 }, 0, &mut buf);
            match r {
                Err(DriveError::Unsupported(_)) if with_c2 => return Err(DriveError::Unsupported("C2 error pointers")),
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            for s in buf.chunks_exact(per) {
                data.extend_from_slice(&s[..BYTES_PER_SECTOR]);
                if with_c2 {
                    c2.extend_from_slice(&s[BYTES_PER_SECTOR..]);
                }
            }
            done += n;
        }
        Ok(AudioRead { data, c2: with_c2.then_some(c2) })
    }

    fn read_q(&mut self, lba: i32) -> Result<[u8; 12], DriveError> {
        // User data + raw P-W sub-channel (96 bytes); Q is bit 6 of each byte.
        let mut buf = vec![0u8; BYTES_PER_SECTOR + 96];
        self.read_cd(lba, 1, 0x10, 0x01, &mut buf)?;
        Ok(q_from_raw_pw(&buf[BYTES_PER_SECTOR..]))
    }

    fn read_mcn(&mut self) -> Result<Option<String>, DriveError> {
        let b = self.read_subchannel(2, 0)?;
        if b[8] & 0x80 == 0 {
            return Ok(None);
        }
        let s = ascii(&b[9..22]);
        Ok((!s.is_empty()).then_some(s))
    }

    fn read_isrc(&mut self, track: u8) -> Result<Option<String>, DriveError> {
        let b = self.read_subchannel(3, track)?;
        if b[8] & 0x80 == 0 {
            return Ok(None);
        }
        let s = ascii(&b[9..21]);
        Ok((!s.is_empty()).then_some(s))
    }

    fn read_cd_text(&mut self) -> Result<Option<Vec<u8>>, DriveError> {
        match self.read_toc_raw(5, 0, 0x7FFE) {
            Ok(b) if b.len() > 4 => Ok(Some(b[4..].to_vec())),
            Ok(_) => Ok(None),
            Err(DriveError::Unsupported(_)) | Err(DriveError::Sense { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn flush_cache(&mut self, lba: i32) -> Result<(), DriveError> {
        let l = lba.max(0).to_be_bytes();
        // READ(10), FUA=1, transfer length 0.
        self.exec(&[0x28, 0x08, l[0], l[1], l[2], l[3], 0, 0, 0, 0], Dir::None, &mut [])?;
        Ok(())
    }

    fn set_read_speed(&mut self, speed: ReadSpeed) -> Result<(), DriveError> {
        let v: u16 = match speed {
            ReadSpeed::Max => 0xFFFF,
            ReadSpeed::KBytesPerSec(k) => k,
        };
        let s = v.to_be_bytes();
        self.exec(&[0xBB, 0, s[0], s[1], 0xFF, 0xFF, 0, 0, 0, 0, 0, 0], Dir::None, &mut [])?;
        Ok(())
    }

    fn lock_tray(&mut self, lock: bool) -> Result<(), DriveError> {
        self.exec(&[0x1E, 0, 0, 0, lock as u8, 0], Dir::None, &mut [])?;
        Ok(())
    }

    fn eject(&mut self) -> Result<(), DriveError> {
        let _ = self.lock_tray(false);
        // START STOP UNIT: LoEj=1, Start=0.
        self.exec(&[0x1B, 0, 0, 0, 0x02, 0], Dir::None, &mut [])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sptd_layout_matches_sdk() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<ScsiPassThroughDirect>(), 56);
            assert_eq!(offset_of!(ScsiPassThroughDirect, data_buffer), 24);
            assert_eq!(offset_of!(ScsiPassThroughDirect, sense_info_offset), 32);
            assert_eq!(offset_of!(ScsiPassThroughDirect, cdb), 36);
        }
        #[cfg(target_pointer_width = "32")]
        assert_eq!(size_of::<ScsiPassThroughDirect>(), 44);
        assert_eq!(offset_of!(ScsiPassThroughDirect, data_in), 8);
        assert_eq!(offset_of!(ScsiPassThroughDirect, data_transfer_length), 12);
    }

    #[test]
    fn list_drives_does_not_open_anything() {
        // Only enumerates drive letters; never touches media.
        for p in list_drives() {
            assert!(p.starts_with("\\\\.\\"));
        }
    }
}
