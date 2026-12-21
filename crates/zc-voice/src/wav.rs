//! A small WAV reader for the call's cue sounds: PCM 8/16/24/32-bit or
//! 32/64-bit float, any channel count and sample rate, turned into the
//! mixer's 48 kHz interleaved stereo.

const OUT_RATE: f64 = 48_000.0;
/// Cues are short; refuse anything longer than this many seconds.
const MAX_SECS: f64 = 10.0;

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// Decodes a WAV file into interleaved stereo samples at 48 kHz.
pub fn decode_stereo_48k(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a WAV file".into());
    }
    let mut fmt = None;
    let mut data = None;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32_at(bytes, at + 4).ok_or("cut short")? as usize;
        let body = bytes.get(at + 8..(at + 8).saturating_add(len).min(bytes.len()));
        let body = body.ok_or("cut short")?;
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at = at.saturating_add(8 + len + (len & 1));
    }
    let fmt = fmt.ok_or("no fmt chunk")?;
    let data = data.ok_or("no data chunk")?;
    let mut tag = u16_at(fmt, 0).ok_or("bad fmt")?;
    let channels = u16_at(fmt, 2).ok_or("bad fmt")? as usize;
    let rate = u32_at(fmt, 4).ok_or("bad fmt")? as f64;
    let bits = u16_at(fmt, 14).ok_or("bad fmt")? as usize;
    if tag == 0xFFFE {
        // Extensible: the real format is the first two bytes of the GUID.
        tag = u16_at(fmt, 24).ok_or("bad fmt")?;
    }
    if channels == 0 || rate <= 0.0 || bits == 0 || !bits.is_multiple_of(8) {
        return Err("unsupported WAV layout".into());
    }
    let step = bits / 8;
    let sample = |c: &[u8]| -> Result<f32, String> {
        Ok(match (tag, bits) {
            (1, 8) => (c[0] as f32 - 128.0) / 128.0,
            (1, 16) => i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
            (1, 24) => (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0,
            (1, 32) => i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0,
            (3, 32) => f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
            (3, 64) => f64::from_le_bytes(c.try_into().map_err(|_| "bad sample")?) as f32,
            _ => return Err(format!("unsupported WAV format ({tag}, {bits}-bit)")),
        })
    };
    let frame = step * channels;
    let frames = data.len() / frame;
    if frames as f64 / rate > MAX_SECS {
        return Err("sound is too long".into());
    }
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for f in data.chunks_exact(frame) {
        let l = sample(&f[..step])?;
        let r = if channels > 1 {
            sample(&f[step..2 * step])?
        } else {
            l
        };
        left.push(l);
        right.push(r);
    }
    if frames == 0 {
        return Err("empty sound".into());
    }
    // Linear interpolation: plenty for a short cue.
    let out_frames = (frames as f64 * OUT_RATE / rate).round() as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let pos = i as f64 * rate / OUT_RATE;
        let a = (pos as usize).min(frames - 1);
        let b = (a + 1).min(frames - 1);
        let t = (pos - a as f64) as f32;
        out.push(left[a] + (left[b] - left[a]) * t);
        out.push(right[a] + (right[b] - right[a]) * t);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(tag: u16, bits: u16, channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend(b"fmt ");
        f.extend(16u32.to_le_bytes());
        f.extend(tag.to_le_bytes());
        f.extend(channels.to_le_bytes());
        f.extend(rate.to_le_bytes());
        f.extend((rate * u32::from(channels * bits / 8)).to_le_bytes());
        f.extend((channels * bits / 8).to_le_bytes());
        f.extend(bits.to_le_bytes());
        f.extend(b"data");
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        let mut out = b"RIFF".to_vec();
        out.extend((4 + f.len() as u32).to_le_bytes());
        out.extend(b"WAVE");
        out.extend(f);
        out
    }

    #[test]
    fn mono_16_bit_becomes_stereo_48k() {
        let data: Vec<u8> = [0i16, 16384, -16384, 0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let out = decode_stereo_48k(&wav(1, 16, 1, 24_000, &data)).unwrap();
        assert_eq!(out.len(), 8 * 2, "twice the frames at twice the rate");
        assert!((out[2] - out[3]).abs() < 1e-6, "both sides the same");
        assert!((out[2] - 0.25).abs() < 1e-3, "{}", out[2]);
    }

    #[test]
    fn float_stereo_and_bad_files() {
        let data: Vec<u8> = [0.5f32, -0.5, 0.25, -0.25]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let out = decode_stereo_48k(&wav(3, 32, 2, 48_000, &data)).unwrap();
        assert_eq!(out, vec![0.5, -0.5, 0.25, -0.25]);
        assert!(decode_stereo_48k(b"nonsense").is_err());
        assert!(decode_stereo_48k(&wav(2, 4, 1, 8000, &[0; 4])).is_err());
    }
}
