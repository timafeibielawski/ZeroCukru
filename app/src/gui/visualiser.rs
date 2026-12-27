//! What a stream of only sound shows instead of a picture: a scene from a
//! game of the first PlayStation, drawn by a small renderer of its own. It
//! has that console's habits on purpose: few pixels, corners that snap to
//! them, textures that swim, 15-bit colour with dithering, and thick fog.
//! A car drives through a city whose towers are the music's spectrum, then
//! someone snowboards below mountains made of it, jumping with the bass.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2, ecolor::Hsva};
use zc_voice::spectrum::BANDS;

use super::theme;

pub(super) type Bands = [f32; BANDS];
type V3 = [f32; 3];

/// Lines of the picture; it is as wide as its place asks.
const LINES: usize = 180;
/// Seconds of each scene before the other, and of the fade between.
const SCENE_S: f32 = 26.0;
const FADE_S: f32 = 0.7;
const FRAME_S: f64 = 1.0 / 30.0;
const NEAR: f32 = 0.2;

fn hash(n: i32) -> f32 {
    let mut h = (n as u32).wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    h ^= h >> 15;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    (h & 0xffff) as f32 / 65_536.0
}

fn hsv(h: f32, s: f32, v: f32) -> V3 {
    Hsva::new(h.rem_euclid(1.0), s, v, 1.0).to_rgb()
}

fn mix(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn scale(a: V3, k: f32) -> V3 {
    a.map(|c| c * k)
}

// ---- textures -------------------------------------------------------------

const TEXELS: usize = 32;
struct Texture(Vec<V3>);

impl Texture {
    fn new(f: impl Fn(usize, usize, f32) -> V3) -> Self {
        let texel = |i: usize| f(i % TEXELS, i / TEXELS, hash(i as i32 * 7 + 3));
        Self((0..TEXELS * TEXELS).map(texel).collect())
    }

    fn at(&self, u: f32, v: f32) -> V3 {
        // Kept above zero, where cutting off is rounding down, and a power
        // of two: this runs for every pixel.
        let wrap = |x: f32| (x * TEXELS as f32 + 65_536.0) as u32 as usize % TEXELS;
        self.0[wrap(v) * TEXELS + wrap(u)]
    }
}

struct Textures {
    plain: Texture,
    concrete: Texture,
    road: Texture,
    windows: Texture,
    snow: Texture,
}

static TEXTURES: LazyLock<Textures> = LazyLock::new(|| Textures {
    plain: Texture::new(|_, _, n| [0.93 + 0.07 * n; 3]),
    concrete: Texture::new(|x, y, n| {
        let seam = if x == 0 || y == 0 { 0.55 } else { 1.0 };
        [(0.65 + 0.35 * n) * seam; 3]
    }),
    road: Texture::new(|x, y, n| {
        let grit = 0.24 + 0.12 * n;
        match x {
            1 | 30 => [0.8, 0.8, 0.75],
            15 | 16 if y < 16 => [0.95, 0.75, 0.2],
            _ => [grit, grit, grit * 1.1],
        }
    }),
    windows: Texture::new(|x, y, n| {
        let pane = x % 8 > 1 && x % 8 < 7 && y % 8 > 1 && y % 8 < 6;
        let lit = hash((x / 8 * 13 + y / 8 * 31) as i32) > 0.45;
        match (pane, lit) {
            (true, true) => [1.0, 0.95, 0.8],
            (true, false) => [0.12, 0.12, 0.18],
            _ => [0.25 + 0.12 * n; 3],
        }
    }),
    snow: Texture::new(|_, y, n| {
        let k = 0.9 + 0.1 * n - if y % 11 == 0 { 0.05 } else { 0.0 };
        [k * 0.95, k * 0.98, k]
    }),
});

// ---- the renderer ---------------------------------------------------------

#[derive(Clone, Copy)]
struct Vertex {
    at: V3,
    uv: [f32; 2],
}

/// A thing in the world: where it is and how it is turned.
#[derive(Clone, Copy)]
struct Body {
    at: V3,
    axes: [V3; 3],
}

impl Body {
    /// Turned by `yaw`, then `pitch`, then `roll` about its own axes.
    fn new(at: V3, yaw: f32, pitch: f32, roll: f32) -> Self {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let (sr, cr) = roll.sin_cos();
        let turn = |[x, y, z]: V3| {
            let (x, y) = (x * cr - y * sr, x * sr + y * cr);
            let (y, z) = (y * cp - z * sp, y * sp + z * cp);
            [x * cy + z * sy, y, z * cy - x * sy]
        };
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(turn);
        Self { at, axes }
    }

    fn out(&self, p: V3) -> V3 {
        std::array::from_fn(|i| self.at[i] + (0..3).map(|a| self.axes[a][i] * p[a]).sum::<f32>())
    }

    fn into(self, p: V3) -> V3 {
        let d: V3 = std::array::from_fn(|i| p[i] - self.at[i]);
        self.axes.map(|a| (0..3).map(|i| a[i] * d[i]).sum())
    }
}

/// How a surface looks.
#[derive(Clone, Copy)]
struct Paint<'a> {
    texture: &'a Texture,
    tint: V3,
    /// Shines through the fog.
    glows: bool,
}

