//! The Windows service that owns the network card, and the app's side of
//! talking to it.
//!
//! It is a copy of the app's exe in Program Files, where only administrators
//! can write, set up once with one Windows prompt. It runs only during
//! calls: the app starts it, and it stops when the app lets go.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_EXISTS, ERROR_SUCCESS, GetLastError, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW, WRITE_DAC,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD, RegDeleteTreeW, RegGetValueW,
    RegSetKeyValueW,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, ShellExecuteExW,
};

use crate::nic::{Nic, Wintun, delete_driver};
use crate::{HELLO, NET, PACKET, VERSION, check, for_everyone, read_frame, write_frame};

const SERVICE: &str = "ZeroCukruLan";
const TITLE: &str = "ZeroCukru LAN";
const FOLDER: &str = "ZeroCukru LAN";
const EXE: &str = "zerocukru-lan.exe";
const PIPE: &str = r"\\.\pipe\ZeroCukruLan";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\ZeroCukruLan";

/// How the exe is asked to be the service, and to set it up or remove it.
pub const RUN: &str = "--lan-service";
pub const SETUP: &str = "--lan-setup";
pub const REMOVE: &str = "--lan-remove";

static WINTUN_DLL: &[u8] = include_bytes!("../wintun/wintun.dll");
static WINTUN_LICENSE: &[u8] = include_bytes!("../wintun/LICENSE.txt");

/// People signed in at this PC may start the service, nothing else.
const SERVICE_ACCESS: &str = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)\
                              (A;;CCLCSWRPLORC;;;IU)";
/// They may read and write the pipe, but not make another one like it.
const PIPE_ACCESS: &str = "D:P(A;;GA;;;SY)(A;;0x12019b;;;IU)";

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn os_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// Does what the exe's arguments ask for, if it is about LAN play. Returns
/// the exit code.
pub fn run_if_asked() -> Option<i32> {
    let what = std::env::args().nth(1)?;
    let done = match what.as_str() {
        RUN => run(),
        SETUP => set_up(),
        REMOVE => remove(),
        _ => return None,
    };
    Some(i32::from(done.is_err()))
}

// ---- setting up (as administrator) ------------------------------------------

fn folder() -> Result<PathBuf, String> {
    // Not the environment variable: that one is the caller's to change.
    // SAFETY: Windows allocates the string; it is copied and freed.
    unsafe {
        let mut p = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut p);
        if hr < 0 {
            CoTaskMemFree(p.cast());
            return Err("couldn't find Program Files".into());
        }
        let len = (0..).take_while(|i| *p.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p.cast());
        Ok(PathBuf::from(s).join(FOLDER))
    }
}

/// A service or service manager handle, closed when dropped.
struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: ours, and closed once.
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> Result<Handle, String> {
    // SAFETY: null means this PC and its usual database.
    let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), access) };
    if h.is_null() {
        return Err(os_error("couldn't reach Windows' services"));
    }
    Ok(Handle(h))
}

/// `None` if the service isn't there (or isn't ours to touch).
fn open(m: &Handle, access: u32) -> Option<Handle> {
    let name = wide(SERVICE);
    // SAFETY: a live manager handle and a null-terminated name.
    let h = unsafe { OpenServiceW(m.0, name.as_ptr(), access) };
    (!h.is_null()).then_some(Handle(h))
}

fn status(s: &Handle) -> Option<SERVICE_STATUS_PROCESS> {
    // SAFETY: the buffer is exactly the structure asked for.
    unsafe {
        let mut st: SERVICE_STATUS_PROCESS = std::mem::zeroed();
        let mut need = 0;
        let size = std::mem::size_of_val(&st) as u32;
        let p = (&raw mut st).cast();
        (QueryServiceStatusEx(s.0, SC_STATUS_PROCESS_INFO, p, size, &mut need) != 0).then_some(st)
    }
}

