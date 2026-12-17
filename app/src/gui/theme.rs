//! The dark "Metro" theme (DESIGN §14): flat near-black surfaces with square
//! corners, Segoe UI with light lowercase headings, a safety-yellow accent,
//! brushed-metal bars with rivets and yellow/black hazard stripes.
//!
//! Segoe UI and its icon font are read from the system. Where they are
//! missing (Linux), egui's own fonts are used and icons are left out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use egui::epaint::Shadow;
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Mesh,
    Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, UiBuilder,
    Vec2, Visuals, WidgetText, pos2, vec2,
};

pub const BG: Color32 = Color32::from_rgb(17, 18, 20);
pub const SURFACE: Color32 = Color32::from_rgb(26, 27, 30);
pub const RAISED: Color32 = Color32::from_rgb(37, 39, 43);
pub const DIALOG: Color32 = Color32::from_rgb(30, 32, 35);
pub const LINE: Color32 = Color32::from_rgb(54, 57, 62);
pub const TEXT: Color32 = Color32::from_rgb(232, 232, 232);
pub const HEADING: Color32 = Color32::from_rgb(250, 250, 250);
pub const MUTED: Color32 = Color32::from_rgb(140, 145, 153);
pub const ACCENT: Color32 = Color32::from_rgb(255, 194, 14);
pub const ACCENT_HOT: Color32 = Color32::from_rgb(255, 214, 82);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(214, 160, 0);
pub const ON_ACCENT: Color32 = Color32::from_rgb(16, 16, 16);
/// Selected rows and selected text: dark enough for white text.
pub const SELECTED: Color32 = Color32::from_rgb(133, 101, 10);
pub const ERROR: Color32 = Color32::from_rgb(255, 92, 80);
pub const DANGER: Color32 = Color32::from_rgb(196, 43, 28);
pub const TALKING: Color32 = Color32::from_rgb(96, 214, 105);
pub const QUIET: Color32 = Color32::from_rgb(74, 78, 85);
pub const MINE_FILL: Color32 = Color32::from_rgb(45, 39, 17);
pub const STRIPE_DARK: Color32 = Color32::from_rgb(14, 14, 14);

const METAL_TOP: Color32 = Color32::from_rgb(92, 97, 104);
const METAL_MID: Color32 = Color32::from_rgb(60, 64, 70);
const METAL_BOTTOM: Color32 = Color32::from_rgb(40, 43, 47);

/// Metro's tile colours, for people (yellow is kept for the accent).
const PEOPLE: [Color32; 12] = [
    Color32::from_rgb(164, 196, 0),
    Color32::from_rgb(96, 169, 23),
    Color32::from_rgb(0, 171, 169),
    Color32::from_rgb(27, 161, 226),
    Color32::from_rgb(0, 80, 239),
    Color32::from_rgb(106, 0, 255),
    Color32::from_rgb(170, 0, 255),
    Color32::from_rgb(216, 0, 115),
    Color32::from_rgb(229, 20, 0),
    Color32::from_rgb(250, 104, 0),
    Color32::from_rgb(130, 90, 44),
    Color32::from_rgb(100, 118, 135),
];

/// Segoe MDL2 / Fluent icon code points.
pub mod icon {
    pub const ADD: char = '\u{E710}';
    pub const PEOPLE: char = '\u{E716}';
    pub const MIC: char = '\u{E720}';
    pub const MIC_OFF: char = '\u{EC54}';
    pub const HEADPHONES: char = '\u{E7F6}';
    pub const SPEAKER_OFF: char = '\u{E74F}';
    pub const HANG_UP: char = '\u{E778}';
    pub const SCREEN: char = '\u{E7F4}';
    pub const STOP: char = '\u{E71A}';
    pub const COPY: char = '\u{E8C8}';
    pub const CHECK: char = '\u{E73E}';
    pub const CLOSE: char = '\u{E711}';
    pub const LOCK: char = '\u{E72E}';
    pub const FULL_SCREEN: char = '\u{E740}';
    pub const REFRESH: char = '\u{E72C}';
    pub const MESSAGE: char = '\u{E8BD}';
    pub const LINK: char = '\u{E71B}';
    pub const ADD_FRIEND: char = '\u{E8FA}';
    pub const EDIT: char = '\u{E70F}';
    pub const SEND: char = '\u{E724}';
    pub const VIEW: char = '\u{E890}';
    pub const EXPORT: char = '\u{EDE1}';
    pub const CONTACT: char = '\u{E77B}';
    pub const DOCUMENT: char = '\u{E8A5}';
    pub const APP: char = '\u{ECAA}';
}

