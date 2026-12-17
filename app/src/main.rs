//! ZeroCukru: terminal front end for milestone 1. The Aero-style GUI comes later
//! and will drive the same `App`.

mod app;
mod store;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use tokio::io::{AsyncBufReadExt, BufReader};
use zc_core::Identity;

use app::App;

pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Args {
    data: PathBuf,
    local: bool,
    restore: Option<PathBuf>,
}

fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ZeroCukru")
}

fn parse_args() -> AppResult<Args> {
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
                    "zerocukru [--data <folder>] [--restore <backup file>] [--local]\n\n  \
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

/// `ZC_PASSPHRASE` lets scripts and tests skip the prompt.
fn passphrase(prompt: &str) -> AppResult<String> {
    if let Ok(p) = std::env::var("ZC_PASSPHRASE") {
        return Ok(p);
    }
    Ok(rpassword::prompt_password(prompt)?)
}

fn new_passphrase() -> AppResult<String> {
    let p = passphrase("Choose a passphrase for this profile: ")?;
    if std::env::var("ZC_PASSPHRASE").is_err() && p != passphrase("Repeat it: ")? {
        return Err("passphrases do not match".into());
    }
    if p.chars().count() < 8 {
        return Err("use at least 8 characters".into());
    }
    Ok(p)
}

fn unlock(args: &Args) -> AppResult<store::Unlocked> {
    if store::exists(&args.data) {
        if args.restore.is_some() {
            return Err(format!("a profile already exists in {}", args.data.display()).into());
        }
        return store::unlock(&args.data, &passphrase("Passphrase: ")?);
    }
    let identity = match &args.restore {
        Some(file) => {
            Identity::import_backup(&passphrase("Backup passphrase: ")?, &std::fs::read(file)?)?
        }
        None => {
            println!("Creating a new identity in {}", args.data.display());
            Identity::generate()?
        }
    };
    let unlocked = store::create(&args.data, &new_passphrase()?, identity)?;
    println!(
        "Tip: make a backup with /backup <file>. Without it, losing this PC loses the account."
    );
    Ok(unlocked)
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run() -> AppResult<()> {
    let args = parse_args()?;
    let unlocked = unlock(&args)?;
    let config = zc_net::Config {
        use_relays: !args.local,
    };
    let (mut app, mut events) = App::open(&args.data, unlocked, config).await?;
    println!(
        "ZeroCukru {} — you are {}",
        env!("CARGO_PKG_VERSION"),
        app.peer_id().short()
    );
    println!("Type /help for commands.");
    app.startup_sync()?;

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { break };
                let trimmed = line.trim();
                if trimmed == "/quit" {
                    break;
                }
                let result = match trimmed.strip_prefix("/backup") {
                    Some(path) if !path.trim().is_empty() => {
                        new_passphrase()
                            .and_then(|p| app.export_backup(path.trim().as_ref(), &p))
                            .map(|_| vec!["Backup written. Keep it somewhere safe.".to_string()])
                    }
                    _ => app.command(trimmed).await,
                };
                match result {
                    Ok(out) => out.iter().for_each(|l| println!("{l}")),
                    Err(e) => println!("! {e}"),
                }
            }
            Some(event) = events.recv() => match app.handle(event) {
                Ok(out) => out.iter().for_each(|l| println!("{l}")),
                Err(e) => println!("! {e}"),
            },
        }
    }
    app.shutdown().await;
    Ok(())
}
