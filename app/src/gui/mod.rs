//! The ZeroCukru window: groups and voice on the left, chat (or the group's
//! admin tab) and a watched screen in the middle, members on the right, a
//! toolbar on top and a status bar at the bottom, all pinned on a board.

mod backend;
mod board;
mod settings;
pub mod theme;

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, RichText,
    ScrollArea, Sense, Stroke, TextEdit, TextureHandle, TextureOptions, Vec2, pos2,
};
use zerocukru::Args;
use zerocukru::app::{FileState, MessageView, ProposalView, Snapshot, VoteResult};
use zerocukru::media::MediaShared;
use zerocukru::update;

use backend::{Handle, ToBackend, ToUi};
use theme::icon;

enum Screen {
    Locked,
    Main,
}

/// What the sign-in screen shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Login {
    /// The account on this PC.
    SignIn,
    Create,
    /// An account file from another PC.
    Import,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Admin,
    Settings,
}

enum Dialog {
    NewGroup {
        name: String,
    },
    Join {
        ticket: String,
    },
    Ticket(String),
    Name {
        name: String,
    },
    ExportAccount {
        path: String,
        pass: String,
    },
    DeleteAccount {
        pass: String,
        sure: bool,
    },
    Share {
        sources: Vec<zc_video::SourceInfo>,
        pick: Option<usize>,
        /// Only people in the call may watch.
        private: bool,
    },
    /// One name, sent as `command <name>` (new or renamed channel).
    Text {
        title: &'static str,
        label: &'static str,
        value: String,
        command: String,
        button: &'static str,
    },
    /// Asks before something that can't be undone.
    Confirm {
        title: &'static str,
        text: String,
        command: String,
        button: &'static str,
    },
}

enum MessageAction {
    Command(String),
    PreviewImageFile(String),
    PreviewAudioFile(String),
    PreviewVideoFile(String),
    StopAudio,
}
const TALK_LEVEL: f32 = 0.02;
/// Below these toolbar widths the buttons lose their words, then the
/// masthead its title, then your name its text (measured with 1.0.6's
/// buttons and a short name).
const TOOLBAR_FULL_WIDTH: f32 = 960.0;
const TOOLBAR_TITLE_WIDTH: f32 = 560.0;
const TOOLBAR_NAME_WIDTH: f32 = 460.0;

/// Streams and previews: the graphics card keeps smaller copies of each
/// frame (mipmaps), so a 1080p stream shown in a smaller box stays smooth
/// instead of shimmering, at no cost to the CPU.
const VIDEO_TEXTURE: TextureOptions = TextureOptions {
    mipmap_mode: Some(egui::TextureFilter::Linear),
    ..TextureOptions::LINEAR
};

/// The members column's width in theater mode, out of `w` (all the room
/// right of the groups column). What it leaves is the chat's width, which
/// the chat keeps outside theater mode too.
fn theater_width(w: f32) -> f32 {
    (w * 0.62).min(w - 600.0).max(260.0)
}

/// The footer ticker.
const TICKER: &str = "\u{2605} zero sugar \u{00B7} all fizz \u{2605} no servers, no sugar, \
no snooping \u{2605} talk \u{00B7} stream \u{00B7} share files \u{2605} straight from your PC to \
your friends' \u{2605} best enjoyed ice cold \u{2605}";

pub struct Gui {
    backend: Handle,
    /// What the last click asked the backend to do, for tests.
    #[cfg(test)]
    last_command: Option<String>,
    screen: Screen,
    profile_exists: bool,
    /// Signing in to an account this PC remembers: no passphrase box.
    auto_open: bool,
    login: Login,
    /// The account's name, shown on the sign-in screen.
    saved_name: Option<String>,
    /// The password hint chosen when the account was made.
    saved_hint: Option<String>,
    /// The hint being typed on the create-account form.
    hint: String,
    username: String,
    import_path: String,
    keep_signed_in: bool,
    /// "Forgot your password?" is open.
    forgot: bool,
    passphrase: String,
    passphrase_repeat: String,
    busy: bool,
    error: Option<String>,
    snapshot: Snapshot,
    media: Option<Arc<MediaShared>>,
    status: Option<(String, bool)>,
    input: String,
    tab: Tab,
    /// The last "who can watch" choice for sharing: call only.
    share_private: bool,
    /// The watched stream's picture is folded away (its sound plays on).
    stream_hidden: bool,
    /// Theater mode: the members column widens around the stream.
    theater: bool,
    /// The watched stream plays in a small always-on-top window.
    pip: bool,
    /// The live call and stream numbers window.
    diagnostics: bool,
    /// Empty room left and right of everything on a wide window, so the
    /// columns sit together in the middle (see [`Gui::side_gutters`]).
    side_pad: f32,
    /// The side columns' widths last frame.
    left_w: f32,
    right_w: f32,
    dialog: Option<Dialog>,
    video: Option<(u64, TextureHandle)>,
    /// Our own stream, as the preview shows it.
    preview_tex: Option<(u64, TextureHandle)>,
    file_preview: Option<String>,
    file_preview_rx: Option<std::sync::mpsc::Receiver<Result<(usize, usize, Vec<u8>), String>>>,
    file_preview_data: Option<(String, Vec<u8>)>,
    file_preview_tex: Option<TextureHandle>,
    file_preview_error: Option<String>,
    file_video: Option<String>,
    file_video_rx: Option<std::sync::mpsc::Receiver<Result<zc_video::Image, String>>>,
    file_video_data: Option<(String, Vec<u8>)>,
    file_video_tex: Option<TextureHandle>,
    file_video_error: Option<String>,
    file_video_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    file_video_paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fullscreen: bool,
    asked_name: bool,
    /// Account files found on this PC, for the sign-in screen.
    found: Vec<std::path::PathBuf>,
    finding: Option<std::sync::mpsc::Receiver<Vec<std::path::PathBuf>>>,
    /// A Windows Open/Save box that is open, and what its answer is for.
    picking: Option<(Pick, std::sync::mpsc::Receiver<std::path::PathBuf>)>,
    /// This PC's data folder, for window preferences.
    data_dir: std::path::PathBuf,
    /// Closing the window hides it in the tray instead of quitting.
    close_to_tray: bool,
    tray: Option<zc_platform::tray::Tray>,
    /// Our own window, found once it exists.
    app_window: Option<zc_platform::tray::WindowId>,
    /// Said once per run that the app went on running in the tray.
    told_tray: bool,
    /// Microphones and speakers, listed when Settings first opens.
    devices: Option<(Vec<zc_voice::DeviceInfo>, Vec<zc_voice::DeviceInfo>)>,
    /// Ask GitHub for a newer release when the app starts.
    auto_update: bool,
    update: Update,
    /// Closing for real (an update is taking over): skip the tray.
    quit_now: bool,
}

/// Where looking for (and installing) a newer release stands.
pub(super) enum Update {
    Idle,
    Checking(std::sync::mpsc::Receiver<Result<Option<update::Release>, String>>),
    UpToDate,
    Found(update::Release),
    Applying(
        update::Release,
        std::sync::mpsc::Receiver<Result<update::Applied, String>>,
    ),
    InstallerOpened,
    Failed(String),
}

/// Window choices kept per PC (not per account), in the data folder.
const WINDOW_PREFS: &str = "window.prefs";

#[derive(Clone, Copy)]
enum Pick {
    Import,
    Export,
}

fn check_for_update(
    ctx: &egui::Context,
) -> std::sync::mpsc::Receiver<Result<Option<update::Release>, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("zc-update-check".into())
        .spawn(move || {
            let _ = tx.send(update::check());
            ctx.request_repaint();
        });
    rx
}

/// Looks for account files on a thread of its own (USB sticks can be slow).
fn find_accounts(ctx: &egui::Context) -> std::sync::mpsc::Receiver<Vec<std::path::PathBuf>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("zc-find-accounts".into())
        .spawn(move || {
            let _ = tx.send(zerocukru::store::find_account_files());
            ctx.request_repaint();
        });
    rx
}

const ACCOUNT_FILTER: [(&str, &str); 2] = [("ZeroCukru account", "*.zca"), ("All files", "*.*")];

impl Gui {
    pub fn new(ctx: egui::Context, args: Args) -> Self {
        let profile_exists = zerocukru::store::exists(&args.data);
        let auto_open = profile_exists && zerocukru::store::is_remembered(&args.data);
        let saved_name = zerocukru::store::saved_name(&args.data);
        let saved_hint = zerocukru::store::saved_hint(&args.data);
        let finding = (!profile_exists).then(|| find_accounts(&ctx));
        let data_dir = args.data.clone();
        // On unless turned off, like most voice apps.
        let prefs = std::fs::read_to_string(data_dir.join(WINDOW_PREFS)).unwrap_or_default();
        let close_to_tray = !prefs.contains("tray=off");
        let auto_update = !prefs.contains("updates=off");
        // Tests never reach out to GitHub.
        let update = if auto_update && !cfg!(test) {
            Update::Checking(check_for_update(&ctx))
        } else {
            Update::Idle
        };
        Gui {
            #[cfg(test)]
            last_command: None,
            backend: backend::spawn(ctx, args),
            screen: Screen::Locked,
            profile_exists,
            auto_open,
            login: if profile_exists {
                Login::SignIn
            } else {
                Login::Create
            },
            saved_name,
            saved_hint,
            hint: String::new(),
            username: String::new(),
            import_path: String::new(),
            keep_signed_in: true,
            forgot: false,
            passphrase: String::new(),
            passphrase_repeat: String::new(),
            busy: auto_open,
            error: None,
            snapshot: Snapshot::default(),
            media: None,
            status: None,
            input: String::new(),
            tab: Tab::Chat,
            share_private: false,
            stream_hidden: false,
            theater: false,
            pip: false,
            diagnostics: false,
            side_pad: 0.0,
            left_w: 220.0,
            right_w: 240.0,
            dialog: None,
            video: None,
            preview_tex: None,
            file_preview: None,
            file_preview_rx: None,
            file_preview_data: None,
            file_preview_tex: None,
            file_preview_error: None,
            file_video: None,
            file_video_rx: None,
            file_video_data: None,
            file_video_tex: None,
            file_video_error: None,
            file_video_stop: None,
            file_video_paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fullscreen: false,
            asked_name: false,
            found: Vec::new(),
            finding,
            picking: None,
            data_dir,
            close_to_tray,
            tray: None,
            app_window: None,
            told_tray: false,
            devices: None,
            auto_update,
            update,
            quit_now: false,
        }
    }

    fn save_window_prefs(&self) {
        let on_off = |b: bool| if b { "on" } else { "off" };
        let _ = std::fs::write(
            self.data_dir.join(WINDOW_PREFS),
            format!(
                "tray={}\nupdates={}\n",
                on_off(self.close_to_tray),
                on_off(self.auto_update)
            ),
        );
    }

    pub(super) fn set_auto_update(&mut self, on: bool) {
        self.auto_update = on;
        self.save_window_prefs();
    }

    pub(super) fn check_updates_now(&mut self, ctx: &egui::Context) {
        self.update = Update::Checking(check_for_update(ctx));
    }

    pub(super) fn apply_update(&mut self, ctx: &egui::Context, r: update::Release) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let job = r.clone();
        let _ = std::thread::Builder::new()
            .name("zc-update".into())
            .spawn(move || {
                let _ = tx.send(update::apply(&job));
                ctx.request_repaint();
            });
        self.update = Update::Applying(r, rx);
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        match &self.update {
            Update::Checking(rx) => match rx.try_recv() {
                Ok(Ok(Some(r))) => {
                    self.note(format!("ZeroCukru {} is out.", r.version), false);
                    self.update = Update::Found(r);
                }
                Ok(Ok(None)) => self.update = Update::UpToDate,
                Ok(Err(e)) => self.update = Update::Failed(e),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update = Update::Idle,
                Err(_) => {}
            },
            Update::Applying(r, rx) => match rx.try_recv() {
                Ok(Ok(update::Applied::Restart)) => {
                    self.quit_now = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Ok(Ok(update::Applied::InstallerOpened)) => {
                    self.note(
                        "The installer is open: it closes ZeroCukru and puts the new one in."
                            .into(),
                        false,
                    );
                    self.update = Update::InstallerOpened;
                }
                Ok(Err(e)) => {
                    let r = r.clone();
                    self.note(format!("Update to {} failed: {e}", r.version), true);
                    self.update = Update::Failed(e);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update = Update::Idle,
                Err(_) => {}
            },
            _ => {}
        }
    }

    fn set_close_to_tray(&mut self, on: bool) {
        self.close_to_tray = on;
        if !on {
            self.tray = None;
        }
        self.save_window_prefs();
    }

    /// Finds our window, keeps the tray icon in step with the setting, and
    /// turns closing into hiding when it is on.
    fn manage_window(&mut self, ctx: &egui::Context) {
        use zc_platform::tray;
        if self.app_window.is_none() {
            self.app_window = tray::own_window("ZeroCukru");
        }
        let Some(window) = self.app_window else {
            return;
        };
        if self.close_to_tray && self.tray.is_none() {
            // Tried once per setting change; failing leaves closing as quit.
            match tray::Tray::new(window, "ZeroCukru") {
                Ok(t) => self.tray = Some(t),
                Err(_) => self.close_to_tray = false,
            }
        }
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        let Some(t) = &self.tray else { return };
        if self.quit_now || t.quitting() || !matches!(self.screen, Screen::Main) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        tray::hide(window);
        if !self.told_tray {
            self.told_tray = true;
            t.notify(
                "ZeroCukru is still running",
                "Click the can here to open it again. Right-click it to quit.",
            );
        }
    }

    fn command(&mut self, line: impl Into<String>) {
        let line = line.into();
        #[cfg(test)]
        {
            self.last_command = Some(line.clone());
        }
        self.backend.send(ToBackend::Command(line));
    }

    fn note(&mut self, text: String, error: bool) {
        self.status = Some((text, error));
    }

    fn reset_to_sign_in(&mut self) {
        self.screen = Screen::Locked;
        self.login = Login::SignIn;
        self.auto_open = false;
        self.busy = false;
        self.error = None;
        self.forgot = false;
        self.media = None;
        self.dialog = None;
        self.status = None;
        self.video = None;
        self.preview_tex = None;
        self.fullscreen = false;
        self.snapshot = Snapshot::default();
    }

    /// Opens the Windows Open/Save box on its own thread.
    fn pick(&mut self, ctx: &egui::Context, what: Pick) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("zc-pick-file".into())
            .spawn(move || {
                let path = match what {
                    Pick::Import => {
                        zc_platform::dialog::open_file("Your account file", &ACCOUNT_FILTER)
                    }
                    Pick::Export => zc_platform::dialog::save_file(
                        "Save your account",
                        "ZeroCukru account.zca",
                        &ACCOUNT_FILTER,
                    ),
                };
                if let Some(p) = path {
                    let _ = tx.send(p);
                }
                ctx.request_repaint();
            });
        self.picking = Some((what, rx));
    }

