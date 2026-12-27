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
/// Crimson, as before 1.1.0.
pub const ACCENT: Color32 = Color32::from_rgb(208, 22, 60);
pub const ACCENT_HOT: Color32 = Color32::from_rgb(232, 46, 82);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(160, 14, 44);
pub const ON_ACCENT: Color32 = Color32::WHITE;
/// Pink that reads as text on black: links, small accents.
pub const ROSE: Color32 = Color32::from_rgb(255, 118, 146);
pub const PLUM: Color32 = Color32::from_rgb(48, 16, 38);
pub const GOLD: Color32 = Color32::from_rgb(210, 172, 96);
/// Selected rows and selected text: dark enough for white text.
pub const SELECTED: Color32 = Color32::from_rgb(112, 18, 44);
pub const ERROR: Color32 = Color32::from_rgb(255, 110, 124);
pub const DANGER: Color32 = Color32::from_rgb(150, 16, 42);
/// "Listening": online, but away and not in a call.
pub const LISTENING: Color32 = Color32::from_rgb(236, 196, 70);
pub const TALKING: Color32 = Color32::from_rgb(98, 214, 140);
pub const QUIET: Color32 = Color32::from_rgb(72, 64, 72);
pub const MINE_FILL: Color32 = Color32::from_rgb(76, 18, 40);

/// Corner radius of pins.
/// Boxes are nearly square, as web pages were.
pub const PIN_RADIUS: u8 = 3;
/// Buttons and text boxes.
pub const PILL: u8 = 3;
/// The thin light line around boxes and buttons.
pub const TRIM: Color32 = Color32::from_rgb(122, 98, 56);
/// The neon line around the stream player and along the bars.
pub const NEON: Color32 = Color32::from_rgb(236, 72, 104);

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
    pub const CAMERA: char = '\u{E714}';
    pub const STOP: char = '\u{E71A}';
    pub const PLAY: char = '\u{E768}';
    pub const PAUSE: char = '\u{E769}';
    pub const MUSIC: char = '\u{E8D6}';
    pub const COPY: char = '\u{E8C8}';
    pub const CLOSE: char = '\u{E711}';
    pub const LOCK: char = '\u{E72E}';
    pub const FULL_SCREEN: char = '\u{E740}';
    pub const REFRESH: char = '\u{E72C}';
    pub const MESSAGE: char = '\u{E8BD}';
    pub const LINK: char = '\u{E71B}';
    pub const ADD_FRIEND: char = '\u{E8FA}';
    pub const EDIT: char = '\u{E70F}';
    pub const SEND: char = '\u{E724}';
    pub const EXPORT: char = '\u{EDE1}';
    pub const CONTACT: char = '\u{E77B}';
    pub const DOCUMENT: char = '\u{E8A5}';
    pub const APP: char = '\u{ECAA}';
    pub const ATTACH: char = '\u{E723}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const CHEVRON_DOWN: char = '\u{E70D}';
    pub const SAVE: char = '\u{E74E}';
    pub const FOLDER: char = '\u{E838}';
    pub const DELETE: char = '\u{E74D}';
    pub const SETTINGS: char = '\u{E713}';
    pub const POWER: char = '\u{E7E8}';
    pub const INFO: char = '\u{E946}';
    pub const CHEVRON_UP: char = '\u{E70E}';
    pub const LESS: char = '\u{E738}';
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

/// The name in katakana, as it reads: "ze-ro-ku-ku-ru".
pub const KANA: &str = "ゼロツクル";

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
    /// The eye and rose of the art column.
    pub eye: TextureHandle,
    /// The soda can and its bare shape in white, for tinting, at each of
    /// [`CAN_HEIGHTS`].
    can: [[TextureHandle; 2]; CAN_HEIGHTS.len()],
    /// Soda bubbles, one per [`BUBBLES`].
    bubbles: [TextureHandle; BUBBLES.len()],
}

/// The can is a pixel sprite, 60 x 84. Smaller than that it is drawn from
/// copies this many pixels high. All divide by 7, so the width is whole too.
const CAN_HEIGHTS: [u32; 6] = [84, 42, 35, 28, 21, 14];