struct Canvas {
    width: usize,
    colour: Vec<V3>,
    /// One over the distance of what is drawn there.
    depth: Vec<f32>,
    eye: Body,
    fog: V3,
    fog_from: f32,
    fog_to: f32,
}

impl Canvas {
    fn new(width: usize, eye: Body, fog: V3, reach: f32) -> Self {
        Self {
            width,
            colour: vec![fog; width * LINES],
            depth: vec![0.0; width * LINES],
            eye,
            fog,
            fog_from: reach * 0.25,
            fog_to: reach,
        }
    }

    fn sky(&mut self, top: V3, low: V3) {
        for (y, line) in self.colour.chunks_mut(self.width).enumerate() {
            let t = (y as f32 / (LINES as f32 * 0.55)).min(1.0);
            line.fill(mix(top, low, t * t));
        }
    }

    /// A dot straight on the picture, behind everything drawn later.
    fn dot(&mut self, x: i32, y: i32, c: V3) {
        if (0..self.width as i32).contains(&x) && (0..LINES as i32).contains(&y) {
            self.colour[y as usize * self.width + x as usize] = c;
        }
    }

    fn quad(&mut self, corners: [Vertex; 4], paint: Paint) {
        let seen = corners.map(|v| Vertex {
            at: self.eye.into(v.at),
            uv: v.uv,
        });
        // Cut off what is behind the eye.
        let mut shape: Vec<Vertex> = Vec::with_capacity(6);
        for i in 0..4 {
            let (a, b) = (seen[i], seen[(i + 1) % 4]);
            if a.at[2] >= NEAR {
                shape.push(a);
            }
            if (a.at[2] >= NEAR) != (b.at[2] >= NEAR) {
                let t = (NEAR - a.at[2]) / (b.at[2] - a.at[2]);
                shape.push(Vertex {
                    at: mix(a.at, b.at, t),
                    uv: std::array::from_fn(|k| a.uv[k] + (b.uv[k] - a.uv[k]) * t),
                });
            }
        }
        if shape.len() < 3 || shape.iter().all(|v| v.at[2] > self.fog_to) && !paint.glows {
            return;
        }
        let zoom = LINES as f32 * 0.9;
        // x and y snapped to whole pixels: the console had no parts of one.
        let flat: Vec<[f32; 6]> = shape
            .iter()
            .map(|v| {
                let [x, y, z] = v.at;
                let fog = ((z - self.fog_from) / (self.fog_to - self.fog_from)).clamp(0.0, 1.0);
                [
                    (self.width as f32 / 2.0 + zoom * x / z).round(),
                    (LINES as f32 / 2.0 - zoom * y / z).round(),
                    1.0 / z,
                    v.uv[0],
                    v.uv[1],
                    if paint.glows { fog * 0.4 } else { fog },
                ]
            })
            .collect();
        for i in 1..flat.len() - 1 {
            self.triangle(flat[0], flat[i], flat[i + 1], paint);
        }
    }

