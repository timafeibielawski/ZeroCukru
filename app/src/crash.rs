//! What went wrong, written down: a few lines in `crashes.txt` beside the
//! account, for the user to pass on. It stays on this PC, and holds places in
//! the program, never messages, names or addresses.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Tells the guard where the file is.
pub const ENV: &str = "ZC_CRASH_FILE";
/// Bigger than this, the older half goes.
const MAX: usize = 32 * 1024;

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Writes down every failure of this process from now on.
pub fn start(data: &Path) {
    let _ = std::fs::create_dir_all(data);
    if FILE.set(data.join("crashes.txt")).is_err() {
        return;
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let text = p
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = p
            .location()
            .map_or("somewhere".into(), |l| place(l.file(), l.line()));
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("unnamed").to_string();
        record(&format!("{thread} failed at {at}: {}", tidy(&text)));
        before(p);
    }));
    #[cfg(windows)]
    native::start();
}

/// Where the file is: ours, or the one of the process we guard.
pub fn file() -> Option<PathBuf> {
    FILE.get()
        .cloned()
        .or_else(|| std::env::var_os(ENV).map(PathBuf::from))
}

/// Without the folders of the PC it was built on.
fn place(file: &str, line: u32) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    let from = parts.len().saturating_sub(4);
    format!("{}:{line}", parts[from..].join("/"))
}

/// The first line, up to where Rust quotes the text it choked on: that may be
/// somebody's message.
fn tidy(text: &str) -> String {
    text.split(['`', '"', '\n'])
        .next()
        .unwrap_or("")
        .chars()
        .take(160)
        .collect()
}

pub fn record(what: &str) {
    if let Some(f) = file() {
        write(&f, what);
    }
}

fn write(file: &Path, what: &str) {
    let mut old = std::fs::read(file).unwrap_or_default();
    if old.len() > MAX {
        old.drain(..old.len() / 2);
        let _ = std::fs::write(file, &old);
    }
    let secs = crate::app::now();
    let line = format!("{} {} {what}\n", stamp(secs), crate::update::VERSION);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// UTC, as 2026-12-26 21:32:05.
fn stamp(secs: u64) -> String {
    let (mut day, t) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970 (Howard Hinnant's method).
    day += 719_468;
    let era = day.div_euclid(146_097);
    let doe = day.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, min, s) = (t / 3600, t / 60 % 60, t % 60);
    format!("{y}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
}

/// Everything written down so far, if anything.
pub fn report() -> Option<String> {
    let text = std::fs::read(file()?).ok()?;
    let text = String::from_utf8_lossy(&text).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Failures outside Rust: a driver or a codec touching memory it shouldn't.
#[cfg(windows)]
mod native {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    pub fn start() {
        // SAFETY: the filter is a plain function that lives forever.
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }

    /// Notes the kind and the module it happened in, then lets Windows end
    /// the program as it would have.
    unsafe extern "system" fn filter(p: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows passes valid pointers for the time of this call.
        unsafe {
            if !p.is_null() && !(*p).ExceptionRecord.is_null() {
                let r = &*(*p).ExceptionRecord;
                let at = place(r.ExceptionAddress);
                super::record(&format!("error 0x{:08X} in {at}", r.ExceptionCode));
            }
        }
        0
    }

    /// The module an address is in and how far into it.
    pub fn place(at: *const core::ffi::c_void) -> String {
        let mut module: HMODULE = std::ptr::null_mut();
        let mut name = [0u16; 512];
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: looks the address up without touching it; the buffer is
        // ours and its length is passed along.
        let n = unsafe {
            if GetModuleHandleExW(flags, at.cast(), &mut module) == 0 {
                return "unknown code".into();
            }
            GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize
        };
        let path = String::from_utf16_lossy(&name[..n.min(name.len())]);
        let file = path.rsplit('\\').next().unwrap_or("?");
        format!("{file}+0x{:X}", at as usize - module as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right() {
        assert_eq!(stamp(0), "1970-01-01 00:00:00");
        assert_eq!(stamp(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(stamp(1_798_320_725), "2026-12-26 21:32:05");
    }

    #[test]
    fn says_where_but_not_what_was_written() {
        let e = std::panic::catch_unwind(|| {
            let s = String::from("тайна");
            let _ = &s[std::hint::black_box(1)..];
        });
        let e = e.unwrap_err();
        let text = e.downcast_ref::<String>().unwrap();
        assert!(!tidy(text).contains("тайна") && !tidy(text).is_empty());
        let built = "C:\\Users\\me\\app\\src\\gui\\mod.rs";
        assert_eq!(place(built, 7), "app/src/gui/mod.rs:7");
    }

    #[test]
    fn the_file_stays_small() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("crashes.txt");
        for _ in 0..700 {
            write(&f, &"x".repeat(100));
        }
        let len = std::fs::metadata(&f).unwrap().len() as usize;
        assert!(len > MAX / 4 && len < MAX + 300, "{len}");
    }

    /// Run by the test below, in a process of its own.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn falls_over() {
        let Some(dir) = std::env::var_os("ZC_FALL") else {
            return;
        };
        start(Path::new(&dir));
        let _ = std::thread::spawn(|| panic!("a part of it")).join();
        // SAFETY: none, which is the point.
        unsafe { std::ptr::write_volatile(std::hint::black_box(8 as *mut u32), 1) };
    }

    #[cfg(windows)]
    #[test]
    fn a_native_crash_is_written_down() {
        let dir = tempfile::tempdir().unwrap();
        let end = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "crash::tests::falls_over"])
            .env("ZC_FALL", dir.path())
            .output()
            .unwrap();
        assert_eq!(end.status.code(), Some(0xC000_0005u32 as i32));
        let text = std::fs::read_to_string(dir.path().join("crashes.txt")).unwrap();
        println!("{text}");
        assert!(
            text.contains("unnamed failed at app/src/crash.rs:"),
            "{text}"
        );
        assert!(text.contains("error 0xC0000005 in zerocukru"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn finds_the_module() {
        let here = native::place(finds_the_module as *const () as _);
        assert!(here.contains(".exe+0x"), "{here}");
        assert_eq!(native::place(std::ptr::null()), "unknown code");
    }
}
