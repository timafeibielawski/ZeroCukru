//! How much of each pitch is in a moment of sound, for the visualiser.

use realfft::RealFftPlanner;

/// From deep bass to treble, evenly spaced to the ear.
pub const BANDS: usize = 24;
const LOWEST: f32 = 45.0;
const HIGHEST: f32 = 14_000.0;

/// The loudness of each band of `mono` (48 kHz), 0 to 1.
pub fn bands(mono: &[f32]) -> [f32; BANDS] {
    let mut out = [0.0; BANDS];
    let n = mono.len();
    if n < 256 {
        return out;
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let mut input: Vec<f32> = mono
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let w = (std::f32::consts::PI * i as f32 / n as f32).sin();
            s * w * w
        })
        .collect();
    let mut bins = fft.make_output_vec();
    if fft.process(&mut input, &mut bins).is_err() {
        return out;
    }
    let last = bins.len() - 1;
    let at = |band: f32| LOWEST * (HIGHEST / LOWEST).powf(band / BANDS as f32);
    let bin = |hz: f32| (hz * n as f32 / crate::SAMPLE_RATE as f32).round() as usize;
    for (i, o) in out.iter_mut().enumerate() {
        let (from, to) = (at(i as f32), at(i as f32 + 1.0));
        let from_bin = bin(from).clamp(1, last);
        let to_bin = bin(to).clamp(from_bin, last);
        let peak = bins[from_bin..=to_bin]
            .iter()
            .map(|c| c.norm())
            .fold(0.0, f32::max)
            * 4.0
            / n as f32;
        // Music has less and less upwards: lift it 3 dB an octave.
        let lift = 3.0 * (from / 200.0).log2();
        let db = 20.0 * peak.max(1e-7).log10() + lift;
        *o = ((db + 58.0) / 46.0).clamp(0.0, 1.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_stands_in_its_own_band() {
        let loudest = |hz: f32| {
            let tone: Vec<f32> = (0..960)
                .map(|i| 0.3 * (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin())
                .collect();
            let b = bands(&tone);
            (0..BANDS).max_by(|a, c| b[*a].total_cmp(&b[*c])).unwrap()
        };
        let (bass, voice, treble) = (loudest(100.0), loudest(1_000.0), loudest(8_000.0));
        assert!(
            bass < 6 && (10..16).contains(&voice) && treble > 18,
            "{bass} {voice} {treble}"
        );
        assert_eq!(bands(&[0.0; 960]), [0.0; BANDS]);
        assert_eq!(bands(&[]), [0.0; BANDS]);
    }
}
