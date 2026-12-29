//! The ZeroCukru window: groups and voice on the left, chat (or the group's
//! admin tab) and a watched screen in the middle, members on the right, a
//! toolbar on top and a status bar at the bottom, all pinned on a board.

mod anim;
mod backend;
mod board;
mod crop;
mod links;
mod pasted;
mod remote;
mod settings;
pub mod theme;
mod visualiser;
mod when;

use std::sync::Arc;
use std::sync::PoisonError;
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Rect, RichText,
    ScrollArea, Sense, Stroke, TextEdit, TextureHandle, TextureOptions, Vec2, pos2,
};
use zerocukru::Args;
use zerocukru::app::{FileState, MessageView, Snapshot};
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
    Settings,
}

enum Dialog {
    NewGroup {
        name: String,
    },
    Join {
        ticket: String,
        /// Taken from the clipboard, not typed.
        copied: bool,
    },
    Ticket {
        code: Option<String>,
        ticket: String,
    },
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
    /// What to stream: windows, screens and cameras, several at once.
    Share {
        sources: Vec<zc_video::SourceInfo>,
        /// With whether only its sound is wanted.
        picked: Vec<(zc_video::Source, bool)>,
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

/// What a friend needs to join with `code`, ready to send.
fn invite_message(code: &str) -> String {
    format!(
        "Join my group on ZeroCukru with this code: {code}\n\
         Copy this message and open the app. It works once, within 7 days, while I'm online.\n\
         Get the app: https://github.com/timafeibielawski/ZeroCukru/releases/latest"
    )
}

enum MessageAction {
    Command(String),
    /// Fetch the picture's bytes for its thumbnail.
    LoadThumb(String),
    /// Show the picture large.
    OpenPicture(String),
    /// Start editing one of our messages: its id and text.
    Edit(String, String),
    /// Ask first, then delete one of our messages.
    Delete(String),
    PreviewAudioFile(String, String),
    PreviewVideoFile(String),
    StopAudio,
}
/// Room taken by the masthead's title, and spare room kept in the toolbar
/// so measured widths that are a little off never end in an overlap.
const TOOLBAR_TITLE_ROOM: f32 = 200.0;
const TOOLBAR_SLACK: f32 = 24.0;

/// Streams and previews: the graphics card keeps smaller copies of each
/// frame (mipmaps), so a 1080p stream shown in a smaller box stays smooth
/// instead of shimmering, at no cost to the CPU.
const VIDEO_TEXTURE: TextureOptions = TextureOptions {
    mipmap_mode: Some(egui::TextureFilter::Linear),
    ..TextureOptions::LINEAR
};

/// The full screen key on the player's picture.
const FULL_SCREEN_KEY: Vec2 = Vec2::new(36.0, 28.0);
/// The chat is a slim column beside the stage: this share of the window,
/// kept between these widths.
const CHAT_SHARE: f32 = 0.3;
const CHAT_MIN: f32 = 320.0;
const CHAT_MAX: f32 = 400.0;
/// On a wider window the chat and the stage stay this wide together,
/// centred, so nothing is stretched thin.
const CONTENT_MAX: f32 = 1240.0;
/// How long a stream's channel number stays on screen after switching.
const CHANNEL_OSD: f32 = 2.5;

/// The footer ticker.
const TICKER: &str = "\u{2605} zero sugar \u{00B7} all fizz \u{2605} no servers, no sugar, \
no snooping \u{2605} talk \u{00B7} stream \u{00B7} share files \u{2605} straight from your PC to \
your friends' \u{2605} best enjoyed ice cold \u{2605}";

/// A decoded picture (width, height, RGBA) or why it failed.
type PreviewResult = Result<Decoded, String>;

/// A picture off the UI thread: one still, or the frames of a GIF.
enum Decoded {
    Still(usize, usize, Vec<u8>),
    Anim(Vec<anim::Frame>),
}

/// A picture from the chat, as the chat shows it.
enum Thumb {
    Loading,
    Failed,
    Ready(TextureHandle),
    /// A GIF: each frame's texture and how long it shows, in ms.
    Animated(Vec<(TextureHandle, u32)>),
}

impl Thumb {
    /// What to draw `time` seconds in: the texture, its size, and how long
    /// until it changes (infinite for a still).
    fn frame(&self, time: f64) -> Option<(egui::TextureId, [usize; 2], f64)> {
        match self {
            Thumb::Ready(t) => Some((t.id(), t.resolution(), f64::INFINITY)),
            Thumb::Animated(frames) => {
                let delays: Vec<u32> = frames.iter().map(|f| f.1).collect();
                let (i, next) = anim::frame_at(&delays, time);
                let t = &frames[i].0;
                Some((t.id(), t.resolution(), next))
            }
            _ => None,
        }
    }
}

/// Thumbnails kept at once; older ones are let go and reload if needed.
const THUMBS_KEPT: usize = 48;
/// The longest side of a thumbnail's texture (the click-to-enlarge view
/// uses the same one).
const THUMB_SIDE: u32 = 1280;
/// A picture in a message fits in this box.
const THUMB_BOX: Vec2 = Vec2::new(320.0, 240.0);
/// Notifications for one group are at least this far apart.
/// Messages closer together than this make one sound.
const SOUND_GAP: Duration = Duration::from_secs(3);

/// Coalesces incoming messages: a sound only when `SOUND_GAP` has passed
/// since the previous message, so a burst that keeps coming stays quiet.
#[derive(Default)]
struct Burst {
    last: Option<std::time::Instant>,
}

impl Burst {
    fn hit(&mut self, now: std::time::Instant) -> bool {
        let play = self.last.is_none_or(|l| now.duration_since(l) >= SOUND_GAP);
        self.last = Some(now);
        play
    }
}

const NOTIFY_EVERY: Duration = Duration::from_secs(4);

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
    /// The group list drops down from the group's name.
    groups_open: bool,
    /// Where the idle player's logo is, and where it is going.
    bounce: (egui::Pos2, Vec2),
    /// What the remote did last (channel, volume, power), shown on the TV.
    osd: Option<(std::time::Instant, String)>,
    /// When the picture last changed channel. Apart from `osd`, as the
    /// volume keys show their number without disturbing the picture.
    flipped: Option<std::time::Instant>,
    /// The stream the player showed last frame, to notice a change.
    last_watch: Option<String>,
    /// The channel picked for the TV: any stream on air, ours and popped-out
    /// ones too. None: whatever we watch, else our own.
    tv: Option<String>,
    /// Where the remote was drawn last (the tests click on it).
    remote_rect: Rect,
    /// How far it was dragged from the bottom right corner in full screen.
    remote_offset: Vec2,
    /// The remote as a window of its own, once it is on the desktop, and
    /// where on the desktop it was left.
    remote_window: Option<zc_platform::tray::WindowId>,
    remote_spot: Option<(i32, i32)>,
    /// When the pointer was last on the remote or by it.
    remote_used: std::time::Instant,
    /// Where the player's keys were drawn (the tests click on them).
    #[cfg(test)]
    player_keys: std::collections::HashMap<&'static str, Rect>,
    /// Where the chat column was drawn (tests check it fits the window).
    chat_rect: Rect,
    /// Ctrl+V was down at the last frame (to see a new press).
    paste_down: bool,
    /// Pasted files and pictures, waiting for Enter.
    pasted: pasted::Pasted,
    /// What the backend was last told about the window being away.
    away_sent: Option<bool>,
    /// A small note that fades out: its text and when it appeared.
    toast: Option<(String, f64)>,
    /// The picture being cropped for the profile.
    crop: Option<crop::Crop>,
    /// Voices we silenced in the mixer, with the volume to give back.
    peer_muted: std::collections::HashMap<[u8; 32], f32>,
    /// Whose controls the mixer shows: a member's id; none means you.
    mixer_pick: Option<String>,
    /// The remote's power: the player shows nothing until it is back on.
    tv_off: bool,
    /// The audio file playing in the player: its name, when we asked for
    /// it, and whether it has been heard playing yet.
    audio: Option<(String, std::time::Instant, bool)>,
    /// Watched streams popped out, each in its own always-on-top window
    /// (in the order they popped out).
    pips: Vec<remote::Pip>,
    /// What was done in the pop-outs and on the floating remote. They draw
    /// by themselves, so the main window hears of it here.
    outside: remote::Outside,
    /// The stream the remote's volume keys work on: the last one clicked.
    focus: Option<String>,
    /// The live call and stream numbers window.
    diagnostics: bool,
    /// The stats panel's numbers, refreshed about twice a second.
    stats_cache: Option<(std::time::Instant, zerocukru::stats::Stats)>,
    /// Empty room left and right of the bars (none in this layout).
    side_pad: f32,
    dialog: Option<Dialog>,
    /// Each watched stream's newest picture, by member id.
    videos: remote::Videos,
    /// Our own streams, as their previews show them, by number.
    preview_tex: std::collections::HashMap<u8, (u64, TextureHandle)>,
    /// Pictures from the chat by file id, and the order they were made in.
    thumbs: std::collections::HashMap<String, Thumb>,
    thumb_order: Vec<String>,
    thumb_tx: std::sync::mpsc::Sender<(String, PreviewResult)>,
    thumb_rx: std::sync::mpsc::Receiver<(String, PreviewResult)>,
    /// The picture shown large over the window (a file id).
    lightbox: Option<String>,
    /// Profile pictures as textures, by member id, with the bytes they
    /// were made from.
    faces: std::collections::HashMap<String, (Arc<Vec<u8>>, TextureHandle)>,
    /// The message being edited: its id and the text so far.
    editing: Option<(String, String, bool)>,
    /// Tell me about new messages while I'm elsewhere.
    notify: bool,
    /// Look for a copied invite as soon as nothing is in the way.
    offer_invite: bool,
    /// Tells the last invite offered from others.
    invite_offered: u32,
    /// A sound for each burst of incoming messages.
    message_sound: bool,
    /// Loudness of the message, join and leave sounds, 1 = 100%.
    cue_volume: f32,
    sound_burst: Burst,
    /// Chat message text size, as a multiple of the normal size.
    pub(super) chat_text: f32,
    /// When each group last made a notification, and how many came since.
    notified: std::collections::HashMap<String, (std::time::Instant, u32)>,
    /// A picture standing in for a watched stream, for screenshots.
    #[cfg(test)]
    test_video: Option<TextureHandle>,
    /// The next frame fails halfway.
    #[cfg(test)]
    fail_next: bool,
    /// The video file in the player (id), to start it over on Stop.
    file_video_id: Option<String>,
    /// The next video opened waits at its first frame.
    video_rewound: bool,
    /// The audio file in the player (id), and whether it was stopped.
    audio_id: Option<String>,
    audio_stopped: bool,
    /// Length of the audio file last played (ms), for the bar once it ends.
    audio_len_ms: u64,
    /// A place the bar was just sent to, shown until the player catches up.
    seek_shown: Option<(u64, std::time::Instant)>,
    /// The time bar is being dragged to this position (ms).
    scrub: Option<u64>,
    file_video: Option<String>,
    file_video_rx: Option<std::sync::mpsc::Receiver<Result<zc_video::Image, String>>>,
    file_video_data: Option<(String, Vec<u8>)>,
    file_video_tex: Option<TextureHandle>,
    file_video_error: Option<String>,
    file_video_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    file_video_paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    file_video_progress: std::sync::Arc<VideoProgress>,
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
    /// The smallest size the window was last told.
    least_size: Vec2,
    /// Said once per run that the app went on running in the tray.
    told_tray: bool,
    /// Windows refused the tray icon; don't keep asking.
    tray_failed: bool,
    /// Microphones and speakers, listed when Settings first opens.
    devices: Option<(Vec<zc_voice::DeviceInfo>, Vec<zc_voice::DeviceInfo>)>,
    /// Ask GitHub for a newer release when the app starts.
    auto_update: bool,
    /// When we last asked GitHub for a new version.
    update_checked: std::time::Instant,
    update: Update,
    /// When the window was last clicked, typed in or moved over.
    last_touch: std::time::Instant,
    /// Closing for real (an update is taking over): skip the tray.
    quit_now: bool,
    /// Go around a VPN, and whether we did when we started.
    around: bool,
    around_was: bool,
    /// Start with Windows, and come back after a crash.
    background: bool,
    /// LAN play during calls.
    lan: bool,
    /// Started for the tray and not tucked away there yet; since when.
    start_hidden: Option<std::time::Instant>,
}

/// Where looking for (and installing) a newer release stands.
pub(super) enum Update {
    Idle,
    Checking(std::sync::mpsc::Receiver<Result<Option<update::Release>, String>>),
    UpToDate,
    Found(update::Release),
    Applying(
        update::Release,
        std::sync::mpsc::Receiver<Result<std::path::PathBuf, String>>,
    ),
    /// Downloaded; goes in when it won't get in the way.
    Ready(update::Release, std::path::PathBuf),
    /// Being swapped in; we quit once the new copy has started.
    Installing(
        update::Release,
        std::sync::mpsc::Receiver<Result<(), String>>,
    ),
    Failed(String),
}

/// How often a running copy looks for a new version.
const UPDATE_EVERY: Duration = Duration::from_secs(30 * 60);
/// An open window restarts for an update once it has been left alone this
/// long: never between two key presses.
const UPDATE_PAUSE: Duration = Duration::from_secs(10);
/// The same with unsent text in it. Not forever: updates aren't optional.
const UPDATE_DRAFT: Duration = Duration::from_secs(10 * 60);
/// Where a window starting in the tray is while eframe insists on showing it.
pub const OFF_SCREEN: [f32; 2] = [-20000.0, -20000.0];
/// How long to ask for a tray icon at sign-in, when the taskbar may not be
/// there yet, before opening the window instead.
const TRAY_PATIENCE: Duration = Duration::from_secs(60);

/// Window choices kept per PC (not per account), in the data folder.
const WINDOW_PREFS: &str = "window.prefs";

/// Whether LAN games are on. Off unless turned on, also for those who update:
/// "lan=on" was written for everyone up to 1.3.3, so it says nothing.
fn lan_wanted(prefs: &str) -> bool {
    prefs.lines().any(|l| l == "langames=on")
}

/// Whether to go around a VPN. Off unless turned on: friends and relays then
/// see the real address the VPN hides.
fn around_vpn(data: &std::path::Path) -> bool {
    std::fs::read_to_string(data.join(WINDOW_PREFS)).is_ok_and(|p| p.contains("around=on"))
}

#[derive(Clone, Copy)]
enum Pick {
    Import,
    Export,
    /// A profile picture.
    Face,
}

/// Turns starting with Windows and coming back after a crash on or off.
/// Only the installed app with its own account starts with Windows: a
/// portable copy may be moved or deleted, and nothing would tidy up after it.
fn set_background(on: bool, data_dir: &std::path::Path) {
    if on {
        zerocukru::guard::start();
    } else {
        zerocukru::guard::stop();
    }
    if update::installed()
        && data_dir == zerocukru::default_data_dir()
        && let Ok(exe) = std::env::current_exe()
    {
        let command = format!("\"{}\" --tray", exe.display());
        let _ = zc_platform::autostart::set("ZeroCukru", on.then_some(command.as_str()));
    }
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
        fix_shortcut_icons_once(&data_dir);
        // On unless turned off, like most voice apps.
        let prefs = std::fs::read_to_string(data_dir.join(WINDOW_PREFS)).unwrap_or_default();
        let close_to_tray = !prefs.contains("tray=off");
        let notify = !prefs.contains("notify=off");
        let background = !prefs.contains("background=off");
        let lan = lan_wanted(&prefs);
        let around = prefs.contains("around=on");
        let invite_offered = prefs
            .lines()
            .find_map(|l| l.strip_prefix("invite=")?.parse().ok())
            .unwrap_or_default();
        let start_hidden = args.tray.then(std::time::Instant::now);
        if background && !cfg!(test) {
            set_background(true, &data_dir);
        }
        let message_sound = !prefs.contains("msound=off");
        let cue_volume = prefs
            .lines()
            .find_map(|l| l.strip_prefix("cuevol="))
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map_or(1.0, |v| v.clamp(0.0, CUE_VOLUME_MAX));
        let chat_text = prefs
            .lines()
            .find_map(|l| l.strip_prefix("chattext="))
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map_or(1.0, |v| v.clamp(CHAT_TEXT_MIN, CHAT_TEXT_MAX));
        let (thumb_tx, thumb_rx) = std::sync::mpsc::channel();
        // Updates are not optional: they keep everyone on the newest
        // features (1.1.0 and later still talk). Tests never reach out to GitHub.
        let auto_update = true;
        let update = if !cfg!(test) {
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
            groups_open: false,
            bounce: (egui::Pos2::ZERO, Vec2::ZERO),
            osd: None,
            flipped: None,
            last_watch: None,
            tv: None,
            remote_rect: Rect::NOTHING,
            remote_offset: Vec2::ZERO,
            remote_window: None,
            remote_spot: None,
            remote_used: std::time::Instant::now(),
            #[cfg(test)]
            player_keys: Default::default(),
            chat_rect: Rect::NOTHING,
            paste_down: false,
            pasted: Default::default(),
            away_sent: None,
            toast: None,
            crop: None,
            peer_muted: Default::default(),
            mixer_pick: None,
            // The TV starts in standby; the remote's ON key tunes the first stream.
            tv_off: true,
            audio: None,
            pips: Vec::new(),
            outside: Default::default(),
            focus: None,
            diagnostics: false,
            stats_cache: None,
            side_pad: 0.0,
            dialog: None,
            videos: Default::default(),
            preview_tex: Default::default(),
            thumbs: Default::default(),
            thumb_order: Vec::new(),
            thumb_tx,
            thumb_rx,
            lightbox: None,
            faces: Default::default(),
            editing: None,
            notify,
            message_sound,
            cue_volume,
            sound_burst: Burst::default(),
            chat_text,
            notified: Default::default(),
            #[cfg(test)]
            test_video: None,
            #[cfg(test)]
            fail_next: false,
            file_video_id: None,
            video_rewound: false,
            audio_id: None,
            audio_stopped: false,
            audio_len_ms: 0,
            seek_shown: None,
            scrub: None,
            file_video: None,
            file_video_rx: None,
            file_video_data: None,
            file_video_tex: None,
            file_video_error: None,
            file_video_stop: None,
            file_video_paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            file_video_progress: Default::default(),
            fullscreen: false,
            asked_name: false,
            found: Vec::new(),
            finding,
            picking: None,
            data_dir,
            close_to_tray,
            tray: None,
            app_window: None,
            least_size: MIN_SIZE.into(),
            told_tray: false,
            tray_failed: false,
            devices: None,
            auto_update,
            update_checked: std::time::Instant::now(),
            update,
            last_touch: std::time::Instant::now(),
            quit_now: false,
            around,
            around_was: around,
            background,
            lan,
            offer_invite: false,
            invite_offered,
            start_hidden,
        }
    }

    /// Offers to join with an invite copied elsewhere, when the window comes
    /// to the front: once for each invite, and never our own.
    fn offer_copied_invite(&mut self) {
        // Not before we know who we are, nor over something else.
        if !self.offer_invite || self.snapshot.my_id.is_empty() || self.dialog.is_some() {
            return;
        }
        self.offer_invite = false;
        if cfg!(test) {
            return;
        }
        if let Some(text) = zc_platform::clipboard::text() {
            self.offer_invite_in(&text);
        }
    }