    /// Everything is spread evenly over the triangle as it lies on screen,
    /// with no regard for depth: that is what makes textures swim.
    fn triangle(&mut self, a: [f32; 6], b: [f32; 6], c: [f32; 6], paint: Paint) {
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area == 0.0 {
            return;
        }
        let span = |i: usize, max: usize| {
            let low = a[i].min(b[i]).min(c[i]).clamp(0.0, max as f32);
            let high = a[i].max(b[i]).max(c[i]).clamp(0.0, max as f32);
            low as usize..high as usize
        };
        // How much of each corner there is in a pixel changes evenly along
        // a line, so each line's first and last pixel can be told at once.
        let step_b = (c[1] - a[1]) / area;
        let step_c = (a[1] - b[1]) / area;
        let steps = [-step_b - step_c, step_b, step_c];
        let columns = span(0, self.width);
        for y in span(1, LINES) {
            let py = y as f32 + 0.5 - a[1];
            let wb = ((0.5 - a[0]) * (c[1] - a[1]) - py * (c[0] - a[0])) / area;
            let wc = ((b[0] - a[0]) * py - (b[1] - a[1]) * (0.5 - a[0])) / area;
            let start = [1.0 - wb - wc, wb, wc];
            let (mut from, mut to) = (columns.start as f32, columns.end as f32);
            for (w, step) in start.into_iter().zip(steps) {
                if step > 0.0 {
                    from = from.max((-w / step).ceil());
                } else if step < 0.0 {
                    to = to.min((-w / step).floor() + 1.0);
                } else if w < 0.0 {
                    to = 0.0;
                }
            }
            for x in from as usize..to.max(0.0) as usize {
                let [wa, wb, wc] = std::array::from_fn(|i| start[i] + steps[i] * x as f32);
                let of = |i: usize| a[i] * wa + b[i] * wb + c[i] * wc;
                let at = y * self.width + x;
                let near = of(2);
                if near <= self.depth[at] {
                    continue;
                }
                self.depth[at] = near;
                let texel = paint.texture.at(of(3), of(4));
                let lit = std::array::from_fn(|i| texel[i] * paint.tint[i]);
                self.colour[at] = mix(lit, self.fog, of(5));
            }
        }
    }

    /// A box, its top `taper` times as large as its bottom, lit from above.
    fn block(&mut self, body: &Body, at: V3, half: V3, taper: f32, tiles: f32, paint: Paint) {
        let corner = |x: f32, y: f32, z: f32| {
            let k = if y > 0.0 { taper } else { 1.0 };
            body.out([
                at[0] + x * half[0] * k,
                at[1] + y * half[1],
                at[2] + z * half[2] * k,
            ])
        };
        let up = half[1] / half[0].max(half[2]).max(0.01) * tiles;
        // Each side: four corners, how bright, how often the texture repeats.
        let sides = [
            ([(-1, 1, -1), (1, 1, -1), (1, 1, 1), (-1, 1, 1)], 1.0, tiles),
            (
                [(-1, 1, -1), (1, 1, -1), (1, -1, -1), (-1, -1, -1)],
                0.8,
                up,
            ),
            ([(-1, 1, 1), (1, 1, 1), (1, -1, 1), (-1, -1, 1)], 0.6, up),
            (
                [(-1, 1, 1), (-1, 1, -1), (-1, -1, -1), (-1, -1, 1)],
                0.62,
                up,
            ),
            ([(1, 1, 1), (1, 1, -1), (1, -1, -1), (1, -1, 1)], 0.68, up),
        ];
        for (corners, light, down) in sides {
            let uv = [[0.0, 0.0], [tiles, 0.0], [tiles, down], [0.0, down]];
            let vertices = std::array::from_fn(|i| {
                let (x, y, z) = corners[i];
                Vertex {
                    at: corner(x as f32, y as f32, z as f32),
                    uv: uv[i],
                }
            });
            let light = if paint.glows { 1.0 } else { light };
            let tint = scale(paint.tint, light);
            self.quad(vertices, Paint { tint, ..paint });
        }
    }

    /// The picture in 15-bit colour, dithered, `light` 0 (black) to 1.
    fn finish(&self, light: f32) -> egui::ColorImage {
        const BAYER: [[f32; 4]; 4] = [
            [0.0, 8.0, 2.0, 10.0],
            [12.0, 4.0, 14.0, 6.0],
            [3.0, 11.0, 1.0, 9.0],
            [15.0, 7.0, 13.0, 5.0],
        ];
        let pixels = self.colour.iter().enumerate().map(|(i, c)| {
            let threshold = BAYER[i / self.width % 4][i % self.width % 4] / 16.0;
            let [r, g, b] = c.map(|c| {
                let step = ((c * light * 31.0 + threshold) as u32).min(31);
                (step * 255 / 31) as u8
            });
            Color32::from_rgb(r, g, b)
        });
        egui::ColorImage::new([self.width, LINES], pixels.collect())
    }
}

