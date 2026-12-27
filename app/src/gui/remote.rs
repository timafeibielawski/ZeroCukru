//! The remote control, and the pop-out windows it works on. In the main
//! window its keys are on the player's frame. In full screen it floats over
//! the picture. With the main window minimised or in the tray and a stream
//! popped out, it is a small window of its own on the desktop.
//!
//! While the main window is out of sight, the pop-outs and that window draw
//! by themselves ("deferred" viewports): drawn as part of it they would get
//! ten pictures a second. They take turns, see [`Rounds`].

use std::collections::HashMap;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, Frame, Rect, Sense, Stroke, TextureHandle, Vec2, ViewportCommand, ViewportId,
};
use zc_platform::tray;
use zerocukru::media::{MAX_WATCHES, MediaShared};

use super::theme::{self, icon};
use super::{CHANNEL_OSD, Gui, draw_fitted, next_stream, paint_watermark, stats_body, upload};

/// How long the remote stays solid after its last use.
pub(super) const REMOTE_IDLE: Duration = Duration::from_secs(3);
const WIDTH: f32 = 132.0;
const PAD: f32 = 112.0;
/// 15% taller than its first shape: the keys and gaps stretch, the pad
/// stays round.
const STRETCH: f32 = 1.15;
const HEIGHT: f32 = (30.0 + 26.0 + 16.0 + PAD + 22.0) * STRETCH;
/// The floating remote's window title, to find the window by.
const TITLE: &str = "ZeroCukru remote";
/// How long a pop-out waits for the channel it was changed to.
const TUNING: Duration = Duration::from_secs(10);

/// Each watched stream's newest picture, by stream id.
pub(super) type Videos = Arc<Mutex<HashMap<String, (u64, TextureHandle)>>>;
/// What happened outside the main window since it last looked.
pub(super) type Outside = Arc<Mutex<Vec<Event>>>;

pub(super) enum Event {
    /// The pop-out was touched: the remote works on it now.
    Touched(u64),
    /// Back on the TV.
    Back(u64),
    Closed(u64),
    Pressed(Press),
    StatsClosed,
}

/// A stream in a window of its own.
pub(super) struct Pip {
    /// The window's, for good; the stream in it changes with the channel.
    key: u64,
    pub id: String,
    /// Changed to this stream just now, and it isn't on yet.
    tuning: Option<Instant>,
}

impl From<&str> for Pip {
    fn from(id: &str) -> Self {
        static KEYS: AtomicU64 = AtomicU64::new(0);
        Self {
            key: KEYS.fetch_add(1, Ordering::Relaxed),
            id: id.into(),
            tuning: None,
        }
    }
}

impl Pip {
    fn viewport(&self) -> ViewportId {
        ViewportId::from_hash_of(("zc-pip", self.key))
    }
}

/// Keys pressed in one frame.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Press {
    pub power: bool,
    pub info: bool,
    pub mute: bool,
    /// 1 up, -1 down.
    pub channel: i32,
    pub volume: f32,
}

/// What the remote's keys look like.
#[derive(Clone, Copy)]
struct Look {
    off: bool,
    info: bool,
    muted: bool,
    /// Someone streams: the lamp is lit.
    on_air: bool,
    /// Hover texts: in a window of its own they would cover the keys.
    tips: bool,
}

/// Whose turn it is to draw, among windows that draw by themselves. Windows
/// asks the topmost one first, so one that always has a new picture would
/// keep the others from ever drawing. Hence new pictures wait until every
/// window has drawn the last ones.
#[derive(Default)]
struct Rounds {
    windows: Vec<ViewportId>,
    waiting: Vec<ViewportId>,
    began: Option<Instant>,
    /// Pictures came during the round.
    more: bool,
    /// The remote needn't draw every picture, only answer the mouse.
    remote_drawn: Option<Instant>,
}

/// A window that doesn't draw (it is just closing) holds the others up no
/// longer than this.
const ROUND_MAX: Duration = Duration::from_millis(250);
const REMOTE_EVERY: Duration = Duration::from_millis(50);

impl Rounds {
    fn of(ctx: &egui::Context) -> Arc<Mutex<Self>> {
        let id = egui::Id::unique("zc-rounds");
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Self>>>(id).clone())
    }

    /// New pictures: the windows to draw now.
    fn pictures(&mut self) -> Vec<ViewportId> {
        let busy = self.began.is_some_and(|t| t.elapsed() < ROUND_MAX);
        if !self.waiting.is_empty() && busy {
            self.more = true;
            return vec![];
        }
        let rest = self
            .remote_drawn
            .is_some_and(|t| t.elapsed() < REMOTE_EVERY);
        self.waiting = self.windows.clone();
        self.waiting.retain(|w| !rest || *w != remote_viewport());
        self.began = Some(Instant::now());
        self.more = false;
        self.waiting.clone()
    }

    /// One has drawn: the windows to draw now, if that ended the round.
    fn drawn(&mut self, id: ViewportId) -> Vec<ViewportId> {
        if id == remote_viewport() {
            self.remote_drawn = Some(Instant::now());
        }
        self.waiting.retain(|w| *w != id);
        if self.waiting.is_empty() && self.more {
            return self.pictures();
        }
        vec![]
    }
}

/// New pictures arrived.
pub(super) fn repaint_all(ctx: &egui::Context) {
    let next = Rounds::of(ctx)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pictures();
    for id in next {
        ctx.request_repaint_of(id);
    }
    ctx.request_repaint_of(ViewportId::ROOT);
}

/// A window that draws by itself just did.
fn drawn(ctx: &egui::Context) {
    let next = Rounds::of(ctx)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drawn(ctx.viewport_id());
    for id in next {
        ctx.request_repaint_of(id);
    }
}

fn remote_viewport() -> ViewportId {
    ViewportId::from_hash_of("zc-remote")
}

/// What a watched stream of only sound sounds like now.
pub(super) fn stream_bands(media: Option<&MediaShared>, id: &str) -> super::visualiser::Bands {
    // ZC_SHOT_TV=sound: something like music.
    #[cfg(test)]
    if std::env::var("ZC_SHOT_TV").as_deref() == Ok("sound") {
        let t = std::time::SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap()
            .as_secs_f64()
            % 1000.0;
        let side = |side: f64| {
            std::array::from_fn(|i| {
                let i = i as f64;
                let t = t + side * 1.7;
                let beat = (1.0 - (t * 2.0).fract()) * (1.0 - i / 30.0);
                (0.35 * beat
                    + 0.45
                        * (i * 0.8 + t * 3.0).sin().abs()
                        * (0.5 + 0.5 * (t * 1.3 + i * 0.3).cos())) as f32
            })
        };
        return [side(0.0), side(1.0)];
    }
    media
        .zip(id.parse().ok())
        .map(|(m, id)| m.stream_bands(id))
        .unwrap_or_default()
}