    fn offer_invite_in(&mut self, text: &str) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let Some(ticket) = zerocukru::app::offered_invite(text, &self.snapshot.my_id) else {
            return;
        };
        let mut h = DefaultHasher::new();
        ticket.hash(&mut h);
        // Half a hash is enough to know it again, not to tell what it was.
        let mark = h.finish() as u32;
        if self.snapshot.codes.contains(&ticket) || self.invite_offered == mark {
            return;
        }
        self.invite_offered = mark;
        self.save_window_prefs();
        self.dialog = Some(Dialog::Join {
            ticket,
            copied: true,
        });
    }

    /// Quits and opens again.
    pub(super) fn restart(&mut self, ctx: &egui::Context) {
        if self.quit_now {
            return;
        }
        // In tests the "app" is the test runner: starting it again would
        // rerun the test, which clicks Refresh again, without end.
        let started = if cfg!(test) {
            Ok(())
        } else {
            update::relaunch(None, false)
        };
        match started {
            Ok(()) => {
                self.quit_now = true;
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
            Err(e) => self.note(e, true),
        }
    }

    pub(super) fn save_window_prefs(&self) {
        let on_off = |b: bool| if b { "on" } else { "off" };
        let _ = std::fs::write(
            self.data_dir.join(WINDOW_PREFS),
            format!(
                "tray={}\nupdates={}\nnotify={}\nmsound={}\nchattext={:.2}\nbackground={}\ncuevol={:.2}\nlangames={}\ninvite={}\naround={}\n",
                on_off(self.close_to_tray),
                on_off(self.auto_update),
                on_off(self.notify),
                on_off(self.message_sound),
                self.chat_text,
                on_off(self.background),
                self.cue_volume,
                on_off(self.lan),
                self.invite_offered,
                on_off(self.around),
            ),
        );
    }

    pub(super) fn check_updates_now(&mut self, ctx: &egui::Context) {
        self.update_checked = std::time::Instant::now();
        self.update = Update::Checking(check_for_update(ctx));
    }

    pub(super) fn apply_update(&mut self, ctx: &egui::Context, r: update::Release) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let job = r.clone();
        let _ = std::thread::Builder::new()
            .name("zc-update".into())
            .spawn(move || {
                let _ = tx.send(update::fetch(&job));
                ctx.request_repaint();
            });
        self.update = Update::Applying(r, rx);
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        if cfg!(test) {
            return;
        }
        if ctx.input(|i| i.viewport().focused == Some(true) && !i.events.is_empty()) {
            self.last_touch = std::time::Instant::now();
        }
        // A found update downloads and goes in by itself, but never cuts
        // anyone off mid-call or mid-stream.
        let busy = self.snapshot.in_call
            || !self.snapshot.sharing.is_empty()
            || self.snapshot.watching.is_some();
        match &self.update {
            Update::Found(r) if !busy => self.apply_update(ctx, r.clone()),
            Update::Ready(r, fresh) => {
                let hidden = self.out_of_sight(ctx);
                let left = self.last_touch.elapsed();
                let paused = left >= UPDATE_PAUSE && !self.unsent() || left >= UPDATE_DRAFT;
                if !busy && (hidden || paused) {
                    // Windows may take its time checking a brand-new exe
                    // before it starts, so not on the window's thread.
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (fresh, again) = (fresh.clone(), ctx.clone());
                    let _ =
                        std::thread::Builder::new()
                            .name("zc-install".into())
                            .spawn(move || {
                                let _ = tx.send(update::install(&fresh, hidden));
                                again.request_repaint();
                            });
                    self.update = Update::Installing(r.clone(), rx);
                }
            }
            _ => {}
        }
        if matches!(self.update, Update::Found(_) | Update::Ready(..)) {
            ctx.request_repaint_after(Duration::from_secs(5));
        }
        if matches!(
            self.update,
            Update::Idle | Update::UpToDate | Update::Failed(_)
        ) && self.update_checked.elapsed() >= UPDATE_EVERY
        {
            self.check_updates_now(ctx);
        }
        if matches!(
            self.update,
            Update::UpToDate | Update::Failed(_) | Update::Idle
        ) {
            ctx.request_repaint_after(UPDATE_EVERY);
        }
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
            Update::Installing(r, rx) => match rx.try_recv() {
                Ok(Ok(())) => {
                    self.quit_now = true;
                    self.update = Update::Idle;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Ok(Err(e)) => {
                    self.note(format!("Update to {} failed: {e}", r.version), true);
                    self.update = Update::Failed(e);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update = Update::Idle,
                Err(_) => {}
            },
            Update::Applying(r, rx) => match rx.try_recv() {
                Ok(Ok(fresh)) => {
                    self.update = Update::Ready(r.clone(), fresh);
                    ctx.request_repaint();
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

    /// Text that a restart would lose.
    fn unsent(&self) -> bool {
        !self.input.trim().is_empty() || self.editing.is_some() || !self.pasted.is_empty()
    }

    /// In the tray or minimised.
    fn out_of_sight(&self, ctx: &egui::Context) -> bool {
        ctx.input(|i| i.viewport().minimized == Some(true))
            || self
                .app_window
                .is_some_and(|w| !zc_platform::tray::shown(w))
    }

    pub(super) fn set_background(&mut self, on: bool) {
        self.background = on;
        if !cfg!(test) {
            set_background(on, &self.data_dir);
        }
        self.save_window_prefs();
    }

    pub(super) fn set_lan(&mut self, on: bool) {
        self.lan = on;
        self.apply_lan();
        self.save_window_prefs();
    }

    /// Tests leave the PC's network alone.
    fn apply_lan(&self) {
        if let Some(m) = self.media.as_ref().filter(|_| !cfg!(test)) {
            m.lan
                .allow(self.lan.then(|| self.data_dir.join("lan-asked")));
        }
    }

    /// Under the microphone meter: our address on the LAN, for games that
    /// ask for one, or what is missing.
    fn lan_line(&self, ui: &mut egui::Ui, lan: &zerocukru::lan::View) {
        use zerocukru::lan::State;
        let text = |t: &str| RichText::new(t).small().color(theme::MUTED);
        let line = match (&lan.state, lan.me) {
            (State::On, Some(ip)) => {
                let tip = if lan.friends.is_empty() {
                    "Nobody else in this call is on the LAN yet.".to_string()
                } else {
                    format!(
                        "{} in this call can play LAN games with you. Click to copy your address.",
                        match lan.friends.len() {
                            1 => "1 friend".to_string(),
                            n => format!("{n} friends"),
                        }
                    )
                };
                let line = ui
                    .add(egui::Label::new(text(&format!("LAN {ip}"))).sense(Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tip);
                if line.clicked() {
                    ui.ctx().copy_text(ip.to_string());
                }
                return;
            }
            (State::NeedsSetup, _) => {
                let line = ui
                    .add(
                        egui::Label::new(text("Set up LAN play").underline()).sense(Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(
                        "Lets you play LAN games with the people in this call. \
                         Windows asks for permission once.",
                    );
                if line.clicked()
                    && let Some(m) = &self.media
                {
                    m.lan.set_up_now();
                }
                return;
            }
            (State::SettingUp, _) => "Setting up LAN play…",
            (State::Starting, _) => "Starting LAN play…",
            (State::Failed(why), _) => {
                ui.label(text("LAN play isn't working")).on_hover_text(why);
                return;
            }
            _ => return,
        };
        ui.label(text(line));
    }

    fn set_close_to_tray(&mut self, on: bool) {
        self.close_to_tray = on;
        if !on && !self.notify {
            self.tray = None;
        }
        self.save_window_prefs();
    }

    pub(super) fn set_notify(&mut self, on: bool) {
        self.notify = on;
        if !on && !self.close_to_tray {
            self.tray = None;
        }
        self.save_window_prefs();
    }

    /// A new message in a chat: a note by the tray icon when the window is
    /// out of focus or the message is in a chat that isn't open. Bursts
    /// of messages in one group make one note.
    fn notify_chat(&mut self, ctx: &egui::Context, n: zerocukru::app::ChatNotice) {
        // The sound plays focused or not, once for a burst.
        if self.message_sound
            && self.sound_burst.hit(std::time::Instant::now())
            && let Some(m) = &self.media
        {
            m.message_chime();
        }
        // The viewport's own: the rest of the input stands still while the
        // window is minimised.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(i.focused));
        if !self.notify || (focused && n.in_view) {
            return;
        }
        let entry = self
            .notified
            .entry(n.group.clone())
            .or_insert((std::time::Instant::now() - NOTIFY_EVERY * 2, 0));
        if entry.0.elapsed() < NOTIFY_EVERY {
            entry.1 += 1;
            return;
        }
        let more = std::mem::take(&mut entry.1);
        entry.0 = std::time::Instant::now();
        let what = if !n.is_file {
            shorten(&n.preview, 120)
        } else if is_previewable_image(&n.preview) {
            "sent a picture".to_string()
        } else {
            "sent a file".to_string()
        };
        let mut text = if n.is_file {
            format!("{} {what}", n.author)
        } else {
            format!("{}: {what}", n.author)
        };
        if more > 0 {
            text.push_str(&format!(" (+{more} more)"));
        }
        let title = format!("ZeroCukru \u{2014} #{} / {}", n.channel, n.group);
        // Where a click on it goes: the group, then the channel.
        let target = format!("{} {}", n.group_no, n.channel_no);
        if let Some(t) = &self.tray {
            t.notify_for(&title, &text, Some(&target));
        }
    }

    /// Finds our window, keeps the tray icon in step with the setting, and
    /// turns closing into hiding when it is on.
    fn manage_window(&mut self, ctx: &egui::Context) {
        use zc_platform::tray;
        if self.app_window.is_none() {
            self.app_window = tray::own_window("ZeroCukru");
            if let Some(w) = self.app_window {
                // The taskbar gets the exe's own icon at its own sizes.
                tray::set_window_icons(w);
                // One that starts in the tray gets this when it is there.
                if self.start_hidden.is_none() {
                    tray::fit(w);
                    // The copy before us passed on the right to do this.
                    if update::restarted() && !cfg!(test) {
                        tray::show(w);
                    }
                }
            }
        }
        let Some(window) = self.app_window else {
            return;
        };
        if let Some(since) = self.start_hidden {
            self.tuck_away(ctx, window, since);
        } else if (self.close_to_tray || self.notify) && self.tray.is_none() && !self.tray_failed {
            // Tried once; failing leaves closing as quit.
            match tray::Tray::new(window, "ZeroCukru") {
                Ok(t) => self.tray = Some(t),
                Err(_) => {
                    self.tray_failed = true;
                    self.close_to_tray = false;
                }
            }
        }
        // Asked again each time, as it may be moved to another screen.
        let shaped = ctx.input(|i| {
            let v = i.viewport();
            [v.maximized, v.minimized, v.fullscreen].contains(&Some(true))
        });
        // Setting it would end a maximized window's being so.
        if !shaped && let Some((w, h)) = tray::room(window) {
            let least = smallest(Vec2::new(w as f32, h as f32) / ctx.pixels_per_point());
            if self.least_size != least {
                self.least_size = least;
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(least));
            }
        }
        // A click on a note opens the chat it was about.
        if let Some(Some(target)) = self.tray.as_ref().and_then(|t| t.take_click())
            && let Some((g, c)) = target.split_once(' ')
        {
            self.command(format!("/use {g}"));
            self.command(format!("/channel {c}"));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        let stay = self.close_to_tray && !self.quit_now && matches!(self.screen, Screen::Main);
        let Some(t) = self.tray.as_ref().filter(|t| stay && !t.quitting()) else {
            // Closing on purpose, whatever happens on the way out.
            zerocukru::guard::stop();
            return;
        };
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

    /// Started for the tray: once eframe has shown the window (off screen),
    /// takes it away and puts it where it opens later.
    fn tuck_away(
        &mut self,
        ctx: &egui::Context,
        window: zc_platform::tray::WindowId,
        since: std::time::Instant,
    ) {
        use zc_platform::tray;
        ctx.request_repaint_after(Duration::from_millis(500));
        if self.tray.is_none() {
            match tray::Tray::new(window, "ZeroCukru") {
                Ok(t) => self.tray = Some(t),
                Err(_) if since.elapsed() < TRAY_PATIENCE => {}
                Err(_) => {
                    // Without an icon a hidden window could never be opened.
                    self.start_hidden = None;
                    self.tray_failed = true;
                    self.close_to_tray = false;
                    tray::centre(window);
                    tray::fit(window);
                    tray::show(window);
                    return;
                }
            }
        }
        if !tray::shown(window) {
            ctx.request_repaint();
            return;
        }
        let Some(t) = &self.tray else { return };
        tray::hide(window);
        tray::centre(window);
        tray::fit(window);
        self.start_hidden = None;
        // Being in the tray is no news to someone who started it there.
        self.told_tray = true;
        if zerocukru::guard::after_crash() {
            t.notify(
                "ZeroCukru is back",
                "It closed because of an error and started again. Click here to open it.",
            );
        } else if !self.auto_open {
            t.notify("ZeroCukru is signed out", "Click here to sign in.");
        }
    }

    fn command(&mut self, line: impl Into<String>) {
        let line = line.into();
        #[cfg(test)]
        {
            self.last_command = Some(line.clone());
        }
        // Asking to watch something turns the TV on.
        if line.starts_with("/watch ") {
            self.tv_off = false;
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
        self.videos
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.pips.clear();
        self.tv = None;
        self.preview_tex.clear();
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
                    Pick::Face => zc_platform::dialog::open_file(
                        "Your picture",
                        &[
                            ("Pictures", "*.png;*.jpg;*.jpeg;*.bmp;*.tif;*.tiff"),
                            ("All files", "*.*"),
                        ],
                    ),
                };
                if let Some(p) = path {
                    let _ = tx.send(p);
                }
                ctx.request_repaint();
            });
        self.picking = Some((what, rx));
    }

    fn poll_pickers(&mut self, ctx: &egui::Context) {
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
                        Pick::Face => match std::fs::read(&p) {
                            Ok(bytes) => match crop::Crop::open(ctx, &bytes) {
                                Ok(c) => self.crop = Some(c),
                                Err(e) => self.note(e, true),
                            },
                            Err(e) => self.note(format!("Couldn't read that picture: {e}"), true),
                        },
                    }
                    self.picking = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.picking = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn poll_backend(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.backend.rx.try_recv() {
            match msg {
                ToUi::Opened(media) => {
                    self.screen = Screen::Main;
                    media.set_cue_volume(self.cue_volume);
                    self.media = Some(media);
                    self.apply_lan();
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
                ToUi::ImagePreview { id, data } => match data {
                    Ok(data) => self.decode_thumb(ctx, id, data),
                    Err(_) => {
                        self.thumbs.insert(id, Thumb::Failed);
                    }
                },
                ToUi::Chat(n) => self.notify_chat(ctx, n),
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
                ToUi::Ticket { code, ticket } => {
                    // Copied for you; the dialog still shows it.
                    ctx.copy_text(match &code {
                        Some(c) => invite_message(c),
                        None => ticket.clone(),
                    });
                    self.toast_now(ctx, "Invite copied");
                    self.dialog = Some(Dialog::Ticket { code, ticket });
                }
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
        egui::Panel::top("lock-title")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin::symmetric(10, 4)))
            .show(ui, |ui| {
                title_drag(ui, ui.max_rect().expand2(egui::vec2(10.0, 4.0)));
                ui.horizontal(|ui| {
                    theme::logo(ui, 22.0);
                    theme::masthead_title(ui, 14.0, true);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        window_buttons(ui);
                    });
                });
            });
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
                    // The empty parts of the bar are the window's title bar:
                    // drag to move, double-click to maximise. Widgets added
                    // after this sit on top and keep their clicks.
                    title_drag(ui, ui.max_rect().expand2(egui::vec2(16.0, 7.0)));
                    ui.horizontal(|ui| {
                        // Too narrow for everything: the masthead title goes,
                        // then the words on the buttons, then your name's text
                        // (each button keeps its hover text). Widths are
                        // measured, so the right-hand group never slides over
                        // the left-hand one.
                        let (compact, show_title, name_full) = self.toolbar_fit(ui);
                        let label = |glyph: char, word: &str| {
                            if compact {
                                theme::icon_or(glyph, word)
                            } else {
                                theme::with_icon(glyph, word)
                            }
                        };
                        ui.add_space(self.side_pad);
                        theme::logo(ui, 35.0);
                        if show_title {
                            theme::masthead_title(ui, 20.0, true);
                        }
                        ui.add_space(if compact { 8.0 } else { 18.0 });
                        if theme::key(ui, label(icon::ADD, "New group"))
                            .on_hover_text("Start a group for your friends")
                            .clicked()
                        {
                            self.dialog = Some(Dialog::NewGroup {
                                name: String::new(),
                            });
                        }
                        if theme::key(ui, label(icon::LINK, "Join"))
                            .on_hover_text("Join a group with a code a friend sent you")
                            .clicked()
                        {
                            self.dialog = Some(Dialog::Join {
                                copied: false,
                                ticket: String::new(),
                            });
                        }
                        let in_group = self.snapshot.current.is_some();
                        ui.add_space(if compact { 6.0 } else { 14.0 });
                        let live = self.snapshot.sharing.len();
                        let room = zerocukru::media::MAX_SHARES - live;
                        let in_call = in_group && self.snapshot.in_call;
                        if theme::primary(
                            ui,
                            in_call && room > 0,
                            label(icon::SCREEN, SHARE),
                            0.0,
                        )
                        .on_hover_text("Stream a window, a screen or a camera to the call")
                        .on_disabled_hover_text(if in_call {
                            "You are streaming 3 things already"
                        } else {
                            "Join the voice call to share"
                        })
                        .clicked()
                        {
                            self.dialog = Some(share_dialog());
                        }
                        if live > 0 {
                            let button = theme::stop_button(ui, live_label(live));
                            if let [only] = &self.snapshot.sharing[..] {
                                // Nothing to choose between: it just stops.
                                let what = only.name.as_deref().unwrap_or("your stream");
                                if button
                                    .on_hover_text(format!("Stop sharing {what}"))
                                    .clicked()
                                {
                                    self.command("/unshare");
                                }
                            } else {
                                self.live_menu(&button.on_hover_text("What you stream now"));
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(self.side_pad);
                            window_buttons(ui);
                            ui.add_space(6.0);
                            self.update_status(ui);
                            let on = self.tab == Tab::Settings;
                            let square = 24.0;
                            if ui
                                .add(
                                    egui::Button::selectable(
                                        on,
                                        egui::RichText::new(theme::icon_or(
                                            icon::SETTINGS,
                                            "Settings",
                                        ))
                                        .size(12.0),
                                    )
                                    .min_size(Vec2::new(square, square)),
                                )
                                .on_hover_text("Settings")
                                .clicked()
                            {
                                self.tab = if on { Tab::Chat } else { Tab::Settings };
                            }
                            if theme::key(ui, label(icon::REFRESH, "Refresh"))
                                .on_hover_text("Restart ZeroCukru")
                                .clicked()
                            {
                                self.restart(ui.ctx());
                            }
                            let me = if name_full {
                                theme::with_icon(icon::CONTACT, &self.snapshot.me)
                            } else {
                                theme::icon_or(icon::CONTACT, &self.snapshot.me)
                            };
                            let mine = ui.menu_button(me, |ui| {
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
                                    .button(theme::with_icon(icon::CONTACT, "Change picture…"))
                                    .on_hover_text("Pick a picture others see next to your name")
                                    .clicked()
                                {
                                    let ctx = ui.ctx().clone();
                                    self.pick(&ctx, Pick::Face);
                                    ui.close();
                                }
                                if self
                                    .snapshot
                                    .pictures
                                    .iter()
                                    .any(|(id, _)| *id == self.snapshot.my_id)
                                    && ui
                                        .button(theme::with_icon(icon::DELETE, "Remove picture"))
                                        .clicked()
                                {
                                    self.command("/picture remove");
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
                            theme::bevel(ui.painter(), mine.rect, false);
                        });
                    });
                });
            });
    }

    /// Which toolbar form fits the row: (icons only, masthead title shown,
    /// name with its text). Widths of both groups are measured, and the
    /// first form whose left and right groups fit side by side wins.
    fn toolbar_fit(&self, ui: &egui::Ui) -> (bool, bool, bool) {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let pad = 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x;
        let btn = |text: String| {
            let g = ui
                .painter()
                .layout_no_wrap(text, font.clone(), Color32::WHITE);
            g.size().x + pad
        };
        let avail = ui.available_width() - 2.0 * self.side_pad;
        let live = self.snapshot.sharing.len();
        let update = match &self.update {
            Update::Found(r) | Update::Ready(r, _) => btn(theme::with_icon(
                icon::DOWNLOAD,
                &format!("Update to {}", r.version),
            )),
            Update::Applying(..) | Update::Installing(..) => 150.0,
            _ => 0.0,
        };
        let window = 3.0 * (38.0 + ui.spacing().item_spacing.x) + 6.0;
        // (icons only, title, name text) from the roomiest form down. The
        // masthead goes last: icons and a short name give way first.
        for (compact, title, name) in [
            (false, true, true),
            (true, true, true),
            (true, true, false),
            (true, false, true),
            (true, false, false),
        ] {
            let l = |glyph: char, word: &str| {
                if compact {
                    theme::icon_or(glyph, word)
                } else {
                    theme::with_icon(glyph, word)
                }
            };
            let left = 34.0
                + if title { TOOLBAR_TITLE_ROOM } else { 0.0 }
                + if compact { 8.0 } else { 18.0 }
                + btn(l(icon::ADD, "New group"))
                + btn(l(icon::LINK, "Join"))
                + if compact { 6.0 } else { 14.0 }
                + btn(l(icon::SCREEN, SHARE))
                + if live > 0 { btn(live_label(live)) } else { 0.0 };
            let me = if name {
                theme::with_icon(icon::CONTACT, &self.snapshot.me)
            } else {
                theme::icon_or(icon::CONTACT, &self.snapshot.me)
            };
            let right = window
                + update
                + (btn(theme::icon_or(icon::SETTINGS, "Settings"))
                    .max(ui.spacing().interact_size.y + ui.spacing().item_spacing.x))
                + btn(l(icon::REFRESH, "Refresh"))
                + btn(me);
            if left + right + TOOLBAR_SLACK <= avail {
                return (compact, title, name);
            }
        }
        (true, false, false)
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
                            theme::badge(
                                ui,
                                "ZEROCUKRU",
                                concat!("v", env!("CARGO_PKG_VERSION")),
                                theme::TALKING,
                            )
                            .on_hover_text("The version you are running");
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

    /// Text channels, Discord style: click to open. Admins add one with +,
    /// and rename or delete one by right-clicking it.
    fn channels_section(&mut self, ui: &mut egui::Ui) {
        let admin = self.snapshot.admin;
        ui.horizontal(|ui| {
            theme::section(ui, "channels");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if admin
                    && ui
                        .small_button(theme::icon_or(icon::ADD, "+"))
                        .on_hover_text("New channel")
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
                .with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                    ui.add(
                        egui::Button::selectable(c.current, format!("# {}", c.name))
                            .frame_when_inactive(false)
                            .min_size(Vec2::new(0.0, 26.0)),
                    )
                })
                .inner
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.clicked() && !c.current {
                open = Some(c.number);
            }
            if !admin {
                continue;
            }
            r.context_menu(|ui| {
                if ui.button(theme::with_icon(icon::EDIT, "Rename…")).clicked() {
                    rename = Some((c.number, c.name.clone()));
                    ui.close();
                }
                if many
                    && ui
                        .button(
                            RichText::new(theme::with_icon(icon::DELETE, "Delete channel…"))
                                .color(theme::ERROR),
                        )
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
                text: format!("Delete #{name} and its messages for everyone?"),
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
        let picked = self.mixer_target().map(|m| m.id);
        let lan = self.media.as_ref().map(|m| m.lan.view());
        let lan = lan.unwrap_or_default();
        for m in &in_voice {
            let slot = ui.painter().add(egui::Shape::Noop);
            let row = ui.horizontal(|ui| {
                let level = if !m.me {
                    levels.get(&m.key).copied().unwrap_or(0.0)
                } else if self.snapshot.in_call && !muted {
                    self.media.as_ref().map_or(0.0, |x| x.talk_level())
                } else {
                    0.0
                };
                // ZC_SHOT_TALK: everyone talks, each louder than the last.
                #[cfg(test)]
                let level = match std::env::var("ZC_SHOT_TALK") {
                    Ok(_) if m.me => 0.015,
                    Ok(_) if m.name == "Cago" => 0.05,
                    Ok(_) => 0.15,
                    Err(_) => level,
                };
                let id = egui::Id::unique(("talk-ring", &m.id));
                let now = ui.input(|i| i.time);
                let (was, at) = ui.data(|d| d.get_temp(id)).unwrap_or((0.0f32, now));
                let ring = theme::talk_ring(was, level, (now - at) as f32);
                ui.data_mut(|d| d.insert_temp(id, (ring, now)));
                let talking = ring > 0.0;
                if talking {
                    // Fluid while someone talks; the call's own pace is
                    // enough to notice that they begin.
                    ui.ctx().request_repaint_after(Duration::from_millis(33));
                }
                theme::avatar_of(ui, &m.name, Some(&m.id), 24.0, ring);
                let name = RichText::new(&m.name);
                let name = if talking {
                    name.color(theme::TALKING)
                } else {
                    name
                };
                // What follows the name keeps its room: a long name would
                // push it past the column, over the mixer.
                let after = match (m.me, muted) {
                    (true, true) => 58.0,
                    (true, false) => 34.0,
                    _ => 24.0,
                };
                let room = (ui.available_width() - after).max(20.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(egui::Label::new(name).truncate());
                });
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
                    if let Some(ip) = lan.friends.get(&m.key) {
                        tip.push_str(&format!("\nLAN {ip}"));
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
            // Click a person to open their controls in the mixer.
            let rect = row.response.rect.expand2(egui::vec2(4.0, 1.0));
            let resp = ui
                .interact(
                    rect,
                    ui.scope_id().with(("voice-row", &m.id)),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Show their controls in the mixer");
            let selected = picked.as_deref() == Some(m.id.as_str());
            if selected || resp.hovered() {
                ui.painter().set(
                    slot,
                    egui::Shape::rect_filled(
                        rect,
                        4.0,
                        if selected {
                            theme::ACCENT_DEEP.gamma_multiply(0.55)
                        } else {
                            Color32::from_white_alpha(10)
                        },
                    ),
                );
            }
            if resp.clicked() {
                self.mixer_pick = Some(m.id.clone());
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
        if self.media.is_none() {
            return;
        }
        let width = ui.available_width();
        theme::meter(ui, (mic * 6.0).min(1.0), width).on_hover_text("Your microphone");
        self.lan_line(ui, &lan);
        ui.add_space(4.0);
        if theme::stop_button(ui, theme::with_icon(icon::HANG_UP, "Leave"))
            .on_hover_text("Leave voice")
            .clicked()
        {
            self.command("/voice off");
        }
        // Echo removal is on by default; the note shows only while it is.
        if self.media.as_ref().is_some_and(|m| m.effects().echo) {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Echo removal is on")
                    .small()
                    .color(theme::MUTED),
            );
        }
    }

    /// Centres the groups, chat and members columns as one block on a wide
    /// window: the chat keeps the width theater mode gives it, the side
    /// columns their own, and what is left is split into empty margins.
    /// As the window narrows the margins shrink first, then vanish.
    /// Everything of the main window but its floating windows. Returns the
    /// stage's rect (the layout tests check it).
    fn main_layout(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        self.toolbar(ui);
        self.status_bar(ui);
        let avail = ui.available_size();
        let content = avail.x.min(CONTENT_MAX);
        let chat = (content * CHAT_SHARE).clamp(CHAT_MIN, CHAT_MAX);
        // In a short window the player is narrower, and so are the columns
        // over it. What that frees goes outside, not between them and the
        // chat.
        let room = (content - 12.0 - chat).max(360.0);
        let inside = Vec2::new(room - STAGE_X, avail.y - STAGE_Y);
        let stage_w = stage_rows(Rect::from_min_size(egui::Pos2::ZERO, inside))
            .0
            .width()
            .ceil()
            + STAGE_X;
        let gutter = ((avail.x - chat - stage_w - 12.0) / 2.0).max(0.0).floor();
        // The chat gets a right margin like the stage's left one, however
        // narrow the window.
        let right_pad = gutter.max(12.0);
        let empty = |ui: &mut egui::Ui, id: &'static str, right: bool, size: f32| {
            let panel = if right {
                egui::Panel::right(id)
            } else {
                egui::Panel::left(id)
            };
            panel
                .show_separator_line(false)
                .resizable(false)
                .exact_size(size)
                .frame(Frame::NONE)
                .show(ui, |_| {});
        };
        if gutter > 0.0 {
            empty(ui, "gutter-left", false, gutter);
        }
        let stage = self.stage(ui, stage_w);
        empty(ui, "gutter-right", true, right_pad);
        self.composer(ui);
        self.central(ui);
        self.settings_overlay(ui.ctx());
        stage
    }

    /// Settings slide in from the right over the whole window, on a dimmed
    /// backdrop. Esc, the close button or a click outside closes them.
    fn settings_overlay(&mut self, ctx: &egui::Context) {
        let open = self.tab == Tab::Settings;
        let slide = ctx.animate_bool_with_time(egui::Id::unique("settings-slide"), open, 0.22);
        if slide <= 0.0 {
            return;
        }
        let screen = ctx.content_rect();
        let width = 460.0f32.min(screen.width());
        let backdrop = egui::Area::new(egui::Id::unique("settings-backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    0.0,
                    Color32::from_black_alpha((170.0 * slide) as u8),
                );
                resp
            });
        let mut close = open && backdrop.inner.clicked();
        let x = screen.right() - width * slide;
        let panel = egui::Area::new(egui::Id::unique("settings-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(x, screen.top()))
            .show(ctx, |ui| {
                theme::pin().show(ui, |ui| {
                    ui.set_min_size(Vec2::new(width - 26.0, screen.height() - 26.0));
                    ui.set_max_size(Vec2::new(width - 26.0, screen.height() - 26.0));
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Settings")
                                .family(theme::serif())
                                .size(20.0)
                                .color(theme::HEADING),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .button(theme::icon_or(icon::CLOSE, "Close"))
                                .on_hover_text("Close settings (Esc)")
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ScrollArea::vertical()
                        .id_salt("settings")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.settings_page(ui));
                });
            });
        // Above other foreground layers; but
        // not while a menu of the page is open, or it would open under it.
        if !egui::Popup::is_any_open(ctx) {
            ctx.move_to_top(backdrop.response.layer_id);
            ctx.move_to_top(panel.response.layer_id);
        }
        if open && !self.fullscreen && ctx.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        if close {
            self.tab = Tab::Chat;
        }
    }

    /// The left of the window: members, channels and voice, the art (with
    /// the call's mixer on it), and under them the stream player.
    /// Settings slide in over the top half.
    fn stage(&mut self, ui: &mut egui::Ui, width: f32) -> egui::Rect {
        egui::Panel::left("stage")
            .show_separator_line(false)
            .resizable(false)
            .exact_size(width)
            .frame(Frame::new().inner_margin(Margin {
                left: 12,
                right: 6,
                top: 12,
                bottom: 8,
            }))
            .show(ui, |ui| {
                let full = ui.available_rect_before_wrap();
                let (top, bottom) = stage_rows(full);
                // Members keep the width they have always had on this stage.
                let old_col = (top.width() - (top.width() * 0.3).max(120.0) - 20.0) / 2.0;
                let mut cols = ui.new_child(egui::UiBuilder::new().max_rect(top));
                self.stage_columns(&mut cols, top, old_col * 0.78);
                let mut p = ui.new_child(egui::UiBuilder::new().max_rect(bottom));
                self.player(&mut p, bottom);
                ui.allocate_rect(full, Sense::hover());
            })
            .response
            .rect
    }

    /// Members, channels and voice, art: three columns side by side.
    fn stage_columns(&mut self, ui: &mut egui::Ui, rect: Rect, members_w: f32) {
        let gap = 10.0;
        // The mixer is slim and the channels give up the most room; the
        // three share one height and exactly the width of `rect`.
        let art_w = (rect.width() * 0.25).max(120.0);
        let members_w = members_w.min(rect.width() - art_w - 2.0 * gap - 140.0);
        // The mixer gets back half of the 42% the middle panel once gave up;
        // members only a little of it, so channels keep the rest.
        let middle = rect.width() - members_w - art_w - 2.0 * gap;
        let freed = middle * 0.42;
        let (members_w, art_w) = (members_w + freed * 0.15, art_w + freed / 2.0);
        let members = Rect::from_min_size(rect.min, Vec2::new(members_w, rect.height()));
        let chans = Rect::from_min_max(
            egui::pos2(members.right() + gap, rect.top()),
            egui::pos2(rect.right() - art_w - gap, rect.bottom()),
        );
        let art = Rect::from_min_max(egui::pos2(chans.right() + gap, rect.top()), rect.max);
        self.art_column(ui, art);
        if self.snapshot.current.is_none() {
            return;
        }
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(chans));
        // Whatever is in it, never over the mixer; only the shadow is.
        c.set_clip_rect(chans.expand(8.0).intersect(ui.clip_rect()));
        theme::fizzy_pin(&mut c, |ui| {
            ui.set_min_size(chans.size() - Vec2::splat(26.0));
            ScrollArea::vertical()
                .id_salt("channels")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.channels_section(ui);
                    ui.add_space(10.0);
                    self.voice_section(ui);
                });
        });
        let mut m = ui.new_child(egui::UiBuilder::new().max_rect(members));
        theme::fizzy_pin(&mut m, |ui| {
            ui.set_min_size(members.size() - Vec2::splat(26.0));
            let list_h = ui.available_height() - 40.0;
            ScrollArea::vertical()
                .id_salt("members")
                .max_height(list_h)
                .auto_shrink([false, false])
                .show(ui, |ui| self.members_section(ui));
            ui.vertical_centered(|ui| {
                if self.snapshot.admin
                    && ui
                        .button(theme::with_icon(icon::ADD_FRIEND, "Invite"))
                        .on_hover_text("Makes a one-time code to send to a friend")
                        .clicked()
                {
                    self.command("/invite");
                }
            });
        });
    }

    /// The eye and the rose; in a call, everyone's volume on top of it.
    fn art_column(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let p = ui.painter_at(rect);
        theme::cover(
            &p,
            &theme::textures(ui.ctx()).eye,
            rect,
            Color32::WHITE,
            0.2,
        );
        p.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0, theme::TRIM),
            egui::StrokeKind::Inside,
        );
        if !self.snapshot.in_call {
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        let target = self.mixer_target();
        // Same height and edges as the other two panels, and the same rows
        // whoever is picked, so the slider and the picture never move.
        let mixer = rect;
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(mixer));
        c.set_clip_rect(mixer);
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(8, 7, 8, 235))
            .stroke(Stroke::new(1.0, theme::TRIM))
            .corner_radius(theme::PIN_RADIUS)
            .inner_margin(Margin::same(12))
            .show(&mut c, |ui| {
                ui.set_min_size(mixer.size() - Vec2::splat(26.0));
                ui.set_max_size(mixer.size() - Vec2::splat(26.0));
                theme::section(ui, "mixer");
                let Some(who) = target else {
                    ui.label(
                        RichText::new("Pick someone in voice.")
                            .small()
                            .color(theme::MUTED),
                    );
                    return;
                };
                let name = if who.me { "You" } else { who.name.as_str() };
                ui.add(
                    egui::Label::new(
                        RichText::new(name)
                            .family(theme::semibold())
                            .color(theme::HEADING),
                    )
                    .truncate(),
                );
                ui.add_space(4.0);
                // One row of buttons in both cases.
                let row_h = ui.spacing().interact_size.y;
                let off = self.peer_muted.contains_key(&who.key);
                ui.allocate_ui(Vec2::new(ui.available_width(), row_h), |ui| {
                    ui.horizontal(|ui| {
                        if who.me {
                            let muted = media.muted();
                            let glyph = if muted { icon::MIC_OFF } else { icon::MIC };
                            if theme::toggle(
                                ui,
                                muted,
                                theme::DANGER,
                                &theme::icon_or(glyph, "mute"),
                            )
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
                            let glyph = if deaf {
                                icon::SPEAKER_OFF
                            } else {
                                icon::HEADPHONES
                            };
                            if theme::toggle(
                                ui,
                                deaf,
                                theme::DANGER,
                                &theme::icon_or(glyph, "deafen"),
                            )
                            .on_hover_text(if deaf {
                                "Hear everyone again"
                            } else {
                                "Deafen: hear nobody (and mute your mic)"
                            })
                            .clicked()
                            {
                                media.set_deafened(!deaf);
                            }
                        } else {
                            let glyph = if off {
                                icon::SPEAKER_OFF
                            } else {
                                icon::SPEAKER
                            };
                            if theme::toggle(
                                ui,
                                off,
                                theme::DANGER,
                                &theme::icon_or(glyph, "Mute for me"),
                            )
                            .on_hover_text(if off {
                                format!("Muted for you: hear {} again", who.name)
                            } else {
                                format!("Mute for me: silence {} (only for you)", who.name)
                            })
                            .clicked()
                            {
                                match self.peer_muted.remove(&who.key) {
                                    Some(v) => media.set_peer_voice_volume(who.key, v),
                                    None => {
                                        self.peer_muted
                                            .insert(who.key, media.peer_voice_volume(&who.key));
                                        media.set_peer_voice_volume(who.key, 0.0);
                                    }
                                }
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                // The slider is always there (dimmed while muted for you).
                ui.add_enabled_ui(who.me || !off, |ui| {
                    if who.me {
                        if let Some(v) = volume_slider(
                            ui,
                            RichText::new(theme::icon_or(icon::HEADPHONES, "voices"))
                                .color(theme::MUTED),
                            media.voice_volume(),
                        ) {
                            media.set_voice_volume(v);
                        }
                    } else if let Some(v) = volume_slider(
                        ui,
                        RichText::new(theme::icon_or(icon::SPEAKER, "vol")).color(theme::MUTED),
                        media.peer_voice_volume(&who.key),
                    ) {
                        media.set_peer_voice_volume(who.key, v);
                    }
                });
                mixer_face(ui, &who.name, &who.id);
            });
    }

    /// The person the mixer shows: the one picked in the voice list, or you
    /// (also when the picked one has left voice).
    fn mixer_target(&self) -> Option<zerocukru::app::MemberView> {
        let in_voice = || self.snapshot.members.iter().filter(|m| m.in_voice);
        self.mixer_pick
            .as_ref()
            .and_then(|id| in_voice().find(|m| &m.id == id))
            .or_else(|| in_voice().find(|m| m.me))
            .cloned()
    }

    /// The remote's power key. Off stops watching and closes any file;
    /// on brings the idle screen back.
    fn set_power(&mut self, off: bool) {
        self.tv_off = off;
        if off {
            // Everything goes: every stream, every pop-out, any file.
            self.stop_files();
            self.pips.clear();
            self.tv = None;
            if !self.watches().is_empty() {
                self.command("/unwatch");
            }
        }
        self.show_flip(if off { "OFF" } else { "ON" }.into());
    }

    /// An audio file from the chat is playing (or about to).
    fn audio_on(&self) -> bool {
        self.audio.is_some()
    }

    /// A file from the chat has the player.
    fn file_showing(&self) -> bool {
        self.file_video.is_some() || self.audio_on()
    }

    /// Takes any chat file off the player; a stream being watched comes
    /// back from picture-in-picture.
    fn stop_files(&mut self) {
        self.audio_stopped = false;
        if self.file_video.is_some() {
            self.stop_video_preview();
        }
        if self.audio.take().is_some() && self.media.as_ref().is_some_and(|m| m.local_previewing())
        {
            self.command("/preview stop");
        }
        self.file_video_paused
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Moves a file on the player to `ms` (a click or drag on the time bar,
    /// or the arrow keys). A video's decoder restarts there; the sound of
    /// the file restarts at the same place, paused or playing as it was.
    fn seek_file(&mut self, is_video: bool, ms: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        if is_video {
            let Some(id) = self.file_video_id.clone() else {
                return;
            };
            let p = &self.file_video_progress;
            // Seeking from the end plays on, as video sites do.
            if p.ended.swap(false, Relaxed) {
                self.file_video_paused.store(false, Relaxed);
            }
            p.pos_ms.store(ms, Relaxed);
            p.seek_ms.store(ms, Relaxed);
            let paused = self.file_video_paused.load(Relaxed);
            self.backend.send(ToBackend::SeekPreview { id, ms, paused });
        } else {
            let Some(id) = self.audio_id.clone() else {
                return;
            };
            if self.audio_stopped {
                self.audio_stopped = false;
                self.file_video_paused.store(false, Relaxed);
            }
            if let Some(a) = &mut self.audio {
                a.1 = std::time::Instant::now();
                a.2 = false;
            }
            let paused = self.file_video_paused.load(Relaxed);
            self.backend.send(ToBackend::SeekPreview { id, ms, paused });
        }
        self.seek_shown = Some((ms, std::time::Instant::now()));
    }

    /// Play or pause on the player; at the end, play starts over.
    fn toggle_file(&mut self, is_video: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let ended = is_video && self.file_video_progress.ended.load(Relaxed);
        if ended || (!is_video && self.audio_stopped) {
            self.seek_file(is_video, 0);
            return;
        }
        let paused = self.file_video_paused.load(Relaxed);
        self.file_video_paused.store(!paused, Relaxed);
        self.backend.send(ToBackend::PausePreview(!paused));
    }

    /// Where the file on the player is, and how long it is (ms).
    fn file_position(&self, is_video: bool) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        if is_video {
            let p = &self.file_video_progress;
            (p.pos_ms.load(Relaxed), p.len_ms.load(Relaxed))
        } else {
            let (pos, len) = self
                .media
                .as_ref()
                .map_or((0, 0), |m| m.local_preview_progress());
            // Ended, holding at the end.
            if self.audio_stopped {
                (self.audio_len_ms, self.audio_len_ms)
            } else {
                (pos, len)
            }
        }
    }

    /// The audio file has ended (or never started) once it is quiet.
    fn poll_audio(&mut self) {
        let playing = self.media.as_ref().is_some_and(|m| m.local_previewing());
        if playing && let Some(m) = &self.media {
            self.audio_len_ms = m.local_preview_progress().1;
        }
        if let Some((_, since, seen)) = &mut self.audio {
            if playing {
                *seen = true;
            } else if !self.audio_stopped && *seen {
                // It played to the end: hold there, Play starts it over.
                self.audio_stopped = true;
                self.file_video_paused
                    .store(false, std::sync::atomic::Ordering::Relaxed);
            } else if !self.audio_stopped && since.elapsed() > Duration::from_secs(20) {
                self.audio = None;
            }
        }
    }

    /// Every stream being watched, in the order they started.
    fn watches(&self) -> Vec<(String, String)> {
        if self.snapshot.watches.is_empty() {
            self.snapshot.watching.iter().cloned().collect()
        } else {
            self.snapshot.watches.clone()
        }
    }

    /// The stream of someone else's on the TV: the channel picked, else the
    /// first watched one that isn't popped out.
    fn tv_stream(&self) -> Option<(String, String)> {
        if let Some(id) = &self.tv {
            if self.snapshot.sharing.iter().any(|s| s.id == *id) {
                return None;
            }
            if let Some(w) = self.watches().into_iter().find(|w| w.1 == *id) {
                return Some(w);
            }
            // Just picked: its first picture is on the way.
            if let Some((m, s)) = self.find_stream(id) {
                let title = match &s.name {
                    Some(name) => format!("{}: {name}", m.name),
                    None => m.name.clone(),
                };
                return Some((title, id.clone()));
            }
        }
        self.watches().into_iter().find(|(_, id)| !self.popped(id))
    }

    /// Our own stream on the TV: the one picked, else the first while
    /// nothing else is on.
    fn tv_own(&self) -> Option<&zerocukru::app::StreamView> {
        let own = &self.snapshot.sharing;
        let picked = own.iter().find(|s| Some(&s.id) == self.tv.as_ref());
        picked.or_else(|| own.first().filter(|_| self.tv_stream().is_none()))
    }

    /// Whatever stream is on the TV, ours or not.
    fn tv_id(&self) -> Option<String> {
        let own = || self.tv_own().map(|s| s.id.clone());
        self.tv_stream().map(|w| w.1).or_else(own)
    }

    /// Puts a channel on the TV. What was on stops, unless it is ours or
    /// also plays in a pop-out.
    fn tune(&mut self, id: String) {
        let old = self.tv_stream().map(|w| w.1);
        if old.as_ref() == Some(&id) {
            return;
        }
        let own = self.snapshot.sharing.iter().any(|s| s.id == id);
        let watched = self.watches().iter().any(|w| w.1 == id);
        if let Some(old) = old.filter(|o| !self.popped(o)) {
            self.command(format!("/unwatch {old}"));
        } else if !own && !watched && self.watches().len() >= zerocukru::media::MAX_WATCHES {
            self.note(
                "4 streams are on already: close a pop-out first.".into(),
                false,
            );
            return;
        }
        if !own && !watched {
            self.command(format!("/watch {id}"));
        }
        self.tv_off = false;
        self.focus = Some(id.clone());
        self.tv = Some(id);
    }

    /// CH up (1) or down (-1): round all the channels, the earliest first.
    fn change_channel(&mut self, step: i32) {
        let ids: Vec<String> = self.channels().iter().map(|s| s.id.clone()).collect();
        let now = self.tv_id();
        let osd = match next_stream(&ids, now.as_deref(), step) {
            Some(i) if Some(&ids[i]) != now.as_ref() => return self.tune(ids[i].clone()),
            // The only one there is: say so, so the key isn't dead.
            Some(i) => self.channel_of(&ids[i]).unwrap_or_default(),
            None => "NO STREAMS".into(),
        };
        self.show_flip(osd);
    }

    /// The stream the remote's volume works on: the last one clicked if it
    /// is still on, else the one on the TV, else the first.
    fn focus_stream(&self) -> Option<String> {
        let watches = self.watches();
        self.focus
            .clone()
            .filter(|f| watches.iter().any(|w| &w.1 == f))
            .or_else(|| self.tv_stream().map(|w| w.1))
            .or_else(|| watches.first().map(|w| w.1.clone()))
    }

    /// What we stream now, each with a small picture and its own stop.
    fn live_menu(&mut self, button: &egui::Response) {
        #[cfg(test)]
        if std::env::var("ZC_SHOT_LIVE").is_ok() {
            egui::Popup::open_id(&button.ctx, egui::Popup::default_response_id(button));
        }
        egui::Popup::menu(button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.live_list(ui));
    }

    fn live_list(&mut self, ui: &mut egui::Ui) {
        ui.set_width(330.0);
        // A menu's own buttons have no padding.
        ui.spacing_mut().button_padding = Vec2::new(12.0, 5.0);
        let streams = self.snapshot.sharing.clone();
        for s in &streams {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(112.0, 63.0), Sense::hover());
                ui.painter().rect_filled(r, 0.0, Color32::BLACK);
                let mut v = ui.new_child(egui::UiBuilder::new().max_rect(r));
                v.centered_and_justified(|ui| self.draw_preview(ui, s.slot, r.size()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::stop_button(ui, "Stop").clicked() {
                        self.command(format!("/unshare {}", s.slot));
                    }
                    ui.vertical(|ui| {
                        ui.add_space(10.0);
                        let name = s.name.as_deref().unwrap_or("Stream");
                        ui.add(
                            egui::Label::new(RichText::new(name).color(theme::HEADING)).truncate(),
                        );
                        let line = format!("{} \u{00B7} {} watching", s.quality, s.viewers);
                        ui.add(
                            egui::Label::new(RichText::new(line).small().color(theme::MUTED))
                                .truncate(),
                        );
                    });
                });
            });
            ui.add_space(4.0);
        }
        if streams.len() > 1 && theme::stop_button(ui, "Stop all").clicked() {
            self.command("/unshare");
        }
        if streams.is_empty() {
            ui.close();
        }
    }

    /// A stream someone in the group sends, and whose it is.
    fn find_stream(
        &self,
        id: &str,
    ) -> Option<(&zerocukru::app::MemberView, &zerocukru::app::StreamView)> {
        self.snapshot
            .members
            .iter()
            .find_map(|m| Some((m, m.streams.iter().find(|s| s.id == id)?)))
    }

    /// Everyone else's streams, the earliest first.
    fn on_air(&self) -> Vec<&zerocukru::app::StreamView> {
        let others = self.snapshot.members.iter().filter(|m| !m.me);
        let mut live: Vec<_> = others.flat_map(|m| &m.streams).collect();
        live.sort_by_key(|s| s.since);
        live
    }

    /// The TV's channels: every stream in the call, ours too, the earliest
    /// first.
    fn channels(&self) -> Vec<&zerocukru::app::StreamView> {
        if !self.snapshot.in_call {
            return vec![];
        }
        let mut all = self.on_air();
        all.extend(&self.snapshot.sharing);
        all.sort_by_key(|s| s.since);
        all
    }

    fn forget_dead_channel(&mut self) {
        // A channel that went off air is forgotten: it mustn't come back by
        // itself when the same person streams again.
        if let Some(id) = &self.tv
            && !self.channels().iter().any(|s| s.id == *id)
        {
            self.tv = None;
        }
    }

    /// The channel's number comes up on the TV when it changes.
    fn note_channel(&mut self) {
        let watch_id = self.tv_id();
        if watch_id != self.last_watch {
            let label = match &watch_id {
                Some(id) => self.channel_of(id).unwrap_or_else(|| "CH --".into()),
                None => "OFF".into(),
            };
            self.show_flip(label);
            self.last_watch = watch_id;
        }
    }

    /// Text on the TV for a moment.
    fn show_osd(&mut self, label: String) {
        self.osd = Some((std::time::Instant::now(), label));
    }

    /// The same, with the picture flipping over as the channel changes.
    fn show_flip(&mut self, label: String) {
        self.show_osd(label);
        self.flipped = Some(std::time::Instant::now());
    }

    /// What the remote just did, over the picture for a moment, `right` from
    /// its right edge.
    fn tv_osd(&self, ui: &egui::Ui, video: Rect, right: f32) {
        let time = ui.input(|i| i.time);
        let p = ui.painter_at(video);
        if let Some(age) = self.flipped.map(|at| at.elapsed().as_secs_f32())
            && age < CHANNEL_OSD
        {
            theme::channel_flip(&p, video, time, age);
            ui.ctx().request_repaint();
        }
        if let Some((at, label)) = &self.osd {
            let age = at.elapsed().as_secs_f32();
            if age < CHANNEL_OSD {
                theme::osd(
                    &p,
                    egui::pos2(video.right() - right, video.top() + 26.0),
                    egui::Align2::RIGHT_CENTER,
                    label,
                    22.0,
                );
                ui.ctx().request_repaint();
            }
        }
    }

    /// Full screen, on the picture's top right corner: 60% see-through
    /// until the mouse is on it.
    fn full_screen_key(&mut self, ui: &mut egui::Ui, video: Rect) {
        let size = FULL_SCREEN_KEY;
        let at = Rect::from_min_size(video.right_top() + Vec2::new(-size.x - 12.0, 12.0), size);
        let mut on = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(at)
                .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
        );
        if !ui.rect_contains_pointer(at) {
            on.set_opacity(0.4);
        }
        let r = theme::key(&mut on, theme::icon_or(icon::FULL_SCREEN, "Full screen"))
            .on_hover_text("Full screen (Esc leaves)");
        #[cfg(test)]
        self.player_keys.insert("Full screen", r.rect);
        if r.clicked() {
            self.set_fullscreen(ui.ctx(), true);
        }
    }

    /// The player: the stream on the TV, else our own, else static (or a
    /// note when every stream is popped out). Files from the chat open
    /// over the window instead.
    fn player(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let tv_off = self.tv_off;
        self.forget_dead_channel();
        let on_tv = self.tv_stream();
        let own = self.tv_own().cloned();
        let popped = !self.pips.is_empty();
        let on = match &on_tv {
            Some((_, id)) => self.find_stream(id).map(|(_, s)| s.clone()),
            None => own.clone(),
        };
        let title = if tv_off {
            "Off".to_string()
        } else if let Some((name, id)) = &on_tv {
            // Which of theirs, when they send several.
            let of = self.find_stream(id).and_then(|(m, s)| {
                let at = m.streams.iter().position(|o| o.id == s.id)? + 1;
                let n = m.streams.len();
                (n > 1).then(|| format!(" ({at} of {n})"))
            });
            format!("Live \u{2014} {name}{}", of.unwrap_or_default())
        } else if let Some(s) = &own {
            match &s.name {
                Some(name) => format!("Live \u{2014} {}: {name}", self.snapshot.me),
                None => format!("Live \u{2014} {}", self.snapshot.me),
            }
        } else if popped {
            "Picture-in-picture".to_string()
        } else {
            "Off air".to_string()
        };
        let viewers = on.as_ref().filter(|_| !tv_off).map(|s| s.viewers);
        let live = !tv_off && (on_tv.is_some() || own.is_some() || popped);
        // The frame never depends on the source: the control row's room is
        // always kept, and the screen is exactly 16:9, so a 1080p or 720p
        // stream fills it; the frame hugs it (narrower when the room is
        // short, shorter when it is wide). Other shapes are fitted inside.
        let controls_h = TV_CONTROLS_H;
        let rect = tv_frame(rect, controls_h);
        let p = ui.painter();
        p.rect_filled(rect, theme::PIN_RADIUS, theme::PIN);
        let slot = p.add(egui::Shape::Noop);
        theme::fizz_behind(ui, slot, rect);
        p.rect_stroke(
            rect,
            theme::PIN_RADIUS,
            Stroke::new(1.5, theme::NEON),
            egui::StrokeKind::Inside,
        );
        let inner = rect.shrink(12.0);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        let ui = &mut ui;
        let mut press = remote::Press::default();
        ui.horizontal(|ui| {
            // The keys first: a long name gets what they leave.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let key = self.player_keys_top(ui, &mut press);
                if let Some(v) = viewers {
                    // The place of a key stays free, as beside power.
                    ui.allocate_space(Vec2::new(key, 1.0));
                    ui.label(
                        RichText::new(v.to_string())
                            .size(16.0)
                            .color(theme::HEADING),
                    );
                    theme::viewer_eye(ui, 14.0).on_hover_text(watching_count(v));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (dot, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    ui.painter().circle_filled(
                        dot.center(),
                        6.0,
                        if live {
                            theme::ACCENT_HOT
                        } else {
                            theme::QUIET
                        },
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&title)
                                .family(theme::serif())
                                .size(20.0)
                                .color(theme::HEADING),
                        )
                        .truncate(),
                    );
                });
            });
        });
        let line_y = ui.cursor().top() + 2.0;
        ui.painter()
            .hline(inner.x_range(), line_y, Stroke::new(1.0, theme::NEON));
        ui.add_space(8.0);
        let room = Rect::from_min_max(
            egui::pos2(inner.left(), line_y + 8.0),
            egui::pos2(inner.right(), inner.bottom() - controls_h),
        );
        let w = room.width().min(room.height() * 16.0 / 9.0).max(1.0);
        let video = Rect::from_min_size(
            egui::pos2(room.center().x - w / 2.0, room.top()),
            Vec2::new(w, w * 9.0 / 16.0),
        );
        let time = ui.input(|i| i.time);
        ui.painter().rect_filled(video, 0.0, Color32::BLACK);
        let mut v = ui.new_child(egui::UiBuilder::new().max_rect(video));
        self.note_channel();
        let shown = if tv_off {
            // Off: the screensaver, the logo drifting about.
            self.preview_tex.clear();
            theme::bouncing_logo(&mut v, video.shrink(4.0), &mut self.bounce);
            theme::crt_idle(&ui.painter_at(video), video, time);
            false
        } else if let Some((name, id)) = &on_tv {
            v.centered_and_justified(|ui| self.draw_stream(ui, id, name, video.size()));
            true
        } else if let Some(s) = &own {
            v.centered_and_justified(|ui| self.draw_preview(ui, s.slot, video.size()));
            true
        } else if popped {
            self.preview_tex.clear();
            v.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "Playing in picture-in-picture \u{00B7} double-click a window to bring it back",
                    )
                    .small()
                    .color(theme::MUTED),
                );
            });
            false
        } else {
            // On with nothing tuned in: interference.
            self.preview_tex.clear();
            theme::interference(&ui.painter_at(video), video, time);
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            false
        };
        // The VCR counter: how long this stream has been on.
        if shown {
            let secs = on.as_ref().map_or(0, |s| s.since.elapsed().as_secs());
            theme::tape_counter(&ui.painter_at(video), video, Some(secs), time);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        // Beside the full screen key, not under it.
        let key = if shown { FULL_SCREEN_KEY.x } else { 0.0 };
        self.tv_osd(ui, video, 24.0 + key);
        if let Some((_, id)) = &on_tv
            && !tv_off
        {
            // Double-click pops it out; the remote's volume follows the
            // stream last clicked.
            let hit = ui.interact(video, egui::Id::unique("player-stream"), Sense::click());
            if hit.clicked() {
                self.focus = Some(id.clone());
            }
            if hit.double_clicked() {
                if !self.popped(id) {
                    self.pips.push(id.as_str().into());
                }
                self.tv = None;
            }
            hit.on_hover_text("Double-click for picture-in-picture");
        }
        if shown {
            self.full_screen_key(ui, video);
        }
        // Dimmed by 80%, so they frame the picture without competing with it.
        theme::brackets(ui.painter(), video, 28.0, theme::PAPER.gamma_multiply(0.2));
        // The row under the picture spans exactly the picture's width.
        let bar = Rect::from_min_max(
            egui::pos2(inner.left(), video.bottom() + 6.0),
            egui::pos2(inner.right(), inner.bottom()),
        );
        let mut b = ui.new_child(egui::UiBuilder::new().max_rect(bar));
        b.set_clip_rect(bar.intersect(b.clip_rect()));
        b.horizontal(|ui| {
            self.player_key_info(ui, &mut press);
            if on_tv.is_some() && !tv_off {
                ui.label(
                    RichText::new("LIVE")
                        .family(theme::semibold())
                        .color(theme::ACCENT_HOT),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.player_keys_sound(ui, &mut press);
            });
        });
        self.pressed(press, None);
    }

    /// A stream's place among the channels, as the TV shows it.
    fn channel_of(&self, id: &str) -> Option<String> {
        let all = self.channels();
        let at = all.iter().position(|s| s.id == id)? + 1;
        let mine = self.snapshot.sharing.iter().any(|s| s.id == id);
        Some(format!(
            "CH {at}/{}{}",
            all.len(),
            if mine { " ME" } else { "" }
        ))
    }

    /// The call and stream numbers, at most half a second old.
    fn fresh_stats(&mut self) -> Option<zerocukru::stats::Stats> {
        let media = self.media.clone()?;
        let stale = self
            .stats_cache
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= Duration::from_millis(500));
        if stale {
            let names: Vec<([u8; 32], String)> = self
                .snapshot
                .members
                .iter()
                .filter(|m| !m.me)
                .map(|m| (m.key, m.name.clone()))
                .collect();
            self.stats_cache = Some((std::time::Instant::now(), media.stats(&names)));
        }
        self.stats_cache.as_ref().map(|(_, s)| s.clone())
    }

    fn diagnostics_window(&mut self, ctx: &egui::Context) {
        // With the window out of sight they are on the desktop instead.
        if !self.diagnostics || self.floating(ctx) {
            return;
        }
        let Some(stats) = self.fresh_stats() else {
            return;
        };
        let mut open = true;
        egui::Window::new("Connection stats")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_width(460.0)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::DIALOG)
                    .stroke(egui::Stroke::new(1.0, theme::TRIM)),
            )
            .show(ctx, |ui| {
                // What we are sending, as viewers get it.
                let own = self.snapshot.sharing.clone();
                if !own.is_empty() {
                    ui.label(
                        RichText::new(if own.len() > 1 {
                            "your streams"
                        } else {
                            "your stream"
                        })
                        .family(theme::serif_italic())
                        .size(18.0)
                        .color(theme::HEADING),
                    );
                    // Side by side, together as wide as one.
                    let gap = ui.spacing().item_spacing.x;
                    let n = own.len() as f32;
                    let w = (ui.available_width().min(420.0) - gap * (n - 1.0)) / n;
                    ui.horizontal(|ui| {
                        for s in &own {
                            let size = Vec2::new(w, w * 9.0 / 16.0);
                            let (r, hover) = ui.allocate_exact_size(size, Sense::hover());
                            ui.painter().rect_filled(r, 0.0, Color32::BLACK);
                            let mut v = ui.new_child(egui::UiBuilder::new().max_rect(r));
                            v.centered_and_justified(|ui| self.draw_preview(ui, s.slot, r.size()));
                            hover.on_hover_text(s.name.as_deref().unwrap_or("Stream"));
                        }
                    });
                    ui.add_space(6.0);
                }
                if ui.small_button("Copy stats").clicked() {
                    ctx.copy_text(stats.to_text());
                    self.toast_now(ctx, "Stats copied");
                }
                egui::ScrollArea::vertical()
                    .max_height(560.0)
                    .show(ui, |ui| {
                        stats_body(ui, &stats);
                    });
            });
        if !open {
            self.diagnostics = false;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn members_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            theme::section(ui, "members");
            ui.label(RichText::new(self.snapshot.members.len().to_string()).color(theme::MUTED));
        });
        let mut cmd = None;
        let mut kick = None;
        // Online first, then offline; each keeps the group's order.
        let mut members: Vec<&zerocukru::app::MemberView> = self.snapshot.members.iter().collect();
        members.sort_by_key(|m| !m.online);
        for m in members {
            // Right-click the row for the admin menu. Every row is the same
            // height: avatar with a status dot, name, and a star for admins.
            let mut menu_on: Vec<egui::Response> = vec![];
            let row_h = 28.0;
            let (row, row_resp) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
            let mut r = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            if !m.online {
                r.multiply_opacity(0.55);
            }
            // Only the voice list lights up for talking.
            let face = theme::avatar_of(&mut r, &m.name, Some(&m.id), 24.0, 0.0);
            if !m.streams.is_empty() {
                theme::live_ring(r.painter(), face.rect);
            }
            let (dot, status) = if m.online && m.listening {
                (theme::LISTENING, "listening")
            } else if m.online {
                (theme::TALKING, "online")
            } else {
                (theme::QUIET, "offline")
            };
            let c = face.rect.right_bottom() - Vec2::splat(3.0);
            r.painter().circle_filled(c, 4.5, theme::PIN);
            r.painter().circle_filled(c, 3.2, dot);
            r.add_space(2.0);
            let name = if m.me {
                format!("{} (you)", m.name)
            } else {
                m.name.clone()
            };
            r.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if m.admin {
                    ui.label(RichText::new("\u{2605}").color(theme::GOLD))
                        .on_hover_text("admin");
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(name).color(if m.online {
                            theme::TEXT
                        } else {
                            theme::MUTED
                        }))
                        .truncate()
                        .selectable(false),
                    );
                });
            });
            let mut tip = format!("{status}{}", if m.admin { " \u{00B7} admin" } else { "" });
            if !m.streams.is_empty() {
                let names: Vec<&str> = m.streams.iter().flat_map(|s| s.name.as_deref()).collect();
                tip.push_str(" \u{00B7} streaming ");
                tip.push_str(&if names.is_empty() {
                    "now".to_string()
                } else {
                    names.join(", ")
                });
            }
            tip.push('\n');
            tip.push_str(&m.id);
            menu_on.push(row_resp.on_hover_text(tip));
            // Nobody takes the group from whoever started it.
            if !self.snapshot.admin || m.me || m.creator {
                continue;
            }
            for r in menu_on {
                r.context_menu(|ui| {
                    let (word, on) = if m.admin {
                        ("Take admin away", "off")
                    } else {
                        ("Make admin", "on")
                    };
                    if ui.button(format!("\u{2605} {word}")).clicked() {
                        cmd = Some(format!("/admin {} {on}", m.id));
                        ui.close();
                    }
                    if ui
                        .button(theme::with_icon(icon::HANG_UP, "Remove from group\u{2026}"))
                        .clicked()
                    {
                        kick = Some(kick_dialog(&m.name, &m.id));
                        ui.close();
                    }
                });
            }
        }
        if let Some(c) = cmd {
            self.command(c);
        }
        if kick.is_some() {
            self.dialog = kick;
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let Some(current) = self.snapshot.current else {
            return;
        };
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
                self.pasted_strip(ui);
                ui.horizontal(|ui| {
                    if theme::toggle(ui, false, theme::ACCENT, &theme::icon_or(icon::ATTACH, "+"))
                        .on_hover_text("Share a file (or drop files on the window)")
                        .clicked()
                    {
                        self.pick_file_to_share(ui.ctx());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let send =
                            theme::primary(ui, true, theme::with_icon(icon::SEND, "Send"), 86.0)
                                .clicked();
                        let edit = ui.add(
                            TextEdit::singleline(&mut self.input)
                                // Fixed, or the strip of pasted things coming
                                // and going would take the cursor out of it.
                                .id(pasted::message_box())
                                .hint_text(format!("Message #{group}"))
                                .margin(Margin::symmetric(14, 7))
                                .desired_width(f32::INFINITY),
                        );
                        self.input_menu(&edit);
                        // Ctrl+V with files or a picture on the clipboard puts
                        // them above the box; text goes into it as usual.
                        // Neither is sent before Enter.
                        let pasted = zc_platform::clipboard::paste_pressed(&mut self.paste_down);
                        if pasted && edit.has_focus() {
                            self.paste_from_clipboard(ui.ctx());
                        }
                        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if send || enter {
                            if !self.pasted.is_empty() {
                                self.pasted.confirm();
                                ui.ctx().request_repaint();
                                edit.request_focus();
                            }
                            if !self.input.trim().is_empty() {
                                let text = std::mem::take(&mut self.input);
                                self.backend.send(ToBackend::Say(text));
                                edit.request_focus();
                            }
                        }
                        let esc = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
                        if esc && !self.pasted.is_empty() {
                            self.pasted.clear();
                            edit.request_focus();
                        }
                    });
                });
            });
    }

    /// Right-click menu of the message box: Cut, Copy, Paste, Select all.
    fn input_menu(&mut self, edit: &egui::Response) {
        let ctx = edit.ctx.clone();
        let id = edit.id;
        let mut action = None;
        edit.context_menu(|ui| {
            for (word, key) in [("Cut", 0), ("Copy", 1), ("Paste", 2), ("Select all", 3)] {
                if ui.button(word).clicked() {
                    action = Some(key);
                    ui.close();
                }
            }
        });
        let Some(action) = action else { return };
        let mut state = TextEdit::load_state(&ctx, id).unwrap_or_default();
        let len = self.input.chars().count();
        let (a, b) = state
            .cursor
            .char_range()
            .map(|r| {
                let [lo, hi] = r.sorted_cursors();
                (
                    usize::from(lo.index).min(len),
                    usize::from(hi.index).min(len),
                )
            })
            .unwrap_or((len, len));
        let byte = |n: usize| {
            self.input
                .char_indices()
                .nth(n)
                .map_or(self.input.len(), |(i, _)| i)
        };
        let set = |state: &mut egui::text_edit::TextEditState, at: usize| {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(at),
                )));
        };
        match action {
            0 | 1 if a != b => {
                let (x, y) = (byte(a), byte(b));
                ctx.copy_text(self.input[x..y].to_string());
                if action == 0 {
                    self.input.replace_range(x..y, "");
                    set(&mut state, a);
                }
            }
            2 => {
                if zc_platform::clipboard::has_files_or_picture() {
                    self.paste_from_clipboard(&ctx);
                } else if let Some(text) = zc_platform::clipboard::text() {
                    // The box is one line.
                    let text = text.replace(['\r', '\n'], " ");
                    let (x, y) = (byte(a), byte(b));
                    self.input.replace_range(x..y, &text);
                    set(&mut state, a + text.chars().count());
                }
            }
            3 => state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(len),
                ))),
            _ => {}
        }
        state.store(&ctx, id);
        edit.request_focus();
    }

    fn toast_now(&mut self, ctx: &egui::Context, text: &str) {
        self.toast = Some((text.to_string(), ctx.input(|i| i.time)));
    }

    /// The Windows "Open" box, on its own thread so the window keeps
    /// drawing; the chosen file waits above the message box, like a pasted
    /// one.
    fn pick_file_to_share(&self, ctx: &egui::Context) {
        let picked = self.pasted.picker(ctx);
        let _ = std::thread::Builder::new()
            .name("zc-open-file".into())
            .spawn(move || {
                let filters = [("All files", "*.*")];
                if let Some(p) = zc_platform::dialog::open_file("Share a file", &filters) {
                    picked(p);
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

    /// The newest picture of a watched stream.
    fn stream_texture(&mut self, ctx: &egui::Context, id: &str) -> Option<TextureHandle> {
        #[cfg(test)]
        if let Some(t) = &self.test_video {
            return Some(t.clone());
        }
        remote::stream_texture(ctx, self.media.as_deref(), &self.videos, id)
    }

    fn draw_stream(&mut self, ui: &mut egui::Ui, id: &str, name: &str, area: Vec2) {
        let ctx = ui.ctx().clone();
        if self.find_stream(id).is_some_and(|(_, s)| s.sound_only()) {
            let (rect, _) = ui.allocate_exact_size(area, Sense::hover());
            let heard = || remote::stream_bands(self.media.as_deref(), id);
            return visualiser::show(ui, rect, id, name, heard);
        }
        match self.stream_texture(&ctx, id) {
            Some(tex) => {
                let shown = draw_fitted(ui, &tex, area);
                self.watermark(ui, shown, Some((name, id)));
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

    /// Decodes a picture from the chat off the UI thread; `poll_thumbs`
    /// makes its texture.
    fn decode_thumb(&mut self, ctx: &egui::Context, id: String, data: Vec<u8>) {
        self.thumbs.insert(id.clone(), Thumb::Loading);
        let tx = self.thumb_tx.clone();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("zc-thumb".into())
            .spawn(move || {
                let result = (|| {
                    const MAX_PIXELS: u64 = 32_000_000;
                    let reader = image::ImageReader::new(std::io::Cursor::new(&data))
                        .with_guessed_format()
                        .map_err(|e| e.to_string())?;
                    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
                    if u64::from(width) * u64::from(height) > MAX_PIXELS {
                        return Err("Image is too large to show (32 megapixel limit).".to_string());
                    }
                    if anim::is_gif(&data) {
                        let mut frames = anim::decode(&data)?;
                        if frames.len() > 1 {
                            return Ok(Decoded::Anim(frames));
                        }
                        let f = frames.remove(0);
                        return Ok(Decoded::Still(f.size[0], f.size[1], f.rgba));
                    }
                    let mut image = image::load_from_memory(&data).map_err(|e| e.to_string())?;
                    if image.width().max(image.height()) > THUMB_SIDE {
                        image = image.resize(
                            THUMB_SIDE,
                            THUMB_SIDE,
                            image::imageops::FilterType::Triangle,
                        );
                    }
                    let rgba = image.to_rgba8();
                    Ok(Decoded::Still(
                        rgba.width() as usize,
                        rgba.height() as usize,
                        rgba.into_raw(),
                    ))
                })();
                let _ = tx.send((id, result));
                repaint.request_repaint();
            });
    }

    fn poll_thumbs(&mut self, ctx: &egui::Context) {
        while let Ok((id, result)) = self.thumb_rx.try_recv() {
            match result {
                Ok(decoded) => {
                    let thumb = match decoded {
                        Decoded::Still(w, h, rgba) => {
                            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                            Thumb::Ready(ctx.load_texture(
                                format!("thumb-{id}"),
                                image,
                                TextureOptions::LINEAR,
                            ))
                        }
                        Decoded::Anim(frames) => Thumb::Animated(
                            frames
                                .into_iter()
                                .enumerate()
                                .map(|(i, f)| {
                                    let image =
                                        egui::ColorImage::from_rgba_unmultiplied(f.size, &f.rgba);
                                    (
                                        ctx.load_texture(
                                            format!("thumb-{id}-{i}"),
                                            image,
                                            TextureOptions::LINEAR,
                                        ),
                                        f.delay_ms,
                                    )
                                })
                                .collect(),
                        ),
                    };
                    self.thumbs.insert(id.clone(), thumb);
                    self.thumb_order.retain(|o| *o != id);
                    self.thumb_order.push(id);
                    while self.thumb_order.len() > THUMBS_KEPT {
                        let old = self.thumb_order.remove(0);
                        if self.lightbox.as_ref() != Some(&old) {
                            self.thumbs.remove(&old);
                        }
                    }
                }
                Err(_) => {
                    self.thumbs.insert(id, Thumb::Failed);
                }
            }
        }
    }

    /// The small note at the bottom: shows for a moment, then fades.
    fn toast_ui(&mut self, ctx: &egui::Context) {
        const SHOWN: f64 = 2.5;
        let Some((text, at)) = &self.toast else {
            return;
        };
        let age = ctx.input(|i| i.time) - at;
        if !(0.0..SHOWN).contains(&age) {
            self.toast = None;
            return;
        }
        let fade = ((SHOWN - age) / 0.5).clamp(0.0, 1.0) as f32;
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("toast"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(screen.center().x, screen.bottom() - 48.0))
            .show(ctx, |ui| {
                ui.multiply_opacity(fade);
                Frame::new()
                    .fill(theme::DIALOG)
                    .stroke(Stroke::new(1.0, theme::NEON))
                    .corner_radius(theme::PILL)
                    .inner_margin(Margin::symmetric(16, 8))
                    .shadow(theme::HARD_SHADOW)
                    .show(ui, |ui| {
                        ui.label(RichText::new(text.as_str()).color(theme::HEADING));
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    /// The crop box for a new profile picture, while one is open.
    fn crop_ui(&mut self, ctx: &egui::Context) {
        let Some(crop) = &mut self.crop else {
            return;
        };
        match crop.show(ctx) {
            crop::Outcome::Open => {}
            crop::Outcome::Cancel => self.crop = None,
            crop::Outcome::Apply(png) => {
                self.crop = None;
                self.backend.send(ToBackend::Picture(png));
            }
        }
    }

    /// A picture from the chat shown large over the window. A click on it
    /// or outside it, or Esc, closes it.
    fn lightbox_ui(&mut self, ctx: &egui::Context) {
        let Some(id) = self.lightbox.clone() else {
            return;
        };
        let time = ctx.input(|i| i.time);
        let Some((tex_id, [w, h], next)) = self.thumbs.get(&id).and_then(|t| t.frame(time)) else {
            self.lightbox = None;
            return;
        };
        if next.is_finite() {
            ctx.request_repaint_after(Duration::from_secs_f64(next));
        }
        let screen = ctx.content_rect();
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        egui::Area::new(egui::Id::unique("lightbox"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, backdrop) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(215));
                let room = rect.shrink(48.0).size();
                let scale = (room.x / w as f32).min(room.y / h as f32).min(3.0);
                let at = Rect::from_center_size(
                    rect.center(),
                    Vec2::new(w as f32 * scale, h as f32 * scale),
                );
                ui.painter().image(
                    tex_id,
                    at,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                let on_picture =
                    ui.interact(at, egui::Id::unique("lightbox-picture"), Sense::click());
                // One click anywhere closes it; the click that opened it was
                // over before this was drawn.
                if on_picture.clicked() {
                    close = true;
                }
                on_picture.on_hover_text("Click to close");
                if backdrop.clicked() {
                    close = true;
                }
            });
        if close {
            self.lightbox = None;
        }
    }

    /// A video or audio file from the chat, large over the window like a
    /// picture, with play/pause and a time bar under it. A click on the
    /// picture plays or pauses; a click beside it, the X or Esc closes it.
    fn media_overlay_ui(&mut self, ctx: &egui::Context) {
        let is_video = self.file_video.is_some();
        let title = match (&self.file_video, &self.audio) {
            (Some(t), _) => t.clone(),
            (None, Some(a)) => a.0.clone(),
            (None, None) => return,
        };
        let time = ctx.input(|i| i.time);
        let screen = ctx.content_rect();
        let (mut pos, len) = self.file_position(is_video);
        if let Some((ms, at)) = self.seek_shown {
            if at.elapsed() < Duration::from_millis(500) {
                pos = ms;
            } else {
                self.seek_shown = None;
            }
        }
        let ended = len > 0 && (pos >= len || self.audio_stopped && !is_video);
        let paused = self
            .file_video_paused
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut toggle = false;
        let mut seek_to = None;
        let mut press = remote::Press::default();
        egui::Area::new(egui::Id::unique("media-overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, backdrop) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(215));
                let bar_h = 34.0;
                let room = rect.shrink(48.0);
                let room = Rect::from_min_max(room.min, room.max - Vec2::new(0.0, bar_h + 8.0));
                // The video's own shape; audio gets a 16:9 card.
                let (w, h) = match (&self.file_video_tex, is_video) {
                    (Some(t), true) => {
                        let [w, h] = t.resolution();
                        (w as f32, h as f32)
                    }
                    _ => (1280.0, 720.0),
                };
                let scale = (room.width() / w).min(room.height() / h).min(2.0);
                let at = Rect::from_center_size(room.center(), Vec2::new(w * scale, h * scale));
                ui.painter().rect_filled(at, 0.0, Color32::BLACK);
                let mut v = ui.new_child(egui::UiBuilder::new().max_rect(at));
                if is_video {
                    match (&self.file_video_tex, &self.file_video_error) {
                        (Some(tex), _) => {
                            ui.painter().image(
                                tex.id(),
                                at,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        (None, Some(e)) => {
                            v.centered_and_justified(|ui| {
                                ui.label(RichText::new(e).color(theme::ERROR));
                            });
                        }
                        (None, None) => {
                            v.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new("Opening the video\u{2026}").color(theme::MUTED),
                                );
                            });
                        }
                    }
                } else {
                    let started = self.audio.as_ref().is_some_and(|a| a.2) && !self.audio_stopped;
                    theme::audio_screen(&ui.painter_at(at), at, &title, started, time);
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                let on_media = ui.interact(
                    at,
                    egui::Id::unique("media-overlay-picture"),
                    Sense::click(),
                );
                if on_media.clicked() {
                    toggle = true;
                }
                on_media.on_hover_text("Click to play or pause");
                self.tv_osd(ui, at, 24.0);
                // The controls, exactly as wide as the picture.
                let bar = Rect::from_min_size(
                    pos2(at.left(), at.bottom() + 8.0),
                    Vec2::new(at.width().max(320.0), bar_h),
                );
                let mut b = ui.new_child(egui::UiBuilder::new().max_rect(bar));
                b.horizontal(|ui| {
                    let (glyph, word) = if paused || ended {
                        (icon::PLAY, "Play")
                    } else {
                        (icon::PAUSE, "Pause")
                    };
                    if ui
                        .button(theme::icon_or(glyph, word))
                        .on_hover_text(word)
                        .clicked()
                    {
                        toggle = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(theme::icon_or(icon::CLOSE, "Close"))
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            close = true;
                        }
                        self.player_keys_sound(ui, &mut press);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            seek_to = theme::seek_bar(ui, pos, len, &mut self.scrub);
                        });
                    });
                });
                // The title over the picture's top edge.
                ui.painter().text(
                    pos2(at.left(), at.top() - 8.0),
                    Align2::LEFT_BOTTOM,
                    shorten(&title, 60),
                    FontId::new(16.0, theme::serif()),
                    theme::HEADING,
                );
                let on_bar = b
                    .min_rect()
                    .expand(6.0)
                    .contains(ui.ctx().pointer_interact_pos().unwrap_or(pos2(-1.0, -1.0)));
                if backdrop.clicked() && !on_bar {
                    close = true;
                }
            });
        // Space plays and pauses; the arrows move 5 s; not while typing.
        if !ctx.egui_wants_keyboard_input() {
            let (space, step) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Space),
                    i64::from(i.key_pressed(Key::ArrowRight)) * 5000
                        - i64::from(i.key_pressed(Key::ArrowLeft)) * 5000,
                )
            });
            toggle |= space;
            if step != 0 && len > 0 {
                seek_to = Some(theme::step_ms(pos, step, len));
            }
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        self.pressed(press, None);
        if close {
            self.stop_files();
            return;
        }
        if toggle {
            self.toggle_file(is_video);
        }
        if let Some(ms) = seek_to {
            self.seek_file(is_video, ms);
        }
    }

    /// Profile pictures: makes a texture for each new picture and hands the
    /// set to the avatars.
    fn sync_faces(&mut self, ctx: &egui::Context) {
        let wanted = &self.snapshot.pictures;
        let before = self.faces.len();
        self.faces
            .retain(|id, (bytes, _)| wanted.iter().any(|(i, b)| i == id && Arc::ptr_eq(b, bytes)));
        let mut changed = self.faces.len() != before;
        for (id, bytes) in wanted {
            if self.faces.contains_key(id) {
                continue;
            }
            if let Ok(img) = image::load_from_memory(bytes) {
                let rgba = img.to_rgba8();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                let tex = ctx.load_texture(format!("face-{id}"), image, TextureOptions::LINEAR);
                self.faces.insert(id.clone(), (bytes.clone(), tex));
                changed = true;
            }
        }
        if changed {
            theme::set_faces(
                self.faces
                    .iter()
                    .map(|(id, (_, t))| (id.clone(), t.id()))
                    .collect(),
            );
        }
    }

    /// The streamer's picture, small and see-through in the corner of the
    /// stream, over the video only (never part of what is sent).
    fn watermark(&self, ui: &egui::Ui, picture: Rect, who: Option<(&str, &str)>) {
        let (id, name) = self.whose(who);
        paint_watermark(ui, picture, &id, &name);
    }

    /// The member (id and name) a stream is of; none means ours.
    fn whose(&self, who: Option<(&str, &str)>) -> (String, String) {
        match who {
            // Whose it is; the picture shows what.
            Some((title, id)) => match self.find_stream(id) {
                Some((m, _)) => (m.id.clone(), m.name.clone()),
                None => (id.to_string(), title.to_string()),
            },
            None => (self.snapshot.my_id.clone(), self.snapshot.me.clone()),
        }
    }

    fn open_video_preview(&mut self, ctx: &egui::Context, title: String, data: Vec<u8>) {
        if let Some(stop) = self.file_video_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(std::mem::take(
            &mut self.video_rewound,
        )));
        let worker_stop = stop.clone();
        let worker_paused = paused.clone();
        let progress = std::sync::Arc::new(VideoProgress::default());
        let worker_progress = progress.clone();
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
                play_video_file(
                    data,
                    &extension,
                    &worker_stop,
                    &worker_paused,
                    &worker_progress,
                    tx,
                );
                repaint.request_repaint();
            });
        self.file_video = Some(title);
        self.file_video_rx = Some(rx);
        self.file_video_data = None;
        self.file_video_tex = None;
        self.file_video_error = None;
        self.file_video_stop = Some(stop);
        self.file_video_paused = paused;
        self.file_video_progress = progress;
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
            let image =
                egui::ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &frame.rgba);
            // One texture, refilled each frame: a new one per frame would
            // allocate GPU memory 30 times a second.
            match &mut self.file_video_tex {
                Some(tex) if tex.resolution() == [frame.width, frame.height] => {
                    tex.set(image, TextureOptions::LINEAR)
                }
                tex => {
                    *tex =
                        Some(ctx.load_texture("file-video-preview", image, TextureOptions::LINEAR))
                }
            }
        }
        if finished {
            self.file_video_rx = None;
        }
        if self.file_video.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    /// One of our own streams. Frames are made only while the app has focus.
    fn draw_preview(&mut self, ui: &mut egui::Ui, slot: u8, area: Vec2) {
        let own = self.snapshot.sharing.iter().find(|s| s.slot == slot);
        if let Some(s) = own.filter(|s| s.sound_only()) {
            let title = s.name.clone().unwrap_or_default();
            let id = s.id.clone();
            let (rect, _) = ui.allocate_exact_size(area, Sense::hover());
            let media = self.media.as_deref();
            let heard = || media.map(|m| m.sent_bands(slot)).unwrap_or_default();
            return visualiser::show(ui, rect, &id, &title, heard);
        }
        let Some(preview) = self.media.as_ref().and_then(|m| m.preview(slot)) else {
            return;
        };
        let focused = ui.input(|i| i.focused);
        preview.set_wanted(focused);
        if !focused {
            ui.label(
                RichText::new(if area.x < 200.0 {
                    "Paused"
                } else {
                    "Preview paused while ZeroCukru is in the background."
                })
                .small()
                .color(theme::MUTED),
            );
            return;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        match preview.latest() {
            Some((gen_id, img)) => {
                let mut held = self.preview_tex.remove(&slot);
                let tex = upload(ui.ctx(), &mut held, "preview", gen_id, &img);
                if let Some(held) = held {
                    self.preview_tex.insert(slot, held);
                }
                let shown = draw_fitted(ui, &tex, area);
                self.watermark(ui, shown, None);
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
        let mut soda = None;
        let shown = egui::CentralPanel::default_margins()
            .frame(frame)
            .show(ui, |ui| {
                if self.snapshot.groups.is_empty() {
                    self.welcome(ui);
                    return;
                }
                soda = Some(ui.painter().add(egui::Shape::Noop));
                if let Some(g) = self
                    .snapshot
                    .current
                    .and_then(|i| self.snapshot.groups.get(i))
                {
                    let people = if g.members == 1 { "member" } else { "members" };
                    let (name, members) = (g.name.clone(), g.members);
                    // Short names stand big; longer ones shrink to fit. It is
                    // a button: it opens your groups.
                    let size = (36.0 - 1.4 * name.chars().count() as f32).clamp(22.0, 30.0);
                    let header = ui
                        .horizontal(|ui| {
                            let open = self.groups_open;
                            let b = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("# {name}"))
                                            .family(theme::serif())
                                            .size(size)
                                            .color(theme::HEADING),
                                    )
                                    .right_text(
                                        RichText::new(theme::icon_or(icon::CHEVRON_DOWN, "v"))
                                            .size(14.0)
                                            .color(theme::ACCENT_HOT),
                                    )
                                    .fill(if open {
                                        theme::MINE_FILL
                                    } else {
                                        theme::RAISED
                                    })
                                    .stroke(Stroke::new(1.0, theme::NEON))
                                    .corner_radius(10),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Your groups: switch, add, rename or leave");
                            ui.label(
                                RichText::new(format!("{members} {people}")).color(theme::MUTED),
                            );
                            b
                        })
                        .inner;
                    if header.clicked() {
                        self.groups_open = !self.groups_open;
                    }
                    if self.groups_open {
                        self.group_list(ui, header.rect);
                    }
                    ui.separator();
                }
                self.chat(ui);
            });
        self.chat_rect = shown.response.rect;
        if let Some(slot) = soda {
            theme::fizz_behind(ui, slot, shown.response.rect - frame.outer_margin);
        }
    }

    /// The groups, dropped down under the group's name.
    fn group_list(&mut self, ui: &mut egui::Ui, under: Rect) {
        let mut pick = None;
        let mut leave = None;
        let mut delete = None;
        let mut rename = None;
        let creator = self.snapshot.creator;
        let admin = self.snapshot.admin;
        let area = egui::Area::new(egui::Id::unique("group-list"))
            .order(egui::Order::Foreground)
            .fixed_pos(under.left_bottom() + Vec2::new(0.0, 4.0))
            .show(ui.ctx(), |ui| {
                theme::pin().show(ui, |ui| {
                    ui.set_width(under.width().max(240.0));
                    theme::section(ui, "groups");
                    ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for (i, g) in self.snapshot.groups.iter().enumerate() {
                            let selected = self.snapshot.current == Some(i);
                            let r = group_row(ui, &g.name, g.members, selected);
                            if r.clicked() {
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
                                if selected
                                    && admin
                                    && ui
                                        .button(theme::with_icon(
                                            icon::EDIT,
                                            "Rename group\u{2026}",
                                        ))
                                        .clicked()
                                {
                                    rename = Some(g.name.clone());
                                    ui.close();
                                }
                                if selected
                                    && creator
                                    && ui
                                        .button(
                                            RichText::new(theme::with_icon(
                                                icon::DELETE,
                                                "Delete group…",
                                            ))
                                            .color(theme::ERROR),
                                        )
                                        .on_hover_text("You created it: it goes for everyone")
                                        .clicked()
                                {
                                    delete = Some(g.name.clone());
                                    ui.close();
                                }
                            });
                        }
                    });
                });
            });
        let clicked_out = area.response.clicked_elsewhere() && !ui.rect_contains_pointer(under);
        if pick.is_some() || leave.is_some() || delete.is_some() || rename.is_some() || clicked_out
        {
            self.groups_open = false;
        }
        if let Some(i) = pick
            && self.snapshot.current != Some(i)
        {
            self.snapshot.current = Some(i);
            self.command(format!("/use {}", i + 1));
        }
        if let Some(name) = rename {
            self.dialog = Some(rename_group_dialog(name));
        }
        if let Some(name) = delete {
            self.dialog = Some(Dialog::Confirm {
                title: "delete group",
                text: format!(
                    "Delete \"{name}\" with its channels and history, for every member? \
                     This can't be undone."
                ),
                command: "/deletegroup".into(),
                button: "Delete group",
            });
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
                    RichText::new("Create a group for your friends, or join one with a code.")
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
                                "join with a code",
                                "paste what a friend sent you",
                                false,
                            )
                            .clicked()
                            {
                                self.dialog = Some(Dialog::Join {
                                    copied: false,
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
        let mut done_editing = false;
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
                let mut last_day: Option<i64> = None;
                let clock_now = zerocukru::app::now();
                for m in &self.snapshot.messages {
                    // A line between days.
                    let off = zc_platform::localtime::utc_offset_secs(m.sent_unix);
                    let day = when::day_number(m.sent_unix, off);
                    if last_day != Some(day) {
                        last_day = Some(day);
                        previous = None;
                        let now_off = zc_platform::localtime::utc_offset_secs(clock_now);
                        ui.add_space(8.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(when::day_label(
                                    m.sent_unix,
                                    off,
                                    clock_now,
                                    now_off,
                                ))
                                .small()
                                .color(theme::MUTED),
                            );
                        });
                    }
                    // Several messages in a row from one person share a header.
                    let follow_up = previous == Some((m.author.as_str(), m.mine));
                    previous = Some((m.author.as_str(), m.mine));
                    ui.add_space(if follow_up { 2.0 } else { 8.0 });
                    // Yours on the right, everyone else's on the left.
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
                                theme::avatar_of(ui, &m.author, Some(&m.author_id), 30.0, 0.0);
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
                                    if let Some((id, buf, fresh)) = &mut self.editing
                                        && *id == m.id
                                    {
                                        // Editing in place: Enter saves, Esc cancels.
                                        let r = ui.add(
                                            TextEdit::singleline(buf)
                                                .desired_width(ui.available_width().min(300.0)),
                                        );
                                        if std::mem::take(fresh) {
                                            r.request_focus();
                                        }
                                        ui.label(
                                            RichText::new("Enter to save \u{00B7} Esc to cancel")
                                                .small()
                                                .color(theme::MUTED),
                                        );
                                        let cancel = ui.input(|i| i.key_pressed(Key::Escape));
                                        let save = r.lost_focus()
                                            && ui.input(|i| i.key_pressed(Key::Enter));
                                        if cancel {
                                            done_editing = true;
                                        } else if save {
                                            let text = buf.trim().to_string();
                                            if !text.is_empty() && text != m.text {
                                                cmd = Some(MessageAction::Command(format!(
                                                    "/edit {} {text}",
                                                    m.id
                                                )));
                                            }
                                            done_editing = true;
                                        }
                                    } else if let Some(action) = Self::message_body(
                                        ui,
                                        m,
                                        previewing_audio,
                                        &self.thumbs,
                                        self.chat_text,
                                    ) {
                                        cmd = Some(action);
                                    }
                                    ui.label(
                                        RichText::new(when::clock(m.sent_unix, off))
                                            .size(10.0)
                                            .color(theme::MUTED),
                                    )
                                    .on_hover_text(when::full(m.sent_unix, off));
                                });
                            });
                    });
                }
                ui.add_space(6.0);
            });
        if done_editing {
            self.editing = None;
        }
        if let Some(action) = cmd {
            match action {
                MessageAction::Command(c) => self.command(c),
                // One file at a time on the player.
                MessageAction::LoadThumb(id) => {
                    self.thumbs.insert(id.clone(), Thumb::Loading);
                    self.backend.send(ToBackend::PreviewImageFile(id));
                }
                MessageAction::OpenPicture(id) => self.lightbox = Some(id),
                MessageAction::Edit(id, text) => self.editing = Some((id, text, true)),
                MessageAction::Delete(id) => {
                    self.dialog = Some(Dialog::Confirm {
                        title: "delete message",
                        text: "Delete this message for everyone? This can't be undone.".into(),
                        command: format!("/delete {id}"),
                        button: "Delete",
                    });
                }
                MessageAction::PreviewAudioFile(id, name) => {
                    self.stop_files();
                    self.audio = Some((name, std::time::Instant::now(), false));
                    self.audio_id = Some(id.clone());
                    self.backend.send(ToBackend::PreviewAudioFile(id));
                }
                MessageAction::PreviewVideoFile(id) => {
                    self.stop_files();
                    self.file_video_id = Some(id.clone());
                    self.backend.send(ToBackend::PreviewVideoFile(id));
                }
                MessageAction::StopAudio => self.stop_files(),
            }
        }
    }

    /// Draws a message and returns the action for a button in it. Mine
    /// get a right-click menu: Edit (text) and Delete.
    fn message_body(
        ui: &mut egui::Ui,
        m: &MessageView,
        previewing_audio: bool,
        thumbs: &std::collections::HashMap<String, Thumb>,
        text_scale: f32,
    ) -> Option<MessageAction> {
        let mut cmd = None;
        let own_menu = |ui: &mut egui::Ui,
                        cmd: &mut Option<MessageAction>,
                        can_edit: bool,
                        link: Option<&str>| {
            if ui.button("Copy text").clicked() {
                ui.ctx().copy_text(m.text.clone());
                ui.close();
            }
            if let Some(url) = link
                && ui.button("Copy link").clicked()
            {
                ui.ctx().copy_text(url.to_string());
                ui.close();
            }
            if !m.mine {
                return;
            }
            ui.separator();
            if can_edit && ui.button(theme::with_icon(icon::EDIT, "Edit")).clicked() {
                *cmd = Some(MessageAction::Edit(m.id.clone(), m.text.clone()));
                ui.close();
            }
            if ui
                .button(RichText::new(theme::with_icon(icon::DELETE, "Delete")).color(theme::ERROR))
                .clicked()
            {
                *cmd = Some(MessageAction::Delete(m.id.clone()));
                ui.close();
            }
        };
        let Some(file) = &m.file else {
            let mut font = egui::TextStyle::Body.resolve(ui.style());
            font.size *= text_scale;
            let mut job = egui::text::LayoutJob::default();
            let pieces = links::pieces(&m.text);
            for piece in &pieces {
                let mut format = egui::TextFormat::simple(font.clone(), ui.visuals().text_color());
                if piece.url.is_some() {
                    format.color = theme::ROSE;
                    format.underline = Stroke::new(1.0, theme::ROSE);
                }
                job.append(&piece.text, 0.0, format);
            }
            if m.edited {
                job.append(
                    " (edited)",
                    0.0,
                    egui::TextFormat::simple(
                        FontId::new(font.size * 0.8, font.family.clone()),
                        theme::MUTED,
                    ),
                );
            }
            let mut probe = job.clone();
            probe.wrap.max_width = ui.available_width();
            let r = ui.add(egui::Label::new(job).sense(Sense::click()));
            // Which link, if any, is under the pointer (same layout as drawn).
            let origin = r.rect.min;
            let link_at = |pos: Option<egui::Pos2>| {
                let pos = pos?;
                if pieces.iter().all(|p| p.url.is_none()) {
                    return None;
                }
                let galley = ui.painter().layout_job(probe.clone());
                let at = usize::from(galley.cursor_from_pos(pos - origin).index);
                let hit = galley.rect.contains((pos - origin).to_pos2());
                hit.then(|| links::url_at(&pieces, at).map(str::to_string))?
            };
            let hovered = link_at(r.hover_pos());
            let r = if let Some(url) = &hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                r.on_hover_text(url)
            } else {
                r
            };
            if r.clicked()
                && let Some(url) = link_at(r.interact_pointer_pos())
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            // The link a right-click landed on, kept while the menu is open.
            let key = r.id.with("menu-link");
            if r.secondary_clicked() {
                let url = link_at(r.interact_pointer_pos());
                ui.data_mut(|d| d.insert_temp(key, url));
            }
            r.context_menu(|ui| {
                let link: Option<String> = ui.data(|d| d.get_temp::<Option<String>>(key)).flatten();
                own_menu(ui, &mut cmd, true, link.as_deref());
            });
            return cmd;
        };
        // A picture we have shows in the message, as in other chats.
        let mut picture = None;
        if is_previewable_image(&file.name)
            && matches!(file.state, FileState::Ready | FileState::Saved(_))
        {
            match thumbs.get(&file.id) {
                Some(t) => picture = t.frame(ui.input(|i| i.time)),
                None => cmd = Some(MessageAction::LoadThumb(file.id.clone())),
            }
        }
        if let Some((tex_id, [w, h], next)) = picture {
            ui.vertical(|ui| {
                let scale = (THUMB_BOX.x.min(ui.available_width()) / w as f32)
                    .min(THUMB_BOX.y / h as f32)
                    .min(1.0);
                let size = Vec2::new(w as f32 * scale, h as f32 * scale);
                let (rect, r) = ui.allocate_exact_size(size, Sense::click());
                if ui.is_rect_visible(rect) {
                    egui::Image::new(egui::load::SizedTexture::new(tex_id, size))
                        .corner_radius(8)
                        .paint_at(ui, rect);
                    // A GIF only keeps the window drawing while it is in view.
                    if next.is_finite() {
                        ui.ctx()
                            .request_repaint_after(Duration::from_secs_f64(next));
                    }
                }
                let r = r
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{} \u{2014} click to enlarge", file.name));
                if r.clicked() {
                    cmd = Some(MessageAction::OpenPicture(file.id.clone()));
                }
                r.context_menu(|ui| own_menu(ui, &mut cmd, false, None));
                Self::file_state_ui(ui, m, file, previewing_audio, &mut cmd);
            });
            return cmd;
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(theme::icon_or(icon::DOCUMENT, "[file]"))
                    .size(26.0)
                    .color(theme::GOLD),
            );
            ui.vertical(|ui| {
                let r = ui.add(
                    egui::Label::new(RichText::new(&m.text).family(theme::semibold()))
                        .wrap()
                        .sense(Sense::click()),
                );
                r.context_menu(|ui| own_menu(ui, &mut cmd, false, None));
                Self::file_state_ui(ui, m, file, previewing_audio, &mut cmd);
            });
        });
        cmd
    }

    /// What a shared file offers, by where it stands: download, progress,
    /// save, play.
    fn file_state_ui(
        ui: &mut egui::Ui,
        m: &MessageView,
        file: &zerocukru::app::FileView,
        previewing_audio: bool,
        cmd: &mut Option<MessageAction>,
    ) {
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
                    *cmd = Some(MessageAction::Command(format!("/download {id}")));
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
                if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio) {
                    *cmd = Some(action);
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
                    *cmd = Some(MessageAction::Command(format!("/save {id}")));
                }
                if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio) {
                    *cmd = Some(action);
                }
            }
            FileState::Saved(path) => {
                if let Some(action) = Self::vault_preview_action(ui, file, previewing_audio) {
                    *cmd = Some(action);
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
                    *cmd = Some(MessageAction::Command(format!("/download {id}")));
                }
            }
        }
    }

    /// Opens a file from the chat in the player. A video file gets one
    /// button (it plays with its sound), not a second one for the sound.
    fn vault_preview_action(
        ui: &mut egui::Ui,
        file: &zerocukru::app::FileView,
        previewing_audio: bool,
    ) -> Option<MessageAction> {
        // Still pictures show in the chat itself; the player is for what moves.
        if is_previewable_video(&file.name) {
            if ui
                .button(theme::with_icon(icon::PLAY, "Play video"))
                .clicked()
            {
                return Some(MessageAction::PreviewVideoFile(file.id.clone()));
            }
        } else if is_previewable_audio(&file.name)
            && ui
                .button(if previewing_audio {
                    theme::with_icon(icon::STOP, "Stop")
                } else {
                    theme::with_icon(icon::PLAY, "Play")
                })
                .clicked()
        {
            return Some(if previewing_audio {
                MessageAction::StopAudio
            } else {
                MessageAction::PreviewAudioFile(file.id.clone(), file.name.clone())
            });
        }
        None
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn fullscreen_ui(&mut self, ui: &mut egui::Ui) {
        self.forget_dead_channel();
        let on_tv = self.tv_stream();
        let own = self.tv_own().map(|s| s.slot);
        let nothing = self.tv_off || (on_tv.is_none() && own.is_none());
        if ui.input(|i| i.key_pressed(Key::Escape)) || nothing {
            let ctx = ui.ctx().clone();
            self.set_fullscreen(&ctx, false);
            return;
        }
        let mut leave = false;
        egui::CentralPanel::default_margins()
            .frame(Frame::new().fill(Color32::BLACK))
            .show(ui, |ui| {
                let area = ui.available_size();
                let rect = ui.max_rect();
                if let Some((name, id)) = &on_tv {
                    ui.centered_and_justified(|ui| self.draw_stream(ui, id, name, area));
                } else if let Some(slot) = own {
                    ui.centered_and_justified(|ui| self.draw_preview(ui, slot, area));
                }
                self.note_channel();
                self.tv_osd(ui, rect, 24.0);
                // Double-click leaves full screen, as it closes the pop-out.
                if ui
                    .interact(rect, egui::Id::unique("fullscreen-exit"), Sense::click())
                    .double_clicked()
                {
                    leave = true;
                }
            });
        if leave {
            let ctx = ui.ctx().clone();
            self.set_fullscreen(&ctx, false);
            return;
        }
        let ctx = ui.ctx().clone();
        let home = ctx.content_rect().right_bottom() - Vec2::splat(32.0);
        self.full_screen_remote(&ctx, home);
        // Pop-outs hide in full screen; this forgets the ones that ended.
        self.pip_windows(&ctx);
        self.diagnostics_window(&ctx);
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut send: Option<ToBackend> = None;
        let mut share: Vec<(zc_video::Source, bool)> = vec![];
        let room = zerocukru::media::MAX_SHARES.saturating_sub(self.snapshot.sharing.len());
        let mut browse_export = false;
        let mut copy: Option<String> = None;
        let title = match dialog {
            Dialog::NewGroup { .. } => "new group",
            Dialog::Join { .. } => "join a group",
            Dialog::Ticket { .. } => "invite a friend",
            Dialog::Name { .. } => "your name",
            Dialog::ExportAccount { .. } => "move account to another pc",
            Dialog::DeleteAccount { .. } => "delete account",
            Dialog::Share { .. } => "share",
            Dialog::Text { title, .. } | Dialog::Confirm { title, .. } => title,
        };
        // A one-time ticket must not vanish on a stray click.
        let sticky = matches!(dialog, Dialog::Ticket { .. });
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
                                let limit = if command == "/renamegroup" {
                                    zerocukru::app::GROUP_NAME_MAX
                                } else {
                                    32
                                };
                                let r = ui.add(
                                    TextEdit::singleline(value)
                                        .char_limit(limit)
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
                                ui.label(
                                    RichText::new("Name (up to 10 characters)").color(theme::MUTED),
                                );
                                let r = ui.add(
                                    TextEdit::singleline(name)
                                        .char_limit(zerocukru::app::GROUP_NAME_MAX)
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
                            Dialog::Join { ticket, copied } => {
                                let label = if *copied {
                                    "You copied an invite. Join this group?"
                                } else {
                                    "The code or message a friend sent you"
                                };
                                ui.label(RichText::new(label).color(theme::MUTED));
                                let r = ui.add(
                                    TextEdit::singleline(ticket)
                                        .hint_text("XXXX-XXXX-XXXX")
                                        .desired_width(f32::INFINITY),
                                );
                                // Focus once; again each frame would eat Enter.
                                if (*copied || ticket.is_empty())
                                    && !r.has_focus()
                                    && !r.lost_focus()
                                {
                                    r.request_focus();
                                }
                                let enter =
                                    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                let found = zerocukru::app::find_invite(ticket);
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let join =
                                        theme::primary(ui, found.is_some(), "Join", 90.0).clicked();
                                    if let Some(t) = found.filter(|_| join || enter) {
                                        send = Some(ToBackend::Command(format!("/join {t}")));
                                        close = true;
                                    }
                                    if ui.button("Cancel").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Ticket { code, ticket } => {
                                ui.label(
                                    RichText::new(
                                        "Works once, within 7 days, while you are online.",
                                    )
                                    .color(theme::MUTED),
                                );
                                ui.add_space(6.0);
                                if let Some(code) = code {
                                    ui.vertical_centered(|ui| {
                                        let text = RichText::new(code.as_str()).monospace();
                                        ui.label(text.size(30.0).color(theme::HEADING));
                                    });
                                } else {
                                    let mut shown = ticket.clone();
                                    ui.add(
                                        TextEdit::multiline(&mut shown)
                                            .desired_rows(4)
                                            .desired_width(f32::INFINITY),
                                    );
                                }
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    let label = theme::with_icon(
                                        icon::COPY,
                                        if code.is_some() {
                                            "Copy message"
                                        } else {
                                            "Copy"
                                        },
                                    );
                                    if theme::primary(ui, true, label, 90.0).clicked() {
                                        copy = Some(match &*code {
                                            Some(c) => invite_message(c),
                                            None => ticket.clone(),
                                        });
                                    }
                                    if let Some(c) = &*code {
                                        if ui.button("Copy code").clicked() {
                                            copy = Some(c.clone());
                                        }
                                        if ui
                                            .button("Long invite")
                                            .on_hover_text("For a friend on 1.3.2 or older")
                                            .clicked()
                                        {
                                            copy = Some(ticket.clone());
                                        }
                                    }
                                    if ui.button("Close").clicked() {
                                        close = true;
                                    }
                                });
                            }
                            Dialog::Share { sources, picked } => {
                                share_picker(ui, sources, picked, room);
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let text = match picked.len() {
                                        0 | 1 => "Share".to_string(),
                                        n => format!("Share {n}"),
                                    };
                                    if theme::primary(
                                        ui,
                                        !picked.is_empty(),
                                        theme::with_icon(icon::SCREEN, &text),
                                        90.0,
                                    )
                                    .clicked()
                                    {
                                        share = std::mem::take(picked);
                                        close = true;
                                    }
                                    if ui
                                        .button(theme::with_icon(icon::REFRESH, "Refresh"))
                                        .clicked()
                                    {
                                        *sources = shareable();
                                        picked.retain(|p| sources.iter().any(|s| s.source == p.0));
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
        if let Some(text) = copy {
            ctx.copy_text(text);
            self.toast_now(ctx, "Copied");
        }
        for (source, sound) in share {
            self.command(share_command(source, sound));
        }
        if close {
            self.dialog = None;
        }
        if browse_export {
            self.pick(ctx, Pick::Export);
        }
    }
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

/// Asks before an admin removes someone.
fn kick_dialog(name: &str, id: &str) -> Dialog {
    Dialog::Confirm {
        title: "remove from group",
        text: format!(
            "Remove {name} from this group? They leave the call, and the group \
             disappears from their PC. To come back they need a new invite."
        ),
        command: format!("/kick {id}"),
        button: "Remove",
    }
}

fn rename_group_dialog(name: String) -> Dialog {
    Dialog::Text {
        title: "rename group",
        label: "New name (up to 10 characters)",
        value: name,
        command: "/renamegroup".into(),
        button: "Rename",
    }
}

/// Notification sounds go up to 200%.
const CUE_VOLUME_MAX: f32 = 2.0;

/// The toolbar's share button.
const SHARE: &str = "Share";

fn live_label(n: usize) -> String {
    match n {
        1 => theme::with_icon(icon::STOP, "Stop"),
        n => theme::with_icon(icon::STOP, &format!("Live {n}")),
    }
}

fn watching_count(n: usize) -> String {
    match n {
        1 => "1 person watching".into(),
        n => format!("{n} people watching"),
    }
}

/// Everything that can be streamed, cameras included.
fn shareable() -> Vec<zc_video::SourceInfo> {
    let mut all = zc_video::sources();
    all.extend(zc_video::cameras());
    all
}

fn share_dialog() -> Dialog {
    Dialog::Share {
        sources: shareable(),
        picked: vec![],
    }
}

fn share_command(source: zc_video::Source, only_sound: bool) -> String {
    let sound = if only_sound { " sound" } else { "" };
    match source {
        zc_video::Source::MainScreen => format!("/share{sound}"),
        zc_video::Source::Screen(id) => format!("/share{sound} screen {id}"),
        zc_video::Source::Window(id) => format!("/share{sound} window {id}"),
        zc_video::Source::Camera(n) => format!("/share camera {n}"),
    }
}

/// Room for "Sound only" at the end of a ticked row.
const SOUND_KEY: f32 = 118.0;

/// Windows, screens and cameras to tick, at most `room` of them.
fn share_picker(
    ui: &mut egui::Ui,
    sources: &[zc_video::SourceInfo],
    picked: &mut Vec<(zc_video::Source, bool)>,
    room: usize,
) {
    use zc_video::Source::{Camera, MainScreen, Screen, Window};
    let mut row = |ui: &mut egui::Ui, glyph: char, src: &zc_video::SourceInfo| {
        let at = picked.iter().position(|p| p.0 == src.source);
        let text = match src.source {
            Camera(_) => shorten(&src.title, 60),
            _ => format!(
                "{}  -  {}  ({}x{})",
                shorten(&src.title, 40),
                shorten(&src.detail, 20),
                src.width,
                src.height
            ),
        };
        ui.horizontal(|ui| {
            let mut on = at.is_some();
            let free = on || picked.len() < room;
            ui.add_enabled_ui(free, |ui| {
                let tick = ui.checkbox(&mut on, "").clicked();
                // A ticked window or screen can go without its picture.
                let choice = at.filter(|_| !matches!(src.source, Camera(_)));
                let width = ui.available_width() - if choice.is_some() { SOUND_KEY } else { 0.0 };
                let button = egui::Button::selectable(at.is_some(), theme::with_icon(glyph, &text))
                    .min_size(Vec2::new(width, 28.0))
                    .right_text("")
                    .truncate();
                let named = ui.add_sized([width, 28.0], button).clicked();
                if let Some(i) = choice {
                    let only = &mut picked[i].1;
                    ui.toggle_value(only, theme::with_icon(icon::MUSIC, "Sound only"))
                        .on_hover_text("Share the sound without the picture, at the best quality");
                }
                if named || tick {
                    match at {
                        Some(i) => {
                            picked.remove(i);
                        }
                        None => picked.push((src.source, false)),
                    }
                }
            });
        });
    };
    let heading = |ui: &mut egui::Ui, text: &str| {
        ui.add_space(4.0);
        ui.label(
            RichText::new(text)
                .family(theme::serif_italic())
                .size(18.0)
                .color(theme::HEADING),
        );
    };
    let none = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(text).small().color(theme::MUTED));
    };
    let of = |want: fn(&zc_video::Source) -> bool| {
        sources
            .iter()
            .filter(move |s| want(&s.source))
            .collect::<Vec<_>>()
    };
    let windows = of(|s| matches!(s, Window(_)));
    let screens = of(|s| matches!(s, Screen(_) | MainScreen));
    let cameras = of(|s| matches!(s, Camera(_)));
    // Only the windows scroll: there can be many, and the screens and
    // cameras under them stay in sight.
    heading(ui, "windows and apps");
    ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
        for s in &windows {
            row(ui, icon::APP, s);
        }
        if windows.is_empty() {
            none(ui, "No open windows. Minimized ones can't be shared.");
        }
    });
    heading(ui, "screens");
    for s in &screens {
        row(ui, icon::SCREEN, s);
    }
    heading(ui, "cameras");
    for s in &cameras {
        row(ui, icon::CAMERA, s);
    }
    if cameras.is_empty() {
        none(ui, "No camera found.");
    }
    ui.add_space(8.0);
    let limit = if room < zerocukru::media::MAX_SHARES {
        format!("You can add {room} more.")
    } else {
        format!("Up to {room} at once.")
    };
    none(ui, &format!("{limit} Only people in the call can watch."));
    none(
        ui,
        "A window sends its own app's sound, a screen sends everything. \
         What covers a window stays private.",
    );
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

/// The first time a new version runs, points old shortcuts (Start Menu,
/// Desktop, taskbar pins) at the exe's own icon, so an in-place update
/// shows the new one. The version last run is kept next to the prefs.
fn fix_shortcut_icons_once(data_dir: &std::path::Path) {
    if cfg!(test) || !cfg!(windows) {
        return;
    }
    let marker = data_dir.join("icons_fixed_for");
    let version = env!("CARGO_PKG_VERSION");
    if std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == version) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("zc-shortcuts".into())
        .spawn(move || {
            zc_platform::shortcuts::repair_icons(&exe);
            let _ = std::fs::write(marker, version);
        });
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// The app has no console, so without this each FFmpeg run would flash a
/// console window of its own.
fn quiet(mut cmd: std::process::Command) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// How far a previewed video has played, for the player's time bar, and
/// where the bar asked it to go.
struct VideoProgress {
    pos_ms: std::sync::atomic::AtomicU64,
    /// 0 when the file doesn't say how long it is.
    len_ms: std::sync::atomic::AtomicU64,
    /// A place (ms) to restart the decoder at; `NO_SEEK` when none.
    seek_ms: std::sync::atomic::AtomicU64,
    /// Played to the end and holding on the last picture.
    ended: std::sync::atomic::AtomicBool,
}

const NO_SEEK: u64 = u64::MAX;

impl Default for VideoProgress {
    fn default() -> Self {
        Self {
            pos_ms: Default::default(),
            len_ms: Default::default(),
            seek_ms: std::sync::atomic::AtomicU64::new(NO_SEEK),
            ended: Default::default(),
        }
    }
}

/// The ffmpeg options that start decoding `ms` in (none for the start).
fn ffmpeg_seek_args(ms: u64) -> Vec<String> {
    if ms == 0 {
        vec![]
    } else {
        vec!["-ss".into(), format!("{}.{:03}", ms / 1000, ms % 1000)]
    }
}

fn play_video_file(
    data: Vec<u8>,
    extension: &str,
    stop: &std::sync::atomic::AtomicBool,
    paused: &std::sync::atomic::AtomicBool,
    progress: &VideoProgress,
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

        let probe = quiet(Command::new("ffprobe"))
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .arg("stream=width,height,r_frame_rate:format=duration")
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
        let len = metadata
            .get("format")
            .and_then(|f| f.get("duration"))
            .and_then(serde_json::Value::as_str)
            .and_then(|d| d.parse::<f64>().ok())
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        progress
            .len_ms
            .store((len * 1000.0) as u64, std::sync::atomic::Ordering::Relaxed);
        let scale = (1280.0 / width as f64).min(720.0 / height as f64).min(1.0);
        let frame_width = ((width as f64 * scale).round() as u32).max(2) & !1;
        let frame_height = ((height as f64 * scale).round() as u32).max(2) & !1;
        let frame_len = (frame_width as usize)
            .checked_mul(frame_height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "Video frame is too large to preview.".to_string())?;

        // Starts the decoder at `start_ms` (fast input seek: `-ss` before `-i`).
        let spawn =
            |start_ms: u64| -> Result<(std::process::Child, std::process::ChildStdout), String> {
                let mut child = quiet(Command::new("ffmpeg"))
                    .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
                    .args(ffmpeg_seek_args(start_ms))
                    .args(["-re", "-i"])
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
                        "Video preview needs FFmpeg (ffmpeg and ffprobe) available in PATH."
                            .to_string()
                    })?;
                let stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| "Couldn't read decoded video frames.".to_string())?;
                Ok((child, stdout))
            };
        use std::sync::atomic::Ordering::Relaxed;
        let (mut child, mut stdout) = spawn(0)?;
        let mut frame = vec![0u8; frame_len];
        // Frames since the decoder (re)started, and where it started.
        let mut frame_count = 0usize;
        let mut base_ms = 0u64;
        let mut any_frame = false;
        'play: loop {
            // The time bar asked for another place: restart the decoder there.
            let want = progress.seek_ms.swap(NO_SEEK, Relaxed);
            if want != NO_SEEK {
                let _ = child.kill();
                let _ = child.wait();
                (child, stdout) = spawn(want)?;
                base_ms = want;
                frame_count = 0;
                progress.ended.store(false, Relaxed);
            }
            // The first frame always shows, so a video opened paused (or
            // sought while paused) has a picture to wait on.
            while frame_count > 0
                && paused.load(Relaxed)
                && !stop.load(Relaxed)
                && progress.seek_ms.load(Relaxed) == NO_SEEK
            {
                std::thread::sleep(Duration::from_millis(40));
            }
            if progress.seek_ms.load(Relaxed) != NO_SEEK {
                continue;
            }
            if stop.load(Relaxed) {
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
                if !any_frame {
                    let _ = child.wait();
                    return Err("FFmpeg decoded no video frames.".into());
                }
                // The end: stay on the last picture, paused, until the bar
                // moves or Play starts it over.
                progress.ended.store(true, Relaxed);
                progress
                    .pos_ms
                    .store(progress.len_ms.load(Relaxed).max(base_ms), Relaxed);
                paused.store(true, Relaxed);
                while !stop.load(Relaxed) && progress.seek_ms.load(Relaxed) == NO_SEEK {
                    std::thread::sleep(Duration::from_millis(40));
                }
                continue 'play;
            }
            any_frame = true;
            frame_count += 1;
            progress.pos_ms.store(
                base_ms + (frame_count as f64 / fps * 1000.0) as u64,
                Relaxed,
            );
            let image = zc_video::Image {
                width: frame_width as usize,
                height: frame_height as usize,
                rgba: frame.clone(),
            };
            match frames.try_send(Ok(image)) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    stop.store(true, Relaxed);
                    let _ = child.kill();
                    break;
                }
            }
        }
        let status = child
            .wait()
            .map_err(|e| format!("Couldn't stop the video decoder: {e}"))?;
        if !stop.load(Relaxed) && !status.success() {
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
                "bmp" | "gif" | "jpg" | "jpeg" | "png" | "tif" | "tiff"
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

fn paint_watermark(ui: &egui::Ui, picture: Rect, id: &str, name: &str) {
    // Scales with the picture: 6% of its height (never under 14 px), and
    // the corner margin with it.
    let size = (picture.height() * 0.06).max(14.0);
    let margin = size * 0.375;
    let c = picture.right_bottom() - Vec2::splat(size / 2.0 + margin);
    theme::paint_avatar(&ui.painter_at(picture), c, size, name, Some(id), 0.25);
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

/// The next (`step` 1) or previous (-1) stream in `order`, which is
/// the stream ids by when each went on air, wrapping around. With none
/// current: the first (or the last for -1). None when nothing is live.
fn next_stream(order: &[String], current: Option<&str>, step: i32) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    let n = order.len() as i32;
    let now = current.and_then(|c| order.iter().position(|o| o == c));
    Some(match now {
        Some(i) => (i as i32 + step).rem_euclid(n) as usize,
        None if step > 0 => 0,
        None => (n - 1) as usize,
    })
}

/// Draws a texture as large as fits in `area`, keeping its shape, centred.
fn draw_fitted(ui: &mut egui::Ui, tex: &TextureHandle, area: Vec2) -> Rect {
    let [w, h] = tex.resolution();
    let scale = (area.x / w as f32).min(area.y / h as f32);
    let size = Vec2::new(w as f32 * scale, h as f32 * scale);
    ui.vertical_centered(|ui| {
        ui.add(
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), size))
                .corner_radius(theme::PIN_RADIUS),
        )
        .rect
    })
    .inner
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
        if std::thread::panicking() {
            return;
        }
        // The app is gone for whoever closed it; the rest happens unseen.
        if let Some(w) = self.app_window {
            zc_platform::tray::hide(w);
        }
        // Whatever hangs on the way out, a restart must not wait for it.
        if self.quit_now && !cfg!(test) {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(12));
                std::process::exit(0);
            });
        }
        self.backend.quit();
    }
}

