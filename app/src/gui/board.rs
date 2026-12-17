//! The pictures pinned on the board, and the masonry layout that places pins
//! in columns as a Pinterest board does. Everything is drawn here, so no
//! images are shipped: a magazine cover with cat-eye glasses and red lips, a
//! pomegranate, a katakana poster and the soda can.

use std::f32::consts::TAU;

use eframe::egui;
use egui::epaint::CubicBezierShape;
use egui::{
    Align2, Color32, FontFamily, FontId, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke,
    Ui, Vec2, pos2, vec2,
};

use super::theme::{self, ACCENT, ACCENT_HOT, INK, PAPER, PIN_RADIUS};

#[derive(Clone, Copy)]
pub enum Art {
    Cover,
    Pomegranate,
    Poster,
    Can,
}

/// Places pins of the given height-to-width `ratios` in `cols` columns,
/// each pin in the shortest column so far. Returns the pins' rects and the
/// height of the tallest column.
pub fn masonry(
    origin: Pos2,
    width: f32,
    cols: usize,
    gap: f32,
    ratios: &[f32],
) -> (Vec<Rect>, f32) {
    let cols = cols.max(1);
    let col_width = (width - gap * (cols - 1) as f32) / cols as f32;
    let mut heights = vec![0.0f32; cols];
    let mut rects = Vec::with_capacity(ratios.len());
    for ratio in ratios {
        let (i, _) = heights
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(b.1))
            .unwrap_or((0, &0.0));
        let min = pos2(
            origin.x + i as f32 * (col_width + gap),
            origin.y + heights[i],
        );
        let height = col_width * ratio;
        rects.push(Rect::from_min_size(min, vec2(col_width, height)));
        heights[i] += height + gap;
    }
    let tallest = heights.iter().copied().fold(0.0, f32::max);
    (rects, (tallest - gap).max(0.0))
}

/// Paints a picture pin filling `rect`, with its shadow.
pub fn paint(ctx: &egui::Context, painter: &Painter, rect: Rect, art: Art) {
    painter.add(theme::pin_shadow(rect, false));
    let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    match art {
        Art::Cover => cover(&p, rect),
        Art::Pomegranate => pomegranate_pin(&p, rect),
        Art::Poster => poster(&p, rect),
        Art::Can => can_pin(ctx, &p, rect),
    }
}

/// A pin you click: a big icon, a serif title and a line under it.
pub fn action_pin(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    glyph: char,
    title: &str,
    sub: &str,
    red: bool,
) -> Response {
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let lifted = resp.hovered();
    let rect = if lifted {
        rect.translate(vec2(0.0, -3.0))
    } else {
        rect
    };
    let p = ui.painter();
    p.add(theme::pin_shadow(rect, lifted));
    let (fill, fg, faint) = if red {
        (
            ACCENT,
            Color32::WHITE,
            Color32::from_rgba_unmultiplied(255, 255, 255, 200),
        )
    } else {
        (PAPER, INK, Color32::from_rgb(112, 100, 106))
    };
    p.rect_filled(rect, PIN_RADIUS, fill);
    let pad = 14.0;
    let width = rect.width() - pad * 2.0;
    let sub = p.layout(sub.to_string(), FontId::proportional(12.0), faint, width);
    let title = p.layout(
        title.to_string(),
        FontId::new(
            (rect.width() * 0.12).clamp(16.0, 22.0),
            theme::serif_italic(),
        ),
        fg,
        width,
    );
    let sub_top = rect.bottom() - pad - sub.size().y;
    let title_top = sub_top - 2.0 - title.size().y;
    let icon = theme::icon_or(glyph, "");
    let icon_size = 26.0;
    if !icon.is_empty() && rect.top() + pad + icon_size + 6.0 < title_top {
        p.text(
            rect.left_top() + vec2(pad, pad),
            Align2::LEFT_TOP,
            icon,
            FontId::proportional(icon_size),
            fg,
        );
    }
    p.galley(pos2(rect.left() + pad, sub_top), sub, faint);
    p.galley(pos2(rect.left() + pad, title_top), title, fg);
    if lifted {
        p.rect_stroke(
            rect,
            PIN_RADIUS,
            Stroke::new(2.0, if red { Color32::WHITE } else { ACCENT }),
            egui::StrokeKind::Inside,
        );
    }
    resp
}

fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// 0..1 from a seed.
fn unit(seed: u32) -> f32 {
    (hash(seed) & 0xffff) as f32 / 65535.0
}