/// Uploads the newest frame of a watched stream, if it changed.
pub(super) fn stream_texture(
    ctx: &egui::Context,
    media: Option<&MediaShared>,
    videos: &Videos,
    id: &str,
) -> Option<TextureHandle> {
    let (gen_id, img) = media?.video_of(id.parse().ok()?)?;
    let mut videos = videos.lock().unwrap_or_else(PoisonError::into_inner);
    let mut slot = videos.remove(id);
    let tex = upload(ctx, &mut slot, "screen", gen_id, &img);
    if let Some(slot) = slot {
        videos.insert(id.to_string(), slot);
    }
    Some(tex)
}

/// The remote itself, standing upright: OFF and INFO on top, and under them
/// a round pad: up and down change the channel (members who stream), left
/// and right the volume, the middle mutes. Returns its body, to drag it by.
fn face(ui: &mut egui::Ui, look: Look) -> (Press, egui::Response) {
    let mut press = Press::default();
    let tip = |r: egui::Response, text: &str| {
        if look.tips { r.on_hover_text(text) } else { r }
    };
    let (width, height, pad_d, stretch) = (WIDTH, HEIGHT, PAD, STRETCH);
    // The body first, so the keys on it win the clicks.
    let (body, grip) = ui.allocate_exact_size(Vec2::new(width, height), Sense::drag());
    if grip.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let p = ui.painter().clone();
    let radius = width / 2.0;
    p.add(
        egui::epaint::Shadow {
            offset: [0, 8],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(170),
        }
        .as_shape(body, radius),
    );
    p.rect_filled(body, radius, Color32::from_rgb(38, 38, 41));
    p.rect_filled(
        body.shrink(3.0),
        radius - 3.0,
        Color32::from_rgb(30, 30, 33),
    );
    p.rect_stroke(
        body,
        radius,
        Stroke::new(1.0, Color32::from_rgb(66, 66, 70)),
        egui::StrokeKind::Inside,
    );
    let print = Color32::from_rgb(150, 150, 156);
    let cx = body.center().x;

    // The IR window at the top.
    let led = egui::pos2(cx, body.top() + 14.0 * stretch);
    p.circle_filled(
        led,
        3.0,
        if !look.on_air {
            Color32::from_rgb(70, 30, 34)
        } else {
            Color32::from_rgb(255, 60, 70)
        },
    );

    // OFF and INFO.
    let y = body.top() + (30.0 + 13.0) * stretch;
    let small = |x: f32| Rect::from_center_size(egui::pos2(x, y), Vec2::new(40.0, 25.0));
    if tip(
        remote_key(
            ui,
            small(cx - 28.0),
            if look.off { "ON" } else { "OFF" },
            false,
            false,
            true,
            KeyShape::Power,
        ),
        if look.off {
            "Turn the player back on"
        } else {
            "Turn the player off: stops every stream and closes every pop-out"
        },
    )
    .clicked()
    {
        press.power = true;
    }
    if tip(
        remote_key(
            ui,
            small(cx + 28.0),
            "INFO",
            look.info,
            false,
            true,
            KeyShape::Round,
        ),
        "The call and stream numbers",
    )
    .clicked()
    {
        press.info = true;
    }

    // The round pad.
    let c = egui::pos2(
        cx,
        body.top() + (30.0 + 13.0 + 13.0 + 16.0 + pad_d / 2.0) * stretch,
    );
    let r1 = pad_d / 2.0;
    let r0 = 22.0;
    p.circle_filled(c, r1 + 3.0, Color32::from_rgb(22, 22, 24));
    let pointer = ui.ctx().pointer_hover_pos();
    let quarter = std::f32::consts::FRAC_PI_2;
    // (angle of the middle, label, what it does)
    let arms: [(f32, &str, &str); 4] = [
        (-quarter, "CH\u{25B2}", "Next channel"),
        (quarter, "CH\u{25BC}", "Previous channel"),
        (std::f32::consts::PI, "VOL\u{2212}", "Quieter"),
        (0.0, "VOL+", "Louder"),
    ];
    for (i, (mid, label, what)) in arms.iter().enumerate() {
        let id = egui::Id::unique(("remote-arm", i));
        // A square around the arm for the hit test; the exact
        // slice is checked below.
        let d = Vec2::angled(*mid) * (r0 + r1) / 2.0;
        let hit = Rect::from_center_size(c + d, Vec2::splat(r1 - r0 + 8.0));
        let resp = ui.interact(hit, id, Sense::click());
        let inside = |q: egui::Pos2| {
            let v = q - c;
            let dist = v.length();
            let ang = v.angle();
            let diff = (ang - mid + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            dist >= r0 && dist <= r1 && diff.abs() <= quarter / 2.0
        };
        let over = pointer.is_some_and(inside);
        let down = over && resp.is_pointer_button_down_on();
        let fill = if down {
            theme::ACCENT
        } else if over {
            Color32::from_rgb(48, 48, 53)
        } else {
            Color32::from_rgb(34, 34, 38)
        };
        sector(
            &p,
            c,
            r0 + 2.0,
            r1,
            mid - quarter / 2.0 + 0.03,
            mid + quarter / 2.0 - 0.03,
            fill,
        );
        p.text(
            c + Vec2::angled(*mid) * (r0 + r1) / 2.0,
            egui::Align2::CENTER_CENTER,
            *label,
            egui::FontId::proportional(10.0),
            print,
        );
        if over {
            tip(resp.clone(), what);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && resp.interact_pointer_pos().is_some_and(inside) {
            match i {
                0 => press.channel = 1,
                1 => press.channel = -1,
                2 => press.volume = -0.1,
                _ => press.volume = 0.1,
            }
        }
    }
    // The middle: MUTE.
    let muted = look.muted;
    let speaker = theme::icon_or(
        if muted {
            icon::SPEAKER_OFF
        } else {
            icon::SPEAKER
        },
        "MUTE",
    );
    if tip(
        remote_key(
            ui,
            Rect::from_center_size(c, Vec2::splat(r0 * 2.0 - 2.0)),
            &speaker,
            muted,
            false,
            true,
            KeyShape::Round,
        ),
        if muted {
            "Turn the player's sound back on"
        } else {
            "Mute the player: streams and files (voices stay on)"
        },
    )
    .clicked()
    {
        press.mute = true;
    }
    p.text(
        egui::pos2(cx, body.bottom() - 13.0 * stretch),
        egui::Align2::CENTER_CENTER,
        "MUTE \u{00B7} CH \u{00B7} VOL",
        egui::FontId::proportional(8.0),
        print,
    );
    (press, grip)
}

/// One pop-out's window: the picture, and what the mouse does to it.
struct PipFace {
    key: u64,
    id: String,
    /// The member it is of: id and name, for the watermark.
    who: (String, String),
    /// Only sound: what it is of.
    sound: Option<String>,
    /// The stream's own size: the window keeps its shape and never grows
    /// past it.
    full: Vec2,
    /// The remote works on this one of several.
    marked: bool,
    osd: Option<(Instant, String)>,
    media: Option<Arc<MediaShared>>,
    videos: Videos,
    outside: Outside,
    #[cfg(test)]
    test_video: Option<TextureHandle>,
}

impl PipFace {
    fn tell(&self, ctx: &egui::Context, e: Event) {
        self.outside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(e);
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    fn picture(&self, ctx: &egui::Context) -> Option<TextureHandle> {
        #[cfg(test)]
        if let Some(t) = &self.test_video {
            return Some(t.clone());
        }
        stream_texture(ctx, self.media.as_deref(), &self.videos, &self.id)
    }

    fn show(&self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if ui.input(|i| i.viewport().close_requested()) {
            self.tell(&ctx, Event::Closed(self.key));
        }
        // After a resize, snap back to the stream's shape.
        let ratio = self.full.x / self.full.y;
        let (size, held) = ui.input(|i| {
            (
                i.viewport().inner_rect.map(|r| r.size()),
                i.pointer.any_down(),
            )
        });
        if let Some(size) = size
            && !held
        {
            let w = size.x.min(self.full.x);
            let want = Vec2::new(w, w / ratio);
            if (want - size).length() > 2.0 {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(want));
            }
        }
        egui::CentralPanel::default_margins()
            .frame(Frame::new().fill(Color32::BLACK))
            .show(ui, |ui| self.content(ui));
        // New pictures ask to be drawn themselves; this is for the rest.
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn content(&self, ui: &mut egui::Ui) {
        #[cfg(test)]
        PIP_DRAWN.fetch_add(1, Ordering::Relaxed);
        let area = ui.available_size();
        let rect = ui.max_rect();
        match self.picture(ui.ctx()) {
            _ if self.sound.is_some() => {
                let title = self.sound.as_deref().unwrap_or("");
                let heard = || stream_bands(self.media.as_deref(), &self.id);
                super::visualiser::show(ui, rect, &self.id, title, heard);
            }
            Some(tex) => {
                let shown = draw_fitted(ui, &tex, area);
                paint_watermark(ui, shown, &self.who.0, &self.who.1);
            }
            None => {
                ui.centered_and_justified(|ui| {
                    ui.label("Waiting for the first frame…");
                });
            }
        }
        if let Some((_, label)) = &self
            .osd
            .as_ref()
            .filter(|(at, _)| at.elapsed().as_secs_f32() < CHANNEL_OSD)
        {
            theme::osd(
                ui.painter(),
                rect.right_top() + Vec2::new(-14.0, 20.0),
                egui::Align2::RIGHT_CENTER,
                label,
                18.0,
            );
        }
        let pick = ui.interact(
            rect,
            egui::Id::unique(("pip-move", self.key)),
            Sense::click_and_drag(),
        );
        if pick.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if pick.clicked() || pick.drag_started() {
            self.tell(ui.ctx(), Event::Touched(self.key));
        }
        if pick.double_clicked() {
            self.tell(ui.ctx(), Event::Back(self.key));
        }
        let pick =
            pick.on_hover_text("Drag to move \u{00B7} double-click to put it back on the TV");
        // With several streams, the one the remote works on wears a thin
        // red edge.
        if self.marked {
            ui.painter().rect_stroke(
                rect,
                0.0,
                Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        if !ui.rect_contains_pointer(rect) && !pick.dragged() {
            return;
        }
        let corner =
            Rect::from_min_size(rect.right_bottom() - Vec2::splat(18.0), Vec2::splat(18.0));
        let grip = ui
            .interact(
                corner,
                egui::Id::unique(("pip-resize", self.key)),
                Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeNwSe);
        if grip.drag_started() {
            self.tell(ui.ctx(), Event::Touched(self.key));
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(
                egui::viewport::ResizeDirection::SouthEast,
            ));
        }
        for i in 1..4 {
            let d = i as f32 * 4.0;
            ui.painter().line_segment(
                [
                    corner.right_bottom() - Vec2::new(d + 2.0, 2.0),
                    corner.right_bottom() - Vec2::new(2.0, d + 2.0),
                ],
                Stroke::new(1.0, Color32::from_white_alpha(140)),
            );
        }
    }
}

impl Gui {
    /// Whether a stream plays in a pop-out.
    pub(super) fn popped(&self, id: &str) -> bool {
        self.pips.iter().any(|p| p.id == id)
    }

    /// The main window is out of sight and a stream still plays outside:
    /// the remote belongs on the desktop.
    pub(super) fn floating(&self, ctx: &egui::Context) -> bool {
        !self.pips.is_empty() && !self.fullscreen && self.out_of_sight(ctx)
    }

    /// The pop-out the floating remote works on: the last one touched, else
    /// the newest.
    fn marked_pip(&self) -> Option<u64> {
        let touched = self
            .pips
            .iter()
            .find(|p| Some(&p.id) == self.focus.as_ref());
        touched.or(self.pips.last()).map(|p| p.key)
    }

    fn look(&self) -> Look {
        Look {
            off: self.tv_off,
            info: self.diagnostics,
            muted: self.media.as_ref().is_some_and(|m| m.stream_muted()),
            on_air: !self.channels().is_empty(),
            tips: true,
        }
    }

    /// One of the player's keys, in the style of the toolbar's.
    fn player_key(
        &mut self,
        ui: &mut egui::Ui,
        name: &'static str,
        glyph: char,
        lit: bool,
        tip: &str,
    ) -> bool {
        let r = theme::lit_key(ui, lit, theme::icon_or(glyph, name)).on_hover_text(tip);
        #[cfg(test)]
        self.player_keys.insert(name, r.rect);
        r.clicked()
    }

    /// Right to left: power, then, a key's width apart, channel up and down.
    /// Returns that width.
    pub(super) fn player_keys_top(&mut self, ui: &mut egui::Ui, press: &mut Press) -> f32 {
        if self.snapshot.current.is_none() {
            return 0.0;
        }
        let tip = if self.tv_off {
            "Turn the player on"
        } else {
            "Turn the player off: stops every stream and closes every pop-out"
        };
        let before = ui.available_width();
        press.power |= self.player_key(ui, "Power", icon::POWER, !self.tv_off, tip);
        // Power stands apart, so it isn't pressed instead of a channel key.
        let key = before - ui.available_width() - ui.spacing().item_spacing.x;
        ui.allocate_space(Vec2::new(key, 1.0));
        if self.player_key(ui, "CH+", icon::CHEVRON_UP, false, "Next channel") {
            press.channel = 1;
        }
        if self.player_key(ui, "CH-", icon::CHEVRON_DOWN, false, "Previous channel") {
            press.channel = -1;
        }
        key
    }

    /// INFO, in the bottom left corner.
    pub(super) fn player_key_info(&mut self, ui: &mut egui::Ui, press: &mut Press) {
        if self.snapshot.current.is_none() {
            return;
        }
        let tip = "The call and stream numbers";
        press.info |= self.player_key(ui, "Info", icon::INFO, self.diagnostics, tip);
    }

    /// Right to left: mute, louder, quieter.
    pub(super) fn player_keys_sound(&mut self, ui: &mut egui::Ui, press: &mut Press) {
        if self.snapshot.current.is_none() {
            return;
        }
        let muted = self.media.as_ref().is_some_and(|m| m.stream_muted());
        let (glyph, tip) = if muted {
            (icon::SPEAKER_OFF, "Turn the player's sound back on")
        } else {
            (
                icon::SPEAKER,
                "Mute the player: streams and files (voices stay on)",
            )
        };
        press.mute |= self.player_key(ui, "Mute", glyph, muted, tip);
        if self.player_key(ui, "VOL+", icon::ADD, false, "Louder") {
            press.volume = 0.1;
        }
        if self.player_key(ui, "VOL-", icon::LESS, false, "Quieter") {
            press.volume = -0.1;
        }
    }

    /// The remote over the full screen picture. Drag it by its body. Left
    /// alone for a moment it goes away until the mouse moves, like any
    /// player's controls. `home` is where its bottom right corner starts.
    pub(super) fn full_screen_remote(&mut self, ctx: &egui::Context, home: egui::Pos2) {
        if self.snapshot.current.is_none() {
            self.remote_rect = Rect::NOTHING;
            return;
        }
        let stirred = ctx.input(|i| {
            i.pointer.any_down()
                || i.pointer.any_released()
                || i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::PointerMoved(_) | egui::Event::MouseWheel { .. }
                    )
                })
        });
        if stirred {
            self.remote_used = Instant::now();
        }
        let idle = self.remote_used.elapsed();
        if idle < REMOTE_IDLE {
            ctx.request_repaint_after(REMOTE_IDLE - idle);
        }
        let fade =
            ctx.animate_bool_with_time(egui::Id::unique("remote-fade"), idle < REMOTE_IDLE, 0.4);
        if idle >= REMOTE_IDLE {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            if fade == 0.0 {
                return;
            }
        }
        let look = self.look();
        let shown = egui::Area::new(egui::Id::unique("remote"))
            .movable(false)
            .constrain(true)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .current_pos(home + self.remote_offset)
            .show(ctx, |ui| {
                ui.multiply_opacity(fade);
                face(ui, look)
            });
        self.remote_rect = shown.response.rect;
        let (press, grip) = shown.inner;
        let moved = grip.drag_delta();
        if moved != Vec2::ZERO {
            // From where it really is: dragged against an edge, it must not
            // wander on out of sight.
            self.remote_offset = shown.response.rect.right_bottom() - home + moved;
        }
        self.pressed(press, None);
    }

    /// Does what was pressed, on the TV or else on the pop-out `pip`.
    pub(super) fn pressed(&mut self, press: Press, pip: Option<u64>) {
        let target = pip.and_then(|k| self.pips.iter().find(|p| p.key == k));
        let target = target.map(|p| p.id.clone());
        let was_off = self.tv_off;
        if press.info {
            self.diagnostics = !self.diagnostics;
        }
        if press.power {
            let first = self.on_air().first().map(|s| s.id.clone());
            let watching = self.tv_stream().is_some();
            self.set_power(!was_off);
            if was_off && !self.snapshot.in_call && first.is_some() {
                self.note("Join the voice call to watch streams".into(), false);
            }
            // Switching on tunes the first transmission, if nothing is watched.
            if was_off
                && !watching
                && self.snapshot.in_call
                && let Some(first) = first
            {
                self.tune(first);
            }
            return;
        }
        if press.mute {
            match &self.media {
                Some(m) => m.set_stream_muted(!m.stream_muted()),
                None => self.note("Nothing is playing to mute.".into(), false),
            }
        }
        if press.volume != 0.0
            && let Some(m) = self.media.clone()
        {
            let clamp = |v: f32| v.clamp(0.0, zerocukru::media::MAX_GAIN);
            // The media in front gets it: the pop-out, a file open over the
            // window, else the stream last clicked (the TV's by default).
            let stream = target.clone().or_else(|| self.focus_stream());
            let stream = stream.and_then(|id| id.parse().ok());
            let now = if self.file_showing() && target.is_none() {
                let v = clamp(m.radio_volume() + press.volume);
                m.set_radio_volume(v);
                v
            } else if let Some(id) = stream {
                let v = clamp(m.stream_volume(id) + press.volume);
                m.set_stream_volume(id, v);
                v
            } else {
                let v = clamp(m.screen_volume() + press.volume);
                m.set_screen_volume(v);
                v
            };
            self.show_osd(format!("VOL {:.0}%", now * 100.0));
        }
        if press.channel != 0 {
            match pip {
                Some(key) => self.change_pip_channel(key, press.channel),
                None => self.change_channel(press.channel),
            }
        }
    }

    /// CH up or down in a pop-out: the next stream of someone else's that
    /// isn't in another pop-out, in the same window.
    fn change_pip_channel(&mut self, key: u64, step: i32) {
        let Some(at) = self.pips.iter().position(|p| p.key == key) else {
            return;
        };
        let old = self.pips[at].id.clone();
        let ids: Vec<String> = self
            .on_air()
            .iter()
            .map(|s| s.id.clone())
            .filter(|id| *id == old || !self.popped(id))
            .collect();
        let Some(i) = next_stream(&ids, Some(&old), step) else {
            return;
        };
        let new = ids[i].clone();
        if new != old {
            let watches = self.watches();
            let on = |id: &str| watches.iter().any(|w| w.1 == id);
            let tuning = !on(&new);
            // The old one first: it makes room if four are on. Unless the TV
            // was left on it.
            let kept = self.tv.as_ref() == Some(&old);
            if kept && tuning && watches.len() >= MAX_WATCHES {
                return self.show_osd("4 STREAMS ON".into());
            }
            if on(&old) && !kept {
                self.command(format!("/unwatch {old}"));
            }
            if tuning {
                self.command(format!("/watch {new}"));
            }
            // The TV had it: it is out here now.
            if self.tv.as_ref() == Some(&new) {
                self.tv = None;
            }
            self.pips[at].id = new.clone();
            self.pips[at].tuning = tuning.then(Instant::now);
            self.focus = Some(new.clone());
        }
        let label = self.channel_of(&new).unwrap_or_default();
        self.show_osd(label);
    }

    /// Picture-in-picture: each popped-out stream in its own small window
    /// that stays on top. Double-click one to put it back on the TV, which
    /// brings the main window back too if it is away; touch one and the
    /// remote works on it.
    pub(super) fn pip_windows(&mut self, ctx: &egui::Context) {
        let happened =
            std::mem::take(&mut *self.outside.lock().unwrap_or_else(PoisonError::into_inner));
        for e in happened {
            if matches!(e, Event::Back(_)) && self.out_of_sight(ctx) {
                match self.app_window {
                    Some(w) => tray::show(w),
                    None => ctx.send_viewport_cmd(ViewportCommand::Minimized(false)),
                }
            }
            self.on_outside(e);
        }
        let watches = self.watches();
        let on = |id: &String| watches.iter().any(|w| &w.1 == id);
        self.pips.retain_mut(|p| {
            if on(&p.id) {
                p.tuning = None;
                return true;
            }
            p.tuning.is_some_and(|t| t.elapsed() < TUNING)
        });
        self.videos
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| on(id));
        let floating = self.floating(ctx);
        let mut own: Vec<ViewportId> = vec![];
        if floating {
            own.extend(self.pips.iter().map(|p| p.viewport()));
            own.push(remote_viewport());
        }
        Rounds::of(ctx)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .windows = own;
        if self.fullscreen {
            return;
        }
        let marked = self.marked_pip().filter(|_| {
            // Beside a stream on the TV, only if it was touched last.
            floating || self.focus.as_ref().is_some_and(|f| self.popped(f))
        });
        let several = if floating {
            self.pips.len() > 1
        } else {
            watches.len() > 1
        };
        let ppp = ctx.pixels_per_point();
        for p in &self.pips {
            let name = self.pip_name(&p.id);
            let full = self
                .videos
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&p.id)
                .map_or(Vec2::new(1280.0, 720.0), |(_, t)| {
                    let [w, h] = t.resolution();
                    Vec2::new(w.max(16) as f32, h.max(9) as f32)
                })
                / ppp;
            let ratio = full.x / full.y;
            let start_w = full.x.min(480.0);
            let min_w = full.x.min(200.0);
            let builder = egui::ViewportBuilder::default()
                .with_title(pip_title(&name))
                .with_inner_size([start_w, start_w / ratio])
                .with_min_inner_size([min_w, min_w / ratio])
                .with_max_inner_size(full)
                // Just the picture: no title bar. Drag it to move it, the
                // corner to resize it, double-click to put it back.
                .with_decorations(false)
                .with_resizable(true)
                .with_always_on_top();
            let face = PipFace {
                key: p.key,
                id: p.id.clone(),
                who: self.whose(Some((&name, &p.id))),
                sound: self
                    .find_stream(&p.id)
                    .filter(|(_, s)| s.sound_only())
                    .map(|_| name.clone()),
                full,
                marked: several && marked == Some(p.key),
                osd: self
                    .osd
                    .clone()
                    .filter(|_| floating && marked == Some(p.key)),
                media: self.media.clone(),
                videos: self.videos.clone(),
                outside: self.outside.clone(),
                #[cfg(test)]
                test_video: self.test_video.clone(),
            };
            if floating {
                ctx.show_viewport_deferred(p.viewport(), builder, move |ui, _| {
                    super::survive(|| face.show(ui));
                    drawn(ui.ctx());
                });
            } else {
                ctx.show_viewport_immediate(p.viewport(), builder, |ui, _| face.show(ui));
            }
        }
    }

    /// A stream's title, as its pop-out's window is called.
    fn pip_name(&self, id: &str) -> String {
        let watched = self.watches().into_iter().find(|w| w.1 == id);
        watched
            .map(|w| w.0)
            .or_else(|| self.find_stream(id).map(|(m, _)| m.name.clone()))
            .unwrap_or_default()
    }

    fn on_outside(&mut self, e: Event) {
        let id_of = |pips: &[Pip], key| {
            pips.iter()
                .find(|p| p.key == key)
                .map(|p: &Pip| p.id.clone())
        };
        match e {
            Event::Touched(key) => {
                if let Some(id) = id_of(&self.pips, key) {
                    self.focus = Some(id);
                }
            }
            Event::Back(key) => {
                let Some(id) = id_of(&self.pips, key) else {
                    return;
                };
                // Back on the TV: whatever the TV showed makes room for it.
                let was = self.tv_stream().map(|w| w.1);
                self.pips.retain(|p| p.key != key);
                if let Some(old) = was
                    && old != id
                    && !self.popped(&old)
                {
                    self.command(format!("/unwatch {old}"));
                }
                self.focus = Some(id.clone());
                self.tv = Some(id);
            }
            Event::Closed(key) => {
                let Some(id) = id_of(&self.pips, key) else {
                    return;
                };
                self.pips.retain(|p| p.key != key);
                // Still wanted if the TV shows it too.
                if self.tv.as_ref() != Some(&id) {
                    self.command(format!("/unwatch {id}"));
                }
            }
            Event::Pressed(press) => {
                let pip = self.marked_pip();
                self.pressed(press, pip);
            }
            Event::StatsClosed => self.diagnostics = false,
        }
    }

    /// The remote as a small window on the desktop, on top of the others,
    /// while the main window is out of sight and a stream plays in a
    /// pop-out. It starts beside that pop-out and stays where it is put.
    pub(super) fn floating_remote(&mut self, ctx: &egui::Context) {
        if !self.floating(ctx) {
            self.remote_window = None;
            return;
        }
        let look = Look {
            tips: false,
            ..self.look()
        };
        let outside = self.outside.clone();
        let builder = egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([WIDTH, HEIGHT])
            .with_position(super::OFF_SCREEN)
            .with_decorations(false)
            .with_resizable(false)
            .with_taskbar(false)
            // It mustn't take the keyboard from whatever is being used.
            .with_active(false)
            .with_always_on_top();
        ctx.show_viewport_deferred(remote_viewport(), builder, move |ui, _| {
            super::survive(|| {
                let ctx = ui.ctx().clone();
                let shown = egui::CentralPanel::default_margins()
                    .frame(Frame::new().fill(Color32::from_rgb(38, 38, 41)))
                    .show(ui, |ui| face(ui, look));
                let (press, grip) = shown.inner;
                if grip.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if press != Press::default() {
                    outside
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(Event::Pressed(press));
                    ctx.request_repaint_of(ViewportId::ROOT);
                }
                #[cfg(test)]
                REMOTE_DRAWN.fetch_add(1, Ordering::Relaxed);
                drawn(&ctx);
            });
        });
        // Its place and its round shape, once the window is there.
        match self.remote_window {
            Some(w) => {
                tray::round(w);
                self.remote_spot = Some(tray::position(w));
            }
            None => {
                if let Some(w) = tray::own_window(TITLE) {
                    let by = self.marked_pip().and_then(|key| {
                        let pip = self.pips.iter().find(|p| p.key == key)?;
                        tray::own_window(&pip_title(&self.pip_name(&pip.id)))
                    });
                    tray::round(w);
                    tray::place(w, by, self.remote_spot);
                    self.remote_window = Some(w);
                }
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        if self.diagnostics
            && let Some(stats) = self.fresh_stats()
        {
            self.floating_stats(ctx, stats);
        }
        // Keeps the lamp, the mute key and the numbers right.
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    /// The numbers behind INFO, on the desktop too.
    fn floating_stats(&self, ctx: &egui::Context, stats: zerocukru::stats::Stats) {
        let outside = self.outside.clone();
        let builder = egui::ViewportBuilder::default()
            .with_title("Connection stats \u{00B7} ZeroCukru")
            .with_inner_size([460.0, 560.0])
            .with_always_on_top();
        let id = ViewportId::from_hash_of("zc-stats");
        ctx.show_viewport_deferred(id, builder, move |ui, _| {
            super::survive(|| {
                if ui.input(|i| i.viewport().close_requested()) {
                    outside
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(Event::StatsClosed);
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
                egui::CentralPanel::default_margins()
                    .frame(Frame::new().fill(theme::DIALOG).inner_margin(12.0))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| stats_body(ui, &stats));
                    });
            });
        });
        ctx.request_repaint_of(id);
    }
}