/// A copy `h` pixels high. Each of its pixels is the average of the part of
/// the picture it covers, colours weighed by their alpha.
fn shrink(i: &image::RgbaImage, h: u32) -> image::RgbaImage {
    let (from_w, from_h) = i.dimensions();
    let w = from_w * h / from_h;
    // The source pixels under pixel `n` of `to`, and how much of each.
    let under = |n: u32, from: u32, to: u32| {
        let (start, end) = (n * from, (n + 1) * from);
        (start / to..end.div_ceil(to)).map(move |s| (s, end.min((s + 1) * to) - start.max(s * to)))
    };
    image::RgbaImage::from_fn(w, h, |x, y| {
        let mut sum = [0u32; 4];
        for (sy, part_y) in under(y, from_h, h) {
            for (sx, part_x) in under(x, from_w, w) {
                let px = i.get_pixel(sx, sy).0.map(u32::from);
                let alpha = px[3] * part_x * part_y;
                for c in 0..3 {
                    sum[c] += px[c] * alpha;
                }
                sum[3] += alpha;
            }
        }
        let a = sum[3].max(1);
        image::Rgba([
            (sum[0] / a) as u8,
            (sum[1] / a) as u8,
            (sum[2] / a) as u8,
            (sum[3] / (from_w * from_h)) as u8,
        ])
    })
}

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
    let eye = image::load_from_memory(include_bytes!("../../assets/eye.png"))
        .map(|i| {
            let mut i = i.to_rgba8();
            // The art is magenta; turn it to the theme's crimson.
            for px in i.pixels_mut() {
                let [r, _, b, a] = px.0;
                let l = r.max(b) as f32;
                px.0 = [l as u8, (l * 0.11) as u8, (l * 0.29) as u8, a];
            }
            ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i)
        })
        .unwrap_or_else(|_| ColorImage::filled([1, 1], PIN));
    let eye = ctx.load_texture("eye", eye, TextureOptions::LINEAR);
    let can = image::load_from_memory(include_bytes!("../../assets/can.png"))
        .map(|i| i.to_rgba8())
        .unwrap_or_else(|_| image::RgbaImage::new(60, 84));
    let load = |name: String, i: &image::RgbaImage| {
        let size = [i.width() as usize, i.height() as usize];
        ctx.load_texture(
            name,
            ColorImage::from_rgba_unmultiplied(size, i),
            TextureOptions::NEAREST,
        )
    };
    let can = CAN_HEIGHTS.map(|h| {
        let small = shrink(&can, h);
        let mut shape = small.clone();
        for px in shape.pixels_mut() {
            px.0 = [255, 255, 255, px.0[3]];
        }
        [
            load(format!("can-{h}"), &small),
            load(format!("can-shape-{h}"), &shape),
        ]
    });
    let bubbles = BUBBLES.map(|r| load(format!("bubble-{r}"), &bubble(r)));
    let t = Textures { eye, can, bubbles };
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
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

/// Radii of the soda bubbles, in pixels.
const BUBBLES: [u32; 7] = [1, 2, 3, 5, 8, 12, 17];
/// One bubble at most per square of this size.
const FIZZ_CELL: f32 = 30.0;
/// How strong they are on the page: seen when looked at, not before.
const FIZZ_ON_PAGE: f32 = 0.28;
/// How strong they are inside boxes: barely there, behind text.
const FIZZ_IN_BOXES: f32 = 0.03;

/// A pixel-art bubble: a ring, a tint that is stronger low down, and a
/// glint up on the left.
fn bubble(r: u32) -> image::RgbaImage {
    let size = 2 * r + 1;
    let rad = r as f32;
    image::RgbaImage::from_fn(size, size, |x, y| {
        let (dx, dy) = (x as f32 - rad, y as f32 - rad);
        let d = (dx * dx + dy * dy).sqrt();
        // How far towards the lower right, -1 to 1.
        let low = (dx + dy) / (rad * std::f32::consts::SQRT_2).max(1.0);
        let [red, green, blue, _] = ROSE.to_array();
        let shade = |a: f32| image::Rgba([red, green, blue, a as u8]);
        if d > rad + 0.4 {
            image::Rgba([0; 4])
        } else if r <= 2 {
            shade(if d < rad * 0.5 { 90.0 } else { 170.0 })
        } else if d > rad - 0.6 {
            shade(150.0 + 50.0 * low)
        } else if low < -0.45 && d > rad * 0.55 && d < rad * 0.55 + (rad * 0.16).max(1.0) {
            image::Rgba([255, 240, 240, 230])
        } else if low > 0.4 && d > rad * 0.72 {
            shade(80.0)
        } else {
            shade(20.0 + 12.0 * low)
        }
    })
}

/// Soda bubbles over the part of the window in `rect`, denser towards the
/// bottom. They are laid out from the window's corner, so those behind the
/// page and those inside its boxes are one and the same drink.
fn fizz(ctx: &egui::Context, rect: Rect, strength: f32) -> Shape {
    let screen = ctx.content_rect();
    let textures = textures(ctx);
    let ppp = ctx.pixels_per_point();
    let zoom = ppp.round().max(1.0);
    let tint = Color32::WHITE.gamma_multiply(strength);
    let mut meshes = textures
        .bubbles
        .each_ref()
        .map(|t| Mesh::with_texture(t.id()));
    let edge = BUBBLES[BUBBLES.len() - 1] as f32 + FIZZ_CELL;
    let near = rect.expand(edge);
    let cells = |from: f32, to: f32| {
        (from / FIZZ_CELL).floor().max(0.0) as u32..(to / FIZZ_CELL).ceil().max(0.0) as u32
    };
    for cy in cells(near.top(), near.bottom()) {
        for cx in cells(near.left(), near.right()) {
            let mut h = cx.wrapping_mul(0x9E37_79B1) ^ cy.wrapping_mul(0x85EB_CA77);
            let mut roll = || {
                h ^= h >> 15;
                h = h.wrapping_mul(0x2C1B_3C6D);
                h ^= h >> 12;
                h = h.wrapping_mul(0x297A_2D39);
                h ^= h >> 15;
                (h >> 8) as f32 / (1 << 24) as f32
            };
            let at = pos2(
                (cx as f32 + roll()) * FIZZ_CELL,
                (cy as f32 + roll()) * FIZZ_CELL,
            );
            let depth = (at.y / screen.height().max(1.0)).clamp(0.0, 1.0);
            if roll() > 0.2 + 0.3 * depth {
                continue;
            }
            // Mostly small ones.
            let kind = (roll().powf(1.7) * BUBBLES.len() as f32) as usize;
            let kind = kind.min(BUBBLES.len() - 1);
            let size = (2 * BUBBLES[kind] + 1) as f32 * zoom / ppp;
            // On the screen's own pixels, so they stay sharp.
            let min = ((at.to_vec2() * ppp).round() / ppp).to_pos2();
            let spot = Rect::from_min_size(min, Vec2::splat(size));
            if spot.intersects(rect) {
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                meshes[kind].add_rect_with_uv(spot, whole, tint);
            }
        }
    }
    Shape::Vec(meshes.into_iter().map(Shape::mesh).collect())
}

