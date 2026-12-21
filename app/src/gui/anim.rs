//! Animated GIFs for the chat: frames and delays, shrunk so a long one
//! stays within a fixed amount of memory.

use std::io::Cursor;

use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;

/// Longest side of a frame kept for the chat (the enlarged view too).
const FRAME_SIDE: u32 = 640;
/// Most frames kept.
const MAX_FRAMES: usize = 300;
/// All frames together stay under this many pixels (about 64 MB).
const MAX_PIXELS: u64 = 16_000_000;
/// A delay of zero (or nearly) is played as this, as browsers do.
const MIN_DELAY_MS: u32 = 20;
const MAX_SOURCE_PIXELS: u64 = 32_000_000;

pub struct Frame {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Whether these bytes are a GIF.
pub fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF8")
}

/// Decodes a GIF into shrunken frames. A GIF too big to keep animated
/// keeps what fits (at least its first frame).
pub fn decode(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let (w, h) = image::ImageDecoder::dimensions(&decoder);
    if u64::from(w) * u64::from(h) > MAX_SOURCE_PIXELS {
        return Err("This GIF is too large to show.".into());
    }
    let scale = (FRAME_SIDE as f32 / w.max(h) as f32).min(1.0);
    let (fw, fh) = (
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
    );
    let mut frames = Vec::new();
    let mut pixels = 0u64;
    for frame in decoder.into_frames() {
        let frame = frame.map_err(|e| e.to_string())?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = (num / den.max(1)).max(MIN_DELAY_MS);
        let mut img = frame.into_buffer();
        if (fw, fh) != (w, h) {
            img = image::imageops::resize(&img, fw, fh, image::imageops::FilterType::Triangle);
        }
        pixels += u64::from(fw) * u64::from(fh);
        if !frames.is_empty() && (frames.len() >= MAX_FRAMES || pixels > MAX_PIXELS) {
            break;
        }
        frames.push(Frame {
            size: [fw as usize, fh as usize],
            rgba: img.into_raw(),
            delay_ms,
        });
    }
    if frames.is_empty() {
        return Err("This GIF has no pictures.".into());
    }
    Ok(frames)
}

/// The frame showing `t` seconds into the loop, and how long until the
/// next one.
pub fn frame_at(delays_ms: &[u32], t: f64) -> (usize, f64) {
    let total: u64 = delays_ms.iter().map(|d| u64::from(*d)).sum();
    if delays_ms.len() < 2 || total == 0 {
        return (0, f64::INFINITY);
    }
    let at = (t * 1000.0).rem_euclid(total as f64);
    let mut end = 0.0;
    for (i, d) in delays_ms.iter().enumerate() {
        end += f64::from(*d);
        if at < end {
            return (i, (end - at) / 1000.0);
        }
    }
    (0, 0.02)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;

    fn tiny_gif() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            for (i, ms) in [(0u8, 100u32), (200, 300)] {
                let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([i, 0, 0, 255]));
                let frame =
                    image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(ms, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn a_two_frame_gif_keeps_its_frames_and_delays() {
        let gif = tiny_gif();
        assert!(is_gif(&gif));
        let frames = decode(&gif).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].size, [2, 2]);
        assert_eq!(frames[0].delay_ms, 100);
        assert_eq!(frames[1].delay_ms, 300);
        assert_ne!(frames[0].rgba[0], frames[1].rgba[0]);
        assert!(decode(b"GIF89a nonsense").is_err());
    }

    #[test]
    fn the_clock_picks_the_frame() {
        let d = [100, 300];
        assert_eq!(frame_at(&d, 0.05).0, 0);
        assert_eq!(frame_at(&d, 0.2).0, 1);
        assert_eq!(frame_at(&d, 0.45).0, 0, "loops");
        assert_eq!(frame_at(&d[..1], 5.0).0, 0);
    }
}
