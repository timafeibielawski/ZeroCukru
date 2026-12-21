//! Safe wrappers around the Opus encoder and decoder.

use opusic_sys as unsafe_opus;

/// `opus_encoder_ctl` with one integer argument.
macro_rules! opus_encoder_ctl {
    ($st:expr, $req:expr, $val:expr) => {
        unsafe_opus::opus_encoder_ctl($st, $req, ($val) as i32)
    };
}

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

    /// Deep Redundancy (Opus 1.5+): how much earlier audio, in 10 ms units
    /// (0 = off, at most 100), rides in each packet as a compact neural
    /// copy. It sits in the packet's padding, so older decoders skip it. It
    /// is taken out of the bitrate and sized from the loss rate set by
    /// [`Encoder::set_fec`], so that must be above 0 for it to appear.
    pub fn set_dred(&mut self, tens_of_ms: i32) {
        unsafe {
            opus_encoder_ctl!(
                self.st,
                unsafe_opus::OPUS_SET_DRED_DURATION_REQUEST,
                tens_of_ms.clamp(0, 100)
            );
        }
    }

    /// Applies a tier's bitrate, FEC and DRED.
    pub fn apply(&mut self, t: &crate::tune::Settings) {
        self.set_bitrate(t.bitrate);
        self.set_fec(t.fec, t.loss_percent);
        self.set_dred(t.dred);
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
    dred_dec: *mut unsafe_opus::OpusDREDDecoder,
    dred: *mut unsafe_opus::OpusDRED,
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
        // Complexity 5 and up turns on the neural concealment of a lost
        // frame (much better than the classic repeat-and-fade).
        unsafe {
            unsafe_opus::opus_decoder_ctl(st, unsafe_opus::OPUS_SET_COMPLEXITY_REQUEST, 10i32);
        }
        let mut err = 0;
        let dred_dec = unsafe { unsafe_opus::opus_dred_decoder_create(&mut err) };
        let dred = unsafe { unsafe_opus::opus_dred_alloc(&mut err) };
        if dred_dec.is_null() || dred.is_null() {
            unsafe {
                unsafe_opus::opus_decoder_destroy(st);
                if !dred_dec.is_null() {
                    unsafe_opus::opus_dred_decoder_destroy(dred_dec);
                }
                if !dred.is_null() {
                    unsafe_opus::opus_dred_free(dred);
                }
            }
            return Err(Error::Opus(err));
        }
        Ok(Self { st, dred_dec, dred })
    }

    /// Whether `packet` carries in-band FEC (the frame before it).
    pub fn has_fec(packet: &[u8]) -> bool {
        unsafe { unsafe_opus::opus_packet_has_lbrr(packet.as_ptr(), packet.len() as i32) == 1 }
    }

    /// Rebuilds the frame `frames_back` (1 = the one right before) 20 ms
    /// steps ahead of the one `packet` carries, from the Deep Redundancy
    /// in `packet`. `None` when the packet has none reaching that far.
    pub fn decode_dred(&mut self, packet: &[u8], frames_back: usize) -> Option<Vec<f32>> {
        let offset = (frames_back * FRAME) as i32;
        let mut end = 0;
        let have = unsafe {
            unsafe_opus::opus_dred_parse(
                self.dred_dec,
                self.dred,
                packet.as_ptr(),
                packet.len() as i32,
                // Parsing stops at what is asked for, in 40 ms steps: ask for
                // one step past the frame so it is covered whole.
                offset + 1920,
                SAMPLE_RATE as i32,
                &mut end,
                0,
            )
        };
        if have < offset {
            return None;
        }
        let mut out = vec![0f32; FRAME * Self::CHANNELS];
        let n = unsafe {
            unsafe_opus::opus_decoder_dred_decode_float(
                self.st,
                self.dred,
                offset,
                out.as_mut_ptr(),
                FRAME as i32,
            )
        };
        (n == FRAME as i32).then_some(out)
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
        unsafe {
            unsafe_opus::opus_decoder_destroy(self.st);
            unsafe_opus::opus_dred_decoder_destroy(self.dred_dec);
            unsafe_opus::opus_dred_free(self.dred);
        }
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

    /// Speech-like test signal: harmonics of a gliding pitch under a
    /// syllable-rate envelope.
    fn voiced(n: usize) -> Vec<f32> {
        let mut phase = 0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                let f0 = 120.0 + 25.0 * (t * 3.0).sin();
                phase += f0 * std::f32::consts::TAU / SAMPLE_RATE as f32;
                let env = (0.5 + 0.5 * (t * 7.0).sin()).powi(2);
                let h: f32 = (1..=12).map(|k| (phase * k as f32).sin() / k as f32).sum();
                0.15 * env * h
            })
            .collect()
    }

    /// Encoder settings for the concealment experiment.
    #[derive(Clone, Copy)]
    struct Setup {
        app: i32,
        bitrate: i32,
        fec: i32,
        dtx: i32,
        bandwidth: Option<i32>,
        complexity: i32,
        /// Every n-th packet is lost; 0 loses none.
        lose: usize,
    }

    /// The loudest concealed frame (a lost packet in the middle of speech)
    /// against the loudest real one, for a decoder of `channels`.
    fn conceal_ratio(channels: i32, su: Setup) -> (f32, f32) {
        let mut err = 0;
        let enc =
            unsafe { unsafe_opus::opus_encoder_create(SAMPLE_RATE as i32, 1, su.app, &mut err) };
        assert!(!enc.is_null() && err == unsafe_opus::OPUS_OK);
        unsafe {
            opus_encoder_ctl!(enc, unsafe_opus::OPUS_SET_BITRATE_REQUEST, su.bitrate);
            opus_encoder_ctl!(enc, unsafe_opus::OPUS_SET_COMPLEXITY_REQUEST, su.complexity);
            opus_encoder_ctl!(enc, unsafe_opus::OPUS_SET_INBAND_FEC_REQUEST, su.fec);
            opus_encoder_ctl!(enc, unsafe_opus::OPUS_SET_DTX_REQUEST, su.dtx);
            if let Some(b) = su.bandwidth {
                opus_encoder_ctl!(enc, unsafe_opus::OPUS_SET_BANDWIDTH_REQUEST, b);
            }
        }
        let st =
            unsafe { unsafe_opus::opus_decoder_create(SAMPLE_RATE as i32, channels, &mut err) };
        assert!(!st.is_null() && err == unsafe_opus::OPUS_OK);
        let signal = voiced(FRAME * 60);
        let (mut real, mut guess) = (0f32, 0f32);
        for (i, f) in signal.chunks(FRAME).enumerate() {
            let mut pkt = vec![0u8; MAX_PACKET];
            let n = unsafe {
                unsafe_opus::opus_encode_float(
                    enc,
                    f.as_ptr(),
                    FRAME as i32,
                    pkt.as_mut_ptr(),
                    pkt.len() as i32,
                )
            };
            assert!(n > 0);
            pkt.truncate(n as usize);
            let mut out = vec![0f32; FRAME * channels as usize];
            let lost = su.lose > 0 && i % su.lose == su.lose / 2;
            let (ptr, len) = if lost {
                (std::ptr::null(), 0)
            } else {
                (pkt.as_ptr(), pkt.len() as i32)
            };
            let n = unsafe {
                unsafe_opus::opus_decode_float(st, ptr, len, out.as_mut_ptr(), FRAME as i32, 0)
            };
            assert_eq!(n, FRAME as i32);
            let left: Vec<f32> = out.iter().step_by(channels as usize).copied().collect();
            let level = crate::rms(&left);
            if lost {
                guess = guess.max(level);
            } else if i > 10 {
                real = real.max(level);
            }
        }
        unsafe {
            unsafe_opus::opus_decoder_destroy(st);
            unsafe_opus::opus_encoder_destroy(enc);
        }
        (real, guess)
    }

    /// A lost packet has to be made up at about the level of the speech
    /// around it, and the frames after it must not be thrown off. The
    /// unsafe-libopus 0.2.0 we used before clamped SILK's concealment to a
    /// constant +32767 instead; the C libopus does not.
    #[test]
    fn lost_packets_are_concealed_at_speech_level() {
        let base = Setup {
            app: unsafe_opus::OPUS_APPLICATION_VOIP,
            bitrate: 32_000,
            fec: 1,
            dtx: 1,
            bandwidth: None,
            complexity: 10,
            lose: 0,
        };
        let (clean, _) = conceal_ratio(2, base);
        assert!(clean > 0.05, "test signal decoded silent: {clean}");
        let audio = unsafe_opus::OPUS_APPLICATION_AUDIO;
        let variants = [
            Setup { lose: 9, ..base },
            Setup { lose: 40, ..base },
            Setup {
                lose: 9,
                fec: 0,
                dtx: 0,
                ..base
            },
            Setup {
                lose: 9,
                bandwidth: Some(1103),
                ..base
            },
            Setup {
                lose: 9,
                bandwidth: Some(1101),
                ..base
            },
            Setup {
                lose: 9,
                bitrate: 16_000,
                ..base
            },
            Setup {
                lose: 9,
                bitrate: 64_000,
                ..base
            },
            Setup {
                lose: 9,
                app: audio,
                ..base
            },
        ];
        for (i, v) in variants.into_iter().enumerate() {
            let (real, guess) = conceal_ratio(2, v);
            // Frames after a loss come out of the same decoder: both the made-up
            // ones and the real ones stay near what the same packets give intact.
            assert!(
                guess < clean * 2.0,
                "variant {i}: concealed {guess} vs {clean}"
            );
            assert!(
                real < clean * 2.0,
                "variant {i}: after a loss {real} vs {clean}"
            );
        }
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

    /// Deep Redundancy rides in an ordinary packet: a decoder that never
    /// asks for it decodes the same audio, and a lost frame can be rebuilt
    /// from a later packet that carries it.
    #[test]
    fn dred_rebuilds_a_lost_frame_and_plain_decoding_still_works() {
        let signal = voiced(FRAME * 60);
        let mut with = Encoder::new(Mode::Voice, 1, 40_000).unwrap();
        with.set_fec(false, 15);
        with.set_dred(50);
        let mut without = Encoder::new(Mode::Voice, 1, 40_000).unwrap();
        without.set_fec(false, 15);
        let (mut a, mut b) = (Decoder::new().unwrap(), Decoder::new().unwrap());
        let mut rebuilt = 0;
        let (mut big, mut small) = (0, 0);
        for (i, f) in signal.chunks(FRAME).enumerate() {
            let p = with.encode(f).unwrap();
            let q = without.encode(f).unwrap();
            big += p.len();
            small += q.len();
            // Both decode normally.
            assert_eq!(a.decode(Some(&p), false).len(), FRAME * 2);
            assert_eq!(b.decode(Some(&q), false).len(), FRAME * 2);
            if i > 20
                && let Some(pcm) = a.decode_dred(&p, 2)
            {
                assert!(crate::rms(&pcm) > 0.0);
                rebuilt += 1;
            }
            assert!(b.decode_dred(&q, 2).is_none());
        }
        assert!(
            rebuilt > 20,
            "only {rebuilt} frames came back; {big} vs {small} bytes"
        );
        assert!(big > small, "DRED should add bytes");
    }
}