/// The page: a glass of dark cherry soda, lighter towards the bottom, with
/// its bubbles.
pub fn backdrop(ctx: &egui::Context, painter: &Painter, rect: Rect) {
    let mut soda = Mesh::default();
    let deep = Color32::from_rgb(58, 9, 28);
    soda.colored_vertex(rect.left_top(), INK);
    soda.colored_vertex(rect.right_top(), INK);
    soda.colored_vertex(rect.right_bottom(), deep);
    soda.colored_vertex(rect.left_bottom(), deep);
    soda.add_triangle(0, 1, 2);
    soda.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(soda));
    painter.add(fizz(ctx, rect, FIZZ_ON_PAGE));
}

/// The soda showing faintly through a box, drawn at `slot`, which was added
/// before the box's contents.
pub fn fizz_behind(ui: &Ui, slot: egui::layers::ShapeIdx, rect: Rect) {
    let inside = rect.shrink(1.0);
    ui.painter()
        .with_clip_rect(inside)
        .set(slot, fizz(ui.ctx(), inside, FIZZ_IN_BOXES));
}

/// A [`pin`] box with the soda showing through it.
pub fn fizzy_pin<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) {
    let mut slot = None;
    let r = pin().show(ui, |ui| {
        slot = Some(ui.painter().add(Shape::Noop));
        add(ui)
    });
    if let Some(slot) = slot {
        fizz_behind(ui, slot, r.response.rect);
    }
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
        .shadow(Shadow {
            color: Color32::from_rgb(74, 12, 36),
            ..HARD_SHADOW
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
/// small capitals after a pile of sugar on a crimson-to-plum band. The band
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
    // Room for a little pile of sugar cubes before the title.
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(31.0, 8.0), Sense::hover());
    let text_left = rect.left() + 25.0;
    ui.painter()
        .galley(pos2(text_left, rect.top() + 4.0), galley, GOLD);
    let c = pos2(rect.left() + 11.0, rect.center().y);
    ui.painter().extend(sugar(c));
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

/// The ZeroCukru mark: the soda can with a 0 on its label.
pub fn logo(ui: &mut Ui, size: f32) -> Response {
    // As wide as the sprite, 60 x 84.
    let (rect, resp) = ui.allocate_exact_size(vec2(size * 60.0 / 84.0, size), Sense::hover());
    paint_can(ui.painter(), rect, None);
    resp
}

/// Draws the can in the middle of `rect`. With `tint`, only its shape in
/// that colour, for the smeared copies of a bad tape. Its pixels stay
/// square and sharp: it only takes the sizes in [`CAN_HEIGHTS`] or whole
/// multiples of the sprite, and sits on the screen's own pixels.
pub fn paint_can(p: &egui::Painter, rect: Rect, tint: Option<Color32>) {
    let ppp = p.ctx().pixels_per_point();
    let (step, zoom) = can_fit(rect.height().min(rect.width() * 84.0 / 60.0) * ppp);
    let t = &textures(p.ctx()).can[step][usize::from(tint.is_some())];
    let size = t.resolution_vec2() * zoom;
    let min = ((rect.center().to_vec2() * ppp - size / 2.0).round() / ppp).to_pos2();
    p.image(
        t.id(),
        Rect::from_min_size(min, size / ppp),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        tint.unwrap_or(Color32::WHITE),
    );
}

/// For a can about `room` pixels high: which of [`CAN_HEIGHTS`] to draw, and
/// how many times enlarged.
fn can_fit(room: f32) -> (usize, f32) {
    if room >= 84.0 {
        return (0, (room / 84.0 + 0.25).floor());
    }
    let step = CAN_HEIGHTS.iter().position(|h| *h as f32 <= room);
    (step.unwrap_or(CAN_HEIGHTS.len() - 1), 1.0)
}

/// Text as polished metal: a bright sky, a dark horizon and the light
/// thrown back below it. Each row of pixels is drawn in its own colour.
fn chrome_text(p: &Painter, at: Pos2, galley: &Arc<Galley>) {
    // How far down the letters, and the colour there.
    const STOPS: [(f32, Color32); 6] = [
        (0.0, Color32::from_rgb(255, 255, 255)),
        (0.40, Color32::from_rgb(246, 244, 250)),
        (0.52, Color32::from_rgb(198, 188, 206)),
        (0.60, Color32::from_rgb(255, 255, 255)),
        (0.80, Color32::from_rgb(255, 252, 254)),
        (1.0, Color32::from_rgb(240, 224, 232)),
    ];
    let letters = galley.mesh_bounds.translate(at.to_vec2());
    let px = 1.0 / p.pixels_per_point();
    let rows = (letters.height() / px).ceil().max(1.0) as usize;
    let top = (letters.top() / px).floor() * px;
    for row in 0..=rows {
        let t = (row as f32 / rows as f32).min(1.0);
        let i = STOPS.iter().rposition(|s| s.0 <= t).unwrap_or(0);
        let color = match STOPS.get(i + 1) {
            Some(next) => {
                let (from, a) = STOPS[i];
                lerp_color(a, next.1, (t - from) / (next.0 - from))
            }
            None => STOPS[i].1,
        };
        let y = top + row as f32 * px;
        let band = Rect::from_x_y_ranges(letters.x_range(), y..=y + px).expand2(vec2(2.0, 0.0));
        p.with_clip_rect(band.intersect(p.clip_rect()))
            .galley_with_override_text_color(at, galley.clone(), color);
    }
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
    // Layers behind it, crimson going down to plum, then the face. The galley
    // has a colour of its own, which only an override replaces.
    let steps = depth.ceil() as usize;
    for k in (1..=steps).rev() {
        let t = k as f32 / steps as f32;
        p.galley_with_override_text_color(
            rect.min + vec2(k as f32, k as f32),
            galley.clone(),
            lerp_color(ACCENT_DEEP, Color32::from_rgb(84, 20, 54), t),
        );
    }
    chrome_text(p, rect.min, &galley);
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
    avatar_of(ui, name, None, size, f32::from(u8::from(talking)))
}

/// Pictures people chose, as textures by member id (set by the window).
static FACES: std::sync::Mutex<Vec<(String, egui::TextureId)>> = std::sync::Mutex::new(Vec::new());

pub fn set_faces(faces: Vec<(String, egui::TextureId)>) {
    if let Ok(mut f) = FACES.lock() {
        *f = faces;
    }
}

fn face_of(id: &str) -> Option<egui::TextureId> {
    FACES
        .lock()
        .ok()?
        .iter()
        .find(|(i, _)| i == id)
        .map(|(_, t)| *t)
}

/// A member's avatar: their picture when they have one (`id` is their
/// full id), else the coloured letter.
/// `talking` is how loudly they talk, 0 (not at all) to 1: the ring round
/// them grows and brightens with it.
pub fn avatar_of(ui: &mut Ui, name: &str, id: Option<&str>, size: f32, talking: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    paint_avatar(p, rect.center(), size, name, id, 1.0);
    if talking > 0.0 {
        let t = talking.min(1.0);
        // From the avatar's edge outwards, a soft glow outside.
        let wide = 1.5 + 2.0 * t;
        let r = size / 2.0 + 0.5 + wide / 2.0;
        let colour = TALKING.gamma_multiply((t * 6.0).min(1.0) * (0.6 + 0.4 * t));
        p.circle_stroke(
            rect.center(),
            r + wide / 2.0 + 0.5,
            Stroke::new(1.5, colour.gamma_multiply(0.35 * t)),
        );
        p.circle_stroke(rect.center(), r, Stroke::new(wide, colour));
    }
    resp
}

/// Speech from the quietest shown to loud, in dBFS.
const TALK_DB: (f32, f32) = (-44.0, -16.0);
/// Seconds the ring takes to die down once the voice stops.
const TALK_FALL: f32 = 0.16;

/// The ring's strength for a voice at `level` (rms), `dt` seconds after it
/// was `was`: up at once, down softly, so it moves with the syllables
/// without flicker.
pub fn talk_ring(was: f32, level: f32, dt: f32) -> f32 {
    let db = 20.0 * level.max(1e-6).log10();
    let now = ((db - TALK_DB.0) / (TALK_DB.1 - TALK_DB.0)).clamp(0.0, 1.0);
    now.max(was - dt / TALK_FALL)
}

/// Draws an avatar without allocating room for it; `opacity` fades it.
pub fn paint_avatar(
    p: &egui::Painter,
    c: Pos2,
    size: f32,
    name: &str,
    id: Option<&str>,
    opacity: f32,
) {
    let r = size / 2.0;
    p.circle_filled(c, r, PAPER.gamma_multiply(opacity));
    if let Some(tex) = id.and_then(face_of) {
        let mut mesh = egui::Mesh::with_texture(tex);
        let tint = Color32::WHITE.gamma_multiply(opacity);
        let steps = 48;
        let ring = r - 1.5;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: c,
            uv: pos2(0.5, 0.5),
            color: tint,
        });
        for i in 0..=steps {
            let a = i as f32 / steps as f32 * std::f32::consts::TAU;
            let d = vec2(a.cos(), a.sin());
            mesh.vertices.push(egui::epaint::Vertex {
                pos: c + d * ring,
                uv: pos2(0.5, 0.5) + d * 0.5,
                color: tint,
            });
        }
        for i in 0..steps {
            mesh.indices.extend([0, i + 1, i + 2]);
        }
        p.add(egui::Shape::mesh(mesh));
        return;
    }
    p.circle_filled(c, r - 1.5, person_color(name).gamma_multiply(opacity));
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
        Color32::WHITE.gamma_multiply(opacity),
    );
}

