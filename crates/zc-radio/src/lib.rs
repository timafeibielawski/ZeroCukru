//! Radio (DESIGN §10): the host fetches a link, decodes it, re-encodes it
//! as Opus music (stereo, 96 kbps) and sends 20 ms packets in real time to
//! everyone in the voice channel.
//!
//! Direct audio links (.mp3, .ogg, .flac, .wav, .m4a) are fetched over
//! HTTPS. Other links (YouTube, SoundCloud…) need `yt-dlp` installed; it is
//! run without a shell and the link is passed after `--`, so it cannot be
//! read as an option. Note that downloading from YouTube breaks its terms
//! of service. Signature checks and the sandbox from §10/§12.2 come later.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;
use zc_voice::resample::Resampler;
use zc_voice::{Encoder, FRAME, Mode, SAMPLE_RATE};

/// Stereo music at 96 kbps (DESIGN §10).
pub const MUSIC_BITRATE: i32 = zc_voice::tune::STEREO;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(90);
/// Packets sent ahead of real time, to fill listeners' jitter buffers.
const LEAD_PACKETS: u64 = 3;
const AUDIO_EXTS: [&str; 10] = [
    "mp3", "ogg", "oga", "flac", "wav", "m4a", "aac", "mp4", "mov", "m4v",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Fetch(String),
    #[error("can't play this audio: {0}")]
    Decode(String),
}

pub type Result<T> = std::result::Result<T, Error>;

fn fetch_err(e: impl std::fmt::Display) -> Error {
    Error::Fetch(e.to_string())
}

/// A downloaded track, still compressed.
pub struct Fetched {
    pub title: String,
    pub data: Vec<u8>,
    /// File extension, as a hint for the decoder.
    pub ext: Option<String>,
}

fn url_path(url: &str) -> &str {
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    no_query.rsplit('/').next().unwrap_or("")
}

fn extension_of(url: &str) -> Option<String> {
    let last = url_path(url);
    let ext = last.rsplit_once('.')?.1.to_ascii_lowercase();
    AUDIO_EXTS.contains(&ext.as_str()).then_some(ext)
}

/// A readable title from a link, e.g. `song%20name.mp3` → `song name`.
pub fn title_from_url(url: &str) -> String {
    let last = url_path(url);
    let stem = last.rsplit_once('.').map(|(s, _)| s).unwrap_or(last);
    let decoded = stem.replace("%20", " ").replace(['_', '+'], " ");
    if decoded.trim().is_empty() {
        url.to_string()
    } else {
        decoded.trim().to_string()
    }
}

/// Downloads a link: directly if it is an audio file, through `yt-dlp`
/// otherwise.
pub async fn fetch(url: &str) -> Result<Fetched> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(Error::Fetch("only http(s) links can be played".into()));
    }
    if let Some(ext) = extension_of(url) {
        let data = http_get(url).await?;
        return Ok(Fetched {
            title: title_from_url(url),
            data,
            ext: Some(ext),
        });
    }
    match yt_dlp(url.to_string()).await {
        Ok(f) => Ok(f),
        Err(Error::Fetch(e)) if e.contains("not installed") => {
            // Maybe it is still audio, just without an extension.
            let data = http_get(url).await.map_err(|_| Error::Fetch(e.clone()))?;
            Ok(Fetched {
                title: title_from_url(url),
                data,
                ext: None,
            })
        }
        Err(e) => Err(e),
    }
}

async fn http_get(url: &str) -> Result<Vec<u8>> {
    // reqwest is built without a bundled crypto provider; use ring, which
    // the networking stack already links (aws-lc would need cmake + nasm).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("ZeroCukru-radio")
        .build()
        .map_err(fetch_err)?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(fetch_err)?;
    if let Some(len) = resp.content_length()
        && len as usize > MAX_BYTES
    {
        return Err(Error::Fetch("the file is larger than 64 MiB".into()));
    }
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(fetch_err)? {
        data.extend_from_slice(&chunk);
        if data.len() > MAX_BYTES {
            return Err(Error::Fetch("the file is larger than 64 MiB".into()));
        }
    }
    Ok(data)
}