    fn poll_pickers(&mut self) {
        if let Some(rx) = &self.finding
            && let Ok(found) = rx.try_recv()
        {
            // An account somewhere on this PC: offer it instead of a new one.
            if !found.is_empty() && !self.profile_exists && self.login == Login::Create {
                self.login = Login::Import;
                self.import_path = found[0].display().to_string();
            }
            self.found = found;
            self.finding = None;
        }
        if let Some((what, rx)) = &self.picking {
            match rx.try_recv() {
                Ok(p) => {
                    let p = p.display().to_string();
                    match what {
                        Pick::Import => self.import_path = p,
                        Pick::Export => {
                            if let Some(Dialog::ExportAccount { path, .. }) = &mut self.dialog {
                                *path = p;
                            }
                        }
                    }
                    self.picking = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.picking = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn poll_backend(&mut self) {
        while let Ok(msg) = self.backend.rx.try_recv() {
            match msg {
                ToUi::Opened(media) => {
                    self.screen = Screen::Main;
                    self.media = Some(media);
                    self.busy = false;
                    self.profile_exists = true;
                    self.tab = Tab::Chat;
                    self.passphrase.clear();
                    self.passphrase_repeat.clear();
                }
                ToUi::Deleted => {
                    self.reset_to_sign_in();
                    self.profile_exists = false;
                    self.saved_name = None;
                    self.saved_hint = None;
                    self.login = Login::Create;
                    self.found.clear();
                    self.note("Your account was removed from this PC.".into(), false);
                    self.error = Some("Your account was removed from this PC.".into());
                }
                ToUi::DeleteFailed(e) => {
                    self.reset_to_sign_in();
                    // Whatever is left decides where you can go from here.
                    self.profile_exists = zerocukru::store::exists(&self.data_dir);
                    if !self.profile_exists {
                        self.login = Login::Create;
                    }
                    self.error = Some(format!(
                        "Your account wasn't fully removed ({e}). Close other ZeroCukru \
                         windows, sign in and delete it again."
                    ));
                }
                ToUi::SignedOut => {
                    self.reset_to_sign_in();
                }
                ToUi::Snapshot(s) => {
                    self.snapshot = *s;
                    self.saved_name = Some(self.snapshot.me.clone());
                    // First run: ask for the name others will see.
                    if !self.asked_name {
                        self.asked_name = true;
                        if self.snapshot.my_id.starts_with(&self.snapshot.me) {
                            self.dialog = Some(Dialog::Name {
                                name: String::new(),
                            });
                        }
                    }
                }
                ToUi::ImagePreview { title, data } => {
                    self.file_preview_data = Some((title, data));
                }
                ToUi::VideoPreview { title, data } => {
                    self.file_video_data = Some((title, data));
                }
                ToUi::Notice(n) if !n.is_empty() => self.note(n, false),
                ToUi::Notice(_) => {}
                ToUi::Error(e) => {
                    self.busy = false;
                    self.auto_open = false;
                    match self.screen {
                        Screen::Locked => {
                            // Like any sign-in page: a failed attempt clears
                            // the passphrase.
                            self.passphrase.clear();
                            self.passphrase_repeat.clear();
                            self.error = Some(e);
                        }
                        Screen::Main => self.note(e, true),
                    }
                }
                ToUi::Ticket(t) => self.dialog = Some(Dialog::Ticket(t)),
            }
        }
    }

    // ---- sign-in screen ---------------------------------------------------

    fn locked_ui(&mut self, ui: &mut egui::Ui) {
        // An account file dropped before there is an account: sign in with it.
        if !self.profile_exists
            && let Some(path) = ui.input(|i| {
                i.raw
                    .dropped_files
                    .first()
                    .map(|f| f.path().display().to_string())
            })
        {
            self.login = Login::Import;
            self.import_path = path;
            self.error = None;
        }
        egui::CentralPanel::default_margins()
            .frame(Frame::new())
            .show(ui, |ui| {
                Self::sign_in_collage(ui);
                ScrollArea::vertical().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() * 0.1).max(16.0));
                        let card = theme::pin()
                            .fill(theme::DIALOG)
                            .inner_margin(Margin::ZERO)
                            .show(ui, |ui| {
                                ui.set_width(400.0);
                                Frame::new()
                                    .inner_margin(Margin {
                                        left: 24,
                                        right: 24,
                                        top: 28,
                                        bottom: 14,
                                    })
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            theme::logo(ui, 56.0);
                                            ui.vertical(|ui| {
                                                theme::masthead_title(ui, 30.0, true);
                                                ui.label(
                                                    RichText::new(
                                                        "talk and stream with your friends",
                                                    )
                                                    .family(theme::serif_italic())
                                                    .color(theme::MUTED),
                                                );
                                            });
                                        });
                                    });
                                let (rule, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 1.0),
                                    Sense::hover(),
                                );
                                ui.painter().hline(
                                    rule.left() + 24.0..=rule.right() - 24.0,
                                    rule.center().y,
                                    Stroke::new(1.0, theme::LINE),
                                );
                                Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
                                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                        self.sign_in_form(ui);
                                    });
                                });
                            });
                        ui.painter()
                            .extend(theme::ornament_corners(card.response.rect));
                        ui.painter().extend(theme::fringe(card.response.rect, 14.0));
                        ui.add_space(16.0);
                    });
                });
            });
    }

    /// Pictures pinned around the sign-in card, where the window is wide
    /// enough for them.
    fn sign_in_collage(ui: &mut egui::Ui) {
        let area = ui.max_rect();
        let col = 170.0;
        let left = area.center().x - 200.0 - 44.0 - col;
        if left < area.left() + 12.0 {
            return;
        }
        let right = area.center().x + 200.0 + 44.0;
        let top = area.top() + (area.height() * 0.1).max(16.0);
        let ctx = ui.ctx().clone();
        let p = ui.painter();
        let pins = [
            (
                egui::Rect::from_min_size(pos2(left, top), Vec2::new(col, col * 1.38)),
                board::Art::Cover,
            ),
            (
                egui::Rect::from_min_size(
                    pos2(left + 18.0, top + col * 1.38 + 26.0),
                    Vec2::new(col, col * 0.9),
                ),
                board::Art::Poster,
            ),
            (
                egui::Rect::from_min_size(pos2(right, top + 26.0), Vec2::new(col, col)),
                board::Art::Pomegranate,
            ),
            (
                egui::Rect::from_min_size(
                    pos2(right - 16.0, top + col + 52.0),
                    Vec2::new(col, col * 1.15),
                ),
                board::Art::Can,
            ),
        ];
        for (rect, art) in pins {
            if rect.bottom() > area.bottom() - 8.0 {
                continue;
            }
            board::paint(&ctx, p, rect, art);
            pin_it(p, rect, art);
        }
    }

    fn heading(ui: &mut egui::Ui, text: &str) {
        ui.label(
            RichText::new(text)
                .family(theme::serif_italic())
                .size(26.0)
                .color(theme::HEADING),
        );
        ui.add_space(8.0);
    }

    fn field_label(ui: &mut egui::Ui, text: &str) {
        ui.add_space(4.0);
        ui.label(RichText::new(text).color(theme::MUTED));
    }

    /// A text link, as on a web sign-in page.
    fn link(ui: &mut egui::Ui, text: &str) -> bool {
        ui.add(egui::Link::new(RichText::new(text).color(theme::ROSE)))
            .clicked()
    }

    fn passphrase_field(ui: &mut egui::Ui, text: &mut String, focus: bool) -> egui::Response {
        let r = ui.add(
            TextEdit::singleline(text)
                .password(true)
                .margin(Margin::symmetric(8, 6))
                .desired_width(f32::INFINITY),
        );
        if focus && text.is_empty() && !r.has_focus() && !r.lost_focus() {
            r.request_focus();
        }
        r
    }

    fn sign_in_form(&mut self, ui: &mut egui::Ui) {
        if self.auto_open {
            let name = self.saved_name.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                theme::avatar(ui, &name, 44.0, false);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&name)
                            .family(theme::serif())
                            .size(24.0)
                            .color(theme::HEADING),
                    );
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Signing in…").color(theme::MUTED));
                    });
                });
            });
            return;
        }
        let enter = |r: &egui::Response, ui: &egui::Ui| {
            r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
        };
        let mut submit = false;
        match self.login {
            Login::SignIn => {
                let name = self.saved_name.clone();
                ui.horizontal(|ui| {
                    theme::avatar(ui, name.as_deref().unwrap_or("?"), 44.0, false);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(name.as_deref().unwrap_or("your account"))
                                .family(theme::serif())
                                .size(24.0)
                                .color(theme::HEADING),
                        );
                        ui.label(RichText::new("Sign in to continue").color(theme::MUTED));
                    });
                });
                ui.add_space(6.0);
                Self::field_label(ui, "Password");
                let r = Self::passphrase_field(ui, &mut self.passphrase, !self.busy);
                submit |= enter(&r, ui);
                if let Some(hint) = &self.saved_hint {
                    ui.label(
                        RichText::new(format!("Hint: {hint}"))
                            .small()
                            .color(theme::MUTED),
                    );
                }
            }
            Login::Create => {
                Self::heading(ui, "create your account");
                Self::field_label(ui, "Username");
                let r = ui.add(
                    TextEdit::singleline(&mut self.username)
                        .hint_text("The name your friends see")
                        .char_limit(32)
                        .margin(Margin::symmetric(8, 6))
                        .desired_width(f32::INFINITY),
                );
                if self.username.is_empty() && !r.has_focus() && !r.lost_focus() && !self.busy {
                    r.request_focus();
                }
                Self::field_label(ui, "Password");
                let _ = Self::passphrase_field(ui, &mut self.passphrase, false);
                ui.label(
                    RichText::new("At least 8 characters. A few words you can remember work well.")
                        .small()
                        .color(theme::MUTED),
                );
                Self::field_label(ui, "Confirm password");
                let r = Self::passphrase_field(ui, &mut self.passphrase_repeat, false);
                submit |= enter(&r, ui);
                Self::field_label(ui, "Password hint (optional)");
                let r = ui.add(
                    TextEdit::singleline(&mut self.hint)
                        .hint_text("Something only you would understand")
                        .char_limit(80)
                        .margin(Margin::symmetric(8, 6))
                        .desired_width(f32::INFINITY),
                );
                submit |= enter(&r, ui);
                ui.label(
                    RichText::new(
                        "Shown when you sign in. Anyone using this PC can read it, \
                         so don't write the password itself.",
                    )
                    .small()
                    .color(theme::MUTED),
                );
            }
            Login::Import => {
                Self::heading(ui, "sign in");
                ui.label(
                    RichText::new(
                        "Use the account file you saved on your other PC with \
                         \"Move account to another PC\".",
                    )
                    .color(theme::MUTED),
                );
                if !self.found.is_empty() {
                    Self::field_label(ui, "Found on this PC");
                    for path in self.found.clone().iter().take(4) {
                        let label = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let place = path
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        let chosen = self.import_path == path.display().to_string();
                        let text = format!("{label}\n{place}");
                        if ui
                            .add(
                                egui::Button::selectable(
                                    chosen,
                                    theme::with_icon(icon::CONTACT, &text),
                                )
                                .min_size(Vec2::new(ui.available_width(), 0.0)),
                            )
                            .clicked()
                        {
                            self.import_path = path.display().to_string();
                        }
                    }
                }
                Self::field_label(ui, "Account file");
                ui.horizontal(|ui| {
                    if ui
                        .button(theme::with_icon(icon::FOLDER, "Browse…"))
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.pick(&ctx, Pick::Import);
                    }
                    ui.add(
                        TextEdit::singleline(&mut self.import_path)
                            .hint_text("Drop the file on this window, or browse")
                            .margin(Margin::symmetric(8, 6))
                            .desired_width(f32::INFINITY),
                    );
                });
                Self::field_label(ui, "Password");
                let r = Self::passphrase_field(ui, &mut self.passphrase, false);
                submit |= enter(&r, ui);
            }
        }
        ui.add_space(8.0);
        theme::switch(ui, &mut self.keep_signed_in, "Keep me signed in on this PC");
        ui.add_space(10.0);
        let label = match self.login {
            Login::SignIn | Login::Import => "Sign in",
            Login::Create => "Create account",
        };
        let width = ui.available_width();
        if (theme::primary(ui, !self.busy, label, width).clicked() || submit) && !self.busy {
            self.submit_sign_in();
        }
        if self.busy {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Signing in…").color(theme::MUTED));
            });
        }
        if let Some(e) = &self.error {
            ui.add_space(6.0);
            ui.colored_label(theme::ERROR, e);
        }
        ui.add_space(14.0);
        match self.login {
            Login::SignIn => {
                if Self::link(ui, "Forgot your password?") {
                    self.forgot = !self.forgot;
                }
                if self.forgot {
                    ui.label(
                        RichText::new(
                            "It can't be reset. There is no server: the password is the \
                             only key to your account, and nobody else has a copy.",
                        )
                        .small()
                        .color(theme::MUTED),
                    );
                }
            }
            Login::Create => {
                ui.label(
                    RichText::new("Already have an account on another PC?").color(theme::MUTED),
                );
                if Self::link(ui, "Sign in with your account file") {
                    self.switch_login(Login::Import);
                }
            }
            Login::Import => {
                ui.label(RichText::new("New here?").color(theme::MUTED));
                if Self::link(ui, "Create an account") {
                    self.switch_login(Login::Create);
                }
            }
        }
    }

    fn switch_login(&mut self, to: Login) {
        self.login = to;
        self.error = None;
        self.passphrase.clear();
        self.passphrase_repeat.clear();
        // The file "Move account to another PC" saves by default.
        let default = default_export_path();
        if to == Login::Import
            && self.import_path.is_empty()
            && std::path::Path::new(&default).exists()
        {
            self.import_path = default;
        }
    }

    fn submit_sign_in(&mut self) {
        self.error = None;
        let remember = self.keep_signed_in;
        let passphrase = self.passphrase.clone();
        let msg = match self.login {
            Login::SignIn => ToBackend::SignIn {
                passphrase,
                remember,
            },
            Login::Create => {
                if self.username.trim().is_empty() {
                    self.error = Some("Choose a username.".into());
                    return;
                }
                if self.passphrase.chars().count() < 8 {
                    self.error = Some("Use at least 8 characters for the password.".into());
                    return;
                }
                if self.passphrase != self.passphrase_repeat {
                    self.error = Some("The passwords don't match.".into());
                    return;
                }
                let hint = self.hint.trim().to_string();
                if !hint.is_empty()
                    && hint
                        .to_lowercase()
                        .contains(&self.passphrase.to_lowercase())
                {
                    self.error = Some("The hint can't contain the password itself.".into());
                    return;
                }
                self.saved_hint = (!hint.is_empty()).then(|| hint.clone());
                ToBackend::Create {
                    name: self.username.trim().to_string(),
                    passphrase,
                    hint,
                    remember,
                }
            }
            Login::Import => {
                if self.import_path.trim().is_empty() {
                    self.error = Some("Choose your account file first.".into());
                    return;
                }
                ToBackend::Import {
                    path: self.import_path.clone(),
                    passphrase,
                    remember,
                }
            }
        };
        if self.passphrase.is_empty() {
            self.error = Some("Enter your password.".into());
            return;
        }
        self.busy = true;
        self.backend.send(msg);
    }

    // ---- main screen ------------------------------------------------------

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let margin = Margin {
            left: 14,
            right: 16,
            top: 7,
            bottom: 13,
        };
        egui::Panel::top("toolbar")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(margin))
            .show(ui, |ui| {
                theme::bar(ui, margin, true, |ui| {
                    ui.horizontal(|ui| {
                        // Too narrow for words on every button: icons only
                        // (each keeps its hover text), so the right-hand
                        // buttons never slide over the left-hand ones.
                        let width = ui.available_width() - 2.0 * self.side_pad;
                        let compact = width < TOOLBAR_FULL_WIDTH;
                        let label = |glyph: char, word: &str| {
                            if compact {
                                theme::icon_or(glyph, word)
                            } else {
                                theme::with_icon(glyph, word)
                            }
                        };
                        ui.add_space(self.side_pad);
                        theme::logo(ui, 34.0);
                        if width >= TOOLBAR_TITLE_WIDTH {
                            theme::masthead_title(ui, 20.0, true);
                        }
                        ui.add_space(if compact { 8.0 } else { 18.0 });
                        if ui
                            .button(label(icon::ADD, "New group"))
                            .on_hover_text("Start a group for your friends")
                            .clicked()
                        {
                            self.dialog = Some(Dialog::NewGroup {
                                name: String::new(),
                            });
                        }
                        if ui
                            .button(label(icon::LINK, "Join"))
                            .on_hover_text("Join a group with a ticket a friend sent you")
                            .clicked()
                        {
                            self.dialog = Some(Dialog::Join {
                                ticket: String::new(),
                            });
                        }
                        let in_group = self.snapshot.current.is_some();
                        if ui
                            .add_enabled(
                                in_group,
                                egui::Button::new(label(icon::ADD_FRIEND, "Invite")),
                            )
                            .on_hover_text(
                                "Starts a vote. You get a ticket to send once it passes.",
                            )
                            .clicked()
                        {
                            self.command("/invite");
                        }
                        ui.add_space(if compact { 6.0 } else { 14.0 });
                        match self.snapshot.sharing.clone() {
                            Some((q, viewers)) => {
                                let text = if compact {
                                    format!("Stop · {viewers}")
                                } else {
                                    format!("Stop sharing  ·  {viewers} watching")
                                };
                                if theme::stop_button(ui, theme::with_icon(icon::STOP, &text))
                                    .on_hover_text(format!("Sharing at {q}"))
                                    .clicked()
                                {
                                    self.command("/unshare");
                                }
                            }
                            None => {
                                if theme::primary(
                                    ui,
                                    in_group,
                                    label(icon::SCREEN, "Share screen"),
                                    0.0,
                                )
                                .on_hover_text("A whole screen, or one window or app")
                                .clicked()
                                {
                                    self.dialog = Some(share_dialog(self.share_private));
                                }
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(self.side_pad);
                            self.update_button(ui);
                            let on = self.tab == Tab::Settings;
                            if ui
                                .selectable_label(on, label(icon::SETTINGS, "Settings"))
                                .on_hover_text("Microphone, speakers and the tray")
                                .clicked()
                            {
                                self.tab = if on { Tab::Chat } else { Tab::Settings };
                            }
                            if ui
                                .button(label(icon::REFRESH, "Refresh"))
                                .on_hover_text(
                                    "Ask everyone for the latest messages, calls and streams now",
                                )
                                .clicked()
                            {
                                self.command("/refresh".to_string());
                            }
                            let me = if width < TOOLBAR_NAME_WIDTH {
                                theme::icon_or(icon::CONTACT, &self.snapshot.me)
                            } else {
                                theme::with_icon(icon::CONTACT, &self.snapshot.me)
                            };
                            ui.menu_button(me, |ui| {
                                if ui
                                    .button(theme::with_icon(icon::EDIT, "Change name"))
                                    .clicked()
                                {
                                    self.dialog = Some(Dialog::Name {
                                        name: self.snapshot.me.clone(),
                                    });
                                    ui.close();
                                }
                                if ui
                                    .button(theme::with_icon(
                                        icon::EXPORT,
                                        "Move account to another PC…",
                                    ))
                                    .on_hover_text("Save your account as a file you can sign in with on another PC")
                                    .clicked()
                                {
                                    self.dialog = Some(Dialog::ExportAccount {
                                        path: default_export_path(),
                                        pass: String::new(),
                                    });
                                    ui.close();
                                }
                                if ui
                                    .button(
                                        RichText::new(theme::with_icon(icon::DELETE, "Delete account…"))
                                            .color(theme::ERROR),
                                    )
                                    .on_hover_text("Remove your account from this PC for good")
                                    .clicked()
                                {
                                    self.dialog = Some(Dialog::DeleteAccount {
                                        pass: String::new(),
                                        sure: false,
                                    });
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .button(theme::with_icon(icon::LOCK, "Sign out"))
                                    .on_hover_text("This PC will ask for your password next time")
                                    .clicked()
                                {
                                    self.backend.send(ToBackend::SignOut);
                                    ui.close();
                                }
                            })
                            .response
                            .on_hover_text("Your name and account");
                        });
                    });
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let margin = Margin::symmetric(12, 4);
        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(margin))
            .show(ui, |ui| {
                theme::bar(ui, margin, false, |ui| {
                    ui.horizontal(|ui| {
                        let (text, color) = match &self.status {
                            Some((text, err)) => (
                                text.lines().next().unwrap_or("").to_string(),
                                if *err {
                                    theme::ERROR
                                } else {
                                    Color32::from_gray(225)
                                },
                            ),
                            None => ("Ready".to_string(), Color32::from_gray(200)),
                        };
                        ui.add_space(self.side_pad);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(self.side_pad);
                            theme::badge(ui, "E2E", "LOCKED", theme::GOLD)
                                .on_hover_text("End-to-end encrypted");
                            theme::badge(ui, "P2P", "NO SERVERS", theme::ROSE)
                                .on_hover_text("Peer to peer: no server sees your talk");
                            theme::badge(ui, "0", "SUGAR", theme::PAPER);
                            let members = self.snapshot.members.len();
                            theme::counter(ui, members, 3).on_hover_text("Members in this group");
                            ui.label(RichText::new("members").small().color(theme::MUTED));
                            // The status comes first: the ticker gets only the
                            // room the status leaves, and a long status is cut
                            // short with "…" (whole on hover) instead of
                            // running under the ticker and the badges.
                            let status = RichText::new(text.as_str()).small().color(color);
                            let need = ui
                                .painter()
                                .layout_no_wrap(
                                    text.clone(),
                                    egui::TextStyle::Small.resolve(ui.style()),
                                    color,
                                )
                                .size()
                                .x;
                            let room = ui.available_width() - need - 48.0;
                            if room > 120.0 {
                                ui.add_space(6.0);
                                theme::marquee(ui, TICKER, room.min(520.0));
                                ui.add_space(12.0);
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(status).truncate())
                                    .on_hover_text(text.as_str());
                            });
                        });
                    });
                });
            });
    }

    /// Returns where the panel ended up (the layout test checks it).
    fn left_panel(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        egui::Panel::left("groups")
            .show_separator_line(false)
            .resizable(true)
            .default_size(220.0)
            .size_range(180.0..=360.0)
            .frame(Frame::new().inner_margin(Margin {
                left: 12,
                right: 4,
                top: 12,
                bottom: 12,
            }))
            .show(ui, |ui| {
                theme::pin().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        theme::section(ui, "groups");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .small_button(theme::icon_or(icon::ADD, "+"))
                                .on_hover_text("New group")
                                .clicked()
                            {
                                self.dialog = Some(Dialog::NewGroup {
                                    name: String::new(),
                                });
                            }
                        });
                    });
                    ui.add_space(2.0);
                    if self.snapshot.groups.is_empty() {
                        ui.label(RichText::new("No groups yet.").color(theme::MUTED));
                    }
                    let mut pick = None;
                    let mut leave = None;
                    for (i, g) in self.snapshot.groups.iter().enumerate() {
                        let selected = self.snapshot.current == Some(i);
                        let r = group_row(ui, &g.name, g.members, selected);
                        if r.clicked() && !selected {
                            pick = Some(i);
                        }
                        r.context_menu(|ui| {
                            if ui
                                .button(theme::with_icon(icon::HANG_UP, "Leave group…"))
                                .on_hover_text("Just you; the group goes on without you")
                                .clicked()
                            {
                                leave = Some((i, g.name.clone()));
                                ui.close();
                            }
                        });
                    }
                    if let Some(i) = pick {
                        self.snapshot.current = Some(i);
                        self.command(format!("/use {}", i + 1));
                    }
                    if let Some((i, name)) = leave {
                        self.command(format!("/use {}", i + 1));
                        self.dialog = Some(Dialog::Confirm {
                            title: "leave group",
                            text: format!(
                                "Leave \"{name}\"? Its chat is removed from this PC. To come \
                                 back you need a new invite."
                            ),
                            command: "/leavegroup".into(),
                            button: "Leave group",
                        });
                    }
                });
                if self.snapshot.current.is_some() {
                    ui.add_space(12.0);
                    theme::pin().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.channels_section(ui);
                    });
                }
                if self.snapshot.current.is_some() {
                    ui.add_space(12.0);
                    theme::pin().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.voice_section(ui);
                    });
                }
                ui.allocate_space(ui.available_size());
            })
            .response
            .rect
    }

    /// Text channels, Discord style: click to open, right-click to rename
    /// or delete, + to add. Changes go to a vote (an admin decides alone).
    fn channels_section(&mut self, ui: &mut egui::Ui) {
        let vote = if self.snapshot.admin {
            "You're an admin: this happens at once"
        } else {
            "Goes to a vote; an admin's yes decides alone"
        };
        ui.horizontal(|ui| {
            theme::section(ui, "channels");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .small_button(theme::icon_or(icon::ADD, "+"))
                    .on_hover_text(format!("New channel. {vote}"))
                    .clicked()
                {
                    self.dialog = Some(Dialog::Text {
                        title: "new channel",
                        label: "Name",
                        value: String::new(),
                        command: "/channel new".into(),
                        button: "Create",
                    });
                }
            });
        });
        let many = self.snapshot.channels.len() > 1;
        let mut open = None;
        let mut rename = None;
        let mut delete = None;
        for c in &self.snapshot.channels {
            let r = ui
                .add_sized(
                    Vec2::new(ui.available_width(), 26.0),
                    egui::Button::selectable(c.current, format!("# {}", c.name))
                        .frame_when_inactive(false),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.clicked() && !c.current {
                open = Some(c.number);
            }
            r.context_menu(|ui| {
                if ui
                    .button(theme::with_icon(icon::EDIT, "Rename…"))
                    .on_hover_text(vote)
                    .clicked()
                {
                    rename = Some((c.number, c.name.clone()));
                    ui.close();
                }
                if many
                    && ui
                        .button(
                            RichText::new(theme::with_icon(icon::DELETE, "Delete channel…"))
                                .color(theme::ERROR),
                        )
                        .on_hover_text(vote)
                        .clicked()
                {
                    delete = Some((c.number, c.name.clone()));
                    ui.close();
                }
            });
        }
        if let Some(n) = open {
            self.command(format!("/channel {n}"));
        }
        if let Some((n, name)) = rename {
            self.command(format!("/channel {n}"));
            self.dialog = Some(Dialog::Text {
                title: "rename channel",
                label: "New name",
                value: name,
                command: "/channel rename".into(),
                button: "Rename",
            });
        }
        if let Some((n, name)) = delete {
            self.command(format!("/channel {n}"));
            self.dialog = Some(Dialog::Confirm {
                title: "delete channel",
                text: format!("Delete #{name} and its messages for everyone? {vote}."),
                command: "/channel delete".into(),
                button: "Delete channel",
            });
        }
    }

    fn voice_section(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "voice");
        let levels = self.media.as_ref().map(|m| m.levels()).unwrap_or_default();
        let mic = self.media.as_ref().map(|m| m.mic_level()).unwrap_or(0.0);
        let muted = self.media.as_ref().is_some_and(|m| m.muted());
        let in_voice: Vec<_> = self
            .snapshot
            .members
            .iter()
            .filter(|m| m.in_voice)
            .cloned()
            .collect();
        if in_voice.is_empty() {
            ui.label(RichText::new("Nobody is in voice.").color(theme::MUTED));
        }
        for m in &in_voice {
            ui.horizontal(|ui| {
                let talking = if m.me {
                    self.snapshot.in_call && !muted && mic > TALK_LEVEL
                } else {
                    levels.get(&m.key).is_some_and(|l| *l > TALK_LEVEL)
                };
                theme::avatar(ui, &m.name, 24.0, talking);
                ui.add(egui::Label::new(&m.name).truncate());
                if !m.me
                    && let Some(link) = self.media.as_ref().and_then(|x| x.link(&m.key))
                {
                    let mut tip = format!(
                        "{:.0} ms, {}",
                        link.rtt_ms,
                        if link.direct {
                            "direct"
                        } else {
                            "through a relay server"
                        }
                    );
                    if let Some(loss) = link.loss {
                        tip.push_str(&format!(", {loss:.1}% of their voice lost"));
                    }
                    theme::signal_bars(ui, link.bars()).on_hover_text(tip);
                }
                if m.me {
                    ui.label(RichText::new("you").small().color(theme::MUTED));
                    if muted {
                        ui.label(
                            RichText::new(theme::icon_or(icon::MIC_OFF, "muted"))
                                .small()
                                .color(theme::ERROR),
                        );
                    }
                }
            });
            if self.snapshot.in_call && !m.me
                && let Some(media) = &self.media
                && let Some(v) = volume_slider(
                    ui,
                    RichText::new(theme::icon_or(icon::HEADPHONES, "volume"))
                        .small()
                        .color(theme::MUTED),
                    media.peer_voice_volume(&m.key),
                )
            {
                media.set_peer_voice_volume(m.key, v);
            }
        }
        ui.add_space(8.0);
        if !self.snapshot.in_call {
            if let Some(other) = &self.snapshot.call_elsewhere {
                ui.label(
                    RichText::new(format!("You are in voice in \"{other}\"."))
                        .small()
                        .color(theme::MUTED),
                );
            }
            let width = ui.available_width();
            if theme::primary(ui, true, theme::with_icon(icon::MIC, "Join voice"), width).clicked()
            {
                self.command("/voice");
            }
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        let width = ui.available_width();
        theme::meter(ui, (mic * 6.0).min(1.0), width).on_hover_text("Your microphone");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (glyph, word) = if muted {
                (icon::MIC_OFF, "Unmute")
            } else {
                (icon::MIC, "Mute")
            };
            if theme::toggle(ui, muted, theme::DANGER, &theme::icon_or(glyph, word))
                .on_hover_text(if muted {
                    "Unmute"
                } else {
                    "Mute your microphone"
                })
                .clicked()
            {
                media.set_muted(!muted);
            }
            let deaf = media.deafened();
            let (glyph, word) = if deaf {
                (icon::SPEAKER_OFF, "Undeafen")
            } else {
                (icon::HEADPHONES, "Deafen")
            };
            if theme::toggle(ui, deaf, theme::DANGER, &theme::icon_or(glyph, word))
                .on_hover_text(if deaf {
                    "Hear everyone again"
                } else {
                    "Hear nobody (and mute your mic); a stream you watch keeps playing"
                })
                .clicked()
            {
                media.set_deafened(!deaf);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::stop_button(ui, theme::with_icon(icon::HANG_UP, "Leave"))
                    .on_hover_text("Leave voice")
                    .clicked()
                {
                    self.command("/voice off");
                }
            });
        });
        ui.add_space(4.0);
        if let Some(v) = volume_slider(
            ui,
            RichText::new(theme::icon_or(icon::HEADPHONES, "voices")).color(theme::MUTED),
            media.voice_volume(),
        ) {
            media.set_voice_volume(v);
        }
        ui.label(
            RichText::new("Use headphones: echo cancellation is not in yet.")
                .small()
                .color(theme::MUTED),
        );
    }

    /// Centres the groups, chat and members columns as one block on a wide
    /// window: the chat keeps the width theater mode gives it, the side
    /// columns their own, and what is left is split into empty margins.
    /// As the window narrows the margins shrink first, then vanish.
    fn side_gutters(&mut self, ui: &mut egui::Ui) {
        let total = ui.available_width();
        let pad = if self.theater {
            0.0
        } else {
            let w = total - self.left_w;
            let chat = w - theater_width(w);
            ((total - self.left_w - chat - self.right_w) / 2.0).floor()
        };
        self.side_pad = if pad < 8.0 { 0.0 } else { pad };
        if self.side_pad == 0.0 {
            return;
        }
        for (id, left) in [("gutter_left", true), ("gutter_right", false)] {
            let panel = if left {
                egui::Panel::left(id)
            } else {
                egui::Panel::right(id)
            };
            panel
                .show_separator_line(false)
                .resizable(false)
                .exact_size(self.side_pad)
                .frame(Frame::new())
                .show(ui, |_| {});
        }
    }

    /// Returns where the panel ended up (the layout test checks it).
    fn right_panel(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        let player = self.snapshot.sharing.is_some() || self.snapshot.watching.is_some();
        if self.snapshot.watching.is_none() {
            self.theater = false;
            self.pip = false;
        }
        let mut panel = egui::Panel::right("info")
            .show_separator_line(false)
            .resizable(true)
            .default_size(240.0)
            .size_range(200.0..=400.0);
        if self.theater {
            // The stream slides over and takes most of the window.
            // ...but the chat keeps room to read and type (about 360 pt
            // beside the groups column).
            panel = panel.exact_size(theater_width(ui.max_rect().width()));
        }
        panel
            .frame(Frame::new().inner_margin(Margin {
                left: 4,
                right: 12,
                top: 12,
                bottom: 12,
            }))
            .show(ui, |ui| {
                let total = ui.available_height();
                let members_room = if !player {
                    total
                } else if self.theater {
                    (total * 0.22).max(90.0)
                } else {
                    (total * 0.45).max(120.0)
                };
                ScrollArea::vertical()
                    .id_salt("members")
                    .max_height(members_room)
                    // Shrinks to the members it lists, so the player sits
                    // right under them instead of after a gap.
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if self.snapshot.current.is_some() {
                            theme::pin().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                self.members_section(ui);
                            });
                        }
                    });
                if player {
                    ui.add_space(10.0);
                    theme::pin().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.stream_player(ui);
                    });
                }
            })
            .response
            .rect
    }

    /// The stream player at the bottom of the members column: our own
    /// stream's preview, and the stream we watch with its controls.
    fn stream_player(&mut self, ui: &mut egui::Ui) {
        let watching = self.snapshot.watching.clone();
        if let Some((q, viewers)) = self.snapshot.sharing.clone() {
            ui.horizontal(|ui| {
                theme::live_tag(ui, "live");
                ui.label(
                    RichText::new("your stream")
                        .family(theme::serif_italic())
                        .size(17.0)
                        .color(theme::HEADING),
                );
            });
            let people = if viewers == 1 { "viewer" } else { "viewers" };
            let who = if self.snapshot.sharing_private {
                "call only"
            } else {
                "open to the group"
            };
            ui.label(
                RichText::new(format!("{q}  ·  {who}  ·  {viewers} {people}"))
                    .small()
                    .color(theme::MUTED),
            );
            let w = ui.available_width();
            let share = if watching.is_some() { 0.35 } else { 0.5625 };
            self.draw_preview(ui, Vec2::new(w, w * share));
            if watching.is_some() {
                ui.separator();
            }
        } else {
            self.preview_tex = None;
        }
        let Some((name, _)) = watching else {
            return;
        };
        ui.horizontal(|ui| {
            theme::avatar(ui, &name, 22.0, false);
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{name}'s screen"))
                        .family(theme::serif_italic())
                        .size(17.0)
                        .color(theme::HEADING),
                )
                .truncate(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::stop_button(ui, "Stop")
                    .on_hover_text("Stop watching")
                    .clicked()
                {
                    self.command("/unwatch");
                    self.stream_hidden = false;
                }
            });
        });
        // The picture: 16:9 across the column, or as tall as theater allows.
        let w = ui.available_width();
        let room = (ui.available_height() - 74.0).max(60.0);
        let area = Vec2::new(w, (w * 9.0 / 16.0).min(room));
        if self.pip {
            ui.allocate_ui(Vec2::new(w, 40.0), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("Playing in picture-in-picture")
                            .small()
                            .color(theme::MUTED),
                    );
                });
            });
        } else if !self.stream_hidden {
            Frame::new()
                .fill(Color32::BLACK)
                .corner_radius(theme::PIN_RADIUS)
                .show(ui, |ui| {
                    ui.set_min_size(area);
                    self.draw_video(ui, area);
                });
        }
        let Some(m) = self.media.clone() else {
            return;
        };
        // Sound: its own mute (deafen leaves it alone) and volume.
        ui.horizontal(|ui| {
            let muted = m.stream_muted();
            let glyph = if muted {
                icon::SPEAKER_OFF
            } else {
                icon::SPEAKER
            };
            if theme::toggle(ui, muted, theme::DANGER, &theme::icon_or(glyph, "mute"))
                .on_hover_text(if muted {
                    "Turn the stream's sound back on"
                } else {
                    "Mute the stream (voices stay on)"
                })
                .clicked()
            {
                m.set_stream_muted(!muted);
            }
            if let Some(v) = volume_slider(ui, RichText::new(""), m.screen_volume()) {
                m.set_screen_volume(v);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let (glyph, word) = if self.stream_hidden {
                (icon::VIEW, "Show")
            } else {
                (icon::CLOSE, "Hide")
            };
            if ui
                .button(theme::with_icon(glyph, word))
                .on_hover_text("Fold the picture away; the sound keeps playing")
                .clicked()
            {
                self.stream_hidden = !self.stream_hidden;
                // A folded-away picture has nothing to make big.
                if self.stream_hidden {
                    self.theater = false;
                }
            }
            if ui
                .add(egui::Button::selectable(
                    self.theater,
                    theme::with_icon(icon::SCREEN, "Theater"),
                ))
                .on_hover_text("Slide the stream over and make it big")
                .clicked()
            {
                self.theater = !self.theater;
                if self.theater {
                    self.stream_hidden = false;
                }
            }
            if ui
                .add(egui::Button::selectable(
                    self.pip,
                    theme::with_icon(icon::APP, "Pop out"),
                ))
                .on_hover_text("Picture-in-picture: a small window that stays on top")
                .clicked()
            {
                self.pip = !self.pip;
            }
            if ui
                .button(theme::icon_or(icon::FULL_SCREEN, "Full screen"))
                .on_hover_text("Full screen (Esc leaves)")
                .clicked()
            {
                self.set_fullscreen(ui.ctx(), true);
            }
            if ui
                .add(
                    egui::Label::new(
                        RichText::new(format!("{} fps", m.fps()))
                            .small()
                            .color(theme::MUTED),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_text(
                    "Frames shown each second (a still picture sends fewer). Click for details.",
                )
                .clicked()
            {
                self.diagnostics = !self.diagnostics;
            }
        });
    }

    /// Live numbers for the call and the streams: where frames or sound
    /// get lost, so a problem can be pinned on the PC or the network.
    fn diagnostics_window(&mut self, ctx: &egui::Context) {
        if !self.diagnostics {
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        let lines = media.diagnostics();
        let mut open = true;
        egui::Window::new("Call and stream details")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
                    if lines.is_empty() {
                        ui.label("Nothing running: join a call, share or watch a screen.");
                    }
                    let mut section = "";
                    for (s, line) in &lines {
                        if *s != section {
                            section = s;
                            ui.add_space(4.0);
                            ui.label(RichText::new(*s).strong());
                        }
                        ui.label(RichText::new(line).small());
                    }
                    if self.snapshot.members.len() > 1 {
                        ui.add_space(8.0);
                        ui.label(RichText::new("People in this group").strong());
                        for member in self.snapshot.members.iter().filter(|m| !m.me) {
                            let status = if member.online { "online" } else { "offline" };
                            if let Some(link) = media.link(&member.key) {
                                let route = if link.direct { "direct" } else { "relay" };
                                let loss = link.loss.map_or_else(
                                    || "loss unknown".to_string(),
                                    |loss| format!("{loss:.1}% voice loss"),
                                );
                                ui.label(RichText::new(format!(
                                    "{} — {status}, {:.0} ms, {route}, {loss}",
                                    member.name, link.rtt_ms
                                )).small());
                            } else {
                                ui.label(RichText::new(format!("{} — {status}", member.name)).small());
                            }
                        }
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Voice buffer, packet recovery, mic load, stream encoder and viewer stats are live.",
                        )
                        .small()
                        .color(theme::MUTED),
                    );
                });
            });
        if !open {
            self.diagnostics = false;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Picture-in-picture: the watched stream in its own small window that
    /// stays on top. Closing it brings the picture back to the column.
    fn pip_window(&mut self, ctx: &egui::Context) {
        if !self.pip || self.snapshot.watching.is_none() || self.fullscreen {
            return;
        }
        let name = self
            .snapshot
            .watching
            .as_ref()
            .map(|w| w.0.clone())
            .unwrap_or_default();
        let builder = egui::ViewportBuilder::default()
            .with_title(format!("{name}'s screen · ZeroCukru"))
            .with_inner_size([480.0, 270.0])
            .with_min_inner_size([240.0, 135.0])
            // Just the picture: no title bar. Drag it to move it, the
            // corner to resize it; the close button shows on hover.
            .with_decorations(false)
            .with_resizable(true)
            .with_always_on_top();
        let mut closed = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("zc-pip"),
            builder,
            |ui, _class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    closed = true;
                }
                egui::CentralPanel::default_margins()
                    .frame(Frame::new().fill(Color32::BLACK))
                    .show(ui, |ui| {
                        let area = ui.available_size();
                        let rect = ui.max_rect();
                        self.draw_video(ui, area);
                        let pick = ui.interact(
                            rect,
                            ui.make_persistent_id("pip-move"),
                            Sense::click_and_drag(),
                        );
                        if pick.drag_started() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        if pick.double_clicked() {
                            closed = true;
                        }
                        let pick = pick.on_hover_text("Drag to move · double-click to put it back");
                        if ui.rect_contains_pointer(rect) || pick.dragged() {
                            let close = egui::Rect::from_min_size(
                                rect.right_top() + Vec2::new(-32.0, 6.0),
                                Vec2::splat(26.0),
                            );
                            if ui
                                .put(close, egui::Button::new(theme::icon_or(icon::CLOSE, "x")))
                                .on_hover_text("Close the pop-out")
                                .clicked()
                            {
                                closed = true;
                            }
                            let corner = egui::Rect::from_min_size(
                                rect.right_bottom() - Vec2::splat(18.0),
                                Vec2::splat(18.0),
                            );
                            let grip = ui
                                .interact(
                                    corner,
                                    ui.make_persistent_id("pip-resize"),
                                    Sense::drag(),
                                )
                                .on_hover_cursor(egui::CursorIcon::ResizeNwSe);
                            if grip.drag_started() {
                                ui.ctx()
                                    .send_viewport_cmd(egui::ViewportCommand::BeginResize(
                                        egui::viewport::ResizeDirection::SouthEast,
                                    ));
                            }
                            let p = ui.painter();
                            for i in 1..4 {
                                let d = i as f32 * 4.0;
                                p.line_segment(
                                    [
                                        corner.right_bottom() - Vec2::new(d + 2.0, 2.0),
                                        corner.right_bottom() - Vec2::new(2.0, d + 2.0),
                                    ],
                                    Stroke::new(1.0, Color32::from_white_alpha(140)),
                                );
                            }
                        }
                    });
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            },
        );
        if closed {
            self.pip = false;
        }
    }

    fn members_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            theme::section(ui, "members");
            ui.label(RichText::new(self.snapshot.members.len().to_string()).color(theme::MUTED));
        });
        let watching = self.snapshot.watching.as_ref().map(|w| w.1.clone());
        let levels = self.media.as_ref().map(|m| m.levels()).unwrap_or_default();
        let mut cmd = None;
        for m in &self.snapshot.members {
            // Right-click the avatar or name for the admin menu (not the
            // whole row: that would sit over the Watch button).
            let mut menu_on: Vec<egui::Response> = vec![];
            ui.horizontal(|ui| {
                let talking = !m.me && levels.get(&m.key).is_some_and(|l| *l > TALK_LEVEL);
                menu_on.push(
                    theme::avatar(ui, &m.name, 30.0, talking)
                        .interact(Sense::click())
                        .on_hover_text(&m.id),
                );
                // The button goes in first, right to left, so the name gets
                // exactly the width that is left.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(q) = &m.sharing
                        && !m.me
                    {
                        if watching.as_deref() == Some(m.id.as_str()) {
                            if theme::stop_button(ui, "Stop").clicked() {
                                cmd = Some("/unwatch".to_string());
                            }
                        } else {
                            let allowed = !m.sharing_private || self.snapshot.in_call;
                            let tip = if allowed {
                                format!("Watch their screen ({q})")
                            } else {
                                "Only people in the call can watch: join voice first".into()
                            };
                            if theme::primary(
                                ui,
                                allowed,
                                theme::with_icon(icon::VIEW, "Watch"),
                                0.0,
                            )
                            .on_hover_text(tip)
                            .on_disabled_hover_text(
                                "Only people in the call can watch: join voice first",
                            )
                            .clicked()
                            {
                                cmd = Some(format!("/watch {}", m.id));
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        ui.set_min_width(ui.available_width());
                        let name = if m.me {
                            format!("{} (you)", m.name)
                        } else {
                            m.name.clone()
                        };
                        menu_on
                            .push(ui.add(egui::Label::new(name).truncate().sense(Sense::click())));
                        let mut state = vec![];
                        if m.admin {
                            state.push("\u{2605} admin".to_string());
                        }
                        state.push(if m.online { "online" } else { "offline" }.to_string());
                        if m.in_voice {
                            state.push(theme::with_icon(icon::MIC, "in voice"));
                        }
                        if m.sharing.is_some() {
                            state.push(theme::with_icon(icon::SCREEN, "sharing"));
                        }
                        if !state.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(state.join("   ")).small().color(theme::MUTED),
                                )
                                .truncate(),
                            );
                        }
                    });
                });
            });
            let vote = if self.snapshot.admin {
                "You're an admin: this happens at once"
            } else {
                "Goes to a vote; an admin's yes decides alone"
            };
            for r in menu_on {
                r.context_menu(|ui| {
                    let (word, on) = if m.admin {
                        ("Take admin away", "off")
                    } else {
                        ("Make admin", "on")
                    };
                    let tip = if m.admin {
                        "Needs a majority: one admin can't do this alone"
                    } else {
                        vote
                    };
                    if ui
                        .button(format!("\u{2605} {word}"))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        cmd = Some(format!("/admin {} {on}", m.id));
                        ui.close();
                    }
                });
            }
        }
        if let Some(c) = cmd {
            self.command(c);
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let Some(current) = self.snapshot.current else {
            return;
        };
        if self.tab == Tab::Admin {
            return;
        }
        let group = self
            .snapshot
            .groups
            .get(current)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        egui::Panel::bottom("composer")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin {
                left: 6,
                right: 6,
                top: 8,
                bottom: 10,
            }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if theme::toggle(ui, false, theme::ACCENT, &theme::icon_or(icon::ATTACH, "+"))
                        .on_hover_text("Share a file (or drop files on the window)")
                        .clicked()
                    {
                        self.pick_file_to_share();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let send =
                            theme::primary(ui, true, theme::with_icon(icon::SEND, "Send"), 86.0)
                                .clicked();
                        let edit = ui.add(
                            TextEdit::singleline(&mut self.input)
                                .hint_text(format!("Message #{group}"))
                                .margin(Margin::symmetric(14, 7))
                                .desired_width(f32::INFINITY),
                        );
                        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if (send || enter) && !self.input.trim().is_empty() {
                            let text = std::mem::take(&mut self.input);
                            self.backend.send(ToBackend::Say(text));
                            edit.request_focus();
                        }
                    });
                });
            });
    }

    /// The Windows "Open" box, on its own thread so the window keeps
    /// drawing; the chosen file is shared in the current group.
    fn pick_file_to_share(&self) {
        let tx = self.backend.tx.clone();
        let _ = std::thread::Builder::new()
            .name("zc-open-file".into())
            .spawn(move || {
                let filters = [("All files", "*.*")];
                if let Some(p) = zc_platform::dialog::open_file("Share a file", &filters) {
                    let _ = tx.send(ToBackend::Command(format!("/file {}", p.display())));
                }
            });
    }

    /// Files dropped on the window are shared in the current group; while
    /// they hover, the window says so.
    fn file_drop(&mut self, ui: &egui::Ui) {
        if self.snapshot.current.is_none() {
            return;
        }
        let (hovering, dropped) = ui.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
            )
        });
        for path in dropped {
            self.command(format!("/file {}", path.display()));
        }
        if hovering {
            let rect = ui.ctx().content_rect();
            let painter = ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("file-drop"),
            ));
            painter.rect_filled(rect, 0, Color32::from_rgba_unmultiplied(8, 4, 8, 200));
            painter.rect_stroke(
                rect.shrink(18.0),
                18,
                Stroke::new(3.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "drop to share",
                FontId::new(40.0, theme::serif_italic()),
                theme::HEADING,
            );
        }
    }

    /// Uploads the newest frame of the watched screen, if it changed.
    fn video_texture(&mut self, ctx: &egui::Context) -> Option<TextureHandle> {
        let (gen_id, img) = self.media.as_ref()?.video()?;
        Some(upload(ctx, &mut self.video, "screen", gen_id, &img))
    }

    fn draw_video(&mut self, ui: &mut egui::Ui, area: Vec2) {
        let ctx = ui.ctx().clone();
        match self.video_texture(&ctx) {
            Some(tex) => draw_fitted(ui, &tex, area),
            None => {
                ui.allocate_ui(area, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label("Waiting for the first frame…");
                    });
                });
            }
        }
    }

    fn file_preview_window(&mut self, ctx: &egui::Context) {
        if let Some((title, data)) = self.file_preview_data.take() {
            self.open_image_preview_data(ctx, title, data);
        }
        if let Some(result) = self.file_preview_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("Could not load this image.".into()))
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }) {
            self.file_preview_rx = None;
            match result {
                Ok((width, height, rgba)) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                    self.file_preview_tex = Some(ctx.load_texture(
                        "file-preview",
                        image,
                        TextureOptions::LINEAR,
                    ));
                }
                Err(error) => self.file_preview_error = Some(error),
            }
        }
        let Some(title) = self.file_preview.clone() else {
            return;
        };
        if self.file_preview_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut open = true;
        egui::Window::new(format!("Preview · {title}"))
            .open(&mut open)
            .resizable(true)
            .default_size([760.0, 560.0])
            .show(ctx, |ui| {
                if let Some(texture) = &self.file_preview_tex {
                    draw_fitted(ui, texture, ui.available_size());
                } else if let Some(error) = &self.file_preview_error {
                    ui.label(RichText::new(error).color(theme::ERROR));
                } else {
                    ui.centered_and_justified(|ui| ui.label("Loading image…"));
                }
            });
        if !open {
            self.file_preview = None;
            self.file_preview_rx = None;
            self.file_preview_tex = None;
            self.file_preview_error = None;
        }
    }

    fn open_image_preview_data(&mut self, ctx: &egui::Context, title: String, data: Vec<u8>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("zc-image-preview".into())
            .spawn(move || {
                let result = (|| {
                    const MAX_PIXELS: u64 = 32_000_000;
                    let reader = image::ImageReader::new(std::io::Cursor::new(data.clone()))
                        .with_guessed_format()
                        .map_err(|e| e.to_string())?;
                    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
                    if u64::from(width) * u64::from(height) > MAX_PIXELS {
                        return Err("Image is too large to preview (32 megapixel limit).".into());
                    }
                    let image = image::load_from_memory(&data)
                        .map_err(|e| e.to_string())?
                        .to_rgba8();
                    Ok((width as usize, height as usize, image.into_raw()))
                })();
                let _ = tx.send(result);
                repaint.request_repaint();
            });
        self.file_preview = Some(title);
        self.file_preview_rx = Some(rx);
        self.file_preview_tex = None;
        self.file_preview_error = None;
    }

    fn open_video_preview(&mut self, ctx: &egui::Context, title: String, data: Vec<u8>) {
        if let Some(stop) = self.file_video_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_paused = paused.clone();
        let repaint = ctx.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let extension = std::path::Path::new(&title)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let _ = std::thread::Builder::new()
            .name("zc-video-preview".into())
            .spawn(move || {
                play_video_file(data, &extension, &worker_stop, &worker_paused, tx);
                repaint.request_repaint();
            });
        self.file_video = Some(title);
        self.file_video_rx = Some(rx);
        self.file_video_data = None;
        self.file_video_tex = None;
        self.file_video_error = None;
        self.file_video_stop = Some(stop);
        self.file_video_paused = paused;
    }

    fn stop_video_preview(&mut self) {
        if let Some(stop) = self.file_video_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.backend.send(ToBackend::StopVideoPreview);
        self.file_video = None;
        self.file_video_rx = None;
        self.file_video_tex = None;
        self.file_video_error = None;
        self.file_video_paused
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    fn video_preview_window(&mut self, ctx: &egui::Context) {
        if let Some((title, data)) = self.file_video_data.take() {
            self.open_video_preview(ctx, title, data);
        }
        let mut last_frame = None;
        let mut finished = false;
        if let Some(rx) = &self.file_video_rx {
            loop {
                match rx.try_recv() {
                    Ok(Ok(frame)) => last_frame = Some(frame),
                    Ok(Err(error)) => {
                        self.file_video_error = Some(error);
                        finished = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if let Some(frame) = last_frame {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width, frame.height],
                &frame.rgba,
            );
            self.file_video_tex = Some(ctx.load_texture(
                "file-video-preview",
                image,
                TextureOptions::LINEAR,
            ));
        }
        if finished {
            self.file_video_rx = None;
        }
        let Some(title) = self.file_video.clone() else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(33));
        let mut open = true;
        let mut stop_clicked = false;
        egui::Window::new(format!("Video · {title}"))
            .open(&mut open)
            .resizable(true)
            .default_size([900.0, 600.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let paused = self.file_video_paused.load(std::sync::atomic::Ordering::Relaxed);
                    if ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                        self.file_video_paused.store(!paused, std::sync::atomic::Ordering::Relaxed);
                        self.backend.send(ToBackend::PausePreview(!paused));
                    }
                    if ui.button("Stop").clicked() {
                        stop_clicked = true;
                    }
                    ui.label(RichText::new("Video plays locally").small().color(theme::MUTED));
                });
                if let Some(texture) = &self.file_video_tex {
                    draw_fitted(ui, texture, ui.available_size());
                } else if let Some(error) = &self.file_video_error {
                    ui.label(RichText::new(error).color(theme::ERROR));
                } else {
                    ui.centered_and_justified(|ui| ui.label("Opening video…"));
                }
            });
        if !open || stop_clicked {
            self.stop_video_preview();
        }
    }

    /// Our own stream. Frames are made only while the app has focus.
    fn draw_preview(&mut self, ui: &mut egui::Ui, area: Vec2) {
        let Some(preview) = self.media.as_ref().and_then(|m| m.preview()) else {
            return;
        };
        let focused = ui.input(|i| i.focused);
        preview.set_wanted(focused);
        if !focused {
            ui.label(
                RichText::new("Preview paused while ZeroCukru is in the background.")
                    .small()
                    .color(theme::MUTED),
            );
            return;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        match preview.latest() {
            Some((gen_id, img)) => {
                let tex = upload(ui.ctx(), &mut self.preview_tex, "preview", gen_id, &img);
                draw_fitted(ui, &tex, area);
            }
            None => {
                ui.label(
                    RichText::new("Starting preview…")
                        .small()
                        .color(theme::MUTED),
                );
            }
        }
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        // The welcome board lies on the lace; a group is a pin of its own.
        let frame = if self.snapshot.groups.is_empty() {
            Frame::new().inner_margin(Margin::symmetric(16, 14))
        } else {
            theme::pin()
                .fill(Color32::from_rgba_unmultiplied(23, 21, 25, 238))
                .inner_margin(Margin::symmetric(18, 12))
                .outer_margin(Margin {
                    left: 4,
                    right: 4,
                    top: 12,
                    bottom: 2,
                })
        };
        egui::CentralPanel::default_margins()
            .frame(frame)
            .show(ui, |ui| {
                if self.tab == Tab::Settings {
                    self.settings_page(ui);
                    return;
                }
                if self.snapshot.groups.is_empty() {
                    self.welcome(ui);
                    return;
                }
                if let Some(g) = self
                    .snapshot
                    .current
                    .and_then(|i| self.snapshot.groups.get(i))
                {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("# {}", g.name))
                                .family(theme::serif())
                                .size(30.0)
                                .color(theme::HEADING),
                        );
                        let people = if g.members == 1 { "member" } else { "members" };
                        ui.label(
                            RichText::new(format!("{} {people}", g.members)).color(theme::MUTED),
                        );
                    });
                    self.tabs(ui);
                    ui.separator();
                    if self.tab == Tab::Admin {
                        self.admin(ui);
                        return;
                    }
                }
                self.chat(ui);
                watermark(ui);
            });
    }

    /// Chat or admin, as pills; admin shows how many votes wait.
    fn tabs(&mut self, ui: &mut egui::Ui) {
        let open = self.snapshot.proposals.len();
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (tab, label) in [(Tab::Chat, "chat"), (Tab::Admin, "admin")] {
                let on = self.tab == tab;
                let text = RichText::new(label).color(if on { theme::INK } else { theme::TEXT });
                let button = egui::Button::new(text)
                    .fill(if on {
                        theme::PAPER
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if on {
                        Stroke::NONE
                    } else {
                        Stroke::new(1.0, theme::LINE)
                    })
                    .min_size(Vec2::new(68.0, 28.0));
                let r = ui.add(button);
                if r.clicked() {
                    self.tab = tab;
                }
                if tab == Tab::Admin && open > 0 {
                    let c = r.rect.right_top() + Vec2::new(-3.0, 3.0);
                    ui.painter().circle_filled(c, 8.5, theme::ACCENT);
                    ui.painter().text(
                        c,
                        Align2::CENTER_CENTER,
                        open.to_string(),
                        FontId::new(10.5, theme::semibold()),
                        Color32::WHITE,
                    );
                    r.on_hover_text(if open == 1 {
                        "1 vote waits for you".to_string()
                    } else {
                        format!("{open} votes wait for you")
                    });
                }
            }
        });
        ui.add_space(2.0);
    }

    /// Invites, open votes and the results of past ones.
    fn admin(&mut self, ui: &mut egui::Ui) {
        let mut cmd = None;
        let mut ask: Option<bool> = None;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(6.0);
                theme::section(ui, "invite friends");
                ui.label(
                    RichText::new(
                        "New members join by vote. Start an invite vote; once most members \
                         say yes, you get a one-time ticket to send to your friend.",
                    )
                    .color(theme::MUTED),
                );
                ui.add_space(4.0);
                if theme::primary(
                    ui,
                    true,
                    theme::with_icon(icon::ADD_FRIEND, "Invite someone"),
                    0.0,
                )
                .clicked()
                {
                    cmd = Some("/invite".to_string());
                }
                ui.add_space(20.0);
                theme::section(ui, "open votes");
                if self.snapshot.proposals.is_empty() {
                    ui.label(RichText::new("Nothing to vote on right now.").color(theme::MUTED));
                }
                for p in &self.snapshot.proposals {
                    if let Some(c) = vote_card(ui, p) {
                        cmd = Some(c);
                    }
                    ui.add_space(8.0);
                }
                ui.add_space(20.0);
                theme::section(ui, "results");
                if self.snapshot.vote_history.is_empty() {
                    ui.label(RichText::new("No vote has been decided yet.").color(theme::MUTED));
                }
                egui::Grid::new("vote-results")
                    .num_columns(4)
                    .striped(true)
                    .spacing([18.0, 8.0])
                    .show(ui, |ui| {
                        for h in &self.snapshot.vote_history {
                            let (word, color) = match h.result {
                                VoteResult::Passed => ("PASSED", theme::TALKING),
                                VoteResult::Rejected => ("REJECTED", theme::ERROR),
                                VoteResult::Expired => ("EXPIRED", theme::MUTED),
                                VoteResult::Open => ("OPEN", theme::ACCENT),
                            };
                            ui.label(
                                RichText::new(word)
                                    .small()
                                    .family(theme::semibold())
                                    .color(color),
                            );
                            ui.label(&h.action);
                            ui.label(RichText::new(format!("by {}", h.author)).color(theme::MUTED));
                            ui.label(
                                RichText::new(format!(
                                    "{} yes · {} no  ·  {}",
                                    h.yes,
                                    h.no,
                                    ago(h.created_unix)
                                ))
                                .small()
                                .color(theme::MUTED),
                            );
                            ui.end_row();
                        }
                    });
                ui.add_space(20.0);
                theme::section(ui, "this group");
                ui.label(
                    RichText::new(
                        "Leaving takes only you out. Deleting removes the group, its channels \
                         and history for every member; it goes to a vote, and an admin's yes \
                         decides alone.",
                    )
                    .color(theme::MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(theme::with_icon(icon::HANG_UP, "Leave group…"))
                        .clicked()
                    {
                        ask = Some(false);
                    }
                    if ui
                        .button(
                            RichText::new(theme::with_icon(icon::DELETE, "Delete group…"))
                                .color(theme::ERROR),
                        )
                        .clicked()
                    {
                        ask = Some(true);
                    }
                });
            });
        if let Some(c) = cmd {
            self.command(c);
        }
        let name = self
            .snapshot
            .current
            .and_then(|i| self.snapshot.groups.get(i))
            .map(|g| g.name.clone())
            .unwrap_or_default();
        self.dialog = match ask {
            Some(true) => Some(Dialog::Confirm {
                title: "delete group",
                text: format!(
                    "Delete \"{name}\" with its channels and history, for every member? It \
                     goes to a vote; an admin's yes decides alone."
                ),
                command: "/deletegroup".into(),
                button: "Delete group",
            }),
            Some(false) => Some(Dialog::Confirm {
                title: "leave group",
                text: format!(
                    "Leave \"{name}\"? Its chat is removed from this PC. To come back you \
                     need a new invite."
                ),
                command: "/leavegroup".into(),
                button: "Leave group",
            }),
            None => self.dialog.take(),
        };
    }

    /// No groups yet: a board of pins, two of which start one.
    fn welcome(&mut self, ui: &mut egui::Ui) {
        #[derive(Clone, Copy)]
        enum Pin {
            New,
            Join,
            Picture(board::Art),
        }
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(
                    RichText::new("welcome to your board")
                        .family(theme::serif_italic())
                        .size(34.0)
                        .color(theme::HEADING),
                );
                ui.label(
                    RichText::new("Create a group for your friends, or join one with a ticket.")
                        .color(theme::MUTED),
                );
                ui.add_space(18.0);
                let gap = 14.0;
                let full = ui.available_width();
                let cols = ((full + gap) / (150.0 + gap)).floor().clamp(2.0, 4.0) as usize;
                let width = full.min(cols as f32 * 230.0 + (cols - 1) as f32 * gap);
                let pins = [
                    (Pin::New, 0.9),
                    (Pin::Picture(board::Art::Cover), 1.4),
                    (Pin::Picture(board::Art::Pomegranate), 0.95),
                    (Pin::Join, 0.9),
                    (Pin::Picture(board::Art::Can), 1.15),
                    (Pin::Picture(board::Art::Poster), 1.05),
                ];
                let ratios: Vec<f32> = pins.iter().map(|p| p.1).collect();
                let origin = ui.cursor().min;
                let (rects, height) = board::masonry(origin, width, cols, gap, &ratios);
                ui.allocate_exact_size(Vec2::new(width, height + 12.0), Sense::hover());
                let ctx = ui.ctx().clone();
                for ((pin, _), rect) in pins.iter().zip(rects) {
                    match *pin {
                        Pin::New => {
                            if board::action_pin(
                                ui,
                                rect,
                                egui::Id::unique("pin-new-group"),
                                icon::ADD,
                                "start a group",
                                "for you and your friends",
                                true,
                            )
                            .clicked()
                            {
                                self.dialog = Some(Dialog::NewGroup {
                                    name: String::new(),
                                });
                            }
                        }
                        Pin::Join => {
                            if board::action_pin(
                                ui,
                                rect,
                                egui::Id::unique("pin-join"),
                                icon::LINK,
                                "join with a ticket",
                                "paste what a friend sent you",
                                false,
                            )
                            .clicked()
                            {
                                self.dialog = Some(Dialog::Join {
                                    ticket: String::new(),
                                });
                            }
                        }
                        Pin::Picture(art) => {
                            board::paint(&ctx, ui.painter(), rect, art);
                            pin_it(ui.painter(), rect, art);
                        }
                    }
                }
            });
    }

    fn chat(&mut self, ui: &mut egui::Ui) {
        let mut cmd = None;
        let previewing_audio = self.media.as_ref().is_some_and(|m| m.local_previewing());
        let group = self
            .snapshot
            .current
            .and_then(|i| self.snapshot.groups.get(i))
            .map(|g| g.name.clone())
            .unwrap_or_default();
        ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Chat older than three months sits in the archive.
                let (word, line) = if self.snapshot.showing_archive {
                    ("hide archived messages", "/archive hide")
                } else {
                    ("show archived messages (older than 3 months)", "/archive")
                };
                ui.vertical_centered(|ui| {
                    if ui
                        .add(
                            egui::Label::new(RichText::new(word).small().color(theme::MUTED))
                                .wrap()
                                .sense(Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Kept compressed and encrypted on this PC")
                        .clicked()
                    {
                        cmd = Some(MessageAction::Command(line.to_string()));
                    }
                });
                if self.snapshot.messages.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(
                            RichText::new(theme::icon_or(icon::MESSAGE, ""))
                                .size(40.0)
                                .color(theme::QUIET),
                        );
                        ui.label(
                            RichText::new("no messages yet")
                                .family(theme::serif_italic())
                                .size(24.0)
                                .color(theme::MUTED),
                        );
                        ui.label(RichText::new(format!("Say hi to #{group}.")).color(theme::MUTED));
                    });
                }
                let mut previous: Option<(&str, bool)> = None;
                for m in &self.snapshot.messages {
                    // Several messages in a row from one person share a header.
                    let follow_up = previous == Some((m.author.as_str(), m.mine));
                    previous = Some((m.author.as_str(), m.mine));
                    ui.add_space(if follow_up { 2.0 } else { 8.0 });
                    let layout = if m.mine {
                        Layout::right_to_left(Align::Min)
                    } else {
                        Layout::left_to_right(Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        if !m.mine {
                            if follow_up {
                                ui.add_space(30.0 + ui.spacing().item_spacing.x);
                            } else {
                                theme::avatar(ui, &m.author, 30.0, false);
                            }
                        }
                        let fill = if m.mine {
                            theme::MINE_FILL
                        } else {
                            theme::RAISED
                        };
                        // Speech bubbles: the corner by the speaker stays sharp.
                        let corners = if m.mine {
                            CornerRadius {
                                nw: 16,
                                ne: 16,
                                sw: 16,
                                se: 4,
                            }
                        } else {
                            CornerRadius {
                                nw: 16,
                                ne: 16,
                                sw: 4,
                                se: 16,
                            }
                        };
                        Frame::new()
                            .fill(fill)
                            .corner_radius(corners)
                            .inner_margin(Margin::symmetric(12, 7))
                            .show(ui, |ui| {
                                ui.set_max_width(ui.available_width() * 0.7);
                                ui.vertical(|ui| {
                                    if !m.mine && !follow_up {
                                        ui.label(
                                            RichText::new(&m.author)
                                                .small()
                                                .family(theme::semibold())
                                                .color(theme::person_color(&m.author)),
                                        );
                                    }
                                    if let Some(action) =
                                        Self::message_body(ui, m, previewing_audio)
                                    {
                                        cmd = Some(action);
                                    }
                                });
                            });
                    });
                }
                ui.add_space(6.0);
            });
        if let Some(action) = cmd {
            match action {
                MessageAction::Command(c) => self.command(c),
                MessageAction::PreviewImageFile(id) => {
                    self.backend.send(ToBackend::PreviewImageFile(id));
                }
                MessageAction::PreviewAudioFile(id) => {
                    self.backend.send(ToBackend::PreviewAudioFile(id));
                }
                MessageAction::PreviewVideoFile(id) => {
                    self.backend.send(ToBackend::PreviewVideoFile(id));
                }
                MessageAction::StopAudio => self.command("/preview stop"),
            }
        }
    }

    /// Draws a message and returns the action for a button in it.
    fn message_body(
        ui: &mut egui::Ui,
        m: &MessageView,
        previewing_audio: bool,
    ) -> Option<MessageAction> {
        let Some(file) = &m.file else {
            ui.label(&m.text);
            return None;
        };
        let mut cmd = None;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(theme::icon_or(icon::DOCUMENT, "[file]"))
                    .size(26.0)
                    .color(theme::GOLD),
            );
            ui.vertical(|ui| {
                ui.add(egui::Label::new(RichText::new(&m.text).family(theme::semibold())).wrap());
                let id = &file.id;
                match &file.state {
                    FileState::Available => {
                        if theme::primary(
                            ui,
                            true,
                            theme::with_icon(icon::DOWNLOAD, "Download"),
                            130.0,
                        )
                        .clicked()
                        {
                            cmd = Some(MessageAction::Command(format!("/download {id}")));
                        }
                    }
                    FileState::Downloading {
                        done,
                        total,
                        sources,
                    } => {
                        let text = if *total == 0 {
                            "Looking for members who have it…".to_string()
                        } else if *sources == 0 {
                            format!(
                                "{}% · waiting for someone who has it to come online",
                                done * 100 / total
                            )
                        } else {
                            let who = if *sources == 1 { "member" } else { "members" };
                            format!("{}% · from {sources} {who}", done * 100 / total)
                        };
                        if *total > 0 {
                            ui.add(
                                egui::ProgressBar::new(*done as f32 / *total as f32)
                                    .desired_width(220.0)
                                    .desired_height(6.0),
                            );
                        }
                        ui.label(RichText::new(text).small().color(theme::MUTED));
                    }
                    FileState::Ready if m.mine => {
                        ui.label(RichText::new("Shared").small().color(theme::MUTED));
                        if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio)
                        {
                            cmd = Some(action);
                        }
                    }
                    FileState::Ready => {
                        if theme::primary(
                            ui,
                            true,
                            theme::with_icon(icon::SAVE, "Save to Downloads"),
                            170.0,
                        )
                        .clicked()
                        {
                            cmd = Some(MessageAction::Command(format!("/save {id}")));
                        }
                        if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio)
                        {
                            cmd = Some(action);
                        }
                    }
                    FileState::Saved(path) => {
                        if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio)
                        {
                            cmd = Some(action);
                        }
                        if ui
                            .button(theme::with_icon(icon::FOLDER, "Show in folder"))
                            .on_hover_text(path.as_str())
                            .clicked()
                        {
                            let _ = std::process::Command::new("explorer")
                                .arg(format!("/select,{path}"))
                                .spawn();
                        }
                    }
                    FileState::Expired => {
                        ui.label(
                            RichText::new("Expired: shared files last 30 days")
                                .small()
                                .color(theme::MUTED),
                        );
                    }
                    FileState::Failed(e) => {
                        ui.label(RichText::new(e.as_str()).small().color(theme::ERROR));
                        if ui
                            .button(theme::with_icon(icon::REFRESH, "Try again"))
                            .clicked()
                        {
                            cmd = Some(MessageAction::Command(format!("/download {id}")));
                        }
                    }
                }
            });
        });
        cmd
    }

    fn vault_preview_action(
        ui: &mut egui::Ui,
        file: &zerocukru::app::FileView,
        previewing_audio: bool,
    ) -> Option<MessageAction> {
        if is_previewable_image(&file.name)
            && ui.button(theme::with_icon(icon::VIEW, "Preview image")).clicked()
        {
            return Some(MessageAction::PreviewImageFile(file.id.clone()));
        }
        if is_previewable_video(&file.name)
            && ui.button(theme::with_icon(icon::VIEW, "Play video here")).clicked()
        {
            return Some(MessageAction::PreviewVideoFile(file.id.clone()));
        }
        if is_previewable_audio(&file.name)
            && ui
                .button(if previewing_audio {
                    theme::with_icon(icon::STOP, "Stop audio")
                } else {
                    "Play audio here".to_owned()
                })
                .clicked()
        {
            return Some(if previewing_audio {
                MessageAction::StopAudio
            } else {
                MessageAction::PreviewAudioFile(file.id.clone())
            });
        }
        None
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn fullscreen_ui(&mut self, ui: &mut egui::Ui) {
        if ui.input(|i| i.key_pressed(Key::Escape)) || self.snapshot.watching.is_none() {
            let ctx = ui.ctx().clone();
            self.set_fullscreen(&ctx, false);
            return;
        }
        egui::CentralPanel::default_margins()
            .frame(Frame::new().fill(Color32::BLACK))
            .show(ui, |ui| {
                let area = ui.available_size();
                self.draw_video(ui, area);
            });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut send: Option<ToBackend> = None;
        let mut chosen_private = None;
        let mut browse_export = false;
        let title = match dialog {
            Dialog::NewGroup { .. } => "new group",
            Dialog::Join { .. } => "join a group",
            Dialog::Ticket(_) => "invite approved",
            Dialog::Name { .. } => "your name",
            Dialog::ExportAccount { .. } => "move account to another pc",
            Dialog::DeleteAccount { .. } => "delete account",
            Dialog::Share { .. } => "share screen",
            Dialog::Text { title, .. } | Dialog::Confirm { title, .. } => title,
        };
        // A one-time ticket must not vanish on a stray click.
        let sticky = matches!(dialog, Dialog::Ticket(_));
        let modal = egui::Modal::new(egui::Id::unique("dialog"))
            .frame(
                Frame::new()
                    .fill(theme::DIALOG)
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .stroke(Stroke::new(1.0, theme::TRIM))
                    .corner_radius(4)
                    .shadow(theme::HARD_SHADOW),
            )
            .backdrop_color(Color32::from_rgba_unmultiplied(6, 3, 6, 200))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                Frame::new()
                    .inner_margin(Margin {
                        left: 22,
                        right: 22,
                        top: 26,
                        bottom: 20,
                    })
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(title)
                                .family(theme::serif_italic())
                                .size(27.0)
                                .color(theme::HEADING),
                        );
                        let (rule, _) =
                            ui.allocate_exact_size(Vec2::new(36.0, 2.0), Sense::hover());
                        ui.painter().rect_filled(rule, 1.0, theme::ACCENT);
                        ui.add_space(8.0);
                        match dialog {
                            Dialog::Text {
                                label,
                                value,
                                command,
                                button,
                                ..
                            } => {
                                ui.label(RichText::new(*label).color(theme::MUTED));
                                let r = ui.add(
                                    TextEdit::singleline(value)
                                        .char_limit(32)
                                        .desired_width(f32::INFINITY),
                                );
                                if value.is_empty() && !r.has_focus() && !r.lost_focus() {
                                    r.request_focus();
                                }
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = !value.trim().is_empty();
                                    if theme::primary(ui, ok, *button, 90.0).clicked()
                                        || (enter && ok)
                                    {
                                        send = Some(ToBackend::Command(format!(
                                            "{command} {}",
                                            value.trim()
                                        )));
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Confirm {
                                text,
                                command,
                                button,
                                ..
                            } => {
                                ui.label(text.as_str());
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    if theme::stop_button(ui, *button).clicked() {
                                        send = Some(ToBackend::Command(command.clone()));
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::NewGroup { name } => {
                                ui.label(RichText::new("Name").color(theme::MUTED));
                                let r = ui.add(
                                    TextEdit::singleline(name)
                                        .hint_text("friends")
                                        .desired_width(f32::INFINITY),
                                );
                                // Focus once; re-focusing every frame would eat Enter.
                                if name.is_empty() && !r.has_focus() && !r.lost_focus() {
                                    r.request_focus();
                                }
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = !name.trim().is_empty();
                                    if theme::primary(ui, ok, "Create", 90.0).clicked()
                                        || (enter && ok)
                                    {
                                        send = Some(ToBackend::Command(format!(
                                            "/create {}",
                                            name.trim()
                                        )));
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Name { name } => {
                                ui.label(
                                    RichText::new("The name your friends see").color(theme::MUTED),
                                );
                                let r = ui.add(
                                    TextEdit::singleline(name)
                                        .char_limit(32)
                                        .desired_width(f32::INFINITY),
                                );
                                if name.is_empty() && !r.has_focus() && !r.lost_focus() {
                                    r.request_focus();
                                }
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = !name.trim().is_empty();
                                    if theme::primary(ui, ok, "Save", 90.0).clicked()
                                        || (enter && ok)
                                    {
                                        send = Some(ToBackend::Command(format!(
                                            "/name {}",
                                            name.trim()
                                        )));
                                        close = true;
                                    }
                                    if ui.button("Later").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Join { ticket } => {
                                ui.label(
                                    RichText::new(
                                        "Paste the ticket (starts with zc1) a friend sent you",
                                    )
                                    .color(theme::MUTED),
                                );
                                ui.add(
                                    TextEdit::multiline(ticket)
                                        .desired_rows(4)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = ticket.trim().starts_with("zc1");
                                    if theme::primary(ui, ok, "Join", 90.0).clicked() {
                                        send = Some(ToBackend::Command(format!(
                                            "/join {}",
                                            ticket.trim()
                                        )));
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Ticket(t) => {
                                ui.label(
                                "Send this one-time ticket to your friend. It is valid for 7 days.",
                            );
                                let mut shown = t.clone();
                                ui.add(
                                    TextEdit::multiline(&mut shown)
                                        .desired_rows(4)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    if theme::primary(
                                        ui,
                                        true,
                                        theme::with_icon(icon::COPY, "Copy"),
                                        90.0,
                                    )
                                    .clicked()
                                    {
                                        ui.ctx().copy_text(t.clone());
                                    }
                                    if ui.button("Close").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Share {
                                sources,
                                pick,
                                private,
                            } => {
                                ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                    if sources.is_empty() {
                                        ui.label(
                                            RichText::new("Nothing to share was found.")
                                                .color(theme::MUTED),
                                        );
                                    }
                                    let mut heading = None;
                                    for (i, src) in sources.iter().enumerate() {
                                        let window =
                                            matches!(src.source, zc_video::Source::Window(_));
                                        if heading != Some(window) {
                                            heading = Some(window);
                                            ui.add_space(4.0);
                                            let h = if window {
                                                "windows and apps"
                                            } else {
                                                "screens"
                                            };
                                            ui.label(
                                                RichText::new(h)
                                                    .family(theme::serif_italic())
                                                    .size(18.0)
                                                    .color(theme::HEADING),
                                            );
                                        }
                                        let glyph = if window { icon::APP } else { icon::SCREEN };
                                        let text = format!(
                                            "{}  -  {}  ({}x{})",
                                            shorten(&src.title, 44),
                                            shorten(&src.detail, 22),
                                            src.width,
                                            src.height
                                        );
                                        let row = egui::Button::selectable(
                                            *pick == Some(i),
                                            theme::with_icon(glyph, &text),
                                        )
                                        .min_size(Vec2::new(ui.available_width(), 28.0))
                                        .truncate();
                                        if ui.add(row).clicked() {
                                            *pick = Some(i);
                                        }
                                    }
                                });
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Who can watch").color(theme::MUTED));
                                    ui.radio_value(private, false, "Everyone in the group")
                                        .on_hover_text(
                                            "Any member can click Watch, in the call or not",
                                        );
                                    ui.radio_value(private, true, "Only people in the call")
                                        .on_hover_text(
                                            "Members outside the call can't watch; leaving the \
                                             call stops it for them",
                                        );
                                });
                                ui.label(
                                    RichText::new("Shared at 1080p, 30 fps.")
                                        .small()
                                        .color(theme::MUTED),
                                );
                                ui.label(
                                    RichText::new(
                                        "A window is shared on its own: whatever covers it stays \
                                     private. Minimized windows can't be shared.",
                                    )
                                    .small()
                                    .color(theme::MUTED),
                                );
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let picked = pick.and_then(|i| sources.get(i));
                                    if theme::primary(
                                        ui,
                                        picked.is_some(),
                                        theme::with_icon(icon::SCREEN, "Share"),
                                        90.0,
                                    )
                                    .clicked()
                                        && let Some(src) = picked
                                    {
                                        let q = if *private { "private" } else { "open" };
                                        let line = match src.source {
                                            zc_video::Source::Screen(id) => {
                                                format!("/share {q} screen {id}")
                                            }
                                            zc_video::Source::Window(id) => {
                                                format!("/share {q} window {id}")
                                            }
                                            zc_video::Source::MainScreen => format!("/share {q}"),
                                        };
                                        send = Some(ToBackend::Command(line));
                                        chosen_private = Some(*private);
                                        close = true;
                                    }
                                    if ui
                                        .button(theme::with_icon(icon::REFRESH, "Refresh"))
                                        .clicked()
                                    {
                                        *sources = zc_video::sources();
                                        *pick = default_pick(sources);
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::ExportAccount { path, pass } => {
                                ui.label(
                                    "Saves your account (identity, groups and names) as one \
                                 encrypted file. On the other PC choose \"Sign in with your \
                                 account file\" and enter your password. Use the account on \
                                 one PC at a time.",
                                );
                                ui.add_space(6.0);
                                ui.label(RichText::new("Save to").color(theme::MUTED));
                                ui.horizontal(|ui| {
                                    if ui
                                        .button(theme::with_icon(icon::FOLDER, "Browse…"))
                                        .clicked()
                                    {
                                        browse_export = true;
                                    }
                                    ui.add(TextEdit::singleline(path).desired_width(f32::INFINITY));
                                });
                                ui.label(RichText::new("Your password").color(theme::MUTED));
                                let r = ui.add(
                                    TextEdit::singleline(pass)
                                        .password(true)
                                        .desired_width(f32::INFINITY),
                                );
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = !pass.is_empty() && !path.trim().is_empty();
                                    if theme::primary(
                                        ui,
                                        ok,
                                        theme::with_icon(icon::EXPORT, "Export"),
                                        90.0,
                                    )
                                    .clicked()
                                        || (enter && ok)
                                    {
                                        send = Some(ToBackend::ExportAccount {
                                            path: path.trim().to_string(),
                                            passphrase: std::mem::take(pass),
                                        });
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::DeleteAccount { pass, sure } => {
                                ui.label(
                                    "Removes your account from this PC for good: your identity, \
                                     groups, chat history and received files. Your groups keep \
                                     the messages you already sent.",
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(
                                        "There is no server and no backup. Unless you saved an \
                                         account file with \"Move account to another PC\", it \
                                         can't be brought back.",
                                    )
                                    .color(theme::ERROR),
                                );
                                ui.add_space(6.0);
                                theme::switch(ui, sure, "I understand, delete it");
                                ui.label(RichText::new("Your password").color(theme::MUTED));
                                let r = ui.add(
                                    TextEdit::singleline(pass)
                                        .password(true)
                                        .desired_width(f32::INFINITY),
                                );
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let ok = *sure && !pass.is_empty();
                                    let button = egui::Button::new(
                                        RichText::new(theme::with_icon(
                                            icon::DELETE,
                                            "Delete for good",
                                        ))
                                        .color(Color32::WHITE),
                                    )
                                    .fill(theme::DANGER)
                                    .corner_radius(theme::PILL);
                                    if ui.add_enabled(ok, button).clicked() || (enter && ok) {
                                        send = Some(ToBackend::DeleteAccount {
                                            passphrase: std::mem::take(pass),
                                        });
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                        }
                    });
            });
        ctx.layer_painter(modal.response.layer_id)
            .extend(theme::ornament_corners(modal.response.rect));
        if modal.should_close() && !sticky {
            close = true;
        }
        if let Some(msg) = send {
            self.backend.send(msg);
        }
        if let Some(p) = chosen_private {
            self.share_private = p;
        }
        if close {
            self.dialog = None;
        }
        if browse_export {
            self.pick(ctx, Pick::Export);
        }
    }
}

/// An open vote: what, who, how far it got, and Yes/No until you vote.
fn vote_card(ui: &mut egui::Ui, p: &ProposalView) -> Option<String> {
    let mut cmd = None;
    let card = Frame::new()
        .fill(theme::RAISED)
        .stroke(Stroke::new(1.0, theme::TRIM))
        .corner_radius(theme::PIN_RADIUS)
        .inner_margin(Margin {
            left: 18,
            right: 12,
            top: 10,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::avatar(ui, &p.author, 26.0, false);
                ui.label(
                    RichText::new(format!("{} wants to {}", p.author, p.action))
                        .color(theme::HEADING),
                );
            });
            ui.label(
                RichText::new(format!("Started {}", ago(p.created_unix)))
                    .small()
                    .color(theme::MUTED),
            );
            // How close it is to passing.
            let width = ui.available_width().min(320.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
            let done = (p.yes as f32 / p.needed.max(1) as f32).min(1.0);
            ui.painter().rect_filled(rect, 3.0, theme::INK);
            ui.painter().rect_filled(
                egui::Rect::from_min_size(rect.min, Vec2::new(width * done, rect.height())),
                3.0,
                theme::ACCENT,
            );
            ui.label(
                RichText::new(format!(
                    "{} yes · {} no · {} yes needed to pass",
                    p.yes, p.no, p.needed
                ))
                .small()
                .color(theme::MUTED),
            );
            match p.my_vote {
                Some(yes) => {
                    let text = format!("You voted {}.", if yes { "yes" } else { "no" });
                    ui.label(
                        RichText::new(theme::with_icon(icon::CHECK, &text))
                            .small()
                            .color(theme::TALKING),
                    );
                }
                None => {
                    ui.horizontal(|ui| {
                        if theme::primary(ui, true, theme::with_icon(icon::CHECK, "Yes"), 70.0)
                            .clicked()
                        {
                            cmd = Some(format!("/vote {} yes", p.number));
                        }
                        if ui.button(theme::with_icon(icon::CLOSE, "No")).clicked() {
                            cmd = Some(format!("/vote {} no", p.number));
                        }
                    });
                }
            }
        });
    // A coin on top: this waits for a decision.
    ui.painter().extend(theme::coin(
        card.response.rect.center_top() + Vec2::new(0.0, 3.0),
        6.0,
    ));
    cmd
}

/// Gold trim on a picture: corner pieces, or a coin on top.
fn pin_it(p: &egui::Painter, rect: egui::Rect, art: board::Art) {
    p.rect_stroke(
        rect,
        theme::PIN_RADIUS,
        Stroke::new(1.0, theme::TRIM),
        egui::StrokeKind::Inside,
    );
    match art {
        board::Art::Cover | board::Art::Can => p.extend(theme::ornament_corners(rect)),
        board::Art::Pomegranate | board::Art::Poster => {
            p.extend(theme::coin(rect.center_top() + Vec2::new(0.0, 10.0), 6.5));
        }
    }
}

/// "5 min ago" and the like.
fn ago(unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = now.saturating_sub(unix);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// A group in the list: red when it is the open one.
fn group_row(ui: &mut egui::Ui, name: &str, members: usize, selected: bool) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let (fill, fg, sub) = if selected {
            (theme::ACCENT, theme::ON_ACCENT, theme::ON_ACCENT)
        } else if resp.hovered() {
            (theme::RAISED, theme::HEADING, theme::MUTED)
        } else {
            (Color32::TRANSPARENT, theme::TEXT, theme::MUTED)
        };
        let p = ui.painter();
        p.rect_filled(rect, theme::PIN_RADIUS, fill);
        let count = p.layout_no_wrap(
            theme::with_icon(icon::PEOPLE, &members.to_string()),
            FontId::proportional(12.0),
            sub,
        );
        let mut job = egui::text::LayoutJob::simple_singleline(
            format!("# {name}"),
            FontId::proportional(14.5),
            fg,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(
            (rect.width() - count.size().x - 30.0).max(10.0),
        );
        let title = p.layout_job(job);
        p.galley(
            pos2(rect.left() + 10.0, rect.center().y - title.size().y / 2.0),
            title,
            fg,
        );
        p.galley(
            pos2(
                rect.right() - 10.0 - count.size().x,
                rect.center().y - count.size().y / 2.0,
            ),
            count,
            sub,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn share_dialog(private: bool) -> Dialog {
    let sources = zc_video::sources();
    let pick = default_pick(&sources);
    Dialog::Share {
        sources,
        pick,
        private,
    }
}

/// A volume slider from 0 to 4 where 2 is 100%: the bar fills up to the
/// knob and the percentage follows it. Takes and returns a gain (1.0 =
/// 100%); `Some` when moved. Double-click puts it back to 100%.
pub(super) fn volume_slider(ui: &mut egui::Ui, label: RichText, gain: f32) -> Option<f32> {
    let mut v = gain * 2.0;
    let mut moved = None;
    ui.horizontal(|ui| {
        ui.label(label);
        let pct = format!("{:.0}%", v * 50.0);
        ui.spacing_mut().slider_width = (ui.available_width() - 52.0).max(60.0);
        let r = ui
            .add(
                egui::Slider::new(&mut v, 0.0..=4.0)
                    .show_value(false)
                    .trailing_fill(true)
                    .step_by(0.02),
            )
            .on_hover_text("2 is 100%. Double-click for 100%.");
        // A tick at 100%, so the scale reads at a glance.
        let rail = r.rect.shrink2(Vec2::new(r.rect.height() / 2.0, 0.0));
        let x = rail.left() + rail.width() / 2.0;
        ui.painter().vline(
            x,
            r.rect.bottom() - 3.0..=r.rect.bottom() + 1.0,
            Stroke::new(1.5, theme::MUTED),
        );
        if r.double_clicked() {
            v = 2.0;
            moved = Some(1.0);
        } else if r.changed() {
            moved = Some(v / 2.0);
        }
        ui.label(RichText::new(pct).monospace());
    });
    moved
}

/// The main screen, else the first thing listed.
fn default_pick(sources: &[zc_video::SourceInfo]) -> Option<usize> {
    sources
        .iter()
        .position(|s| s.title.ends_with("(main)"))
        .or((!sources.is_empty()).then_some(0))
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

fn play_video_file(
    data: Vec<u8>,
    extension: &str,
    stop: &std::sync::atomic::AtomicBool,
    paused: &std::sync::atomic::AtomicBool,
    frames: std::sync::mpsc::SyncSender<Result<zc_video::Image, String>>,
) {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let result = (|| -> Result<(), String> {
        const MAX_PIXELS: u64 = 33_177_600;
        let mut file = tempfile::Builder::new()
            .prefix("zerocukru-preview-")
            .suffix(&format!(".{extension}"))
            .tempfile()
            .map_err(|e| format!("Couldn't prepare the video preview: {e}"))?;
        file.write_all(&data)
            .map_err(|e| format!("Couldn't prepare the video preview: {e}"))?;

        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .arg("stream=width,height,r_frame_rate")
            .args(["-of", "json"])
            .arg(file.path())
            .output()
            .map_err(|_| {
                "Video preview needs FFmpeg (ffmpeg and ffprobe) available in PATH.".to_string()
            })?;
        if !probe.status.success() {
            let detail = String::from_utf8_lossy(&probe.stderr);
            return Err(if detail.trim().is_empty() {
                "FFmpeg couldn't read this video file.".into()
            } else {
                format!("FFmpeg couldn't read this video: {}", detail.trim())
            });
        }
        let metadata: serde_json::Value = serde_json::from_slice(&probe.stdout)
            .map_err(|e| format!("Couldn't read the video details: {e}"))?;
        let stream = metadata
            .get("streams")
            .and_then(serde_json::Value::as_array)
            .and_then(|streams| streams.first())
            .ok_or_else(|| "This file doesn't contain a video track.".to_string())?;
        let width = stream
            .get("width")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "Couldn't read the video's width.".to_string())?;
        let height = stream
            .get("height")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "Couldn't read the video's height.".to_string())?;
        if width == 0 || height == 0 || width * height > MAX_PIXELS {
            return Err("Video dimensions are too large to preview.".into());
        }
        let fps = stream
            .get("r_frame_rate")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| {
                let (n, d) = s.split_once('/')?;
                let n = n.parse::<f64>().ok()?;
                let d = d.parse::<f64>().ok()?;
                (d > 0.0).then_some((n / d).clamp(1.0, 60.0))
            })
            .unwrap_or(30.0);
        let scale = (1280.0 / width as f64)
            .min(720.0 / height as f64)
            .min(1.0);
        let frame_width = ((width as f64 * scale).round() as u32).max(2) & !1;
        let frame_height = ((height as f64 * scale).round() as u32).max(2) & !1;
        let frame_len = (frame_width as usize)
            .checked_mul(frame_height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "Video frame is too large to preview.".to_string())?;

        let mut child = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-re", "-i"])
            .arg(file.path())
            .args(["-an", "-vf"])
            .arg(format!("scale={frame_width}:{frame_height}"))
            .args(["-r"])
            .arg(format!("{fps:.3}"))
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| {
                "Video preview needs FFmpeg (ffmpeg and ffprobe) available in PATH.".to_string()
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Couldn't read decoded video frames.".to_string())?;
        let mut frame = vec![0u8; frame_len];
        let mut frame_count = 0usize;
        loop {
            while paused.load(std::sync::atomic::Ordering::Relaxed)
                && !stop.load(std::sync::atomic::Ordering::Relaxed)
            {
                std::thread::sleep(Duration::from_millis(40));
            }
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
            let mut have = 0;
            while have < frame_len {
                match stdout.read(&mut frame[have..]) {
                    Ok(0) if have == 0 => break,
                    Ok(0) => {
                        let _ = child.kill();
                        return Err("Video ended on an incomplete frame.".into());
                    }
                    Ok(n) => have += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = child.kill();
                        return Err(format!("Couldn't read decoded video: {e}"));
                    }
                }
            }
            if have == 0 {
                break;
            }
            frame_count += 1;
            let image = zc_video::Image {
                width: frame_width as usize,
                height: frame_height as usize,
                rgba: frame.clone(),
            };
            match frames.try_send(Ok(image)) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    let _ = child.kill();
                    break;
                }
            }
        }
        let status = child
            .wait()
            .map_err(|e| format!("Couldn't stop the video decoder: {e}"))?;
        if !stop.load(std::sync::atomic::Ordering::Relaxed) && frame_count == 0 {
            return Err("FFmpeg decoded no video frames.".into());
        }
        if !stop.load(std::sync::atomic::Ordering::Relaxed) && !status.success() {
            return Err("FFmpeg stopped while decoding this video.".into());
        }
        Ok(())
    })();

    if let Err(error) = result {
        let _ = frames.send(Err(error));
    }
}

fn is_previewable_image(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "bmp" | "jpg" | "jpeg" | "png" | "tif" | "tiff"
            )
        })
}

fn is_previewable_audio(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp3" | "ogg" | "oga" | "flac" | "wav" | "m4a" | "aac" | "mp4" | "mov" | "m4v"
            )
        })
}

fn is_previewable_video(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "mpeg" | "mpg" | "wmv" | "flv"
            )
        })
}