const LIGHT: &str = "light";
const SEMIBOLD: &str = "semibold";
static HAVE_ICONS: AtomicBool = AtomicBool::new(false);

pub fn light() -> FontFamily {
    FontFamily::Name(LIGHT.into())
}

pub fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

pub fn apply(ctx: &egui::Context) {
    load_fonts(ctx);

    let mut v = Visuals::dark();
    v.override_text_color = None;
    v.panel_fill = SURFACE;
    v.window_fill = DIALOG;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.window_shadow = Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: Color32::from_black_alpha(170),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    v.extreme_bg_color = Color32::from_rgb(12, 13, 14);
    v.text_edit_bg_color = Some(Color32::from_rgb(14, 15, 17));
    v.faint_bg_color = Color32::from_rgb(31, 33, 36);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = ACCENT;
    v.error_fg_color = ERROR;
    // Selected rows and text; white is also the focus outline of text boxes,
    // as on Metro's dark theme.
    v.selection.bg_fill = SELECTED;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.5 };
    v.collapsing_header_frame = false;
    v.indent_has_left_vline = false;

    let square = CornerRadius::ZERO;
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = square;
    w.inactive.weak_bg_fill = RAISED;
    w.inactive.bg_fill = Color32::from_rgb(48, 51, 56);
    w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(70, 74, 80));
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = square;
    w.hovered.weak_bg_fill = Color32::from_rgb(50, 53, 58);
    w.hovered.bg_fill = Color32::from_rgb(62, 66, 72);
    w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.hovered.corner_radius = square;
    w.hovered.expansion = 0.0;
    // Pressed: the accent, like a Metro tile under a finger.
    w.active.weak_bg_fill = ACCENT;
    w.active.bg_fill = ACCENT;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.5, ON_ACCENT);
    w.active.corner_radius = square;
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = RAISED;
    w.open.bg_fill = RAISED;
    w.open.bg_stroke = Stroke::new(1.0, ACCENT);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = square;

    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.text_styles = [
            (
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (TextStyle::Heading, FontId::new(24.0, light())),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
    });
}

fn system_font(file: &str) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        let dir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        std::fs::read(std::path::Path::new(&dir).join("Fonts").join(file)).ok()
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        None
    }
}

/// Adds the first of `files` that exists under `key`.
fn add_font(fonts: &mut FontDefinitions, key: &str, files: &[&str]) -> bool {
    let Some(bytes) = files.iter().find_map(|f| system_font(f)) else {
        return false;
    };
    fonts
        .font_data
        .insert(key.into(), Arc::new(FontData::from_owned(bytes)));
    true
}

fn load_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let regular = add_font(&mut fonts, "segoe", &["segoeui.ttf"]);
    let light_ok = add_font(&mut fonts, "segoe-light", &["segoeuil.ttf"]);
    let semi_ok = add_font(&mut fonts, "segoe-semibold", &["seguisb.ttf"]);
    let icons = add_font(
        &mut fonts,
        "segoe-icons",
        &["SegoeIcons.ttf", "segmdl2.ttf"],
    );

    let mut prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if regular {
        prop.insert(0, "segoe".into());
    }
    if icons {
        prop.push("segoe-icons".into());
    }
    let with_first = |first: Option<&str>| {
        let mut list = prop.clone();
        if let Some(f) = first {
            list.insert(0, f.into());
        }
        list
    };
    let light_list = with_first(light_ok.then_some("segoe-light"));
    let semi_list = with_first(semi_ok.then_some("segoe-semibold"));
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(light(), light_list);
    fonts.families.insert(semibold(), semi_list);
    HAVE_ICONS.store(icons, Ordering::Relaxed);
    ctx.set_fonts(fonts);
}

