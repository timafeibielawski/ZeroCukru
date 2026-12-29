//! Runs `App` on a tokio runtime in its own thread. The window talks to it
//! only through channels, so a slow network call never freezes the UI.

use eframe::egui;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use tokio::sync::mpsc;
use tokio::time::{Duration, MissedTickBehavior};
use zc_core::Identity;
use zerocukru::app::{App, ChatNotice, Snapshot, Streams, is_chat_line};
use zerocukru::media::MediaShared;
use zerocukru::{AppResult, Args, store};

pub enum ToBackend {
    /// Sign in to the account on this PC.
    SignIn {
        passphrase: String,
        remember: bool,
    },
    /// Create the account on this PC.
    Create {
        name: String,
        passphrase: String,
        /// A reminder shown on the sign-in screen; may be empty.
        hint: String,
        remember: bool,
    },
    /// Set up this PC with an account file from another one.
    Import {
        path: String,
        passphrase: String,
        remember: bool,
    },
    Command(String),
    /// A chat message, sent as typed.
    Say(String),
    /// Preview an encrypted file directly from the local vault.
    PreviewAudioFile(String),
    /// The bytes of a picture in the vault, for its thumbnail in the chat.
    PreviewImageFile(String),
    PreviewVideoFile(String),
    PausePreview(bool),
    /// Restart the sound of a file in the player at this many ms, paused or not.
    SeekPreview {
        id: String,
        ms: u64,
        paused: bool,
    },
    /// Our profile picture, from the crop box (PNG bytes).
    Picture(Vec<u8>),
    /// The window is away (unfocused, minimized, in the tray) with nothing
    /// playing in it.
    Away(bool),
    StopVideoPreview,
    ExportAccount {
        path: String,
        passphrase: String,
    },
    /// The window is gone: say goodbye, save and stop.
    Quit,
    /// Closes the account; this PC asks for the passphrase next time.
    SignOut,
    /// Removes the account from this PC for good.
    DeleteAccount {
        passphrase: String,
    },
}

pub enum ToUi {
    /// Unlocked; the window reads talk levels and video from this.
    Opened(Arc<MediaShared>),
    /// Back to the sign-in screen.
    SignedOut,
    /// The account is gone from this PC; back to "create your account".
    Deleted,
    /// Delete stopped partway; the text says what is left.
    DeleteFailed(String),
    Snapshot(Box<Snapshot>),
    /// A picture from the vault (or why it can't be shown), by file id.
    ImagePreview {
        id: String,
        data: Result<Vec<u8>, String>,
    },
    /// Someone wrote in a chat.
    Chat(ChatNotice),
    VideoPreview {
        title: String,
        data: Vec<u8>,
    },
    Notice(String),
    Error(String),
    /// An approved invite ticket to show with a Copy button.
    /// Our new invite: its short code (none when offline) and long form.
    Ticket {
        code: Option<String>,
        ticket: String,
    },
}

pub struct Handle {
    pub tx: mpsc::UnboundedSender<ToBackend>,
    pub rx: std_mpsc::Receiver<ToUi>,
    /// Closes when the backend has ended.
    ended: std_mpsc::Receiver<()>,
}

impl Handle {
    pub fn send(&self, msg: ToBackend) {
        let _ = self.tx.send(msg);
    }

    /// Ends the backend and waits for it, but not for ever.
    pub fn quit(&self) {
        self.send(ToBackend::Quit);
        let _ = self.ended.recv_timeout(QUIT_WAIT);
    }
}

/// Telling friends we leave and saving takes well under a second; closing
/// connections on a bad network may take longer.
const QUIT_WAIT: Duration = Duration::from_secs(5);

