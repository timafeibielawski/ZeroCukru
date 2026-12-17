//! The "mood board" theme (DESIGN §14): black lace with rounded pins on it,
//! as on a Pinterest board, in black, ivory, crimson and berry. Headings are
//! set in a magazine serif; paper tape and push pins hold things in place.
//!
//! Fonts come from the system: Segoe UI and its icons, Georgia, Times New
//! Roman for the masthead and Yu Gothic for the katakana. Where they are
//! missing (Linux), egui's own fonts are used and icons and katakana are left
//! out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use egui::epaint::text::{LayoutJob, TextFormat};
use egui::epaint::{Shadow, TextShape};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Galley, Margin, Mesh, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke,
    StrokeKind, TextStyle, TextureHandle, TextureOptions, Ui, Vec2, Visuals, WidgetText, pos2,
    vec2,
};

/// Behind everything.
pub const INK: Color32 = Color32::from_rgb(11, 10, 12);
/// A pin on the board: cards, panels' contents.
pub const PIN: Color32 = Color32::from_rgb(23, 21, 25);
pub const RAISED: Color32 = Color32::from_rgb(38, 34, 40);
pub const DIALOG: Color32 = Color32::from_rgb(25, 22, 27);
pub const LINE: Color32 = Color32::from_rgb(54, 48, 56);
pub const TEXT: Color32 = Color32::from_rgb(236, 230, 223);
pub const HEADING: Color32 = Color32::from_rgb(251, 247, 241);
pub const MUTED: Color32 = Color32::from_rgb(158, 148, 154);
/// Ivory paper.
pub const PAPER: Color32 = Color32::from_rgb(243, 237, 228);
/// Pomegranate red.
pub const ACCENT: Color32 = Color32::from_rgb(208, 22, 60);
pub const ACCENT_HOT: Color32 = Color32::from_rgb(232, 46, 82);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(160, 14, 44);
pub const ON_ACCENT: Color32 = Color32::WHITE;
/// Red that reads as text on black: links, small accents.
pub const ROSE: Color32 = Color32::from_rgb(255, 118, 146);
pub const PLUM: Color32 = Color32::from_rgb(48, 16, 38);
pub const GOLD: Color32 = Color32::from_rgb(210, 172, 96);
/// Selected rows and selected text: dark enough for white text.
pub const SELECTED: Color32 = Color32::from_rgb(112, 18, 44);
pub const ERROR: Color32 = Color32::from_rgb(255, 110, 124);
pub const DANGER: Color32 = Color32::from_rgb(150, 16, 42);
pub const TALKING: Color32 = Color32::from_rgb(98, 214, 140);
pub const QUIET: Color32 = Color32::from_rgb(72, 64, 72);
pub const MINE_FILL: Color32 = Color32::from_rgb(76, 18, 40);

/// Corner radius of pins.
pub const PIN_RADIUS: u8 = 18;
/// Buttons and text boxes: half their height, so they are pills.
const PILL: u8 = 15;

