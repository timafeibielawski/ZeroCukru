//! What a stream of only sound shows instead of a picture: a small demo, as
//! demo groups wrote them in assembly. A landscape made of the sound rolls
//! away to the horizon, a ring of dots spins over it with the bass, and the
//! title rides a sine wave. One mesh of a few thousand triangles.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use eframe::egui::epaint::Mesh;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2, ecolor::Hsva};
use zc_voice::spectrum::BANDS;

use super::theme;

pub(super) type Bands = [f32; BANDS];

/// Rows of the landscape, and how many go by in a second.
const ROWS: usize = 30;
const ROWS_PER_S: f32 = 15.0;
/// The bass in the middle, the treble at both ends.
const COLS: usize = 2 * BANDS - 1;
/// Where the first row stands before the eye, and how far apart they are.
const NEAR: f32 = 1.3;
const STEP: f32 = 0.2;
const EYE: f32 = 1.0;
/// Dots round the ring, and round its tube.
const RING: (usize, usize) = (26, 9);

#[derive(Default)]
struct Scene {
    /// The newest first.
    rows: VecDeque<Bands>,
    now: Bands,
    /// Part of a row gone by since the last one.
    scroll: f32,
    spin: f32,
    last: f64,
}

impl Scene {
    fn advance(&mut self, time: f64, heard: &Bands) {
        let dt = (time - self.last).clamp(0.0, 0.1) as f32;
        self.last = time;
        for (n, h) in self.now.iter_mut().zip(heard) {
            *n = h.max(*n - dt * 2.2);
        }
        self.spin += dt * (0.5 + 2.0 * self.bass());
        self.scroll += dt * ROWS_PER_S;
        while self.scroll >= 1.0 {
            self.scroll -= 1.0;
            self.rows.push_front(self.now);
            self.rows.truncate(ROWS);
        }
    }

    fn bass(&self) -> f32 {
        self.now[..5].iter().sum::<f32>() / 5.0
    }

    fn height(&self, row: usize, col: usize) -> f32 {
        let band = col.abs_diff(BANDS - 1);
        match row {
            0 => self.now[band],
            n => self.rows.get(n - 1).map_or(0.0, |r| r[band]),
        }
    }
}

fn hue(h: f32, v: f32) -> Color32 {
    Hsva::new(h.rem_euclid(1.0), 0.8, v.clamp(0.0, 1.0), 1.0).into()
}

fn quad(mesh: &mut Mesh, points: [Pos2; 4], colours: [Color32; 4]) {
    let at = mesh.vertices.len() as u32;
    for (p, c) in points.into_iter().zip(colours) {
        mesh.colored_vertex(p, c);
    }
    mesh.add_triangle(at, at + 1, at + 2);
    mesh.add_triangle(at, at + 2, at + 3);
}

/// Draws the stream `id` called `title`, sounding like `heard`, into `rect`.
pub(super) fn show(ui: &egui::Ui, rect: Rect, id: &str, title: &str, heard: &Bands) {
    let key = egui::Id::unique(("visualiser", id));
    let scene = ui.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Scene>>>(key).clone());
    let mut scene = scene.lock().unwrap_or_else(PoisonError::into_inner);
    let time = ui.input(|i| i.time);
    scene.advance(time, heard);
    let t = time as f32;
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, Color32::BLACK);
    let mut mesh = Mesh::default();
    landscape(&mut mesh, rect, &scene, t);
    dots(&mut mesh, rect, &scene, t);
    p.add(mesh);
    if rect.height() > 130.0 {
        wavy_title(&p, rect, title, t);
    }
    ui.ctx().request_repaint_after(Duration::from_millis(33));
}

fn landscape(mesh: &mut Mesh, rect: Rect, scene: &Scene, t: f32) {
    let zoom = rect.height() * 0.95;
    let horizon = rect.top() + rect.height() * 0.4;
    // The whole land sways a little, so its depth shows.
    let (sin, cos) = (0.12 * (t * 0.35).sin()).sin_cos();
    let middle = NEAR + STEP * ROWS as f32 / 2.0;
    let place = |row: usize, col: usize| {
        let high = scene.height(row, col);
        // Never quite still, not even in silence.
        let swell = 0.03 * (col as f32 * 0.5 + t * 1.7).sin() * (row as f32 * 0.6 - t).cos();
        let x = (col as f32 / (COLS - 1) as f32 - 0.5) * 6.0;
        // Rows glide on between two that are taken in; the first stays.
        let gone = if row == 0 { 0.0 } else { scene.scroll - 1.0 };
        let z = STEP * (row as f32 + gone).max(0.0) + NEAR - middle;
        let (x, z) = (x * cos - z * sin, (x * sin + z * cos + middle).max(0.4));
        let y = EYE - (high * 0.75 + swell);
        let far = 1.0 - row as f32 / ROWS as f32;
        let h = col as f32 / COLS as f32 * 0.7 + row as f32 * 0.012 - t * 0.07;
        (
            Pos2::new(rect.center().x + zoom * x / z, horizon + zoom * y / z * 0.8),
            h,
            (0.25 + 0.75 * high) * far,
        )
    };
    // From the back, so that near hills hide far ones.
    for row in (0..ROWS).rev() {
        let line = (rect.height() / 300.0 * (1.6 - row as f32 / ROWS as f32)).max(0.6);
        for col in 0..COLS - 1 {
            let (a, ha, va) = place(row, col);
            let (b, hb, vb) = place(row, col + 1);
            let (c, hc, vc) = place(row + 1, col + 1);
            let (d, hd, vd) = place(row + 1, col);
            quad(
                mesh,
                [a, b, c, d],
                [
                    hue(ha, va * 0.35),
                    hue(hb, vb * 0.35),
                    hue(hc, vc * 0.3),
                    hue(hd, vd * 0.3),
                ],
            );
            let up = Vec2::new(0.0, line);
            let (ca, cb) = (hue(ha, va * 1.3), hue(hb, vb * 1.3));
            quad(mesh, [a - up, b - up, b + up, a + up], [ca, cb, cb, ca]);
        }
    }
}

