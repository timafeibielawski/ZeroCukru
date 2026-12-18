//! The "zero sugar" theme (DESIGN §14): a home page from the golden age of
//! the web, left in a cellar for twenty years. Worn black with a faded
//! folk-shawl rose print, square boxes with hard shadows and gold trim,
//! title strips, coins and fringe, a ticker and little badges, in black,
//! ivory, crimson, berry and gold. Every picture is drawn here in code.
//!
//! Fonts come from Windows: Verdana for text, Times New Roman for headings
//! and the masthead, Georgia italic, Segoe icons and Yu Gothic for the
//! katakana. Where one is missing, egui's own fonts stand in.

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
/// Boxes are nearly square, as web pages were.
pub const PIN_RADIUS: u8 = 3;
/// Buttons and text boxes.
pub const PILL: u8 = 3;
/// Gold trim on boxes and buttons.
pub const TRIM: Color32 = Color32::from_rgb(122, 98, 56);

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
    pub const SPEAKER: char = '\u{E767}';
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
    pub const ATTACH: char = '\u{E723}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const SAVE: char = '\u{E74E}';
    pub const FOLDER: char = '\u{E838}';
    pub const DELETE: char = '\u{E74D}';
    pub const SETTINGS: char = '\u{E713}';
}

const SERIF: &str = "serif";
const SERIF_ITALIC: &str = "serif-italic";
const MASTHEAD: &str = "masthead";
const POSTER: &str = "poster";
const SEMIBOLD: &str = "semibold";
const HAND: &str = "hand";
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