impl eframe::App for Gui {
    /// Everything that has to go on while minimised, when `ui` isn't called.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let go = survive(|| {
            self.manage_window(ctx);
            self.poll_update(ctx);
            self.poll_backend(ctx);
        });
        if go.is_none() {
            self.recover(ctx);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if survive(|| self.whole_window(ui)).is_none() {
            self.recover(ui.ctx());
        }
    }
}

/// When the window's code last failed.
static FELL: std::sync::Mutex<Vec<std::time::Instant>> = std::sync::Mutex::new(vec![]);
/// Failing this often within [`FELL_WITHIN`] is no accident: give up and let
/// the guard start over.
const FELL_MAX: usize = 8;
const FELL_WITHIN: Duration = Duration::from_secs(20);

/// Runs one frame of a window. A failure in it costs that frame, not the
/// call and everything else in the app; `None` then. (Written down by
/// [`zerocukru::crash`].)
fn survive<R>(frame: impl FnOnce() -> R) -> Option<R> {
    let failed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(frame)) {
        Ok(r) => return Some(r),
        Err(e) => e,
    };
    let mut fell = FELL.lock().unwrap_or_else(PoisonError::into_inner);
    fell.retain(|t| t.elapsed() < FELL_WITHIN);
    fell.push(std::time::Instant::now());
    let often = fell.len() >= FELL_MAX;
    drop(fell);
    // Tests are to see their failures.
    #[cfg(test)]
    let often = often || !tests::SURVIVE.get();
    if often {
        std::panic::resume_unwind(failed);
    }
    None
}