fn bezier(points: [Pos2; 4]) -> Vec<Pos2> {
    CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::NONE)
        .flatten(Some(0.2))
}

/// The font size at which `text` is `width` wide.
fn fit(p: &Painter, text: &str, family: FontFamily, width: f32, tracking: f32) -> f32 {
    let probe = theme::tracked(p, text, FontId::new(40.0, family), INK, 40.0 * tracking);
    40.0 * width / probe.size().x.max(1.0)
}

// ---- the magazine cover -------------------------------------------------------

fn cover(p: &Painter, rect: Rect) {
    p.rect_filled(rect, PIN_RADIUS, PAPER);
    let pad = rect.width() * 0.08;
    let inner = rect.width() - pad * 2.0;
    let size = fit(p, "ZEROCUKRU", theme::masthead(), inner, 0.1);
    let mast = theme::tracked(
        p,
        "ZEROCUKRU",
        FontId::new(size, theme::masthead()),
        INK,
        size * 0.1,
    );
    let top = rect.top() + pad * 0.7;
    p.galley(pos2(rect.left() + pad, top), mast.clone(), INK);
    let mut y = top + mast.size().y;
    p.text(
        pos2(rect.left() + pad, y),
        Align2::LEFT_TOP,
        "No. 01",
        FontId::new(10.0, theme::serif_italic()),
        INK,
    );
    if theme::have_kana() {
        let kana = theme::tracked(
            p,
            theme::KANA,
            FontId::new(10.0, FontFamily::Proportional),
            ACCENT,
            2.0,
        );
        p.galley(pos2(rect.right() - pad - kana.size().x, y), kana, ACCENT);
    }
    y += 16.0;
    p.hline(
        rect.left() + pad..=rect.right() - pad,
        y,
        Stroke::new(1.0, INK),
    );
    let art = Rect::from_min_max(
        pos2(rect.left() + pad, y + 6.0),
        pos2(rect.right() - pad, rect.bottom() - rect.height() * 0.36),
    );
    glasses_and_lips(p, art);
    // Cover lines.
    let line = (rect.width() * 0.1).clamp(12.0, 22.0);
    let mut y = rect.bottom() - pad;
    p.text(
        pos2(rect.left() + pad, y),
        Align2::LEFT_BOTTOM,
        "talk · stream · together",
        FontId::proportional(9.5),
        Color32::from_rgb(90, 80, 86),
    );
    y -= 13.0;
    p.text(
        pos2(rect.left() + pad, y),
        Align2::LEFT_BOTTOM,
        "issue",
        FontId::new(line, theme::serif_italic()),
        ACCENT,
    );
    y -= line * 1.05;
    p.text(
        pos2(rect.left() + pad, y),
        Align2::LEFT_BOTTOM,
        "the sugar-free",
        FontId::new(line, theme::serif_italic()),
        INK,
    );
    // A barcode, as on any magazine, where there is room for it.
    if rect.width() < 190.0 {
        return;
    }
    let bars = Rect::from_min_size(
        pos2(rect.right() - pad - 34.0, rect.bottom() - pad - 34.0),
        vec2(34.0, 18.0),
    );
    p.rect_filled(bars.expand(2.0), 0.0, Color32::WHITE);
    let mut x = bars.left();
    let mut i = 0;
    while x < bars.right() {
        let w = if hash(i + 7).is_multiple_of(3) {
            2.0
        } else {
            1.0
        };
        if hash(i).is_multiple_of(2) {
            p.rect_filled(
                Rect::from_min_size(pos2(x, bars.top()), vec2(w, bars.height())),
                0.0,
                INK,
            );
        }
        x += w + 0.6;
        i += 1;
    }
}