/// Scrawly handwriting (Ink Free, else Comic Sans), for the notepad.
pub fn hand() -> FontFamily {
    FontFamily::Name(HAND.into())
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
    v.window_stroke = Stroke::new(1.0, TRIM);
    v.window_corner_radius = CornerRadius::same(4);
    v.menu_corner_radius = CornerRadius::same(3);
    v.window_shadow = HARD_SHADOW;
    v.popup_shadow = Shadow {
        offset: [4, 4],
        blur: 0,
        spread: 0,
        color: Color32::from_black_alpha(220),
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
    w.inactive.bg_stroke = Stroke::new(1.0, TRIM);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = pill;
    w.hovered.weak_bg_fill = Color32::from_rgb(54, 47, 56);
    w.hovered.bg_fill = Color32::from_rgb(66, 58, 68);
    w.hovered.bg_stroke = Stroke::new(1.0, GOLD);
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
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.menu_margin = Margin::same(8);
        s.text_styles = [
            (
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (TextStyle::Heading, FontId::new(26.0, masthead())),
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
    // Verdana: the face of the early web. Segoe UI fills its gaps.
    let regular = add_font(&mut fonts, "verdana", &["verdana.ttf"]);
    let segoe = add_font(&mut fonts, "segoe", &["segoeui.ttf"]);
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
            add_font(
                &mut fonts,
                MASTHEAD,
                &["timesbd.ttf", "times.ttf", "georgia.ttf"],
            ),
        ),
        (
            POSTER,
            add_font(&mut fonts, POSTER, &["seguibl.ttf", "ariblk.ttf"]),
        ),
        (
            HAND,
            add_font(&mut fonts, HAND, &["Inkfree.ttf", "comic.ttf"]),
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
    if segoe {
        prop.insert(0, "segoe".into());
    }
    if regular {
        prop.insert(0, "verdana".into());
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
    pub shawl: TextureHandle,
    /// The app icon: a zero-sugar soda can.
    pub can: TextureHandle,
}

const SHAWL_PX: usize = 320;
/// How big one tile of the print is on screen, in points.
const SHAWL_TILE: f32 = 300.0;
/// Old-web boxes cast a hard shadow, down and to the right.
pub const HARD_SHADOW: Shadow = Shadow {
    offset: [5, 5],
    blur: 0,
    spread: 0,
    color: Color32::from_black_alpha(210),
};

/// The theme's textures, made on first use.
pub fn textures(ctx: &egui::Context) -> Textures {
    let id = egui::Id::unique("zc-theme-textures");
    if let Some(t) = ctx.data(|d| d.get_temp::<Textures>(id)) {
        return t;
    }
    let shawl = ctx.load_texture(
        "shawl",
        shawl_image(),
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
    let t = Textures { shawl, can };
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

fn hash2(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0xffff) as f32 / 65535.0
}

/// Smooth noise in [0, 1] that repeats every `period` cells.
fn tiled_noise(p: Pos2, cell: f32, period: i32, seed: u32) -> f32 {
    let (x, y) = (p.x / cell, p.y / cell);
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let at = |i: i32, j: i32| hash2(i.rem_euclid(period), j.rem_euclid(period), seed);
    let top = at(x0, y0) + (at(x0 + 1, y0) - at(x0, y0)) * sx;
    let bottom = at(x0, y0 + 1) + (at(x0 + 1, y0 + 1) - at(x0, y0 + 1)) * sx;
    top + (bottom - top) * sy
}

/// The shortest way from `c` to `p` on a tile that wraps around.
fn wrapped(p: Pos2, c: Pos2, n: f32) -> Vec2 {
    let mut d = p - c;
    d.x -= n * (d.x / n).round();
    d.y -= n * (d.y / n).round();
    d
}

fn over(base: [f32; 4], color: [f32; 3], alpha: f32) -> [f32; 4] {
    let a = alpha.clamp(0.0, 1.0);
    [
        base[0] * (1.0 - a) + color[0] * a,
        base[1] * (1.0 - a) + color[1] * a,
        base[2] * (1.0 - a) + color[2] * a,
        base[3] + (1.0 - base[3]) * a,
    ]
}

/// One seamless tile of a worn folk shawl: big cabbage roses with gold
/// leaves, coin dots and soda fizz, rubbed thin and scratched.
fn shawl_image() -> ColorImage {
    use std::f32::consts::TAU;
    let n = SHAWL_PX as f32;
    // (center, radius, turn)
    let roses = [
        (pos2(n * 0.27, n * 0.3), 46.0, 0.3),
        (pos2(n * 0.77, n * 0.78), 50.0, 1.7),
        (pos2(n * 0.8, n * 0.22), 22.0, 0.9),
        (pos2(n * 0.22, n * 0.8), 20.0, 2.4),
    ];
    let red = [168.0, 26.0, 56.0];
    let deep = [84.0, 8.0, 30.0];
    let blush = [236.0, 120.0, 142.0];
    let gold = [176.0, 140.0, 72.0];
    let gold_dark = [92.0, 70.0, 34.0];
    let fizz = [236.0, 226.0, 214.0];
    let mut pixels = Vec::with_capacity(SHAWL_PX * SHAWL_PX);
    for y in 0..SHAWL_PX {
        for x in 0..SHAWL_PX {
            let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
            // Grime: blotchy dark brown, with a fine grain on top.
            let blotch = tiled_noise(p, 40.0, 8, 1) * 0.65 + tiled_noise(p, 13.333, 24, 2) * 0.35;
            let grain = hash2(x as i32, y as i32, 3);
            let mut c = [
                42.0,
                30.0,
                34.0,
                (blotch - 0.35).max(0.0) * 0.5 + grain * 0.06,
            ];
            // How much of the print is left here.
            let worn = (tiled_noise(p, 26.667, 12, 4) * 1.4 - 0.15).clamp(0.25, 1.0);
            for (k, (center, r, turn)) in roses.iter().enumerate() {
                let d = wrapped(p, *center, n);
                let dist = d.length();
                if dist > r * 2.0 {
                    continue;
                }
                let t = d.y.atan2(d.x) + turn;
                // Three gold leaves round the big roses.
                if *r > 30.0 {
                    for l in 0..3 {
                        let ang = turn + 0.5 + l as f32 * TAU / 3.0;
                        let dir = Vec2::angled(ang);
                        let rel = d - dir * (r * 1.28);
                        let u = rel.dot(dir) / (r * 0.6);
                        let v = rel.dot(dir.rot90()) / (r * 0.26);
                        let inside = v.abs() < 1.0 - u * u;
                        if inside {
                            let vein =
                                v.abs() < 0.12 || ((u * 5.0).fract() < 0.12 && v.abs() < 0.7);
                            let col = if vein { gold_dark } else { gold };
                            c = over(c, col, 0.85 * worn);
                        }
                    }
                }
                let edge = r * (0.8 + 0.2 * (2.5 * t).cos().abs());
                if dist < edge {
                    c = over(c, red, 0.9 * worn);
                    // Petal edges, swirling in.
                    for ring in 1..4 {
                        let rr = r * ring as f32 / 4.0
                            * (0.86 + 0.14 * (5.0 * t + ring as f32 * 1.3 + k as f32).sin());
                        if (dist - rr).abs() < 1.3 {
                            c = over(c, deep, 0.9 * worn);
                        }
                    }
                    // A highlight on the upper petals.
                    let hl =
                        (dist - r * 0.62).abs() < r * 0.07 && (-2.4..-1.0).contains(&(t - turn));
                    if hl {
                        c = over(c, blush, 0.55 * worn);
                    }
                    if dist < r * 0.2 && ((t * 2.0 + dist * 0.5).sin() > 0.4) {
                        c = over(c, deep, 0.8 * worn);
                    }
                } else if (dist - edge).abs() < 1.2 {
                    c = over(c, deep, 0.7 * worn);
                }
            }
            // Gold coin dots on a loose grid between the roses.
            for (gx, gy) in [(0.5, 0.05), (0.05, 0.55), (0.52, 0.52), (0.55, 0.97)] {
                let d = wrapped(p, pos2(n * gx, n * gy), n).length();
                if d < 5.0 {
                    c = over(c, if d > 3.6 { gold_dark } else { gold }, 0.8 * worn);
                }
            }
            // Fizz: thin bubble rings.
            for b in 0..16 {
                let bc = pos2(hash2(b, 0, 7) * n, hash2(b, 1, 7) * n);
                let br = 1.5 + hash2(b, 2, 7) * 5.0;
                let d = wrapped(p, bc, n).length();
                if (d - br).abs() < 0.7 {
                    c = over(c, fizz, 0.35);
                }
            }
            // Scratches.
            for k in 0..9 {
                let mid = pos2(hash2(k, 0, 9) * n, hash2(k, 1, 9) * n);
                let dir = Vec2::angled(hash2(k, 2, 9) * TAU);
                let len = 30.0 + hash2(k, 3, 9) * 90.0;
                let d = wrapped(p, mid, n);
                let along = d.dot(dir).clamp(-len / 2.0, len / 2.0);
                if (d - dir * along).length() < 0.6 {
                    c = over(c, fizz, 0.22);
                }
            }
            let a = c[3].clamp(0.0, 1.0);
            pixels.push(Color32::from_rgba_unmultiplied(
                c[0].clamp(0.0, 255.0) as u8,
                c[1].clamp(0.0, 255.0) as u8,
                c[2].clamp(0.0, 255.0) as u8,
                (a * 255.0) as u8,
            ));
        }
    }
    ColorImage::new([SHAWL_PX, SHAWL_PX], pixels)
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

/// The page: black, a little berry light, and the worn shawl print, laid
/// out from the screen origin so it stays put when panels move.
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
    let shawl = textures(ctx).shawl;
    let mut mesh = Mesh::with_texture(shawl.id());
    let uv = Rect::from_min_max(
        (rect.min.to_vec2() / SHAWL_TILE).to_pos2(),
        (rect.max.to_vec2() / SHAWL_TILE).to_pos2(),
    );
    // Faded: the print sits back behind the boxes.
    mesh.add_rect_with_uv(rect, uv, Color32::from_gray(120));
    painter.add(Shape::mesh(mesh));
}

/// The hard shadow a box casts on the page; further when lifted.
pub fn pin_shadow(rect: Rect, lifted: bool) -> Shape {
    let shadow = if lifted {
        Shadow {
            offset: [8, 8],
            ..HARD_SHADOW
        }
    } else {
        HARD_SHADOW
    };
    shadow.as_shape(rect, CornerRadius::same(PIN_RADIUS)).into()
}

/// A box to lay things out in: square, gold-trimmed, hard shadow.
pub fn pin() -> Frame {
    Frame::new()
        .fill(PIN)
        .stroke(Stroke::new(1.0, TRIM))
        .corner_radius(PIN_RADIUS)
        .inner_margin(Margin::same(12))
        .shadow(HARD_SHADOW)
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

/// A gold coin with a hole and a rim, as sewn on a coin scarf.
pub fn coin(at: Pos2, r: f32) -> Vec<Shape> {
    vec![
        Shape::circle_filled(at + vec2(2.0, 2.0), r, Color32::from_black_alpha(150)),
        Shape::circle_filled(at, r, GOLD),
        Shape::circle_stroke(
            at,
            r - 0.5,
            Stroke::new(1.0, Color32::from_rgb(120, 88, 36)),
        ),
        Shape::circle_stroke(
            at,
            r * 0.62,
            Stroke::new(0.8, Color32::from_rgb(150, 116, 52)),
        ),
        Shape::circle_filled(at, r * 0.22, INK),
        Shape::circle_filled(
            at + vec2(-r * 0.4, -r * 0.45),
            r * 0.22,
            Color32::from_rgba_unmultiplied(255, 246, 214, 200),
        ),
    ]
}

/// Gold corner pieces on all four corners of `rect`: an L of trim, a
/// diamond and a coin.
pub fn ornament_corners(rect: Rect) -> Vec<Shape> {
    let mut out = Vec::new();
    let arm = 18.0;
    let inset = 5.0;
    let stroke = Stroke::new(1.5, GOLD);
    for (corner, sx, sy) in [
        (rect.left_top(), 1.0, 1.0),
        (rect.right_top(), -1.0, 1.0),
        (rect.left_bottom(), 1.0, -1.0),
        (rect.right_bottom(), -1.0, -1.0),
    ] {
        let c = corner + vec2(sx * inset, sy * inset);
        out.push(Shape::line(
            vec![c + vec2(sx * arm, 0.0), c, c + vec2(0.0, sy * arm)],
            stroke,
        ));
        let d = c + vec2(sx * 7.0, sy * 7.0);
        out.push(Shape::convex_polygon(
            vec![
                d + vec2(0.0, -3.5),
                d + vec2(3.5, 0.0),
                d + vec2(0.0, 3.5),
                d + vec2(-3.5, 0.0),
            ],
            ACCENT,
            Stroke::new(1.0, GOLD),
        ));
        out.extend(coin(corner, 4.5));
    }
    out
}

/// Shawl fringe hanging from the bottom of `rect`: knotted tassels in gold
/// and crimson.
pub fn fringe(rect: Rect, length: f32) -> Vec<Shape> {
    let mut out = Vec::new();
    let step = 7.0;
    let count = ((rect.width() - 12.0) / step).floor().max(0.0) as usize;
    let x0 = rect.center().x - count as f32 * step / 2.0;
    for i in 0..=count {
        let x = x0 + i as f32 * step;
        let color = if i % 3 == 1 { ACCENT } else { GOLD };
        let sway = if i % 2 == 0 { 0.8 } else { -0.8 };
        let top = pos2(x, rect.bottom());
        let len = length * (0.85 + 0.15 * ((i * 7 % 5) as f32 / 4.0));
        out.push(Shape::line_segment(
            [top, top + vec2(sway, len)],
            Stroke::new(1.4, color),
        ));
        out.push(Shape::circle_filled(top + vec2(0.0, 2.5), 1.8, color));
    }
    out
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
        // A row of coins along the rule, like the edge of a coin scarf.
        let mut x = rect.left() + 10.0;
        while x < rect.right() - 6.0 {
            shapes.push(Shape::circle_filled(
                pos2(x, rect.bottom() - 1.5),
                2.2,
                GOLD,
            ));
            x += 16.0;
        }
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

/// A section heading on a title strip, as on an old portal page: gold
/// small capitals between two flourishes on a crimson-to-plum band. The band
/// runs the width of the row, so buttons on the right sit on it.
pub fn section(ui: &mut Ui, title: &str) {
    let slot = ui.painter().add(Shape::Noop);
    let galley = tracked(
        ui.painter(),
        &title.to_uppercase(),
        FontId::new(13.0, masthead()),
        GOLD,
        2.0,
    );
    // Room for a little diamond either side of the title.
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(34.0, 8.0), Sense::hover());
    let text_left = rect.left() + 17.0;
    let text_right = text_left + galley.size().x;
    ui.painter()
        .galley(pos2(text_left, rect.top() + 4.0), galley, GOLD);
    for x in [rect.left() + 8.0, text_right + 9.0] {
        let c = pos2(x, rect.center().y);
        ui.painter().add(Shape::convex_polygon(
            vec![
                c + vec2(0.0, -4.0),
                c + vec2(4.0, 0.0),
                c + vec2(0.0, 4.0),
                c + vec2(-4.0, 0.0),
            ],
            ACCENT_HOT,
            Stroke::new(1.0, GOLD),
        ));
    }
    let band =
        Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range()).expand2(vec2(0.0, 2.0));
    let mut mesh = Mesh::default();
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(band.left_top(), ACCENT_DEEP);
    mesh.colored_vertex(band.right_top(), PLUM);
    mesh.colored_vertex(band.right_bottom(), Color32::from_rgb(26, 8, 20));
    mesh.colored_vertex(band.left_bottom(), Color32::from_rgb(70, 6, 24));
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
    ui.painter().set(
        slot,
        Shape::Vec(vec![
            Shape::mesh(mesh),
            Shape::hline(band.x_range(), band.top() + 0.5, Stroke::new(1.0, TRIM)),
            Shape::hline(band.x_range(), band.bottom() - 0.5, Stroke::new(1.0, TRIM)),
        ]),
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
    let depth = (size * 0.12).clamp(2.0, 5.0);
    let (rect, _) = ui.allocate_exact_size(
        vec2(galley.size().x + depth, height + depth),
        Sense::hover(),
    );
    let p = ui.painter();
    // Extruded, as headline art was: crimson going down to plum, a gold
    // edge, then the ivory face.
    let steps = depth.ceil() as usize;
    for k in (1..=steps).rev() {
        let t = k as f32 / steps as f32;
        p.galley(
            rect.min + vec2(k as f32, k as f32),
            galley.clone(),
            lerp_color(ACCENT, PLUM, t),
        );
    }
    p.galley(rect.min + vec2(0.6, 0.6), galley.clone(), GOLD);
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
        .min_size(vec2(34.0, 34.0))
        .corner_radius(PILL);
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
    p.rect_filled(track_rect, CornerRadius::same(2), fill);
    p.rect_stroke(
        track_rect,
        CornerRadius::same(2),
        Stroke::new(1.0, if resp.hovered() { GOLD } else { TRIM }),
        StrokeKind::Outside,
    );
    // The knob is a coin.
    let x = egui::lerp(track_rect.left() + 10.0..=track_rect.right() - 10.0, t);
    p.extend(coin(pos2(x, track_rect.center().y), 7.0));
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
    p.rect_filled(rect, CornerRadius::same(1), RAISED);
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
        p.rect_filled(filled, CornerRadius::same(1), color);
        // LED segments, as on an old stereo.
        let mut x = rect.left() + 6.0;
        while x < filled.right() {
            p.vline(
                x,
                rect.y_range(),
                Stroke::new(1.5, Color32::from_black_alpha(140)),
            );
            x += 6.0;
        }
    }
    resp
}

/// Text scrolling right to left in a strip `width` wide, as a marquee did.
/// It moves only while the window has focus.
pub fn marquee(ui: &mut Ui, text: &str, width: f32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::new(11.0, masthead()), GOLD);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, galley.size().y + 4.0), Sense::hover());
    let focused = ui.input(|i| i.focused);
    let time = ui.input(|i| i.time) as f32;
    let span = galley.size().x + width;
    let offset = if focused {
        (time * 45.0) % span
    } else {
        width * 0.5
    };
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    p.rect_filled(rect, 1, Color32::from_rgb(16, 6, 12));
    p.galley(pos2(rect.right() - offset, rect.top() + 2.0), galley, GOLD);
    if focused {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(40));
    }
    resp
}

/// A tiny two-part badge, as web pages wore in their footers.
pub fn badge(ui: &mut Ui, left: &str, right: &str, right_fill: Color32) -> Response {
    let font = FontId::new(9.0, FontFamily::Proportional);
    let a = ui
        .painter()
        .layout_no_wrap(left.to_string(), font.clone(), Color32::WHITE);
    let b = ui.painter().layout_no_wrap(right.to_string(), font, INK);
    let h = 15.0;
    let wa = a.size().x + 8.0;
    let wb = b.size().x + 8.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(wa + wb + 2.0, h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0, Color32::from_gray(150));
    let inner = rect.shrink(1.0);
    let left_rect = Rect::from_min_size(inner.min, vec2(wa, inner.height()));
    let right_rect = Rect::from_min_max(pos2(left_rect.right(), inner.top()), inner.max);
    p.rect_filled(left_rect, 0, Color32::from_rgb(40, 34, 38));
    p.rect_filled(right_rect, 0, right_fill);
    p.galley(
        pos2(
            left_rect.left() + 4.0,
            left_rect.center().y - a.size().y / 2.0,
        ),
        a,
        Color32::WHITE,
    );
    p.galley(
        pos2(
            right_rect.left() + 4.0,
            right_rect.center().y - b.size().y / 2.0,
        ),
        b,
        INK,
    );
    resp
}

/// Signal-strength bars (0-3 lit), like an old phone's, for a link.
pub fn signal_bars(ui: &mut Ui, lit: u8) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(14.0, 12.0), Sense::hover());
    let colour = match lit {
        3 => TALKING,
        2 => GOLD,
        _ => ERROR,
    };
    let painter = ui.painter();
    for i in 0..3u8 {
        let h = 4.0 + 4.0 * i as f32;
        let x = rect.left() + i as f32 * 5.0;
        let bar = Rect::from_min_max(
            Pos2::new(x, rect.bottom() - h),
            Pos2::new(x + 3.0, rect.bottom()),
        );
        painter.rect_filled(bar, 0.0, if i < lit.max(1) { colour } else { QUIET });
    }
    resp
}

/// A counter in little odometer boxes.
pub fn counter(ui: &mut Ui, value: usize, digits: usize) -> Response {
    let text = format!("{value:0digits$}");
    let cell = vec2(10.0, 15.0);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(cell.x * text.len() as f32 + 2.0, cell.y),
        Sense::hover(),
    );
    let p = ui.painter();
    p.rect_filled(rect, 0, Color32::from_gray(120));
    for (i, ch) in text.chars().enumerate() {
        let r = Rect::from_min_size(
            rect.min + vec2(1.0 + i as f32 * cell.x, 1.0),
            vec2(cell.x - 1.0, cell.y - 2.0),
        );
        p.rect_filled(r, 0, Color32::from_rgb(8, 6, 8));
        p.hline(
            r.x_range(),
            r.center().y,
            Stroke::new(0.5, Color32::from_gray(40)),
        );
        p.text(
            r.center(),
            Align2::CENTER_CENTER,
            ch,
            FontId::monospace(11.0),
            Color32::from_rgb(120, 230, 140),
        );
    }
    resp
}
