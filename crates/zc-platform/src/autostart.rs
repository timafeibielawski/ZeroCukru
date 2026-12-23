//! Starting with Windows: one value under the user's own `Run` key. No admin
//! rights, and it shows in Task Manager's Startup list, where turning it off
//! wins over what we write here.

/// Makes `name` run `command` at sign-in, or with `None` takes it out again.
#[cfg(windows)]
pub fn set(name: &str, command: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = wide(name);
    // SAFETY: every string is null-terminated and outlives the call, and the
    // size passed is the value's own.
    let code = unsafe {
        match command {
            Some(c) => {
                let c = wide(c);
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    c.as_ptr().cast(),
                    (c.len() * 2) as u32,
                )
            }
            None => RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()),
        }
    };
    if code == ERROR_SUCCESS || (command.is_none() && code == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32).to_string())
    }
}

#[cfg(not(windows))]
pub fn set(_: &str, _: Option<&str>) -> Result<(), String> {
    Err("starting with the system is only built for Windows".into())
}

#[cfg(all(test, windows))]
mod tests {
    /// Writes to the real Run key (under its own name), so only on request.
    #[test]
    #[ignore]
    fn writes_and_removes_the_run_entry() {
        let name = "ZeroCukruTest";
        let read = || {
            let out = std::process::Command::new("reg")
                .args([
                    "query",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    name,
                ])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        super::set(name, Some("\"C:\\x y\\a.exe\" --tray")).unwrap();
        assert!(read().contains("\"C:\\x y\\a.exe\" --tray"));
        super::set(name, None).unwrap();
        assert!(!read().contains(name));
        // Removing what isn't there is fine.
        super::set(name, None).unwrap();
    }
}
