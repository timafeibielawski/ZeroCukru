//! Random internet TV for the remote's CH-down key: free public English
//! cartoon channels from iptv-org's category playlists, the best-connected
//! ones only, played on this PC only (nothing goes to the call). ffmpeg
//! decodes the picture and the sound.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// How long the saved channel list is trusted.
pub const CACHE_AGE: Duration = Duration::from_secs(24 * 3600);
/// Give a channel this long to show a first picture (Pluto's, with the
/// sound as a separate track, take about 12 s to open, then 1 s is
/// buffered).
pub const FIRST_FRAME: Duration = Duration::from_secs(20);
/// Channels tried in a row before giving up.
pub const MAX_TRIES: u8 = 5;
/// The picture ffmpeg makes: other shapes get black bars inside it.
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 360;

// A new name whenever the choosing changes, so an older list is not used.
const CACHE_FILE: &str = "tv-cartoons-v2.txt";
/// How many of the fastest channels are kept.
pub const KEEP_BEST: usize = 25;
/// A channel whose playlist takes longer than this to load is dropped.
const PROBE_TIME: Duration = Duration::from_secs(4);

/// LEGALITY FILTER. These brands are paid channels. The free lists carry
/// re-streams of them that the owners never licensed for this, so they are
/// dropped. Matched as whole words (so "Skyline" is not "Sky").
const PAY_TV_BRANDS: &[&str] = &[
    "hbo",
    "showtime",
    "starz",
    "cinemax",
    "sky",
    "cartoon network",
    "disney channel",
    "nickelodeon",
    "nick",
    "nicktoons",
    "boomerang",
    "cartoonito",
    "tooncast",
    "boing",
    "toonami",
    "cartoon cartoons",
    "metv",
    "minimax",
    "syfy",
    "amc",
    "fx",
    "netflix",
    "paramount",
];

/// Adult material is never kept (same legality filter).
const ADULT_WORDS: &[&str] = &["xxx", "adult", "nsfw", "porn", "erotic"];

/// From the kids list only cartoons are kept; the animation list is kept
/// whole.
const CARTOON_WORDS: &[&str] = &[
    "cartoon",
    "cartoons",
    "toon",
    "toons",
    "animated",
    "animation",
    "anime",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Animation,
    Kids,
}

pub const PLAYLISTS: [(Source, &str); 2] = [
    (
        Source::Animation,
        "https://iptv-org.github.io/iptv/categories/animation.m3u",
    ),
    (
        Source::Kids,
        "https://iptv-org.github.io/iptv/categories/kids.m3u",
    ),
];

/// Every channel the lists mark as English. Only channels found here are
/// kept: all random TV is in English.
pub const ENGLISH: &str = "https://iptv-org.github.io/iptv/languages/eng.m3u";

/// The stream links of a playlist, whatever their channel.
pub fn urls(text: &str) -> std::collections::HashSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("https://") || l.starts_with("http://"))
        .map(str::to_string)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub name: String,
    pub url: String,
}

/// Lower case, everything but letters and digits as single spaces, with a
/// space at each end, so whole words can be searched for.
fn words(s: &str) -> String {
    let mut out = String::from(" ");
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

fn has_word(hay: &str, needle: &str) -> bool {
    hay.contains(&format!(" {needle} "))
}

/// The value of `key="..."` in an EXTINF line.
fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!("{key}=\""))? + key.len() + 2;
    let rest = &line[at..];
    Some(&rest[..rest.find('"')?])
}

/// The channels worth keeping in one playlist.
pub fn parse_m3u(text: &str, source: Source) -> Vec<Channel> {
    let mut out = Vec::new();
    let mut pending: Option<(String, String)> = None;
    for line in text.lines().map(str::trim) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            // The name follows the first comma after the quoted attributes.
            let after_quotes = info.rfind('"').map_or(0, |i| i + 1);
            let name = info[after_quotes..]
                .split_once(',')
                .map_or("", |(_, n)| n)
                .trim()
                .to_string();
            pending = Some((name, attr(info, "group-title").unwrap_or("").to_string()));
        } else if line.starts_with("#EXTVLCOPT") || line.starts_with("#KODIPROP") {
            // It only plays with special headers (a referrer, a browser's
            // name, a licence key): ffmpeg would be turned away.
            pending = None;
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else if let Some((name, group)) = pending.take()
            && (line.starts_with("https://") || line.starts_with("http://"))
            && keep(&name, &group, source)
        {
            out.push(Channel {
                name,
                url: line.to_string(),
            });
        }
    }
    out
}