/// Jewel tones for people; bright enough for a name on black and dark enough
/// for a white initial.
const PEOPLE: [Color32; 12] = [
    Color32::from_rgb(214, 58, 92),
    Color32::from_rgb(190, 92, 180),
    Color32::from_rgb(132, 104, 222),
    Color32::from_rgb(64, 146, 214),
    Color32::from_rgb(38, 160, 146),
    Color32::from_rgb(102, 168, 82),
    Color32::from_rgb(198, 150, 60),
    Color32::from_rgb(222, 118, 70),
    Color32::from_rgb(176, 70, 70),
    Color32::from_rgb(150, 118, 100),
    Color32::from_rgb(98, 118, 190),
    Color32::from_rgb(206, 84, 146),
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

const SERIF: &str = "serif";
const SERIF_ITALIC: &str = "serif-italic";
const MASTHEAD: &str = "masthead";
const POSTER: &str = "poster";
const SEMIBOLD: &str = "semibold";
static HAVE_ICONS: AtomicBool = AtomicBool::new(false);
static HAVE_KANA: AtomicBool = AtomicBool::new(false);

/// Georgia: headings.
pub fn serif() -> FontFamily {
    FontFamily::Name(SERIF.into())
}

pub fn serif_italic() -> FontFamily {
    FontFamily::Name(SERIF_ITALIC.into())
}

/// Times New Roman, for the magazine masthead.
pub fn masthead() -> FontFamily {
    FontFamily::Name(MASTHEAD.into())
}

/// Segoe UI Black, for poster type.
pub fn poster() -> FontFamily {
    FontFamily::Name(POSTER.into())
}

pub fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

/// Whether Japanese text can be drawn.
pub fn have_kana() -> bool {
    HAVE_KANA.load(Ordering::Relaxed)
}

/// "Zero sugar", which is what the name means.
pub const KANA: &str = "ゼロシュガー";

pub fn apply(ctx: &egui::Context) {
    load_fonts(ctx);

    let pill = CornerRadius::same(PILL);
    let mut v = Visuals::dark();
    v.override_text_color = None;
    v.panel_fill = INK;
    v.window_fill = DIALOG;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_corner_radius = CornerRadius::same(20);
    v.menu_corner_radius = CornerRadius::same(14);
    v.window_shadow = Shadow {
        offset: [0, 14],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(200),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(170),
    };
    v.extreme_bg_color = Color32::from_rgb(8, 7, 9);
    v.text_edit_bg_color = Some(Color32::from_rgb(14, 12, 15));
    v.faint_bg_color = Color32::from_rgb(30, 27, 32);
    v.hyperlink_color = ROSE;
    v.warn_fg_color = GOLD;
    v.error_fg_color = ERROR;
    v.selection.bg_fill = SELECTED;
    v.selection.stroke = Stroke::new(1.0, PAPER);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.collapsing_header_frame = false;
    v.indent_has_left_vline = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = PIN;
    w.noninteractive.weak_bg_fill = PIN;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = pill;
    w.inactive.weak_bg_fill = RAISED;
    w.inactive.bg_fill = Color32::from_rgb(52, 46, 54);
    w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(66, 58, 68));
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = pill;
    w.hovered.weak_bg_fill = Color32::from_rgb(54, 47, 56);
    w.hovered.bg_fill = Color32::from_rgb(66, 58, 68);
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(214, 204, 200));
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.hovered.corner_radius = pill;
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = ACCENT;
    w.active.bg_fill = ACCENT;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.5, ON_ACCENT);
    w.active.corner_radius = pill;
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = RAISED;
    w.open.bg_fill = RAISED;
    w.open.bg_stroke = Stroke::new(1.0, ROSE);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = pill;

    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(14.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.menu_margin = Margin::same(8);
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
            (TextStyle::Heading, FontId::new(26.0, serif())),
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

/// Adds the first of `files` that exists under `key`. A `.ttc` collection
/// gives its first face.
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
    let named = [
        (SEMIBOLD, add_font(&mut fonts, SEMIBOLD, &["seguisb.ttf"])),
        (
            SERIF,
            add_font(&mut fonts, SERIF, &["georgia.ttf", "cambria.ttc"]),
        ),
        (
            SERIF_ITALIC,
            add_font(&mut fonts, SERIF_ITALIC, &["georgiai.ttf", "cambriai.ttf"]),
        ),
        (
            MASTHEAD,
            add_font(&mut fonts, MASTHEAD, &["times.ttf", "georgia.ttf"]),
        ),
        (
            POSTER,
            add_font(&mut fonts, POSTER, &["seguibl.ttf", "ariblk.ttf"]),
        ),
    ];
    let icons = add_font(
        &mut fonts,
        "segoe-icons",
        &["SegoeIcons.ttf", "segmdl2.ttf"],
    );
    let kana = add_font(&mut fonts, "kana", &["YuGothB.ttc", "msgothic.ttc"]);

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
    if kana {
        prop.push("kana".into());
    }
    // Every named family exists, falling back to the body font.
    for (name, loaded) in named {
        let mut list = prop.clone();
        if loaded {
            list.insert(0, name.into());
        }
        fonts.families.insert(FontFamily::Name(name.into()), list);
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    HAVE_ICONS.store(icons, Ordering::Relaxed);
    HAVE_KANA.store(kana, Ordering::Relaxed);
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

// ---- textures ---------------------------------------------------------------

#[derive(Clone)]
pub struct Textures {
    pub lace: TextureHandle,
    /// The app icon: a zero-sugar soda can.
    pub can: TextureHandle,
}

const LACE_PX: usize = 256;
/// How big one lace tile is on screen, in points.
const LACE_TILE: f32 = 230.0;

/// The theme's textures, made on first use.
pub fn textures(ctx: &egui::Context) -> Textures {
    let id = egui::Id::unique("zc-theme-textures");
    if let Some(t) = ctx.data(|d| d.get_temp::<Textures>(id)) {
        return t;
    }
    let lace = ctx.load_texture(
        "lace",
        lace_image(),
        TextureOptions {
            wrap_mode: egui::TextureWrapMode::Repeat,
            ..TextureOptions::LINEAR
        },
    );
    let can = ctx.load_texture(
        "can",
        ColorImage::from_rgba_unmultiplied(
            [128, 128],
            include_bytes!("../../assets/icon-128.rgba"),
        ),
        TextureOptions::LINEAR,
    );
    let t = Textures { lace, can };
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

fn coverage(distance: f32, half_width: f32) -> f32 {
    (half_width + 0.5 - distance).clamp(0.0, 1.0)
}

/// One seamless tile of lace: rosettes on a diamond net.
fn lace_image() -> ColorImage {
    use std::f32::consts::{FRAC_PI_8, TAU};
    let n = LACE_PX as f32;
    let big = [
        pos2(0.0, 0.0),
        pos2(n, 0.0),
        pos2(0.0, n),
        pos2(n, n),
        pos2(n / 2.0, n / 2.0),
    ];
    let small = [
        pos2(n / 2.0, 0.0),
        pos2(n / 2.0, n),
        pos2(0.0, n / 2.0),
        pos2(n, n / 2.0),
    ];
    let mut pixels = Vec::with_capacity(LACE_PX * LACE_PX);
    for y in 0..LACE_PX {
        for x in 0..LACE_PX {
            let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
            // The net: two families of diagonals, 8 px apart, so it tiles.
            let a = ((p.x + p.y) / 8.0).fract();
            let b = ((p.x - p.y + n) / 8.0).fract();
            let net = (a.min(1.0 - a)).min(b.min(1.0 - b)) * 8.0 / std::f32::consts::SQRT_2;
            let mut v: f32 = coverage(net, 0.35) * 0.32;
            for c in big {
                let d = p - c;
                let r = d.length();
                if r > 70.0 {
                    continue;
                }
                let t = d.y.atan2(d.x);
                let petal = 56.0 * (0.6 + 0.4 * (4.0 * t).cos().abs());
                let inner = 30.0 * (0.72 + 0.28 * (4.0 * t + FRAC_PI_8 * 2.0).cos().abs());
                let scallop = 64.0 + 3.5 * (16.0 * t).cos();
                let mut m = coverage((r - petal).abs(), 1.1)
                    .max(coverage((r - inner).abs(), 0.9))
                    .max(coverage((r - 12.0).abs(), 0.9))
                    .max(coverage(r - 4.0, 0.0))
                    .max(coverage((r - scallop).abs(), 0.7) * 0.8);
                // A ring of beads between the petals.
                for k in 0..8 {
                    let ang = k as f32 * TAU / 8.0 + FRAC_PI_8;
                    let bead = c + vec2(ang.cos(), ang.sin()) * 44.0;
                    m = m.max(coverage((p - bead).length() - 2.4, 0.0));
                }
                // Solid lace inside the rosette hides the net.
                if r < petal {
                    v *= 0.3;
                }
                v = v.max(m);
            }
            for c in small {
                let d = p - c;
                let r = d.length();
                if r > 30.0 {
                    continue;
                }
                let t = d.y.atan2(d.x);
                let petal = 24.0 * (0.45 + 0.55 * (2.0 * t + FRAC_PI_8 * 4.0).cos().abs());
                let m = coverage((r - petal).abs(), 0.9)
                    .max(coverage(r - 3.0, 0.0))
                    .max(coverage((r - 27.0).abs(), 0.6) * 0.7);
                if r < petal {
                    v *= 0.3;
                }
                v = v.max(m);
            }
            pixels.push(Color32::from_white_alpha((v.clamp(0.0, 1.0) * 255.0) as u8));
        }
    }
    ColorImage::new([LACE_PX, LACE_PX], pixels)
}

// ---- painting ---------------------------------------------------------------

/// A soft round glow that fades out at `radius`.
pub fn glow(center: Pos2, radius: f32, color: Color32) -> Shape {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    let n = 48;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        mesh.colored_vertex(
            center + vec2(a.cos(), a.sin()) * radius,
            Color32::TRANSPARENT,
        );
        if i > 0 {
            mesh.add_triangle(0, i, i + 1);
        }
    }
    Shape::mesh(mesh)
}

/// The board: black, a little berry light, and lace. Lace is laid out from
/// the screen origin, so it stays put when panels move.
pub fn backdrop(ctx: &egui::Context, painter: &Painter, rect: Rect) {
    painter.rect_filled(rect, 0.0, INK);
    let size = rect.width().max(rect.height());
    painter.add(glow(
        rect.right_bottom() + vec2(-rect.width() * 0.15, 0.0),
        size * 0.7,
        Color32::from_rgba_unmultiplied(110, 18, 66, 70),
    ));
    painter.add(glow(
        rect.left_top() + vec2(rect.width() * 0.1, rect.height() * 0.15),
        size * 0.45,
        Color32::from_rgba_unmultiplied(140, 14, 40, 34),
    ));
    let lace = textures(ctx).lace;
    let mut mesh = Mesh::with_texture(lace.id());
    let uv = Rect::from_min_max(
        (rect.min.to_vec2() / LACE_TILE).to_pos2(),
        (rect.max.to_vec2() / LACE_TILE).to_pos2(),
    );
    mesh.add_rect_with_uv(rect, uv, Color32::from_rgb(70, 58, 74));
    painter.add(Shape::mesh(mesh));
}

/// The shadow a pin casts on the board.
pub fn pin_shadow(rect: Rect, lifted: bool) -> Shape {
    let shadow = if lifted {
        Shadow {
            offset: [0, 12],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(210),
        }
    } else {
        Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(160),
        }
    };
    shadow.as_shape(rect, CornerRadius::same(PIN_RADIUS)).into()
}

/// A pin to lay things out in.
pub fn pin() -> Frame {
    Frame::new()
        .fill(PIN)
        .stroke(Stroke::new(1.0, Color32::from_rgb(40, 35, 42)))
        .corner_radius(PIN_RADIUS)
        .inner_margin(Margin::same(14))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(160),
        })
}