fn pip_title(name: &str) -> String {
    format!("{name} \u{00B7} ZeroCukru")
}

#[derive(Clone, Copy, PartialEq)]
enum KeyShape {
    Round,
    Power,
}

/// One rubber key of the remote, at `rect`. A lit key glows magenta; `on`
/// rings the channel playing now.
fn remote_key(
    ui: &mut egui::Ui,
    rect: Rect,
    text: &str,
    lit: bool,
    on: bool,
    enabled: bool,
    shape: KeyShape,
) -> egui::Response {
    let id = ui
        .scope_id()
        .with(("remote-key", rect.min.x as i32, rect.min.y as i32));
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let r = ui.interact(rect, id, sense);
    let p = ui.painter();
    let down = enabled && r.is_pointer_button_down_on();
    let rect = if down {
        rect.translate(Vec2::new(0.0, 1.0))
    } else {
        rect
    };
    let radius = rect.height() / 2.0;
    let fill = match shape {
        KeyShape::Power if enabled => Color32::from_rgb(160, 28, 40),
        KeyShape::Power => Color32::from_rgb(64, 30, 33),
        _ if lit && (r.hovered() || down) => theme::ACCENT_HOT,
        _ if lit => theme::ACCENT,
        _ if enabled && r.hovered() => Color32::from_rgb(40, 40, 44),
        _ => Color32::from_rgb(20, 20, 22),
    };
    if lit {
        p.rect_filled(
            rect.expand(3.0),
            radius + 3.0,
            Color32::from_rgba_unmultiplied(232, 46, 82, 55),
        );
    }
    if !down {
        p.rect_filled(
            rect.translate(Vec2::new(0.0, 2.0)),
            radius,
            Color32::from_black_alpha(170),
        );
    }
    p.rect_filled(rect, radius, fill);
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, Color32::from_rgb(58, 58, 62)),
        egui::StrokeKind::Inside,
    );
    if on {
        p.rect_stroke(
            rect.expand(1.5),
            radius + 1.5,
            Stroke::new(1.5, theme::PAPER),
            egui::StrokeKind::Outside,
        );
    }
    let color = if lit || (shape == KeyShape::Power && enabled) {
        Color32::WHITE
    } else if enabled {
        Color32::from_rgb(190, 190, 196)
    } else {
        Color32::from_rgb(92, 92, 98)
    };
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(12.0),
        color,
    );
    if enabled {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        r
    }
}