/// The red ring around a member who is streaming.
pub fn live_ring(p: &egui::Painter, face: Rect) {
    let r = face.width() / 2.0 + 3.5;
    p.circle_stroke(face.center(), r, Stroke::new(2.5, LIVE_RED));
}

pub const LIVE_RED: Color32 = Color32::from_rgb(232, 44, 56);

/// An audio file playing on the player: its name on a quiet screen, and a
/// row of level bars that dance while it plays.
pub fn audio_screen(p: &egui::Painter, rect: Rect, title: &str, playing: bool, time: f64) {
    snow(p, rect, time, 0.03);
    let c = rect.center();
    p.text(
        c - vec2(0.0, 34.0),
        Align2::CENTER_CENTER,
        icon_or(icon::MUSIC, "\u{266A}"),
        FontId::proportional(34.0),
        ACCENT,
    );
    p.text(
        c + vec2(0.0, 8.0),
        Align2::CENTER_CENTER,
        title,
        FontId::new(18.0, serif()),
        HEADING,
    );
    let bars = 24;
    let bw = 6.0;
    let gap = 4.0;
    let total = bars as f32 * (bw + gap) - gap;
    let base = c + vec2(-total / 2.0, 64.0);
    for i in 0..bars {
        let h = if playing {
            let t = time * 7.0 + i as f64 * 0.7;
            6.0 + 22.0 * (((t.sin() * 0.5 + 0.5) * (t * 0.37).cos().abs()) as f32)
        } else {
            3.0
        };
        let x = base.x + i as f32 * (bw + gap);
        p.rect_filled(
            Rect::from_min_max(pos2(x, base.y - h), pos2(x + bw, base.y)),
            1.0,
            Color32::from_rgba_unmultiplied(232, 46, 82, 170),
        );
    }
    if !playing {
        osd(
            p,
            rect.min + vec2(28.0, 30.0),
            Align2::LEFT_CENTER,
            "LOADING",
            15.0,
        );
    }
}