/// Fills a polygon that every point of can be seen from its first point,
/// which convex shapes, lips and tape all are.
pub fn fan(points: &[Pos2], center: Pos2, color: Color32) -> Shape {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for p in points {
        mesh.colored_vertex(*p, color);
    }
    let n = points.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    Shape::mesh(mesh)
}

/// A strip of paper tape, `length` long, turned by `angle` radians.
pub fn tape(center: Pos2, length: f32, angle: f32) -> Shape {
    let along = Vec2::angled(angle);
    let across = along.rot90();
    let (half, hw) = (length / 2.0, 9.0);
    let at = |u: f32, v: f32| center + along * u + across * v;
    let teeth = 5;
    let mut pts = vec![at(-half, -hw), at(half, -hw)];
    for k in 1..teeth {
        let v = -hw + 2.0 * hw * k as f32 / teeth as f32;
        pts.push(at(half - if k % 2 == 1 { 2.5 } else { 0.0 }, v));
    }
    pts.push(at(half, hw));
    pts.push(at(-half, hw));
    for k in (1..teeth).rev() {
        let v = -hw + 2.0 * hw * k as f32 / teeth as f32;
        pts.push(at(-half + if k % 2 == 1 { 2.5 } else { 0.0 }, v));
    }
    fan(
        &pts,
        center,
        Color32::from_rgba_unmultiplied(236, 224, 200, 150),
    )
}