/// A filled slice of a ring, from angle `a0` to `a1` (radians).
fn sector(p: &egui::Painter, c: egui::Pos2, r0: f32, r1: f32, a0: f32, a1: f32, color: Color32) {
    let steps = 16;
    let mut mesh = egui::Mesh::default();
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        let d = Vec2::angled(a);
        mesh.colored_vertex(c + d * r0, color);
        mesh.colored_vertex(c + d * r1, color);
    }
    for i in 0..steps {
        let k = (i * 2) as u32;
        mesh.add_triangle(k, k + 1, k + 2);
        mesh.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// How often the pop-outs and the floating remote were drawn.
#[cfg(test)]
static REMOTE_DRAWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(test)]
static PIP_DRAWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
mod tests {
    use super::super::tests::member;
    use super::*;
    use zerocukru::Args;

    fn gui(dir: &std::path::Path, ctx: &egui::Context) -> Gui {
        theme::apply(ctx);
        let args = Args {
            data: dir.into(),
            local: true,
            restore: None,
            replace: None,
            tray: false,
        };
        let mut gui = Gui::new(ctx.clone(), args);
        gui.screen = super::super::Screen::Main;
        gui.tv_off = false;
        gui.snapshot.me = "tim".into();
        gui.snapshot.in_call = true;
        gui.snapshot.members = vec![
            member("tim", true),
            member("alice", false),
            member("bob", false),
            member("cago", false),
        ];
        gui
    }

