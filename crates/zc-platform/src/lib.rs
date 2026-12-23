//! OS-specific backends behind shared traits (Windows, Linux). See docs/DESIGN.md §15.

pub mod autostart;
pub mod clipboard;
pub mod dialog;
pub mod keystore;
pub mod localtime;
pub mod shortcuts;
pub mod tray;
