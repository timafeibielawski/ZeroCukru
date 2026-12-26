//! Coming back after a crash. The app starts a second, windowless copy of
//! itself that does nothing but wait for the first to end. If it ended
//! because of an error, the copy starts the app again in the tray.
//!
//! Only errors count: quitting, updating and "End task" in Task Manager all
//! stay closed. An app that keeps crashing is left alone after a few tries.

use std::process::{Child, Command};
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use crate::update::{WAIT_PID, own_args};

/// `--watch <pid>`: be the guard of that process instead of the app.
pub const WATCH: &str = "--watch";
/// How many crashes in a row led to this copy, set by the guard.
const CRASHES: &str = "ZC_CRASHES";
/// What the app exits with when it can't go on.
pub const FAILED: i32 = 70;
const MAX_CRASHES: u32 = 5;
/// Running this long means the crash before is over and done with.
const STEADY: Duration = Duration::from_secs(10 * 60);

static GUARD: Mutex<Option<Child>> = Mutex::new(None);

fn crashes_so_far() -> u32 {
    std::env::var(CRASHES)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Whether this copy was started because the one before crashed.
pub fn after_crash() -> bool {
    crashes_so_far() > 0
}

/// Starts guarding this process, if nothing does yet.
pub fn start() {
    let mut guard = GUARD.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.is_some() {
        return;
    }
    let Ok(me) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(me);
    if let Some(f) = crate::crash::file() {
        cmd.env(crate::crash::ENV, f);
    }
    *guard = cmd
        .arg(WATCH)
        .arg(std::process::id().to_string())
        .args(own_args(&["--replace", "--restore"]))
        .spawn()
        .ok();
}

/// Whether something will bring us back.
pub fn on() -> bool {
    GUARD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// Closing on purpose, or the setting went off: nothing brings us back.
pub fn stop() {
    if let Some(mut g) = GUARD.lock().unwrap_or_else(PoisonError::into_inner).take() {
        let _ = g.kill();
        let _ = g.wait();
    }
}

/// Whether an exit code means the app fell over. 0 is a normal quit, 1 is
/// Task Manager or `taskkill` (somebody meant it), and the last two are
/// Ctrl+C and Windows ending programs at sign-out.
fn crashed(code: u32) -> bool {
    !matches!(code, 0 | 1 | 0xC000_013A | 0x4001_0004)
}

/// The crash count for the next copy, or `None` to give up.
fn next_try(before: u32, ran_for: Duration) -> Option<u32> {
    let n = if ran_for >= STEADY { 1 } else { before + 1 };
    (n <= MAX_CRASHES).then_some(n)
}

/// The process id to guard, if this copy was started as a guard.
pub fn asked_to_watch() -> Option<u32> {
    let mut args = std::env::args().skip(1);
    (args.next()? == WATCH).then(|| args.next()?.parse().ok())?
}

/// The guard's whole life: waits for `pid`, and starts the app again if it
/// crashed.
pub fn watch(pid: u32) {
    let since = Instant::now();
    let Some(code) = wait_for_exit(pid) else {
        return;
    };
    if !crashed(code) {
        return;
    }
    // Some ends (a full stack, broken memory) leave no time for the app to
    // write anything itself.
    crate::crash::record(&format!(
        "closed with 0x{code:08X} after {} min",
        since.elapsed().as_secs() / 60
    ));
    let Some(n) = next_try(crashes_so_far(), since.elapsed()) else {
        return;
    };
    // Longer after every crash, so whatever broke can settle.
    std::thread::sleep(Duration::from_secs(2 * u64::from(n)));
    if let Ok(me) = std::env::current_exe() {
        let _ = Command::new(me)
            .args(own_args(&[WATCH, "--replace", "--restore"]))
            .arg("--tray")
            .env(CRASHES, n.to_string())
            .env_remove(WAIT_PID)
            .env_remove(crate::crash::ENV)
            .spawn();
    }
}

/// Forgets earlier crashes, for a copy started on purpose.
pub(crate) fn clear(cmd: &mut Command) {
    cmd.env_remove(CRASHES);
}

#[cfg(windows)]
fn wait_for_exit(pid: u32) -> Option<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let h = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if h.is_null() {
            return None;
        }
        WaitForSingleObject(h, INFINITE);
        let mut code = 0;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok.then_some(code)
    }
}

#[cfg(not(windows))]
fn wait_for_exit(_: u32) -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_errors_bring_it_back() {
        assert!(!crashed(0), "quit");
        assert!(!crashed(1), "ended in Task Manager");
        assert!(!crashed(0x4001_0004), "signed out of Windows");
        assert!(crashed(0xC000_0005), "access violation");
        assert!(crashed(0xC000_0409), "abort after a panic");
        assert!(crashed(101), "panic");
        assert!(crashed(FAILED as u32));
    }

    #[test]
    fn gives_up_on_a_crash_loop() {
        let quick = Duration::from_secs(5);
        assert_eq!(next_try(0, quick), Some(1));
        assert_eq!(next_try(MAX_CRASHES - 1, quick), Some(MAX_CRASHES));
        assert_eq!(next_try(MAX_CRASHES, quick), None);
        // Ran well for a while: start counting again.
        assert_eq!(next_try(MAX_CRASHES, STEADY), Some(1));
    }

    #[cfg(windows)]
    #[test]
    fn sees_how_a_process_ended() {
        let mut c = Command::new("cmd")
            .args(["/c", "ping -n 2 127.0.0.1 >nul & exit 70"])
            .spawn()
            .unwrap();
        assert_eq!(wait_for_exit(c.id()), Some(70));
        let _ = c.wait();
    }
}
