//! The ZeroCukru window: groups and voice on the left, chat (and a watched
//! screen) in the middle, members, votes and the radio on the right, a
//! toolbar on top and a status bar at the bottom.

mod backend;
pub mod theme;

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, Frame, Key, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    TextEdit, TextureHandle, TextureOptions, Vec2,
};
use zerocukru::Args;
use zerocukru::app::{FileState, MessageView, Snapshot};
use zerocukru::media::MediaShared;

use backend::{Handle, ToBackend, ToUi};

enum Screen {
    Locked,
    Main,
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
    Share {
        sources: Vec<zc_video::SourceInfo>,
        pick: Option<usize>,
        quality: usize,
    },
}

const QUALITIES: [(&str, &str); 3] = [
    ("720", "720p 30 fps"),
    ("1080", "1080p 30 fps"),
    ("1080p60", "1080p 60 fps"),
];
const TALK_LEVEL: f32 = 0.02;
const ACTIVITY_KEEP: usize = 8;

pub struct Gui {
    backend: Handle,
    screen: Screen,
    profile_exists: bool,
    /// Opening an account this PC remembers: no passphrase box.
    auto_open: bool,
    /// First start: setting up with an account from another PC.
    importing: bool,
    import_path: String,
    passphrase: String,
    passphrase_repeat: String,
    busy: bool,
    error: Option<String>,
    snapshot: Snapshot,
    media: Option<Arc<MediaShared>>,
    status: Option<(String, bool)>,
    activity: Vec<(String, bool)>,
    input: String,
    radio_link: String,
    quality: usize,
    dialog: Option<Dialog>,
    video: Option<(u64, TextureHandle)>,
    /// Our own stream, as the preview shows it.
    preview_tex: Option<(u64, TextureHandle)>,
    fullscreen: bool,
    asked_name: bool,
}

impl Gui {
    pub fn new(ctx: egui::Context, args: Args) -> Self {
        let profile_exists = zerocukru::store::exists(&args.data);
        let auto_open = profile_exists && zerocukru::store::is_remembered(&args.data);
        Gui {
            backend: backend::spawn(ctx, args),
            screen: Screen::Locked,
            profile_exists,
            auto_open,
            importing: false,
            import_path: String::new(),
            passphrase: String::new(),
            passphrase_repeat: String::new(),
            busy: auto_open,
            error: None,
            snapshot: Snapshot::default(),
            media: None,
            status: None,
            activity: Vec::new(),
            input: String::new(),
            radio_link: String::new(),
            quality: 0,
            dialog: None,
            video: None,
            preview_tex: None,
            fullscreen: false,
            asked_name: false,
        }
    }

    fn command(&mut self, line: impl Into<String>) {
        self.backend.send(ToBackend::Command(line.into()));
    }

    fn note(&mut self, text: String, error: bool) {
        self.status = Some((text.clone(), error));
        self.activity.push((text, error));
        if self.activity.len() > ACTIVITY_KEEP {
            self.activity.remove(0);
        }
    }