/// Tape over two top corners of `rect`.
pub fn tape_corners(rect: Rect) -> Vec<Shape> {
    vec![
        tape(rect.left_top() + vec2(14.0, 6.0), 64.0, -0.7),
        tape(rect.right_top() + vec2(-14.0, 6.0), 64.0, 0.7),
    ]
}

/// A red push pin, stuck in at `at`.
pub fn push_pin(at: Pos2) -> Vec<Shape> {
    vec![
        Shape::circle_filled(at + vec2(3.0, 4.0), 6.5, Color32::from_black_alpha(130)),
        Shape::circle_filled(at, 6.5, ACCENT),
        Shape::circle_stroke(at, 6.5, Stroke::new(1.0, Color32::from_rgb(90, 6, 24))),
        Shape::circle_filled(
            at + vec2(-2.0, -2.2),
            2.2,
            Color32::from_rgba_unmultiplied(255, 255, 255, 190),
        ),
    ]
}

/// Text with extra space between letters, as on a magazine cover.
pub fn tracked(
    painter: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    spacing: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: font,
            color,
            extra_letter_spacing: spacing,
            ..Default::default()
        },
    );
    painter.layout_job(job)
}

/// A label stuck on at an angle: `text` in white serif capitals on a black
/// slip of paper.
pub fn label_sticker(painter: &Painter, center: Pos2, text: &str, size: f32, angle: f32) {
    let galley = tracked(
        painter,
        &text.to_uppercase(),
        FontId::new(size, masthead()),
        Color32::WHITE,
        size * 0.12,
    );
    let half = galley.size() / 2.0 + vec2(size * 0.45, size * 0.2);
    let along = Vec2::angled(angle);
    let across = along.rot90();
    let corner = |u: f32, v: f32| center + along * u + across * v;
    let pts = vec![
        corner(-half.x, -half.y),
        corner(half.x, -half.y),
        corner(half.x, half.y),
        corner(-half.x, half.y),
    ];
    let shadow: Vec<Pos2> = pts.iter().map(|p| *p + vec2(2.0, 3.0)).collect();
    painter.add(Shape::convex_polygon(
        shadow,
        Color32::from_black_alpha(120),
        Stroke::NONE,
    ));
    painter.add(Shape::convex_polygon(pts, INK, Stroke::NONE));
    let pos = center - galley.size() / 2.0;
    painter.add(
        TextShape::new(pos, galley, Color32::WHITE)
            .with_angle_and_anchor(angle, Align2::CENTER_CENTER),
    );
}