fn stop(s: &Handle) {
    // SAFETY: a live service handle; the status is only written to.
    unsafe {
        let mut st: SERVICE_STATUS = std::mem::zeroed();
        ControlService(s.0, SERVICE_CONTROL_STOP, &mut st);
    }
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(15)
        && status(s).is_some_and(|st| st.dwCurrentState != SERVICE_STOPPED)
    {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn set_up() -> Result<(), String> {
    let dir = folder()?;
    let m = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let rights = SERVICE_ALL_ACCESS | WRITE_DAC;
    let old = open(&m, rights);
    if let Some(s) = &old {
        stop(s);
    }
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(&dir).map_err(io)?;
    let exe = dir.join(EXE);
    let me = std::env::current_exe().map_err(io)?;
    // Its process can take a moment to be gone after "stopped".
    let mut copied = std::fs::copy(&me, &exe);
    for _ in 0..50 {
        if copied.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        copied = std::fs::copy(&me, &exe);
    }
    copied.map_err(io)?;
    std::fs::write(dir.join("wintun.dll"), WINTUN_DLL).map_err(io)?;
    std::fs::write(dir.join("wintun-license.txt"), WINTUN_LICENSE).map_err(io)?;

    let s = match old {
        Some(s) => s,
        None => {
            let (name, title) = (wide(SERVICE), wide(TITLE));
            let command = wide(&format!("\"{}\" {RUN}", exe.display()));
            // SAFETY: null-terminated strings that outlive the call; nulls
            // mean no group, no dependencies, and the system's own account.
            let h = unsafe {
                CreateServiceW(
                    m.0,
                    name.as_ptr(),
                    title.as_ptr(),
                    rights,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    command.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            // SAFETY: reads this thread's last error.
            if h.is_null() && unsafe { GetLastError() } == ERROR_SERVICE_EXISTS {
                return Err("the LAN service is there but can't be changed".into());
            }
            if h.is_null() {
                return Err(os_error("couldn't add the LAN service"));
            }
            Handle(h)
        }
    };
    let access = Descriptor::new(SERVICE_ACCESS)?;
    // SAFETY: a live service handle and a valid descriptor.
    if unsafe { SetServiceObjectSecurity(s.0, DACL_SECURITY_INFORMATION, access.0) } == 0 {
        return Err(os_error("couldn't let you start the LAN service"));
    }

    // Listed in Windows' installed apps, so it can be removed there.
    let remove = format!("\"{}\" {REMOVE}", exe.display());
    for (name, value) in [
        ("DisplayName", TITLE),
        ("DisplayIcon", &exe.to_string_lossy()),
        ("UninstallString", &remove),
        ("Publisher", "timafeibielawski"),
        (
            "URLInfoAbout",
            "https://github.com/timafeibielawski/ZeroCukru",
        ),
    ] {
        let v = wide(value);
        set_value(name, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32)?;
    }
    for name in ["NoModify", "NoRepair"] {
        set_value(name, REG_DWORD, (&raw const ONE).cast(), 4)?;
    }
    // Last: from here on the app takes it for ready.
    let v = u32::from(VERSION);
    set_value("LanVersion", REG_DWORD, (&raw const v).cast(), 4)
}

static ONE: u32 = 1;

fn set_value(name: &str, kind: u32, data: *const c_void, size: u32) -> Result<(), String> {
    let (key, name) = (wide(UNINSTALL), wide(name));
    // SAFETY: null-terminated names, and `data` holds `size` bytes.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            data,
            size,
        )
    };
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32).to_string())
    }
}

fn remove() -> Result<(), String> {
    let dir = folder()?;
    let m = manager(SC_MANAGER_CONNECT)?;
    match open(&m, SERVICE_ALL_ACCESS | DELETE) {
        Some(s) => {
            stop(&s);
            // SAFETY: a live service handle opened for deleting.
            if unsafe { DeleteService(s.0) } == 0 {
                return Err(os_error("couldn't remove the LAN service"));
            }
        }
        // SAFETY: reads this thread's last error.
        None if unsafe { GetLastError() } != ERROR_SERVICE_DOES_NOT_EXIST => {
            return Err(os_error("couldn't open the LAN service"));
        }
        None => {}
    }
    delete_driver(&dir.join("wintun.dll"));
    let key = wide(UNINSTALL);
    // SAFETY: a null-terminated key of our own.
    unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, key.as_ptr()) };
    // This process may be that very exe, and the dll is still loaded: what
    // can't go now goes at the next start of Windows.
    for f in [EXE, "wintun.dll", "wintun-license.txt"] {
        delete_or_later(&dir.join(f), |p| std::fs::remove_file(p));
    }
    delete_or_later(&dir, |p| std::fs::remove_dir(p));
    Ok(())
}

