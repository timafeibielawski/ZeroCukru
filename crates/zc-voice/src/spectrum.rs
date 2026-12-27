//! How much of each pitch is in a moment of sound, for the visualiser.

use realfft::{RealFftPlanner, RealToComplex};

/// From deep bass to treble, evenly spaced to the ear.
pub const BANDS: usize = 24;
const LOWEST: f32 = 45.0;
const HIGHEST: f32 = 14_000.0;

/// Bands of the left and of the right channel.
pub type Stereo = [[f32; BANDS]; 2];

/// 43 ms: long enough to tell the low notes apart.
const WINDOW: usize = 2048;

/// The latest sound, interleaved stereo at 48 kHz.
#[derive(Clone, Default)]
pub struct Recent(Vec<f32>);

impl Recent {
    pub fn push(&mut self, pcm: &[f32]) {
        self.0.extend_from_slice(pcm);
        let old = self.0.len().saturating_sub(WINDOW * 2);
        self.0.drain(..old);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// The loudness of each band now, 0 to 1. Silence before a full window.
    pub fn bands(&self) -> Stereo {
        [0, 1].map(|side| bands(&self.0, side))
    }
}

thread_local! {
    // Planning costs more than using the plan.
    static FFT: std::sync::Arc<dyn RealToComplex<f32>> =
        RealFftPlanner::new().plan_fft_forward(WINDOW);
}

fn bands(pcm: &[f32], side: usize) -> [f32; BANDS] {
    let mut out = [0.0; BANDS];
    let n = WINDOW;
    if pcm.len() < n * 2 {
        return out;
    }
    let mut input: Vec<f32> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let w = (std::f32::consts::PI * i as f32 / n as f32).sin();
            s[side] * w * w
        })
        .collect();
    let bins = FFT.with(|fft| {
        let mut bins = fft.make_output_vec();
        fft.process(&mut input, &mut bins).is_ok().then_some(bins)
    });
    let Some(bins) = bins else {
        return out;
    };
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
    fn a_tone_stands_in_its_own_band_and_channel() {
        let loudest = |hz: f32, side: usize| {
            let mut r = Recent::default();
            for i in 0..WINDOW + 500 {
                let tone = 0.3 * (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin();
                r.push(&if side == 0 { [tone, 0.0] } else { [0.0, tone] });
            }
            let b = r.bands();
            assert_eq!(b[1 - side], [0.0; BANDS], "the other side is silent");
            let b = b[side];
            (0..BANDS).max_by(|a, c| b[*a].total_cmp(&b[*c])).unwrap()
        };
        let (bass, voice, treble) = (loudest(100.0, 0), loudest(1_000.0, 1), loudest(8_000.0, 0));
        assert!(
            bass < 6 && (10..16).contains(&voice) && treble > 18,
            "{bass} {voice} {treble}"
        );
        // Low notes a band apart are told apart.
        assert_ne!(loudest(60.0, 0), loudest(95.0, 0));
        assert_eq!(Recent::default().bands(), Stereo::default());
    }
}
