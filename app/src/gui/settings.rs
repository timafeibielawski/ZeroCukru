//! The Settings tab: a spiral notepad with scrawled notes and doodles.
//! Sound devices, volumes and keeping the app in the tray.

use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, UiBuilder, Vec2,
    pos2, vec2,
};

use super::{Gui, theme};

const PAPER: Color32 = Color32::from_rgb(251, 246, 226);
const PAPER_EDGE: Color32 = Color32::from_rgb(226, 214, 180);
const RULE: Color32 = Color32::from_rgba_unmultiplied_const(120, 160, 214, 110);
const MARGIN: Color32 = Color32::from_rgba_unmultiplied_const(214, 92, 92, 170);
const INK: Color32 = Color32::from_rgb(32, 58, 140);
const RED_PEN: Color32 = Color32::from_rgb(196, 44, 52);
const PENCIL: Color32 = Color32::from_rgba_unmultiplied_const(78, 78, 88, 210);
const COFFEE: Color32 = Color32::from_rgba_unmultiplied_const(120, 72, 30, 60);
const LINE_GAP: f32 = 31.0;
const MARGIN_X: f32 = 70.0;

fn hand(size: f32) -> FontId {
    FontId::new(size, theme::hand())
}

/// A little deterministic wobble, so lines look drawn, not ruled.
fn jitter(seed: u32, i: usize) -> f32 {
    let v = ((seed as f32 * 12.9898 + i as f32 * 78.233).sin() * 43_758.547).fract();
    v * 2.0 - 1.0
}

/// A pen line through `points`, shaken a bit.
fn scribble(p: &egui::Painter, points: &[Pos2], seed: u32, amount: f32, stroke: Stroke) {
    let shaky: Vec<Pos2> = points
        .iter()
        .enumerate()
        .map(|(i, q)| *q + vec2(jitter(seed, i * 2), jitter(seed, i * 2 + 1)) * amount)
        .collect();
    p.add(Shape::line(shaky, stroke));
}

/// A loose circle or ellipse, drawn in one go and overlapping its start.
fn loop_shape(p: &egui::Painter, c: Pos2, r: Vec2, seed: u32, stroke: Stroke) {
    let n = 40;
    let phase = seed as f32 * 1.7;
    let pts: Vec<Pos2> = (0..=n + 3)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU + 0.3;
            // Slow wobble (a hand going round), not per-point noise.
            let k = 1.0 + 0.035 * (a * 2.0 + phase).sin() + 0.015 * (a * 5.0 + phase * 1.3).sin();
            // The end overshoots a little past the start, as pens do.
            let k = k * (1.0 + 0.03 * (i as f32 / n as f32 - 1.0).max(0.0) * 10.0);
            c + vec2(a.cos() * r.x * k, a.sin() * r.y * k)
        })
        .collect();
    p.add(Shape::line(pts, stroke));
}

fn star(p: &egui::Painter, c: Pos2, r: f32, seed: u32, color: Color32) {
    let pts: Vec<Pos2> = (0..=5)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::TAU * 2.0 / 5.0;
            c + vec2(a.cos(), a.sin()) * r
        })
        .collect();
    scribble(p, &pts, seed, 1.0, Stroke::new(1.6, color));
}

/// Three sugar cubes piled up, as a quick pen sketch; `s` is a cube's side.
fn sugar(p: &egui::Painter, c: Pos2, s: f32, seed: u32) {
    let pen = Stroke::new(1.6, RED_PEN);
    let (w, h) = (s * 0.87, s * 0.5);
    for (i, (dx, dy)) in [(-w * 1.08, 0.0), (w * 1.08, 0.0), (0.0, -s * 1.5)]
        .into_iter()
        .enumerate()
    {
        // The middle corner, where the three faces meet.
        let m = c + vec2(dx, dy);
        let rim = [
            vec2(0.0, 0.0),
            vec2(-w, -h),
            vec2(0.0, -2.0 * h),
            vec2(w, -h),
            vec2(0.0, 0.0),
            vec2(0.0, s),
            vec2(-w, s - h),
            vec2(-w, -h),
        ];
        let side = [vec2(w, -h), vec2(w, s - h), vec2(0.0, s)];
        let seed = seed + i as u32 * 7;
        scribble(p, &rim.map(|v| m + v), seed, 0.5, pen);
        scribble(p, &side.map(|v| m + v), seed + 3, 0.5, pen);
    }
}

fn spiral(p: &egui::Painter, c: Pos2, r: f32, seed: u32) {
    let pts: Vec<Pos2> = (0..60)
        .map(|i| {
            let t = i as f32 / 60.0;
            let a = t * std::f32::consts::TAU * 3.0;
            c + vec2(a.cos(), a.sin()) * r * t
        })
        .collect();
    scribble(p, &pts, seed, 0.4, Stroke::new(1.3, PENCIL));
}