/// Puts a frame into a texture, re-uploading only when it changed.
fn upload(
    ctx: &egui::Context,
    slot: &mut Option<(u64, TextureHandle)>,
    name: &str,
    gen_id: u64,
    img: &zc_video::Image,
) -> TextureHandle {
    if let Some((g, tex)) = slot
        && *g == gen_id
    {
        return tex.clone();
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba);
    match slot {
        Some((g, tex)) => {
            tex.set(image, VIDEO_TEXTURE);
            *g = gen_id;
            tex.clone()
        }
        None => {
            let tex = ctx.load_texture(name, image, VIDEO_TEXTURE);
            *slot = Some((gen_id, tex.clone()));
            tex
        }
    }
}

/// Draws a texture as large as fits in `area`, keeping its shape, centred.
/// The version as a faint 88x31 web button in the corner, the kind old
/// homepages lined up at the bottom: bevelled, gradient, tiny type.
fn watermark(ui: &egui::Ui) {
    let clip = ui.clip_rect();
    let size = Vec2::new(88.0, 31.0);
    let rect = egui::Rect::from_min_size(clip.right_bottom() - size - Vec2::new(10.0, 8.0), size);
    let mut p = ui.painter().clone();
    p.set_opacity(0.8);
    // Night-sky gradient, one line at a time.
    let (top, bottom) = (
        Color32::from_rgb(18, 20, 92),
        Color32::from_rgb(120, 18, 70),
    );
    for y in 0..31 {
        let t = y as f32 / 30.0;
        let c = Color32::from_rgb(
            (top.r() as f32 + (bottom.r() as f32 - top.r() as f32) * t) as u8,
            (top.g() as f32 + (bottom.g() as f32 - top.g() as f32) * t) as u8,
            (top.b() as f32 + (bottom.b() as f32 - top.b() as f32) * t) as u8,
        );
        p.rect_filled(
            egui::Rect::from_min_size(rect.min + Vec2::new(0.0, y as f32), Vec2::new(88.0, 1.0)),
            0,
            c,
        );
    }
    // Raised bevel: light top-left, dark bottom-right, black outline.
    let light = Stroke::new(1.0, Color32::from_gray(235));
    let dark = Stroke::new(1.0, Color32::from_gray(70));
    let r = rect.shrink(1.0);
    p.line_segment([r.left_bottom(), r.left_top()], light);
    p.line_segment([r.left_top(), r.right_top()], light);
    p.line_segment([r.right_top(), r.right_bottom()], dark);
    p.line_segment([r.right_bottom(), r.left_bottom()], dark);
    p.rect_stroke(
        rect,
        0,
        Stroke::new(1.0, Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    // A little soda-can square on the left, the name and version beside.
    let can = egui::Rect::from_min_size(rect.min + Vec2::new(4.0, 4.0), Vec2::new(23.0, 23.0));
    p.rect_filled(can, 0, Color32::from_rgb(196, 24, 44));
    p.rect_stroke(
        can,
        0,
        Stroke::new(1.0, Color32::from_gray(230)),
        egui::StrokeKind::Inside,
    );
    p.text(
        can.center(),
        Align2::CENTER_CENTER,
        "0",
        FontId::monospace(15.0),
        Color32::WHITE,
    );
    p.text(
        rect.min + Vec2::new(31.0, 6.0),
        Align2::LEFT_TOP,
        "ZEROCUKRU",
        FontId::monospace(8.5),
        Color32::from_rgb(255, 222, 0),
    );
    p.text(
        rect.min + Vec2::new(31.0, 17.0),
        Align2::LEFT_TOP,
        // No star: the badge's monospace font has none (it drew a box).
        format!("v{}", env!("CARGO_PKG_VERSION")),
        FontId::monospace(8.5),
        Color32::from_rgb(120, 255, 120),
    );
}

fn draw_fitted(ui: &mut egui::Ui, tex: &TextureHandle, area: Vec2) {
    let [w, h] = tex.resolution();
    let scale = (area.x / w as f32).min(area.y / h as f32);
    let size = Vec2::new(w as f32 * scale, h as f32 * scale);
    ui.vertical_centered(|ui| {
        ui.add(
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), size))
                .corner_radius(theme::PIN_RADIUS),
        );
    });
}

