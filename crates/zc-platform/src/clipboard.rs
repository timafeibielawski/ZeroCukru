//! What is on the clipboard besides text: files copied in Explorer and
//! pictures (a screenshot from Win+Shift+S).

use std::path::PathBuf;

pub enum Clip {
    /// Files copied in Explorer.
    Files(Vec<PathBuf>),
    /// A picture, as the bytes of a BMP file (decode it with an image crate).
    Bitmap(Vec<u8>),
}

/// Whether Ctrl+V was just pressed (an edge, not a held key), whatever the
/// window thinks of the key. Only meaningful from the window's own frames.
#[cfg(windows)]
pub fn paste_pressed(was_down: &mut bool) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
    // SAFETY: a plain query of the keyboard state.
    let down = unsafe { GetAsyncKeyState(VK_CONTROL as i32) < 0 && GetAsyncKeyState(0x56) < 0 };
    let edge = down && !*was_down;
    *was_down = down;
    edge
}

#[cfg(not(windows))]
pub fn paste_pressed(_: &mut bool) -> bool {
    false
}

/// Whether the clipboard holds files or a picture (cheap; opens nothing).
#[cfg(windows)]
pub fn has_files_or_picture() -> bool {
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;
    // SAFETY: a plain query.
    unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 || IsClipboardFormatAvailable(CF_DIB) != 0 }
}

#[cfg(not(windows))]
pub fn has_files_or_picture() -> bool {
    false
}

#[cfg(windows)]
const CF_HDROP: u32 = 15;
#[cfg(windows)]
const CF_DIB: u32 = 8;

/// Reads the files, else the picture, from the clipboard.
#[cfg(windows)]
pub fn read() -> Option<Clip> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    // SAFETY: the clipboard is opened and closed around the reads; handles
    // it returns are only used while it is open.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let clip = if IsClipboardFormatAvailable(CF_HDROP) != 0 {
            files(GetClipboardData(CF_HDROP)).map(Clip::Files)
        } else if IsClipboardFormatAvailable(CF_DIB) != 0 {
            bitmap(GetClipboardData(CF_DIB)).map(Clip::Bitmap)
        } else {
            None
        };
        CloseClipboard();
        clip
    }
}

#[cfg(not(windows))]
pub fn read() -> Option<Clip> {
    None
}

#[cfg(windows)]
unsafe fn files(h: windows_sys::Win32::Foundation::HANDLE) -> Option<Vec<PathBuf>> {
    use windows_sys::Win32::UI::Shell::DragQueryFileW;
    if h.is_null() {
        return None;
    }
    let drop = h as windows_sys::Win32::UI::Shell::HDROP;
    // SAFETY: `drop` is a live HDROP while the clipboard is open.
    let count = unsafe { DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0) };
    let mut out = vec![];
    for i in 0..count.min(64) {
        // SAFETY: as above; the buffer length is passed along.
        let len = unsafe { DragQueryFileW(drop, i, std::ptr::null_mut(), 0) } as usize;
        let mut buf = vec![0u16; len + 1];
        // SAFETY: `buf` holds `len + 1` units.
        let got = unsafe { DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        use std::os::windows::ffi::OsStringExt;
        let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..got]));
        if path.is_file() {
            out.push(path);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(windows)]
unsafe fn bitmap(h: windows_sys::Win32::Foundation::HANDLE) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    if h.is_null() {
        return None;
    }
    // SAFETY: the global memory is locked while it is copied.
    let dib = unsafe {
        let size = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() || !(40..=256 << 20).contains(&size) {
            return None;
        }
        let v = std::slice::from_raw_parts(p, size).to_vec();
        GlobalUnlock(h);
        v
    };
    dib_to_bmp(&dib)
}

/// A clipboard DIB is a BMP without its 14-byte file header: add one.
pub fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| {
        dib.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let header = word(0)? as usize;
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?) as usize;
    let compression = word(16)?;
    let used = word(32)? as usize;
    let mut offset = header;
    // Masks follow a plain 40-byte header when the pixels are bit fields.
    if header == 40 && (compression == 3 || compression == 6) {
        offset += if compression == 3 { 12 } else { 16 };
    }
    if bits <= 8 {
        offset += 4 * if used > 0 { used } else { 1 << bits };
    }
    if offset > dib.len() {
        return None;
    }
    let mut out = Vec::with_capacity(dib.len() + 14);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((dib.len() + 14) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&((offset + 14) as u32).to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

/// "2026-12-21 17-45", local time, for a name that is safe in a file name.
#[cfg(windows)]
pub fn stamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: fills a plain struct.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute
    )
}

#[cfg(not(windows))]
pub fn stamp() -> String {
    "pasted".into()
}

/// The clipboard's text, if it holds any.
#[cfg(windows)]
pub fn text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the clipboard is open while its memory is locked and copied.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0
            || OpenClipboard(std::ptr::null_mut()) == 0
        {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let size = GlobalSize(h) / 2;
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() && size <= 4 << 20 {
                let units = std::slice::from_raw_parts(p, size);
                let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                out = Some(String::from_utf16_lossy(&units[..end]));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

#[cfg(not(windows))]
pub fn text() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dib_gets_a_bmp_header() {
        // 1x1, 24 bits: a 40-byte header, then one padded pixel row.
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 24;
        dib.extend_from_slice(&[10, 20, 30, 0]);
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert!(dib_to_bmp(&dib[..20]).is_none());
    }
}