/// Our soda can, as a quick pen sketch.
fn can_doodle(p: &egui::Painter, c: Pos2, s: f32, seed: u32) {
    let ink = Stroke::new(1.8, INK);
    let w = 15.0 * s;
    let h = 44.0 * s;
    let top = c.y - h / 2.0;
    let bottom = c.y + h / 2.0;
    loop_shape(p, pos2(c.x, top), vec2(w * 0.86, 3.6 * s), seed, ink);
    scribble(
        p,
        &[
            pos2(c.x - w * 0.86, top),
            pos2(c.x - w, top + 7.0 * s),
            pos2(c.x - w, bottom - 4.0 * s),
        ],
        seed + 1,
        0.7,
        ink,
    );
    scribble(
        p,
        &[
            pos2(c.x + w * 0.86, top),
            pos2(c.x + w, top + 7.0 * s),
            pos2(c.x + w, bottom - 4.0 * s),
        ],
        seed + 2,
        0.7,
        ink,
    );
    let base: Vec<Pos2> = (0..=12)
        .map(|i| {
            let a = i as f32 / 12.0 * std::f32::consts::PI;
            pos2(c.x - a.cos() * w, bottom - 4.0 * s + a.sin() * 4.0 * s)
        })
        .collect();
    scribble(p, &base, seed + 3, 0.5, ink);
    // The slanted zero and some fizz.
    p.text(
        c + vec2(0.0, 2.0 * s),
        Align2::CENTER_CENTER,
        "0",
        hand(22.0 * s),
        RED_PEN,
    );
    for (i, d) in [
        (0, vec2(1.3, -1.6)),
        (1, vec2(1.6, -2.1)),
        (2, vec2(1.1, -2.6)),
    ] {
        loop_shape(
            p,
            c + d * 10.0 * s,
            Vec2::splat(1.6 + i as f32 * 0.6),
            seed + 9 + i,
            Stroke::new(1.0, PENCIL),
        );
    }
}

fn headphones_doodle(p: &egui::Painter, c: Pos2, s: f32, seed: u32) {
    let ink = Stroke::new(2.0, INK);
    let band: Vec<Pos2> = (0..=16)
        .map(|i| {
            let a = std::f32::consts::PI + i as f32 / 16.0 * std::f32::consts::PI;
            c + vec2(a.cos() * 18.0, a.sin() * 18.0) * s
        })
        .collect();
    scribble(p, &band, seed, 0.6, ink);
    for (k, x) in [(0, -18.0), (1, 18.0)] {
        loop_shape(
            p,
            c + vec2(x, 6.0) * s,
            vec2(5.0, 9.0) * s,
            seed + 3 + k,
            ink,
        );
    }
    // Music notes floating off.
    p.text(
        c + vec2(30.0, -14.0) * s,
        Align2::CENTER_CENTER,
        "♪",
        hand(20.0 * s),
        PENCIL,
    );
    p.text(
        c + vec2(42.0, -2.0) * s,
        Align2::CENTER_CENTER,
        "♫",
        hand(17.0 * s),
        PENCIL,
    );
}

/// A taskbar corner with an arrow diving into it: "goes to the tray".
fn tray_doodle(p: &egui::Painter, c: Pos2, s: f32, seed: u32) {
    let ink = Stroke::new(1.7, INK);
    scribble(
        p,
        &[
            c + vec2(-34.0, 14.0) * s,
            c + vec2(34.0, 14.0) * s,
            c + vec2(34.0, 24.0) * s,
            c + vec2(-34.0, 24.0) * s,
            c + vec2(-34.0, 14.0) * s,
        ],
        seed,
        0.6,
        ink,
    );
    loop_shape(
        p,
        c + vec2(18.0, 19.0) * s,
        Vec2::splat(3.0 * s),
        seed + 2,
        Stroke::new(1.4, RED_PEN),
    );
    let arrow: Vec<Pos2> = (0..=10)
        .map(|i| {
            let t = i as f32 / 10.0;
            c + vec2(-22.0 + 38.0 * t, -22.0 + 34.0 * t * t) * s
        })
        .collect();
    scribble(p, &arrow, seed + 4, 0.5, Stroke::new(1.5, PENCIL));
    let tip = *arrow.last().unwrap();
    scribble(
        p,
        &[tip + vec2(-7.0, -2.0) * s, tip, tip + vec2(-1.0, -7.0) * s],
        seed + 5,
        0.3,
        Stroke::new(1.5, PENCIL),
    );
}