impl Gui {
    /// After a failed frame: closes what was opened on top, as that is the
    /// likely cause, and on a second failure soon after also the pop-outs
    /// and pictures.
    fn recover(&mut self, ctx: &egui::Context) {
        self.dialog = None;
        self.lightbox = None;
        self.diagnostics = false;
        self.tab = Tab::Chat;
        if FELL.lock().unwrap_or_else(PoisonError::into_inner).len() > 1 {
            self.pips.clear();
            self.thumbs.clear();
            self.thumb_order.clear();
            self.fullscreen = false;
        }
        self.note(
            "Something went wrong there, but ZeroCukru kept going.".into(),
            true,
        );
        ctx.request_repaint();
    }

    fn whole_window(&mut self, ui: &mut egui::Ui) {
        self.poll_pickers(&ui.ctx().clone());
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
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                self.sync_faces(&ctx);
                // Away: not in front, and nothing of ours playing in it.
                let away = ctx.input(|i| !i.focused || i.viewport().minimized == Some(true))
                    && self.file_video.is_none()
                    && self.audio.is_none();
                if self.away_sent != Some(away) {
                    self.away_sent = Some(away);
                    self.backend.send(ToBackend::Away(away));
                    self.offer_invite |= !away;
                }
                if self.fullscreen {
                    self.fullscreen_ui(ui);
                    return;
                }
                self.poll_thumbs(&ctx);
                self.video_preview_window(&ctx);
                self.poll_audio();
                self.main_layout(ui);
                #[cfg(test)]
                assert!(!std::mem::take(&mut self.fail_next), "asked to fail");
                self.offer_copied_invite();
                self.dialogs(&ctx);
                self.crop_ui(&ctx);
                self.toast_ui(&ctx);
                self.lightbox_ui(&ctx);
                self.media_overlay_ui(&ctx);
                self.pip_windows(&ctx);
                self.floating_remote(&ctx);
                self.diagnostics_window(&ctx);
                self.file_drop(ui);
            }
        }
        window_frame(&ui.ctx().clone());
    }
}

