//! The standard Windows "Open" and "Save as" boxes, and the removable
//! drives an account file may be carried on. They block the calling thread
//! while open, so call them from a thread of their own.

use std::path::PathBuf;

/// A filter row: what the box shows ("Pictures") and the pattern ("*.png").
pub type Filter<'a> = (&'a str, &'a str);

#[cfg(windows)]
pub fn open_file(title: &str, filters: &[Filter]) -> Option<PathBuf> {
    win::run(title, filters, None, false)
}

/// `default_name` is filled in; an extension is added from the first
/// filter's pattern when the user types none.
#[cfg(windows)]
pub fn save_file(title: &str, default_name: &str, filters: &[Filter]) -> Option<PathBuf> {
    win::run(title, filters, Some(default_name), true)
}

#[cfg(not(windows))]
pub fn open_file(_title: &str, _filters: &[Filter]) -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn save_file(_title: &str, _default_name: &str, _filters: &[Filter]) -> Option<PathBuf> {
    None
}

/// Roots of plugged-in USB sticks and memory cards.
#[cfg(windows)]
pub fn removable_drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode,
    };
    const DRIVE_REMOVABLE: u32 = 2;
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    // An empty card reader must not pop up "There is no disk in the drive".
    let mut old = 0;
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
        if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOVABLE {
            let path = PathBuf::from(format!("{letter}:\\"));
            if path.read_dir().is_ok() {
                out.push(path);
            }
        }
    }
    unsafe { SetThreadErrorMode(old, std::ptr::null_mut()) };
    out
}

#[cfg(not(windows))]
pub fn removable_drives() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(windows)]
mod win {
    use std::path::PathBuf;

    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    use super::Filter;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn run(title: &str, filters: &[Filter], name: Option<&str>, save: bool) -> Option<PathBuf> {
        // "Label\0*.ext\0Label\0*.*\0\0"
        let mut filter: Vec<u16> = Vec::new();
        for (label, pattern) in filters {
            filter.extend(wide(label));
            filter.extend(wide(pattern));
        }
        filter.push(0);
        let mut file = vec![0u16; 4096];
        if let Some(n) = name {
            let n: Vec<u16> = n.encode_utf16().take(file.len() - 1).collect();
            file[..n.len()].copy_from_slice(&n);
        }
        let title = wide(title);
        let ext = filters
            .first()
            .and_then(|(_, p)| p.strip_prefix("*."))
            .filter(|e| !e.contains('*'))
            .map(wide);
        let mut flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
        flags |= if save {
            OFN_OVERWRITEPROMPT
        } else {
            OFN_FILEMUSTEXIST
        };
        // SAFETY: every pointer refers to a buffer that outlives the call,
        // and the struct is all integers, pointers and optional callbacks.
        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = if filters.is_empty() {
            std::ptr::null()
        } else {
            filter.as_ptr()
        };
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = flags;
        ofn.lpstrDefExt = ext.as_ref().map_or(std::ptr::null(), |e| e.as_ptr());
        let ok = unsafe {
            if save {
                GetSaveFileNameW(&mut ofn)
            } else {
                GetOpenFileNameW(&mut ofn)
            }
        };
        if ok == 0 {
            return None;
        }
        let len = file.iter().position(|c| *c == 0).unwrap_or(file.len());
        Some(PathBuf::from(String::from_utf16_lossy(&file[..len])))
    }
}