    fn poll_backend(&mut self) {
        while let Ok(msg) = self.backend.rx.try_recv() {
            match msg {
                ToUi::Opened(media) => {
                    self.screen = Screen::Main;
                    self.media = Some(media);
                    self.busy = false;
                    self.passphrase.clear();
                    self.passphrase_repeat.clear();
                }
                ToUi::Snapshot(s) => {
                    self.snapshot = *s;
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
                ToUi::Notice(n) if !n.is_empty() => self.note(n, false),
                ToUi::Notice(_) => {}
                ToUi::Error(e) => {
                    self.busy = false;
                    self.auto_open = false;
                    match self.screen {
                        Screen::Locked => self.error = Some(e),
                        Screen::Main => self.note(e, true),
                    }
                }
                ToUi::Ticket(t) => self.dialog = Some(Dialog::Ticket(t)),
            }
        }
    }

    // ---- unlock screen ----------------------------------------------------

    fn locked_ui(&mut self, ui: &mut egui::Ui) {
        // An account file dropped on the first-start screen fills the path.
        if !self.profile_exists
            && let Some(path) = ui.input(|i| {
                i.raw
                    .dropped_files
                    .first()
                    .map(|f| f.path().display().to_string())
            })
        {
            self.importing = true;
            self.import_path = path;
        }
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.2);
                Frame::new()
                    .fill(Color32::from_rgb(248, 251, 255))
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(6)
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width(360.0);
                        ui.label(RichText::new("ZeroCukru").size(28.0).color(theme::HEADING));
                        ui.label(
                            RichText::new("Peer-to-peer, end-to-end encrypted.")
                                .color(theme::MUTED),
                        );
                        ui.add_space(16.0);
                        if self.auto_open {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Opening your account…");
                            });
                            return;
                        }
                        self.account_form(ui);
                    });
            });
        });
    }

    fn account_form(&mut self, ui: &mut egui::Ui) {
        let first_start = !self.profile_exists;
        if first_start {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.importing, false, "New account");
                ui.selectable_value(&mut self.importing, true, "Account from another PC");
            });
            ui.add_space(8.0);
        }
        let creating = first_start && !self.importing;
        let mut submit = false;
        if self.importing && first_start {
            ui.label("Account file:");
            ui.add(
                TextEdit::singleline(&mut self.import_path)
                    .hint_text("Drop the file here, or paste its path")
                    .desired_width(f32::INFINITY),
            );
        }
        ui.label(if creating {
            "Choose a passphrase for your account:"
        } else {
            "Passphrase:"
        });
        let first = ui.add(
            TextEdit::singleline(&mut self.passphrase)
                .password(true)
                .desired_width(f32::INFINITY),
        );
        if !self.busy && self.passphrase.is_empty() && !first.has_focus() && !self.importing {
            first.request_focus();
        }
        submit |= first.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if creating {
            ui.label("Repeat it:");
            let second = ui.add(
                TextEdit::singleline(&mut self.passphrase_repeat)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
            submit = second.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        }
        ui.add_space(8.0);
        let label = match (first_start, self.importing) {
            (false, _) => "Open",
            (true, false) => "Create account",
            (true, true) => "Open account",
        };
        if (ui
            .add_enabled(!self.busy, egui::Button::new(label))
            .clicked()
            || submit)
            && !self.busy
        {
            self.error = None;
            if creating && self.passphrase != self.passphrase_repeat {
                self.error = Some("The passphrases don't match.".into());
            } else if first_start && self.importing && self.import_path.trim().is_empty() {
                self.error = Some("Choose the account file first.".into());
            } else {
                self.busy = true;
                let passphrase = self.passphrase.clone();
                self.backend.send(if first_start && self.importing {
                    ToBackend::Import {
                        path: self.import_path.clone(),
                        passphrase,
                    }
                } else {
                    ToBackend::Open { passphrase }
                });
            }
        }
        if self.busy {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Opening…");
            });
        }
        if let Some(e) = &self.error {
            ui.add_space(6.0);
            ui.colored_label(theme::ERROR, e);
        }
        if first_start {
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "This PC remembers your account. To use it on another PC, use Export \
                     account and open the file there with this passphrase. Nobody can reset \
                     a forgotten passphrase.",
                )
                .small()
                .color(theme::MUTED),
            );
        }
    }

    // ---- main screen ------------------------------------------------------

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar")
            .frame(Frame::new().inner_margin(Margin::symmetric(8, 6)))
            .show(ui, |ui| {
                theme::with_gradient(ui, theme::TOOLBAR_TOP, theme::TOOLBAR_BOTTOM, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("New group").clicked() {
                            self.dialog = Some(Dialog::NewGroup {
                                name: String::new(),
                            });
                        }
                        if ui.button("Join with ticket").clicked() {
                            self.dialog = Some(Dialog::Join {
                                ticket: String::new(),
                            });
                        }
                        let in_group = self.snapshot.current.is_some();
                        if ui
                            .add_enabled(in_group, egui::Button::new("Invite"))
                            .on_hover_text(
                                "Starts a vote. You get a ticket to send once it passes.",
                            )
                            .clicked()
                        {
                            self.command("/invite");
                        }
                        ui.separator();
                        match self.snapshot.sharing.clone() {
                            Some((q, viewers)) => {
                                if ui
                                    .button(format!("Stop sharing ({q}, {viewers} watching)"))
                                    .clicked()
                                {
                                    self.command("/unshare");
                                }
                            }
                            None => {
                                if ui
                                    .add_enabled(in_group, egui::Button::new("Share screen"))
                                    .on_hover_text("A whole screen, or one window or app")
                                    .clicked()
                                {
                                    self.dialog = Some(share_dialog(self.quality));
                                }
                            }
                        }
                        ui.separator();
                        if ui.button("Export account").clicked() {
                            self.dialog = Some(Dialog::ExportAccount {
                                path: default_export_path(),
                                pass: String::new(),
                            });
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .button(format!("You: {}", self.snapshot.me))
                                .on_hover_text("Change the name others see")
                                .clicked()
                            {
                                self.dialog = Some(Dialog::Name {
                                    name: self.snapshot.me.clone(),
                                });
                            }
                        });
                    });
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status")
            .frame(Frame::new().inner_margin(Margin::symmetric(8, 3)))
            .show(ui, |ui| {
                theme::with_gradient(ui, theme::STATUS_TOP, theme::STATUS_BOTTOM, |ui| {
                    ui.horizontal(|ui| match &self.status {
                        Some((text, err)) => {
                            let color = if *err { theme::ERROR } else { theme::TEXT };
                            ui.label(
                                RichText::new(text.lines().next().unwrap_or(""))
                                    .small()
                                    .color(color),
                            );
                        }
                        None => {
                            ui.label(RichText::new("Ready").small().color(theme::MUTED));
                        }
                    });
                });
            });
    }

    fn light(ui: &mut egui::Ui, on: bool) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
        let color = if on { theme::TALKING } else { theme::QUIET };
        ui.painter().circle_filled(rect.center(), 4.5, color);
    }

    /// Returns where the panel ended up (the layout test checks it).
    fn left_panel(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        egui::Panel::left("groups")
            .resizable(true)
            .default_size(210.0)
            .size_range(170.0..=360.0)
            .frame(Frame::new().inner_margin(Margin::same(8)))
            .show(ui, |ui| {
                theme::with_gradient(ui, theme::SIDEBAR_TOP, theme::SIDEBAR_BOTTOM, |ui| {
                    ui.label(RichText::new("Groups").strong().color(theme::HEADING));
                    ui.add_space(4.0);
                    if self.snapshot.groups.is_empty() {
                        ui.label(RichText::new("None yet").color(theme::MUTED));
                    }
                    let mut pick = None;
                    for (i, g) in self.snapshot.groups.iter().enumerate() {
                        let selected = self.snapshot.current == Some(i);
                        let text = format!("# {}   ({})", g.name, g.members);
                        if ui.selectable_label(selected, text).clicked() && !selected {
                            pick = Some(i);
                        }
                    }
                    if let Some(i) = pick {
                        self.snapshot.current = Some(i);
                        self.command(format!("/use {}", i + 1));
                    }
                    if self.snapshot.current.is_some() {
                        ui.add_space(12.0);
                        ui.separator();
                        self.voice_section(ui);
                    }
                    ui.allocate_space(ui.available_size());
                });
            })
            .response
            .rect
    }

    fn voice_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Voice").strong().color(theme::HEADING));
        let levels = self.media.as_ref().map(|m| m.levels()).unwrap_or_default();
        let mic = self.media.as_ref().map(|m| m.mic_level()).unwrap_or(0.0);
        let in_voice: Vec<_> = self
            .snapshot
            .members
            .iter()
            .filter(|m| m.in_voice)
            .cloned()
            .collect();
        if in_voice.is_empty() {
            ui.label(RichText::new("Nobody is in voice").color(theme::MUTED));
        }
        for m in &in_voice {
            ui.horizontal(|ui| {
                let talking = if m.me {
                    self.snapshot.in_call && mic > TALK_LEVEL
                } else {
                    levels.get(&m.key).is_some_and(|l| *l > TALK_LEVEL)
                };
                Self::light(ui, talking);
                let name = if m.me {
                    format!("{} (you)", m.name)
                } else {
                    m.name.clone()
                };
                ui.label(name);
            });
        }
        ui.add_space(6.0);
        if !self.snapshot.in_call {
            if let Some(other) = &self.snapshot.call_elsewhere {
                ui.label(
                    RichText::new(format!("You are in voice in \"{other}\"."))
                        .small()
                        .color(theme::MUTED),
                );
            }
            if ui.button("Join voice").clicked() {
                self.command("/voice");
            }
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        ui.add(
            egui::ProgressBar::new((mic * 6.0).min(1.0))
                .desired_width(150.0)
                .desired_height(6.0),
        )
        .on_hover_text("Your microphone");
        ui.horizontal(|ui| {
            let muted = media.muted();
            if ui.button(if muted { "Unmute" } else { "Mute" }).clicked() {
                media.set_muted(!muted);
            }
            let deaf = media.deafened();
            if ui
                .button(if deaf { "Undeafen" } else { "Deafen" })
                .clicked()
            {
                media.set_deafened(!deaf);
            }
            if ui.button("Leave").clicked() {
                self.command("/voice off");
            }
        });
        let mut v = media.voice_volume();
        if ui
            .add(egui::Slider::new(&mut v, 0.0..=2.0).text("Voices"))
            .changed()
        {
            media.set_voice_volume(v);
        }
        let mut r = media.radio_volume();
        if ui
            .add(egui::Slider::new(&mut r, 0.0..=1.5).text("Radio"))
            .changed()
        {
            media.set_radio_volume(r);
        }
        ui.label(
            RichText::new("Use headphones: echo cancellation is not in yet.")
                .small()
                .color(theme::MUTED),
        );
    }

    /// Returns where the panel ended up (the layout test checks it).
    fn right_panel(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        egui::Panel::right("info")
            .resizable(true)
            .default_size(250.0)
            .size_range(200.0..=420.0)
            .frame(Frame::new().inner_margin(Margin::same(8)))
            .show(ui, |ui| {
                theme::with_gradient(ui, theme::SIDEBAR_TOP, theme::SIDEBAR_BOTTOM, |ui| {
                    ScrollArea::vertical().show(ui, |ui| {
                        if self.snapshot.current.is_some() {
                            self.members_section(ui);
                            ui.add_space(10.0);
                            self.votes_section(ui);
                            ui.add_space(10.0);
                            self.radio_section(ui);
                            ui.add_space(10.0);
                        }
                        ui.label(RichText::new("Activity").strong().color(theme::HEADING));
                        for (text, err) in self.activity.iter().rev() {
                            let color = if *err { theme::ERROR } else { theme::MUTED };
                            ui.label(
                                RichText::new(text.lines().next().unwrap_or(""))
                                    .small()
                                    .color(color),
                            );
                        }
                    });
                    ui.allocate_space(ui.available_size());
                });
            })
            .response
            .rect
    }

    fn members_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Members").strong().color(theme::HEADING));
        let watching = self.snapshot.watching.as_ref().map(|w| w.1.clone());
        let mut cmd = None;
        for m in &self.snapshot.members {
            ui.horizontal_wrapped(|ui| {
                let name = if m.me {
                    format!("{} (you)", m.name)
                } else {
                    m.name.clone()
                };
                ui.label(name).on_hover_text(&m.id);
                if m.in_voice {
                    ui.label(RichText::new("voice").small().color(theme::TALKING));
                }
                if let Some(q) = &m.sharing {
                    ui.label(
                        RichText::new(format!("screen {q}"))
                            .small()
                            .color(theme::AUTHOR),
                    );
                    if !m.me {
                        if watching.as_deref() == Some(m.id.as_str()) {
                            if ui.small_button("Stop").clicked() {
                                cmd = Some("/unwatch".to_string());
                            }
                        } else if ui.small_button("Watch").clicked() {
                            cmd = Some(format!("/watch {}", m.id));
                        }
                    }
                }
            });
        }
        if let Some(c) = cmd {
            self.command(c);
        }
    }

    fn votes_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Votes").strong().color(theme::HEADING));
        if self.snapshot.proposals.is_empty() {
            ui.label(RichText::new("No open votes").color(theme::MUTED));
        }
        let mut votes = vec![];
        for p in &self.snapshot.proposals {
            Frame::group(ui.style())
                .fill(Color32::WHITE)
                .show(ui, |ui| {
                    ui.label(format!("{} wants to {}", p.author, p.action));
                    ui.label(RichText::new(&p.status).small().color(theme::MUTED));
                    ui.horizontal(|ui| {
                        if ui.button("Yes").clicked() {
                            votes.push(format!("/vote {} yes", p.number));
                        }
                        if ui.button("No").clicked() {
                            votes.push(format!("/vote {} no", p.number));
                        }
                    });
                });
        }
        for v in votes {
            self.command(v);
        }
    }

    fn radio_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Radio").strong().color(theme::HEADING));
        match self.snapshot.radio.clone() {
            Some(r) => {
                let dj = if r.dj_is_me {
                    "you".to_string()
                } else {
                    r.dj.clone()
                };
                ui.label(
                    RichText::new(format!("DJ: {dj}"))
                        .small()
                        .color(theme::MUTED),
                );
                match (&r.now, r.loading) {
                    (Some(t), true) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("Loading {t}"));
                        });
                    }
                    (Some(t), false) => {
                        ui.label(RichText::new(format!("Now: {t}")).color(theme::AUTHOR));
                    }
                    (None, _) => {
                        ui.label(RichText::new("Nothing playing").color(theme::MUTED));
                    }
                }
                for (i, q) in r.queue.iter().take(5).enumerate() {
                    ui.label(RichText::new(format!("{}. {q}", i + 1)).small());
                }
                if r.queue.len() > 5 {
                    ui.label(RichText::new(format!("…and {} more", r.queue.len() - 5)).small());
                }
                ui.horizontal(|ui| {
                    if ui.small_button("Skip").clicked() {
                        self.command("/skip");
                    }
                    if ui.small_button("Stop radio").clicked() {
                        self.command("/radiostop");
                    }
                });
            }
            None => {
                ui.label(RichText::new("Off. Paste a song link to start it.").color(theme::MUTED));
            }
        }
        // Button first, right to left, so the field takes exactly the width
        // left over; sizing it by hand made the panel grow every frame.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let add = ui.button("Add").clicked();
            let edit = ui.add(
                TextEdit::singleline(&mut self.radio_link)
                    .hint_text("Song link")
                    .desired_width(f32::INFINITY),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (add || enter) && !self.radio_link.trim().is_empty() {
                let link = std::mem::take(&mut self.radio_link);
                self.command(format!("/radio {}", link.trim()));
            }
        });
        ui.label(
            RichText::new(
                "Direct .mp3/.ogg/.flac/.m4a links work; YouTube and SoundCloud need yt-dlp. \
                 Join voice to listen.",
            )
            .small()
            .color(theme::MUTED),
        );
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        if self.snapshot.current.is_none() {
            return;
        }
        egui::Panel::bottom("composer")
            .frame(
                Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let send = ui
                        .add_sized([70.0, 24.0], egui::Button::new("Send"))
                        .clicked();
                    let edit = ui.add(
                        TextEdit::singleline(&mut self.input)
                            .hint_text("Message — or drop a file onto the window to share it")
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
        egui::CentralPanel::default_margins()
            .frame(
                Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| {
                if self.snapshot.groups.is_empty() {
                    self.welcome(ui);
                    return;
                }
                let watching = self.snapshot.watching.is_some();
                if let Some((q, viewers)) = self.snapshot.sharing.clone() {
                    ui.label(
                        RichText::new(format!("Your stream ({q}, {viewers} watching)"))
                            .strong()
                            .color(theme::HEADING),
                    );
                    let share = if watching { 0.25 } else { 0.4 };
                    let area = Vec2::new(ui.available_width(), ui.available_height() * share);
                    self.draw_preview(ui, area);
                    ui.separator();
                } else {
                    self.preview_tex = None;
                }
                if let Some((name, _)) = self.snapshot.watching.clone() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{name}'s screen"))
                                .strong()
                                .color(theme::HEADING),
                        );
                        if ui.small_button("Full screen").clicked() {
                            self.set_fullscreen(ui.ctx(), true);
                        }
                        if ui.small_button("Stop watching").clicked() {
                            self.command("/unwatch");
                        }
                    });
                    let area = Vec2::new(ui.available_width(), ui.available_height() * 0.62);
                    self.draw_video(ui, area);
                    ui.separator();
                }
                self.chat(ui);
            });
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.label(
                RichText::new("Welcome to ZeroCukru")
                    .size(22.0)
                    .color(theme::HEADING),
            );
            ui.label(
                RichText::new("Create a group for your friends, or join one with a ticket.")
                    .color(theme::MUTED),
            );
            ui.add_space(12.0);
            if ui.button("New group").clicked() {
                self.dialog = Some(Dialog::NewGroup {
                    name: String::new(),
                });
            }
            if ui.button("Join with ticket").clicked() {
                self.dialog = Some(Dialog::Join {
                    ticket: String::new(),
                });
            }
        });
    }

    fn chat(&mut self, ui: &mut egui::Ui) {
        let mut cmd = None;
        ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.snapshot.messages.is_empty() {
                    ui.label(RichText::new("No messages yet. Say hi!").color(theme::MUTED));
                }
                for m in &self.snapshot.messages {
                    let layout = if m.mine {
                        Layout::right_to_left(Align::Min)
                    } else {
                        Layout::left_to_right(Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        let (fill, stroke) = if m.mine {
                            (theme::MINE_FILL, theme::MINE_STROKE)
                        } else {
                            (Color32::WHITE, theme::OTHER_STROKE)
                        };
                        Frame::new()
                            .fill(fill)
                            .stroke(Stroke::new(1.0, stroke))
                            .corner_radius(6)
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_max_width(ui.available_width() * 0.7);
                                ui.vertical(|ui| {
                                    let who = if m.mine { "You" } else { m.author.as_str() };
                                    ui.label(
                                        RichText::new(who).small().strong().color(theme::AUTHOR),
                                    );
                                    if let Some(c) = Self::message_body(ui, m) {
                                        cmd = Some(c);
                                    }
                                });
                            });
                    });
                    ui.add_space(4.0);
                }
            });
        if let Some(c) = cmd {
            self.command(c);
        }
    }

    /// Draws a message; returns a command when a file button is clicked.
    fn message_body(ui: &mut egui::Ui, m: &MessageView) -> Option<String> {
        let Some(file) = &m.file else {
            ui.label(&m.text);
            return None;
        };
        ui.label(format!("File: {}", m.text));
        let mut cmd = None;
        ui.horizontal(|ui| match &file.state {
            FileState::Available => {
                if ui.small_button("Download").clicked() {
                    cmd = Some(format!("/download {}", file.id));
                }
            }
            FileState::Requested => {
                ui.spinner();
                ui.label(RichText::new("Downloading…").small().color(theme::MUTED));
            }
            FileState::Ready => {
                if ui.small_button("Save to Downloads").clicked() {
                    cmd = Some(format!("/save {}", file.id));
                }
            }
            FileState::Saved(path) => {
                ui.label(RichText::new("Saved").small().color(theme::TALKING));
                if ui.small_button("Show in folder").clicked() {
                    show_in_folder(path);
                }
            }
            FileState::Failed(e) => {
                ui.label(
                    RichText::new(format!("Failed: {e}"))
                        .small()
                        .color(theme::ERROR),
                );
                if ui.small_button("Retry").clicked() {
                    cmd = Some(format!("/download {}", file.id));
                }
            }
        });
        cmd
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
        let mut chosen_quality = None;
        let title = match dialog {
            Dialog::NewGroup { .. } => "New group",
            Dialog::Join { .. } => "Join a group",
            Dialog::Ticket(_) => "Invite approved",
            Dialog::Name { .. } => "Your name",
            Dialog::ExportAccount { .. } => "Export account",
            Dialog::Share { .. } => "Share screen",
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(420.0);
                match dialog {
                    Dialog::NewGroup { name } => {
                        ui.label("Name:");
                        let r = ui.add(
                            TextEdit::singleline(name)
                                .hint_text("friends")
                                .desired_width(f32::INFINITY),
                        );
                        // Focus once; re-focusing every frame would eat Enter.
                        if name.is_empty() && !r.has_focus() && !r.lost_focus() {
                            r.request_focus();
                        }
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.button("Create").clicked() || enter {
                                send = Some(ToBackend::Command(format!("/create {}", name.trim())));
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::Name { name } => {
                        ui.label("The name your friends see:");
                        let r = ui.add(
                            TextEdit::singleline(name)
                                .char_limit(32)
                                .desired_width(f32::INFINITY),
                        );
                        if name.is_empty() && !r.has_focus() && !r.lost_focus() {
                            r.request_focus();
                        }
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        ui.horizontal(|ui| {
                            let ok = !name.trim().is_empty();
                            if ui.add_enabled(ok, egui::Button::new("Save")).clicked()
                                || (enter && ok)
                            {
                                send = Some(ToBackend::Command(format!("/name {}", name.trim())));
                                close = true;
                            }
                            if ui.button("Later").clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::Join { ticket } => {
                        ui.label("Paste the ticket (starts with zc1) a friend sent you:");
                        ui.add(
                            TextEdit::multiline(ticket)
                                .desired_rows(4)
                                .desired_width(f32::INFINITY),
                        );
                        ui.horizontal(|ui| {
                            let ok = ticket.trim().starts_with("zc1");
                            if ui.add_enabled(ok, egui::Button::new("Join")).clicked() {
                                send = Some(ToBackend::Command(format!("/join {}", ticket.trim())));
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
                        ui.horizontal(|ui| {
                            if ui.button("Copy").clicked() {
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
                        quality,
                    } => {
                        ui.label("Choose what to share:");
                        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            if sources.is_empty() {
                                ui.label(
                                    RichText::new("Nothing to share was found.")
                                        .color(theme::MUTED),
                                );
                            }
                            let mut heading = None;
                            for (i, src) in sources.iter().enumerate() {
                                let window = matches!(src.source, zc_video::Source::Window(_));
                                if heading != Some(window) {
                                    heading = Some(window);
                                    ui.add_space(4.0);
                                    let h = if window {
                                        "Windows and apps"
                                    } else {
                                        "Screens"
                                    };
                                    ui.label(RichText::new(h).strong().color(theme::HEADING));
                                }
                                let text = format!(
                                    "{}  -  {}  ({}x{})",
                                    shorten(&src.title, 48),
                                    shorten(&src.detail, 24),
                                    src.width,
                                    src.height
                                );
                                if ui.selectable_label(*pick == Some(i), text).clicked() {
                                    *pick = Some(i);
                                }
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Quality:");
                            egui::ComboBox::from_id_salt("share-quality")
                                .selected_text(QUALITIES[*quality].1)
                                .show_ui(ui, |ui| {
                                    for (i, (_, label)) in QUALITIES.iter().enumerate() {
                                        ui.selectable_value(quality, i, *label);
                                    }
                                });
                        });
                        ui.label(
                            RichText::new(
                                "A window is shared on its own: whatever covers it stays \
                                 private. Minimized windows can't be shared.",
                            )
                            .small()
                            .color(theme::MUTED),
                        );
                        ui.horizontal(|ui| {
                            let picked = pick.and_then(|i| sources.get(i));
                            if ui
                                .add_enabled(picked.is_some(), egui::Button::new("Share"))
                                .clicked()
                                && let Some(src) = picked
                            {
                                let q = QUALITIES[*quality].0;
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
                                chosen_quality = Some(*quality);
                                close = true;
                            }
                            if ui.button("Refresh").clicked() {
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
                            "Saves your account (identity, groups and names) as one encrypted \
                             file. On the other PC choose \"Account from another PC\" and enter \
                             your passphrase. Use the account on one PC at a time.",
                        );
                        ui.add_space(4.0);
                        ui.label("Save to:");
                        ui.add(TextEdit::singleline(path).desired_width(f32::INFINITY));
                        ui.label("Your passphrase:");
                        let r = ui.add(
                            TextEdit::singleline(pass)
                                .password(true)
                                .desired_width(f32::INFINITY),
                        );
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        ui.horizontal(|ui| {
                            let ok = !pass.is_empty() && !path.trim().is_empty();
                            if ui.add_enabled(ok, egui::Button::new("Export")).clicked()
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
                }
            });
        if let Some(msg) = send {
            self.backend.send(msg);
        }
        if let Some(q) = chosen_quality {
            self.quality = q;
        }
        if close {
            self.dialog = None;
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<_> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        if self.snapshot.current.is_none() {
            self.note("Open a group first, then drop the file.".into(), true);
            return;
        }
        for path in dropped {
            self.command(format!("/file {}", path.display()));
        }
    }
}

fn share_dialog(quality: usize) -> Dialog {
    let sources = zc_video::sources();
    let pick = default_pick(&sources);
    Dialog::Share {
        sources,
        pick,
        quality,
    }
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
            tex.set(image, TextureOptions::LINEAR);
            *g = gen_id;
            tex.clone()
        }
        None => {
            let tex = ctx.load_texture(name, image, TextureOptions::LINEAR);
            *slot = Some((gen_id, tex.clone()));
            tex
        }
    }
}

/// Draws a texture as large as fits in `area`, keeping its shape, centred.
fn draw_fitted(ui: &mut egui::Ui, tex: &TextureHandle, area: Vec2) {
    let [w, h] = tex.resolution();
    let scale = (area.x / w as f32).min(area.y / h as f32);
    let size = Vec2::new(w as f32 * scale, h as f32 * scale);
    ui.vertical_centered(|ui| {
        ui.add(egui::Image::new(egui::load::SizedTexture::new(
            tex.id(),
            size,
        )));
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

/// Opens the file manager with the saved file selected.
fn show_in_folder(path: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{path}"))
        .spawn();
    #[cfg(not(windows))]
    if let Some(dir) = std::path::Path::new(path).parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_backend();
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
                self.handle_dropped_files(&ctx);
                self.toolbar(ui);
                self.status_bar(ui);
                let _ = self.left_panel(ui);
                let _ = self.right_panel(ui);
                self.composer(ui);
                self.central(ui);
                self.dialogs(&ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerocukru::app::{GroupView, MemberView, ProposalView, RadioView};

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
            in_voice: true,
            sharing: (!me).then(|| "1080p 60 fps".to_string()),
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
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.radio_link = "https://example.com/a/rather/long/link/to/some/song.mp3".into();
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
}
