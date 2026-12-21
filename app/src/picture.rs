//! Profile pictures: whatever the user picks (or a peer sends) becomes a
//! small square the same way everywhere, so a picture is cheap to keep and
//! to send, and nothing odd gets past the decoder.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, imageops};

use crate::AppResult;

/// Side of the stored square, in pixels.
pub const SIDE: u32 = 128;
/// A stored picture stays below this many bytes.
pub const MAX_BYTES: usize = 24 * 1024;
/// A picture sent to us may be this big before we even try to decode it.
const MAX_INCOMING: usize = 64 * 1024;
/// Largest source we are willing to decode, in pixels a side (incoming).
const MAX_INCOMING_SIDE: u32 = 1024;
/// Largest picture a user may pick from disk, in bytes.
pub const MAX_FILE: usize = 32 * 1024 * 1024;

/// Cuts the middle square out, scales it to [`SIDE`] and encodes it small:
/// PNG when that fits, else JPEG.
fn shrink(img: DynamicImage) -> AppResult<Vec<u8>> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("that picture is empty".into());
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let small = imageops::resize(&cropped, SIDE, SIDE, imageops::FilterType::CatmullRom);
    let rgba = DynamicImage::ImageRgba8(small);
    let mut png = Vec::new();
    rgba.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
    if png.len() <= MAX_BYTES {
        return Ok(png);
    }
    let rgb = rgba.to_rgb8();
    for quality in [88, 75, 60, 40] {
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, quality).encode_image(&rgb)?;
        if jpg.len() <= MAX_BYTES {
            return Ok(jpg);
        }
    }
    Err("couldn't make that picture small enough".into())
}

/// A picture the user chose, from the file's bytes.
pub fn from_file(bytes: &[u8]) -> AppResult<Vec<u8>> {
    if bytes.len() > MAX_FILE {
        return Err("that picture is too large".into());
    }
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let (w, h) = reader.into_dimensions()?;
    if u64::from(w) * u64::from(h) > 64_000_000 {
        return Err("that picture is too large".into());
    }
    shrink(
        image::load_from_memory(bytes).map_err(|_| "I can use BMP, JPEG, PNG and TIFF pictures")?,
    )
}

/// A picture from another member: checked, then made again by us, so what
/// we keep and show is always our own small square.
pub fn from_peer(bytes: &[u8]) -> AppResult<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > MAX_INCOMING {
        return Err("picture size".into());
    }
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let (w, h) = reader.into_dimensions()?;
    if w == 0 || h == 0 || w > MAX_INCOMING_SIDE || h > MAX_INCOMING_SIDE {
        return Err("picture dimensions".into());
    }
    shrink(image::load_from_memory(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([
                (x * 7 % 256) as u8,
                (y * 13 % 256) as u8,
                ((x ^ y) % 256) as u8,
                255,
            ])
        });
        let mut out = vec![];
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn any_shape_becomes_a_small_square() {
        for (w, h) in [(300, 200), (200, 300), (64, 64), (900, 900)] {
            let out = from_file(&png(w, h)).unwrap();
            assert!(out.len() <= MAX_BYTES, "{w}x{h}: {}", out.len());
            let img = image::load_from_memory(&out).unwrap();
            assert_eq!((img.width(), img.height()), (SIDE, SIDE));
        }
    }

    #[test]
    fn rubbish_and_oversize_are_refused_from_peers() {
        assert!(from_peer(b"not a picture").is_err());
        assert!(from_peer(&[]).is_err());
        assert!(from_peer(&png(2000, 2000)).is_err());
        assert!(from_peer(&png(100, 100)).is_ok());
    }
}
