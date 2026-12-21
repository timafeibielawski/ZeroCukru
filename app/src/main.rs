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

fn main() -> eframe::Result {
    // After an update or a restart, the copy that started us may still be
    // closing.
    #[cfg(windows)]
    zerocukru::update::wait_for_previous();
    #[cfg(windows)]
    if already_running() {
        return Ok(());
    }
    // Without a console there is nowhere to print argument errors, so bad
    // arguments fall back to the defaults.
    let args = zerocukru::parse_args("zerocukru").unwrap_or_else(|_| zerocukru::Args {
        data: zerocukru::default_data_dir(),
        local: false,
        restore: None,
        replace: None,
    });
    if let Some(old) = args.replace.clone() {
        zerocukru::update::remove_old(old);
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ZeroCukru")
            // Our own title bar and edges (see gui::window_buttons).
            .with_decorations(false)
            .with_inner_size([993.0, 998.0])
            .with_min_inner_size([993.0, 998.0])
            .with_drag_and_drop(true)
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon-128.rgba").to_vec(),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    };
    eframe::run_native(
        "ZeroCukru",
        options,
        Box::new(|cc| {
            gui::theme::apply(&cc.egui_ctx);
            Ok(Box::new(gui::Gui::new(cc.egui_ctx.clone(), args)))
        }),
    )
}