/// Cat-eye glasses over red lips, a fashion-page graphic.
pub fn glasses_and_lips(p: &Painter, rect: Rect) {
    let cx = rect.center().x;
    let total = rect.width().min(rect.height() * 1.6) * 0.92;
    let lens_w = total * 0.4;
    let lens_h = lens_w * 0.6;
    let eye_y = rect.top() + rect.height() * 0.34;
    let offset = total * 0.29;
    let stroke = Stroke::new((lens_w * 0.075).max(2.0), INK);
    for side in [-1.0f32, 1.0] {
        let c = pos2(cx + side * offset, eye_y);
        let outline = lens(c, lens_w, lens_h, side);
        p.add(theme::fan(
            &outline,
            c,
            Color32::from_rgba_unmultiplied(70, 60, 80, 40),
        ));
        p.add(Shape::closed_line(outline, stroke));
        // A glint on the glass.
        let g = c + vec2(-lens_w * 0.18, -lens_h * 0.12);
        p.line_segment(
            [g, g + vec2(lens_w * 0.12, -lens_h * 0.14)],
            Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 220)),
        );
        // The arm, and a gold stud at the corner.
        let corner = c + vec2(side * lens_w * 0.6, -lens_h * 1.02);
        p.line_segment(
            [corner, corner + vec2(side * lens_w * 0.16, lens_h * 0.08)],
            stroke,
        );
        p.circle_filled(corner, stroke.width * 0.6, theme::GOLD);
    }
    let left = pos2(cx - offset + lens_w * 0.47, eye_y - lens_h * 0.12);
    let right = pos2(cx + offset - lens_w * 0.47, eye_y - lens_h * 0.12);
    let gap = right.x - left.x;
    p.add(Shape::line(
        bezier([
            left,
            left + vec2(gap * 0.3, -lens_h * 0.3),
            right + vec2(-gap * 0.3, -lens_h * 0.3),
            right,
        ]),
        stroke,
    ));
    lips(p, pos2(cx, rect.top() + rect.height() * 0.8), total * 0.5);
}

/// One cat-eye lens: a rounded rectangle whose outer top corner sweeps up.
/// `side` is -1 for the left lens, 1 for the right.
fn lens(center: Pos2, w: f32, h: f32, side: f32) -> Vec<Pos2> {
    let n = 56;
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * TAU;
            let (c, s) = (a.cos(), a.sin());
            let mut x = c.signum() * c.abs().sqrt() * w / 2.0;
            let mut y = s.signum() * s.abs().sqrt() * h / 2.0;
            let out = (x * side / (w / 2.0)).max(0.0);
            let inn = (-x * side / (w / 2.0)).max(0.0);
            if y < 0.0 {
                let up = out.powi(3) * (-y / (h / 2.0));
                y -= h * 0.55 * up;
                x += side * w * 0.12 * up;
            } else {
                y -= h * 0.22 * inn * inn * (y / (h / 2.0));
            }
            center + vec2(x, y)
        })
        .collect()
}

/// Red lips, `width` wide, centred on `c`.
fn lips(p: &Painter, c: Pos2, width: f32) {
    let w = width / 2.0;
    let h = width * 0.42;
    let left = c + vec2(-w, 0.0);
    let right = c + vec2(w, 0.0);
    let peak_l = c + vec2(-w * 0.36, -h * 0.5);
    let peak_r = c + vec2(w * 0.36, -h * 0.5);
    let dip = c + vec2(0.0, -h * 0.34);
    let mut upper = bezier([
        left,
        left + vec2(w * 0.25, -h * 0.12),
        peak_l + vec2(-w * 0.25, 0.0),
        peak_l,
    ]);
    upper.extend(bezier([
        peak_l,
        peak_l + vec2(w * 0.14, 0.0),
        dip + vec2(-w * 0.08, -h * 0.06),
        dip,
    ]));
    upper.extend(bezier([
        dip,
        dip + vec2(w * 0.08, -h * 0.06),
        peak_r + vec2(-w * 0.14, 0.0),
        peak_r,
    ]));
    upper.extend(bezier([
        peak_r,
        peak_r + vec2(w * 0.25, 0.0),
        right + vec2(-w * 0.25, -h * 0.12),
        right,
    ]));
    // The line between the lips, back from right to left.
    let mouth = bezier([
        right,
        c + vec2(w * 0.45, h * 0.1),
        c + vec2(-w * 0.45, h * 0.1),
        left,
    ]);
    let mut upper_shape = upper.clone();
    upper_shape.extend(mouth.iter().skip(1));
    p.add(theme::fan(
        &upper_shape,
        c + vec2(0.0, -h * 0.18),
        Color32::from_rgb(168, 12, 42),
    ));
    let mut lower: Vec<Pos2> = mouth.iter().rev().copied().collect();
    lower.extend(bezier([
        right,
        right + vec2(-w * 0.15, h * 0.55),
        c + vec2(w * 0.45, h * 0.62),
        c + vec2(0.0, h * 0.62),
    ]));
    lower.extend(bezier([
        c + vec2(0.0, h * 0.62),
        c + vec2(-w * 0.45, h * 0.62),
        left + vec2(w * 0.15, h * 0.55),
        left,
    ]));
    p.add(theme::fan(
        &lower,
        c + vec2(0.0, h * 0.3),
        Color32::from_rgb(208, 24, 60),
    ));
    p.add(Shape::line(
        mouth,
        Stroke::new((width * 0.02).max(1.2), Color32::from_rgb(86, 4, 22)),
    ));
    p.add(Shape::ellipse_filled(
        c + vec2(-w * 0.12, h * 0.36),
        vec2(w * 0.2, h * 0.07),
        Color32::from_rgba_unmultiplied(255, 255, 255, 110),
    ));
}

