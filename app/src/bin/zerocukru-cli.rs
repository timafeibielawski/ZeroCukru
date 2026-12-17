//! ZeroCukru terminal client. Drives the same `App` as the desktop window.

use tokio::io::{AsyncBufReadExt, BufReader};
use zc_core::Identity;
use zerocukru::app::App;
use zerocukru::{AppResult, Args, parse_args, store};

/// Asked with echo off. There is deliberately no environment variable or
/// argument for it: those end up in shell history and process lists.
fn passphrase(prompt: &str) -> AppResult<String> {
    Ok(rpassword::prompt_password(prompt)?)
}

fn new_passphrase() -> AppResult<String> {
    let p = passphrase("Choose a passphrase for this profile: ")?;
    if p != passphrase("Repeat it: ")? {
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
    let args = parse_args("zerocukru-cli")?;
    let unlocked = unlock(&args)?;
    let config = zc_net::Config {
        use_relays: !args.local,
    };
    let (mut app, streams) = App::open(&args.data, unlocked, config).await?;
    let zerocukru::app::Streams {
        mut events,
        mut media,
        mut internal,
    } = streams;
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
            Some(m) = media.recv() => app.media_event(m),
            Some(ev) = internal.recv() => match app.internal_event(ev) {
                Ok(out) => out.iter().for_each(|l| println!("{l}")),
                Err(e) => println!("! {e}"),
            },
        }
    }
    app.shutdown().await;
    Ok(())
}
