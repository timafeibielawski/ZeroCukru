//! What a stream of only sound shows instead of a picture: scenes from a game
//! of the first PlayStation, played from a worn tape, drawn by a small
//! renderer of its own. It has that console's habits on purpose: few pixels,
//! corners that snap to them, textures that swim, 15-bit colour with
//! dithering, and thick fog. The left of each scene follows the left channel
//! and the right the right one: the towers a car drives by, the mountains
//! someone snowboards below, the northern lights over a camp fire.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2, ecolor::Hsva};
use zc_voice::spectrum::{BANDS, Stereo};

use super::theme;

pub(super) type Bands = Stereo;
type V3 = [f32; 3];

/// Lines of the picture; it is as wide as its place asks.
const LINES: usize = 180;
/// Seconds of each scene before the other, and of the fade between.
const SCENE_S: f32 = 26.0;
const FADE_S: f32 = 0.7;
/// As many of the console's games had: still smooth, and no more work for
/// the PC than that takes.
const FRAME_S: f64 = 1.0 / 20.0;
const NEAR: f32 = 0.2;
/// Pixels to the side for something as far to the side as ahead.
const ZOOM: f32 = LINES as f32 * 0.9;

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
    /// How much it shines through the fog, 0 to 1.
    glows: f32,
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
        if shape.len() < 3 || shape.iter().all(|v| v.at[2] > self.fog_to) && paint.glows < 0.1 {
            return;
        }
        // x and y snapped to whole pixels: the console had no parts of one.
        let flat: Vec<[f32; 6]> = shape
            .iter()
            .map(|v| {
                let [x, y, z] = v.at;
                let fog = ((z - self.fog_from) / (self.fog_to - self.fog_from)).clamp(0.0, 1.0);
                [
                    (self.width as f32 / 2.0 + ZOOM * x / z).round(),
                    (LINES as f32 / 2.0 - ZOOM * y / z).round(),
                    1.0 / z,
                    v.uv[0],
                    v.uv[1],
                    fog * (1.0 - 0.6 * paint.glows),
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
            let (from, to) = (from as usize, to.max(0.0) as usize);
            if from >= to {
                continue;
            }
            // Depth, texture and fog change evenly too.
            let along = |w: [f32; 3]| -> [f32; 4] {
                std::array::from_fn(|i| a[i + 2] * w[0] + b[i + 2] * w[1] + c[i + 2] * w[2])
            };
            let ([z0, u0, v0, f0], [dz, du, dv, df]) = (along(start), along(steps));
            let line = y * self.width;
            let depths = &mut self.depth[line + from..line + to];
            let colours = &mut self.colour[line + from..line + to];
            for (i, (depth, colour)) in depths.iter_mut().zip(colours).enumerate() {
                let x = (from + i) as f32;
                let near = z0 + dz * x;
                if near <= *depth {
                    continue;
                }
                *depth = near;
                let texel = paint.texture.at(u0 + du * x, v0 + dv * x);
                let lit = std::array::from_fn(|i| texel[i] * paint.tint[i]);
                *colour = mix(lit, self.fog, f0 + df * x);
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
            let light = light + (1.0 - light) * paint.glows;
            let tint = scale(paint.tint, light);
            self.quad(vertices, Paint { tint, ..paint });
        }
    }

    /// The picture in 15-bit colour, dithered, as a worn tape gives it back:
    /// lines pulled sideways, colours beside their shapes, bright dropouts.
    /// `light` is 0 (black) to 1.
    fn finish(&self, light: f32, time: f32) -> egui::ColorImage {
        const BAYER: [[f32; 4]; 4] = [
            [0.0, 8.0, 2.0, 10.0],
            [12.0, 4.0, 14.0, 6.0],
            [3.0, 11.0, 1.0, 9.0],
            [15.0, 7.0, 13.0, 5.0],
        ];
        let last = self.width as i32 - 1;
        let tick = (time * 12.0) as i32;
        let gain = light * 31.0;
        // Where the tape is badly tracked: a band that rolls down.
        let band = ((time * 0.06).fract() * 1.5 - 0.2) * LINES as f32;
        let mut pixels = Vec::with_capacity(self.colour.len());
        let mut row: Vec<V3> = Vec::with_capacity(self.width + 2);
        for (y, line) in self.colour.chunks(self.width).enumerate() {
            let noise = hash(y as i32 * 131 + tick * 977);
            let off = (1.0 - (y as f32 - band).abs() / 8.0).max(0.0);
            let foot = (y as f32 - (LINES as f32 - 5.0)).max(0.0);
            let sway = 0.7 * (y as f32 * 0.07 + time * 1.7).sin();
            let shift = (sway + off * (2.0 + 7.0 * noise) + foot * (1.5 + noise)).round() as i32;
            let haze = 0.05 * off;
            let streak = hash(y as i32 * 37 + tick * 613);
            let streak = if streak < 0.008 + 0.25 * off {
                let from = (noise * self.width as f32) as i32;
                from..from + 8 + (streak * 900.0) as i32 % 40
            } else {
                0..0
            };
            // This line as it is played: pulled aside, with one pixel more
            // at each end. Then plain sums only, many at a time.
            row.clear();
            row.extend((-1..=last + 1).map(|x| line[(x + shift).clamp(0, last) as usize]));
            for x in streak {
                if let Some(c) = row.get_mut(x as usize + 1) {
                    *c = mix(*c, [0.9; 3], 0.45);
                }
            }
            let dither = BAYER[y % 4].map(|d| d / 16.0 + haze * gain);
            let step = |c: f32, x: usize| {
                let v = (c * gain + dither[x % 4]).clamp(0.0, 31.0);
                // Adding 2^23 leaves the whole part in the lowest bits.
                let five = (v - 0.5 + 8_388_608.0).to_bits() as u8 & 31;
                five << 3 | five >> 2
            };
            pixels.extend(row.windows(3).enumerate().map(|(x, w)| {
                Color32::from_rgb(
                    step((w[0][0] + w[1][0]) / 2.0, x),
                    step(w[1][1], x),
                    step((w[1][2] + w[2][2]) / 2.0, x),
                )
            }));
        }
        egui::ColorImage::new([self.width, LINES], pixels)
    }
}

// ---- the scenes -----------------------------------------------------------

#[derive(Default)]
struct Scene {
    /// What the scenes follow: 0 to 1 for each band of each channel, eased
    /// twice so that nothing jumps.
    now: Bands,
    eased: Bands,
    /// How loud each band has been lately.
    lately: Bands,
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
        // How much of the way to go now, to be nearly there after `s`.
        let ease = |s: f32| 1.0 - (-dt / s).exp();
        for side in 0..2 {
            // What stands out from the last seconds counts most, and loud
            // sounds are pressed together: quiet songs move things too, and
            // loud ones still have a beat.
            let wanted: [f32; BANDS] = std::array::from_fn(|i| {
                let h = heard[side][i];
                let lately = &mut self.lately[side][i];
                *lately += (h - *lately) * ease(1.6);
                let over = (h - 0.7 * *lately).max(0.0);
                1.0 - (-(0.9 * h * h + 2.6 * over)).exp()
            });
            for i in 0..BANDS {
                let (below, above) = (i.saturating_sub(1), (i + 1).min(BANDS - 1));
                let to = (wanted[below] + 2.0 * wanted[i] + wanted[above]) / 4.0;
                let eased = &mut self.eased[side][i];
                *eased += (to - *eased) * ease(if to > *eased { 0.09 } else { 0.36 });
                let now = &mut self.now[side][i];
                *now += (*eased - *now) * ease(0.08);
            }
        }
        self.bass = (self.part(0, 0..5) + self.part(1, 0..5)) / 2.0;
        let raw = heard.iter().flat_map(|h| &h[..5]).sum::<f32>() / 10.0;
        self.usual += (raw - self.usual) * ease(0.7);
        self.jump += dt;
        if self.jump > 1.6 && raw > self.usual * 1.25 + 0.06 {
            self.jump = 0.0;
        }
        self.clock += dt;
        self.way += dt * (13.0 + 9.0 * self.bass);
    }

    /// The mean of some bands of one channel.
    fn part(&self, side: usize, bands: std::ops::Range<usize>) -> f32 {
        let n = bands.len() as f32;
        self.now[side][bands].iter().sum::<f32>() / n
    }

    /// How loud it is at `x`, -1 (left) to 1 (right): bass in the middle,
    /// treble at the edges, each half its own channel.
    fn across(&self, x: f32) -> f32 {
        let along = x.abs().min(1.0) * (BANDS - 1) as f32;
        let (band, part) = (along as usize, along.fract());
        let next = (band + 1).min(BANDS - 1);
        let of = |side: usize| {
            let n = &self.now[side];
            n[band] + (n[next] - n[band]) * part
        };
        let right = (0.5 + x * 5.0).clamp(0.0, 1.0);
        of(0) * (1.0 - right) + of(1) * right
    }

    fn scene(&self) -> usize {
        // ZC_SHOT_SCENE: 0, 1 or 2.
        #[cfg(test)]
        if let Ok(n) = std::env::var("ZC_SHOT_SCENE") {
            return n.parse().unwrap();
        }
        (self.clock / SCENE_S) as usize % 3
    }

    fn draw(&self, width: usize) -> egui::ColorImage {
        let canvas = match self.scene() {
            0 => self.drive(width),
            1 => self.snowboard(width),
            _ => self.camp(width),
        };
        let into = self.clock % SCENE_S;
        let light = (into.min(SCENE_S - into) / FADE_S).min(1.0);
        #[cfg(test)]
        let light = if std::env::var("ZC_SHOT_SCENE").is_ok() {
            1.0
        } else {
            light
        };
        canvas.finish(light, self.clock)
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
        self.stars(&mut c, 50, turn);
        // Nearest first: what it hides is never painted.
        self.car(&mut c);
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
                let glows = 0.0;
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
            for (s, side) in [-1.0, 1.0].into_iter().enumerate() {
                // Neon kerbs: the middle of the music.
                let neon = 0.25 + 0.9 * self.part(s, 7..15);
                let hue = 0.85 + 0.35 * s as f32 + t * 0.02;
                strip(
                    side * 3.6,
                    side * 3.85,
                    0.13,
                    &tx.plain,
                    hsv(hue, 0.7, neon),
                    1.0,
                );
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
                let loud = self.now[s][(n * 7).rem_euclid(BANDS as i32) as usize];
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
                    glows: loud,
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
                    glows: 0.0,
                };
                for x in [-4.6, 4.6] {
                    c.block(&body, [x, 2.6, 0.0], [0.6, 2.8, 0.9], 1.0, 1.0, paint);
                }
                c.block(&body, [0.0, 5.9, 0.0], [5.4, 0.6, 1.0], 1.0, 3.0, paint);
            }
        }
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
            glows: 0.0,
        };
        let shine = |tint| Paint {
            texture: &tx.plain,
            tint,
            glows: 1.0,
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
                    glows: 0.0,
                };
                c.quad(vertices, paint);
            }
            for (s, side) in [-1.0f32, 1.0].into_iter().enumerate() {
                let n = i * 2 + s as i32;
                if hash(n * 13) < 0.5 {
                    continue;
                }
                let x = bend(za) + side * (5.0 + 7.0 * hash(n * 7));
                self.tree(&mut c, [x, slope(x, za) - 0.1, za], n, [1.0; 3]);
            }
        }
        self.rider(&mut c);
        // Flakes blown past the lens.
        let treble = (self.part(0, 14..BANDS) + self.part(1, 14..BANDS)) / 2.0;
        for i in 0..30 + (110.0 * treble) as i32 {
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

    /// Peaks along the horizon, as high as each band is loud.
    fn mountains(&self, c: &mut Canvas, haze: V3) {
        let foot = LINES as f32 * 0.42;
        for x in 0..c.width {
            let across = (x as f32 / (c.width - 1) as f32 - 0.5) * 2.0;
            let loud = self.across(across);
            let rugged = 3.0 * hash(x as i32 / 3) + 5.0 * (x as f32 * 0.09).sin().abs();
            let top = foot - rugged - LINES as f32 * (0.05 + 0.27 * loud);
            for y in top.max(0.0) as i32..foot as i32 + 30 {
                let deep = (y as f32 - top) / (foot - top).max(1.0);
                let rock = hsv(0.62 + 0.3 * loud - 0.12 * across.abs(), 0.45, 0.6);
                let cap = if deep < 0.3 { [0.97, 0.97, 1.0] } else { rock };
                c.dot(
                    x as i32,
                    y,
                    mix(cap, haze, deep.clamp(0.0, 1.0) * 0.8 + 0.1),
                );
            }
        }
    }

    fn tree(&self, c: &mut Canvas, at: V3, n: i32, light: V3) {
        let tx = &*TEXTURES;
        let k = 0.8 + 0.7 * hash(n * 19);
        let sway = 0.05 * (self.clock * 1.5 + n as f32).sin();
        let tree = Body::new(at, hash(n) * 3.0, 0.0, sway);
        let paint = |tint: V3| Paint {
            texture: &tx.concrete,
            tint: std::array::from_fn(|i| tint[i] * light[i]),
            glows: 0.0,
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
            glows: 0.0,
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

    /// Stars that twinkle with the treble, `turn` to the side.
    fn stars(&self, c: &mut Canvas, many: i32, turn: f32) {
        let wide = c.width as f32;
        for i in 0..many {
            let x = (hash(i * 17 + 5) * wide - turn * ZOOM).rem_euclid(wide);
            let y = hash(i * 23 + 1).powi(2) * LINES as f32 * 0.36;
            let side = usize::from(x > wide / 2.0);
            let own = (self.clock * (0.6 + hash(i)) + i as f32).sin();
            let light = 0.35 + 0.2 * own + 0.7 * self.now[side][14 + i as usize % 10];
            let at = (y as usize * c.width + x as usize).min(c.colour.len() - 1);
            let sky = c.colour[at];
            c.colour[at] = mix(sky, [0.95, 0.95, 1.0], light.clamp(0.0, 1.0));
        }
    }

    /// Someone plays guitar at a camp fire by a lake, under northern lights.
    fn camp(&self, width: usize) -> Canvas {
        let tx = &*TEXTURES;
        let t = self.clock;
        let night = [0.03, 0.05, 0.13];
        let yaw = 0.05 * (t * 0.13).sin();
        let eye = [0.3 * (t * 0.17).sin(), 1.55, 0.0];
        let mut c = Canvas::new(width, Body::new(eye, yaw, 0.07, 0.0), night, 70.0);
        let horizon = (LINES as f32 / 2.0 - ZOOM * 0.07) as usize;
        self.night_sky(&mut c, horizon, yaw);
        self.lake(&mut c, horizon);

        let fire = [0.3, 0.0, 4.4];
        let flicker = 0.75 + 0.1 * (t * 7.3).sin() + 0.08 * (t * 11.9).sin() + 0.6 * self.bass;
        // Moonlight, and the fire's by how near it is.
        let light = |p: V3| -> V3 {
            let far: f32 = (0..3).map(|i| (p[i] - fire[i]).powi(2)).sum();
            let warm = 1.5 * flicker / (1.0 + 0.45 * far);
            [0.2 + warm, 0.24 + 0.6 * warm, 0.38 + 0.28 * warm]
        };
        let shore = |x: f32| 6.6 + 0.5 * (x * 1.3).sin() + 0.25 * (x * 2.9).sin();
        for i in -13..13 {
            for j in 0..9 {
                let corner = |i: i32, j: i32| {
                    let x = i as f32 * 0.7;
                    let z = 0.5 + (shore(x) - 0.5) * j as f32 / 9.0;
                    let y = if j == 9 {
                        -0.1
                    } else {
                        0.07 * hash(i * 9 + j * 31)
                    };
                    Vertex {
                        at: [x, y, z],
                        uv: [i as f32 * 0.5, j as f32 * 0.5],
                    }
                };
                let quad = [
                    corner(i, j),
                    corner(i + 1, j),
                    corner(i + 1, j + 1),
                    corner(i, j + 1),
                ];
                let lit = light(mix(quad[0].at, quad[2].at, 0.5));
                let grass = 0.9 + 0.14 * hash(i * 13 + j * 7);
                let tint = [
                    0.38 * grass * lit[0],
                    0.5 * grass * lit[1],
                    0.3 * grass * lit[2],
                ];
                c.quad(
                    quad,
                    Paint {
                        texture: &tx.snow,
                        tint,
                        glows: 0.0,
                    },
                );
            }
        }
        for (n, x, z) in [
            (3, -6.6, 8.4),
            (8, -5.0, 8.9),
            (4, 5.6, 8.6),
            (12, 7.2, 8.0),
            (7, -8.2, 8.0),
        ] {
            let at = [x, -0.25, z];
            self.tree(&mut c, at, n, scale(light(at), 1.2));
        }
        let paint = |texture, tint: V3, at: V3| {
            let lit = light(at);
            Paint {
                texture,
                tint: std::array::from_fn(|i| tint[i] * lit[i]),
                glows: 0.0,
            }
        };
        self.tent(&mut c, &paint);
        self.guitarist(&mut c, fire, &paint);
        self.fire(&mut c, fire, flicker);
        // Fireflies, more of them with the treble.
        for i in 0..14 {
            let side = i as usize % 2;
            let glow = self.part(side, 15..BANDS) * 1.6 + 0.35 * (t * 1.3 + i as f32 * 2.0).sin();
            if glow > 0.25 {
                let half = if side == 0 { 0.0 } else { 0.5 };
                let x = half + 0.5 * hash(i * 7) + 0.03 * (t * 0.5 + i as f32).sin();
                let y = 0.55 + 0.35 * hash(i * 11) + 0.03 * (t * 0.7 + i as f32 * 1.7).cos();
                let (x, y) = ((x * width as f32) as i32, (y * LINES as f32) as i32);
                c.dot(x, y, scale([0.8, 1.0, 0.4], (0.4 + glow).min(1.0)));
            }
        }
        c
    }

    /// Stars, a moon, and northern lights that stand as high as each band.
    fn night_sky(&self, c: &mut Canvas, horizon: usize, yaw: f32) {
        let t = self.clock;
        c.sky([0.015, 0.02, 0.08], [0.07, 0.11, 0.22]);
        self.stars(c, 110, yaw);
        let wide = c.width as f32;
        let (mx, my) = (wide * 0.8 - yaw * ZOOM, LINES as f32 * 0.13);
        for y in 0..horizon {
            for x in (mx - 9.0) as i32..(mx + 9.0) as i32 {
                let (dx, dy) = (x as f32 - mx, y as f32 - my);
                // A crescent: a disc less another beside it.
                if dx * dx + dy * dy < 49.0 && (dx + 3.5).powi(2) + (dy + 1.5).powi(2) > 42.0 {
                    c.dot(x, y as i32, [0.95, 0.93, 0.8]);
                }
            }
        }
        // Now and then a star falls.
        let (which, into) = ((t / 11.0) as i32, t % 11.0);
        if into < 0.6 {
            for k in 0..9 {
                let s = into * 130.0 - k as f32 * 2.0;
                let x = hash(which * 3) * wide * 0.7 + s;
                c.dot(
                    x as i32,
                    (6.0 + s * 0.35) as i32,
                    scale([0.9, 0.95, 1.0], 1.0 - k as f32 / 9.0),
                );
            }
        }
        let high = horizon as f32;
        let green = hsv(0.40 + 0.04 * (t * 0.07).sin(), 0.75, 0.9);
        let violet = hsv(0.80 + 0.05 * (t * 0.05).cos(), 0.6, 0.7);
        for x in 0..c.width {
            let off = (x as f32 + yaw * ZOOM) / wide * 2.0 - 1.0;
            let loud = self.across(off);
            let foot = high
                * (0.74
                    + 0.08 * (off * 4.0 + t * 0.13).sin()
                    + 0.05 * (off * 9.0 - t * 0.21).sin());
            let tall = high * (0.10 + 0.42 * loud);
            let ray = 0.7 + 0.3 * (off * 48.0 + 3.0 * (off * 7.0 + t * 0.4).sin() + t * 0.5).sin();
            let bright = ray * (0.16 + 0.95 * loud);
            for y in 0..(foot as usize + 4).min(horizon) {
                let up = (foot - y as f32) / tall;
                // Sharp below, fading out above.
                let glow = if up < 0.0 {
                    bright * (1.0 + up * tall / 4.0).max(0.0)
                } else if up < 3.0 {
                    bright * (1.0 - up / 3.0).powi(3)
                } else {
                    continue;
                };
                let tone = mix(green, violet, (up * 0.6).clamp(0.0, 1.0));
                let p = &mut c.colour[y * c.width + x];
                *p = std::array::from_fn(|i| p[i] + tone[i] * glow);
            }
            // Hills on the far side.
            let hill = 3.0 + 7.0 * (off * 3.1 + 0.6).sin().abs() + 4.0 * (off * 7.3).sin().abs();
            for y in horizon - hill as usize..horizon {
                c.colour[y * c.width + x] = [0.02, 0.035, 0.07];
            }
        }
    }

    /// The sky upside down, broken by ripples.
    fn lake(&self, c: &mut Canvas, horizon: usize) {
        let t = self.clock;
        let ripple = [0, 1].map(|s| 0.5 + 2.2 * self.part(s, 5..14));
        for y in horizon..(horizon + 52).min(LINES) {
            let deep = (y - horizon) as f32;
            let from = horizon - 1 - ((deep * 1.5) as usize).min(horizon - 1);
            let wave = (y as f32 * 1.4 - t * 2.4).sin() + 0.6 * (y as f32 * 0.6 + t * 1.3).sin();
            for x in 0..c.width {
                let right = x as f32 / c.width as f32;
                let strong = ripple[0] + (ripple[1] - ripple[0]) * right;
                let shift = wave * strong * (0.5 + deep * 0.06);
                let at = (x as f32 + shift).clamp(0.0, c.width as f32 - 1.0) as usize;
                let sky = c.colour[from * c.width + at];
                c.colour[y * c.width + x] = mix(sky, [0.02, 0.05, 0.12], 0.42);
            }
        }
    }

    fn tent(&self, c: &mut Canvas, paint: &dyn Fn(&'static Texture, V3, V3) -> Paint<'static>) {
        let tx = &*TEXTURES;
        let tent = Body::new([-2.5, 0.0, 5.0], 0.4, 0.0, 0.0);
        let point = |x: f32, y: f32, z: f32, uv| Vertex {
            at: tent.out([x, y, z]),
            uv,
        };
        for side in [-1.0, 1.0] {
            let slope = [
                point(0.0, 1.35, -0.9, [0.0, 0.0]),
                point(0.0, 1.35, 1.1, [2.0, 0.0]),
                point(side, 0.0, 1.1, [2.0, 1.0]),
                point(side, 0.0, -0.9, [0.0, 1.0]),
            ];
            let near = tent.out([side * 0.5, 0.7, 0.0]);
            c.quad(slope, paint(&tx.plain, [0.85, 0.42, 0.16], near));
        }
        // The front, and a lamp inside behind the opening.
        for (wide, tall, z, shine) in [(0.98, 1.32, -0.82, 0.0), (0.42, 0.95, -0.86, 1.0)] {
            let front = [
                point(0.0, tall, z, [0.0, 0.0]),
                point(wide, 0.0, z, [1.0, 1.0]),
                point(-wide, 0.0, z, [0.0, 1.0]),
                point(0.0, tall, z, [0.0, 0.0]),
            ];
            let paint = if shine > 0.0 {
                Paint {
                    texture: &tx.plain,
                    tint: [0.9, 0.62, 0.25],
                    glows: 1.0,
                }
            } else {
                paint(&tx.plain, [0.7, 0.33, 0.14], front[1].at)
            };
            c.quad(front, paint);
        }
    }

    fn guitarist(
        &self,
        c: &mut Canvas,
        fire: V3,
        paint: &dyn Fn(&'static Texture, V3, V3) -> Paint<'static>,
    ) {
        let tx = &*TEXTURES;
        let at = [1.95, 0.0, 4.75];
        let to_fire = (fire[0] - at[0]).atan2(fire[2] - at[2]);
        // Nods along, slowly.
        let nod = 0.05 * (self.clock * 2.0).sin() + 0.12 * self.bass;
        let seat = Body::new(at, to_fire + 0.45, 0.0, 0.0);
        let body = Body::new(at, to_fire + 0.45, 0.4 * nod, 0.0);
        let mut put = |body: &Body, p: V3, half: V3, taper: f32, texture, tint: V3| {
            c.block(body, p, half, taper, 1.0, paint(texture, tint, body.out(p)));
        };
        put(
            &seat,
            [0.0, 0.16, -0.1],
            [0.75, 0.16, 0.18],
            1.0,
            &tx.concrete,
            [0.5, 0.32, 0.2],
        );
        let (jeans, coat) = ([0.25, 0.32, 0.6], [0.35, 0.62, 0.5]);
        for x in [-0.14, 0.14] {
            put(
                &seat,
                [x, 0.42, 0.18],
                [0.1, 0.1, 0.3],
                1.0,
                &tx.plain,
                jeans,
            );
            put(
                &seat,
                [x, 0.2, 0.44],
                [0.09, 0.22, 0.09],
                1.0,
                &tx.plain,
                jeans,
            );
        }
        put(
            &body,
            [0.0, 0.75, -0.08],
            [0.25, 0.32, 0.17],
            0.88,
            &tx.plain,
            coat,
        );
        put(
            &body,
            [0.0, 1.22, -0.05 + nod * 0.4],
            [0.14, 0.15, 0.14],
            1.0,
            &tx.plain,
            [0.95, 0.75, 0.6],
        );
        put(
            &body,
            [0.0, 1.4, -0.05 + nod * 0.4],
            [0.17, 0.07, 0.17],
            0.7,
            &tx.plain,
            [0.8, 0.2, 0.25],
        );
        let wood = [0.85, 0.5, 0.2];
        put(
            &body,
            [-0.08, 0.66, 0.2],
            [0.22, 0.17, 0.06],
            1.0,
            &tx.plain,
            wood,
        );
        put(
            &body,
            [0.38, 0.74, 0.2],
            [0.28, 0.03, 0.03],
            1.0,
            &tx.plain,
            scale(wood, 0.6),
        );
        // The hand on the strings moves with the melody.
        let strum = 0.12 * (self.clock * 9.0).sin() * self.part(1, 6..14).min(0.8);
        put(
            &body,
            [-0.2, 0.72 + strum, 0.28],
            [0.17, 0.06, 0.06],
            1.0,
            &tx.plain,
            coat,
        );
        put(
            &body,
            [0.36, 0.8, 0.12],
            [0.07, 0.07, 0.2],
            1.0,
            &tx.plain,
            coat,
        );
    }

    fn fire(&self, c: &mut Canvas, at: V3, flicker: f32) {
        let tx = &*TEXTURES;
        let t = self.clock;
        for (yaw, tone) in [(0.5, 0.35), (2.1, 0.28), (1.3, 0.3)] {
            let log = Body::new(at, yaw, 0.0, 0.0);
            let bark = Paint {
                texture: &tx.concrete,
                tint: [tone * 1.6, tone * 0.8, tone * 0.45],
                glows: 0.0,
            };
            c.block(&log, [0.0, 0.08, 0.0], [0.5, 0.07, 0.08], 1.0, 1.0, bark);
        }
        let shine = |tint| Paint {
            texture: &tx.plain,
            tint,
            glows: 1.0,
        };
        let flames = [
            (0.0, 0.26, 1.0, [1.0, 0.35, 0.08]),
            (-0.17, 0.16, 0.65, [1.0, 0.5, 0.1]),
            (0.18, 0.15, 0.7, [1.0, 0.45, 0.1]),
            (0.0, 0.14, 0.62, [1.0, 0.9, 0.45]),
        ];
        for (i, (x, wide, tall, tint)) in flames.into_iter().enumerate() {
            let i = i as f32;
            let lick = 1.0 + 0.16 * (t * (6.0 + i) + i * 2.1).sin();
            let half = 0.42 * tall * lick * flicker;
            let lean = 0.12 * (t * 3.1 + i * 1.9).sin();
            // The yellow heart in front of the rest.
            let z = at[2] - if i == 3.0 { 0.16 } else { 0.0 };
            let flame = Body::new([at[0] + x, 0.1, z], 0.6 + i, 0.0, lean);
            c.block(
                &flame,
                [0.0, half, 0.0],
                [wide, half, wide],
                0.08,
                1.0,
                shine(tint),
            );
        }
        let mids = (self.part(0, 5..14) + self.part(1, 5..14)) / 2.0;
        for i in 0..4 + (12.0 * mids) as i32 {
            let age = (hash(i * 23) + t * (0.35 + 0.2 * hash(i * 5))).fract();
            let drift = 0.35 * (age * 5.0 + i as f32).sin() * age;
            let p = [at[0] + drift, 0.5 + 2.3 * age, at[2] + 0.2 * hash(i)];
            let size = 0.028 * (1.1 - age);
            let ember = shine(scale([1.0, 0.6, 0.2], 1.0 - 0.6 * age));
            c.block(
                &Body::new(p, 0.0, 0.0, 0.0),
                [0.0; 3],
                [size; 3],
                1.0,
                1.0,
                ember,
            );
        }
    }
}

/// Draws the stream `id` called `title`, sounding like `heard`, into `rect`.
/// `heard` is asked only when a new picture is due.
pub(super) fn show(
    ui: &egui::Ui,
    rect: Rect,
    id: &str,
    title: &str,
    heard: impl FnOnce() -> Bands,
) {
    if ui.input(|i| i.viewport().minimized == Some(true)) {
        return;
    }
    let key = egui::Id::unique(("visualiser", id));
    let scene = ui.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Scene>>>(key).clone());
    let mut scene = scene.lock().unwrap_or_else(PoisonError::into_inner);
    let time = ui.input(|i| i.time);
    if scene.texture.is_none() || time - scene.last >= FRAME_S * 0.9 {
        scene.advance(time, &heard());
        let wide = LINES as f32 * rect.width() / rect.height().max(1.0);
        let image = scene.draw((wide as usize).clamp(120, 320));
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
        scanlines(&p, rect);
    }
    if rect.height() > 130.0 {
        wavy_title(&p, rect, title, time as f32);
    }
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f64(FRAME_S));
}

/// A tube's dark lines, as one shape.
fn scanlines(p: &egui::Painter, rect: Rect) {
    let mut lines = egui::Mesh::default();
    let mut y = rect.top();
    while y < rect.bottom() {
        let line = Rect::from_min_size(Pos2::new(rect.left(), y), Vec2::new(rect.width(), 1.0));
        lines.add_colored_rect(line, Color32::from_black_alpha(46));
        y += 3.0;
    }
    p.add(lines);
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

    /// Minutes of every scene, loud and silent, at odd sizes: nothing
    /// panics, something is on the picture, and beats make jumps.
    #[test]
    fn every_scene_draws_for_any_sound() {
        let mut s = Scene::default();
        let (mut time, mut jumps) = (50.0, 0);
        let mut cost = [(0, Duration::ZERO, Duration::ZERO); 3];
        for i in 0..200 {
            for k in 0..12 {
                time += 1.0 / 25.0;
                let beat = if k == 0 && i % 5 > 0 { 1.0 } else { 0.1 };
                let was = s.jump;
                s.advance(time, &[[beat; BANDS]; 2]);
                jumps += usize::from(s.jump < was);
            }
            if i % 2 == 0 {
                let began = std::time::Instant::now();
                let image = s.draw([120, 320, 200][i / 2 % 3]);
                let took = began.elapsed();
                let (n, all, most) = &mut cost[s.scene()];
                if i / 2 % 3 == 1 {
                    *n += 1;
                    *all += took;
                    *most = took.max(*most);
                }
                let into = s.clock % SCENE_S;
                if into > 1.0 && into < SCENE_S - 1.0 {
                    let pixels = image.pixels();
                    let many = pixels.iter().collect::<std::collections::HashSet<_>>();
                    assert!(many.len() > 40, "empty at {i}");
                }
            }
        }
        for (n, all, most) in cost {
            assert!(n > 5, "a scene was never shown");
            println!("{:?} a picture, at most {most:?}", all / n);
        }
        assert!(jumps > 10, "{jumps}");
        // Hours hidden are no hours of driving.
        let way = s.way;
        s.advance(time + 9_999.0, &Bands::default());
        assert!(s.way - way < 5.0);
    }

    /// Follows each channel by itself, rises without a jolt, and tells a
    /// quiet song's beat as well as a loud one's.
    #[test]
    fn it_follows_smoothly_and_by_channel() {
        let run = |loud: f32| {
            let mut s = Scene::default();
            let (mut most, mut step, mut time) = (0.0f32, 0.0f32, 10.0);
            for i in 0..250 {
                time += 0.04;
                let was = s.now[0][3];
                let beat = if i % 12 < 3 { loud } else { loud * 0.5 };
                s.advance(time, &[[beat; BANDS], [0.0; BANDS]]);
                // The first picture comes after a long gap.
                if i > 0 {
                    step = step.max((s.now[0][3] - was).abs());
                }
                if i > 100 {
                    most = most.max(s.now[0][3]);
                }
            }
            assert_eq!(s.now[1], [0.0; BANDS], "the right is silent");
            assert!(s.across(-0.5) > 0.05 && s.across(0.5) == 0.0);
            (most, step)
        };
        let ((loud, a), (quiet, b)) = (run(0.9), run(0.3));
        assert!(a < 0.3 && b < 0.3, "jolts: {a} {b}");
        assert!(loud < 1.0 && quiet > loud * 0.33, "{loud} {quiet}");
    }
}
