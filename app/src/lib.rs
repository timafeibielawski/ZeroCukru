//! ZeroCukru application core shared by the desktop window (`zerocukru`)
//! and the terminal client (`zerocukru-cli`).

pub mod app;
pub mod media;
pub mod store;
#[cfg(test)]
mod tests;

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
}

pub fn parse_args(usage: &str) -> AppResult<Args> {
    let mut args = Args {
        data: default_data_dir(),
        local: false,
        restore: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data" => args.data = it.next().ok_or("--data needs a folder")?.into(),
            "--local" => args.local = true,
            "--restore" => {
                args.restore = Some(it.next().ok_or("--restore needs a backup file")?.into())
            }
            "--help" | "-h" => {
                println!(
                    "{usage} [--data <folder>] [--restore <backup file>] [--local]\n\n  \
                     --data     profile folder (default: {})\n  \
                     --restore  create this profile from an identity backup\n  \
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