async fn yt_dlp(url: String) -> Result<Fetched> {
    tokio::task::spawn_blocking(move || yt_dlp_blocking(&url))
        .await
        .map_err(fetch_err)?
}

fn yt_dlp_blocking(url: &str) -> Result<Fetched> {
    let dir: PathBuf = std::env::temp_dir().join("zerocukru-radio");
    std::fs::create_dir_all(&dir).map_err(fetch_err)?;
    let template = dir.join("%(id)s.%(ext)s");
    let mut cmd = std::process::Command::new("yt-dlp");
    cmd.args([
        "--no-playlist",
        "--no-progress",
        "--no-warnings",
        "--no-simulate",
        // Formats the decoder understands (no Opus/WebM).
        "-f",
        "bestaudio[ext=m4a]/bestaudio[ext=mp3]/bestaudio[acodec^=mp4a]",
        "--max-filesize",
        "64M",
        "--print",
        "before_dl:%(title)s",
        "--print",
        "after_move:filepath",
        "-o",
    ])
    .arg(&template)
    .arg("--")
    .arg(url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::Fetch(
                "this isn't a direct audio link, and yt-dlp is not installed \
                 (needed for YouTube/SoundCloud links)"
                    .into(),
            ));
        }
        Err(e) => return Err(fetch_err(e)),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Fetch(format!(
            "yt-dlp failed: {}",
            err.lines().last().unwrap_or("unknown error")
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().filter(|l| !l.trim().is_empty());
    let title = lines.next().unwrap_or(url).trim().to_string();
    let path = PathBuf::from(
        lines
            .next_back()
            .ok_or_else(|| fetch_err("yt-dlp gave no file"))?
            .trim(),
    );
    // Only read what yt-dlp wrote into our own folder.
    if !path.starts_with(&dir) {
        return Err(fetch_err("yt-dlp wrote outside the radio folder"));
    }
    let data = std::fs::read(&path).map_err(fetch_err)?;
    let _ = std::fs::remove_file(&path);
    Ok(Fetched {
        title,
        ext: path.extension().map(|e| e.to_string_lossy().to_lowercase()),
        data,
    })
}

/// Plays one track: decodes, encodes and paces packets in real time.
/// Dropping it stops playback.
pub struct Player {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    /// How far in the track has been sent, and its length (0: unknown), in ms.
    pos_ms: Arc<AtomicU64>,
    len_ms: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// `seq` is shared across tracks so listeners see one continuous stream.
    /// `on_end` gets `None` when the track finished, or an error message.
    pub fn start(
        track: Fetched,
        seq: Arc<AtomicU32>,
        on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
        on_end: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Player {
        Self::start_at(track, seq, || MUSIC_BITRATE, on_packet, on_end, 0)
    }

    /// Like `start`, from `start_ms` into the track. `bitrate` is asked twice
    /// a second.
    pub fn start_at(
        track: Fetched,
        seq: Arc<AtomicU32>,
        bitrate: impl Fn() -> i32 + Send + 'static,
        mut on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
        on_end: impl FnOnce(Option<String>) + Send + 'static,
        start_ms: u64,
    ) -> Player {
        let pos_ms = Arc::new(AtomicU64::new(start_ms));
        let len_ms = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            let done = done.clone();
            let paused = paused.clone();
            let progress = (pos_ms.clone(), len_ms.clone());
            std::thread::Builder::new()
                .name("zc-radio".into())
                .spawn(move || {
                    let r = stream(
                        track,
                        &stop,
                        &paused,
                        &seq,
                        &bitrate,
                        &mut on_packet,
                        start_ms,
                        &progress,
                    );
                    done.store(true, Ordering::Relaxed);
                    if !stop.load(Ordering::Relaxed) {
                        on_end(r.err().map(|e| e.to_string()));
                    }
                })
                .ok()
        };
        Player {
            stop,
            done,
            paused,
            pos_ms,
            len_ms,
            thread,
        }
    }

    /// Shared (position, length) counters, for a window to read.
    pub fn progress_handle(&self) -> (Arc<AtomicU64>, Arc<AtomicU64>) {
        (self.pos_ms.clone(), self.len_ms.clone())
    }

    /// (position, length) in ms; the length is 0 when the file doesn't say.
    pub fn progress(&self) -> (u64, u64) {
        (
            self.pos_ms.load(Ordering::Relaxed),
            self.len_ms.load(Ordering::Relaxed),
        )
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A track timestamp in milliseconds.
fn tb_ms(
    format: &dyn symphonia::core::formats::FormatReader,
    track_id: u32,
    ts: symphonia::core::units::Timestamp,
) -> Option<u64> {
    let track = format.tracks().iter().find(|t| t.id == track_id)?;
    let t = track.time_base?.calc_time(ts)?;
    Some(t.as_millis().max(0) as u64)
}

fn dec_err(e: impl std::fmt::Display) -> Error {
    Error::Decode(e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn stream(
    track: Fetched,
    stop: &AtomicBool,
    paused: &AtomicBool,
    seq: &AtomicU32,
    bitrate: &impl Fn() -> i32,
    on_packet: &mut impl FnMut(u32, Vec<u8>),
    start_ms: u64,
    progress: &(Arc<AtomicU64>, Arc<AtomicU64>),
) -> Result<()> {
    let mss = MediaSourceStream::new(Box::new(Cursor::new(track.data)), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = &track.ext {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(dec_err)?;
    let audio = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| dec_err("no audio track"))?;
    let track_id = audio.id;
    if let (Some(tb), Some(d)) = (audio.time_base, audio.duration)
        && let Some(t) = tb.calc_duration(d)
    {
        progress
            .1
            .store(t.as_millis().max(0) as u64, Ordering::Relaxed);
    }
    let params = audio
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| dec_err("unknown codec"))?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(dec_err)?;
    let mut encoder = Encoder::new(Mode::Music, 2, MUSIC_BITRATE).map_err(dec_err)?;
    // Where the sound really starts: the seek lands at or before the target.
    let mut from_ms = 0u64;
    if start_ms > 0 {
        let to = SeekTo::Time {
            time: Time::from_millis_u64(start_ms),
            track_id: Some(track_id),
        };
        if let Ok(done) = format.seek(SeekMode::Accurate, to) {
            decoder.reset();
            from_ms = tb_ms(format.as_ref(), track_id, done.actual_ts).unwrap_or(start_ms);
        }
    }
    progress.0.store(from_ms, Ordering::Relaxed);

    let mut resampler: Option<(u32, Resampler)> = None;
    let mut samples: Vec<f32> = Vec::new();
    let mut pending: Vec<f32> = Vec::new();
    let mut start = Instant::now();
    let mut paused_since = None;
    let mut sent: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            paused_since.get_or_insert_with(Instant::now);
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if let Some(since) = paused_since.take() {
            start += Instant::now().saturating_duration_since(since);
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(_)) => break,
            Err(e) => return Err(dec_err(e)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(dec_err(e)),
        };
        let rate = buf.spec().rate();
        let channels = buf.spec().channels().count().max(1);
        samples.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut samples);
        let stereo: Vec<f32> = samples
            .chunks(channels)
            .flat_map(|f| [f[0], *f.get(1).unwrap_or(&f[0])])
            .collect();
        if resampler.as_ref().map(|r| r.0) != Some(rate) {
            resampler = Some((rate, Resampler::new(rate, SAMPLE_RATE, 2)));
        }
        let r = &mut resampler.as_mut().expect("set above").1;
        pending.extend(r.process(&stereo));
        while pending.len() >= FRAME * 2 {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let frame: Vec<f32> = pending.drain(..FRAME * 2).collect();
            if sent.is_multiple_of(25) {
                encoder.set_bitrate(bitrate());
            }
            let pkt = encoder.encode(&frame).map_err(dec_err)?;
            let due = start + Duration::from_millis(20 * sent.saturating_sub(LEAD_PACKETS));
            while let Some(wait) = due.checked_duration_since(Instant::now()) {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if paused.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(wait.min(Duration::from_millis(10)));
            }
            if paused.load(Ordering::Relaxed) {
                paused_since.get_or_insert_with(Instant::now);
                continue;
            }
            on_packet(seq.fetch_add(1, Ordering::Relaxed), pkt);
            sent += 1;
            progress.0.store(from_ms + sent * 20, Ordering::Relaxed);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16-bit stereo WAV file in memory.
    fn wav(rate: u32, secs: f32) -> Vec<u8> {
        let frames = (rate as f32 * secs) as u32;
        let data_len = frames * 4;
        let mut v = Vec::new();
        v.extend(b"RIFF");
        v.extend((36 + data_len).to_le_bytes());
        v.extend(b"WAVEfmt ");
        v.extend(16u32.to_le_bytes());
        v.extend(1u16.to_le_bytes());
        v.extend(2u16.to_le_bytes());
        v.extend(rate.to_le_bytes());
        v.extend((rate * 4).to_le_bytes());
        v.extend(4u16.to_le_bytes());
        v.extend(16u16.to_le_bytes());
        v.extend(b"data");
        v.extend(data_len.to_le_bytes());
        for i in 0..frames {
            let s =
                ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 8000.0) as i16;
            v.extend(s.to_le_bytes());
            v.extend(s.to_le_bytes());
        }
        v
    }

    #[test]
    fn links_and_titles() {
        assert_eq!(
            extension_of("https://x.org/a/My%20Song.MP3?x=1").as_deref(),
            Some("mp3")
        );
        assert_eq!(extension_of("https://youtube.com/watch?v=abc"), None);
        assert_eq!(title_from_url("https://x.org/a/My%20Song.mp3"), "My Song");
    }

    #[test]
    fn a_seek_starts_playing_from_that_offset() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel();
        let player = Player::start_at(
            Fetched {
                title: "tone".into(),
                data: wav(44_100, 2.0),
                ext: Some("wav".into()),
            },
            Arc::new(AtomicU32::new(0)),
            || MUSIC_BITRATE,
            move |seq, _| {
                let _ = tx.send(seq);
            },
            move |err| {
                let _ = end_tx.send(err);
            },
            1500,
        );
        assert_eq!(end_rx.recv_timeout(Duration::from_secs(5)).unwrap(), None);
        // Half a second left is about 25 packets, not the 100 of the whole.
        let n = rx.try_iter().count();
        assert!((20..=26).contains(&n), "{n}");
        let (pos, len) = player.progress();
        assert!((1900..=2100).contains(&pos), "{pos}");
        assert!((1900..=2100).contains(&len), "{len}");
    }

    #[test]
    fn plays_a_wav_in_real_time_as_opus_packets() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        let _player = Player::start(
            Fetched {
                title: "tone".into(),
                data: wav(44_100, 0.5),
                ext: Some("wav".into()),
            },
            Arc::new(AtomicU32::new(100)),
            move |seq, pkt| {
                let _ = tx.send((seq, pkt.len()));
            },
            move |err| {
                let _ = end_tx.send(err);
            },
        );
        assert_eq!(end_rx.recv_timeout(Duration::from_secs(5)).unwrap(), None);
        let packets: Vec<_> = rx.try_iter().collect();
        // 0.5 s is 25 packets of 20 ms (the last partial one is dropped).
        assert!((23..=25).contains(&packets.len()), "{}", packets.len());
        assert_eq!(packets[0].0, 100);
        assert!(
            started.elapsed() >= Duration::from_millis(400),
            "paced in real time"
        );
    }
}