/// "icon  text", or only the text when there is no icon font.
pub fn with_icon(icon: char, text: &str) -> String {
    if !HAVE_ICONS.load(Ordering::Relaxed) {
        return text.to_string();
    }
    if text.is_empty() {
        icon.to_string()
    } else {
        format!("{icon}  {text}")
    }
}

/// The icon alone, or `fallback` when there is no icon font.
pub fn icon_or(icon: char, fallback: &str) -> String {
    if HAVE_ICONS.load(Ordering::Relaxed) {
        icon.to_string()
    } else {
        fallback.to_string()
    }
}

// ---- painting ---------------------------------------------------------------

/// Vertical gradient.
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

fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// Brushed steel: a polished gradient with fine horizontal streaks.
pub fn metal(rect: Rect) -> Vec<Shape> {
    let split = rect.top() + rect.height() * 0.4;
    let mut out = vec![
        gradient(
            Rect::from_x_y_ranges(rect.x_range(), rect.top()..=split),
            METAL_TOP,
            METAL_MID,
        ),
        gradient(
            Rect::from_x_y_ranges(rect.x_range(), split..=rect.bottom()),
            METAL_MID,
            METAL_BOTTOM,
        ),
    ];
    let width = rect.width();
    let mut row = 0u32;
    let mut y = rect.top() + 0.5;
    while y < rect.bottom() {
        for k in 0..3u32 {
            let h = hash(row.wrapping_mul(3).wrapping_add(k));
            let strength = (h % 9) as u8 + 3;
            let start = rect.left() + (h >> 8 & 0xff) as f32 / 255.0 * width * 0.7;
            let len = width * (0.15 + (h >> 16 & 0xff) as f32 / 255.0 * 0.6);
            let color = if h >> 24 & 1 == 1 {
                Color32::from_white_alpha(strength)
            } else {
                Color32::from_black_alpha(strength * 2)
            };
            out.push(Shape::hline(
                start..=(start + len).min(rect.right()),
                y,
                Stroke::new(1.0, color),
            ));
        }
        y += 1.0;
        row += 1;
    }
    out.push(Shape::hline(
        rect.x_range(),
        rect.top() + 0.5,
        Stroke::new(1.0, Color32::from_white_alpha(60)),
    ));
    out.push(Shape::hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, Color32::from_black_alpha(220)),
    ));
    out
}

/// A domed rivet head.
pub fn rivet(c: Pos2) -> Vec<Shape> {
    vec![
        Shape::circle_filled(c + vec2(0.0, 1.0), 3.4, Color32::from_black_alpha(160)),
        Shape::circle_filled(c, 3.0, Color32::from_rgb(112, 118, 126)),
        Shape::circle_filled(c + vec2(-0.8, -0.9), 1.3, Color32::from_rgb(214, 218, 224)),
    ]
}

/// Rivets in the four corners of `rect`.
pub fn rivets(rect: Rect, inset: f32) -> Vec<Shape> {
    let r = rect.shrink(inset);
    [
        r.left_top(),
        r.right_top(),
        r.left_bottom(),
        r.right_bottom(),
    ]
    .into_iter()
    .flat_map(rivet)
    .collect()
}

/// Keeps the part of a convex polygon on one side of a vertical line.
fn clip_x(points: Vec<Pos2>, x: f32, keep_right: bool) -> Vec<Pos2> {
    let inside = |p: Pos2| if keep_right { p.x >= x } else { p.x <= x };
    let mut out = Vec::with_capacity(points.len() + 2);
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        if inside(a) {
            out.push(a);
        }
        if inside(a) != inside(b) {
            let t = (x - a.x) / (b.x - a.x);
            out.push(pos2(x, a.y + t * (b.y - a.y)));
        }
    }
    out
}

