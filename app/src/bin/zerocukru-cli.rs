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
    if let Some(file) = &args.restore {
        return store::import_account(&args.data, file, &passphrase("Passphrase: ")?);
    }
    println!("Creating a new account in {}", args.data.display());
    let unlocked = store::create(&args.data, &new_passphrase()?, Identity::generate()?)?;
    println!("Tip: /export <file> saves your account to open on another PC.");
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
        ..Default::default()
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
                let result = match trimmed.strip_prefix("/export") {
                    Some(path) if !path.trim().is_empty() => {
                        passphrase("Passphrase: ")
                            .and_then(|p| store::export_account(&args.data, &p, path.trim().as_ref()))
                            .map(|_| vec!["Account saved. Open it on the other PC with your passphrase.".to_string()])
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
