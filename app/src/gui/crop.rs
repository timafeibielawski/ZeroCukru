//! The picture crop box: drag the picture under a round window, zoom with
//! the slider or the wheel, and keep what is inside the circle.

use eframe::egui::{
    self, Color32, Frame, Key, Margin, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2, pos2,
};

use super::theme;

/// Biggest zoom.
pub const MAX_ZOOM: f32 = 4.0;
/// The crop view's side, and the round window's diameter inside it.
const VIEW: f32 = 320.0;
const WINDOW: f32 = 280.0;
/// The picture is shrunk to this many pixels a side for cropping.
const WORK_SIDE: u32 = 1024;

pub struct Crop {
    img: image::RgbaImage,
    tex: TextureHandle,
    zoom: f32,
    /// The middle of the round window, in picture pixels.
    centre: (f32, f32),
}

/// What the crop window shows, as a square in picture pixels
/// `(x, y, side)`. At zoom 1 it is the biggest square that fits; zooming
/// shrinks it. The window is moved back inside the picture, so the circle
/// is always covered.
pub fn crop_square(w: f32, h: f32, zoom: f32, cx: f32, cy: f32) -> (f32, f32, f32) {
    let side = w.min(h) / zoom.clamp(1.0, MAX_ZOOM);
    let x = (cx - side / 2.0).clamp(0.0, (w - side).max(0.0));
    let y = (cy - side / 2.0).clamp(0.0, (h - side).max(0.0));
    (x, y, side)
}

impl Crop {
    pub fn open(ctx: &egui::Context, bytes: &[u8]) -> Result<Crop, String> {
        let mut img = image::load_from_memory(bytes)
            .map_err(|_| "I can use BMP, JPEG, PNG and TIFF pictures".to_string())?;
        if img.width().max(img.height()) > WORK_SIDE {
            img = img.resize(WORK_SIDE, WORK_SIDE, image::imageops::FilterType::Triangle);
        }
        let img = img.to_rgba8();
        let tex = ctx.load_texture(
            "crop",
            egui::ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            ),
            TextureOptions::LINEAR,
        );
        let centre = (img.width() as f32 / 2.0, img.height() as f32 / 2.0);
        Ok(Crop {
            img,
            tex,
            zoom: 1.0,
            centre,
        })
    }

    fn square(&self) -> (f32, f32, f32) {
        crop_square(
            self.img.width() as f32,
            self.img.height() as f32,
            self.zoom,
            self.centre.0,
            self.centre.1,
        )
    }

    /// What is inside the circle, as PNG bytes.
    fn result(&self) -> Option<Vec<u8>> {
        let (x, y, side) = self.square();
        let side = (side.round() as u32).max(1);
        let x = (x.round() as u32).min(self.img.width().saturating_sub(side));
        let y = (y.round() as u32).min(self.img.height().saturating_sub(side));
        let cut = image::imageops::crop_imm(&self.img, x, y, side, side).to_image();
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(cut)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .ok()?;
        Some(png)
    }
}

