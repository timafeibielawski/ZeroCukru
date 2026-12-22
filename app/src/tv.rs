//! Random internet TV for the remote's CH-down key: free public English
//! cartoon channels from iptv-org's category playlists, the best-connected
//! ones only, played on this PC only (nothing goes to the call). ffmpeg
//! decodes the picture and the sound.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// How long the saved channel list is trusted.
pub const CACHE_AGE: Duration = Duration::from_secs(24 * 3600);
/// Give a channel this long to show a first picture.
pub const FIRST_FRAME: Duration = Duration::from_secs(8);
/// Channels tried in a row before giving up.
pub const MAX_TRIES: u8 = 5;
/// The picture ffmpeg makes: other shapes get black bars inside it.
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 360;

// A new name for the cartoons-only list, so an older wider list is not used.
const CACHE_FILE: &str = "tv-cartoons-en.txt";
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
                    let ok = crate::update::run_curl(&["--max-time", &timeout, "-L", &c.url])
                        .is_ok_and(|body| body.starts_with(b"#EXTM3U"));
                    if ok {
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

fn quiet(mut cmd: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn ffmpeg(url: &str) -> Command {
    let mut cmd = quiet(Command::new("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        // The list is not trusted: web streams only, never a local file.
        .args(["-protocol_whitelist", "http,https,tcp,tls,crypto"])
        .args(["-rw_timeout", "10000000", "-re", "-i"])
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

impl Tv {
    /// `on_packet(seq, opus)` gets the sound as 20 ms Opus packets;
    /// `repaint` is called when a picture arrives.
    pub fn start(
        url: &str,
        repaint: impl Fn() + Send + Sync + 'static,
        mut on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
    ) -> Tv {
        let stop = Arc::new(AtomicBool::new(false));
        let children: Arc<Mutex<Vec<Child>>> = Arc::new(Mutex::new(Vec::new()));
        let (tx, events) = sync_channel(2);

        // Picture.
        {
            let (stop, children, url) = (stop.clone(), children.clone(), url.to_string());
            let _ = std::thread::Builder::new()
                .name("zc-tv-video".into())
                .spawn(move || {
                    let mut cmd = ffmpeg(&url);
                    cmd.args(["-an", "-vf"])
                        .arg(format!(
                            "scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease,\
                             pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2:black,fps=25"
                        ))
                        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
                    run_video(cmd, &stop, &children, &tx, &repaint);
                });
        }
        // Sound.
        {
            let (stop, children, url) = (stop.clone(), children.clone(), url.to_string());
            let _ = std::thread::Builder::new()
                .name("zc-tv-audio".into())
                .spawn(move || {
                    let mut cmd = ffmpeg(&url);
                    cmd.args(["-vn", "-f", "s16le", "-ar", "48000", "-ac", "2", "pipe:1"]);
                    run_audio(cmd, &stop, &children, &mut on_packet);
                });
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

/// Starts `cmd` and hands its output pipe back, with the child kept where
/// `Tv::drop` can kill it.
fn launch(
    mut cmd: Command,
    stop: &AtomicBool,
    children: &Mutex<Vec<Child>>,
) -> Result<std::process::ChildStdout, String> {
    let mut child = cmd
        .spawn()
        .map_err(|_| "TV needs FFmpeg (ffmpeg) available in PATH.".to_string())?;
    let out = child.stdout.take().ok_or("no output from ffmpeg")?;
    let mut kids = children.lock().unwrap();
    if stop.load(Ordering::Relaxed) {
        let _ = child.kill();
        let _ = child.wait();
        return Err("stopped".into());
    }
    kids.push(child);
    Ok(out)
}

fn run_video(
    cmd: Command,
    stop: &AtomicBool,
    children: &Mutex<Vec<Child>>,
    tx: &SyncSender<Event>,
    repaint: &(impl Fn() + ?Sized),
) {
    let mut out = match launch(cmd, stop, children) {
        Ok(o) => o,
        Err(e) => {
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Event::Failed(e));
                repaint();
            }
            return;
        }
    };
    let len = WIDTH * HEIGHT * 4;
    loop {
        let mut rgba = vec![0u8; len];
        if out.read_exact(&mut rgba).is_err() {
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Event::Failed("the channel stopped".into()));
                repaint();
            }
            return;
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // A full queue means the window is behind: drop this picture.
        let _ = tx.try_send(Event::Frame(zc_video::Image {
            width: WIDTH,
            height: HEIGHT,
            rgba,
        }));
        repaint();
    }
}

fn run_audio(
    cmd: Command,
    stop: &AtomicBool,
    children: &Mutex<Vec<Child>>,
    on_packet: &mut impl FnMut(u32, Vec<u8>),
) {
    let Ok(mut out) = launch(cmd, stop, children) else {
        return;
    };
    let Ok(mut encoder) = zc_voice::Encoder::new(zc_voice::Mode::Music, 2, 96_000) else {
        return;
    };
    let mut bytes = vec![0u8; zc_voice::FRAME * 4];
    let mut seq = 0u32;
    while out.read_exact(&mut bytes).is_ok() && !stop.load(Ordering::Relaxed) {
        let frame: Vec<f32> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
            .collect();
        if let Ok(packet) = encoder.encode(&frame) {
            on_packet(seq, packet);
            seq = seq.wrapping_add(1);
        }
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
        assert_eq!(names, ["Toon Time", "Skyline Kids, the best"]);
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