/// Documents\ZeroCukru account.zca, or next to the profile without a home.
fn default_export_path() -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    let dir = match home {
        Some(h) => std::path::PathBuf::from(h).join("Documents"),
        None => zerocukru::default_data_dir(),
    };
    dir.join("ZeroCukru account.zca").display().to_string()
}

impl Drop for Gui {
    fn drop(&mut self) {
        if let Some(stop) = &self.file_video_stop {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.manage_window(&ui.ctx().clone());
        self.poll_update(&ui.ctx().clone());
        self.poll_backend();
        self.poll_pickers();
        if !self.fullscreen {
            let rect = ui.max_rect();
            theme::backdrop(ui.ctx(), ui.painter(), rect);
        }
        match self.screen {
            Screen::Locked => self.locked_ui(ui),
            Screen::Main => {
                let ctx = ui.ctx().clone();
                // Talk lights and the mic meter move while in a call.
                if self.snapshot.in_call {
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                if self.fullscreen {
                    self.fullscreen_ui(ui);
                    return;
                }
                self.toolbar(ui);
                self.status_bar(ui);
                self.side_gutters(ui);
                self.left_w = self.left_panel(ui).width();
                self.right_w = self.right_panel(ui).width();
                self.composer(ui);
                self.central(ui);
                self.dialogs(&ctx);
                self.pip_window(&ctx);
                self.diagnostics_window(&ctx);
                self.file_preview_window(&ctx);
                self.video_preview_window(&ctx);
                self.file_drop(ui);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerocukru::app::{GroupView, MemberView, ProposalView, RadioView};

    #[test]
    fn preview_actions_accept_common_attachment_formats() {
        for path in ["art.BMP", "photo.jpg", "photo.jpeg", "screen.PNG", "scan.tiff"] {
            assert!(is_previewable_image(path), "{path}");
        }
        for path in ["song.mp3", "song.ogg", "song.flac", "song.wav", "song.m4a", "song.aac"] {
            assert!(is_previewable_audio(path), "{path}");
        }
        for path in ["clip.mp4", "clip.mov", "clip.mkv", "clip.webm", "clip.avi"] {
            assert!(is_previewable_video(path), "{path}");
        }
        assert!(!is_previewable_video("document.pdf"));
    }

    #[test]
    fn preview_buttons_work_for_shared_vault_files() {
        fn click(name: &str) -> Option<MessageAction> {
            let ctx = egui::Context::default();
            let file = zerocukru::app::FileView {
                id: "ab".repeat(32),
                name: name.into(),
                state: zerocukru::app::FileState::Ready,
            };
            let mut button_rect = egui::Rect::NOTHING;
            let mut layout = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(500.0, 100.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let response = if is_previewable_image(name) {
                        ui.button(theme::with_icon(icon::VIEW, "Preview image"))
                    } else if is_previewable_video(name) {
                        ui.button(theme::with_icon(icon::VIEW, "Play video here"))
                    } else {
                        ui.button("Play audio here")
                    };
                    button_rect = response.rect;
                },
            );
            layout.textures_delta.clear();
            let pos = button_rect.center();
            let mut action = None;
            for pressed in [true, false] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(500.0, 100.0),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    action = Gui::vault_preview_action(ui, &file, false);
                });
                out.textures_delta.clear();
            }
            action
        }

        assert!(matches!(click("picture.png"), Some(MessageAction::PreviewImageFile(_))));
        assert!(matches!(click("sound.wav"), Some(MessageAction::PreviewAudioFile(_))));
        assert!(matches!(click("clip.mov"), Some(MessageAction::PreviewVideoFile(_))));
    }

    #[test]
    fn video_player_decodes_a_local_clip_when_ffmpeg_is_available() {
        use std::process::Command;
        use std::sync::atomic::AtomicBool;

        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.mp4");
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("color=c=red:s=64x48:r=5")
            .args(["-t", "0.6", "-an", "-c:v", "mpeg4", "-pix_fmt", "yuv420p", "-y"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg couldn't create a test clip");

        let data = std::fs::read(path).unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let paused = std::sync::Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_paused = paused.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let worker = std::thread::spawn(move || {
            play_video_file(data, "mp4", &worker_stop, &worker_paused, tx)
        });
        let frame = rx
            .recv_timeout(Duration::from_secs(8))
            .expect("video decoder didn't emit a frame")
            .expect("video decoder reported an error");
        assert_eq!((frame.width, frame.height), (64, 48));
        assert_eq!(frame.rgba.len(), 64 * 48 * 4);
        worker.join().unwrap();
    }

    /// Draws one frame of the main screen; returns the side panels' rects.
    fn frame(ctx: &egui::Context, gui: &mut Gui) -> (egui::Rect, egui::Rect) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let mut rects = (egui::Rect::NOTHING, egui::Rect::NOTHING);
        let mut out = ctx.run_ui(input, |ui| {
            gui.toolbar(ui);
            gui.status_bar(ui);
            let left = gui.left_panel(ui);
            let right = gui.right_panel(ui);
            gui.composer(ui);
            gui.central(ui);
            rects = (left, right);
        });
        // No GPU here: drop the font atlas uploads.
        out.textures_delta.clear();
        rects
    }

    fn member(name: &str, me: bool) -> MemberView {
        MemberView {
            id: format!("{name}-id"),
            key: [0; 32],
            name: name.into(),
            me,
            online: me,
            in_voice: true,
            sharing: (!me).then(|| "1080p 30 fps".to_string()),
            sharing_private: false,
            admin: false,
        }
    }

    /// A widget a little wider than its panel used to widen the panel on
    /// every frame until it filled the window.
    #[test]
    fn side_panels_keep_their_width() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.snapshot = Snapshot {
            me: "tim".into(),
            groups: vec![GroupView {
                name: "cool kids".into(),
                members: 2,
            }],
            current: Some(0),
            members: vec![
                member("tim", true),
                member("a friend with a long name", false),
            ],
            proposals: vec![ProposalView {
                number: 1,
                author: "tim".into(),
                action: "invite someone new".into(),
                status: "1 yes / 0 no, needs 2".into(),
                ..Default::default()
            }],
            in_call: true,
            radio: Some(RadioView {
                dj: "tim".into(),
                dj_is_me: true,
                now: Some("some song".into()),
                loading: false,
                queue: vec!["next song".into()],
            }),
            ..Default::default()
        };
        let _ = frame(&ctx, &mut gui);
        let (left0, right0) = frame(&ctx, &mut gui);
        let mut last = (left0, right0);
        for _ in 0..30 {
            last = frame(&ctx, &mut gui);
        }
        let (left, right) = last;
        assert!(
            (right.width() - right0.width()).abs() < 0.5,
            "{right0:?} -> {right:?}"
        );
        assert!(
            (left.width() - left0.width()).abs() < 0.5,
            "{left0:?} -> {left:?}"
        );
        assert!(
            right.width() < 300.0,
            "right panel grew to {}",
            right.width()
        );
    }

    /// Clicking anywhere on a member's Watch button starts watching.
    #[test]
    fn watch_button_answers_clicks() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.snapshot = Snapshot {
            me: "tim".into(),
            groups: vec![GroupView {
                name: "cool kids".into(),
                members: 2,
            }],
            current: Some(0),
            members: vec![member("alice", false), member("tim", true)],
            ..Default::default()
        };
        let _ = frame(&ctx, &mut gui);
        let (_, right) = frame(&ctx, &mut gui);
        let mut hits = vec![];
        let at = |pos: egui::Pos2, pressed: bool| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            )),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
            ..Default::default()
        };
        let run = |gui: &mut Gui, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                gui.toolbar(ui);
                gui.status_bar(ui);
                gui.left_panel(ui);
                gui.right_panel(ui);
                gui.composer(ui);
                gui.central(ui);
            });
            out.textures_delta.clear();
        };
        let mut y = right.top();
        while y < right.top() + 160.0 {
            let mut x = right.left();
            while x < right.right() {
                gui.last_command = None;
                let p = egui::pos2(x, y);
                run(&mut gui, at(p, true));
                run(&mut gui, at(p, false));
                if let Some(c) = gui.last_command.take() {
                    hits.push((x as i32, y as i32, c));
                }
                x += 8.0;
            }
            y += 4.0;
        }
        assert!(
            hits.iter().any(|h| h.2.starts_with("/watch")),
            "no click reached Watch"
        );
    }

    /// The same in a smaller window, with channels and chat, drawn the way
    /// the real window is.
    #[test]
    fn watch_works_in_a_small_window() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        let mut bob = member("bob", true);
        bob.admin = true;
        gui.snapshot = Snapshot {
            me: "bob".into(),
            groups: vec![GroupView {
                name: "Soda Lab".into(),
                members: 2,
            }],
            current: Some(0),
            members: vec![member("alice", false), bob],
            channels: vec![zerocukru::app::ChannelView {
                name: "general".into(),
                number: 1,
                current: true,
            }],
            admin: true,
            messages: vec![MessageView {
                author: "alice".into(),
                mine: false,
                text: "hi".into(),
                file: None,
                archived: false,
            }],
            ..Default::default()
        };
        let size = Vec2::new(1008.0, 880.0);
        let at = |pos: egui::Pos2, pressed: bool| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
            ..Default::default()
        };
        let right = std::cell::Cell::new(egui::Rect::NOTHING);
        let run = |gui: &mut Gui, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                gui.toolbar(ui);
                gui.status_bar(ui);
                gui.left_panel(ui);
                right.set(gui.right_panel(ui));
                gui.composer(ui);
                gui.central(ui);
                gui.dialogs(&ui.ctx().clone());
                gui.pip_window(&ui.ctx().clone());
                gui.file_drop(ui);
            });
            out.textures_delta.clear();
        };
        run(&mut gui, at(egui::pos2(1.0, 1.0), false));
        run(&mut gui, at(egui::pos2(1.0, 1.0), false));
        let right = right.get();
        let mut hits = vec![];
        let mut y = right.top();
        while y < right.top() + 160.0 {
            let mut x = right.left();
            while x < right.right() {
                gui.last_command = None;
                let p = egui::pos2(x, y);
                run(&mut gui, at(p, true));
                run(&mut gui, at(p, false));
                if let Some(c) = gui.last_command.take() {
                    hits.push(c);
                }
                x += 8.0;
            }
            y += 4.0;
        }
        assert!(
            hits.iter().any(|h| h.starts_with("/watch")),
            "no click reached Watch (right panel {right:?})"
        );
    }
}
