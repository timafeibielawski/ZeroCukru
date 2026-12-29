//! Updates from the project's GitHub releases. A release only talks to the
//! very same version (see `zc_net::MAIN_ALPN`), so staying current matters.
//!
//! Updates are not optional: a newer release is fetched in the background
//! and swapped in without an installer. Windows lets a running exe be
//! renamed (not overwritten), so the new exe is downloaded beside this one,
//! this one is renamed aside, the new one takes its name, and the app
//! restarts into it; the new copy deletes the old exe once it has closed.
//! Installed and portable copies update the same way.
//!
//! Uses Windows' own `curl.exe`. `ZC_UPDATE_FEED` swaps the GitHub address
//! for another (a `file:///` JSON works), for testing.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

const FEED: &str = "https://api.github.com/repos/timafeibielawski/ZeroCukru/releases?per_page=10";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub msi: Option<Asset>,
    pub portable: Option<Asset>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// `v1.2.3-alpha` → (1, 2, 3).
fn parse_version(tag: &str) -> Option<(u32, u32, u32)> {
    let core = tag.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

/// The newest release in a GitHub releases list, if newer than `current`.
pub fn newest(current: &str, feed: &str) -> Result<Option<Release>, String> {
    let list: Vec<GhRelease> =
        serde_json::from_str(feed).map_err(|e| format!("odd answer from GitHub: {e}"))?;
    let now = parse_version(current).ok_or("this build has no version")?;
    let best = list
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((parse_version(&r.tag_name)?, r)))
        .filter(|(v, _)| *v > now)
        .max_by_key(|(v, _)| *v);
    Ok(best.map(|((a, b, c), r)| {
        let pick = |want: &dyn Fn(&str) -> bool| {
            r.assets.iter().find(|x| want(&x.name)).map(|x| Asset {
                name: x.name.clone(),
                url: x.browser_download_url.clone(),
                size: x.size,
            })
        };
        Release {
            version: format!("{a}.{b}.{c}"),
            msi: pick(&|n| n.ends_with(".msi")),
            portable: pick(&|n| n.ends_with("-portable.exe")),
        }
    }))
}

fn curl() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32").join("curl.exe")
}

pub(crate) fn run_curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(curl());
    cmd.args(["-fsSL", "-A", "ZeroCukru-updater"]).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("couldn't run curl: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if why.is_empty() {
            "couldn't reach GitHub".into()
        } else {
            why
        });
    }
    Ok(out.stdout)
}

/// Asks GitHub for a newer release. Blocking; run it off the UI thread.
pub fn check() -> Result<Option<Release>, String> {
    let feed = std::env::var("ZC_UPDATE_FEED").unwrap_or_else(|_| FEED.into());
    let body = run_curl(&[
        "--max-time",
        "20",
        "-H",
        "Accept: application/vnd.github+json",
        &feed,
    ])?;
    newest(VERSION, &String::from_utf8_lossy(&body))
}

fn download(asset: &Asset, to: &Path) -> Result<(), String> {
    let part = to.with_extension("part");
    let _ = std::fs::remove_file(&part);
    run_curl(&[
        "--max-time",
        "900",
        "-o",
        &part.to_string_lossy(),
        &asset.url,
    ])?;
    let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if got != asset.size {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "the download was cut short ({got} of {} bytes)",
            asset.size
        ));
    }
    std::fs::rename(&part, to).map_err(|e| e.to_string())
}

/// Whether this copy came from the installer.
pub fn installed() -> bool {
    let (Ok(exe), Some(local)) = (std::env::current_exe(), std::env::var_os("LOCALAPPDATA")) else {
        return false;
    };
    let programs = Path::new(&local).join("Programs").join("ZeroCukru");
    exe.parent().is_some_and(|d| {
        d.to_string_lossy()
            .eq_ignore_ascii_case(&programs.to_string_lossy())
    })
}

/// The environment variable that tells a new copy which process to wait
/// for before it starts: only one copy may run at a time.
pub const WAIT_PID: &str = "ZC_WAIT_PID";

/// Downloads `r` beside this exe, ready for [`install`]. Blocking.
pub fn fetch(r: &Release) -> Result<PathBuf, String> {
    let asset = r
        .portable
        .as_ref()
        .ok_or("that release has no exe to update to")?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = me.parent().ok_or("no folder for the new exe")?;
    let fresh = dir.join(format!("zerocukru-{}.download", r.version));
    download(asset, &fresh)?;
    Ok(fresh)
}