// ---- the scenes -----------------------------------------------------------

#[derive(Default)]
struct Scene {
    now: Bands,
    bass: f32,
    /// The bass as it usually is, to tell a beat from it.
    usual: f32,
    /// How far along we are, and seconds since the last jump began.
    way: f32,
    jump: f32,
    clock: f32,
    last: f64,
    texture: Option<egui::TextureHandle>,
}

fn bend(z: f32) -> f32 {
    4.0 * (z * 0.021).sin() + 2.5 * (z * 0.047 + 1.0).sin()
}

fn rise(z: f32) -> f32 {
    1.6 * (z * 0.03).sin()
}

/// The slope to snowboard down: a wide gully with bumps.
fn slope(x: f32, z: f32) -> f32 {
    let side = x - bend(z);
    -0.3 * z + 0.035 * side * side + 0.3 * (z * 0.35).sin() * (x * 0.5).cos()
}

impl Scene {
    fn advance(&mut self, time: f64, heard: &Bands) {
        let dt = (time - self.last).clamp(0.0, 0.1) as f32;
        self.last = time;
        for (n, h) in self.now.iter_mut().zip(heard) {
            *n = h.max(*n - dt * 2.2);
        }
        let bass = heard[..5].iter().sum::<f32>() / 5.0;
        self.bass = bass.max(self.bass - dt * 2.5);
        self.usual += (bass - self.usual) * (dt * 1.5).min(1.0);
        self.jump += dt;
        if self.jump > 1.6 && bass > self.usual * 1.25 + 0.06 {
            self.jump = 0.0;
        }
        self.clock += dt;
        self.way += dt * (13.0 + 12.0 * self.bass);
    }

    fn snowing(&self) -> bool {
        #[cfg(test)]
        if std::env::var("ZC_SHOT_SNOW").is_ok() {
            return true;
        }
        self.clock % (2.0 * SCENE_S) >= SCENE_S
    }

    fn draw(&self, width: usize) -> egui::ColorImage {
        let canvas = if self.snowing() {
            self.snowboard(width)
        } else {
            self.drive(width)
        };
        let into = self.clock % SCENE_S;
        canvas.finish((into.min(SCENE_S - into) / FADE_S).min(1.0))
    }

