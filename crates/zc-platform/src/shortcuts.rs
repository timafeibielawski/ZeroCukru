//! Old shortcuts (Start Menu, Desktop, taskbar pins) made by earlier
//! installers carry their own copy of the icon. After an update they would
//! keep showing the old one; this points them at the exe's own icon.

use std::path::Path;

/// Sets the icon of every ZeroCukru shortcut that targets `exe` to the exe
/// itself, then tells Explorer to refresh its icons. Only `.lnk` files whose
/// target is `exe` are touched, and only if their icon differs; nothing is
/// deleted. Blocking: run it off the UI thread. Returns how many it changed.
#[cfg(windows)]
pub fn repair_icons(exe: &Path) -> usize {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    // Windows PowerShell's COM shortcut object is the plain way to edit a
    // .lnk without extra crates. The exe path goes in through the
    // environment, not spliced into the script.
    const SCRIPT: &str = r#"
$exe = $env:ZC_EXE
$sh = New-Object -ComObject WScript.Shell
$dirs = @(
  [Environment]::GetFolderPath('Programs'),
  [Environment]::GetFolderPath('Desktop'),
  (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar'),
  (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\StartMenu')
)
$changed = 0
foreach ($d in $dirs) {
  if (-not $d -or -not (Test-Path -LiteralPath $d)) { continue }
  Get-ChildItem -LiteralPath $d -Filter *.lnk -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
    try {
      $s = $sh.CreateShortcut($_.FullName)
      if ($s.TargetPath -ieq $exe -and $s.IconLocation -ne "$exe,0") {
        $s.IconLocation = "$exe,0"
        $s.Save()
        $changed++
      }
    } catch { }
  }
}
Write-Output $changed
"#;
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ])
        .arg(SCRIPT)
        .env("ZC_EXE", exe)
        .creation_flags(NO_WINDOW)
        .output();
    let changed = out
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if changed > 0 {
        use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        // SAFETY: a plain notification with no item data.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
    }
    changed
}

#[cfg(not(windows))]
pub fn repair_icons(_: &Path) -> usize {
    0
}