fn dots(mesh: &mut Mesh, rect: Rect, scene: &Scene, t: f32) {
    let centre = Pos2::new(rect.center().x, rect.top() + rect.height() * 0.25);
    let size = rect.height() * 0.13 * (1.0 + 0.35 * scene.bass());
    let (sa, ca) = (scene.spin * 0.9).sin_cos();
    let (sb, cb) = (scene.spin * 0.6 + 0.6).sin_cos();
    let mut all = Vec::with_capacity(RING.0 * RING.1);
    for i in 0..RING.0 {
        let round = i as f32 / RING.0 as f32;
        let (su, cu) = (round * std::f32::consts::TAU).sin_cos();
        for j in 0..RING.1 {
            let (sv, cv) = (j as f32 / RING.1 as f32 * std::f32::consts::TAU).sin_cos();
            let (x, y, z) = ((1.0 + 0.4 * cv) * cu, (1.0 + 0.4 * cv) * su, 0.4 * sv);
            let (x, z) = (x * ca - z * sa, x * sa + z * ca);
            let (y, z) = (y * cb - z * sb, y * sb + z * cb);
            all.push((z, x, y, round));
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (z, x, y, round) in all {
        let near = 3.0 / (3.0 + z);
        let at = centre + Vec2::new(x, y) * size * near;
        let r = (rect.height() * 0.0065 * near * near).max(0.6);
        let c = hue(round + t * 0.1, 0.35 + 0.65 * (near - 0.68) / 1.2);
        let (w, h) = (Vec2::new(r, 0.0), Vec2::new(0.0, r));
        quad(
            mesh,
            [at - w - h, at + w - h, at + w + h, at - w + h],
            [c; 4],
        );
    }
}

fn wavy_title(p: &egui::Painter, rect: Rect, title: &str, t: f32) {
    let font = FontId::new(rect.height() * 0.085, theme::serif_italic());
    let widest = rect.width() * 0.44;
    let mut title = title.to_string();
    let galley = loop {
        let g = p.layout_no_wrap(title.clone(), font.clone(), Color32::WHITE);
        if g.size().x <= widest || title.chars().count() < 4 {
            break g;
        }
        title.pop();
        title.pop();
        title.push('…');
    };
    let left = rect.center().x - galley.size().x / 2.0;
    let base = rect.top() + rect.height() * 0.88;
    let glyphs = galley.rows.iter().flat_map(|r| &r.glyphs);
    for (i, g) in glyphs.enumerate() {
        let lift = (t * 3.0 + i as f32 * 0.55).sin() * rect.height() * 0.016;
        let at = Pos2::new(left + g.pos.x, base + lift);
        let shade = Vec2::splat(rect.height() / 150.0);
        p.text(
            at + shade,
            Align2::LEFT_CENTER,
            g.chr,
            font.clone(),
            Color32::BLACK,
        );
        let c = hue(i as f32 * 0.045 - t * 0.2, 1.0);
        p.text(at, Align2::LEFT_CENTER, g.chr, font.clone(), c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_land_follows_the_sound_and_stays_small() {
        let mut s = Scene::default();
        let mut time = 100.0;
        for _ in 0..200 {
            time += 1.0 / 30.0;
            s.advance(time, &[0.8; BANDS]);
        }
        assert_eq!(s.rows.len(), ROWS);
        assert_eq!((s.height(0, BANDS - 1), s.height(ROWS, 0)), (0.8, 0.8));
        // Silence flattens it from the front, and a long pause (the window
        // was hidden) brings no flood of rows.
        s.advance(time + 3_600.0, &[0.0; BANDS]);
        assert!(s.height(0, 0) < 0.8 && s.height(5, 0) > 0.7);
    }
}