    fn drive(&self, width: usize) -> Canvas {
        let tx = &*TEXTURES;
        let t = self.clock;
        let haze = hsv(0.9 + 0.12 * (t * 0.11).sin(), 0.6, 0.42);
        let z0 = self.way;
        let turn = ((bend(z0 + 9.0) - bend(z0)) / 9.0).atan();
        let eye = [bend(z0) * 0.94, rise(z0) + 2.1, z0];
        let eye = Body::new(eye, turn, 0.13, -turn * 0.35);
        let mut c = Canvas::new(width, eye, haze, 78.0);
        c.sky(hsv(0.7, 0.75, 0.14), haze);
        let first = (z0 / 4.0).floor() as i32 - 1;
        for i in first..first + 22 {
            let (za, zb) = (i as f32 * 4.0, (i + 1) as f32 * 4.0);
            let mut strip = |from: f32, to: f32, drop: f32, texture, tint, u: f32| {
                let corner = |side: f32, z: f32, uv| Vertex {
                    at: [bend(z) + side, rise(z) + drop, z],
                    uv,
                };
                let vertices = [
                    corner(from, za, [0.0, 0.0]),
                    corner(to, za, [u, 0.0]),
                    corner(to, zb, [u, 1.0]),
                    corner(from, zb, [0.0, 1.0]),
                ];
                let glows = false;
                c.quad(
                    vertices,
                    Paint {
                        texture,
                        tint,
                        glows,
                    },
                );
            };
            strip(-3.6, 3.6, 0.0, &tx.road, [1.0; 3], 1.0);
            for side in [-1.0, 1.0] {
                strip(
                    side * 3.6,
                    side * 24.0,
                    0.12,
                    &tx.concrete,
                    [0.5, 0.42, 0.5],
                    5.0,
                );
            }
        }
        // The towers: one band of the music each, taller when it is loud.
        for i in first / 2..first / 2 + 11 {
            for (s, side) in [-1.0f32, 1.0].into_iter().enumerate() {
                let n = i * 2 + s as i32;
                if hash(n * 5) < 0.12 {
                    continue;
                }
                let loud = self.now[(n * 7).rem_euclid(BANDS as i32) as usize];
                let z = i as f32 * 8.0;
                let wide = 2.2 + 1.4 * hash(n * 3 + 1);
                let high = (3.0 + 6.0 * hash(n + 9)) * (0.65 + 1.1 * loud);
                let at = [
                    bend(z) + side * (6.6 + wide + 3.0 * hash(n * 11)),
                    rise(z) + high - 0.5,
                    z,
                ];
                let tint = scale(hsv(hash(n * 17), 0.55, 1.0), 0.45 + 0.75 * loud);
                let paint = Paint {
                    texture: &tx.windows,
                    tint,
                    glows: loud > 0.55,
                };
                let body = Body::new(at, 0.0, 0.0, 0.0);
                c.block(&body, [0.0; 3], [wide, high, 3.0], 1.0, 1.0, paint);
            }
            // Bare concrete gates over the road.
            if i.rem_euclid(6) == 0 {
                let z = i as f32 * 8.0 + 4.0;
                let body = Body::new([bend(z), rise(z), z], 0.0, 0.0, 0.0);
                let paint = Paint {
                    texture: &tx.concrete,
                    tint: [0.75, 0.68, 0.7],
                    glows: false,
                };
                for x in [-4.6, 4.6] {
                    c.block(&body, [x, 2.6, 0.0], [0.6, 2.8, 0.9], 1.0, 1.0, paint);
                }
                c.block(&body, [0.0, 5.9, 0.0], [5.4, 0.6, 1.0], 1.0, 3.0, paint);
            }
        }
        self.car(&mut c);
        c
    }

    fn car(&self, c: &mut Canvas) {
        let tx = &*TEXTURES;
        let t = self.clock;
        let z = self.way + 6.2;
        let drift = 1.5 * (t * 0.7).sin();
        let turn = ((bend(z + 2.0) - bend(z)) / 2.0).atan() + 0.16 * (t * 0.7).cos();
        let hop = 0.05 * self.bass + 0.015 * (t * 31.0).sin();
        let car = Body::new(
            [bend(z) + drift, rise(z) + hop, z],
            turn,
            0.0,
            -0.07 * (t * 0.7).cos(),
        );
        let paint = |texture, tint| Paint {
            texture,
            tint,
            glows: false,
        };
        let shine = |tint| Paint {
            texture: &tx.plain,
            tint,
            glows: true,
        };
        let red = [0.86, 0.1, 0.2];
        let shadow = paint(&tx.plain, [0.05, 0.03, 0.06]);
        c.block(&car, [0.0, 0.03, 0.0], [1.0, 0.02, 2.1], 1.0, 1.0, shadow);
        c.block(
            &car,
            [0.0, 0.55, 0.0],
            [0.92, 0.24, 2.0],
            0.96,
            1.0,
            paint(&tx.plain, red),
        );
        let glass = paint(&tx.plain, [0.16, 0.2, 0.32]);
        c.block(&car, [0.0, 1.0, -0.15], [0.8, 0.24, 1.1], 0.72, 1.0, glass);
        let roof = paint(&tx.plain, scale(red, 0.9));
        c.block(&car, [0.0, 1.26, -0.15], [0.58, 0.04, 0.8], 1.0, 1.0, roof);
        c.block(&car, [0.0, 1.0, -1.85], [0.85, 0.04, 0.2], 1.0, 1.0, roof);
        let tyre = paint(&tx.plain, [0.1, 0.1, 0.12]);
        for (x, wz) in [(-0.85, -1.25), (0.85, -1.25), (-0.85, 1.25), (0.85, 1.25)] {
            let wheel = Body {
                at: car.out([x, 0.33, wz]),
                axes: Body::new([0.0; 3], turn, self.way * 0.8, 0.0).axes,
            };
            c.block(&wheel, [0.0; 3], [0.14, 0.32, 0.22], 1.0, 1.0, tyre);
            c.block(&wheel, [0.0; 3], [0.14, 0.22, 0.32], 1.0, 1.0, tyre);
        }
        // Tail lights that burn with the bass, and a number plate.
        for x in [-0.62, 0.62] {
            let lamp = shine([0.6 + 0.4 * self.bass, 0.08 + 0.4 * self.bass, 0.1]);
            c.block(&car, [x, 0.6, -2.0], [0.22, 0.08, 0.05], 1.0, 1.0, lamp);
        }
        let plate = shine([0.8, 0.8, 0.55]);
        c.block(&car, [0.0, 0.52, -2.0], [0.2, 0.07, 0.04], 1.0, 1.0, plate);
    }

