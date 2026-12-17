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
    Backup {
        path: String,
        pass: String,
        repeat: String,
        error: Option<String>,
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
    fullscreen: bool,
    asked_name: bool,
}

impl Gui {
    pub fn new(ctx: egui::Context, args: Args) -> Self {
        let profile_exists = zerocukru::store::exists(&args.data);
        Gui {
            backend: backend::spawn(ctx, args),
            screen: Screen::Locked,
            profile_exists,
            passphrase: String::new(),
            passphrase_repeat: String::new(),
            busy: false,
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
                        let creating = !self.profile_exists;
                        ui.label(if creating {
                            "Choose a passphrase to protect your new identity:"
                        } else {
                            "Enter your passphrase:"
                        });
                        let first = ui.add(
                            TextEdit::singleline(&mut self.passphrase)
                                .password(true)
                                .desired_width(f32::INFINITY),
                        );
                        if !self.busy && self.passphrase.is_empty() && !first.has_focus() {
                            first.request_focus();
                        }
                        let mut submit =
                            first.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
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
                        let label = if creating {
                            "Create identity"
                        } else {
                            "Unlock"
                        };
                        if ui
                            .add_enabled(!self.busy, egui::Button::new(label))
                            .clicked()
                            || (submit && !self.busy)
                        {
                            if creating && self.passphrase != self.passphrase_repeat {
                                self.error = Some("The passphrases don't match.".into());
                            } else {
                                self.error = None;
                                self.busy = true;
                                self.backend.send(ToBackend::Open {
                                    passphrase: self.passphrase.clone(),
                                });
                            }
                        }
                        if self.busy {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Starting…");
                            });
                        }
                        if let Some(e) = &self.error {
                            ui.add_space(6.0);
                            ui.colored_label(theme::ERROR, e);
                        }
                        if creating {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(
                                    "There is no account server: if you forget this passphrase \
                                     and have no backup, the identity is gone.",
                                )
                                .small()
                                .color(theme::MUTED),
                            );
                        }
                    });
            });
        });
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
                                egui::ComboBox::from_id_salt("quality")
                                    .width(110.0)
                                    .selected_text(QUALITIES[self.quality].1)
                                    .show_ui(ui, |ui| {
                                        for (i, (_, label)) in QUALITIES.iter().enumerate() {
                                            ui.selectable_value(&mut self.quality, i, *label);
                                        }
                                    });
                                if ui
                                    .add_enabled(in_group, egui::Button::new("Share screen"))
                                    .clicked()
                                {
                                    self.command(format!("/share {}", QUALITIES[self.quality].0));
                                }
                            }
                        }
                        ui.separator();
                        if ui.button("Backup identity").clicked() {
                            self.dialog = Some(Dialog::Backup {
                                path: zerocukru::default_data_dir()
                                    .with_file_name("ZeroCukru-backup.zcb")
                                    .display()
                                    .to_string(),
                                pass: String::new(),
                                repeat: String::new(),
                                error: None,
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

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("groups")
            .resizable(true)
            .default_size(210.0)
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
            });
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

    fn right_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("info")
            .resizable(true)
            .default_size(250.0)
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
            });
    }

    fn members_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Members").strong().color(theme::HEADING));
        let watching = self.snapshot.watching.as_ref().map(|w| w.1.clone());
        let mut cmd = None;
        for m in &self.snapshot.members {
            ui.horizontal(|ui| {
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
                    ui.set_width(ui.available_width());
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
        ui.horizontal(|ui| {
            let edit = ui.add(
                TextEdit::singleline(&mut self.radio_link)
                    .hint_text("Song link")
                    .desired_width(ui.available_width() - 50.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button("Add").clicked() || enter) && !self.radio_link.trim().is_empty() {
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
                ui.horizontal(|ui| {
                    let send_width = 70.0;
                    let edit = ui.add(
                        TextEdit::singleline(&mut self.input)
                            .hint_text("Message — or drop a file onto the window to share it")
                            .desired_width(ui.available_width() - send_width - 8.0),
                    );
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if (ui
                        .add_sized([send_width, 24.0], egui::Button::new("Send"))
                        .clicked()
                        || enter)
                        && !self.input.trim().is_empty()
                    {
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
        if self.video.as_ref().map(|v| v.0) != Some(gen_id) {
            let image =
                egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba);
            match &mut self.video {
                Some((g, tex)) => {
                    tex.set(image, TextureOptions::LINEAR);
                    *g = gen_id;
                }
                None => {
                    let tex = ctx.load_texture("screen", image, TextureOptions::LINEAR);
                    self.video = Some((gen_id, tex));
                }
            }
        }
        self.video.as_ref().map(|v| v.1.clone())
    }

    fn draw_video(&mut self, ui: &mut egui::Ui, area: Vec2) {
        let ctx = ui.ctx().clone();
        match self.video_texture(&ctx) {
            Some(tex) => {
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
            None => {
                ui.allocate_ui(area, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label("Waiting for the first frame…");
                    });
                });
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
        let title = match dialog {
            Dialog::NewGroup { .. } => "New group",
            Dialog::Join { .. } => "Join a group",
            Dialog::Ticket(_) => "Invite approved",
            Dialog::Name { .. } => "Your name",
            Dialog::Backup { .. } => "Back up your identity",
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
                    Dialog::Backup {
                        path,
                        pass,
                        repeat,
                        error,
                    } => {
                        ui.label("Save to:");
                        ui.add(TextEdit::singleline(path).desired_width(f32::INFINITY));
                        ui.label("Backup passphrase (8+ characters):");
                        ui.add(
                            TextEdit::singleline(pass)
                                .password(true)
                                .desired_width(f32::INFINITY),
                        );
                        ui.label("Repeat it:");
                        ui.add(
                            TextEdit::singleline(repeat)
                                .password(true)
                                .desired_width(f32::INFINITY),
                        );
                        if let Some(e) = error {
                            ui.colored_label(theme::ERROR, e.as_str());
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Save backup").clicked() {
                                if pass.chars().count() < 8 {
                                    *error = Some("Use at least 8 characters.".into());
                                } else if pass != repeat {
                                    *error = Some("The passphrases don't match.".into());
                                } else {
                                    send = Some(ToBackend::Backup {
                                        path: path.clone(),
                                        passphrase: pass.clone(),
                                    });
                                    close = true;
                                }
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
                self.left_panel(ui);
                self.right_panel(ui);
                self.composer(ui);
                self.central(ui);
                self.dialogs(&ctx);
            }
        }
    }
}