/// Yellow/black hazard stripes filling `rect`. They are laid out from the
/// screen origin, so strips next to each other line up.
pub fn stripes(rect: Rect, band: f32) -> Vec<Shape> {
    let mut out = vec![Shape::rect_filled(rect, 0.0, STRIPE_DARK)];
    let period = band * 2.0;
    let (top, bottom) = (rect.top(), rect.bottom());
    // Each stripe is the band c <= x + y <= c + band.
    let mut c = ((rect.left() + top) / period).floor() * period;
    while c < rect.right() + bottom {
        let quad = vec![
            pos2(c - top, top),
            pos2(c + band - top, top),
            pos2(c + band - bottom, bottom),
            pos2(c - bottom, bottom),
        ];
        let quad = clip_x(clip_x(quad, rect.left(), true), rect.right(), false);
        if quad.len() >= 3 {
            out.push(Shape::convex_polygon(quad, ACCENT, Stroke::NONE));
        }
        c += period;
    }
    out
}

/// A full-width strip of hazard stripes.
pub fn hazard_strip(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().extend(stripes(rect, height.max(6.0) * 1.2));
}

/// Paints brushed metal behind a top or bottom panel's contents, with
/// rivets and, if `hazard` > 0, hazard stripes along the bottom edge.
/// `margin` is the panel frame's inner margin.
pub fn metal_bar<R>(
    ui: &mut Ui,
    margin: Margin,
    hazard: f32,
    rivets_on: bool,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let slot = ui.painter().add(Shape::Noop);
    let r = add_contents(ui);
    let inner = Rect::from_x_y_ranges(ui.max_rect().x_range(), ui.min_rect().y_range());
    let rect = Rect::from_min_max(
        inner.min - vec2(margin.left as f32, margin.top as f32),
        inner.max + vec2(margin.right as f32, margin.bottom as f32),
    );
    let plate = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - hazard));
    let mut shapes = metal(plate);
    if rivets_on {
        shapes.extend(rivets(plate, 7.0));
    }
    if hazard > 0.0 {
        let strip = Rect::from_min_max(pos2(rect.left(), plate.bottom()), rect.max);
        shapes.extend(stripes(strip, 9.0));
    }
    ui.painter().set(slot, Shape::Vec(shapes));
    r
}

/// A metal plate `height` tall across the width, with rivets; the contents
/// are laid out left to right inside it.
pub fn metal_plate<R>(ui: &mut Ui, height: f32, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().extend(metal(rect));
    ui.painter().extend(rivets(rect, 7.0));
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(vec2(20.0, 8.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    add_contents(&mut child)
}

// ---- widgets ----------------------------------------------------------------

/// A Metro section heading: light, lowercase.
pub fn section(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title.to_lowercase())
            .family(light())
            .size(21.0)
            .color(HEADING),
    );
}

/// The ZeroCukru mark: a yellow square with a black Z.
pub fn logo(ui: &mut Ui, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, ACCENT);
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        "Z",
        FontId::new(size * 0.72, semibold()),
        ON_ACCENT,
    );
    resp
}

/// The colour that stands for a person, from their name.
pub fn person_color(name: &str) -> Color32 {
    let h = name.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    PEOPLE[h as usize % PEOPLE.len()]
}

/// A square picture with the first letter of the name; a green ring while
/// they talk.
pub fn avatar(ui: &mut Ui, name: &str, size: f32, talking: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, person_color(name));
    let initial: String = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('?')
        .to_uppercase()
        .collect();
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial,
        FontId::new(size * 0.55, semibold()),
        Color32::WHITE,
    );
    if talking {
        p.rect_stroke(rect, 0.0, Stroke::new(2.0, TALKING), StrokeKind::Outside);
    }
    resp
}

/// The main action: a yellow button with black text.
pub fn primary(
    ui: &mut Ui,
    enabled: bool,
    text: impl Into<WidgetText>,
    min_width: f32,
) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, fill) in [
            (&mut w.inactive, ACCENT),
            (&mut w.hovered, ACCENT_HOT),
            (&mut w.active, ACCENT_DEEP),
        ] {
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, fill);
            state.fg_stroke = Stroke::new(1.5, ON_ACCENT);
        }
        ui.add_enabled(
            enabled,
            egui::Button::new(text).min_size(vec2(min_width, 0.0)),
        )
    })
    .inner
}