    fn snowboard(&self, width: usize) -> Canvas {
        let tx = &*TEXTURES;
        let t = self.clock;
        let haze = hsv(0.56 + 0.08 * (t * 0.09).sin(), 0.3, 0.86);
        let z0 = self.way;
        let turn = ((bend(z0 + 9.0) - bend(z0)) / 9.0).atan();
        let eye = [bend(z0), slope(bend(z0), z0) + 2.4, z0];
        let eye = Body::new(eye, turn, 0.36, -turn * 0.4);
        let mut c = Canvas::new(width, eye, haze, 58.0);
        c.sky(hsv(0.62, 0.65, 0.62), haze);
        self.mountains(&mut c, haze);
        let first = (z0 / 2.6).floor() as i32 - 1;
        for i in first..first + 23 {
            let (za, zb) = (i as f32 * 2.6, (i + 1) as f32 * 2.6);
            for j in -6..6 {
                let corner = |j: i32, z: f32, uv| {
                    let x = bend(z) + j as f32 * 2.4;
                    Vertex {
                        at: [x, slope(x, z), z],
                        uv,
                    }
                };
                let vertices = [
                    corner(j, za, [0.0, 0.0]),
                    corner(j + 1, za, [1.0, 0.0]),
                    corner(j + 1, zb, [1.0, 1.0]),
                    corner(j, zb, [0.0, 1.0]),
                ];
                // Facets catch the light each their own way.
                let light = 0.88 + 0.14 * hash(i * 31 + j) - 0.005 * (j * j) as f32;
                let tint = [light * 0.92, light * 0.97, light * 1.04];
                let paint = Paint {
                    texture: &tx.snow,
                    tint,
                    glows: false,
                };
                c.quad(vertices, paint);
            }
            for (s, side) in [-1.0f32, 1.0].into_iter().enumerate() {
                let n = i * 2 + s as i32;
                if hash(n * 13) < 0.5 {
                    continue;
                }
                let x = bend(za) + side * (5.0 + 7.0 * hash(n * 7));
                self.tree(&mut c, [x, slope(x, za) - 0.1, za], n);
            }
        }
        self.rider(&mut c);
        // Flakes blown past the lens.
        for i in 0..70 {
            let (a, b) = (hash(i * 3 + 1), hash(i * 5 + 2));
            let fall = (b + t * (0.25 + 0.3 * a)).fract();
            let x = (a + 0.08 * (t + b * 9.0).sin() - t * 0.05).rem_euclid(1.0);
            let (x, y) = ((x * width as f32) as i32, (fall * LINES as f32) as i32);
            c.dot(x, y, [1.0; 3]);
            if i % 4 == 0 {
                c.dot(x + 1, y, [1.0; 3]);
            }
        }
        c
    }

    /// Peaks along the horizon, as high as each band is loud: the bass in
    /// the middle.
    fn mountains(&self, c: &mut Canvas, haze: V3) {
        let foot = LINES as f32 * 0.42;
        for x in 0..c.width {
            let along = (x as f32 / (c.width - 1) as f32 - 0.5).abs() * 2.0 * (BANDS - 1) as f32;
            let (band, part) = (along as usize, along.fract());
            let next = (band + 1).min(BANDS - 1);
            let loud = self.now[band] + (self.now[next] - self.now[band]) * part;
            let rugged = 3.0 * hash(x as i32 / 3) + 5.0 * (x as f32 * 0.09).sin().abs();
            let top = foot - rugged - LINES as f32 * (0.05 + 0.27 * loud);
            for y in top.max(0.0) as i32..foot as i32 + 30 {
                let deep = (y as f32 - top) / (foot - top).max(1.0);
                let rock = hsv(0.62 + 0.3 * loud - 0.12 * along / BANDS as f32, 0.45, 0.6);
                let cap = if deep < 0.3 { [0.97, 0.97, 1.0] } else { rock };
                c.dot(
                    x as i32,
                    y,
                    mix(cap, haze, deep.clamp(0.0, 1.0) * 0.8 + 0.1),
                );
            }
        }
    }