/// Where the Settings microphone menu was drawn, for the design screenshot
/// test to click it.
#[cfg(test)]
static MIC_MENU_AT: std::sync::Mutex<Option<egui::Pos2>> = std::sync::Mutex::new(None);

/// The chat text size setting's range, as multiples of the normal size.
pub(super) const CHAT_TEXT_MIN: f32 = 0.85;
pub(super) const CHAT_TEXT_MAX: f32 = 1.8;

/// How the window opens, where the screen has room for it: the player and
/// the columns over it at their full height.
pub const OPEN_SIZE: [f32; 2] = [960.0, 892.0];
/// The smallest it can be made: the player still has its whole width, under
/// the lowest columns. A 1080p laptop at 125% has just this height to give.
const LOCK_SIZE: [f32; 2] = [960.0, 816.0];
/// The smallest on screens without that much. A 1080p laptop at 150% has
/// 1280 x 672 to give, and at 175% 1097 x 569.
pub const MIN_SIZE: [f32; 2] = [960.0, 540.0];
/// Heights of the columns over the player: usual, and where they'd squeeze it.
const COLUMNS_H: f32 = 330.0;
const COLUMNS_H_MIN: f32 = 254.0;

/// The smallest the window can be made on a screen with this much room.
fn smallest(room: Vec2) -> Vec2 {
    Vec2::from(LOCK_SIZE)
        .min(room.floor())
        .max(Vec2::from(MIN_SIZE))
}
/// The three columns over the player need this much, however short the window.
const COLUMNS_MIN: f32 = 640.0;

