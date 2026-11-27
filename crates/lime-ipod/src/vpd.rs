//! Read the device's extended identification plist ("SysInfoExtended") over
//! SCSI INQUIRY vital-product-data pages (spec 04 §2.1, §2.3).
//!
//! Strictly read-only: the only command ever sent is INQUIRY with the EVPD
//! bit set. (Windows requires a read/write handle for SCSI pass-through even
//! for INQUIRY; nothing is written through it.)
//!
//! Protocol: page `0xC0` returns, after a 4-byte header, the list of page
//! codes that carry the plist. Each of those pages returns a 4-byte header
//! (byte 3 = payload length) followed by the next chunk of XML text. The
//! concatenation of all chunks, in list order, is the plist.

/// Assemble the plist text from the INQUIRY pages, given a function that
/// performs one EVPD INQUIRY and returns the raw response.
pub fn assemble_from_pages(mut inquiry: impl FnMut(u8) -> Option<Vec<u8>>) -> Option<String> {
    let index = inquiry(0xC0)?;
    if index.len() < 4 {
        return None;
    }
    let n = (index[3] as usize).min(index.len() - 4);
    let mut xml = Vec::new();
    for &page in &index[4..4 + n] {
        if page == 0xC0 {
            continue;
        }
        let Some(resp) = inquiry(page) else { break };
        if resp.len() < 4 {
            break;
        }
        let len = (resp[3] as usize).min(resp.len() - 4);
        xml.extend_from_slice(&resp[4..4 + len]);
    }
    while xml.last() == Some(&0) {
        xml.pop();
    }
    let text = String::from_utf8_lossy(&xml).into_owned();
    text.contains("<plist").then_some(text)
}

/// Query the device behind the volume `root` (e.g. `E:\`). Returns `None`
/// when `root` is not a drive root, the device does not answer, or the
/// answer is not a plist.
#[cfg(windows)]
pub fn read_sysinfo_extended(root: &std::path::Path) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::Storage::IscsiDisc::{IOCTL_SCSI_PASS_THROUGH, SCSI_PASS_THROUGH};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let s = root.to_str()?;
    let b = s.as_bytes();
    let drive_root = matches!(b.len(), 2 | 3)
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/');
    if !drive_root {
        return None;
    }
    let dev = format!("\\\\.\\{}:", b[0] as char);
    let wide: Vec<u16> = dev.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: valid NUL-terminated wide string; no security attributes/template.
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }

    #[repr(C)]
    struct Req {
        spt: SCSI_PASS_THROUGH,
        sense: [u8; 32],
        data: [u8; 256],
    }
    let inquiry = |page: u8| -> Option<Vec<u8>> {
        // SAFETY: plain-old-data struct; all-zero is a valid value.
        let mut r: Req = unsafe { std::mem::zeroed() };
        r.spt.Length = std::mem::size_of::<SCSI_PASS_THROUGH>() as u16;
        r.spt.CdbLength = 6;
        r.spt.SenseInfoLength = r.sense.len() as u8;
        r.spt.DataIn = 1; // SCSI_IOCTL_DATA_IN
        r.spt.DataTransferLength = 255;
        r.spt.TimeOutValue = 5;
        r.spt.SenseInfoOffset = std::mem::offset_of!(Req, sense) as u32;
        r.spt.DataBufferOffset = std::mem::offset_of!(Req, data);
        // INQUIRY (0x12), EVPD = 1, page code, allocation length 255.
        r.spt.Cdb[..6].copy_from_slice(&[0x12, 0x01, page, 0x00, 0xFF, 0x00]);
        let size = std::mem::size_of::<Req>() as u32;
        let mut ret = 0u32;
        let p = &mut r as *mut Req as *mut core::ffi::c_void;
        // SAFETY: `p` points to a live `Req` of `size` bytes used for both
        // input and output; synchronous call (no OVERLAPPED).
        let ok = unsafe { DeviceIoControl(h, IOCTL_SCSI_PASS_THROUGH, p, size, p, size, &mut ret, std::ptr::null_mut()) };
        if ok == 0 || r.spt.ScsiStatus != 0 {
            return None;
        }
        let n = (r.spt.DataTransferLength as usize).min(r.data.len());
        Some(r.data[..n].to_vec())
    };
    let out = assemble_from_pages(inquiry);
    // SAFETY: handle obtained above and not used afterwards.
    unsafe { CloseHandle(h) };
    out
}

#[cfg(not(windows))]
pub fn read_sysinfo_extended(_root: &std::path::Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembles_chunks_in_index_order() {
        let xml = "<?xml version=\"1.0\"?><plist><dict><key>FireWireGUID</key><string>000A27001A2B3C4D</string></dict></plist>";
        let chunks: Vec<&[u8]> = xml.as_bytes().chunks(40).collect();
        let pages: Vec<u8> = (0..chunks.len() as u8).map(|i| 0xC2 + i).collect();
        let got = assemble_from_pages(|p| {
            if p == 0xC0 {
                let mut v = vec![0, 0xC0, 0, pages.len() as u8];
                v.extend_from_slice(&pages);
                return Some(v);
            }
            let c = chunks[(p - 0xC2) as usize];
            let mut v = vec![0, p, 0, c.len() as u8];
            v.extend_from_slice(c);
            v.extend_from_slice(&[0; 3]); // trailing slack beyond the stated length
            Some(v)
        })
        .unwrap();
        assert_eq!(got, xml);
        let p = crate::plist::parse(&got).unwrap();
        assert_eq!(p.get("FireWireGUID").and_then(crate::plist::Plist::as_str), Some("000A27001A2B3C4D"));
    }

    #[test]
    fn no_answer_or_not_plist() {
        assert!(assemble_from_pages(|_| None).is_none());
        assert!(assemble_from_pages(|p| Some(if p == 0xC0 { vec![0, 0xC0, 0, 1, 0xC2] } else { vec![0, p, 0, 2, b'h', b'i'] }))
            .is_none());
    }
}