/// The main action: a red pill with white text.
pub fn primary(
    ui: &mut Ui,
    enabled: bool,
    text: impl Into<WidgetText>,
    min_width: f32,
) -> Response {
    let resp = ui.scope(|ui| {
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
    });
    let resp = resp.inner;
    if enabled {
        // Glossy: the top half catches the light.
        let mut top = resp.rect.shrink(1.0);
        top.set_bottom(resp.rect.center().y.round());
        ui.painter()
            .rect_filled(top, 0.0, Color32::from_white_alpha(20));
        bevel(ui.painter(), resp.rect, resp.is_pointer_button_down_on());
    }
    resp
}

/// The edges of a raised key inside `rect`: light on the top left, dark on
/// the bottom right, the other way round while pressed.
pub fn bevel(p: &Painter, rect: Rect, pressed: bool) {
    let light = Color32::from_white_alpha(if pressed { 10 } else { 46 });
    let dark = Color32::from_black_alpha(if pressed { 60 } else { 130 });
    let (tl, br) = if pressed {
        (dark, light)
    } else {
        (light, dark)
    };
    let r = rect.shrink(1.0);
    let edge = |a: Pos2, b: Pos2, c| {
        p.rect_filled(Rect::from_min_max(a, b), 0.0, c);
    };
    edge(r.min, pos2(r.right(), r.top() + 1.0), tl);
    edge(
        pos2(r.left(), r.top() + 1.0),
        pos2(r.left() + 1.0, r.bottom()),
        tl,
    );
    edge(pos2(r.left() + 1.0, r.bottom() - 2.0), r.max, br);
    edge(
        pos2(r.right() - 2.0, r.top() + 1.0),
        pos2(r.right(), r.bottom() - 2.0),
        br,
    );
}

/// A plain button as a raised key.
pub fn key(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    let resp = ui.button(text);
    bevel(ui.painter(), resp.rect, resp.is_pointer_button_down_on());
    resp
}

/// The same, red while what it stands for is on.
pub fn lit_key(ui: &mut Ui, lit: bool, text: impl Into<WidgetText>) -> Response {
    if !lit {
        return key(ui, text);
    }
    let resp = ui
        .scope(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            for (state, fill) in [
                (&mut w.inactive, ACCENT_DEEP),
                (&mut w.hovered, ACCENT),
                (&mut w.active, ACCENT_DEEP),
            ] {
                state.weak_bg_fill = fill;
                state.fg_stroke = Stroke::new(1.5, ON_ACCENT);
            }
            ui.button(text)
        })
        .inner;
    bevel(ui.painter(), resp.rect, resp.is_pointer_button_down_on());
    resp
}