/// Room kept under the picture for the control row, whatever is playing.
const TV_CONTROLS_H: f32 = 40.0;

/// Fixed parts of the player's frame around its 16:9 screen: the margin,
/// the header line, the gap under it, and the margin below.
const TV_CHROME_H: f32 = 12.0 + 44.0 + 12.0;

/// `rect` cut down to the frame that fits a 16:9 screen with the most width
/// the room allows: width-limited keeps the full width and trims the
/// height, height-limited trims the width and centres the frame. Never
/// narrower than the columns above it need: the picture is centred then.
fn tv_frame(rect: Rect, controls_h: f32) -> Rect {
    let chrome_h = TV_CHROME_H + controls_h;
    let screen_w = (rect.width() - 24.0).min((rect.height() - chrome_h) * 16.0 / 9.0);
    if screen_w <= 0.0 {
        return rect;
    }
    let size = Vec2::new(
        (screen_w + 24.0).max(COLUMNS_MIN).min(rect.width()),
        (screen_w * 9.0 / 16.0 + chrome_h).min(rect.height()),
    );
    Rect::from_min_size(egui::pos2(rect.center().x - size.x / 2.0, rect.top()), size)
}

/// The stage's margins, both sides together.
const STAGE_X: f32 = 12.0 + 6.0;
const STAGE_Y: f32 = 12.0 + 8.0;

/// The row of columns, exactly over the player's frame, and the room for
/// the player.
fn stage_rows(full: Rect) -> (Rect, Rect) {
    // The player is as tall as a 16:9 picture of the stage's width needs
    // (with its header and controls); the top row takes the rest.
    let player_h = (full.width() - 24.0) * 9.0 / 16.0 + 24.0 + 46.0 + 46.0;
    // Below their usual height the columns give way before the picture does.
    let picture_h = (full.width() - 24.0) * 9.0 / 16.0 + TV_CHROME_H + TV_CONTROLS_H;
    let spare = (full.height() - picture_h - 12.0).clamp(COLUMNS_H_MIN, COLUMNS_H);
    let top_h = (full.height() - player_h - 12.0)
        .max(spare)
        .min((full.height() - 220.0).max(COLUMNS_H_MIN))
        // A short window: half each, so both stay usable.
        .min((full.height() * 0.5).max(200.0));
    let bottom = Rect::from_min_max(egui::pos2(full.left(), full.top() + top_h + 12.0), full.max);
    let frame = tv_frame(bottom, TV_CONTROLS_H);
    let top = Rect::from_min_size(
        egui::pos2(frame.left(), full.top()),
        Vec2::new(frame.width(), top_h),
    );
    (top, bottom)
}

/// The person the mixer is on: their avatar in a trimmed frame.
fn mixer_face(ui: &mut egui::Ui, name: &str, id: &str) {
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        // As wide as the column allows, square, never past it.
        let side = ui
            .available_width()
            .min(ui.available_height() - 4.0)
            .clamp(24.0, 144.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
        let p = ui.painter();
        let r = (side * 0.14).min(16.0);
        p.rect_filled(rect, r, theme::PIN);
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.5, theme::TRIM),
            egui::StrokeKind::Inside,
        );
        theme::paint_avatar(p, rect.center(), side * 0.78, name, Some(id), 1.0);
    });
}

/// Drag on `rect` moves the window; double-click maximises or restores it.
fn title_drag(ui: &mut egui::Ui, rect: egui::Rect) {
    let r = ui.interact(
        rect,
        ui.make_persistent_id("title-drag"),
        Sense::click_and_drag(),
    );
    if r.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if r.double_clicked() {
        let maxed = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
    }
}

/// Minimise, maximise/restore and close, drawn in the app's style; call in
/// a right-to-left layout (close ends up rightmost).
fn window_buttons(ui: &mut egui::Ui) {
    let maxed = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let ctx = ui.ctx().clone();
    for kind in 0..3 {
        // The whole 28 px row clicks; the key drawn in it is smaller.
        let (row, resp) = ui.allocate_exact_size(egui::vec2(26.0, 28.0), Sense::click());
        let rect = egui::Rect::from_center_size(row.center(), egui::vec2(26.0, 22.0));
        let fill = match (kind == 0, resp.hovered()) {
            (true, false) => theme::ACCENT_DEEP,
            (true, true) => theme::ACCENT_HOT,
            (false, false) => theme::PIN,
            (false, true) => theme::RAISED,
        };
        ui.painter().rect(
            rect,
            0.0,
            fill,
            Stroke::new(1.0, theme::TRIM),
            egui::StrokeKind::Inside,
        );
        theme::bevel(ui.painter(), rect, resp.is_pointer_button_down_on());
        let ink = if kind == 0 || resp.hovered() {
            theme::HEADING
        } else {
            theme::TEXT
        };
        let stroke = Stroke::new(1.4, ink);
        let c = rect.center();
        let p = ui.painter();
        match kind {
            0 => {
                p.line_segment(
                    [c + egui::vec2(-4.0, -4.0), c + egui::vec2(4.0, 4.0)],
                    stroke,
                );
                p.line_segment(
                    [c + egui::vec2(-4.0, 4.0), c + egui::vec2(4.0, -4.0)],
                    stroke,
                );
            }
            1 if maxed => {
                let back = egui::Rect::from_min_size(c + egui::vec2(-3.0, -6.0), Vec2::splat(8.0));
                let front = egui::Rect::from_min_size(c + egui::vec2(-5.0, -3.0), Vec2::splat(8.0));
                p.rect_stroke(back, 0.0, stroke, egui::StrokeKind::Inside);
                p.rect_filled(front, 0.0, theme::INK);
                p.rect_stroke(front, 0.0, stroke, egui::StrokeKind::Inside);
            }
            1 => {
                let sq = egui::Rect::from_center_size(c, Vec2::splat(9.0));
                p.rect_stroke(sq, 0.0, stroke, egui::StrokeKind::Inside);
            }
            _ => {
                p.line_segment(
                    [c + egui::vec2(-4.0, 3.0), c + egui::vec2(4.0, 3.0)],
                    stroke,
                );
            }
        }
        let (tip, cmd) = match kind {
            0 => ("Close", egui::ViewportCommand::Close),
            1 if maxed => ("Restore", egui::ViewportCommand::Maximized(false)),
            1 => ("Maximize", egui::ViewportCommand::Maximized(true)),
            _ => ("Minimize", egui::ViewportCommand::Minimized(true)),
        };
        if resp.on_hover_text(tip).clicked() {
            ctx.send_viewport_cmd(cmd);
        }
    }
}

/// Which edge or corner of a `w` x `h` window a pointer at `p` is on, within
/// `grab` points of the border.
fn edge_at(p: egui::Pos2, w: f32, h: f32, grab: f32) -> Option<egui::viewport::ResizeDirection> {
    use egui::viewport::ResizeDirection as D;
    let (l, r) = (p.x <= grab, p.x >= w - grab);
    let (t, b) = (p.y <= grab, p.y >= h - grab);
    match (l, r, t, b) {
        (true, _, true, _) => Some(D::NorthWest),
        (_, true, true, _) => Some(D::NorthEast),
        (true, _, _, true) => Some(D::SouthWest),
        (_, true, _, true) => Some(D::SouthEast),
        (true, ..) => Some(D::West),
        (_, true, ..) => Some(D::East),
        (_, _, true, _) => Some(D::North),
        (_, _, _, true) => Some(D::South),
        _ => None,
    }
}

fn edge_cursor(d: egui::viewport::ResizeDirection) -> egui::CursorIcon {
    use egui::viewport::ResizeDirection as D;
    match d {
        D::North | D::South => egui::CursorIcon::ResizeVertical,
        D::East | D::West => egui::CursorIcon::ResizeHorizontal,
        D::NorthWest | D::SouthEast => egui::CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => egui::CursorIcon::ResizeNeSw,
    }
}

/// Resizing from every edge and corner (the window has no native frame), and
/// a 1 px trim line around it so it keeps an outline without a shadow.
fn window_frame(ctx: &egui::Context) {
    let (maxed, full, screen, pos, pressed) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.viewport().fullscreen.unwrap_or(false),
            i.content_rect(),
            i.pointer.latest_pos(),
            i.pointer.primary_pressed(),
        )
    });
    if maxed || full {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("window-frame"),
    ));
    painter.rect_stroke(
        screen,
        0.0,
        Stroke::new(1.0, theme::TRIM),
        egui::StrokeKind::Inside,
    );
    let Some(dir) = pos.and_then(|p| {
        edge_at(
            (p - screen.min).to_pos2(),
            screen.width(),
            screen.height(),
            6.0,
        )
    }) else {
        return;
    };
    ctx.set_cursor_icon(edge_cursor(dir));
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

fn stat_head(ui: &mut egui::Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(
        RichText::new(text.to_uppercase())
            .small()
            .strong()
            .color(theme::ROSE),
    );
    let r = ui.available_rect_before_wrap();
    ui.painter()
        .hline(r.x_range(), r.top(), egui::Stroke::new(1.0, theme::LINE));
    ui.add_space(3.0);
}

fn stat_line(ui: &mut egui::Ui, left: &str, right: String) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(left).small().color(theme::MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(right).small().color(theme::TEXT));
        });
    });
}

/// A tiny line graph of round trips, tinted by how bad the latest is.
fn sparkline(ui: &mut egui::Ui, values: &[f32], size: egui::Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 2.0, theme::PIN);
    if values.len() < 2 {
        return;
    }
    let max = values.iter().copied().fold(40.0f32, f32::max);
    let n = values.len() - 1;
    let pts: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            egui::pos2(
                rect.left() + rect.width() * i as f32 / n as f32,
                rect.bottom() - 2.0 - (rect.height() - 4.0) * (v / max).min(1.0),
            )
        })
        .collect();
    let last = *values.last().unwrap_or(&0.0);
    let color = if last < 80.0 {
        theme::TALKING
    } else if last < 200.0 {
        theme::LISTENING
    } else {
        theme::ERROR
    };
    ui.painter()
        .add(egui::Shape::line(pts, egui::Stroke::new(1.2, color)));
}