/// Paints black behind a top or bottom panel's contents, with a red rule
/// over a hairline under it (`rule_below`), as under a masthead, or a
/// hairline over it. `margin` is the panel frame's inner margin.
pub fn bar<R>(
    ui: &mut Ui,
    margin: Margin,
    rule_below: bool,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let slot = ui.painter().add(Shape::Noop);
    let r = add_contents(ui);
    let inner = Rect::from_x_y_ranges(ui.max_rect().x_range(), ui.min_rect().y_range());
    let rect = Rect::from_min_max(
        inner.min - vec2(margin.left as f32, margin.top as f32),
        inner.max + vec2(margin.right as f32, margin.bottom as f32),
    );
    let mut shapes = vec![Shape::rect_filled(rect, 0.0, INK)];
    if rule_below {
        shapes.push(Shape::hline(
            rect.x_range(),
            rect.bottom() - 5.5,
            Stroke::new(1.0, Color32::from_rgb(96, 86, 92)),
        ));
        shapes.push(Shape::hline(
            rect.x_range(),
            rect.bottom() - 1.5,
            Stroke::new(3.0, ACCENT),
        ));
    } else {
        shapes.push(Shape::hline(
            rect.x_range(),
            rect.top() + 0.5,
            Stroke::new(1.0, LINE),
        ));
    }
    ui.painter().set(slot, Shape::Vec(shapes));
    r
}

// ---- widgets ----------------------------------------------------------------

/// A section heading: serif italic, as in a magazine.
pub fn section(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .family(serif_italic())
            .size(20.0)
            .color(HEADING),
    );
}

/// The ZeroCukru mark: the soda can.
pub fn logo(ui: &mut Ui, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let can = textures(ui.ctx()).can;
    ui.painter().image(
        can.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    resp
}

/// "ZEROCUKRU" in the masthead face, with the katakana under it.
pub fn masthead_title(ui: &mut Ui, size: f32, kana: bool) {
    let galley = tracked(
        ui.painter(),
        "ZEROCUKRU",
        FontId::new(size, masthead()),
        HEADING,
        size * 0.14,
    );
    let kana = kana && have_kana();
    let kana_size = (size * 0.34).max(9.0);
    let height = galley.size().y + if kana { kana_size + 2.0 } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x, height), Sense::hover());
    let p = ui.painter();
    p.galley(rect.min, galley.clone(), HEADING);
    if kana {
        let k = tracked(
            p,
            KANA,
            FontId::new(kana_size, FontFamily::Proportional),
            ACCENT_HOT,
            kana_size * 0.5,
        );
        p.galley(
            pos2(
                rect.right() - k.size().x,
                rect.top() + galley.size().y - 1.0,
            ),
            k,
            ACCENT_HOT,
        );
    }
}