fn smiley(p: &egui::Painter, c: Pos2, r: f32, seed: u32) {
    let st = Stroke::new(1.5, PENCIL);
    loop_shape(p, c, Vec2::splat(r), seed, st);
    p.circle_filled(c + vec2(-r * 0.35, -r * 0.25), 1.6, PENCIL);
    p.circle_filled(c + vec2(r * 0.35, -r * 0.25), 1.6, PENCIL);
    let mouth: Vec<Pos2> = (0..=8)
        .map(|i| {
            let a = 0.35 + i as f32 / 8.0 * 2.44;
            c + vec2(a.cos(), a.sin()) * r * 0.55
        })
        .collect();
    scribble(p, &mouth, seed + 1, 0.3, st);
}

/// Two wavy lines under a heading.
fn underline(p: &egui::Painter, from: Pos2, width: f32, seed: u32, color: Color32) {
    for k in 0..2 {
        let pts: Vec<Pos2> = (0..=12)
            .map(|i| {
                let t = i as f32 / 12.0;
                from + vec2(t * width, k as f32 * 4.0 + (t * 9.0 + k as f32).sin() * 1.2)
            })
            .collect();
        scribble(p, &pts, seed + k, 0.6, Stroke::new(1.6, color));
    }
}

/// The paper itself: shadow, ruled lines, margin, spiral, a coffee ring.
fn paper(p: &egui::Painter, r: Rect) {
    p.rect_filled(
        r.translate(vec2(5.0, 7.0)),
        4.0,
        Color32::from_black_alpha(90),
    );
    p.rect_filled(r, 3.0, PAPER);
    // Aged edges.
    for i in 0..6 {
        let inset = i as f32 * 1.5;
        p.rect_stroke(
            r.shrink(inset),
            3.0,
            Stroke::new(1.5, PAPER_EDGE.gamma_multiply(0.35 - i as f32 * 0.05)),
            egui::StrokeKind::Inside,
        );
    }
    let mut y = r.top() + 86.0;
    while y < r.bottom() - 12.0 {
        p.hline(r.left() + 8.0..=r.right() - 8.0, y, Stroke::new(1.0, RULE));
        y += LINE_GAP;
    }
    p.vline(
        r.left() + MARGIN_X - 8.0,
        r.top() + 4.0..=r.bottom() - 4.0,
        Stroke::new(1.2, MARGIN),
    );
    p.vline(
        r.left() + MARGIN_X - 4.0,
        r.top() + 4.0..=r.bottom() - 4.0,
        Stroke::new(0.8, MARGIN),
    );
    // Spiral binding: punched holes with a wire coil over the edge.
    let mut y = r.top() + 22.0;
    while y < r.bottom() - 14.0 {
        let hole = pos2(r.left() + 22.0, y);
        p.circle_filled(hole, 5.5, Color32::from_rgb(40, 34, 38));
        let coil: Vec<Pos2> = (0..=10)
            .map(|i| {
                let a = std::f32::consts::PI * (0.55 + i as f32 / 10.0 * 1.0);
                hole + vec2(a.cos() * 22.0 + 4.0, a.sin() * 9.0 - 2.0)
            })
            .collect();
        p.add(Shape::line(
            coil.clone(),
            Stroke::new(3.2, Color32::from_rgb(70, 70, 78)),
        ));
        p.add(Shape::line(
            coil,
            Stroke::new(1.2, Color32::from_rgb(210, 210, 220)),
        ));
        y += 30.0;
    }
    // A coffee mug was here.
    let c = pos2(r.right() - 120.0, r.bottom() - 90.0);
    for (k, rad) in [(0u32, 46.0f32), (1, 44.0), (2, 47.5)] {
        loop_shape(
            p,
            c,
            Vec2::splat(rad),
            40 + k,
            Stroke::new(3.0 - k as f32, COFFEE),
        );
    }
}