    fn tree(&self, c: &mut Canvas, at: V3, n: i32) {
        let tx = &*TEXTURES;
        let k = 0.8 + 0.7 * hash(n * 19);
        let sway = 0.05 * (self.clock * 1.5 + n as f32).sin();
        let tree = Body::new(at, hash(n) * 3.0, 0.0, sway);
        let paint = |tint| Paint {
            texture: &tx.concrete,
            tint,
            glows: false,
        };
        let trunk = paint([0.4, 0.27, 0.2]);
        c.block(
            &tree,
            [0.0, 0.4 * k, 0.0],
            [0.13 * k, 0.4 * k, 0.13 * k],
            1.0,
            1.0,
            trunk,
        );
        for (y, wide, green) in [(1.2, 1.0, 0.42), (2.1, 0.72, 0.5), (2.9, 0.45, 0.58)] {
            let needles = paint([0.12, green, 0.34]);
            let half = [wide * k, 0.6 * k, wide * k];
            c.block(&tree, [0.0, y * k, 0.0], half, 0.12, 1.0, needles);
        }
    }

    fn rider(&self, c: &mut Canvas) {
        let tx = &*TEXTURES;
        let t = self.clock;
        let z = self.way + 5.4;
        let carve = (t * 1.25).cos();
        let x = bend(z) + 2.3 * (t * 1.25).sin();
        // A beat: up, once round, down.
        let air = (self.jump / 0.95).min(1.0);
        let high = 1.5 * 4.0 * air * (1.0 - air);
        let spin = std::f32::consts::TAU * air * air * (3.0 - 2.0 * air);
        let ground = slope(x, z);
        let paint = |tint| Paint {
            texture: &tx.plain,
            tint,
            glows: false,
        };
        let below = Body::new([x, ground + 0.05, z], 0.0, 0.29, 0.0);
        let shadow = paint([0.45, 0.52, 0.68]);
        c.block(&below, [0.0; 3], [0.35, 0.01, 0.7], 1.0, 1.0, shadow);
        let lean = if high > 0.05 { 0.15 } else { -0.38 * carve };
        let body = Body::new([x, ground + 0.12 + high, z], 0.5 * carve + spin, 0.29, lean);
        let board = paint(hsv(t * 0.06, 0.85, 1.0));
        c.block(
            &body,
            [0.0, 0.03, 0.0],
            [0.17, 0.035, 0.85],
            1.0,
            1.0,
            board,
        );
        let (dark, coat) = (paint([0.16, 0.16, 0.24]), paint([0.95, 0.42, 0.12]));
        let crouch = 0.1 * self.bass;
        for foot in [-0.3, 0.3] {
            c.block(
                &body,
                [0.0, 0.36 - crouch, foot],
                [0.11, 0.3, 0.12],
                0.9,
                1.0,
                dark,
            );
        }
        c.block(
            &body,
            [0.03, 0.95 - crouch, 0.0],
            [0.2, 0.33, 0.26],
            0.9,
            1.0,
            coat,
        );
        // Arms out for balance, up in the air.
        for side in [-1.0, 1.0] {
            let arm = Body {
                at: body.out([0.0, 1.12 - crouch, side * 0.28]),
                axes: Body::new(
                    [0.0; 3],
                    0.5 * carve + spin,
                    side * (0.35 - 0.8 * high),
                    lean,
                )
                .axes,
            };
            c.block(
                &arm,
                [0.0, 0.0, side * 0.27],
                [0.08, 0.08, 0.3],
                1.0,
                1.0,
                coat,
            );
        }
        let skin = paint([0.92, 0.72, 0.58]);
        c.block(
            &body,
            [0.02, 1.45 - crouch, 0.0],
            [0.13, 0.15, 0.13],
            1.0,
            1.0,
            skin,
        );
        let hat = paint([0.86, 0.1, 0.25]);
        c.block(
            &body,
            [0.02, 1.64 - crouch, 0.0],
            [0.15, 0.09, 0.15],
            0.7,
            1.0,
            hat,
        );
        // Snow thrown up by the edge.
        if high < 0.05 {
            for i in 0..16 {
                let age = (hash(i * 23) + t * 2.6).fract();
                let out = carve.signum() * -(0.2 + 0.9 * hash(i * 29)) * age;
                let up = 0.9 * age * (1.2 - age);
                let at = [x + out, ground + up, z - 0.5 - 1.1 * age * hash(i * 41)];
                let size = 0.05 * (1.2 - age);
                let puff = Body::new(at, 0.0, 0.0, 0.0);
                c.block(&puff, [0.0; 3], [size; 3], 1.0, 1.0, paint([1.0; 3]));
            }
        }
    }
}

