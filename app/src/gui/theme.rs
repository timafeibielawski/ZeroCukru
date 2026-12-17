//! An original light theme inspired by the Vista / Aero era: pale blue
//! gradients, glossy buttons with a blue hover glow and crisp 1px borders.
//! (DESIGN §14. Real glass blur comes with zc-platform.)

use eframe::egui;
use egui::{Color32, CornerRadius, Mesh, Rect, Shape, Stroke, Visuals};

pub const TEXT: Color32 = Color32::from_rgb(30, 30, 30);
pub const HEADING: Color32 = Color32::from_rgb(30, 57, 91);
pub const MUTED: Color32 = Color32::from_rgb(96, 110, 130);
pub const ERROR: Color32 = Color32::from_rgb(178, 34, 34);
pub const BORDER: Color32 = Color32::from_rgb(160, 185, 215);
pub const MINE_FILL: Color32 = Color32::from_rgb(220, 235, 252);
pub const MINE_STROKE: Color32 = Color32::from_rgb(125, 162, 206);
pub const OTHER_STROKE: Color32 = Color32::from_rgb(205, 214, 228);
pub const AUTHOR: Color32 = Color32::from_rgb(31, 94, 160);

pub const TOOLBAR_TOP: Color32 = Color32::from_rgb(252, 253, 255);
pub const TOOLBAR_BOTTOM: Color32 = Color32::from_rgb(218, 231, 246);
pub const STATUS_TOP: Color32 = Color32::from_rgb(241, 245, 251);
pub const STATUS_BOTTOM: Color32 = Color32::from_rgb(212, 225, 240);
pub const SIDEBAR_TOP: Color32 = Color32::from_rgb(244, 248, 253);
pub const SIDEBAR_BOTTOM: Color32 = Color32::from_rgb(226, 236, 248);

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::light();
    v.override_text_color = Some(TEXT);
    v.panel_fill = Color32::from_rgb(236, 242, 250);
    v.window_fill = Color32::from_rgb(246, 249, 253);
    v.window_stroke = Stroke::new(1.0, Color32::from_rgb(112, 145, 186));
    v.window_corner_radius = CornerRadius::same(6);
    v.extreme_bg_color = Color32::WHITE;
    v.faint_bg_color = Color32::from_rgb(244, 247, 252);
    v.selection.bg_fill = Color32::from_rgb(204, 228, 247);
    v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(30, 60, 110));

    let radius = CornerRadius::same(3);
    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.weak_bg_fill = Color32::from_rgb(240, 245, 251);
    w.inactive.bg_fill = Color32::from_rgb(240, 245, 251);
    w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(112, 145, 186));
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = radius;
    w.hovered.weak_bg_fill = Color32::from_rgb(229, 243, 251);
    w.hovered.bg_fill = Color32::from_rgb(229, 243, 251);
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(60, 127, 177));
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = Color32::from_rgb(204, 228, 247);
    w.active.bg_fill = Color32::from_rgb(204, 228, 247);
    w.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(44, 98, 139));
    w.active.fg_stroke = Stroke::new(1.0, TEXT);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        for font in s.text_styles.values_mut() {
            font.size += 1.0;
        }
    });
}

/// Vertical gradient, the base of the Aero look.
pub fn gradient(rect: Rect, top: Color32, bottom: Color32) -> Shape {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    Shape::mesh(mesh)
}

/// Draws a gradient behind whatever `add_contents` puts in `ui`, by reserving
/// a slot in the paint list first and filling it once the size is known.
pub fn with_gradient<R>(
    ui: &mut egui::Ui,
    top: Color32,
    bottom: Color32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let slot = ui.painter().add(Shape::Noop);
    let r = add_contents(ui);
    let rect = ui.max_rect().expand(8.0);
    ui.painter().set(slot, gradient(rect, top, bottom));
    r
}

/// Green "talking" light, grey when quiet.
pub const TALKING: Color32 = Color32::from_rgb(46, 170, 70);
pub const QUIET: Color32 = Color32::from_rgb(190, 198, 210);
