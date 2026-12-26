//! ZeroCukru application core shared by the desktop window (`zerocukru`)
//! and the terminal client (`zerocukru-cli`).

pub mod app;
pub mod archive;
pub mod crash;
mod flight;
pub mod guard;
pub mod lan;
pub mod media;
#[cfg(test)]
mod netem;
mod picture;
pub mod stats;
pub mod store;
#[cfg(test)]
mod tests;
pub mod transfer;
pub mod update;

use std::path::PathBuf;

pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// `%APPDATA%\ZeroCukru` on Windows, `$XDG_DATA_HOME/ZeroCukru` or
/// `~/.local/share/ZeroCukru` on Linux.
pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ZeroCukru")
}

/// Options shared by both front ends.
pub struct Args {
    pub data: PathBuf,
    pub local: bool,
    pub restore: Option<PathBuf>,
    /// The portable exe this one updated from, to delete once it has quit.
    pub replace: Option<PathBuf>,
    /// Start hidden in the tray.
    pub tray: bool,
}

pub fn parse_args(usage: &str) -> AppResult<Args> {
    let mut args = Args {
        data: default_data_dir(),
        local: false,
        restore: None,
        replace: None,
        tray: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => args.data = it.next().ok_or("--data needs a folder")?.into(),
            "--local" => args.local = true,
            "--tray" => args.tray = true,
            "--replace" => args.replace = Some(it.next().ok_or("--replace needs an exe")?.into()),
            "--restore" => {
                args.restore = Some(it.next().ok_or("--restore needs an account file")?.into())
            }
            "--help" | "-h" => {
                println!(
                    "{usage} [--data <folder>] [--restore <account file>] [--local]\n\n  \
                     --data     profile folder (default: {})\n  \
                     --restore  set up this PC with an exported account\n  \
                     --local    no relays: direct connections on this network only",
                    default_data_dir().display()
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}