/// Three sugar cubes with faces, stacked as a pyramid, 17 x 14 pixels, about
/// `center`.
fn sugar(center: Pos2) -> Vec<Shape> {
    // One cube: top (W), left (L) and right (D) sides, eyes and cheeks.
    const CUBE: [&str; 8] = [
        "...WW...", ".WWWWWW.", "LWWWWWWD", "LLLWWDDD", "LLELLEDD", "LCLLDDCD", ".LLLDDD.",
        "...LD...",
    ];
    let o = (center - vec2(8.5, 7.0)).round();
    let mut out = vec![];
    // The lower two first: the third sits on them.
    for (dx, dy) in [(0.0, 6.0), (9.0, 6.0), (4.0, 0.0)] {
        for (y, row) in CUBE.iter().enumerate() {
            let mut x = 0;
            for run in row.as_bytes().chunk_by(|a, b| a == b) {
                let r = Rect::from_min_size(
                    o + vec2(dx + x as f32, dy + y as f32),
                    vec2(run.len() as f32, 1.0),
                );
                x += run.len();
                let color = match run[0] {
                    b'W' => Color32::from_rgb(255, 252, 247),
                    b'L' => Color32::from_rgb(247, 220, 227),
                    b'D' => Color32::from_rgb(220, 164, 182),
                    b'E' => Color32::from_rgb(74, 12, 36),
                    b'C' => ROSE,
                    _ => continue,
                };
                out.push(Shape::rect_filled(r, 0.0, color));
            }
        }
    }
    out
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

// ---- 1.1 design pieces ------------------------------------------------------

/// Draws `tex` over `rect`, cropped to fill it without stretching.
/// `focus_y` says which part stays when the top or bottom must be cut:
/// 0 keeps the top, 0.5 the middle, 1 the bottom.
pub fn cover(painter: &Painter, tex: &TextureHandle, rect: Rect, tint: Color32, focus_y: f32) {
    let [w, h] = tex.resolution();
    let (tw, th) = (w as f32, h as f32);
    let scale = (rect.width() / tw).max(rect.height() / th);
    let (uw, uh) = (rect.width() / (tw * scale), rect.height() / (th * scale));
    let top = (1.0 - uh) * focus_y;
    let uv = Rect::from_min_max(
        pos2((1.0 - uw) / 2.0, top),
        pos2((1.0 + uw) / 2.0, top + uh),
    );
    painter.image(tex.id(), rect, uv, tint);
}

/// The viewer eye: an almond with the zero-sugar "0" for a pupil.
pub fn viewer_eye(ui: &mut Ui, height: f32) -> Response {
    let size = vec2(height * 1.9, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let (hw, hh) = (rect.width() / 2.0, rect.height() / 2.0);
    let n = 24;
    // sin(pi) comes out just under 0, and a power of that is no number.
    let mut lid: Vec<Pos2> = (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32 * std::f32::consts::PI;
            pos2(c.x - hw * t.cos(), c.y - hh * t.sin().max(0.0).powf(0.8))
        })
        .collect();
    lid.extend((1..n).map(|i| {
        let t = i as f32 / n as f32 * std::f32::consts::PI;
        pos2(c.x + hw * t.cos(), c.y + hh * t.sin().max(0.0).powf(0.8))
    }));
    p.add(Shape::convex_polygon(
        lid,
        PAPER,
        Stroke::new(1.5, Color32::BLACK),
    ));
    p.circle_filled(c, hh * 0.78, Color32::BLACK);
    p.text(
        c,
        egui::Align2::CENTER_CENTER,
        "0",
        FontId::new(hh * 1.25, masthead()),
        PAPER,
    );
    resp
}

/// Viewfinder brackets in the corners of `rect`.
pub fn brackets(painter: &Painter, rect: Rect, len: f32, color: Color32) {
    let s = Stroke::new(2.0, color);
    let r = rect.shrink(10.0);
    for (corner, dx, dy) in [
        (r.left_top(), 1.0, 1.0),
        (r.right_top(), -1.0, 1.0),
        (r.left_bottom(), 1.0, -1.0),
        (r.right_bottom(), -1.0, -1.0),
    ] {
        painter.line_segment([corner, corner + vec2(len * dx, 0.0)], s);
        painter.line_segment([corner, corner + vec2(0.0, len * dy)], s);
    }
}

/// The logo and name drifting about and bouncing off the edges, like an
/// old DVD player waiting for a disc. `state` is (position, velocity).
pub fn bouncing_logo(ui: &mut Ui, rect: Rect, state: &mut (Pos2, Vec2)) {
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    let size = vec2(150.0, 44.0).min(rect.size());
    let (pos, vel) = state;
    if *vel == Vec2::ZERO {
        *pos = rect.min + (rect.size() - size) * vec2(0.3, 0.6);
        *vel = vec2(25.0, 18.0);
    }
    *pos += *vel * dt;
    let max = rect.max - size;
    if pos.x <= rect.min.x || pos.x >= max.x {
        vel.x = -vel.x;
    }
    if pos.y <= rect.min.y || pos.y >= max.y {
        vel.y = -vel.y;
    }
    *pos = pos.clamp(rect.min, max.max(rect.min));
    let at = Rect::from_min_size(*pos, size);
    let p = ui.painter_at(rect);
    let time = ui.input(|i| i.time);
    // A bad tape smears the colours apart, more during a tracking glitch.
    // A glitch burst of about 0.4 s every 9 s.
    let glitch = (time / 9.0).fract() < 0.045;
    let split = if glitch { 4.0 } else { 1.5 } + (time * 4.0).sin() as f32 * 0.3;
    let font = FontId::new(20.0, masthead());
    for (off, tint) in [
        (-split, Color32::from_rgba_unmultiplied(255, 0, 70, 120)),
        (split, Color32::from_rgba_unmultiplied(0, 220, 255, 110)),
        (0.0, Color32::WHITE),
    ] {
        let icon = Rect::from_min_size(at.min + vec2(off, 0.0), Vec2::splat(size.y));
        paint_can(&p, icon, (off != 0.0).then_some(tint));
        let color = if off == 0.0 { NEON } else { tint };
        p.text(
            pos2(icon.right() + 6.0, at.center().y),
            egui::Align2::LEFT_CENTER,
            "ZEROCUKRU",
            font.clone(),
            color,
        );
    }
    ui.ctx().request_repaint();
}

// ---- old TV and VHS --------------------------------------------------------

/// A cheap repeatable random number in 0..1.
fn rand01(a: u32, b: u32) -> f32 {
    let mut h = a.wrapping_mul(0x9E37_79B1) ^ b.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65535.0
}

/// TV snow over `rect`, `strength` 0..1, new every frame.
pub fn snow(p: &egui::Painter, rect: Rect, time: f64, strength: f32) {
    // New grain 15 times a second: calmer than every frame.
    let frame = (time * 15.0) as u32;
    let cell = 3.0;
    let cols = (rect.width() / cell) as u32;
    let rows = (rect.height() / cell) as u32;
    let count = ((cols * rows) as f32 * 0.12 * strength.max(0.05)) as u32;
    for i in 0..count.min(6000) {
        let x = (rand01(frame, i * 2) * cols as f32).floor() * cell;
        let y = (rand01(frame, i * 2 + 1) * rows as f32).floor() * cell;
        let v = (rand01(i, frame ^ 0xA5) * 255.0) as u8;
        let a = (strength * 255.0) as u8;
        p.rect_filled(
            Rect::from_min_size(rect.min + vec2(x, y), Vec2::splat(cell)),
            0.0,
            Color32::from_rgba_unmultiplied(v, v, v, a),
        );
    }
}

/// Text the way a VCR puts it on screen: blocky, pale green, with a hard
/// shadow.
pub fn osd(p: &egui::Painter, at: Pos2, align: egui::Align2, text: &str, size: f32) {
    let font = FontId::monospace(size);
    p.text(
        at + vec2(2.0, 2.0),
        align,
        text,
        font.clone(),
        Color32::from_black_alpha(140),
    );
    p.text(at, align, text, font, OSD_GREEN);
}

/// The VCR's green, see-through so it sits on the picture, not over it.
const OSD_GREEN: Color32 = Color32::from_rgba_premultiplied(102, 153, 102, 153);

/// The VCR readout in the picture's corners: REC and how long the stream
/// has run, or STOP and zeros with nothing on.
pub fn tape_counter(p: &egui::Painter, rect: Rect, secs: Option<u64>, time: f64) {
    let at = rect.min + vec2(28.0, 30.0);
    match secs {
        Some(_) => {
            // The red dot blinks like a camcorder's.
            if (time * 1.2).fract() < 0.6 {
                p.circle_filled(at + vec2(5.0, 0.0), 6.0, LIVE_RED);
            }
            osd(
                p,
                at + vec2(18.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "REC",
                15.0,
            );
        }
        None => {
            p.rect_filled(
                Rect::from_center_size(at + vec2(5.0, 0.0), Vec2::splat(11.0)),
                0.0,
                OSD_GREEN,
            );
            osd(
                p,
                at + vec2(18.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "STOP",
                15.0,
            );
        }
    }
    let n = secs.unwrap_or(0);
    osd(
        p,
        pos2(rect.left() + 28.0, rect.bottom() - 28.0),
        egui::Align2::LEFT_CENTER,
        &format!("SP  {}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60),
        13.0,
    );
}

/// "1:05" or "1:02:03".
pub fn clock(ms: u64) -> String {
    let n = ms / 1000;
    if n >= 3600 {
        format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
    } else {
        format!("{}:{:02}", n / 60, n % 60)
    }
}

/// A progress track with the time played and the total (just the time
/// played when the length isn't known). Not seekable: the preview decoder
/// only plays forward.
/// Position in ms for a pointer at `x` on a bar from `left` of `width`.
pub fn bar_to_ms(x: f32, left: f32, width: f32, len_ms: u64) -> u64 {
    if width <= 0.0 {
        return 0;
    }
    let f = ((x - left) / width).clamp(0.0, 1.0);
    (f64::from(f) * len_ms as f64).round() as u64
}

/// `pos` moved by `delta` ms, kept inside the file.
pub fn step_ms(pos: u64, delta: i64, len_ms: u64) -> u64 {
    (pos as i64 + delta).clamp(0, len_ms as i64) as u64
}

/// A seekable time bar for a file on the player: the played part filled,
/// a handle, the time under the pointer on hover, and "0:11 / 1:23" whole
/// at the right end. A click jumps there; dragging shows the target and
/// seeks on release. Returns the place to go to, if one was picked.
/// `scrub` holds the target while dragging.
pub fn seek_bar(ui: &mut Ui, pos_ms: u64, len_ms: u64, scrub: &mut Option<u64>) -> Option<u64> {
    let shown = scrub.unwrap_or(pos_ms);
    let text = if len_ms > 0 {
        format!("{} / {}", clock(shown.min(len_ms)), clock(len_ms))
    } else {
        clock(shown)
    };
    let galley =
        ui.painter()
            .layout_no_wrap(text, egui::TextStyle::Small.resolve(ui.style()), MUTED);
    // The time sits whole at the right end; the bar takes the rest.
    let track_w =
        (ui.available_width() - galley.size().x - ui.spacing().item_spacing.x - 6.0).max(40.0);
    let (area, resp) = ui.allocate_exact_size(vec2(track_w, 20.0), Sense::click_and_drag());
    let track = Rect::from_center_size(area.center(), vec2(area.width(), 6.0));
    let at = |x: f32| bar_to_ms(x, track.left(), track.width(), len_ms);
    let p = ui.painter();
    // The whole length behind, the played part in front.
    p.rect_filled(track, 3.0, QUIET);
    let live = len_ms > 0;
    let mut done = if live {
        (shown as f32 / len_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if resp.hovered() || resp.dragged() {
        p.rect_filled(track.expand2(vec2(0.0, 1.0)), 3.0, QUIET);
    }
    let mut filled = track;
    filled.set_width(track.width() * done);
    p.rect_filled(filled, 3.0, ACCENT_HOT);
    if live && (resp.hovered() || resp.dragged() || scrub.is_some()) {
        done = done.clamp(0.0, 1.0);
        p.circle_filled(
            egui::pos2(track.left() + track.width() * done, track.center().y),
            6.0,
            HEADING,
        );
    }
    let mut result = None;
    if live {
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            *scrub = Some(at(pos.x));
        }
        if resp.drag_stopped() {
            result = scrub.take();
        } else if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            *scrub = None;
            result = Some(at(pos.x));
        }
        if let Some(pos) = resp.hover_pos() {
            resp.clone().on_hover_text(clock(at(pos.x)));
        }
    }
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, MUTED);
    result
}

/// A TV with nothing tuned in: full-screen static, a bright band rolling
/// down it and scanlines.
pub fn interference(p: &egui::Painter, rect: Rect, time: f64) {
    p.rect_filled(rect, 0.0, Color32::from_gray(30));
    // Chunky grain, kept to a few thousand cells however big the screen.
    let cell = (rect.width() * rect.height() / 7000.0).sqrt().max(3.0);
    let cols = (rect.width() / cell).ceil() as u32;
    let rows = (rect.height() / cell).ceil() as u32;
    let frame = (time * 15.0) as u32;
    for row in 0..rows {
        for col in 0..cols {
            let v = (rand01(frame ^ (row * 7919), col * 104_729 + row) * 120.0) as u8 + 50;
            let at = rect.min + vec2(col as f32 * cell, row as f32 * cell);
            p.rect_filled(
                Rect::from_min_size(at, Vec2::splat(cell)).intersect(rect),
                0.0,
                Color32::from_gray(v),
            );
        }
    }
    // The rolling band.
    let band_h = rect.height() * 0.18;
    let y = rect.top() + ((time * 0.11).fract() as f32) * (rect.height() + band_h) - band_h;
    let band =
        Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), band_h)).intersect(rect);
    if band.is_positive() {
        p.rect_filled(band, 0.0, Color32::from_white_alpha(26));
        p.hline(
            rect.x_range(),
            band.top(),
            Stroke::new(2.0, Color32::from_white_alpha(40)),
        );
    }
    let mut sy = rect.top();
    while sy < rect.bottom() {
        p.hline(
            rect.x_range(),
            sy,
            Stroke::new(1.0, Color32::from_black_alpha(40)),
        );
        sy += 3.0;
    }
    osd(
        p,
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "NO SIGNAL",
        18.0,
    );
}