/// The big sketch for the empty bottom of the page: a can with a face
/// waving at a microphone, saying something through a speech bubble.
fn scene(p: &egui::Painter, area: Rect) {
    if area.height() < 170.0 || area.width() < 360.0 {
        return;
    }
    let s = (area.height() / 230.0).clamp(0.8, 1.6);
    let base = pos2(area.left() + 90.0 * s, area.bottom() - 30.0 * s);
    let ink = Stroke::new(2.0, INK);
    // The can, big, with a face and waving arms.
    let c = base + vec2(0.0, -62.0 * s);
    can_doodle(p, c, 2.6 * s, 70);
    for (k, sx) in [(0, -9.0), (1, 9.0)] {
        loop_shape(
            p,
            c + vec2(sx * s, -32.0 * s),
            vec2(2.5, 3.5) * s,
            71 + k,
            ink,
        );
    }
    scribble(
        p,
        &[
            c + vec2(-39.0, 0.0) * s,
            c + vec2(-58.0, -22.0) * s,
            c + vec2(-52.0, -40.0) * s,
        ],
        74,
        0.8,
        ink,
    );
    scribble(
        p,
        &[
            c + vec2(39.0, 0.0) * s,
            c + vec2(62.0, -12.0) * s,
            c + vec2(78.0, -34.0) * s,
        ],
        75,
        0.8,
        ink,
    );
    // Wave lines by the raised hand.
    for k in 0..3 {
        let o = c + vec2(-64.0 - k as f32 * 5.0, -46.0 - k as f32 * 4.0) * s;
        scribble(
            p,
            &[o, o + vec2(-6.0, -5.0) * s],
            76 + k,
            0.3,
            Stroke::new(1.3, PENCIL),
        );
    }
    // Pencil hatching for its shadow.
    for k in 0..9 {
        let x = base.x - 34.0 * s + k as f32 * 9.0 * s;
        scribble(
            p,
            &[
                pos2(x, base.y + 6.0 * s),
                pos2(x + 14.0 * s, base.y - 2.0 * s),
            ],
            80 + k,
            0.4,
            Stroke::new(1.0, PENCIL),
        );
    }
    // A microphone on a little stand, to the right.
    let m = base + vec2(190.0, -40.0) * s;
    loop_shape(p, m + vec2(0.0, -30.0) * s, vec2(13.0, 18.0) * s, 90, ink);
    for k in 0..3 {
        let y = m.y - 36.0 * s + k as f32 * 7.0 * s;
        scribble(
            p,
            &[pos2(m.x - 9.0 * s, y), pos2(m.x + 9.0 * s, y)],
            91 + k,
            0.3,
            Stroke::new(1.0, INK),
        );
    }
    let cup: Vec<Pos2> = (0..=10)
        .map(|i| {
            let a = i as f32 / 10.0 * std::f32::consts::PI;
            m + vec2(-a.cos() * 20.0, -12.0 + a.sin() * 14.0) * s
        })
        .collect();
    scribble(p, &cup, 95, 0.4, ink);
    scribble(
        p,
        &[m + vec2(0.0, 2.0) * s, m + vec2(0.0, 30.0) * s],
        96,
        0.4,
        ink,
    );
    scribble(
        p,
        &[m + vec2(-18.0, 32.0) * s, m + vec2(18.0, 32.0) * s],
        97,
        0.5,
        ink,
    );
    // Speech bubble from the can.
    let b = c + vec2(130.0, -96.0) * s;
    loop_shape(p, b, vec2(84.0, 30.0) * s, 100, Stroke::new(1.8, INK));
    scribble(
        p,
        &[
            b + vec2(-52.0, 22.0) * s,
            c + vec2(28.0, -52.0) * s,
            b + vec2(-30.0, 28.0) * s,
        ],
        101,
        0.5,
        Stroke::new(1.8, INK),
    );
    p.text(
        b,
        Align2::CENTER_CENTER,
        "testing... 1, 2, fizz!",
        hand(19.0 * s),
        RED_PEN,
    );
    // Sparkles.
    star(p, b + vec2(104.0, -18.0) * s, 7.0 * s, 102, RED_PEN);
    star(p, m + vec2(40.0, -46.0) * s, 5.0 * s, 103, INK);
}

