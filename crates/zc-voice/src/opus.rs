//! Safe wrappers around the Opus encoder and decoder.

use unsafe_libopus as unsafe_opus;
use unsafe_libopus::opus_encoder_ctl;

use crate::{Error, Result};

/// Opus always runs at 48 kHz here; the knob for quality is the bitrate.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one 20 ms frame.
pub const FRAME: usize = 960;
const MAX_PACKET: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Speech: in-band FEC and DTX on.
    Voice,
    /// Music for the radio.
    Music,
}

pub struct Encoder {
    st: *mut unsafe_opus::OpusEncoder,
    channels: usize,
}

// The encoder state is plain memory owned by this value.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(mode: Mode, channels: usize, bitrate: i32) -> Result<Self> {
        let app = match mode {
            Mode::Voice => unsafe_opus::OPUS_APPLICATION_VOIP,
            Mode::Music => unsafe_opus::OPUS_APPLICATION_AUDIO,
        };
        let mut err = 0;
        let st = unsafe {
            unsafe_opus::opus_encoder_create(SAMPLE_RATE as i32, channels as i32, app, &mut err)
        };
        if st.is_null() || err != unsafe_opus::OPUS_OK {
            return Err(Error::Opus(err));
        }
        unsafe {
            opus_encoder_ctl!(st, unsafe_opus::OPUS_SET_BITRATE_REQUEST, bitrate);
            opus_encoder_ctl!(st, unsafe_opus::OPUS_SET_COMPLEXITY_REQUEST, 10);
            match mode {
                Mode::Voice => {
                    opus_encoder_ctl!(
                        st,
                        unsafe_opus::OPUS_SET_SIGNAL_REQUEST,
                        unsafe_opus::OPUS_SIGNAL_VOICE
                    );
                    opus_encoder_ctl!(st, unsafe_opus::OPUS_SET_INBAND_FEC_REQUEST, 1);
                    // Plan for heavier loss: more of each frame rides in the
                    // next packet, so a lost one is rebuilt, not guessed.
                    opus_encoder_ctl!(st, unsafe_opus::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 20);
                    opus_encoder_ctl!(st, unsafe_opus::OPUS_SET_DTX_REQUEST, 1);
                }
                Mode::Music => {
                    opus_encoder_ctl!(
                        st,
                        unsafe_opus::OPUS_SET_SIGNAL_REQUEST,
                        unsafe_opus::OPUS_SIGNAL_MUSIC
                    );
                }
            }
        }
        Ok(Self { st, channels })
    }

    /// Encodes one 20 ms frame (`FRAME * channels` interleaved samples).
    /// In-band FEC on or off, and the loss rate (percent) it plans for:
    /// higher spends more bits on redundancy.
    pub fn set_fec(&mut self, on: bool, loss_percent: i32) {
        unsafe {
            opus_encoder_ctl!(self.st, unsafe_opus::OPUS_SET_INBAND_FEC_REQUEST, on as i32);
            opus_encoder_ctl!(
                self.st,
                unsafe_opus::OPUS_SET_PACKET_LOSS_PERC_REQUEST,
                loss_percent
            );
        }
    }

    pub fn set_bitrate(&mut self, bitrate: i32) {
        unsafe {
            opus_encoder_ctl!(self.st, unsafe_opus::OPUS_SET_BITRATE_REQUEST, bitrate);
        }
    }

    pub fn set_dtx(&mut self, on: bool) {
        unsafe {
            opus_encoder_ctl!(self.st, unsafe_opus::OPUS_SET_DTX_REQUEST, on as i32);
        }
    }

    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        assert_eq!(pcm.len(), FRAME * self.channels, "one 20 ms frame");
        let mut out = vec![0u8; MAX_PACKET];
        let n = unsafe {
            unsafe_opus::opus_encode_float(
                self.st,
                pcm.as_ptr(),
                FRAME as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        };
        if n < 0 {
            return Err(Error::Opus(n));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { unsafe_opus::opus_encoder_destroy(self.st) }
    }
}

/// Decodes to stereo; mono streams come out on both channels.
pub struct Decoder {
    st: *mut unsafe_opus::OpusDecoder,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub const CHANNELS: usize = 2;

    pub fn new() -> Result<Self> {
        let mut err = 0;
        let st = unsafe {
            unsafe_opus::opus_decoder_create(SAMPLE_RATE as i32, Self::CHANNELS as i32, &mut err)
        };
        if st.is_null() || err != unsafe_opus::OPUS_OK {
            return Err(Error::Opus(err));
        }
        Ok(Self { st })
    }

    /// Decodes one 20 ms frame. `None` conceals a lost packet; `fec` takes
    /// the previous frame from the redundancy carried in `packet`.
    pub fn decode(&mut self, packet: Option<&[u8]>, fec: bool) -> Vec<f32> {
        let mut out = vec![0f32; FRAME * Self::CHANNELS];
        let (ptr, len) = match packet {
            Some(p) => (p.as_ptr(), p.len() as i32),
            None => (std::ptr::null(), 0),
        };
        let n = unsafe {
            unsafe_opus::opus_decode_float(
                self.st,
                ptr,
                len,
                out.as_mut_ptr(),
                FRAME as i32,
                fec as i32,
            )
        };
        if n < 0 {
            out.iter_mut().for_each(|s| *s = 0.0);
        }
        out
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { unsafe_opus::opus_decoder_destroy(self.st) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, freq: f32) -> Vec<f32> {
        (0..n)
            .map(|i| 0.3 * (i as f32 * freq * std::f32::consts::TAU / SAMPLE_RATE as f32).sin())
            .collect()
    }

    #[test]
    fn voice_round_trip_keeps_the_signal_at_low_bitrate() {
        let mut enc = Encoder::new(Mode::Voice, 1, 24_000).unwrap();
        let mut dec = Decoder::new().unwrap();
        let signal = tone(FRAME * 20, 440.0);
        let mut bytes = 0;
        let mut energy = 0.0;
        for frame in signal.chunks(FRAME) {
            let pkt = enc.encode(frame).unwrap();
            bytes += pkt.len();
            energy += crate::rms(&dec.decode(Some(&pkt), false));
        }
        // 20 frames = 400 ms; 24 kbps is about 1200 bytes.
        assert!(bytes < 2000, "{bytes} bytes");
        assert!(energy / 20.0 > 0.1, "decoded audio is near silent");
        // Concealment and FEC calls return a full frame.
        assert_eq!(dec.decode(None, false).len(), FRAME * 2);
    }
}