fn keep(name: &str, group: &str, source: Source) -> bool {
    let n = words(name);
    let g = words(group);
    let lower = name.to_lowercase();
    // Blocked abroad, or off air part of the day: not worth a try.
    if name.is_empty() || lower.contains("geo-blocked") || lower.contains("not 24/7") {
        return false;
    }
    if ADULT_WORDS.iter().any(|w| n.contains(w) || g.contains(w)) {
        return false;
    }
    if PAY_TV_BRANDS.iter().any(|b| has_word(&n, b)) {
        return false;
    }
    match source {
        Source::Animation => true,
        Source::Kids => CARTOON_WORDS
            .iter()
            .any(|w| has_word(&n, w) || has_word(&g, w)),
    }
}

/// Picks random channels, never one of the last five.
pub struct Picker {
    recent: VecDeque<String>,
    state: u64,
}

impl Picker {
    pub fn new(seed: u64) -> Self {
        Picker {
            recent: VecDeque::new(),
            state: seed | 1,
        }
    }

    fn next(&mut self) -> u64 {
        // xorshift64
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state
    }

    /// An index into `list`, or None when it is empty. With five channels
    /// or fewer, only the latest one is skipped.
    pub fn pick(&mut self, list: &[Channel]) -> Option<usize> {
        if list.is_empty() {
            return None;
        }
        let skip = if list.len() > 5 { 5 } else { 1 };
        let blocked: Vec<&String> = self.recent.iter().rev().take(skip).collect();
        let free: Vec<usize> = (0..list.len())
            .filter(|i| !blocked.contains(&&list[*i].url))
            .collect();
        let pool = if free.is_empty() {
            (0..list.len()).collect()
        } else {
            free
        };
        let i = pool[(self.next() % pool.len() as u64) as usize];
        self.recent.push_back(list[i].url.clone());
        while self.recent.len() > 5 {
            self.recent.pop_front();
        }
        Some(i)
    }
}

/// The next (`step` 1) or previous (-1) stream in `order`, which is
/// the stream ids by when each went on air, wrapping around. With none
/// current: the first (or the last for -1). None when nothing is live.
pub fn next_stream(order: &[String], current: Option<&str>, step: i32) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    let n = order.len() as i32;
    let now = current.and_then(|c| order.iter().position(|o| o == c));
    Some(match now {
        Some(i) => (i as i32 + step).rem_euclid(n) as usize,
        None if step > 0 => 0,
        None => (n - 1) as usize,
    })
}

// ---- the saved list --------------------------------------------------------

fn serialize(list: &[Channel]) -> String {
    list.iter()
        .map(|c| format!("{}\t{}\n", c.name.replace(['\t', '\n'], " "), c.url))
        .collect()
}

fn deserialize(text: &str) -> Vec<Channel> {
    text.lines()
        .filter_map(|l| {
            let (name, url) = l.split_once('\t')?;
            Some(Channel {
                name: name.into(),
                url: url.into(),
            })
        })
        .collect()
}

/// The saved list and how old it is.
pub fn load_cache(dir: &Path) -> Option<(Vec<Channel>, Duration)> {
    let path: PathBuf = dir.join(CACHE_FILE);
    let text = std::fs::read_to_string(&path).ok()?;
    let age = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(CACHE_AGE);
    let list = deserialize(&text);
    (!list.is_empty()).then_some((list, age))
}

pub fn save_cache(dir: &Path, list: &[Channel]) {
    let _ = std::fs::write(dir.join(CACHE_FILE), serialize(list));
}

/// Downloads the three playlists (blocking; run it off the UI thread).
/// Fails only when none of them could be fetched.
pub fn fetch_all() -> Result<Vec<Channel>, String> {
    // Without the English list nothing can be kept: better no channels than
    // channels in a language nobody asked for.
    let english = crate::update::run_curl(&["--max-time", "30", "-L", ENGLISH])
        .map(|body| urls(&String::from_utf8_lossy(&body)))?;
    let mut all: Vec<Channel> = Vec::new();
    let mut last_err = String::new();
    for (source, url) in PLAYLISTS {
        match crate::update::run_curl(&["--max-time", "30", "-L", url]) {
            Ok(body) => {
                for c in parse_m3u(&String::from_utf8_lossy(&body), source) {
                    if english.contains(&c.url) && !all.iter().any(|a| a.url == c.url) {
                        all.push(c);
                    }
                }
            }
            Err(e) => last_err = e,
        }
    }
    let all = best_connected(all);
    if all.is_empty() {
        Err(if last_err.is_empty() {
            "no channels found".into()
        } else {
            last_err
        })
    } else {
        Ok(all)
    }
}