/// Draws the stream `id` called `title`, sounding like `heard`, into `rect`.
pub(super) fn show(ui: &egui::Ui, rect: Rect, id: &str, title: &str, heard: &Bands) {
    let key = egui::Id::unique(("visualiser", id));
    let scene = ui.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Scene>>>(key).clone());
    let mut scene = scene.lock().unwrap_or_else(PoisonError::into_inner);
    let time = ui.input(|i| i.time);
    if scene.texture.is_none() || time - scene.last >= FRAME_S * 0.9 {
        scene.advance(time, heard);
        let wide = LINES as f32 * rect.width() / rect.height().max(1.0);
        let image = scene.draw((wide as usize).clamp(120, 480));
        match &mut scene.texture {
            Some(t) => t.set(image, egui::TextureOptions::NEAREST),
            None => {
                let new = ui
                    .ctx()
                    .load_texture("visualiser", image, egui::TextureOptions::NEAREST);
                scene.texture = Some(new);
            }
        }
    }
    let p = ui.painter_at(rect);
    if let Some(t) = &scene.texture {
        let all = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        p.image(t.id(), rect, all, Color32::WHITE);
    }
    if rect.height() > 130.0 {
        wavy_title(&p, rect, title, time as f32);
    }
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f64(FRAME_S));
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
    let base = rect.top() + rect.height() * 0.9;
    let glyphs = galley.rows.iter().flat_map(|r| &r.glyphs);
    for (i, g) in glyphs.enumerate() {
        let lift = (t * 3.0 + i as f32 * 0.55).sin() * rect.height() * 0.016;
        let at = Pos2::new(left + g.pos.x, base + lift);
        let shade = Vec2::splat(rect.height() / 150.0);
        let letter = |at, colour| p.text(at, Align2::LEFT_CENTER, g.chr, font.clone(), colour);
        letter(at + shade, Color32::BLACK);
        let [r, g, b] = hsv(i as f32 * 0.045 - t * 0.2, 0.6, 1.0).map(|c| (c * 255.0) as u8);
        letter(at, Color32::from_rgb(r, g, b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minutes of both scenes, loud and silent, at odd sizes: nothing
    /// panics, something is on the picture, and beats make jumps.
    #[test]
    fn both_scenes_draw_for_any_sound() {
        let mut s = Scene::default();
        let (mut time, mut jumps, mut snow, mut slowest) = (50.0, 0, 0, Duration::ZERO);
        let mut total = Duration::ZERO;
        for i in 0..160 {
            for k in 0..12 {
                time += 1.0 / 30.0;
                let beat = if k == 0 && i % 5 > 0 { 1.0 } else { 0.1 };
                let was = s.jump;
                s.advance(time, &[beat; BANDS]);
                jumps += usize::from(s.jump < was);
            }
            if i % 4 == 0 {
                let began = std::time::Instant::now();
                let image = s.draw([120, 320, 480][i / 4 % 3]);
                slowest = slowest.max(began.elapsed());
                total += began.elapsed();
                snow += usize::from(s.snowing());
                let into = s.clock % SCENE_S;
                if into > 1.0 && into < SCENE_S - 1.0 {
                    let first = image.pixels()[0];
                    assert!(image.pixels().iter().any(|p| *p != first), "empty at {i}");
                }
            }
        }
        println!("slowest picture {slowest:?}, {:?} each", total / 40);
        assert!(jumps > 10 && snow > 5 && snow < 35, "{jumps} {snow}");
        // Hours hidden are no hours of driving.
        let way = s.way;
        s.advance(time + 9_999.0, &[0.0; BANDS]);
        assert!(s.way - way < 5.0);
    }
}