/// The colour that stands for a person, from their name.
pub fn person_color(name: &str) -> Color32 {
    let h = name.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    PEOPLE[h as usize % PEOPLE.len()]
}

/// A round picture with the first letter of the name, cut out like a
/// sticker; a green ring while they talk.
pub fn avatar(ui: &mut Ui, name: &str, size: f32, talking: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = size / 2.0;
    p.circle_filled(c, r, PAPER);
    p.circle_filled(c, r - 1.5, person_color(name));
    let initial: String = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('?')
        .to_uppercase()
        .collect();
    p.text(
        c,
        Align2::CENTER_CENTER,
        initial,
        FontId::new(size * 0.52, serif()),
        Color32::WHITE,
    );
    if talking {
        p.circle_stroke(c, r + 2.0, Stroke::new(2.5, TALKING));
    }
    resp
}

/// The main action: a red pill with white text.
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

/// For stopping things: a pill outlined in red that fills in under the
/// pointer.
pub fn stop_button(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = Color32::from_rgb(30, 14, 20);
        w.inactive.bg_stroke = Stroke::new(1.5, ACCENT);
        w.inactive.fg_stroke = Stroke::new(1.5, ROSE);
        w.hovered.weak_bg_fill = ACCENT;
        w.hovered.bg_stroke = Stroke::new(1.5, ACCENT_HOT);
        w.hovered.fg_stroke = Stroke::new(1.5, ON_ACCENT);
        w.active.weak_bg_fill = ACCENT_DEEP;
        ui.add(egui::Button::new(text))
    })
    .inner
}

/// A small red tag with a dot, such as LIVE.
pub fn live_tag(ui: &mut Ui, text: &str) {
    let galley = WidgetText::from(
        RichText::new(text.to_uppercase())
            .family(semibold())
            .size(11.0)
            .extra_letter_spacing(1.5),
    )
    .into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        TextStyle::Small,
    );
    let size = galley.size() + vec2(30.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(PILL), ACCENT);
    p.circle_filled(
        pos2(rect.left() + 11.0, rect.center().y),
        3.0,
        Color32::WHITE,
    );
    p.galley(
        pos2(rect.left() + 19.0, rect.center().y - galley.size().y / 2.0),
        galley,
        Color32::WHITE,
    );
}

/// A round button, filled with `on_fill` while switched on.
pub fn toggle(ui: &mut Ui, on: bool, on_fill: Color32, text: &str) -> Response {
    let color = if on { Color32::WHITE } else { TEXT };
    let button = egui::Button::new(RichText::new(text).size(16.0).color(color))
        .min_size(vec2(36.0, 36.0))
        .corner_radius(18);
    let button = if on { button.fill(on_fill) } else { button };
    ui.add(button)
}

/// An on/off switch with a label, like a phone's settings.
pub fn switch(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    let galley = WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        TextStyle::Body,
    );
    let track = vec2(36.0, 20.0);
    let size = vec2(
        track.x + 10.0 + galley.size().x,
        track.y.max(galley.size().y),
    );
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let p = ui.painter();
    let track_rect = Rect::from_min_size(pos2(rect.left(), rect.center().y - track.y / 2.0), track);
    let fill = lerp_color(Color32::from_rgb(60, 54, 62), ACCENT, t);
    p.rect_filled(track_rect, CornerRadius::same(10), fill);
    if resp.hovered() {
        p.rect_stroke(
            track_rect,
            CornerRadius::same(10),
            Stroke::new(1.0, PAPER),
            StrokeKind::Outside,
        );
    }
    let x = egui::lerp(track_rect.left() + 10.0..=track_rect.right() - 10.0, t);
    p.circle_filled(pos2(x, track_rect.center().y), 7.5, Color32::WHITE);
    p.galley(
        pos2(
            track_rect.right() + 10.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        TEXT,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// A level meter: a pill that fills green, then gold, then red.
pub fn meter(ui: &mut Ui, level: f32, width: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(4), RAISED);
    let level = level.clamp(0.0, 1.0);
    if level > 0.0 {
        let color = if level > 0.85 {
            ACCENT_HOT
        } else if level > 0.6 {
            GOLD
        } else {
            TALKING
        };
        let filled = Rect::from_min_size(rect.min, vec2((width * level).max(8.0), rect.height()));
        p.rect_filled(filled, CornerRadius::same(4), color);
    }
    resp
}
