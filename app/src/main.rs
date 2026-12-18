//! ZeroCukru desktop app.

// No console window behind the app on Windows; `zerocukru-cli` is the
// terminal version.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod gui;

use eframe::egui;

fn main() -> eframe::Result {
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
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size([640.0, 420.0])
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