pub fn spawn(ctx: egui::Context, args: Args) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = std_mpsc::channel();
    let (ending, ended) = std_mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("zerocukru-backend".into())
        .spawn(move || {
            let _ending = ending;
            let began = std::time::Instant::now();
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            let session = std::panic::AssertUnwindSafe(|| rt.block_on(run(ctx, args, rx, ui_tx)));
            if std::panic::catch_unwind(session).is_err() && !cfg!(test) {
                start_over(began.elapsed());
            }
        })
        .expect("spawn backend thread");
    Handle {
        tx,
        rx: ui_rx,
        ended,
    }
}

/// The account's side is gone, and a window without it only looks alive:
/// nothing arrives and nothing goes out. A fresh start is better.
fn start_over(ran_for: Duration) -> ! {
    // The guard does it, or else we do, but never in a loop.
    if !zerocukru::guard::on() && ran_for > Duration::from_secs(60) {
        let _ = zerocukru::update::relaunch(None, false);
    }
    std::process::exit(zerocukru::guard::FAILED);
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
                        self.send(ToUi::Ticket {
                            code: line.lines().find_map(zc_core::code::parse),
                            ticket: ticket.to_string(),
                        });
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

fn create(args: &Args, name: &str, passphrase: &str) -> AppResult<store::Unlocked> {
    if store::exists(&args.data) {
        return Err("This PC already has an account. Sign in instead.".into());
    }
    if name.trim().is_empty() {
        return Err("Choose a username.".into());
    }
    if passphrase.chars().count() < 8 {
        return Err("Use at least 8 characters for the password.".into());
    }
    store::create(&args.data, passphrase, Identity::generate()?)
}

/// What ended a signed-in session.
enum End {
    /// The network changed under us: open the account again.
    Moved,
    Quit,
    SignedOut,
    Deleted,
    /// Delete was asked for but files are left; the text says which.
    DeleteFailed(String),
}

type Opened = (App, Streams, Option<String>);

async fn run(
    ctx: egui::Context,
    args: Args,
    mut rx: mpsc::UnboundedReceiver<ToBackend>,
    tx: std_mpsc::Sender<ToUi>,
) {
    let ui = Ui { ctx, tx };
    // A remembered account opens without asking, but only at start: after
    // signing out the window asks again.
    let mut opened = open_remembered(&ui, &args).await;
    loop {
        let session = match opened.take() {
            Some(v) => v,
            None => match sign_in(&ui, &args, &mut rx).await {
                Some(v) => v,
                None => return,
            },
        };
        match run_session(&ui, &args, &mut rx, session).await {
            End::Quit => return,
            End::Moved => {
                opened = open_remembered(&ui, &args).await;
                if opened.is_none() {
                    ui.send(ToUi::SignedOut);
                }
            }
            End::SignedOut => ui.send(ToUi::SignedOut),
            End::Deleted => ui.send(ToUi::Deleted),
            End::DeleteFailed(e) => ui.send(ToUi::DeleteFailed(e)),
        }
    }
}

fn config(args: &Args) -> zc_net::Config {
    zc_net::Config {
        use_relays: !args.local,
        around_vpn: super::around_vpn(&args.data),
        ..Default::default()
    }
}

async fn open_remembered(ui: &Ui, args: &Args) -> Option<Opened> {
    if !store::is_remembered(&args.data) {
        return None;
    }
    let Some(unlocked) = store::unlock_remembered(&args.data) else {
        ui.send(ToUi::Error(
            "This PC can't sign you in by itself any more. Enter your password.".into(),
        ));
        return None;
    };
    match App::open(&args.data, unlocked, config(args)).await {
        Ok((app, streams)) => Some((app, streams, None)),
        Err(e) => {
            ui.send(ToUi::Error(e.to_string()));
            None
        }
    }
}

/// Waits for the window's sign-in, account creation or account file.
async fn sign_in(
    ui: &Ui,
    args: &Args,
    rx: &mut mpsc::UnboundedReceiver<ToBackend>,
) -> Option<Opened> {
    loop {
        let (unlocked, remember, name) = match rx.recv().await? {
            ToBackend::SignIn {
                passphrase,
                remember,
            } => (
                store::unlock(&args.data, &passphrase)
                    .map_err(|_| "That password isn't right.".into()),
                remember,
                None,
            ),
            ToBackend::Create {
                name,
                passphrase,
                hint,
                remember,
            } => {
                let made = create(args, &name, &passphrase);
                if made.is_ok()
                    && let Err(e) = store::save_hint(&args.data, &hint)
                {
                    ui.send(ToUi::Notice(format!(
                        "Couldn't keep the password hint: {e}"
                    )));
                }
                (made, remember, Some(name))
            }
            ToBackend::Import {
                path,
                passphrase,
                remember,
            } => (
                store::import_account(&args.data, path.trim().as_ref(), &passphrase),
                remember,
                None,
            ),
            ToBackend::Quit => return None,
            _ => continue,
        };
        let unlocked = match unlocked {
            Ok(u) => u,
            Err(e) => {
                ui.send(ToUi::Error(e.to_string()));
                continue;
            }
        };
        if !remember {
            let _ = store::forget(&args.data);
        } else if zc_platform::keystore::available()
            && let Err(e) = store::remember(&args.data, &unlocked)
        {
            ui.send(ToUi::Notice(format!("Couldn't keep you signed in: {e}")));
        }
        match App::open(&args.data, unlocked, config(args)).await {
            Ok((app, streams)) => return Some((app, streams, name)),
            Err(e) => ui.send(ToUi::Error(e.to_string())),
        }
    }
}

/// Whether the network card in use is another than `used` for the second
/// time in a row (`before`: what was seen the first time). Being offline is
/// no change: the same address may come back.
fn card_changed(used: Option<std::net::Ipv4Addr>, before: &mut Option<std::net::Ipv4Addr>) -> bool {
    let now = zc_net::around::address().filter(|a| Some(*a) != used);
    let again = now.is_some() && now == *before;
    *before = now;
    again
}

async fn run_session(
    ui: &Ui,
    args: &Args,
    rx: &mut mpsc::UnboundedReceiver<ToBackend>,
    (mut app, streams, name): Opened,
) -> End {
    let Streams {
        mut events,
        mut media,
        mut internal,
    } = streams;
    let shared = app.media_shared();
    {
        let ctx = ui.ctx.clone();
        shared.set_repaint(move || super::remote::repaint_all(&ctx));
    }
    ui.send(ToUi::Opened(shared));
    // A new account takes the username it was created with.
    if let Some(name) = name {
        ui.deliver(app.command(&format!("/name {}", name.trim())).await);
    }
    if let Err(e) = app.startup_sync() {
        ui.send(ToUi::Error(e.to_string()));
    }
    let mut shown_name = String::new();
    let mut publish = |app: &App| {
        let snap = app.snapshot();
        if snap.me != shown_name {
            let _ = store::save_name(&args.data, &snap.me);
            shown_name = snap.me.clone();
        }
        ui.send(ToUi::Snapshot(Box::new(snap)));
    };
    publish(&app);
    // Bound to a network card's address, which another Wi-Fi changes.
    let mut around = !args.local && super::around_vpn(&args.data);
    let mut other_card = None;
    let mut presence_tick = tokio::time::interval(Duration::from_secs(5));
    presence_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    presence_tick.tick().await;

    loop {
        tokio::select! {
            _ = presence_tick.tick() => {
                if around && card_changed(app.around(), &mut other_card) {
                    // Only without asking for the password.
                    if store::is_remembered(&args.data) {
                        app.shutdown().await;
                        return End::Moved;
                    }
                    around = false;
                    ui.send(ToUi::Notice(
                        "Your network changed. Press Refresh to go around the VPN again.".into(),
                    ));
                }
                ui.deliver(Ok(app.voice_tick()));
            }
            msg = rx.recv() => match msg {
                None => break,
                Some(ToBackend::Command(line)) => ui.deliver(app.command(&line).await),
                Some(ToBackend::Say(text)) => ui.deliver(app.send_text(&text)),
                Some(ToBackend::PreviewAudioFile(id)) => {
                    ui.deliver(app.preview_audio_from_vault(&id));
                }
                Some(ToBackend::PreviewImageFile(id)) => {
                    let data = app
                        .preview_image_from_vault(&id)
                        .map(|(_, data)| data)
                        .map_err(|e| e.to_string());
                    ui.send(ToUi::ImagePreview { id, data });
                }
                Some(ToBackend::PreviewVideoFile(id)) => match app.video_from_vault(&id) {
                    Ok((title, data)) => ui.send(ToUi::VideoPreview { title, data }),
                    Err(e) => ui.send(ToUi::Error(e.to_string())),
                },
                Some(ToBackend::Away(away)) => app.set_away(away),
                Some(ToBackend::Picture(bytes)) => ui.deliver(app.set_picture_bytes(&bytes)),
                Some(ToBackend::StopVideoPreview) => {
                    ui.deliver(app.command("/preview stop").await);
                }
                Some(ToBackend::PausePreview(paused)) => app.pause_local_preview(paused),
                Some(ToBackend::SeekPreview { id, ms, paused }) => {
                    if let Err(e) = app.seek_preview(&id, ms, paused) {
                        ui.send(ToUi::Error(e.to_string()));
                    }
                }
                Some(ToBackend::ExportAccount { path, passphrase }) => {
                    app.flush_saves();
                    let dir = args.data.clone();
                    // Argon2 takes a moment; keep the network loop running.
                    let done = tokio::task::spawn_blocking(move || {
                        store::export_account(&dir, &passphrase, path.as_ref()).map(|_| path)
                    })
                    .await;
                    match done {
                        Ok(Ok(path)) => ui.send(ToUi::Notice(format!(
                            "Account saved to {path}. On the other PC, sign in with this file."
                        ))),
                        Ok(Err(e)) => ui.send(ToUi::Error(e.to_string())),
                        Err(e) => ui.send(ToUi::Error(e.to_string())),
                    }
                }
                Some(ToBackend::SignOut) => {
                    let _ = store::forget(&args.data);
                    app.shutdown().await;
                    return End::SignedOut;
                }
                Some(ToBackend::DeleteAccount { passphrase }) => {
                    let dir = args.data.clone();
                    let check = passphrase.clone();
                    let ok = tokio::task::spawn_blocking(move || store::unlock(&dir, &check).is_ok())
                        .await
                        .unwrap_or(false);
                    if !ok {
                        ui.send(ToUi::Error("That password isn't right.".into()));
                        continue;
                    }
                    // Close everything first, so nothing writes the account
                    // back while it is being removed.
                    app.shutdown().await;
                    drop(app);
                    let dir = args.data.clone();
                    let done = tokio::task::spawn_blocking(move || {
                        store::delete_account(&dir, &passphrase).map_err(|e| e.to_string())
                    })
                    .await;
                    return match done {
                        Ok(Ok(())) => End::Deleted,
                        Ok(Err(e)) => End::DeleteFailed(e),
                        Err(e) => End::DeleteFailed(e.to_string()),
                    };
                }
                Some(ToBackend::Quit) => break,
                Some(ToBackend::SignIn { .. } | ToBackend::Create { .. } | ToBackend::Import { .. }) => {}
            },
            Some(event) = events.recv() => ui.deliver(app.handle(event)),
            Some(ev) = internal.recv() => ui.deliver(app.internal_event(ev)),
            // Media is high-rate and changes nothing the snapshot shows.
            Some(m) = media.recv() => {
                app.media_event(m);
                continue;
            }
        }
        app.update_presence();
        for notice in app.take_notices() {
            ui.send(ToUi::Chat(notice));
        }
        publish(&app);
    }
    app.shutdown().await;
    End::Quit
}