    fn pass(ctx: &egui::Context, gui: &mut Gui, minimized: bool) -> bool {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .minimized = Some(minimized);
        let mut floating = false;
        let mut out = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            floating = gui.floating(&ctx);
            gui.pip_windows(&ctx);
            gui.floating_remote(&ctx);
        });
        out.textures_delta.clear();
        floating
    }

    fn watched(names: &[&str]) -> Vec<(String, String)> {
        let of = |n: &&str| (n.to_string(), format!("{n}-id"));
        names.iter().map(of).collect()
    }

    #[test]
    fn the_remote_floats_only_beside_a_pop_out_with_the_window_away() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut gui = gui(dir.path(), &ctx);
        gui.snapshot.watches = watched(&["alice"]);
        assert!(!pass(&ctx, &mut gui, true), "nothing is popped out");
        gui.pips = vec!["alice-id".into()];
        assert!(!pass(&ctx, &mut gui, false), "the window is there");
        assert!(pass(&ctx, &mut gui, true));
        // OFF closes the pop-out, and the remote goes with it.
        gui.outside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Event::Pressed(Press {
                power: true,
                ..Default::default()
            }));
        pass(&ctx, &mut gui, true);
        assert!(gui.pips.is_empty() && gui.tv_off);
        assert!(!pass(&ctx, &mut gui, true));
    }

    #[test]
    fn the_remote_works_on_the_pop_out_touched_last() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut gui = gui(dir.path(), &ctx);
        gui.snapshot.watches = watched(&["alice", "bob"]);
        gui.pips = vec!["alice-id".into(), "bob-id".into()];
        let (alice, bob) = (gui.pips[0].key, gui.pips[1].key);
        assert_eq!(gui.marked_pip(), Some(bob), "the newest to begin with");
        gui.outside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Event::Touched(alice));
        pass(&ctx, &mut gui, true);
        assert_eq!(gui.marked_pip(), Some(alice));

        // CH up on it: bob's is in the other pop-out, so on to cago's, in
        // the same window.
        let up = Press {
            channel: 1,
            ..Default::default()
        };
        gui.outside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Event::Pressed(up));
        pass(&ctx, &mut gui, true);
        assert_eq!(gui.last_command.as_deref(), Some("/watch cago-id"));
        let now: Vec<_> = gui.pips.iter().map(|p| (p.key, p.id.as_str())).collect();
        assert_eq!(now, [(alice, "cago-id"), (bob, "bob-id")]);
        assert_eq!(gui.marked_pip(), Some(alice), "still the one touched");

        // It stays open until the stream is on, and closes when that ends.
        gui.snapshot.watches = watched(&["bob"]);
        pass(&ctx, &mut gui, true);
        assert_eq!(gui.pips.len(), 2);
        gui.snapshot.watches = watched(&["bob", "cago"]);
        pass(&ctx, &mut gui, true);
        gui.snapshot.watches = watched(&["bob"]);
        pass(&ctx, &mut gui, true);
        assert_eq!(gui.pips.len(), 1);
    }

    #[test]
    fn every_window_gets_its_turn_to_draw() {
        let id = |n: u8| ViewportId::from_hash_of(n);
        let mut r = Rounds {
            windows: vec![id(1), id(2), remote_viewport()],
            ..Default::default()
        };
        assert_eq!(r.pictures().len(), 3);
        // The quick one draws and has new pictures: it waits for the rest.
        assert!(r.drawn(id(1)).is_empty() && r.pictures().is_empty());
        assert!(r.drawn(id(1)).is_empty());
        assert!(r.drawn(remote_viewport()).is_empty());
        // The last one done: the next pictures, the remote not again so soon.
        assert_eq!(r.drawn(id(2)), [id(1), id(2)]);
        // One that never draws doesn't hold the others up for good.
        r.drawn(id(1));
        r.began = Some(Instant::now() - ROUND_MAX);
        assert!(r.pictures().contains(&id(1)));
        // Nothing outside: nothing to do.
        assert!(Rounds::default().pictures().is_empty());
    }

    /// Looks for crashes in real windows: pop-outs open, close and change
    /// size while the main window is minimised, hidden and brought back.
    /// ZC_HUNT_SECS: how long.
    #[test]
    #[ignore]
    fn windows_coming_and_going_bring_nothing_down() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        struct App {
            gui: Gui,
            began: Instant,
            next: Instant,
            steps: u32,
            secs: f32,
            window: Option<tray::WindowId>,
        }
        impl eframe::App for App {
            fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
                ctx.request_repaint();
                if self.window.is_none() {
                    self.window = tray::own_window("ZeroCukru window hunt");
                    self.gui.app_window = self.window;
                }
                let Some(window) = self.window else { return };
                if Instant::now() < self.next {
                    return;
                }
                let n = self.steps;
                self.steps += 1;
                // Uneven steps, so they fall anywhere in a frame.
                let wait = 7 + u64::from(n.wrapping_mul(2_654_435_761) >> 24);
                self.next = Instant::now() + Duration::from_millis(wait);
                let size = [
                    320 + (n as usize * 97) % 1600,
                    180 + (n as usize * 53) % 900,
                ];
                let img = egui::ColorImage::filled(size, Color32::from_rgb(n as u8, 90, 160));
                self.gui.test_video = Some(ctx.load_texture("t", img, Default::default()));
                match n % 11 {
                    0 | 5 => self.gui.pips = vec!["alice-id".into(), "bob-id".into()],
                    1 => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                    2 => self.gui.pips.push("cago-id".into()),
                    3 => drop(self.gui.pips.pop()),
                    4 => ctx.send_viewport_cmd(ViewportCommand::Minimized(false)),
                    6 => tray::hide(window),
                    7 => self.gui.pips.clear(),
                    8 => tray::show(window),
                    9 => ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(
                        300.0 + (n % 700) as f32,
                        200.0 + (n % 500) as f32,
                    ))),
                    _ => {
                        if let Some(p) = self.gui.pips.first() {
                            let back = Event::Back(p.key);
                            self.gui
                                .outside
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(back);
                        }
                    }
                }
                if self.began.elapsed().as_secs_f32() > self.secs {
                    println!("{} steps, nothing fell over", self.steps);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
                let ctx = ui.ctx().clone();
                self.gui.pip_windows(&ctx);
                self.gui.floating_remote(&ctx);
            }
        }
        let secs = std::env::var("ZC_HUNT_SECS").map_or(20.0, |s| s.parse().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_path_buf();
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([600.0, 400.0]),
            event_loop_builder: Some(Box::new(|b| {
                b.with_any_thread(true);
            })),
            ..Default::default()
        };
        eframe::run_native(
            "ZeroCukru window hunt",
            options,
            Box::new(move |cc| {
                let ctx = cc.egui_ctx.clone();
                let mut gui = gui(&data, &ctx);
                gui.snapshot.watches = watched(&["alice", "bob", "cago"]);
                std::thread::spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(16));
                        repaint_all(&ctx);
                    }
                });
                Ok(Box::new(App {
                    gui,
                    began: Instant::now(),
                    next: Instant::now(),
                    steps: 0,
                    secs,
                    window: None,
                }))
            }),
        )
        .unwrap();
    }

    /// Real windows: pop-outs stay smooth with the main window minimised,
    /// and the remote sits beside the right one, cut to its shape. Pass a
    /// folder in ZC_SHOT_DIR for its picture.
    #[test]
    #[ignore]
    fn the_floating_remote_in_real_windows() {
        use std::sync::atomic::AtomicBool;
        use winit::platform::windows::EventLoopBuilderExtWindows;
        struct App {
            gui: Gui,
            began: Instant,
            step: u32,
            passes: u32,
            out: std::path::PathBuf,
            done: Arc<AtomicBool>,
            window: tray::WindowId,
        }
        impl eframe::App for App {
            fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
                let ctx = ui.ctx().clone();
                if self.gui.test_video.is_none() {
                    let img = egui::ColorImage::filled([1280, 720], Color32::from_rgb(40, 90, 160));
                    let tex = ctx.load_texture("t", img, egui::TextureOptions::LINEAR);
                    self.gui.test_video = Some(tex);
                }
                self.gui.pip_windows(&ctx);
                self.gui.floating_remote(&ctx);
                ctx.request_repaint();
                self.passes += 1;
                let t = self.began.elapsed().as_secs_f32();
                if self.step == 0 && t > 1.0 {
                    self.step = 1;
                    println!(
                        "main window {:.0} a second beside them",
                        self.passes as f32 / t
                    );
                    assert!(tray::own_window(TITLE).is_none(), "the window is there");
                    self.window = tray::own_window("ZeroCukru remote test").unwrap();
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                } else if self.step == 1 && t > 3.0 {
                    self.step = 2;
                    PIP_DRAWN.store(0, Ordering::Relaxed);
                    REMOTE_DRAWN.store(0, Ordering::Relaxed);
                    self.passes = 0;
                } else if self.step == 2 && t > 6.0 {
                    self.step = 3;
                    let rate = |n: u32| n as f32 / (t - 3.0);
                    let fps = rate(PIP_DRAWN.load(Ordering::Relaxed)) / 2.0;
                    let remote = rate(REMOTE_DRAWN.load(Ordering::Relaxed));
                    let main = rate(self.passes);
                    println!("a second: each pop-out {fps:.0}, remote {remote:.0}, main {main:.0}");
                    assert!(remote > 5.0 && main > 3.0, "someone never gets a turn");
                    let w = tray::own_window(TITLE).expect("no remote on the desktop");
                    let pip = tray::own_window(&pip_title("bob")).unwrap();
                    let (r, p) = (tray::position(w), tray::position(pip));
                    println!("remote at {r:?}, pop-out at {p:?}");
                    assert!(fps > 25.0, "it stutters");
                    assert!(tray::round(w), "not cut to its shape");
                    assert!(r.0 > 0 && r.1 >= 0, "off the screen");
                    let done = self.done.clone();
                    let out = self.out.join("floating-remote.png");
                    let shot = egui::ScreenshotCallback::new(move |img| {
                        let [w, h] = img.resolution();
                        let b: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                        let kind = image::ExtendedColorType::Rgba8;
                        image::save_buffer(&out, &b, w as u32, h as u32, kind).unwrap();
                        done.store(true, Ordering::Relaxed);
                    });
                    ctx.send_viewport_cmd_to(remote_viewport(), ViewportCommand::Screenshot(shot));
                    ctx.request_repaint_of(remote_viewport());
                } else if self.step == 3 && self.done.load(Ordering::Relaxed) {
                    self.step = 4;
                    // From minimised to the tray: the remote stays.
                    self.gui.app_window = Some(self.window);
                    tray::hide(self.window);
                } else if self.step == 4 && t > 9.0 {
                    self.step = 5;
                    assert!(self.gui.out_of_sight(&ctx) && !tray::shown(self.window));
                    assert!(tray::own_window(TITLE).is_some(), "no remote in the tray");
                    // A double-click on Bob's: the window is back and the
                    // remote goes, though Alice's is still out.
                    let bob = self.gui.pips[1].key;
                    self.gui
                        .outside
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(Event::Back(bob));
                } else if self.step == 5 && t > 11.0 {
                    self.step = 6;
                    assert!(tray::shown(self.window), "still in the tray");
                    assert!(!self.gui.out_of_sight(&ctx), "still minimised");
                    assert_eq!(self.gui.pips.len(), 1);
                    assert_eq!(self.gui.tv.as_deref(), Some("bob-id"));
                    assert!(tray::own_window(TITLE).is_none(), "the remote stayed");
                    println!("all checked");
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                assert!(t < 20.0, "stuck at step {}", self.step);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_path_buf();
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([600.0, 400.0]),
            event_loop_builder: Some(Box::new(|b| {
                b.with_any_thread(true);
            })),
            ..Default::default()
        };
        eframe::run_native(
            "ZeroCukru remote test",
            options,
            Box::new(move |cc| {
                let ctx = cc.egui_ctx.clone();
                let mut gui = gui(&data, &ctx);
                gui.snapshot.watches = watched(&["alice", "bob"]);
                gui.pips = vec!["alice-id".into(), "bob-id".into()];
                // Pictures arrive 60 times a second.
                std::thread::spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(16));
                        repaint_all(&ctx);
                    }
                });
                Ok(Box::new(App {
                    gui,
                    began: Instant::now(),
                    step: 0,
                    passes: 0,
                    out: std::env::var("ZC_SHOT_DIR").unwrap().into(),
                    done: Default::default(),
                    window: tray::WindowId(0),
                }))
            }),
        )
        .unwrap();
    }
}