fn stats_body(ui: &mut egui::Ui, st: &zerocukru::stats::Stats) {
    use zerocukru::stats::bytes_text;
    stat_head(ui, "Network");
    stat_line(
        ui,
        "Now",
        format!(
            "up {:.0} kbit/s   down {:.0} kbit/s",
            st.totals.up_kbps, st.totals.down_kbps
        ),
    );
    stat_line(
        ui,
        "This session",
        format!(
            "{} up   {} down",
            bytes_text(st.totals.up_bytes),
            bytes_text(st.totals.down_bytes)
        ),
    );
    stat_head(ui, "People");
    if st.peers.is_empty() {
        ui.label(
            RichText::new("Nobody connected.")
                .small()
                .color(theme::MUTED),
        );
    }
    for p in &st.peers {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&p.name).small().strong());
            let route = match (&p.relay, p.direct) {
                (Some(r), _) => format!("relay {r}"),
                (None, true) => "direct".to_string(),
                (None, false) => "relay".to_string(),
            };
            ui.label(RichText::new(route).small().color(if p.direct {
                theme::TALKING
            } else {
                theme::LISTENING
            }));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(format!("{:.0} ms", p.rtt_ms)).small());
                sparkline(ui, &p.rtt_history, egui::vec2(90.0, 16.0));
                if p.path_changes > 0 {
                    ui.label(
                        RichText::new(format!("{} path changes", p.path_changes))
                            .small()
                            .color(theme::MUTED),
                    );
                }
            });
        });
    }
    let v = &st.voice;
    if v.in_call {
        stat_head(ui, "My voice");
        stat_line(
            ui,
            "Input / gate open",
            format!(
                "{:.0}% level, {:.0}% open",
                v.level * 100.0,
                v.gate_open_pct
            ),
        );
        stat_line(
            ui,
            "Encoder",
            format!(
                "{} kbit/s, tier {}, FEC {}, DRED {}",
                v.bitrate / 1000,
                v.tier,
                if v.fec { "on" } else { "off" },
                if v.dred_ms > 0 {
                    format!("{} ms", v.dred_ms)
                } else {
                    "off".into()
                }
            ),
        );
        stat_line(
            ui,
            "Worst listener",
            format!("{:.1}% loss, {} ms", v.worst_loss_pct, v.worst_rtt_ms),
        );
    }
    if !st.speakers.is_empty() {
        stat_head(ui, "Voices I hear");
        for s in &st.speakers {
            let loss = s
                .loss
                .map_or("loss -".to_string(), |l| format!("loss {l:.1}%"));
            stat_line(
                ui,
                &s.name,
                format!(
                    "{loss}, buffer {} ms, FEC {} DRED {} guessed {}",
                    s.delay_ms, s.fec, s.dred, s.concealed
                ),
            );
        }
    }
    for s in &st.streams_out {
        stat_head(ui, &format!("My stream: {}", s.name));
        // A camera has none.
        if s.sound_kbps > 0 {
            stat_line(ui, "Sound", format!("{} kbit/s", s.sound_kbps));
        }
        if s.sound_only {
            stat_line(ui, "Listeners", s.viewers.to_string());
            continue;
        }
        stat_line(
            ui,
            "Picture",
            format!(
                "{}p, {:.0} fps, {:.1} Mbit/s",
                s.height, s.fps, s.bitrate_mbit
            ),
        );
        stat_line(ui, "Encoder", s.encoder.clone());
        stat_line(
            ui,
            "Frames",
            format!("{:.0} dropped/s, {} late", s.dropped_per_s, s.late_frames),
        );
        stat_line(
            ui,
            "Rate control",
            match (s.draining, s.limit_mbit) {
                (true, _) => "draining a backlog".to_string(),
                (_, Some(l)) => format!("limited near {l:.1} Mbit/s"),
                _ => "free".to_string(),
            },
        );
        stat_line(ui, "Viewers", s.viewers.to_string());
    }
    if let Some(s) = &st.stream_in {
        stat_head(ui, "Watching");
        stat_line(
            ui,
            "Picture",
            format!(
                "{}x{}, {:.0} fps (shown {:.0}), {:.1} Mbit/s",
                s.width, s.height, s.fps, s.shown_fps, s.mbit
            ),
        );
        stat_line(
            ui,
            "Decode",
            format!(
                "{:.1} ms a frame, {:.0} dropped/s",
                s.decode_ms, s.dropped_per_s
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Failed frames are survived, as outside tests.
        pub(super) static SURVIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn a_failed_frame_is_not_the_end() {
        SURVIVE.set(true);
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        theme::apply(&ctx);
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.tab = Tab::Settings;
        let mut frame = eframe::Frame::_new_kittest();
        let mut pass = |gui: &mut Gui| {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                eframe::App::ui(gui, ui, &mut frame)
            });
            out.textures_delta.clear();
            out.shapes.len()
        };
        let whole = pass(&mut gui);
        assert!(whole > 10);
        gui.fail_next = true;
        pass(&mut gui);
        assert!(gui.tab == Tab::Chat, "what was open is closed");
        assert!(gui.status.as_ref().is_some_and(|s| s.1), "it says so");
        assert!(pass(&mut gui) > 10, "drawn again");
        // Again and again: that is for the guard.
        let gave_up = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..FELL_MAX {
                gui.fail_next = true;
                pass(&mut gui);
            }
        }));
        FELL.lock().unwrap().clear();
        assert!(gave_up.is_err());
    }
    use zerocukru::app::{GroupView, RadioView};

    #[test]
    fn the_tv_frame_always_holds_a_16_9_screen() {
        for (w, h, controls) in [
            (650.0, 420.0, 0.0),
            (650.0, 300.0, 40.0),
            (900.0, 700.0, 40.0),
            (500.0, 900.0, 0.0),
        ] {
            let rect = Rect::from_min_size(egui::pos2(10.0, 20.0), Vec2::new(w, h));
            let f = tv_frame(rect, controls);
            assert!(rect.contains_rect(f), "{rect:?} {f:?}");
            assert!(f.width() >= COLUMNS_MIN.min(w), "too narrow: {f:?}");
            if f.width() <= COLUMNS_MIN {
                continue;
            }
            let screen_w = f.width() - 24.0;
            let screen_h = f.height() - TV_CHROME_H - controls;
            // At most a pixel off 16:9 when nothing clips it.
            assert!((screen_w * 9.0 / 16.0 - screen_h).abs() < 1.0, "{f:?}");
        }
    }

    #[test]
    fn window_edges_and_corners_are_found() {
        use egui::viewport::ResizeDirection as D;
        let at = |x, y| edge_at(egui::pos2(x, y), 1000.0, 800.0, 6.0);
        assert_eq!(at(500.0, 400.0), None);
        assert_eq!(at(2.0, 400.0), Some(D::West));
        assert_eq!(at(998.0, 400.0), Some(D::East));
        assert_eq!(at(500.0, 1.0), Some(D::North));
        assert_eq!(at(500.0, 799.0), Some(D::South));
        assert_eq!(at(1.0, 1.0), Some(D::NorthWest));
        assert_eq!(at(999.0, 1.0), Some(D::NorthEast));
        assert_eq!(at(1.0, 799.0), Some(D::SouthWest));
        assert_eq!(at(999.0, 799.0), Some(D::SouthEast));
    }

    #[test]
    fn preview_actions_accept_common_attachment_formats() {
        for path in [
            "art.BMP",
            "photo.jpg",
            "photo.jpeg",
            "screen.PNG",
            "scan.tiff",
            "anim.gif",
        ] {
            assert!(is_previewable_image(path), "{path}");
        }
        for path in [
            "song.mp3",
            "song.ogg",
            "song.flac",
            "song.wav",
            "song.m4a",
            "song.aac",
        ] {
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
                    let response = if is_previewable_video(name) {
                        ui.button(theme::with_icon(icon::PLAY, "Play video"))
                    } else {
                        ui.button(theme::with_icon(icon::PLAY, "Play"))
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

        // Still pictures show in the chat; the player is for what moves.
        assert!(click("picture.png").is_none());
        assert!(matches!(
            click("sound.wav"),
            Some(MessageAction::PreviewAudioFile(..))
        ));
        assert!(matches!(
            click("clip.mov"),
            Some(MessageAction::PreviewVideoFile(_))
        ));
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
            .args([
                "-t", "0.6", "-an", "-c:v", "mpeg4", "-pix_fmt", "yuv420p", "-y",
            ])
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
        let progress = std::sync::Arc::new(VideoProgress::default());
        let worker_progress = progress.clone();
        let worker = std::thread::spawn(move || {
            play_video_file(
                data,
                "mp4",
                &worker_stop,
                &worker_paused,
                &worker_progress,
                tx,
            )
        });
        let frame = rx
            .recv_timeout(Duration::from_secs(8))
            .expect("video decoder didn't emit a frame")
            .expect("video decoder reported an error");
        assert_eq!((frame.width, frame.height), (64, 48));
        assert_eq!(frame.rgba.len(), 64 * 48 * 4);
        // It plays to the end and holds there, paused, until told to stop.
        let until = std::time::Instant::now() + Duration::from_secs(8);
        while !progress.ended.load(std::sync::atomic::Ordering::Relaxed)
            && std::time::Instant::now() < until
        {
            while rx.try_recv().is_ok() {}
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(progress.ended.load(std::sync::atomic::Ordering::Relaxed));
        assert!(paused.load(std::sync::atomic::Ordering::Relaxed));
        // Seeking from the end starts it again.
        progress
            .seek_ms
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let again = rx.recv_timeout(Duration::from_secs(8)).unwrap().unwrap();
        assert_eq!(again.width, 64);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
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
            let stage = gui.main_layout(ui);
            rects = (stage, stage);
        });
        // No GPU here: drop the font atlas uploads.
        out.textures_delta.clear();
        rects
    }

    pub(super) fn member(name: &str, me: bool) -> zerocukru::app::MemberView {
        zerocukru::app::MemberView {
            id: format!("{name}-id"),
            key: [0; 32],
            name: name.into(),
            me,
            online: me,
            listening: false,
            in_voice: true,
            streams: if me {
                vec![]
            } else {
                vec![stream(name, 0, "Chrome")]
            },
            admin: false,
            creator: false,
        }
    }

    fn stream(who: &str, slot: u8, name: &str) -> zerocukru::app::StreamView {
        zerocukru::app::StreamView {
            id: match slot {
                0 => format!("{who}-id"),
                n => format!("{who}-id/{n}"),
            },
            slot,
            name: Some(name.into()),
            quality: "1080p 30 fps".into(),
            viewers: 0,
            since: std::time::Instant::now() - Duration::from_secs(754 - 60 * u64::from(slot)),
        }
    }

    /// Opens the real window with sample data and saves a picture of it,
    /// to check the look against the design. Pass a folder in ZC_SHOT_DIR.
    /// `cargo test --release -p zerocukru --bin zerocukru design_shot -- --ignored`
    #[test]
    #[ignore]
    fn design_shot() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        let out = std::path::PathBuf::from(std::env::var("ZC_SHOT_DIR").unwrap());
        let call = std::env::var("ZC_SHOT_CALL").is_ok();
        let settings = std::env::var("ZC_SHOT_SETTINGS").is_ok();
        let live = std::env::var("ZC_SHOT_LIVE").is_ok();
        // "static": TV on, nothing tuned in. "stream": watching Cago.
        let tv = std::env::var("ZC_SHOT_TV").ok();
        let dir = tempfile::tempdir().unwrap();
        struct Shot {
            gui: Gui,
            frames: u32,
            out: std::path::PathBuf,
            call: bool,
            settings: bool,
            tv: Option<String>,
            /// ZC_SHOT_LIVE: we stream two things, the list is open.
            live: bool,
            faces: Vec<(String, Arc<Vec<u8>>)>,
            done: Arc<std::sync::atomic::AtomicBool>,
        }
        impl eframe::App for Shot {
            fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
                // ZC_SHOT_MENU: click the Settings microphone menu open.
                if !self.settings || std::env::var("ZC_SHOT_MENU").is_err() {
                    return;
                }
                let at = *MIC_MENU_AT.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(pos) = at
                    && (20..=22).contains(&self.frames)
                {
                    raw.events.push(egui::Event::PointerMoved(pos));
                    let pressed = match self.frames {
                        21 => Some(true),
                        22 => Some(false),
                        _ => None,
                    };
                    if let Some(pressed) = pressed {
                        raw.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        });
                    }
                }
            }
            fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
                // ZC_SHOT_MIXER: a real (throwaway) account, as the mixer
                // needs its sound settings; and long names.
                let mixer = std::env::var("ZC_SHOT_MIXER").is_ok();
                if mixer && self.gui.media.is_none() {
                    if self.faces.is_empty() {
                        self.faces.push(Default::default());
                        self.gui.backend.send(ToBackend::Create {
                            name: "shot".into(),
                            passphrase: format!("{:?}", std::time::Instant::now()),
                            hint: String::new(),
                            remember: false,
                        });
                    }
                    self.gui.logic(&ui.ctx().clone(), frame);
                    ui.ctx().request_repaint();
                    return;
                }
                let file = |name: &str, id: &str| {
                    Some(zerocukru::app::FileView {
                        id: id.into(),
                        name: name.into(),
                        state: if name.ends_with(".png") {
                            zerocukru::app::FileState::Ready
                        } else {
                            zerocukru::app::FileState::Available
                        },
                    })
                };
                // ZC_SHOT_MORE: Settings with the background switch unfolded and
                // about to be turned off.
                if self.frames == 0 && std::env::var("ZC_SHOT_MORE").is_ok() {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(egui::Id::unique("settings-background"), true);
                        d.insert_temp(egui::Id::unique("settings-background-sure"), true);
                        d.insert_temp(egui::Id::unique("settings-jump"), "Window");
                    });
                }
                // A picture in the chat, a face, and a stream to watch.
                if self.frames == 0 {
                    let ctx = ui.ctx().clone();
                    let sky = egui::ColorImage::from_rgba_unmultiplied(
                        [600, 380],
                        &(0..600 * 380)
                            .flat_map(|i| {
                                let (x, y) = (i % 600, i / 600);
                                [(x * 255 / 600) as u8, 60, (y * 255 / 380) as u8, 255]
                            })
                            .collect::<Vec<u8>>(),
                    );
                    let tex = ctx.load_texture("shot-pic", sky.clone(), TextureOptions::LINEAR);
                    self.gui
                        .thumbs
                        .insert("aa".into(), Thumb::Ready(tex.clone()));
                    self.gui.test_video =
                        Some(ctx.load_texture("shot-stream", sky.clone(), TextureOptions::LINEAR));
                    // ZC_SHOT_TV=video: a chat video open over the window.
                    if self.tv.as_deref() == Some("video") {
                        self.gui.file_video = Some("HoLMM.mov".into());
                        self.gui.file_video_tex =
                            Some(ctx.load_texture("shot-video", sky, TextureOptions::LINEAR));
                    }
                    let face = image::RgbaImage::from_fn(128, 128, |x, y| {
                        image::Rgba([240, (x * 2) as u8, (y * 2) as u8, 255])
                    });
                    let mut png = vec![];
                    image::DynamicImage::ImageRgba8(face)
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .unwrap();
                    self.faces = vec![("Cago-id".to_string(), Arc::new(png))];
                }
                let msg = |author: &str, mine: bool, text: &str, f| MessageView {
                    id: format!("{author}{text}"),
                    author_id: format!("{author}-id"),
                    edited: false,
                    author: author.into(),
                    mine,
                    text: text.into(),
                    file: f,
                    sent_unix: zerocukru::app::now(),
                    archived: false,
                };
                // ZC_SHOT_TV=sound: Cago shares only the sound of a player.
                let mut cago = member("Cago", false);
                if self.tv.as_deref() == Some("sound") {
                    cago.streams[0].quality = zerocukru::media::SOUND_ONLY.into();
                    cago.streams[0].name = Some("Spotify".into());
                }
                let mut timmy = member("Timmy", true);
                timmy.streams = vec![
                    stream("Timmy", 0, "Minecraft"),
                    stream("Timmy", 1, "Camera"),
                ];
                let own = timmy.streams.clone();
                self.gui.screen = Screen::Main;
                if self.settings {
                    self.gui.tab = Tab::Settings;
                }
                self.gui.snapshot = Snapshot {
                    me: "Timmy".into(),
                    groups: vec![
                        GroupView {
                            name: "Chomik".into(),
                            members: 3,
                        },
                        GroupView {
                            name: "Soda Lab".into(),
                            members: 5,
                        },
                    ],
                    current: Some(0),
                    members: vec![timmy, cago, {
                        let mut w = member("Walen", false);
                        w.streams.clear();
                        w
                    }],
                    channels: vec![
                        zerocukru::app::ChannelView {
                            name: "general".into(),
                            number: 1,
                            current: true,
                        },
                        zerocukru::app::ChannelView {
                            name: "memes".into(),
                            number: 2,
                            current: false,
                        },
                    ],
                    in_call: self.call,
                    sharing: if self.live { own } else { vec![] },
                    messages: vec![
                        msg(
                            "Timmy",
                            true,
                            "Zrzut ekranu 2026-12-16 122125.png (431.9 KB)",
                            file("shot.png", "aa"),
                        ),
                        msg(
                            "Timmy",
                            true,
                            "HoLMM.mov (70.5 MB)",
                            file("HoLMM.mov", "bb"),
                        ),
                        {
                            let mut m = msg("Timmy", true, "эра вайба", None);
                            m.edited = true;
                            m
                        },
                        msg("Cago", false, "https://youtu.be/p0AbgaYpLTA", None),
                    ],
                    admin: true,
                    creator: true,
                    pictures: self.faces.clone(),
                    watching: matches!(self.tv.as_deref(), Some("stream" | "sound"))
                        .then(|| ("Cago".to_string(), "Cago-id".to_string())),
                    ..Default::default()
                };
                if mixer {
                    let members = &mut self.gui.snapshot.members;
                    members[0].name = "Kotomine Karen of the Lemetche".into();
                    members[1].name = "Walenwave the First".into();
                    for m in members {
                        m.in_voice = true;
                    }
                    self.gui.mixer_pick = Some("Cago-id".into());
                }
                if self.tv.is_some() && self.frames == 0 {
                    self.gui.tv_off = false;
                }
                // ZC_SHOT_SHARE: the picker open, two things ticked.
                if self.frames == 0 && std::env::var("ZC_SHOT_SHARE").is_ok() {
                    use zc_video::{Source, SourceInfo};
                    let source = |source, title: &str, detail: &str| SourceInfo {
                        source,
                        title: title.into(),
                        detail: detail.into(),
                        width: 1920,
                        height: 1080,
                    };
                    let mut sources = vec![
                        source(Source::Window(1), "Minecraft 1.21", "Minecraft"),
                        source(Source::Screen(1), "Screen 1 (main)", "Dell"),
                        source(Source::Screen(2), "Screen 2", "LG"),
                        source(Source::Camera(0), "HD Webcam", "Camera"),
                    ];
                    for i in 2..12 {
                        sources.push(source(
                            Source::Window(i),
                            "New tab with a long title",
                            "Chrome",
                        ));
                    }
                    self.gui.dialog = Some(Dialog::Share {
                        sources,
                        picked: vec![(Source::Window(1), true), (Source::Screen(1), false)],
                    });
                }
                // ZC_SHOT_INVITE: a new invite; "join": one found copied.
                if self.frames == 0
                    && let Ok(what) = std::env::var("ZC_SHOT_INVITE")
                {
                    self.gui.dialog = Some(if what == "join" {
                        Dialog::Join {
                            ticket: "ER65-PQKS-G51K".into(),
                            copied: true,
                        }
                    } else {
                        Dialog::Ticket {
                            code: Some("ER65-PQKS-G51K".into()),
                            ticket: "zc1".into(),
                        }
                    });
                }
                // ZC_SHOT_PASTE: a picture and a file pasted, not sent yet.
                if self.frames == 0 && std::env::var("ZC_SHOT_PASTE").is_ok() {
                    let ctx = ui.ctx().clone();
                    self.gui.pasted.add_bitmap(&ctx, pasted::test_bmp(320, 180));
                    self.gui
                        .pasted
                        .add_files(&ctx, vec!["C:/notes/shopping list.txt".into()]);
                }
                // ZC_SHOT_FULL: the full screen view; "idle" with the remote
                // left alone.
                if let Ok(full) = std::env::var("ZC_SHOT_FULL") {
                    self.gui.fullscreen = true;
                    if full == "idle" {
                        self.gui.remote_used = std::time::Instant::now() - remote::REMOTE_IDLE;
                    }
                }
                // ZC_SHOT_PIP: the stream popped out, for this many frames.
                let last = match std::env::var("ZC_SHOT_PIP") {
                    Ok(n) => {
                        self.gui.pips = vec!["Cago-id".into()];
                        n.parse().unwrap()
                    }
                    Err(_) => 40,
                };
                // ZC_SHOT_OSD: just after a volume key, or "flip" for a channel.
                if self.frames + 2 == last
                    && let Ok(osd) = std::env::var("ZC_SHOT_OSD")
                {
                    match osd.as_str() {
                        "flip" => self.gui.show_flip("CH 2/4".into()),
                        _ => self.gui.show_osd("VOL 85%".into()),
                    }
                }
                self.gui.logic(&ui.ctx().clone(), frame);
                self.gui.ui(ui, frame);
                self.frames += 1;
                if self.frames == last {
                    let out = self.out.clone();
                    let done = self.done.clone();
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Screenshot(
                            egui::ScreenshotCallback::new(move |img| {
                                let [w, h] = img.resolution();
                                let bytes: Vec<u8> =
                                    img.pixels().iter().flat_map(|c| c.to_array()).collect();
                                image::save_buffer(
                                    &out,
                                    &bytes,
                                    w as u32,
                                    h as u32,
                                    image::ExtendedColorType::Rgba8,
                                )
                                .unwrap();
                                done.store(true, std::sync::atomic::Ordering::Relaxed);
                            }),
                        ));
                }
                if self.done.load(std::sync::atomic::Ordering::Relaxed) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ui.ctx().request_repaint();
            }
        }
        let name = if settings {
            "settings"
        } else if live {
            "live"
        } else if std::env::var("ZC_SHOT_INVITE").is_ok() {
            "invite"
        } else if std::env::var("ZC_SHOT_SHARE").is_ok() {
            "share"
        } else if let Some(tv) = &tv {
            tv.as_str()
        } else if call {
            "call"
        } else {
            "main"
        };
        let size = std::env::var("ZC_SHOT_SIZE").map_or(String::new(), |s| format!("-{s}"));
        let path = out.join(format!("design-{name}{size}.png"));
        let options = eframe::NativeOptions {
            // ZC_SHOT_WIDE: wide enough for the toolbar's words.
            viewport: egui::ViewportBuilder::default().with_inner_size(
                // ZC_SHOT_SIZE=1536x816: a window of that size.
                if let Ok(s) = std::env::var("ZC_SHOT_SIZE") {
                    let (w, h) = s.split_once('x').unwrap();
                    [w.parse().unwrap(), h.parse().unwrap()]
                } else if std::env::var("ZC_SHOT_WIDE").is_ok() {
                    [1184.0, 998.0]
                } else {
                    OPEN_SIZE
                },
            ),
            event_loop_builder: Some(Box::new(|b| {
                b.with_any_thread(true);
            })),
            ..Default::default()
        };
        let data = dir.path().to_path_buf();
        eframe::run_native(
            "ZeroCukru design shot",
            options,
            Box::new(move |cc| {
                theme::apply(&cc.egui_ctx);
                let args = Args {
                    data,
                    local: true,
                    restore: None,
                    replace: None,
                    tray: false,
                };
                Ok(Box::new(Shot {
                    gui: Gui::new(cc.egui_ctx.clone(), args),
                    frames: 0,
                    out: path,
                    call,
                    settings,
                    tv,
                    live,
                    faces: Vec::new(),
                    done: Default::default(),
                }))
            }),
        )
        .unwrap();
    }

    /// Draws the README's logo (docs/logo.png), as the app's own title does,
    /// into ZC_SHOT_DIR.
    #[test]
    #[ignore]
    fn readme_logo() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        const SIZE: Vec2 = Vec2::new(520.0, 124.0);
        struct Logo(u32, std::path::PathBuf);
        impl eframe::App for Logo {
            fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
                let ctx = ui.ctx().clone();
                ctx.set_pixels_per_point(2.0);
                let all = ctx.content_rect();
                ui.painter().rect_filled(all, 0.0, theme::INK);
                let mut inner = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_min_size(all.min, SIZE).shrink(20.0)),
                );
                let drawn = inner.horizontal(|ui| {
                    theme::logo(ui, 84.0);
                    ui.add_space(6.0);
                    theme::masthead_title(ui, 48.0, true);
                });
                self.0 += 1;
                if self.0 == 20 {
                    let size = drawn.response.rect.max.to_vec2() + Vec2::splat(20.0);
                    let out = self.1.clone();
                    let shot = egui::ScreenshotCallback::new(move |img| {
                        let (w, h) = ((size.x * 2.0) as usize, (size.y * 2.0) as usize);
                        assert!(img.width() >= w && img.height() >= h, "the logo is cut");
                        let r = 24.0f32;
                        // Rounded corners, clear outside.
                        let logo = image::RgbaImage::from_fn(w as u32, h as u32, |x, y| {
                            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                            let dx = (r - px).max(px - (w as f32 - r)).max(0.0);
                            let dy = (r - py).max(py - (h as f32 - r)).max(0.0);
                            let clear = (r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                            let [cr, cg, cb, _] = img[(x as usize, y as usize)].to_array();
                            image::Rgba([cr, cg, cb, (clear * 255.0) as u8])
                        });
                        // 70 %, scaled at the end: the can itself is only
                        // drawn in whole steps and would come out too small.
                        let (w, h) = (w as u32 * 7 / 10, h as u32 * 7 / 10);
                        let smooth = image::imageops::FilterType::Lanczos3;
                        let logo = image::imageops::resize(&logo, w, h, smooth);
                        logo.save(&out).unwrap();
                    });
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(shot));
                }
                if self.0 > 40 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ctx.request_repaint();
            }
        }
        let out = std::path::PathBuf::from(std::env::var("ZC_SHOT_DIR").unwrap()).join("logo.png");
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size(SIZE * 2.0),
            event_loop_builder: Some(Box::new(|b| {
                b.with_any_thread(true);
            })),
            ..Default::default()
        };
        eframe::run_native(
            "ZeroCukru logo",
            options,
            Box::new(move |cc| {
                theme::apply(&cc.egui_ctx);
                Ok(Box::new(Logo(0, out)))
            }),
        )
        .unwrap();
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
            tray: false,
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
            right.width() <= 1280.0 - CHAT_MIN + 1.0,
            "stage grew to {}",
            right.width()
        );
    }

    /// A GIF goes inline in the chat (its frames are asked for), never to
    /// the player, which takes only music and video.
    /// Off for new accounts and after an update; a choice made since stays.
    #[test]
    fn lan_games_start_switched_off() {
        assert!(!lan_wanted(""));
        assert!(!lan_wanted("tray=on\nlan=on\ninvite=0\n"));
        assert!(!lan_wanted("langames=off\n"));
        let dir = tempfile::tempdir().unwrap();
        let args = Args {
            data: dir.path().to_path_buf(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(egui::Context::default(), args);
        assert!(!gui.lan);
        for on in [true, false] {
            gui.set_lan(on);
            let saved = std::fs::read_to_string(gui.data_dir.join(WINDOW_PREFS)).unwrap();
            assert_eq!(lan_wanted(&saved), on);
        }
    }

    #[test]
    fn a_seek_restarts_the_decoder_at_that_offset() {
        use std::sync::atomic::Ordering::Relaxed;
        assert!(ffmpeg_seek_args(0).is_empty());
        assert_eq!(ffmpeg_seek_args(83_250), ["-ss", "83.250"]);
        assert_eq!(ffmpeg_seek_args(5_007), ["-ss", "5.007"]);
        let dir = tempfile::tempdir().unwrap();
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(egui::Context::default(), args);
        gui.file_video_id = Some("ab".repeat(32));
        assert_eq!(gui.file_video_progress.seek_ms.load(Relaxed), NO_SEEK);
        gui.file_video_progress.ended.store(true, Relaxed);
        gui.file_video_paused.store(true, Relaxed);
        gui.seek_file(true, 42_000);
        // The worker is asked for that place; seeking from the end plays on.
        assert_eq!(gui.file_video_progress.seek_ms.load(Relaxed), 42_000);
        assert_eq!(gui.file_video_progress.pos_ms.load(Relaxed), 42_000);
        assert!(!gui.file_video_progress.ended.load(Relaxed));
        assert!(!gui.file_video_paused.load(Relaxed));
    }

    #[test]
    fn a_copied_invite_is_offered_once_and_never_our_own() {
        let dir = tempfile::tempdir().unwrap();
        let args = || Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(egui::Context::default(), args());
        let me = zc_core::Identity::generate().unwrap();
        gui.snapshot.my_id = me.peer_id().to_string();
        let offers = |gui: &mut Gui, text: &str| {
            gui.offer_invite_in(text);
            match gui.dialog.take() {
                Some(Dialog::Join { ticket, copied }) => copied.then_some(ticket),
                _ => None,
            }
        };
        let code = zc_core::code::generate().unwrap();
        let message = invite_message(&code);
        // Some other thing's code, in words that aren't ours.
        assert_eq!(offers(&mut gui, &format!("your key: {code}")), None);
        assert_eq!(offers(&mut gui, &message), Some(code.clone()));
        assert_eq!(offers(&mut gui, &message), None, "once");
        let mut gui = Gui::new(egui::Context::default(), args());
        gui.snapshot.my_id = me.peer_id().to_string();
        assert_eq!(offers(&mut gui, &code), None, "nor after a restart");

        let mine = zc_core::code::generate().unwrap();
        gui.snapshot.codes = vec![mine.clone()];
        assert_eq!(offers(&mut gui, &invite_message(&mine)), None);
        let long = |by: &zc_core::Identity| {
            let g = zc_core::GroupId([1; 16]);
            let until = zerocukru::app::now() + 60;
            let inv = zc_core::invite::create(by, g, [2; 16], until, vec![0; 40]).unwrap();
            zc_core::invite::encode(&inv).unwrap()
        };
        assert_eq!(offers(&mut gui, &long(&me)), None);
        let theirs = long(&zc_core::Identity::generate().unwrap());
        assert_eq!(offers(&mut gui, &theirs), Some(theirs.clone()));
    }

    #[test]
    fn the_smallest_window_fits_the_screen() {
        let on = |w, h| smallest(Vec2::new(w, h));
        assert_eq!(on(1920.0, 1032.0), Vec2::new(960.0, 816.0));
        // 1080p laptops at 125, 150 and 175%.
        assert_eq!(on(1536.0, 816.0), Vec2::new(960.0, 816.0));
        assert_eq!(on(1280.0, 672.0), Vec2::new(960.0, 672.0));
        assert_eq!(on(1097.1, 569.1), Vec2::new(960.0, 569.0));
        assert_eq!(on(800.0, 400.0), Vec2::from(MIN_SIZE));
        // At the lock the picture has the stage's whole width, and no less
        // would do. 112 is the toolbar, the status bar and the margins.
        let stage_w = LOCK_SIZE[0] - 12.0 - CHAT_MIN - STAGE_X;
        let picture_w = |window_h: f32| {
            let full = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(stage_w, window_h - 112.0));
            let bottom = stage_rows(full).1;
            (bottom.height() - TV_CHROME_H - TV_CONTROLS_H) * 16.0 / 9.0
        };
        let whole = stage_w - 24.0;
        assert!(picture_w(LOCK_SIZE[1]) >= whole);
        assert!(picture_w(LOCK_SIZE[1] - 1.0) < whole);
        assert!(picture_w(OPEN_SIZE[1]) >= whole);
    }

    #[test]
    fn a_burst_of_messages_makes_one_sound() {
        let t = std::time::Instant::now();
        let s = Duration::from_secs;
        let mut b = Burst::default();
        assert!(b.hit(t), "the first one plays");
        assert!(!b.hit(t + s(1)));
        assert!(!b.hit(t + s(3)), "still within 3 s of the last one");
        assert!(!b.hit(t + s(5)), "the burst keeps extending");
        assert!(b.hit(t + s(9)), "after a quiet gap it plays again");
    }

    #[test]
    fn a_gif_message_takes_the_inline_path() {
        assert!(is_previewable_image("anim.GIF"));
        assert!(!is_previewable_video("anim.gif") && !is_previewable_audio("anim.gif"));
        let ctx = egui::Context::default();
        let msg = MessageView {
            id: "m".into(),
            author_id: "x".into(),
            edited: false,
            author: "x".into(),
            mine: false,
            text: "anim.gif (10 KB)".into(),
            file: Some(zerocukru::app::FileView {
                id: "ab".repeat(32),
                name: "anim.gif".into(),
                state: zerocukru::app::FileState::Ready,
            }),
            sent_unix: zerocukru::app::now(),
            archived: false,
        };
        let thumbs = std::collections::HashMap::new();
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            action = Gui::message_body(ui, &msg, false, &thumbs, 1.0);
        });
        out.textures_delta.clear();
        assert!(matches!(action, Some(MessageAction::LoadThumb(_))));
    }

    /// OFF on the remote closes everything at once: every stream, every
    /// pop-out window and any file open over the window.
    #[test]
    fn off_closes_every_stream_and_pop_out() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(ctx, args);
        gui.snapshot.watches = vec![
            ("alice".into(), "alice-id".into()),
            ("bob".into(), "bob-id".into()),
        ];
        gui.pips = vec!["alice-id".into()];
        // The TV shows the first stream that isn't popped out.
        assert_eq!(gui.tv_stream().map(|w| w.1).as_deref(), Some("bob-id"));
        gui.file_video = Some("clip.mp4".into());
        gui.tv_off = false;
        gui.set_power(true);
        assert!(gui.tv_off && gui.pips.is_empty() && gui.file_video.is_none());
        assert_eq!(gui.last_command.as_deref(), Some("/unwatch"));
    }

    #[test]
    fn several_streams_of_one_member_are_channels_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(egui::Context::default(), args);
        let mut cago = member("Cago", false);
        cago.streams.push(stream("Cago", 1, "Camera"));
        gui.snapshot.members = vec![member("tim", true), member("alice", false), cago];
        gui.snapshot.in_call = true;
        gui.snapshot.sharing = vec![stream("tim", 2, "Chrome")];
        assert_eq!(gui.channel_of("Cago-id/1").as_deref(), Some("CH 3/4"));
        assert_eq!(gui.channel_of("tim-id/2").as_deref(), Some("CH 4/4 ME"));
        let ids: Vec<&str> = gui.on_air().iter().map(|s| s.id.as_str()).collect();
        // The earliest first; Cago's camera started last.
        assert_eq!(ids.last(), Some(&"Cago-id/1"));
        assert_eq!(ids.len(), 3);
        // CH up goes through all four and round again, ours included. The
        // app does what it's told: one stream watched beside the pop-outs.
        let mut round = vec![];
        for _ in 0..5 {
            gui.change_channel(1);
            let on = gui.tv_id().unwrap();
            let own = on.starts_with("tim");
            assert_eq!(gui.tv_own().is_some(), own);
            gui.snapshot.watches = if own {
                vec![]
            } else {
                vec![(on.clone(), on.clone())]
            };
            round.push(on);
        }
        let mut sorted = round[..4].to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 4, "a channel was skipped: {round:?}");
        assert_eq!(round[0], round[4]);
        // A popped-out stream is a channel too, and plays on when left.
        gui.tv = Some("Cago-id".into());
        gui.pips = vec!["Cago-id".into()];
        gui.snapshot.watches = vec![("Cago".into(), "Cago-id".into())];
        gui.last_command = None;
        gui.tune("tim-id/2".into());
        assert_eq!(gui.last_command, None);
        gui.tune("Cago-id".into());
        assert_eq!(gui.last_command, None);
        assert_eq!(gui.tv_id().as_deref(), Some("Cago-id"));
    }

    /// In full screen the remote is there, can be dragged and pressed, stays
    /// on screen, and goes see-through when left alone.
    #[test]
    fn the_remote_works_in_full_screen() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.tv_off = false;
        gui.fullscreen = true;
        gui.snapshot = Snapshot {
            me: "tim".into(),
            groups: vec![GroupView {
                name: "cool kids".into(),
                members: 2,
            }],
            current: Some(0),
            members: vec![member("alice", false), member("tim", true)],
            watching: Some(("alice".into(), "alice-id".into())),
            sharing: vec![stream("tim", 1, "Camera")],
            in_call: true,
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let run = |gui: &mut Gui, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| gui.fullscreen_ui(ui));
            out.textures_delta.clear();
        };
        let to = egui::Event::PointerMoved;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        run(&mut gui, vec![]);
        run(&mut gui, vec![]);
        let start = gui.remote_rect;
        assert!(start.is_positive() && screen.contains_rect(start));

        // Dragged far past the top left corner, it stops at the edge, and
        // comes straight back from there.
        let grip = start.center_top() + Vec2::new(0.0, 6.0);
        run(&mut gui, vec![to(grip)]);
        run(&mut gui, vec![button(grip, true)]);
        for p in [egui::pos2(900.0, 500.0), egui::pos2(-900.0, -900.0)] {
            run(&mut gui, vec![to(p)]);
        }
        run(&mut gui, vec![]);
        let edge = gui.remote_rect;
        assert!(screen.contains_rect(edge) && edge.left() < 5.0, "{edge:?}");
        run(&mut gui, vec![to(egui::pos2(-500.0, -500.0))]);
        run(&mut gui, vec![button(egui::pos2(-500.0, -500.0), false)]);
        run(&mut gui, vec![]);
        let r = gui.remote_rect;
        assert!(r.left() > 300.0, "it wandered out of sight: {r:?}");

        // CH up: over to our own stream, still in full screen.
        let up = egui::pos2(r.center().x, r.min.y + 128.0 * 1.15 - 39.0);
        run(&mut gui, vec![to(up)]);
        run(&mut gui, vec![button(up, true)]);
        run(&mut gui, vec![button(up, false)]);
        assert_eq!(gui.last_command.as_deref(), Some("/unwatch alice-id"));
        gui.snapshot.watching = None;
        run(&mut gui, vec![]);
        assert_eq!(gui.tv_id().as_deref(), Some("tim-id/1"));
        assert!(gui.fullscreen);

        // Left alone it goes away, even under the pointer, and its keys
        // with it. Any movement brings it back.
        let there = || {
            ctx.memory(|m| {
                m.areas().is_visible(&egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::unique("remote"),
                ))
            })
        };
        run(&mut gui, vec![to(up)]);
        assert!(there());
        gui.remote_used -= remote::REMOTE_IDLE;
        for _ in 0..60 {
            run(&mut gui, vec![]);
        }
        assert!(!there());
        run(&mut gui, vec![to(egui::pos2(1900.0, 20.0))]);
        run(&mut gui, vec![]);
        assert!(there());

        // OFF leaves full screen.
        let off = egui::pos2(r.center().x - 28.0, r.min.y + 43.0 * 1.15);
        run(&mut gui, vec![to(off)]);
        run(&mut gui, vec![button(off, true)]);
        run(&mut gui, vec![button(off, false)]);
        run(&mut gui, vec![]);
        assert!(gui.tv_off && !gui.fullscreen);
    }

    /// With a stream on the TV, everything drawn has a real place, from the
    /// very first frame on.
    #[test]
    fn the_tv_draws_only_real_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        gui.tv_off = false;
        gui.snapshot = Snapshot {
            me: "tim".into(),
            groups: vec![GroupView {
                name: "cool kids".into(),
                members: 2,
            }],
            current: Some(0),
            members: vec![member("alice", false), member("tim", true)],
            watching: Some(("alice".into(), "alice-id".into())),
            in_call: true,
            ..Default::default()
        };
        let picture = egui::ColorImage::filled([1280, 720], Color32::WHITE);
        gui.test_video = Some(ctx.load_texture("test", picture, TextureOptions::LINEAR));
        for n in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(1184.0, 998.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                gui.main_layout(ui);
            });
            out.textures_delta.clear();
            for s in &out.shapes {
                // Empty text has no bounds; that's fine.
                if !matches!(s.shape, egui::Shape::Text(_)) {
                    let r = s.shape.visual_bounding_rect();
                    assert!(!r.any_nan(), "frame {n}: {:?}", s.shape);
                }
            }
            let _ = ctx.tessellate(out.shapes, 1.0);
        }
    }

    #[test]
    fn an_update_waits_for_unsent_text() {
        let dir = tempfile::tempdir().unwrap();
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(egui::Context::default(), args);
        assert!(!gui.unsent());
        gui.input = "half a mess".into();
        assert!(gui.unsent());
        gui.input = " ".into();
        assert!(!gui.unsent());
        let ctx = egui::Context::default();
        gui.pasted.add_files(&ctx, vec!["C:/a.txt".into()]);
        assert!(gui.unsent(), "a pasted file isn't sent yet");
    }

    /// Enter in the message box, and only that, sends what was pasted.
    #[test]
    fn enter_sends_what_was_pasted_and_escape_takes_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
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
        let run = |gui: &mut Gui, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(1280.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                gui.main_layout(ui);
            });
            out.textures_delta.clear();
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let press = |down: bool| egui::Event::PointerButton {
            pos: egui::pos2(1050.0, 748.0),
            button: egui::PointerButton::Primary,
            pressed: down,
            modifiers: Default::default(),
        };
        let paste = |gui: &mut Gui| {
            gui.last_command = None;
            gui.pasted.add_files(&ctx, vec!["C:/a.txt".into()]);
            for _ in 0..5 {
                run(gui, vec![]);
            }
            assert_eq!(gui.last_command, None, "sent without asking");
        };
        // Picked with the attach button: waits, and Enter sends it without a
        // click into the message box.
        run(&mut gui, vec![]);
        assert!(!ctx.egui_wants_keyboard_input());
        gui.last_command = None;
        gui.pasted.picker(&ctx)("C:/b.txt".into());
        for _ in 0..5 {
            run(&mut gui, vec![]);
        }
        assert!(!gui.pasted.is_empty());
        assert_eq!(gui.last_command, None, "sent without asking");
        run(&mut gui, vec![key(Key::Enter)]);
        run(&mut gui, vec![]);
        assert_eq!(gui.last_command.as_deref(), Some("/file C:/b.txt"));
        assert!(gui.pasted.is_empty());
        gui.last_command = None;

        // Into the message box.
        run(&mut gui, vec![]);
        run(
            &mut gui,
            vec![egui::Event::PointerMoved(egui::pos2(1050.0, 748.0))],
        );
        run(&mut gui, vec![press(true)]);
        run(&mut gui, vec![press(false)]);
        assert!(ctx.egui_wants_keyboard_input(), "missed the message box");

        paste(&mut gui);
        run(&mut gui, vec![key(Key::Escape)]);
        run(&mut gui, vec![]);
        assert!(gui.pasted.is_empty());
        assert_eq!(gui.last_command, None);

        paste(&mut gui);
        run(&mut gui, vec![key(Key::Enter)]);
        run(&mut gui, vec![]);
        assert_eq!(gui.last_command.as_deref(), Some("/file C:/a.txt"));
        assert!(gui.pasted.is_empty());
    }

    #[test]
    fn channel_keys_go_round_the_streams() {
        let ids: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(next_stream(&ids, None, 1), Some(0));
        assert_eq!(next_stream(&ids, None, -1), Some(2));
        assert_eq!(next_stream(&ids, Some("c"), 1), Some(0));
        assert_eq!(next_stream(&ids, Some("a"), -1), Some(2));
        assert_eq!(next_stream(&[], None, 1), None);
    }

    /// The stage, the chat and their margins fit the window at every size.
    #[test]
    fn chat_column_fits_inside_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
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
            members: vec![member("tim", true)],
            messages: [
                "https://example.com/a/very/long/link/that/has/no/spaces/at/all/in/it/1234567890",
                "short",
                "a long long long sentence that needs to wrap around the column for sure yes",
            ]
            .iter()
            .map(|t| MessageView {
                id: t.to_string(),
                author_id: "x".into(),
                edited: false,
                author: "x".into(),
                mine: t.len() == 5,
                text: t.to_string(),
                file: None,
                sent_unix: zerocukru::app::now(),
                archived: false,
            })
            .chain([MessageView {
                id: "f".into(),
                author_id: "x".into(),
                edited: false,
                author: "x".into(),
                mine: true,
                text: "HoLMM.mov (70.5 MB)".into(),
                file: Some(zerocukru::app::FileView {
                    id: "f".into(),
                    name: "HoLMM.mov".into(),
                    state: zerocukru::app::FileState::Ready,
                }),
                sent_unix: zerocukru::app::now(),
                archived: false,
            }])
            .collect(),
            ..Default::default()
        };
        for (w, h) in [
            (996.0, 880.0),
            (1100.0, 900.0),
            (1280.0, 800.0),
            (1920.0, 1080.0),
        ] {
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(w, h))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    gui.main_layout(ui);
                });
                out.textures_delta.clear();
            }
            assert!(
                gui.chat_rect.right() <= w - 11.0,
                "{w}x{h}: chat ends at {} past the window",
                gui.chat_rect.right()
            );
            eprintln!("{w}x{h}: chat {:?}", gui.chat_rect);
            // The player's keys: right to left in the order asked for, all
            // inside the window and as big as the toolbar's.
            let at = |k| gui.player_keys[k];
            for row in [
                vec!["Power", "CH+", "CH-"],
                vec!["Mute", "VOL+", "VOL-", "Info"],
            ] {
                for pair in row.windows(2) {
                    assert!(at(pair[1]).right() <= at(pair[0]).left(), "{pair:?} at {w}");
                }
                for k in row {
                    assert!(at(k).left() >= 0.0 && at(k).right() <= w && at(k).bottom() <= h);
                    assert!(at(k).height() >= 24.0, "{k} is cut: {:?}", at(k));
                }
            }
            assert!(at("Mute").top() > at("Power").bottom() + 100.0);
            assert_eq!(at("Info").top(), at("Mute").top());
            // The place INFO had beside power stays free.
            let gap = at("Power").left() - at("CH+").right();
            assert!(gap >= at("Power").width(), "gap {gap}");
        }
    }

    /// A lit key on the remote starts watching that member.
    #[test]
    fn remote_power_and_group_button_answer() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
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
            watching: Some(("alice".into(), "alice-id".into())),
            in_call: true,
            ..Default::default()
        };
        let _ = frame(&ctx, &mut gui);
        let _ = frame(&ctx, &mut gui);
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
        let hover = |p: egui::Pos2| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            )),
            events: vec![egui::Event::PointerMoved(p)],
            ..Default::default()
        };
        let run = |gui: &mut Gui, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                gui.main_layout(ui);
            });
            out.textures_delta.clear();
        };
        // As a mouse does: get there, press, let go.
        let click = |gui: &mut Gui, p: egui::Pos2| {
            run(gui, hover(p));
            run(gui, at(p, true));
            run(gui, at(p, false));
        };
        let key = |gui: &Gui, k| gui.player_keys[k].center();
        let info = key(&gui, "Info");
        click(&mut gui, info);
        assert!(gui.diagnostics, "INFO did nothing");
        // CH up with alice the only stream: already on, nothing to change.
        gui.last_command = None;
        let up = key(&gui, "CH+");
        click(&mut gui, up);
        assert_eq!(gui.last_command, None);
        gui.tv_off = false;
        gui.diagnostics = false;
        run(&mut gui, hover(up));
        // Full screen, on the picture's top right corner: it doesn't count
        // as a click on the stream.
        let full = gui.player_keys["Full screen"];
        let power = gui.player_keys["Power"];
        assert!(full.top() > power.bottom() && full.top() < power.bottom() + 40.0);
        // The picture is in the frame's middle when the window is short.
        let middle = (gui.player_keys["Info"].left() + power.right()) / 2.0;
        assert!(full.left() > middle + 100.0 && full.right() <= power.right());
        click(&mut gui, full.center());
        assert!(gui.fullscreen, "full screen did nothing");
        assert!(gui.pips.is_empty());
        gui.fullscreen = false;
        // OFF powers off and stops watching.
        gui.last_command = None;
        let power = key(&gui, "Power");
        click(&mut gui, power);
        assert!(gui.tv_off, "OFF did nothing");
        assert_eq!(gui.last_command.as_deref(), Some("/unwatch"));
        // ON with nothing watched tunes the first transmission.
        gui.snapshot.watching = None;
        gui.last_command = None;
        click(&mut gui, power);
        assert!(!gui.tv_off, "ON did nothing");
        assert_eq!(gui.last_command.as_deref(), Some("/watch alice-id"));
        // Switching on flips the picture; the volume's number must not.
        assert!(gui.flipped.is_some());
        // The channel it tuned flips it once more.
        run(&mut gui, hover(power));
        gui.flipped = None;
        gui.show_osd("VOL 90%".into());
        run(&mut gui, hover(power));
        assert!(gui.flipped.is_none(), "volume plays the channel effect");
        // The group's name opens the group list.
        assert!(!gui.groups_open);
        let mut opened = false;
        // The chat, and its header, is on the right. Stay below the
        // toolbar: Refresh there would restart the test runner.
        'name: for y in (70..160).step_by(6) {
            for x in (880..1270).step_by(10) {
                click(&mut gui, egui::pos2(x as f32, y as f32));
                if gui.groups_open {
                    opened = true;
                    break 'name;
                }
            }
        }
        assert!(opened, "the group name doesn't open the list");
    }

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
            tray: false,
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
            in_call: true,
            ..Default::default()
        };
        let _ = frame(&ctx, &mut gui);
        let _ = frame(&ctx, &mut gui);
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
        let hover = |p: egui::Pos2| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            )),
            events: vec![egui::Event::PointerMoved(p)],
            ..Default::default()
        };
        let run = |gui: &mut Gui, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                gui.main_layout(ui);
            });
            out.textures_delta.clear();
        };
        let area = gui.player_keys["Power"];
        let mut y = area.top();
        while y < area.bottom() {
            let mut x = area.left();
            while x < area.right() {
                gui.last_command = None;
                let p = egui::pos2(x, y);
                run(&mut gui, hover(p));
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
            "no click on the power key watched"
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
            tray: false,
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
                id: "m1".into(),
                author_id: "alice-id".into(),
                edited: false,
                author: "alice".into(),
                mine: false,
                text: "hi".into(),
                file: None,
                sent_unix: zerocukru::app::now(),
                archived: false,
            }],
            in_call: true,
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
        let hover = |p: egui::Pos2| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events: vec![egui::Event::PointerMoved(p)],
            ..Default::default()
        };
        let run = |gui: &mut Gui, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                right.set(gui.main_layout(ui));
                gui.dialogs(&ui.ctx().clone());
                gui.pip_windows(&ui.ctx().clone());
                gui.file_drop(ui);
            });
            out.textures_delta.clear();
        };
        run(&mut gui, at(egui::pos2(1.0, 1.0), false));
        run(&mut gui, at(egui::pos2(1.0, 1.0), false));
        let right = right.get();
        let mut hits = vec![];
        let area = gui.player_keys["Power"];
        let mut y = area.top();
        while y < area.bottom() {
            let mut x = area.left();
            while x < area.right() {
                gui.last_command = None;
                let p = egui::pos2(x, y);
                run(&mut gui, hover(p));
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
            "no click reached Watch (right panel {right:?}, power key {area:?})"
        );
    }
}