// ---- the pomegranate -----------------------------------------------------------

fn pomegranate_pin(p: &Painter, rect: Rect) {
    p.rect_filled(rect, PIN_RADIUS, theme::PLUM);
    p.add(theme::glow(
        rect.center(),
        rect.width() * 0.7,
        Color32::from_rgba_unmultiplied(170, 30, 80, 60),
    ));
    let r = rect.width().min(rect.height()) * 0.3;
    pomegranate(p, rect.center() - vec2(0.0, rect.height() * 0.1), r);
    p.text(
        pos2(rect.left() + 14.0, rect.bottom() - 12.0),
        Align2::LEFT_BOTTOM,
        "0 g sugar",
        FontId::proportional(10.5),
        theme::ROSE,
    );
    p.text(
        pos2(rect.left() + 14.0, rect.bottom() - 25.0),
        Align2::LEFT_BOTTOM,
        "pomegranate",
        FontId::new(14.0, theme::serif_italic()),
        PAPER,
    );
}

/// A pomegranate cut open to show its seeds.
pub fn pomegranate(p: &Painter, c: Pos2, r: f32) {
    p.circle_filled(
        c + vec2(r * 0.08, r * 0.14),
        r * 1.02,
        Color32::from_black_alpha(110),
    );
    p.circle_filled(c, r, Color32::from_rgb(110, 8, 32));
    p.circle_filled(
        c + vec2(-r * 0.1, -r * 0.1),
        r * 0.86,
        Color32::from_rgb(156, 16, 46),
    );
    p.circle_filled(
        c + vec2(-r * 0.24, -r * 0.26),
        r * 0.5,
        Color32::from_rgb(182, 24, 58),
    );
    // The crown.
    let crown = Color32::from_rgb(92, 8, 28);
    let top = c.y - r * 0.9;
    p.add(Shape::convex_polygon(
        vec![
            pos2(c.x - r * 0.2, top + r * 0.12),
            pos2(c.x - r * 0.14, top - r * 0.08),
            pos2(c.x + r * 0.14, top - r * 0.08),
            pos2(c.x + r * 0.2, top + r * 0.12),
        ],
        crown,
        Stroke::NONE,
    ));
    for (i, dx) in [-0.15f32, -0.05, 0.05, 0.15].into_iter().enumerate() {
        let x = c.x + dx * r;
        let lift = if i % 2 == 0 { 0.0 } else { r * 0.04 };
        p.add(Shape::convex_polygon(
            vec![
                pos2(x - r * 0.05, top - r * 0.06),
                pos2(x + dx * r * 0.6, top - r * 0.26 - lift),
                pos2(x + r * 0.05, top - r * 0.06),
            ],
            crown,
            Stroke::NONE,
        ));
    }
    // The cut face: pale pith full of seeds.
    let face = c + vec2(r * 0.12, r * 0.18);
    let radius = vec2(r * 0.64, r * 0.56);
    p.add(Shape::ellipse_filled(
        face,
        radius + Vec2::splat(r * 0.05),
        Color32::from_rgb(120, 10, 34),
    ));
    p.add(Shape::ellipse_filled(
        face,
        radius,
        Color32::from_rgb(238, 212, 192),
    ));
    let seed_r = r * 0.075;
    for chamber in 0..6u32 {
        let a0 = chamber as f32 * TAU / 6.0 + 0.3;
        for j in 0..8u32 {
            let s = chamber * 31 + j;
            let a = a0 + (unit(s) - 0.5) * 0.8;
            let d = 0.25 + 0.62 * unit(s + 1000);
            let at = face + vec2(a.cos() * radius.x * d, a.sin() * radius.y * d);
            let sr = seed_r * (0.85 + 0.3 * unit(s + 2000));
            p.circle_filled(at + vec2(0.0, 0.8), sr, Color32::from_rgb(96, 4, 24));
            p.circle_filled(at, sr, Color32::from_rgb(214, 22, 58));
            p.circle_filled(
                at + vec2(-sr * 0.35, -sr * 0.35),
                sr * 0.32,
                Color32::from_rgba_unmultiplied(255, 255, 255, 200),
            );
        }
    }
    p.add(Shape::ellipse_filled(
        face,
        radius * 0.12,
        Color32::from_rgb(246, 228, 212),
    ));
}

