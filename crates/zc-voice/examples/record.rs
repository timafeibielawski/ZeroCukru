//! Records the microphone and what the speakers play (WASAPI loopback) to
//! two mono WAV files, for checking how a session sounded.
//!
//! `cargo run --release -p zc-voice --example record -- <dir> <seconds>`

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

type Buf = Arc<Mutex<Vec<f32>>>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(args.get(1).expect("usage: record <dir> <seconds>"));
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(180);
    std::fs::create_dir_all(&dir).unwrap();
    let host = cpal::default_host();
    let mic = host.default_input_device().expect("no microphone");
    let out = host.default_output_device().expect("no speakers");

    let (mic_buf, mic_rate, mic_stream) = open(&mic, mic.default_input_config().unwrap());
    // An input stream on an output device is a loopback capture on WASAPI.
    let (out_buf, out_rate, out_stream) = open(&out, out.default_output_config().unwrap());
    mic_stream.play().unwrap();
    out_stream.play().unwrap();
    eprintln!("recording {secs}s: mic {mic_rate} Hz, speakers {out_rate} Hz");
    std::thread::sleep(Duration::from_secs(secs));
    drop((mic_stream, out_stream));

    write_wav(&dir.join("mic.wav"), mic_rate, &mic_buf.lock().unwrap());
    write_wav(&dir.join("heard.wav"), out_rate, &out_buf.lock().unwrap());
    eprintln!("done");
}

fn open(device: &cpal::Device, cfg: cpal::SupportedStreamConfig) -> (Buf, u32, cpal::Stream) {
    let rate = cfg.sample_rate();
    let ch = cfg.channels() as usize;
    let buf: Buf = Arc::default();
    let stream = match cfg.sample_format() {
        SampleFormat::F32 => build::<f32>(device, cfg.config(), ch, buf.clone()),
        SampleFormat::I16 => build::<i16>(device, cfg.config(), ch, buf.clone()),
        SampleFormat::I32 => build::<i32>(device, cfg.config(), ch, buf.clone()),
        f => panic!("unsupported sample format {f:?}"),
    };
    (buf, rate, stream)
}

fn build<T>(device: &cpal::Device, cfg: cpal::StreamConfig, ch: usize, buf: Buf) -> cpal::Stream
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            cfg,
            move |data: &[T], _| {
                let mut b = buf.lock().unwrap();
                b.extend(
                    data.chunks(ch)
                        .map(|f| f.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / ch as f32),
                );
            },
            |e| eprintln!("stream error: {e}"),
            None,
        )
        .unwrap()
}

fn write_wav(path: &std::path::Path, rate: u32, samples: &[f32]) {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let data = samples.len() as u32 * 2;
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&rate.to_le_bytes()).unwrap();
    f.write_all(&(rate * 2).to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data.to_le_bytes()).unwrap();
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        f.write_all(&v.to_le_bytes()).unwrap();
    }
}