/// The idle screen's tape and tube: snow, scanlines, a rolling tracking
/// band with colour fringes, a dark vignette and the VCR's readout.
pub fn crt_idle(p: &egui::Painter, rect: Rect, time: f64) {
    snow(p, rect, time, 0.04);
    // The tracking band rolls down the picture.
    let band_h = 22.0;
    let y = rect.top() + ((time * 0.09).fract() as f32) * (rect.height() + band_h) - band_h;
    let band =
        Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), band_h)).intersect(rect);
    if band.is_positive() {
        p.rect_filled(band, 0.0, Color32::from_white_alpha(4));
        snow(p, band, time + 0.5, 0.12);
        for (dy, c) in [
            (0.0, Color32::from_rgba_unmultiplied(255, 40, 90, 16)),
            (2.0, Color32::from_rgba_unmultiplied(60, 255, 120, 10)),
            (4.0, Color32::from_rgba_unmultiplied(60, 140, 255, 16)),
        ] {
            let ly = band.top() + dy;
            if ly < rect.bottom() {
                p.hline(rect.x_range(), ly, Stroke::new(1.0, c));
            }
        }
    }
    // Scanlines.
    let mut sy = rect.top();
    while sy < rect.bottom() {
        p.hline(
            rect.x_range(),
            sy,
            Stroke::new(1.0, Color32::from_black_alpha(30)),
        );
        sy += 3.0;
    }
    // The tube's dark corners.
    for i in 0..14 {
        let inset = i as f32 * 3.0;
        p.rect_stroke(
            rect.shrink(inset),
            18.0,
            Stroke::new(3.0, Color32::from_black_alpha((35 - i * 2) as u8)),
            egui::StrokeKind::Inside,
        );
    }
    tape_counter(p, rect, None, time);
}
pub fn channel_flip(p: &egui::Painter, rect: Rect, time: f64, age: f32) {
    let left = 1.0 - age / 0.6;
    if left <= 0.0 {
        return;
    }
    p.rect_filled(rect, 0.0, Color32::from_black_alpha((left * 130.0) as u8));
    snow(p, rect, time, left * 0.4);
    if age < 0.15 {
        let w = rect.width() * (1.0 - age / 0.15);
        let line = Rect::from_center_size(rect.center(), vec2(w, 3.0));
        p.rect_filled(line, 0.0, Color32::WHITE);
        p.rect_filled(
            line.expand2(vec2(0.0, 4.0)),
            0.0,
            Color32::from_white_alpha(40),
        );
    }
}

