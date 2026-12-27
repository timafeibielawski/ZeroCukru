//! ZeroCukru desktop app.

// No console window behind the app on Windows; `zerocukru-cli` is the
// terminal version.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod gui;

use eframe::egui;

#[cfg(windows)]
fn already_running() -> bool {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    static INSTANCE: OnceLock<isize> = OnceLock::new();
    let name: Vec<u16> = "Local\\ZeroCukru.Desktop.SingleInstance\0"
        .encode_utf16()
        .collect();
    // Keep the handle alive for the process lifetime; Windows removes the
    // named mutex as soon as the last handle closes.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
        true
    } else {
        let _ = INSTANCE.set(handle as isize);
        false
    }
}

fn main() {
    // The LAN service, or setting it up as administrator.
    #[cfg(windows)]
    if let Some(code) = zc_lan::service::run_if_asked() {
        std::process::exit(code);
    }
    // A second copy that only watches the app for crashes.
    if let Some(pid) = zerocukru::guard::asked_to_watch() {
        zerocukru::guard::watch(pid);
        return;
    }
    // After an update or a restart, the copy that started us may still be
    // closing.
    #[cfg(windows)]
    zerocukru::update::wait_for_previous();
    #[cfg(windows)]
    if already_running() {
        // Started by hand while it sits in the tray: open that one. It may
        // still be starting itself.
        if !std::env::args().any(|a| a == "--tray") {
            for _ in 0..50 {
                if zc_platform::tray::show_running() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        return;
    }
    // Without a console there is nowhere to print argument errors, so bad
    // arguments fall back to the defaults.
    let args = zerocukru::parse_args("zerocukru").unwrap_or_else(|_| zerocukru::Args {
        data: zerocukru::default_data_dir(),
        local: false,
        restore: None,
        replace: None,
        tray: false,
    });
    zerocukru::crash::start(&args.data);
    if let Some(old) = args.replace.clone() {
        zerocukru::update::remove_old(old);
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ZeroCukru")
        // Our own title bar and edges (see gui::window_buttons).
        .with_decorations(false)
        .with_inner_size(gui::OPEN_SIZE)
        .with_min_inner_size(gui::MIN_SIZE)
        .with_drag_and_drop(true)
        .with_icon(egui::IconData {
            rgba: include_bytes!("../assets/icon-128.rgba").to_vec(),
            width: 128,
            height: 128,
        });
    if args.tray {
        // eframe always shows a window once it has drawn it. Out of sight and
        // without focus, nobody sees that before gui::manage_window hides it.
        viewport = viewport.with_position(gui::OFF_SCREEN).with_active(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let ran = eframe::run_native(
        "ZeroCukru",
        options,
        Box::new(|cc| {
            gui::theme::apply(&cc.egui_ctx);
            Ok(Box::new(gui::Gui::new(cc.egui_ctx.clone(), args)))
        }),
    );
    if ran.is_err() {
        // Told apart from being ended on purpose, so the guard tries again.
        std::process::exit(zerocukru::guard::FAILED);
    }
}