/// A button wrapped in hazard tape, for stopping things.
pub fn hazard_button(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    let galley = text.into().into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        TextStyle::Button,
    );
    let pad = vec2(14.0, 6.0);
    let size = vec2(
        galley.size().x + pad.x * 2.0,
        (galley.size().y + pad.y * 2.0).max(ui.spacing().interact_size.y),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.extend(stripes(rect, 6.0));
        let pressed = resp.is_pointer_button_down_on();
        let (fill, color) = if pressed {
            (ACCENT, ON_ACCENT)
        } else if resp.hovered() {
            (Color32::from_rgb(40, 40, 40), ACCENT)
        } else {
            (STRIPE_DARK, TEXT)
        };
        p.rect_filled(rect.shrink(3.0), 0.0, fill);
        p.galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A small hazard-taped tag, such as LIVE.
pub fn hazard_tag(ui: &mut Ui, text: &str) {
    let galley = WidgetText::from(
        RichText::new(text.to_uppercase())
            .family(semibold())
            .size(11.0),
    )
    .into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        TextStyle::Small,
    );
    let size = galley.size() + vec2(18.0, 6.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.extend(stripes(rect, 4.0));
    p.rect_filled(rect.shrink2(vec2(5.0, 2.0)), 0.0, STRIPE_DARK);
    p.galley(rect.center() - galley.size() / 2.0, galley, ACCENT);
}

/// A square Metro button, filled with `on_fill` while switched on.
pub fn toggle(ui: &mut Ui, on: bool, on_fill: Color32, text: &str) -> Response {
    let color = if on { Color32::WHITE } else { TEXT };
    let button =
        egui::Button::new(RichText::new(text).size(16.0).color(color)).min_size(vec2(40.0, 34.0));
    let button = if on { button.fill(on_fill) } else { button };
    ui.add(button)
}

/// A large Metro tile: an icon top left, a title bottom left.
pub fn tile(ui: &mut Ui, size: Vec2, glyph: char, title: &str, accent: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        // Tiles sink a little under the pointer.
        let rect = if resp.is_pointer_button_down_on() {
            rect.shrink(3.0)
        } else {
            rect
        };
        let p = ui.painter();
        let fg = if accent {
            p.rect_filled(rect, 0.0, ACCENT);
            ON_ACCENT
        } else {
            p.extend(metal(rect));
            p.extend(rivets(rect, 7.0));
            Color32::WHITE
        };
        if HAVE_ICONS.load(Ordering::Relaxed) {
            p.text(
                rect.left_top() + vec2(18.0, 18.0),
                Align2::LEFT_TOP,
                glyph,
                FontId::proportional(30.0),
                fg,
            );
        }
        p.text(
            rect.left_bottom() + vec2(18.0, -12.0),
            Align2::LEFT_BOTTOM,
            title,
            FontId::new(19.0, light()),
            fg,
        );
        if resp.hovered() {
            p.rect_stroke(
                rect,
                0.0,
                Stroke::new(2.0, Color32::WHITE),
                StrokeKind::Inside,
            );
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A level meter like a mixing desk's: green, then yellow, then red.
pub fn meter(ui: &mut Ui, level: f32, width: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 8.0), Sense::hover());
    let n = 24;
    let gap = 2.0;
    let w = (width - gap * (n - 1) as f32) / n as f32;
    let p = ui.painter();
    for i in 0..n {
        let x = rect.left() + i as f32 * (w + gap);
        let lit = (i as f32 + 0.5) / n as f32 <= level;
        let color = match (lit, i) {
            (false, _) => RAISED,
            (true, i) if i >= n - 3 => ERROR,
            (true, i) if i >= n - 8 => ACCENT,
            _ => TALKING,
        };
        p.rect_filled(
            Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height())),
            0.0,
            color,
        );
    }
    resp
}