fn delete_or_later(path: &Path, delete: impl Fn(&Path) -> std::io::Result<()>) {
    if delete(path).is_err() && path.exists() {
        let p = wide(&path.to_string_lossy());
        // SAFETY: a null-terminated path; null means delete.
        unsafe { MoveFileExW(p.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    }
}

/// A Windows security descriptor made from its text form.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(text: &str) -> Result<Self, String> {
        let t = wide(text);
        let mut d: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a null-terminated string; Windows allocates the result.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                t.as_ptr(),
                SDDL_REVISION_1,
                &mut d,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(os_error("couldn't work out who may use it"));
        }
        Ok(Self(d))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for us, freed once.
        unsafe { LocalFree(self.0) };
    }
}

// ---- the service itself -------------------------------------------------------

/// How long it stays around without a client.
const LINGER: Duration = Duration::from_secs(20);

static STOP: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn run() -> Result<(), String> {
    let mut name = wide(SERVICE);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: a table ending in an empty entry; returns when the service
    // has stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(os_error("not started as a service"));
    }
    Ok(())
}

fn report(h: SERVICE_STATUS_HANDLE, state: SERVICE_STATUS_CURRENT_STATE) {
    let running = state == SERVICE_RUNNING;
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if running {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    // SAFETY: the handle Windows gave this service.
    unsafe { SetServiceStatus(h, &st) };
}

unsafe extern "system" fn control(what: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    if matches!(what, SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN) {
        STOP.notify_one();
    }
    0
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let name = wide(SERVICE);
    // SAFETY: a null-terminated name and a handler that lives forever.
    let h =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), std::ptr::null()) };
    if h.is_null() {
        return;
    }
    report(h, SERVICE_RUNNING);
    if let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        rt.block_on(async {
            tokio::select! {
                _ = STOP.notified() => {}
                _ = clients(PIPE, open_card) => {}
            }
        });
        rt.shutdown_timeout(Duration::from_secs(5));
    }
    report(h, SERVICE_STOPPED);
}

fn open_card(ip: Ipv4Addr) -> Result<Arc<Wintun>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let card = Wintun::open(&exe.with_file_name("wintun.dll"), ip)?;
    trust(card.index);
    Ok(Arc::new(card))
}

/// Marks the network as a home one. As a public one, Windows' firewall
/// would keep friends out of games you already allowed at home. It still
/// asks about programs it doesn't know.
fn trust(card: u32) {
    use std::os::windows::process::CommandExt;
    let mut dir = [0u16; 260];
    // SAFETY: the buffer's real length is passed.
    let n = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    let shell = PathBuf::from(String::from_utf16_lossy(&dir[..n.min(dir.len())]))
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    // Windows needs a few seconds to notice a new network.
    let script = format!(
        "for ($i = 0; $i -lt 30; $i++) {{ \
           try {{ Set-NetConnectionProfile -InterfaceIndex {card} -NetworkCategory Private \
                  -ErrorAction Stop; break }} \
           catch {{ Start-Sleep -Seconds 1 }} }}"
    );
    let _ = Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(0x0800_0000)
        .spawn();
}

fn make_pipe(name: &str) -> Result<NamedPipeServer, String> {
    let access = Descriptor::new(PIPE_ACCESS)?;
    let mut sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.0,
        bInheritHandle: 0,
    };
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1);
    // SAFETY: valid attributes that outlive the call.
    unsafe { opts.create_with_security_attributes_raw(name, (&raw mut sa).cast()) }
        .map_err(|e| e.to_string())
}

/// Serves one app after another, until none has come for a while.
async fn clients<N: Nic>(name: &str, open: fn(Ipv4Addr) -> Result<Arc<N>, String>) {
    loop {
        // Windows may still be letting go of the one before.
        let mut made = make_pipe(name);
        for _ in 0..50 {
            if made.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            made = make_pipe(name);
        }
        let Ok(mut pipe) = made else {
            return;
        };
        match tokio::time::timeout(LINGER, pipe.connect()).await {
            Ok(Ok(())) => serve(&mut pipe, open).await,
            _ => return,
        }
        let _ = pipe.disconnect();
    }
}