/// Swaps a downloaded exe in for this one and starts it, in the tray if
/// `tray`. Quick; this copy should quit right after.
pub fn install(fresh: &Path, tray: bool) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = me.parent().ok_or("no folder for the new exe")?;
    let old = dir.join(format!("zerocukru-replaced-{}.exe", std::process::id()));
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&me, &old).map_err(|e| {
        let _ = std::fs::remove_file(fresh);
        format!("couldn't move the old version aside: {e}")
    })?;
    if let Err(e) = std::fs::rename(fresh, &me) {
        // Put things back as they were.
        let _ = std::fs::rename(&old, &me);
        let _ = std::fs::remove_file(fresh);
        return Err(format!("couldn't put the new version in place: {e}"));
    }
    relaunch(Some(&old), tray)
}

/// `args` without the options in `drop`, each of which takes a value.
fn without(args: impl Iterator<Item = String>, drop: &[&str]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut it = args;
    while let Some(a) = it.next() {
        if drop.contains(&a.as_str()) {
            it.next();
        } else if a != "--tray" {
            kept.push(a);
        }
    }
    kept
}

/// What this copy was started with, for starting another like it. Whether
/// that one starts in the tray is always decided anew.
pub(crate) fn own_args(drop: &[&str]) -> Vec<String> {
    without(std::env::args().skip(1), drop)
}

/// Starts this exe again with the same settings (like `--data`), to take
/// over once this process has quit. `replaced`: an old exe for the new copy
/// to delete. `tray`: start hidden.
pub fn relaunch(replaced: Option<&Path>, tray: bool) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&me);
    cmd.args(own_args(&["--replace"]))
        .env(WAIT_PID, std::process::id().to_string());
    crate::guard::clear(&mut cmd);
    if tray {
        cmd.arg("--tray");
    }
    if let Some(old) = replaced {
        cmd.arg("--replace").arg(old);
    }
    let _new = cmd
        .spawn()
        .map_err(|e| format!("couldn't start ZeroCukru again: {e}"))?;
    // Windows opens a program behind the others unless the one in front
    // allows it, and we will be gone by then.
    #[cfg(windows)]
    zc_platform::tray::let_front(_new.id());
    Ok(())
}

/// Whether another copy started this one to take over from it.
pub fn restarted() -> bool {
    std::env::var_os(WAIT_PID).is_some()
}

/// In a copy started by [`relaunch`]: waits (up to half a minute) for the
/// copy that started it to quit.
#[cfg(windows)]
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let Some(pid) = std::env::var(WAIT_PID)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    else {
        return;
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            WaitForSingleObject(h, 30_000);
            CloseHandle(h);
        }
    }
}

/// Run by a freshly updated portable copy: deletes the old exe once its
/// process has let go of it (within a minute). Only ever a ZeroCukru exe
/// other than ourselves.
pub fn remove_old(old: PathBuf) {
    let name = old
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let me = std::env::current_exe().ok();
    if !name.starts_with("zerocukru") || !name.ends_with(".exe") || me.as_ref() == Some(&old) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("zc-remove-old".into())
        .spawn(move || {
            for _ in 0..120 {
                match std::fs::remove_file(&old) {
                    Ok(()) => return,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"[
        {"tag_name": "v1.0.4-alpha", "draft": true, "assets": []},
        {"tag_name": "v1.0.3-alpha", "assets": [
            {"name": "ZeroCukru-Setup-1.0.3.msi", "browser_download_url": "https://x/a.msi", "size": 10},
            {"name": "ZeroCukru-1.0.3-portable.exe", "browser_download_url": "https://x/p.exe", "size": 20}
        ]},
        {"tag_name": "v1.0.10-alpha", "assets": []},
        {"tag_name": "nightly", "assets": []},
        {"tag_name": "v1.0.2-alpha", "assets": []}
    ]"#;

    #[test]
    fn picks_the_newest_published_release() {
        let r = newest("1.0.2", FEED).unwrap().unwrap();
        // 1.0.10 beats 1.0.3 (numbers, not text); the draft doesn't count.
        assert_eq!(r.version, "1.0.10");
        assert_eq!(newest("1.0.10", FEED).unwrap(), None);
        let only = FEED.replace("v1.0.10-alpha", "v0.9.0");
        let r = newest("1.0.2", &only).unwrap().unwrap();
        assert_eq!(r.version, "1.0.3");
        assert_eq!(r.msi.unwrap().url, "https://x/a.msi");
        assert_eq!(r.portable.unwrap().size, 20);
    }

    #[test]
    fn a_restart_keeps_the_settings_only() {
        let args = [
            "--data",
            "D:/zc",
            "--tray",
            "--replace",
            "old.exe",
            "--local",
        ];
        let kept = without(args.iter().map(|a| a.to_string()), &["--replace"]);
        assert_eq!(kept, ["--data", "D:/zc", "--local"]);
    }

    #[test]
    fn reads_versions() {
        assert_eq!(parse_version("v1.0.3-alpha"), Some((1, 0, 3)));
        assert_eq!(parse_version("1.2.30"), Some((1, 2, 30)));
        assert_eq!(parse_version("v1.0"), None);
        assert_eq!(parse_version("nightly"), None);
    }
}