// ---- the poster ---------------------------------------------------------------------

fn poster(p: &Painter, rect: Rect) {
    p.rect_filled(rect, PIN_RADIUS, Color32::from_rgb(6, 6, 7));
    p.rect_stroke(
        rect,
        PIN_RADIUS,
        Stroke::new(1.0, Color32::from_rgb(44, 40, 46)),
        egui::StrokeKind::Inside,
    );
    let pad = 14.0;
    let inner = rect.width() - pad * 2.0;
    let mut y = rect.top() + pad;
    let size = fit(p, "ZERO SUGAR", theme::poster(), inner, 0.02);
    let head = theme::tracked(
        p,
        "ZERO SUGAR",
        FontId::new(size, theme::poster()),
        ACCENT_HOT,
        size * 0.02,
    );
    p.galley(pos2(rect.left() + pad, y), head.clone(), ACCENT_HOT);
    y += head.size().y;
    if theme::have_kana() {
        let size = fit(p, theme::KANA, FontFamily::Proportional, inner, 0.0);
        let kana = p.layout_no_wrap(
            theme::KANA.into(),
            FontId::new(size, FontFamily::Proportional),
            ACCENT,
        );
        p.galley(pos2(rect.left() + pad, y), kana.clone(), ACCENT);
        y += kana.size().y + 4.0;
        p.text(
            pos2(rect.left() + pad, y),
            Align2::LEFT_TOP,
            "トーク＆ストリーム",
            FontId::proportional(11.0),
            PAPER,
        );
        p.text(
            pos2(rect.right() - pad, rect.bottom() - pad - 12.0),
            Align2::RIGHT_BOTTOM,
            "無糖",
            FontId::proportional((rect.width() * 0.22).min(40.0)),
            PAPER,
        );
    } else {
        p.text(
            pos2(rect.left() + pad, y + 4.0),
            Align2::LEFT_TOP,
            "talk & stream",
            FontId::new(13.0, theme::serif_italic()),
            PAPER,
        );
    }
    p.hline(
        rect.left() + pad..=rect.left() + pad + inner * 0.4,
        rect.bottom() - pad - 18.0,
        Stroke::new(1.0, PAPER),
    );
    p.text(
        pos2(rect.left() + pad, rect.bottom() - pad),
        Align2::LEFT_BOTTOM,
        "No. 01  ·  2026",
        FontId::proportional(10.0),
        theme::MUTED,
    );
}

// ---- the soda can ---------------------------------------------------------------------

fn can_pin(ctx: &egui::Context, p: &Painter, rect: Rect) {
    p.rect_filled(rect, PIN_RADIUS, Color32::from_rgb(28, 12, 24));
    p.add(theme::glow(
        rect.center(),
        rect.width() * 0.6,
        Color32::from_rgba_unmultiplied(208, 22, 60, 70),
    ));
    let side = rect.width().min(rect.height()) * 0.72;
    let can = Rect::from_center_size(
        rect.center() - vec2(0.0, rect.height() * 0.06),
        Vec2::splat(side),
    );
    p.image(
        theme::textures(ctx).can.id(),
        can,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    // Fizz.
    for i in 0..9u32 {
        let at = pos2(
            rect.left() + rect.width() * (0.12 + 0.76 * unit(i * 3 + 1)),
            rect.top() + rect.height() * (0.08 + 0.5 * unit(i * 3 + 2)),
        );
        if can.shrink(side * 0.2).contains(at) {
            continue;
        }
        let r = 2.0 + 4.0 * unit(i * 3 + 3);
        p.circle_stroke(
            at,
            r,
            Stroke::new(1.2, Color32::from_rgba_unmultiplied(243, 237, 228, 150)),
        );
    }
    theme::label_sticker(
        p,
        pos2(rect.center().x, rect.bottom() - rect.height() * 0.11),
        "zero sugar",
        12.0,
        -0.08,
    );
}
