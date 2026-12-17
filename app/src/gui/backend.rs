//! Runs `App` on a tokio runtime in its own thread. The window talks to it
//! only through channels, so a slow network call never freezes the UI.

use eframe::egui;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use tokio::sync::mpsc;
use zc_core::Identity;
use zerocukru::app::{App, Snapshot, Streams, is_chat_line};
use zerocukru::media::MediaShared;
use zerocukru::{AppResult, Args, store};

pub enum ToBackend {
    /// Unlock the profile, or create it if there is none yet.
    Open {
        passphrase: String,
    },
    Command(String),
    /// A chat message, sent as typed.
    Say(String),
    Backup {
        path: String,
        passphrase: String,
    },
}

pub enum ToUi {
    /// Unlocked; the window reads talk levels and video from this.
    Opened(Arc<MediaShared>),
    Snapshot(Box<Snapshot>),
    Notice(String),
    Error(String),
    /// An approved invite ticket to show with a Copy button.
    Ticket(String),
}

pub struct Handle {
    pub tx: mpsc::UnboundedSender<ToBackend>,
    pub rx: std_mpsc::Receiver<ToUi>,
}

impl Handle {
    pub fn send(&self, msg: ToBackend) {
        let _ = self.tx.send(msg);
    }
}

pub fn spawn(ctx: egui::Context, args: Args) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std_mpsc::channel();
    std::thread::Builder::new()
        .name("zerocukru-backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(run(ctx, args, rx, ui_tx));
        })
        .expect("spawn backend thread");
    Handle { tx, rx: ui_rx }
}

struct Ui {
    ctx: egui::Context,
    tx: std_mpsc::Sender<ToUi>,
}

impl Ui {
    fn send(&self, msg: ToUi) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }

    fn deliver(&self, result: AppResult<Vec<String>>) {
        match result {
            Ok(lines) => {
                for line in lines {
                    if let Some(ticket) = line.lines().find(|l| l.starts_with("zc1")) {
                        self.send(ToUi::Ticket(ticket.to_string()));
                        self.send(ToUi::Notice(line.lines().next().unwrap_or("").to_string()));
                    } else if !is_chat_line(&line) {
                        self.send(ToUi::Notice(line));
                    }
                }
            }
            Err(e) => self.send(ToUi::Error(e.to_string())),
        }
    }
}

fn unlock_or_create(args: &Args, passphrase: &str) -> AppResult<store::Unlocked> {
    if store::exists(&args.data) {
        return store::unlock(&args.data, passphrase).map_err(|_| "wrong passphrase".into());
    }
    if passphrase.chars().count() < 8 {
        return Err("use at least 8 characters".into());
    }
    store::create(&args.data, passphrase, Identity::generate()?)
}

async fn run(
    ctx: egui::Context,
    args: Args,
    mut rx: mpsc::UnboundedReceiver<ToBackend>,
    tx: std_mpsc::Sender<ToUi>,
) {
    let ui = Ui { ctx, tx };
    let config = || zc_net::Config {
        use_relays: !args.local,
    };

    let (mut app, streams) = loop {
        match rx.recv().await {
            Some(ToBackend::Open { passphrase }) => {
                let opened = match unlock_or_create(&args, &passphrase) {
                    Ok(unlocked) => App::open(&args.data, unlocked, config()).await,
                    Err(e) => Err(e),
                };
                match opened {
                    Ok(v) => break v,
                    Err(e) => ui.send(ToUi::Error(e.to_string())),
                }
            }
            Some(_) => {}
            None => return,
        }
    };
    let Streams {
        mut events,
        mut media,
        mut internal,
    } = streams;
    let shared = app.media_shared();
    {
        let ctx = ui.ctx.clone();
        shared.set_repaint(move || ctx.request_repaint());
    }
    ui.send(ToUi::Opened(shared));
    if let Err(e) = app.startup_sync() {
        ui.send(ToUi::Error(e.to_string()));
    }
    ui.send(ToUi::Snapshot(Box::new(app.snapshot())));

    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                None => break,
                Some(ToBackend::Command(line)) => ui.deliver(app.command(&line).await),
                Some(ToBackend::Say(text)) => ui.deliver(app.send_text(&text)),
                Some(ToBackend::Backup { path, passphrase }) => ui.deliver(
                    app.export_backup(path.as_ref(), &passphrase)
                        .map(|_| vec![format!("Backup written to {path}. Keep it somewhere safe.")]),
                ),
                Some(ToBackend::Open { .. }) => {}
            },
            Some(event) = events.recv() => ui.deliver(app.handle(event)),
            Some(ev) = internal.recv() => ui.deliver(app.internal_event(ev)),
            // Media is high-rate and changes nothing the snapshot shows.
            Some(m) = media.recv() => {
                app.media_event(m);
                continue;
            }
        }
        ui.send(ToUi::Snapshot(Box::new(app.snapshot())));
    }
    app.shutdown().await;
}