/// Looks for crashes: random people, streams, texts, window sizes, clicks
/// and keys on the whole window.
#[cfg(test)]
mod crash_hunt {
    use super::tests::member;
    use super::*;
    use zerocukru::app::{ChannelView, FileState, FileView, GroupView};

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn yes(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }
        fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
            &of[self.below(of.len())]
        }
    }

    const TEXTS: [&str; 16] = [
        "",
        " ",
        "hi",
        "эра вайба",
        "👨‍👩‍👧‍👦🇵🇱🏴󠁧󠁢󠁥󠁮󠁧󠁿",
        "\u{202E}drawkcab\u{202C}",
        "ゼロツクル",
        "a\u{300}\u{301}\u{302}\u{303}\u{304}\u{305}",
        "[label](https://example.com/я) [x](http://) [](",
        "https://youtu.be/p0AbgaYpLTA, (www.a.co) http://[::1]/ж",
        "[[[[](((](http",
        "«[ж](https://ж.рф)»",
        "```\ncode\n```\n\n\n",
        "\u{0}\u{7}\t\u{FEFF}\u{200B}",
        "שלום مرحبا",
        "|| spoiler || *b* _i_ ~s~ `c` ** __",
    ];

    fn text(r: &mut Rng) -> String {
        let one = r.pick(&TEXTS).to_string();
        match r.below(12) {
            0 => one.repeat(120),
            1 => format!("{one}{}", r.pick(&TEXTS)),
            2 => "W".repeat(r.below(900)),
            _ => one,
        }
    }

    fn snapshot(r: &mut Rng) -> Snapshot {
        let mut members = vec![member("tim", true)];
        for i in 0..r.below(7) {
            let mut m = member(&format!("m{i}"), false);
            m.name = text(r);
            m.online = r.yes(60);
            m.in_voice = r.yes(60);
            m.admin = r.yes(30);
            m.listening = r.yes(20);
            let base = m.streams[0].clone();
            m.streams = (0..r.below(4) as u8)
                .map(|n| {
                    let mut s = base.clone();
                    if n > 0 {
                        s.id = format!("m{i}-id/{n}");
                    }
                    s.slot = n;
                    s.name = r.yes(70).then(|| text(r));
                    s.viewers = r.below(4) as _;
                    s
                })
                .collect();
            members.push(m);
        }
        if r.yes(30) {
            let s = member("x", false).streams.remove(0);
            members[0].streams = vec![s];
        }
        let live: Vec<(String, String)> = members
            .iter()
            .filter(|m| !m.me)
            .flat_map(|m| m.streams.iter().map(|s| (m.name.clone(), s.id.clone())))
            .collect();
        let watches: Vec<_> = live.iter().filter(|_| r.yes(40)).cloned().collect();
        let sharing = if r.yes(50) {
            members[0].streams.clone()
        } else {
            vec![]
        };
        let channels = (0..r.below(6))
            .map(|i| ChannelView {
                name: text(r),
                number: i as _,
                current: i == 0,
            })
            .collect();
        let messages = (0..r.below(25))
            .map(|i| MessageView {
                id: format!("{:064x}", i),
                author_id: format!("m{}-id", r.below(4)),
                edited: r.yes(20),
                author: text(r),
                mine: r.yes(40),
                text: text(r),
                file: r.yes(30).then(|| FileView {
                    id: format!("{:064x}", r.below(9)),
                    name: format!(
                        "{}{}",
                        text(r),
                        r.pick(&[".png", ".mov", ".mp3", ".gif", "", ".зип"])
                    ),
                    state: if r.yes(50) {
                        FileState::Ready
                    } else {
                        FileState::Available
                    },
                }),
                sent_unix: *r.pick(&[
                    0,
                    1,
                    zerocukru::app::now(),
                    u64::MAX,
                    i64::MAX as u64,
                    4_000_000_000,
                ]),
                archived: r.yes(20),
            })
            .collect();
        let groups: Vec<_> = (0..r.below(4))
            .map(|_| GroupView {
                name: text(r),
                members: r.below(9),
            })
            .collect();
        Snapshot {
            me: text(r),
            current: (!groups.is_empty()).then(|| r.below(groups.len())),
            groups,
            members,
            watching: watches.first().cloned(),
            watches,
            sharing,
            channels,
            messages,
            in_call: r.yes(60),
            admin: r.yes(50),
            creator: r.yes(50),
            ..Default::default()
        }
    }

    fn hunt(seed: u64, steps: usize) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let args = Args {
            data: dir.path().into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = Screen::Main;
        let mut frame = eframe::Frame::_new_kittest();
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let img = egui::ColorImage::filled([64, 36], Color32::RED);
        gui.test_video = Some(ctx.load_texture("t", img, TextureOptions::LINEAR));
        let mut size = Vec2::new(1000.0, 1000.0);
        let mut at = egui::Pos2::new(500.0, 500.0);
        let mut time = 0.0;
        for step in 0..steps {
            if step % 12 == 0 {
                gui.snapshot = snapshot(&mut r);
            }
            if r.yes(4) {
                // Below the smallest window egui's own checks, which only
                // test builds have, object to what doesn't fit.
                let sizes = [
                    MIN_SIZE.into(),
                    Vec2::new(3840.0, 2160.0),
                    Vec2::new(1920.0, 1040.0),
                    Vec2::new(1100.0, 1900.0),
                    Vec2::new(300.0, 200.0),
                    Vec2::new(1.0, 1.0),
                    Vec2::ZERO,
                ];
                let any = if cfg!(debug_assertions) {
                    4
                } else {
                    sizes.len()
                };
                size = sizes[r.below(any)];
            }
            match r.below(60) {
                0 => gui.fullscreen = !gui.fullscreen,
                1 => gui.show_osd(text(&mut r)),
                2 => gui.input = text(&mut r),
                3 => {
                    gui.dialog = Some(Dialog::Confirm {
                        title: "t",
                        text: text(&mut r),
                        command: "/x".into(),
                        button: "b",
                    })
                }
                4 => {
                    gui.dialog = Some(Dialog::Ticket {
                        code: r.yes(2).then(|| text(&mut r)),
                        ticket: text(&mut r),
                    })
                }
                5 => gui.dialog = None,
                6 => {
                    let n = r.below(4);
                    let ids: Vec<String> = gui
                        .snapshot
                        .watches
                        .iter()
                        .take(n)
                        .map(|w| w.1.clone())
                        .collect();
                    gui.pips = ids.iter().map(|i| i.as_str().into()).collect();
                }
                7 => gui.diagnostics = !gui.diagnostics,
                8 => gui.tv = gui.snapshot.watches.last().map(|w| w.1.clone()),
                9 => gui.tv_off = !gui.tv_off,
                10 => gui.lightbox = Some(format!("{:064x}", r.below(9))),
                11 => {
                    let one = gui
                        .snapshot
                        .messages
                        .first()
                        .map(|m| (m.id.clone(), m.text.clone()));
                    gui.editing = one.map(|(id, t)| (id, t, true));
                }
                // Settings are only looked at: their switches change the PC.
                12 => gui.tab = Tab::Settings,
                13 => gui.tab = Tab::Chat,
                _ => {}
            }
            let mut events = vec![];
            if r.yes(50) {
                at = egui::pos2(
                    r.below(size.x as usize + 40) as f32,
                    r.below(size.y as usize + 40) as f32,
                );
                events.push(egui::Event::PointerMoved(at));
            }
            let button = *r.pick(&[
                egui::PointerButton::Primary,
                egui::PointerButton::Primary,
                egui::PointerButton::Secondary,
            ]);
            let down = r.yes(50);
            if gui.tab != Tab::Settings
                && ctx.animate_bool(egui::Id::unique("settings-slide"), false) == 0.0
            {
                events.push(egui::Event::PointerButton {
                    pos: at,
                    button,
                    pressed: down,
                    modifiers: Default::default(),
                });
                if r.yes(15) {
                    events.push(egui::Event::Text(text(&mut r)));
                }
                if r.yes(15) {
                    let key = *r.pick(&[
                        egui::Key::Enter,
                        egui::Key::Escape,
                        egui::Key::Tab,
                        egui::Key::Backspace,
                        egui::Key::ArrowUp,
                        egui::Key::ArrowLeft,
                        egui::Key::A,
                        egui::Key::X,
                    ]);
                    let modifiers = if r.yes(30) {
                        egui::Modifiers::COMMAND
                    } else {
                        Default::default()
                    };
                    events.push(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    });
                }
            }
            time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| eframe::App::ui(&mut gui, ui, &mut frame));
            out.textures_delta.clear();
            let _ = ctx.tessellate(out.shapes, 1.0);
        }
    }

    #[test]
    fn nothing_random_brings_the_window_down() {
        let (from, seeds, steps) = std::env::var("ZC_HUNT").ok().map_or((1, 4, 250), |v| {
            let n: Vec<u64> = v.split(',').map(|n| n.parse().unwrap()).collect();
            (n[0], n[1], n[2] as usize)
        });
        let bad: Vec<u64> = std::thread::scope(|s| {
            let all: Vec<_> = (from..from + seeds)
                .map(|n| (n, s.spawn(move || hunt(n, steps))))
                .collect();
            all.into_iter()
                .filter_map(|(n, t)| t.join().is_err().then_some(n))
                .collect()
        });
        assert!(bad.is_empty(), "crashed with seeds {bad:?}");
    }
}