#[cfg(test)]
mod seek_tests {
    use super::*;

    #[test]
    fn the_can_only_takes_whole_steps() {
        let height = |room| {
            let (step, zoom) = can_fit(room);
            CAN_HEIGHTS[step] as f32 * zoom
        };
        let got = [10.0, 22.0, 34.0, 35.0, 44.0, 56.0, 84.0, 165.0, 260.0].map(height);
        assert_eq!(
            got,
            [14.0, 21.0, 28.0, 35.0, 42.0, 42.0, 84.0, 168.0, 252.0]
        );
    }

    #[test]
    fn the_pointer_maps_to_a_time_inside_the_file() {
        assert_eq!(bar_to_ms(100.0, 100.0, 200.0, 60_000), 0);
        assert_eq!(bar_to_ms(200.0, 100.0, 200.0, 60_000), 30_000);
        assert_eq!(bar_to_ms(300.0, 100.0, 200.0, 60_000), 60_000);
        assert_eq!(bar_to_ms(-50.0, 100.0, 200.0, 60_000), 0, "left of the bar");
        assert_eq!(
            bar_to_ms(900.0, 100.0, 200.0, 60_000),
            60_000,
            "right of it"
        );
        assert_eq!(bar_to_ms(5.0, 0.0, 0.0, 60_000), 0, "no width");
    }

    #[test]
    fn arrow_steps_stay_inside_the_file() {
        assert_eq!(step_ms(10_000, 5000, 60_000), 15_000);
        assert_eq!(step_ms(2000, -5000, 60_000), 0);
        assert_eq!(step_ms(58_000, 5000, 60_000), 60_000);
    }
}