/// A hand-drawn tick box with its label; returns whether it was clicked.
fn tick(ui: &mut egui::Ui, on: &mut bool, label: &str, seed: u32) -> egui::Response {
    let galley = ui.painter().layout(
        label.to_string(),
        hand(21.0),
        INK,
        ui.available_width() - 40.0,
    );
    let size = vec2(32.0 + galley.size().x, galley.size().y.max(24.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let b = Rect::from_center_size(
        pos2(rect.left() + 11.0, rect.top() + 13.0),
        Vec2::splat(17.0),
    );
    scribble(
        p,
        &[
            b.left_top(),
            b.right_top(),
            b.right_bottom(),
            b.left_bottom(),
            b.left_top() + vec2(1.0, -1.0),
        ],
        seed,
        0.9,
        Stroke::new(1.7, INK),
    );
    if *on {
        scribble(
            p,
            &[
                b.left_center() + vec2(1.0, -1.0),
                b.center_bottom() + vec2(-1.0, -1.0),
                b.right_top() + vec2(5.0, -6.0),
            ],
            seed + 7,
            0.6,
            Stroke::new(2.6, RED_PEN),
        );
    }
    if resp.hovered() {
        p.hline(
            rect.left() + 32.0..=rect.left() + 32.0 + galley.size().x,
            rect.bottom(),
            Stroke::new(1.0, PENCIL),
        );
    }
    p.galley(pos2(rect.left() + 32.0, rect.top()), galley, INK);
    if resp.clicked() {
        *on = !*on;
    }
    resp
}

/// The Settings sections, in page order, for the jump links at the top.
const SECTIONS: [&str; 6] = ["Sound", "Voice", "Chat", "Window", "Files", "Updates"];

/// Underlined red-pen words that act as a button.
fn link(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(hand(19.0))
                .color(RED_PEN)
                .underline(),
        )
        .sense(Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(hand(17.0)).color(PENCIL));
}

fn heading(ui: &mut egui::Ui, text: &str, seed: u32) -> Rect {
    let r = ui
        .label(RichText::new(text).font(hand(28.0)).color(RED_PEN))
        .rect;
    underline(
        ui.painter(),
        r.left_bottom() + vec2(0.0, 1.0),
        r.width() + 8.0,
        seed,
        RED_PEN,
    );
    ui.add_space(6.0);
    r
}

/// A device picker in the notepad's ink.
fn device_pick(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    chosen: &Option<String>,
    devices: &[zc_voice::DeviceInfo],
) -> Option<Option<String>> {
    let mut changed = None;
    // Wraps the picker under its label on a narrow page: a row wider than
    // the page would widen every row after it.
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(label).font(hand(21.0)).color(INK));
        let current = chosen
            .as_ref()
            .and_then(|c| devices.iter().find(|d| &d.id == c))
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "Windows' default".into());
        let combo = egui::ComboBox::from_id_salt(id)
            .width(
                (ui.available_width() - 20.0)
                    .clamp(120.0, 380.0)
                    .min(ui.max_rect().width() - 20.0),
            )
            .selected_text(
                RichText::new(super::shorten(&current, 46))
                    .font(hand(19.0))
                    .color(INK),
            )
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        chosen.is_none(),
                        RichText::new("Windows' default").font(hand(19.0)),
                    )
                    .clicked()
                {
                    changed = Some(None);
                }
                for d in devices {
                    let on = chosen.as_deref() == Some(d.id.as_str());
                    if ui
                        .selectable_label(on, RichText::new(&d.name).font(hand(19.0)))
                        .clicked()
                    {
                        changed = Some(Some(d.id.clone()));
                    }
                }
            });
        // The design screenshot test clicks the microphone menu open.
        #[cfg(test)]
        if id == "zc-mic" {
            *super::MIC_MENU_AT.lock().unwrap() = Some(combo.response.rect.center());
        }
        #[cfg(not(test))]
        let _ = combo;
    });
    changed
}

impl Gui {
    /// Toolbar: an update going in. Nothing to press: it does so by itself.
    pub(super) fn update_status(&mut self, ui: &mut egui::Ui) {
        let label = match &self.update {
            super::Update::Applying(r, _) => format!("Getting {}…", r.version),
            super::Update::Installing(r, _) => format!("Starting {}…", r.version),
            _ => return,
        };
        ui.spinner();
        ui.label(RichText::new(label).color(theme::MUTED));
    }