/// One app: makes the card it asks for, and carries packets until either
/// side is gone. The card goes with it.
async fn serve<N: Nic>(pipe: &mut NamedPipeServer, open: fn(Ipv4Addr) -> Result<Arc<N>, String>) {
    let hello = tokio::time::timeout(Duration::from_secs(5), read_frame(pipe)).await;
    let Ok(Ok((HELLO, hello))) = hello else {
        return;
    };
    let ip = match hello[..] {
        [VERSION, a, b, c, d] if [a, b] == NET => Ipv4Addr::new(a, b, c, d),
        _ => return,
    };
    let card = tokio::task::spawn_blocking(move || open(ip)).await;
    let card = match card.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(c) => c,
        Err(e) => {
            let mut answer = vec![VERSION];
            answer.extend_from_slice(e.as_bytes());
            let _ = write_frame(pipe, HELLO, &answer).await;
            // Closing the pipe throws away what the app hasn't read yet.
            let _ = tokio::time::timeout(Duration::from_secs(5), read_frame(pipe)).await;
            return;
        }
    };
    if write_frame(pipe, HELLO, &[VERSION]).await.is_err() {
        card.close();
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(512);
    let reader = card.clone();
    let from_card = std::thread::spawn(move || {
        while let Some(p) = reader.next() {
            if check(&p, &[]).is_some_and(|(src, _)| src == ip) {
                // Full: the app can't keep up, and the packet is lost.
                let _ = tx.try_send(p);
            }
        }
    });
    let (mut r, mut w) = tokio::io::split(pipe);
    let to_app = async {
        while let Some(p) = rx.recv().await {
            if write_frame(&mut w, PACKET, &p).await.is_err() {
                break;
            }
        }
    };
    let to_card = async {
        while let Ok((kind, p)) = read_frame(&mut r).await {
            // Checked here as well, so nothing on this PC can use the card
            // to pose as another network.
            let ok = check(&p, &[]).is_some_and(|(src, dst)| {
                src.octets()[..2] == NET && src != ip && (dst == ip || for_everyone(dst))
            });
            if kind == PACKET && ok {
                card.deliver(&p);
            }
        }
    };
    tokio::select! {
        _ = to_app => {}
        _ = to_card => {}
    }
    card.close();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = from_card.join();
        drop(card);
    })
    .await;
}

// ---- the app's side ------------------------------------------------------------

/// Whether the service is set up here, and is the one this version needs.
pub fn ready() -> bool {
    let (key, name) = (wide(UNINSTALL), wide("LanVersion"));
    let (mut v, mut size) = (0u32, 4u32);
    // SAFETY: null-terminated names; the buffer is `size` bytes.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut v).cast(),
            &mut size,
        )
    };
    code == ERROR_SUCCESS && v == u32::from(VERSION)
}

/// Runs this exe with `what` ([`SETUP`] or [`REMOVE`]) as administrator;
/// Windows asks first. Waits until it is done.
pub fn ask(what: &str) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let (verb, file, args) = (wide("runas"), wide(&me.to_string_lossy()), wide(what));
    // SAFETY: the structure is zeroed, sized, and its strings outlive the
    // call; the process handle is closed.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of_val(&info) as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = args.as_ptr();
        if ShellExecuteExW(&mut info) == 0 {
            return Err(if GetLastError() == ERROR_CANCELLED {
                "Windows was told no".into()
            } else {
                os_error("couldn't ask Windows")
            });
        }
        if info.hProcess.is_null() {
            return Err("Windows didn't start it".into());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        if code == 0 {
            Ok(())
        } else {
            Err("it didn't work".into())
        }
    }
}