/// Loads each channel's playlist (a few at a time) and keeps the
/// [`KEEP_BEST`] that answered fastest with a real HLS playlist, fastest
/// first. Dead, slow and broken channels are gone before anyone tunes in.
fn best_connected(list: Vec<Channel>) -> Vec<Channel> {
    let timeout = PROBE_TIME.as_secs().to_string();
    let jobs = Arc::new(Mutex::new(list.into_iter().collect::<VecDeque<_>>()));
    let done = Arc::new(Mutex::new(Vec::new()));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (jobs, done, timeout) = (jobs.clone(), done.clone(), timeout.clone());
            std::thread::spawn(move || {
                loop {
                    let Some(c) = jobs.lock().unwrap().pop_front() else {
                        return;
                    };
                    let t = std::time::Instant::now();
                    if probe(&c.url, &timeout) {
                        done.lock().unwrap().push((t.elapsed(), c));
                    }
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    let mut done = std::mem::take(&mut *done.lock().unwrap());
    rank(&mut done);
    done.into_iter().map(|(_, c)| c).collect()
}

/// Channels of one show kept at most (one service carries a dozen
/// regional copies of the same show).
const PER_SHOW: usize = 2;

/// Which show a channel is: its first two words ("South Park"), or three
/// for a service's own channels ("Pluto TV Anime").
fn show(name: &str) -> String {
    let all = words(name);
    let parts: Vec<&str> = all.split_whitespace().collect();
    let n = if parts.len() >= 2 && parts[1] == "tv" {
        3
    } else {
        2
    };
    parts.iter().take(n).copied().collect::<Vec<_>>().join(" ")
}

/// True when the channel really plays: its playlist, the first quality's
/// playlist and the start of a video piece all load, none of them a login
/// or error page, and nothing is DRM-locked.
fn probe(url: &str, timeout: &str) -> bool {
    // A playlist and where it really came from (after redirects), since
    // the addresses in it are relative to that.
    let get = |u: &str| -> Option<(Vec<u8>, String)> {
        let mut body = crate::update::run_curl(&[
            "--max-time",
            timeout,
            "-L",
            "-w",
            "\n#ZC-FROM %{url_effective}",
            u,
        ])
        .ok()?;
        let at = body.windows(10).rposition(|w| w == b"\n#ZC-FROM ")?;
        let from = String::from_utf8_lossy(&body[at + 10..]).trim().to_string();
        body.truncate(at);
        body.starts_with(b"#EXTM3U").then_some((body, from))
    };
    let Some((mut list, mut base)) = get(url) else {
        return false;
    };
    // A list of qualities: follow the first.
    if let Some(variant) = first_uri_after(&list, "#EXT-X-STREAM-INF") {
        match get(&join_url(&base, &variant)) {
            Some((l, from)) => (list, base) = (l, from),
            None => return false,
        }
    }
    let text = String::from_utf8_lossy(&list);
    if text.contains("SAMPLE-AES") || text.contains("com.widevine") || text.contains("FAIRPLAY") {
        return false;
    }
    let Some(piece) = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
    else {
        return false;
    };
    let piece = join_url(&base, piece);
    // Only the start of the piece: enough to know it is video, not a page.
    match crate::update::run_curl(&["--max-time", timeout, "-L", "-r", "0-16383", &piece]) {
        Ok(body) => is_media(&body),
        Err(_) => false,
    }
}

/// The first address line after a line starting with `tag`.
fn first_uri_after(list: &[u8], tag: &str) -> Option<String> {
    let text = String::from_utf8_lossy(list);
    let mut seen = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with(tag) {
            seen = true;
        } else if seen && !line.is_empty() && !line.starts_with('#') {
            return Some(line.to_string());
        }
    }
    None
}

/// `rel` as seen from the playlist at `base`.
fn join_url(base: &str, rel: &str) -> String {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    let base = base.split(['?', '#']).next().unwrap_or(base);
    if let Some(path) = rel.strip_prefix('/') {
        // From the site's root: keep scheme and host.
        let host_end = base
            .find("://")
            .and_then(|i| base[i + 3..].find('/').map(|j| i + 3 + j))
            .unwrap_or(base.len());
        return format!("{}/{path}", &base[..host_end]);
    }
    match base.rfind('/') {
        Some(i) => format!("{}/{rel}", &base[..i]),
        None => rel.to_string(),
    }
}

/// Video data rather than a web page or an error message.
fn is_media(body: &[u8]) -> bool {
    let start = body.trim_ascii_start();
    !body.is_empty()
        && !start.starts_with(b"<")
        && !start.starts_with(b"{")
        && !start.starts_with(b"#EXTM3U")
}

/// Fastest first, at most [`PER_SHOW`] of each show and [`KEEP_BEST`] in all.
fn rank(list: &mut Vec<(Duration, Channel)>) {
    list.sort_by_key(|(t, _)| *t);
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    list.retain(|(_, c)| {
        let n = seen.entry(show(&c.name)).or_default();
        *n += 1;
        *n <= PER_SHOW
    });
    list.truncate(KEEP_BEST);
}

// ---- playing ---------------------------------------------------------------

/// How far the picture is held back behind the sound sent to the speakers,
/// in ms: the sound waits in the speaker's buffer before it is heard, the
/// picture would not. Settings changes it.
pub static PICTURE_DELAY_MS: AtomicU32 = AtomicU32::new(DEFAULT_PICTURE_DELAY_MS);
pub const DEFAULT_PICTURE_DELAY_MS: u32 = 120;
pub const MAX_PICTURE_DELAY_MS: u32 = 600;

/// Picture rate ffmpeg is asked for.
const FPS: u64 = 25;
const FRAME_US: u64 = 1_000_000 / FPS;
/// One sound frame: 20 ms of 48 kHz stereo.
const AUDIO_FRAME_US: u64 = 20_000;
/// Read at most this far ahead of what is playing: it rides over network
/// hiccups (a picture is 0.9 MB, so 2 s is about 46 MB at most).
const AHEAD_US: u64 = 2_000_000;
/// Start (and restart after running dry) once this much is waiting.
const START_US: u64 = 1_000_000;
/// A channel whose sound never connects plays without it after this.
/// ffmpeg connects only once it has opened the channel, which some take
/// 7 s to do; giving up sooner makes ffmpeg quit.
const NO_SOUND_AFTER: Duration = Duration::from_secs(20);

pub enum Event {
    Frame(zc_video::Image),
    /// The picture stopped or never came.
    Failed(String),
}

/// One channel playing: dropping it stops it and kills ffmpeg.
pub struct Tv {
    stop: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<Child>>>,
    pub events: Receiver<Event>,
}

/// What the readers have taken from ffmpeg and the clock has not played.
#[derive(Default)]
struct Queue {
    /// Pictures, the first being number `video_first`.
    video: VecDeque<Vec<u8>>,
    video_first: u64,
    video_done: bool,
    /// 20 ms sound frames, the first being number `audio_first`.
    audio: VecDeque<Vec<f32>>,
    audio_first: u64,
    audio_done: bool,
    /// The sound never connected: play the picture alone.
    no_sound: bool,
}

impl Queue {
    fn video_end_us(&self) -> u64 {
        (self.video_first + self.video.len() as u64) * FRAME_US
    }
    fn audio_end_us(&self) -> u64 {
        (self.audio_first + self.audio.len() as u64) * AUDIO_FRAME_US
    }
}

struct Shared {
    stop: AtomicBool,
    queue: Mutex<Queue>,
    /// Where playback is, in µs of the channel's own time.
    pos_us: std::sync::atomic::AtomicU64,
}

impl Shared {
    /// Waits while `end_us` is far enough ahead of playback. False once
    /// stopped.
    fn wait_room(&self, end_us: impl Fn(&Queue) -> u64) -> bool {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return false;
            }
            let end = end_us(&self.queue.lock().unwrap());
            if end < self.pos_us.load(Ordering::Relaxed) + AHEAD_US {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn quiet(mut cmd: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// One ffmpeg for both: the picture on its output pipe, the sound over a
/// local socket. Both are counted from the channel's own time zero (the
/// picture padded to it, gaps in the sound filled with silence), so a
/// picture number and a sound frame number give the same moment.
fn ffmpeg(url: &str, sound_port: u16) -> Command {
    let mut cmd = quiet(Command::new("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        // The list is not trusted: web streams only, never a local file.
        .args(["-protocol_whitelist", "http,https,tcp,tls,crypto"])
        // No "-reconnect": servers that can't resume a download halfway
        // (Pluto's) make it loop forever. The 2 s buffer rides over drops.
        .args(["-rw_timeout", "10000000"])
        // Free channels splice ads in as pieces with odd names; the
        // whitelist above already keeps it to web addresses.
        .args(["-extension_picky", "0"])
        .arg("-i")
        .arg(url)
        .args(["-map", "0:v:0", "-vf"])
        .arg(format!(
            "fps={FPS}:start_time=0,\
             scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease,\
             pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2:black"
        ))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
        .args(["-map", "0:a:0?", "-af", "aresample=async=1:first_pts=0"])
        .args(["-f", "s16le", "-ar", "48000", "-ac", "2"])
        .arg(format!("tcp://127.0.0.1:{sound_port}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

impl Tv {
    /// `on_packet(seq, opus)` gets the sound as 20 ms Opus packets, each
    /// when it is due; `repaint` is called when a picture is due.
    pub fn start(
        url: &str,
        repaint: impl Fn() + Send + Sync + 'static,
        on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
    ) -> Tv {
        let stop = Arc::new(AtomicBool::new(false));
        let children: Arc<Mutex<Vec<Child>>> = Arc::new(Mutex::new(Vec::new()));
        let (tx, events) = sync_channel(2);
        let url = url.to_string();
        {
            let (stop, children) = (stop.clone(), children.clone());
            let _ = std::thread::Builder::new()
                .name("zc-tv".into())
                .spawn(move || play(&url, &stop, &children, &tx, repaint, on_packet));
        }
        Tv {
            stop,
            children,
            events,
        }
    }
}

impl Drop for Tv {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for child in self.children.lock().unwrap().iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn play(
    url: &str,
    stop: &Arc<AtomicBool>,
    children: &Mutex<Vec<Child>>,
    tx: &SyncSender<Event>,
    repaint: impl Fn() + Send + Sync + 'static,
    mut on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
) {
    let fail = |why: &str| {
        if !stop.load(Ordering::Relaxed) {
            let _ = tx.send(Event::Failed(why.into()));
            repaint();
        }
    };
    let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") else {
        return fail("no local port for the sound");
    };
    let Ok(port) = listener.local_addr().map(|a| a.port()) else {
        return fail("no local port for the sound");
    };
    let mut child = match ffmpeg(url, port).spawn() {
        Ok(c) => c,
        Err(_) => return fail("TV needs FFmpeg (ffmpeg) available in PATH."),
    };
    let Some(mut out) = child.stdout.take() else {
        let _ = child.kill();
        return fail("no output from ffmpeg");
    };
    {
        let mut kids = children.lock().unwrap();
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        kids.push(child);
    }
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        queue: Mutex::new(Queue::default()),
        pos_us: std::sync::atomic::AtomicU64::new(0),
    });

    // Picture reader.
    let video = {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let len = WIDTH * HEIGHT * 4;
            loop {
                if !shared.wait_room(Queue::video_end_us) {
                    return;
                }
                let mut rgba = vec![0u8; len];
                if out.read_exact(&mut rgba).is_err() {
                    shared.queue.lock().unwrap().video_done = true;
                    return;
                }
                shared.queue.lock().unwrap().video.push_back(rgba);
            }
        })
    };
    // Sound reader: ffmpeg connects once it starts writing.
    let audio = {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let since = std::time::Instant::now();
            let mut conn = loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                match listener.accept() {
                    Ok((c, _)) => break c,
                    Err(_) if since.elapsed() < NO_SOUND_AFTER => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        shared.queue.lock().unwrap().no_sound = true;
                        return;
                    }
                }
            };
            let _ = conn.set_nonblocking(false);
            let mut bytes = vec![0u8; zc_voice::FRAME * 4];
            loop {
                if !shared.wait_room(Queue::audio_end_us) {
                    return;
                }
                if conn.read_exact(&mut bytes).is_err() {
                    shared.queue.lock().unwrap().audio_done = true;
                    return;
                }
                let frame: Vec<f32> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                    .collect();
                shared.queue.lock().unwrap().audio.push_back(frame);
            }
        })
    };

    // The clock: sound goes out when due, the picture a little later so
    // the two are heard and seen together.
    let encoder = zc_voice::Encoder::new(zc_voice::Mode::Music, 2, 96_000).ok();
    let mut encoder = encoder;
    let mut seq = 0u32;
    let mut playing = false;
    let mut last = std::time::Instant::now();
    let started = std::time::Instant::now();
    let mut ended = false;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
        let now = std::time::Instant::now();
        let mut q = shared.queue.lock().unwrap();
        let pos = shared.pos_us.load(Ordering::Relaxed);
        let sound_gone = q.no_sound || q.audio_done || started.elapsed() > NO_SOUND_AFTER * 2;
        let video_ahead = q.video_end_us().saturating_sub(pos);
        let audio_ahead = q.audio_end_us().saturating_sub(pos);
        if !playing {
            // Enough picture waiting (and sound, if any), or the sound has
            // filled its room and must move on so ffmpeg is not held up.
            let enough_video = video_ahead >= START_US || q.video_done;
            let enough_audio = audio_ahead >= START_US || sound_gone;
            if (enough_video && enough_audio) || audio_ahead >= AHEAD_US - 100_000 {
                playing = true;
                last = now;
            } else {
                continue;
            }
        }
        let pos = pos + now.duration_since(last).as_micros() as u64;
        last = now;
        shared.pos_us.store(pos, Ordering::Relaxed);

        // Sound that is due. Sound that came too late to play in time is
        // dropped rather than rushed out in a burst.
        while q.audio_first * AUDIO_FRAME_US <= pos {
            let Some(frame) = q.audio.pop_front() else {
                break;
            };
            q.audio_first += 1;
            if q.audio_first * AUDIO_FRAME_US + 100_000 < pos {
                continue;
            }
            if let Some(Ok(packet)) = encoder.as_mut().map(|e| e.encode(&frame)) {
                on_packet(seq, packet);
                seq = seq.wrapping_add(1);
            }
        }
        // The newest picture that is due; older ones are skipped.
        let delay = u64::from(
            PICTURE_DELAY_MS
                .load(Ordering::Relaxed)
                .min(MAX_PICTURE_DELAY_MS),
        ) * 1000;
        let due = pos.saturating_sub(delay);
        let mut shown = None;
        while q.video_first * FRAME_US <= due {
            let Some(f) = q.video.pop_front() else {
                break;
            };
            q.video_first += 1;
            shown = Some(f);
        }
        if q.video.is_empty() && q.video_done {
            ended = true;
        }
        // Ran dry: wait for more rather than playing a frozen picture,
        // unless the sound is full and must keep going.
        if q.video.is_empty() && !q.video_done && audio_ahead < AHEAD_US - 100_000 {
            playing = false;
        }
        drop(q);
        if let Some(rgba) = shown {
            let _ = tx.try_send(Event::Frame(zc_video::Image {
                width: WIDTH,
                height: HEIGHT,
                rgba,
            }));
            repaint();
        }
        if ended {
            break;
        }
    }
    shared.stop.store(true, Ordering::Relaxed);
    let _ = video.join();
    let _ = audio.join();
    if ended {
        fail("the channel stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "#EXTM3U x-tvg-url=\"https://x/guide.xml\"\n\
#EXTINF:-1 tvg-id=\"a\" group-title=\"Animation\",Toon Time\n\
https://a.example/toon.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Cartoon Network HD\n\
https://a.example/cn.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Nickelodeon Latin\n\
https://a.example/nick.m3u8\n\
#EXTINF:-1 group-title=\"XXX;Animation\",Late Night\n\
https://a.example/late.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Skyline Kids, the best\n\
#EXTVLCOPT:http-user-agent=x\n\
https://a.example/skyline.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Sky Kids\n\
https://a.example/sky.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Geo Toons [Geo-blocked]\n\
https://a.example/geo.m3u8\n\
#EXTINF:-1 group-title=\"Animation\",Local File\n\
file:///c:/secret.mp4\n";

    #[test]
    fn animation_keeps_free_channels_and_drops_paid_and_adult_ones() {
        let names: Vec<String> = parse_m3u(SAMPLE, Source::Animation)
            .into_iter()
            .map(|c| c.name)
            .collect();
        // Skyline needs special headers (#EXTVLCOPT), so it goes too.
        assert_eq!(names, ["Toon Time"]);
    }

    #[test]
    fn kids_keeps_only_cartoons_and_drops_part_time_channels() {
        let text = "#EXTM3U\n\
#EXTINF:-1 group-title=\"Kids\",Pluto TV Retro Toons\nhttps://k/1.m3u8\n\
#EXTINF:-1 group-title=\"Kids\",Baby Songs\nhttps://k/2.m3u8\n\
#EXTINF:-1 group-title=\"Animation;Kids\",Story Time\nhttps://k/3.m3u8\n\
#EXTINF:-1 group-title=\"Kids\",Cartoon Classics [Not 24/7]\nhttps://k/4.m3u8\n\
#EXTINF:-1 group-title=\"Kids\",Nicktoons (United States)\nhttps://k/5.m3u8\n\
#EXTINF:-1 group-title=\"Kids\",Mr Bean Animated\nhttps://k/6.m3u8\n";
        let names: Vec<String> = parse_m3u(text, Source::Kids)
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(
            names,
            ["Pluto TV Retro Toons", "Story Time", "Mr Bean Animated"]
        );
    }

    /// The real lists, probed: what CH-down would pick from today.
    /// `cargo test --release -p zerocukru --lib live_cartoon_list -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_cartoon_list() {
        let t = std::time::Instant::now();
        let list = fetch_all().unwrap();
        println!("{} channels in {:?}", list.len(), t.elapsed());
        for c in &list {
            println!("  {}", c.name);
        }
        assert!(!list.is_empty());
    }

    /// Plays a real channel for 12 s: pictures and sound both arrive, at
    /// their own pace (25 a second and 50 a second) once started.
    /// `cargo test --release -p zerocukru --lib live_channel_plays -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_channel_plays() {
        // ZC_TV_URL tries one channel instead of the list.
        let list = match std::env::var("ZC_TV_URL") {
            Ok(url) => vec![Channel {
                name: "chosen".into(),
                url,
            }],
            Err(_) => fetch_all().unwrap(),
        };
        let packets = Arc::new(Mutex::new(Vec::<std::time::Instant>::new()));
        let mut played = false;
        for c in list.iter().take(3) {
            let p = packets.clone();
            p.lock().unwrap().clear();
            let tv = Tv::start(
                &c.url,
                || {},
                move |_, _| p.lock().unwrap().push(std::time::Instant::now()),
            );
            let start = std::time::Instant::now();
            let mut frames = Vec::new();
            let mut failed = None;
            while start.elapsed() < Duration::from_secs(20) {
                match tv.events.recv_timeout(Duration::from_millis(100)) {
                    Ok(Event::Frame(_)) => frames.push(std::time::Instant::now()),
                    Ok(Event::Failed(e)) => {
                        failed = Some(e);
                        break;
                    }
                    Err(_) => {}
                }
            }
            drop(tv);
            let sound = packets.lock().unwrap().clone();
            println!(
                "{}: {} pictures, {} sound packets, failed: {:?}",
                c.name,
                frames.len(),
                sound.len(),
                failed
            );
            if frames.len() < 50 || sound.len() < 100 {
                continue;
            }
            // Pace over the last 4 s: real time, not a rush.
            let rate = |t: &[std::time::Instant]| {
                let end = *t.last().unwrap();
                t.iter()
                    .filter(|x| end.duration_since(**x) < Duration::from_secs(4))
                    .count() as f32
                    / 4.0
            };
            let (fps, pps) = (rate(&frames), rate(&sound));
            println!("  {fps:.1} pictures/s, {pps:.1} sound packets/s");
            assert!((20.0..=30.0).contains(&fps), "{fps}");
            assert!((45.0..=55.0).contains(&pps), "{pps}");
            played = true;
            break;
        }
        assert!(played, "none of the first three channels played");
    }

    /// Every channel on today's list, played until its first pictures and
    /// sound (or [`FIRST_FRAME`] passes): which ones work.
    /// `cargo test --release -p zerocukru --lib live_every_channel -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_every_channel() {
        let list = fetch_all().unwrap();
        let mut bad = Vec::new();
        for c in &list {
            let sound = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let s = sound.clone();
            let tv = Tv::start(
                &c.url,
                || {},
                move |_, _| {
                    s.fetch_add(1, Ordering::Relaxed);
                },
            );
            let start = std::time::Instant::now();
            let (mut frames, mut failed) = (0, None);
            while start.elapsed() < FIRST_FRAME
                && (frames < 25 || sound.load(Ordering::Relaxed) < 50)
            {
                match tv.events.recv_timeout(Duration::from_millis(100)) {
                    Ok(Event::Frame(_)) => frames += 1,
                    Ok(Event::Failed(e)) => {
                        failed = Some(e);
                        break;
                    }
                    Err(_) => {}
                }
            }
            let sound = sound.load(Ordering::Relaxed);
            let ok = frames >= 25 && sound >= 50;
            println!(
                "{} {:<40} {:>3} pictures {:>3} sound  {:.1}s {}",
                if ok { "OK  " } else { "BAD " },
                c.name,
                frames,
                sound,
                start.elapsed().as_secs_f32(),
                failed.unwrap_or_default()
            );
            if !ok {
                bad.push(c.name.clone());
            }
        }
        println!("{} of {} play", list.len() - bad.len(), list.len());
        assert!(bad.is_empty(), "{bad:?}");
    }

    #[test]
    fn the_fastest_channels_are_kept_first() {
        let mut timed: Vec<(Duration, Channel)> = list(KEEP_BEST + 5)
            .into_iter()
            .enumerate()
            .map(|(i, c)| (Duration::from_millis(((i * 37) % 50) as u64 * 10), c))
            .collect();
        rank(&mut timed);
        assert_eq!(timed.len(), KEEP_BEST);
        assert!(timed.windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!(timed[0].0, Duration::ZERO);
    }

    #[test]
    fn playlist_addresses_are_joined_like_a_player_does() {
        let base = "https://cdn.example/live/master.m3u8?token=1";
        assert_eq!(
            join_url(base, "hd/index.m3u8"),
            "https://cdn.example/live/hd/index.m3u8"
        );
        assert_eq!(join_url(base, "/seg/1.ts"), "https://cdn.example/seg/1.ts");
        assert_eq!(
            join_url(base, "https://other.example/a.ts"),
            "https://other.example/a.ts"
        );
        let master = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2\nhigh.m3u8\n";
        assert_eq!(
            first_uri_after(master, "#EXT-X-STREAM-INF").as_deref(),
            Some("low.m3u8")
        );
    }

    #[test]
    fn a_login_page_is_not_video() {
        assert!(is_media(&[0x47, 0x40, 0x11, 0x10]));
        assert!(!is_media(b"  <!DOCTYPE html><title>Sign in</title>"));
        assert!(!is_media(b"{\"error\":\"unauthorized\"}"));
        assert!(!is_media(b""));
    }

    #[test]
    fn one_show_never_fills_the_list() {
        let names = [
            "South Park: Stan Collection",
            "South Park Armageddon DK",
            "South Park",
            "Pluto TV Anime",
            "Pluto TV Retro Toons GB",
            "Naruto (1080p)",
        ];
        let mut timed: Vec<(Duration, Channel)> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let c = Channel {
                    name: n.to_string(),
                    url: format!("https://x/{i}"),
                };
                (Duration::from_millis(i as u64), c)
            })
            .collect();
        rank(&mut timed);
        let kept: Vec<&str> = timed.iter().map(|(_, c)| c.name.as_str()).collect();
        assert_eq!(
            kept,
            [
                "South Park: Stan Collection",
                "South Park Armageddon DK",
                "Pluto TV Anime",
                "Pluto TV Retro Toons GB",
                "Naruto (1080p)"
            ]
        );
    }

    fn list(n: usize) -> Vec<Channel> {
        (0..n)
            .map(|i| Channel {
                name: format!("c{i}"),
                url: format!("https://x/{i}"),
            })
            .collect()
    }

    #[test]
    fn the_picker_never_repeats_the_last_five() {
        let l = list(8);
        let mut p = Picker::new(12345);
        let mut seen: Vec<usize> = Vec::new();
        for _ in 0..200 {
            let i = p.pick(&l).unwrap();
            assert!(
                !seen.iter().rev().take(5).any(|s| *s == i),
                "{i} came again within five picks: {seen:?}"
            );
            seen.push(i);
        }
        // A short list still works, just not the same one twice running.
        let l = list(2);
        let mut p = Picker::new(7);
        let mut last = p.pick(&l).unwrap();
        for _ in 0..20 {
            let i = p.pick(&l).unwrap();
            assert_ne!(i, last);
            last = i;
        }
        assert!(p.pick(&[]).is_none());
    }

    #[test]
    fn channel_up_goes_round_the_streams_in_order() {
        let order: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(next_stream(&order, None, 1), Some(0));
        assert_eq!(next_stream(&order, Some("a"), 1), Some(1));
        assert_eq!(next_stream(&order, Some("c"), 1), Some(0), "wraps");
        assert_eq!(next_stream(&order, Some("a"), -1), Some(2));
        assert_eq!(next_stream(&order, Some("gone"), 1), Some(0));
        assert_eq!(next_stream(&[], Some("a"), 1), None);
    }

    #[test]
    fn only_channels_on_the_english_list_are_kept() {
        let english = urls(
            "#EXTM3U\n#EXTINF:-1,Toons\nhttps://a.example/toons.m3u8\n\
             #EXTINF:-1,News\nhttps://a.example/news.m3u8\n",
        );
        let list = parse_m3u(
            "#EXTM3U\n#EXTINF:-1 group-title=\"Animation\",Toons\nhttps://a.example/toons.m3u8\n\
             #EXTINF:-1 group-title=\"Animation\",Dibujos\nhttps://b.example/dibujos.m3u8\n",
            Source::Animation,
        );
        let kept: Vec<_> = list
            .into_iter()
            .filter(|c| english.contains(&c.url))
            .map(|c| c.name)
            .collect();
        assert_eq!(kept, ["Toons"]);
    }

    #[test]
    fn the_saved_list_round_trips() {
        let l = list(3);
        assert_eq!(deserialize(&serialize(&l)), l);
    }
}