/// A round piece of a texture (a mesh whose UVs follow the circle).
fn round_piece(p: &egui::Painter, c: egui::Pos2, r: f32, tex: &TextureHandle, uv: Rect) {
    let mut mesh = egui::Mesh::with_texture(tex.id());
    let steps = 64u32;
    let vertex = |pos, uv| egui::epaint::Vertex {
        pos,
        uv,
        color: Color32::WHITE,
    };
    mesh.vertices.push(vertex(c, uv.center()));
    for i in 0..=steps {
        let a = i as f32 / steps as f32 * std::f32::consts::TAU;
        let d = Vec2::new(a.cos(), a.sin());
        mesh.vertices.push(vertex(
            c + d * r,
            uv.center() + Vec2::new(d.x * uv.width(), d.y * uv.height()) * 0.5,
        ));
    }
    for i in 0..steps {
        mesh.indices.extend([0, i + 1, i + 2]);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// The dim outside the round window, inside the square view.
fn dim_outside(p: &egui::Painter, view: Rect, c: egui::Pos2, r: f32) {
    let dim = Color32::from_black_alpha(165);
    let steps = 48;
    for (corner, start) in [
        (view.right_bottom(), 0.0),
        (view.left_bottom(), 0.25),
        (view.left_top(), 0.5),
        (view.right_top(), 0.75),
    ] {
        let point = |i: u32| {
            let a = (start + 0.25 * i as f32 / steps as f32) * std::f32::consts::TAU;
            c + Vec2::new(a.cos(), a.sin()) * r
        };
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(corner, dim);
        for i in 0..=steps {
            mesh.colored_vertex(point(i), dim);
        }
        for i in 0..steps {
            mesh.add_triangle(0, i + 1, i + 2);
        }
        p.add(egui::Shape::mesh(mesh));
    }
    p.circle_stroke(c, r, Stroke::new(2.0, Color32::WHITE));
}

pub enum Outcome {
    Open,
    Cancel,
    /// PNG of what is inside the circle.
    Apply(Vec<u8>),
}

impl Crop {
    pub fn show(&mut self, ctx: &egui::Context) -> Outcome {
        let mut outcome = Outcome::Open;
        egui::Modal::new(egui::Id::unique("crop-picture"))
            .frame(
                Frame::new()
                    .fill(theme::DIALOG)
                    .stroke(Stroke::new(1.0, theme::TRIM))
                    .corner_radius(4)
                    .inner_margin(Margin::same(20))
                    .shadow(theme::HARD_SHADOW),
            )
            .backdrop_color(Color32::from_rgba_unmultiplied(6, 3, 6, 200))
            .show(ctx, |ui| {
                ui.set_width(VIEW);
                ui.label(
                    RichText::new("crop your picture")
                        .family(theme::serif())
                        .size(20.0)
                        .color(theme::HEADING),
                );
                ui.add_space(8.0);
                let (view, drag) = ui.allocate_exact_size(Vec2::splat(VIEW), Sense::drag());
                let c = view.center();
                let (w, h) = (self.img.width() as f32, self.img.height() as f32);
                // Pixels on screen for each picture pixel.
                let scale = WINDOW / self.square().2;
                if drag.dragged() {
                    let d = drag.drag_delta();
                    self.centre.0 -= d.x / scale;
                    self.centre.1 -= d.y / scale;
                }
                if ui.rect_contains_pointer(view) {
                    let wheel = ui.input(|i| i.smooth_scroll_delta.y);
                    self.zoom = (self.zoom * (wheel * 0.003).exp()).clamp(1.0, MAX_ZOOM);
                }
                // Back inside the picture whatever just moved.
                let (x, y, side) = self.square();
                self.centre = (x + side / 2.0, y + side / 2.0);
                let scale = WINDOW / side;
                let p = ui.painter_at(view);
                p.rect_filled(view, 0.0, Color32::BLACK);
                let at = Rect::from_min_size(
                    pos2(c.x - self.centre.0 * scale, c.y - self.centre.1 * scale),
                    Vec2::new(w * scale, h * scale),
                );
                p.image(
                    self.tex.id(),
                    at,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                dim_outside(&p, view, c, WINDOW / 2.0);
                drag.on_hover_cursor(egui::CursorIcon::Grab);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    // The round preview, as others will see it.
                    let (prev, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                    let (x, y, side) = self.square();
                    let uv = Rect::from_min_max(
                        pos2(x / w, y / h),
                        pos2((x + side) / w, (y + side) / h),
                    );
                    round_piece(ui.painter(), prev.center(), 26.0, &self.tex, uv);
                    ui.painter()
                        .circle_stroke(prev.center(), 27.0, Stroke::new(1.5, theme::PAPER));
                    ui.add(
                        egui::Slider::new(&mut self.zoom, 1.0..=MAX_ZOOM)
                            .show_value(false)
                            .text("zoom"),
                    );
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if theme::primary(ui, true, "Apply".to_string(), 90.0).clicked() {
                        if let Some(png) = self.result() {
                            outcome = Outcome::Apply(png);
                        } else {
                            outcome = Outcome::Cancel;
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Outcome::Cancel;
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            outcome = Outcome::Cancel;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_circle_is_always_covered() {
        // A wide picture at zoom 1: the square is as tall as the picture.
        assert_eq!(
            crop_square(400.0, 200.0, 1.0, 200.0, 100.0),
            (100.0, 0.0, 200.0)
        );
        // Panned too far left or right: held at the edge.
        assert_eq!(
            crop_square(400.0, 200.0, 1.0, -50.0, 100.0),
            (0.0, 0.0, 200.0)
        );
        assert_eq!(
            crop_square(400.0, 200.0, 1.0, 900.0, 100.0),
            (200.0, 0.0, 200.0)
        );
        // Zoomed in 4x: a quarter of the side, free to move in both ways.
        assert_eq!(crop_square(400.0, 200.0, 4.0, 10.0, 10.0), (0.0, 0.0, 50.0));
        let (x, y, s) = crop_square(400.0, 200.0, 4.0, 300.0, 150.0);
        assert_eq!((x, y, s), (275.0, 125.0, 50.0));
        // Zoom is held between 1 and the maximum.
        assert_eq!(crop_square(300.0, 300.0, 0.1, 150.0, 150.0).2, 300.0);
        assert_eq!(crop_square(300.0, 300.0, 40.0, 150.0, 150.0).2, 75.0);
        // Never outside the picture.
        for zoom in [1.0, 1.7, 4.0] {
            for c in [-100.0, 0.0, 120.0, 1000.0] {
                let (x, y, s) = crop_square(500.0, 300.0, zoom, c, c);
                assert!(x >= 0.0 && y >= 0.0 && x + s <= 500.0 && y + s <= 300.0);
            }
        }
    }
}