/// Starts the service unless it runs, and returns its process.
fn start() -> Result<u32, String> {
    let m = manager(SC_MANAGER_CONNECT)?;
    let s = open(&m, SERVICE_START | SERVICE_QUERY_STATUS)
        .ok_or_else(|| os_error("couldn't open the LAN service"))?;
    // SAFETY: a live service handle, no arguments.
    let ok = unsafe { StartServiceW(s.0, 0, std::ptr::null()) } != 0;
    // SAFETY: reads this thread's last error.
    if !ok && unsafe { GetLastError() } != ERROR_SERVICE_ALREADY_RUNNING {
        return Err(os_error("couldn't start the LAN service"));
    }
    Ok(status(&s).map_or(0, |st| st.dwProcessId))
}

/// Gets the card with address `ip`. It lasts as long as the pipe.
pub async fn connect(ip: Ipv4Addr) -> Result<NamedPipeClient, String> {
    let since = Instant::now();
    loop {
        // It may be on its way out from the call before: then it has to be
        // started once more.
        let err = match tokio::task::spawn_blocking(start).await {
            Ok(Ok(pid)) => match ClientOptions::new().open(PIPE) {
                Ok(pipe) if server_of(&pipe) == Some(pid) => return greet(pipe, ip).await,
                Ok(_) => "something else answers for the LAN service".to_string(),
                Err(e) => e.to_string(),
            },
            Ok(Err(e)) => e,
            Err(e) => e.to_string(),
        };
        if since.elapsed() > Duration::from_secs(15) {
            return Err(err);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn server_of(pipe: &NamedPipeClient) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    let mut pid = 0;
    // SAFETY: a live pipe handle.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle().cast(), &mut pid) };
    (ok != 0).then_some(pid)
}

async fn greet(mut pipe: NamedPipeClient, ip: Ipv4Addr) -> Result<NamedPipeClient, String> {
    let [a, b, c, d] = ip.octets();
    write_frame(&mut pipe, HELLO, &[VERSION, a, b, c, d])
        .await
        .map_err(|e| e.to_string())?;
    // The very first time Windows installs the driver, which takes a while.
    let answer = tokio::time::timeout(Duration::from_secs(60), read_frame(&mut pipe))
        .await
        .map_err(|_| "the LAN service doesn't answer")?
        .map_err(|e| e.to_string())?;
    match answer {
        (HELLO, a) if a == [VERSION] => Ok(pipe),
        (HELLO, a) if a.len() > 1 => Err(String::from_utf8_lossy(&a[1..]).into_owned()),
        _ => Err("the LAN service gave an odd answer".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_packet;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};

    /// A card that sends whatever it is handed straight back out, once
    /// with the addresses swapped and once as it came.
    struct Echo {
        out: Mutex<Option<Sender<Vec<u8>>>>,
        back: Mutex<Receiver<Vec<u8>>>,
    }

    impl Nic for Echo {
        fn next(&self) -> Option<Vec<u8>> {
            self.back
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .ok()
        }
        fn deliver(&self, p: &[u8]) {
            let mut swapped = p.to_vec();
            swapped[12..16].copy_from_slice(&p[16..20]);
            swapped[16..20].copy_from_slice(&p[12..16]);
            if let Some(o) = &*self
                .out
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                let _ = o.send(p.to_vec());
                let _ = o.send(swapped);
            }
        }
        fn close(&self) {
            self.out
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
        }
    }

    const ME: Ipv4Addr = Ipv4Addr::new(10, 77, 1, 1);

    fn echo(ip: Ipv4Addr) -> Result<Arc<Echo>, String> {
        if ip != ME {
            return Err("no card today".into());
        }
        let (tx, rx) = channel();
        Ok(Arc::new(Echo {
            out: Mutex::new(Some(tx)),
            back: Mutex::new(rx),
        }))
    }

    /// The whole conversation over a real pipe, with a stand-in card.
    #[tokio::test(flavor = "multi_thread")]
    async fn packets_pass_the_pipe_checked_both_ways() {
        let name: &'static str =
            Box::leak(format!(r"\\.\pipe\ZeroCukruLanTest{}", std::process::id()).into());
        tokio::spawn(clients(name, echo));
        let join = |ip| async move {
            let mut why = None;
            for _ in 0..100 {
                match ClientOptions::new().open(name) {
                    Ok(p) => return greet(p, ip).await,
                    Err(e) => why = Some(e),
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no pipe: {why:?}");
        };
        // An error comes back as text, and the next one is served.
        let e = join(Ipv4Addr::new(10, 77, 9, 9)).await.err().unwrap();
        assert_eq!(e, "no card today");

        let mut pipe = join(ME).await.unwrap();
        let friend = Ipv4Addr::new(10, 77, 2, 2);
        for bad in [
            test_packet(Ipv4Addr::new(8, 8, 8, 8), ME, 9, 25565, b"outsider"),
            test_packet(friend, Ipv4Addr::new(192, 168, 1, 1), 9, 25565, b"home"),
            test_packet(ME, ME, 9, 25565, b"myself"),
            test_packet(friend, ME, 9, 445, b"files"),
        ] {
            write_frame(&mut pipe, PACKET, &bad).await.unwrap();
        }
        let good = test_packet(friend, ME, 9999, 25565, b"hi");
        write_frame(&mut pipe, PACKET, &good).await.unwrap();
        // The first thing back is the answer to the good one: the bad ones
        // never got in, and its copy "from" the friend didn't get out.
        let (kind, p) = read_frame(&mut pipe).await.unwrap();
        assert_eq!((kind, &p[28..]), (PACKET, &b"hi"[..]));
        assert_eq!(check(&p, &[]), Some((ME, friend)));

        // Gone and back again, as between two calls.
        drop(pipe);
        join(ME).await.unwrap();
    }

    /// The driver we ship is the official one, untouched.
    #[test]
    fn the_driver_is_there() {
        assert_eq!(WINTUN_DLL.len(), 427_552);
        assert_eq!(&WINTUN_DLL[..2], b"MZ");
    }

    /// The real service and card, which must be set up here. Only on
    /// request: it changes the PC's network while it runs.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn the_real_card_carries_packets() {
        use tokio::net::UdpSocket;
        assert!(ready(), "not set up");
        let friend = Ipv4Addr::new(10, 77, 2, 2);
        for round in 0..2 {
            let since = Instant::now();
            let mut pipe = connect(ME).await.unwrap();
            println!("round {round}: card up after {:?}", since.elapsed());
            // Windows takes a moment to use a new address.
            tokio::time::sleep(Duration::from_secs(2)).await;
            // Not bound to the card: Windows has to pick it by itself.
            let game = UdpSocket::bind("0.0.0.0:0").await.unwrap();
            let port = game.local_addr().unwrap().port();
            game.set_broadcast(true).unwrap();
            for (to, text) in [
                (Ipv4Addr::BROADCAST, "limited broadcast"),
                (Ipv4Addr::new(10, 77, 255, 255), "network broadcast"),
                (Ipv4Addr::new(224, 0, 2, 60), "minecraft multicast"),
                (friend, "straight to a friend"),
            ] {
                game.send_to(text.as_bytes(), (to, 6112)).await.unwrap();
                let p = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let (_, p) = read_frame(&mut pipe).await.unwrap();
                        if p.ends_with(text.as_bytes()) {
                            break p;
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("{text} didn't come out of the card"));
                assert_eq!(check(&p, &[]), Some((ME, to)), "{text}");
                assert_eq!(crate::header_sum(&p), 0xffff, "{text}");
            }
            let answer = test_packet(friend, ME, 6112, port, b"welcome");
            write_frame(&mut pipe, PACKET, &answer).await.unwrap();
            let mut b = [0; 100];
            let (n, from) = tokio::time::timeout(Duration::from_secs(5), game.recv_from(&mut b))
                .await
                .expect("the answer didn't arrive")
                .unwrap();
            assert_eq!((&b[..n], from), (&b"welcome"[..], (friend, 6112).into()));
            println!("round {round}: packets pass both ways");
            if let Ok(s) = std::env::var("ZC_LAN_HOLD") {
                tokio::time::sleep(Duration::from_secs(s.parse().unwrap())).await;
            }
        }
    }

    #[test]
    fn the_access_rules_are_valid() {
        assert!(Descriptor::new(SERVICE_ACCESS).is_ok());
        assert!(Descriptor::new(PIPE_ACCESS).is_ok());
    }
}