    /// The switch for starting with Windows and coming back after a crash.
    /// Folded away, and turning it off is asked twice, because losing it by
    /// accident means quietly missing messages.
    fn background_note(&mut self, ui: &mut egui::Ui) {
        let open_id = egui::Id::unique("settings-background");
        let sure_id = egui::Id::unique("settings-background-sure");
        let flag = |ui: &egui::Ui, id| ui.ctx().data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
        let set = |ui: &egui::Ui, id, v: bool| ui.ctx().data_mut(|d| d.insert_temp(id, v));
        let open = flag(ui, open_id);
        let more = ui
            .add(
                egui::Label::new(
                    RichText::new(if open { "less" } else { "more" })
                        .font(hand(15.0))
                        .color(PENCIL),
                )
                .sense(Sense::click()),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if more.clicked() {
            set(ui, open_id, !open);
            set(ui, sure_id, false);
        }
        if !open {
            return;
        }
        let label = if zerocukru::update::installed() {
            "Start with Windows and come back after a crash"
        } else {
            "Come back after a crash"
        };
        let mut on = self.background;
        if tick(ui, &mut on, label, 62).clicked() {
            if on {
                self.set_background(true);
            } else {
                set(ui, sure_id, true);
            }
        }
        if self.background && flag(ui, sure_id) {
            note(ui, "Off means no messages or calls until you open it.");
            ui.horizontal(|ui| {
                if link(ui, "keep it on").clicked() {
                    set(ui, sure_id, false);
                }
                ui.add_space(14.0);
                if link(ui, "turn it off").clicked() {
                    set(ui, sure_id, false);
                    self.set_background(false);
                }
            });
        }
    }

    /// With LAN play off: the way to take its Windows service away too.
    #[cfg(windows)]
    fn lan_removal(&mut self, ui: &mut egui::Ui) {
        use zc_lan::service;
        // Looked up now and then only: it reads the registry.
        let id = egui::Id::unique("settings-lan-there");
        let time = ui.input(|i| i.time);
        let known = ui.ctx().data(|d| d.get_temp::<(f64, bool)>(id));
        let there = match known {
            Some((at, there)) if time - at < 2.0 => there,
            _ => {
                let there = service::ready();
                ui.ctx().data_mut(|d| d.insert_temp(id, (time, there)));
                there
            }
        };
        if !self.lan && there && link(ui, "remove it from this PC").clicked() {
            let _ = std::fs::remove_file(self.data_dir.join("lan-asked"));
            std::thread::spawn(|| service::ask(service::REMOVE));
        }
    }

    fn updates_notes(&mut self, ui: &mut egui::Ui) {
        let status = match &self.update {
            super::Update::Idle => format!("Version {}", zerocukru::update::VERSION),
            super::Update::Checking(_) => "Checking...".into(),
            super::Update::UpToDate => {
                format!("Version {} is the newest", zerocukru::update::VERSION)
            }
            super::Update::Found(r) => format!("{} installs after this call", r.version),
            super::Update::Applying(r, _) => format!("Getting {}...", r.version),
            super::Update::Installing(r, _) => format!("Starting {}...", r.version),
            super::Update::Ready(r, _) => {
                format!("{} installs in a moment", r.version)
            }
            super::Update::Failed(e) => format!("Couldn't check: {e}"),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(status).font(hand(20.0)).color(INK));
            let busy = matches!(
                self.update,
                super::Update::Checking(_)
                    | super::Update::Applying(..)
                    | super::Update::Installing(..)
            );
            if !busy && link(ui, "check now").clicked() {
                self.check_updates_now(ui.ctx());
            }
        });
        note(ui, "Updates install by themselves in the background.");
        // Looked up once a while: this is drawn many times a second.
        let id = egui::Id::unique("settings-crashes");
        let time = ui.input(|i| i.time);
        let known: Option<(f64, bool)> = ui.ctx().data(|d| d.get_temp(id));
        let there = match known {
            Some((at, there)) if time - at < 5.0 => there,
            _ => {
                let there = zerocukru::crash::report().is_some();
                ui.ctx().data_mut(|d| d.insert_temp(id, (time, there)));
                there
            }
        };
        if there
            && link(ui, "copy crash report").clicked()
            && let Some(text) = zerocukru::crash::report()
        {
            ui.ctx().copy_text(text);
            self.note(
                "Crash report copied. Paste it to whoever helps.".into(),
                false,
            );
        }
    }

    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let r = Rect::from_min_max(
            full.min + vec2(6.0, 6.0),
            pos2(full.max.x - 10.0, full.max.y - 10.0),
        );
        ui.allocate_rect(full, Sense::hover());
        paper(ui.painter(), r);

        // Doodles in the margins and corners.
        // A narrow page gives the right margin to the writing instead.
        let roomy = r.width() >= 640.0;
        let p = ui.painter_at(r);
        if roomy {
            super::theme::paint_can(
                &p,
                Rect::from_center_size(
                    pos2(r.right() - 70.0, r.top() + 62.0),
                    egui::Vec2::splat(84.0),
                ),
                None,
            );
            star(&p, pos2(r.right() - 130.0, r.top() + 34.0), 9.0, 5, RED_PEN);
            star(&p, pos2(r.right() - 28.0, r.top() + 112.0), 6.0, 6, INK);
        }
        sugar(&p, pos2(r.left() + 46.0, r.bottom() - 40.0), 11.0, 8);
        spiral(&p, pos2(r.right() - 40.0, r.bottom() - 36.0), 16.0, 11);
        smiley(&p, pos2(r.left() + 45.0, r.top() + 150.0), 12.0, 13);

        let inner = Rect::from_min_max(
            pos2(r.left() + MARGIN_X + 10.0, r.top() + 14.0),
            pos2(
                r.right() - if roomy { 150.0 } else { 24.0 },
                r.bottom() - 10.0,
            ),
        );
        let mut page = ui.new_child(UiBuilder::new().max_rect(inner));
        {
            let v = page.visuals_mut();
            v.override_text_color = Some(INK);
            v.window_fill = PAPER;
            v.extreme_bg_color = PAPER;
            for w in [
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
                &mut v.widgets.open,
            ] {
                w.weak_bg_fill = Color32::from_rgba_unmultiplied(32, 58, 140, 14);
                w.bg_fill = w.weak_bg_fill;
                w.bg_stroke = Stroke::new(1.2, INK);
                w.fg_stroke = Stroke::new(1.4, INK);
            }
            v.widgets.hovered.weak_bg_fill = Color32::from_rgba_unmultiplied(32, 58, 140, 30);
            v.selection.bg_fill = Color32::from_rgba_unmultiplied(196, 44, 52, 60);
            v.selection.stroke = Stroke::new(1.0, RED_PEN);
        }
        page.spacing_mut().item_spacing.y = 8.0;
        // Scrolls when the window is too short for every note.
        egui::ScrollArea::vertical()
            .id_salt("settings-page")
            .auto_shrink([false, true])
            .show(&mut page, |ui| self.settings_contents(ui));
        // Whatever room the notes left goes to the big doodle.
        let used = page.min_rect().bottom() + 24.0;
        scene(
            &ui.painter_at(r),
            Rect::from_min_max(
                pos2(r.left() + MARGIN_X + 10.0, used),
                pos2(r.right() - 60.0, r.bottom() - 40.0),
            ),
        );
    }

    fn settings_contents(&mut self, ui: &mut egui::Ui) {
        // Jump links to each section, so nothing is a long scroll away.
        let jump_id = egui::Id::unique("settings-jump");
        let mut jump: Option<&'static str> = ui.ctx().data(|d| d.get_temp(jump_id));
        ui.horizontal_wrapped(|ui| {
            for (i, name) in SECTIONS.iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new("\u{00B7}").font(hand(20.0)).color(PENCIL));
                }
                if link(ui, name).clicked() {
                    jump = Some(name);
                }
            }
        });
        ui.add_space(10.0);
        let mut section = |ui: &mut egui::Ui, name: &'static str, seed: u32| {
            let h = heading(ui, name, seed);
            if jump == Some(name) {
                ui.scroll_to_rect(h.expand(4.0), Some(egui::Align::TOP));
                jump = None;
            }
            h
        };

        // ---- sound
        let h = section(ui, "Sound", 30);
        headphones_doodle(
            ui.painter(),
            pos2(h.right() + 44.0, h.center().y + 2.0),
            0.9,
            31,
        );
        let media = self.media.clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Notifications").font(hand(21.0)).color(INK));
            let r = ui.add(
                egui::Slider::new(&mut self.cue_volume, 0.0..=super::CUE_VOLUME_MAX)
                    .show_value(false)
                    .step_by(0.05),
            );
            ui.label(
                RichText::new(format!("{:.0}%", self.cue_volume * 100.0))
                    .font(hand(19.0))
                    .color(INK),
            );
            if r.double_clicked() {
                self.cue_volume = 1.0;
            }
            // Saved, and heard once, when the slider is let go.
            if r.drag_stopped() || r.double_clicked() || (r.changed() && !r.dragged()) {
                self.save_window_prefs();
                if let Some(m) = &media {
                    m.set_cue_volume(self.cue_volume);
                    m.message_chime();
                }
            }
        })
        .response
        .on_hover_text("Message, join and leave sounds. Double-click for 100%");
        match &media {
            // The design screenshot shows the menus with made-up devices.
            None if cfg!(test) && std::env::var("ZC_SHOT_MENU").is_ok() => {
                let mics: Vec<zc_voice::DeviceInfo> = ["Headset Microphone", "Webcam Mic"]
                    .iter()
                    .map(|n| zc_voice::DeviceInfo {
                        id: n.to_string(),
                        name: n.to_string(),
                    })
                    .collect();
                device_pick(ui, "zc-mic", "Microphone", &None, &mics);
                device_pick(ui, "zc-speakers", "Speakers", &None, &mics);
            }
            None => note(ui, "Sign in to pick your mic and speakers."),
            Some(media) => {
                if self.devices.is_none() {
                    self.devices = Some((zc_voice::input_devices(), zc_voice::output_devices()));
                }
                let (inputs, outputs) = self.devices.clone().unwrap_or_default();
                let mut choice = media.devices();
                let mut changed = false;
                if let Some(c) = device_pick(ui, "zc-mic", "Microphone", &choice.input, &inputs) {
                    choice.input = c;
                    changed = true;
                }
                if let Some(c) =
                    device_pick(ui, "zc-speakers", "Speakers", &choice.output, &outputs)
                {
                    choice.output = c;
                    changed = true;
                }
                if changed {
                    media.set_devices(choice);
                    // Applies at once if a call or a watched stream is open.
                    self.command("/voice restart");
                }
                if link(ui, "refresh device list").clicked() {
                    self.devices = None;
                    self.command("/voice restart");
                }
            }
        }
        ui.add_space(14.0);

        // ---- voice
        section(ui, "Voice", 36);
        match &media {
            None => note(ui, "Sign in first."),
            Some(media) => {
                let mut fx = media.effects();
                let before = fx;
                tick(ui, &mut fx.noise, "Remove background noise", 32);
                tick(ui, &mut fx.echo, "Remove echo", 33);
                tick(ui, &mut fx.auto_volume, "Even out my volume", 34);
                tick(ui, &mut fx.focus, "Voice focus", 35);
                if fx != before {
                    media.set_effects(fx);
                }
            }
        }
        let mut lan = self.lan;
        if tick(ui, &mut lan, "LAN games with people in my call", 37).clicked() {
            self.set_lan(lan);
        }
        let mut around = self.around;
        if tick(ui, &mut around, "Go around VPN", 38)
            .on_hover_text(
                "Calls and messages skip your VPN, which is often faster. \
                 Others can then see your real internet address.",
            )
            .clicked()
        {
            self.around = around;
            self.save_window_prefs();
        }
        if self.around != self.around_was {
            ui.horizontal(|ui| {
                note(ui, "Changes after a restart.");
                if link(ui, "restart now").clicked() {
                    self.restart(ui.ctx());
                }
            });
        }
        #[cfg(windows)]
        self.lan_removal(ui);
        ui.add_space(14.0);

        // ---- chat
        section(ui, "Chat", 60);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Text size").font(hand(21.0)).color(INK));
            let mut size = self.chat_text;
            let r = ui.add(
                egui::Slider::new(&mut size, super::CHAT_TEXT_MIN..=super::CHAT_TEXT_MAX)
                    .show_value(false)
                    .step_by(0.05),
            );
            ui.label(
                RichText::new(format!("{:.0}%", size * 100.0))
                    .font(hand(19.0))
                    .color(INK),
            );
            if r.double_clicked() {
                size = 1.0;
            }
            if size != self.chat_text {
                self.chat_text = size;
            }
            // Saved once the slider is let go, not on every step.
            if r.drag_stopped() || r.double_clicked() || (r.changed() && !r.dragged()) {
                self.save_window_prefs();
            }
        })
        .response
        .on_hover_text("Double-click the slider for 100%");
        let mut notify = self.notify;
        if tick(ui, &mut notify, "Notify me about new messages", 62).clicked() {
            self.set_notify(notify);
        }
        let mut sound = self.message_sound;
        if tick(ui, &mut sound, "Sound for new messages", 63).clicked() {
            self.message_sound = sound;
            self.save_window_prefs();
        }
        ui.add_space(14.0);

        // ---- window
        let h = section(ui, "Window", 50);
        tray_doodle(
            ui.painter(),
            pos2(h.right() + 52.0, h.center().y - 2.0),
            0.9,
            51,
        );
        let mut tray = self.close_to_tray;
        if tick(ui, &mut tray, "Keep running in the tray when closed", 61).clicked() {
            self.set_close_to_tray(tray);
        }
        if self.close_to_tray && self.tray.is_none() && self.app_window.is_some() {
            ui.label(
                RichText::new("Windows gave no tray icon, so closing quits.")
                    .font(hand(17.0))
                    .color(RED_PEN),
            );
        }
        self.background_note(ui);
        ui.add_space(14.0);

        // ---- files
        section(ui, "Files", 40);
        match &media {
            None => note(ui, "Sign in first."),
            Some(media) => {
                let mut speed = media.speed();
                let before = speed;
                let kbs = |ui: &mut egui::Ui, label: &str, v: &mut u32| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).font(hand(21.0)).color(INK));
                        ui.add(
                            egui::DragValue::new(v)
                                .range(0..=1_000_000)
                                .speed(50.0)
                                .suffix(" KB/s")
                                .custom_formatter(|n, _| {
                                    if n == 0.0 {
                                        "no limit".into()
                                    } else {
                                        format!("{n:.0} KB/s")
                                    }
                                }),
                        );
                    });
                };
                kbs(ui, "Upload limit", &mut speed.up);
                kbs(ui, "Download limit", &mut speed.down);
                tick(
                    ui,
                    &mut speed.slow_when_busy,
                    "Slow files down during calls",
                    41,
                );
                if speed.slow_when_busy {
                    kbs(ui, "      to", &mut speed.busy);
                }
                if speed != before {
                    media.set_speed(speed);
                }
            }
        }
        ui.add_space(14.0);

        // ---- updates
        let h = section(ui, "Updates", 70);
        star(
            ui.painter(),
            pos2(h.right() + 22.0, h.center().y),
            8.0,
            71,
            RED_PEN,
        );
        self.updates_notes(ui);
        ui.add_space(8.0);
        ui.ctx().data_mut(|d| match jump {
            Some(j) => {
                d.insert_temp(jump_id, j);
            }
            None => {
                d.remove::<&'static str>(jump_id);
            }
        });
    }
}
