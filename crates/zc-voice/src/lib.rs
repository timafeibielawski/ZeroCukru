//! Voice pipeline (DESIGN §8): microphone → noise suppression → Opus →
//! network, and network → jitter buffer → Opus → mixer → speakers.
//!
//! Echo cancellation is not in yet, so people should use headphones.
//! The Opus build is libopus 1.3 transpiled to Rust (no C toolchain needed);
//! it has in-band FEC and DTX but not the 1.5 DRED/NoLACE extras.

mod device;
mod jitter;
mod mixer;
pub mod opus;
pub mod resample;
mod vhs;

pub use device::{Audio, AudioSettings};
pub use jitter::JitterBuffer;
pub use mixer::{Mixer, TrackKey, TrackKind};
pub use opus::{Decoder, Encoder, FRAME, Mode, SAMPLE_RATE};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Opus error {0}")]
    Opus(i32),
    #[error("audio device: {0}")]
    Device(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Root-mean-square level of a block of samples in [-1, 1].
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}
