//! Measures the real transport between two nodes on this PC (direct, no
//! relays): voice-sized datagram round trips, alone and while video frames
//! stream at full speed, and how fast frames get through.
//! `cargo run --release -p zc-net --example linktest`

use std::time::{Duration, Instant};

use bytes::Bytes;
use zc_core::Identity;
use zc_net::{Config, Event, Media, Node};

fn pct(v: &mut [f64], p: usize) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v.get((v.len() * p / 100).min(v.len().saturating_sub(1)))
        .copied()
        .unwrap_or(f64::NAN)
}

#[tokio::main]
async fn main() {
    let start = Instant::now();
    let now_us = move || start.elapsed().as_micros() as u64;
    let spawn = || async {
        let id = Identity::generate().unwrap();
        Node::spawn(
            &id.secret(),
            Config {
                use_relays: false,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    };
    let a = spawn().await;
    let b = spawn().await;
    let (an, bn) = (a.node.clone(), b.node.clone());
    an.allow(bn.peer_id());
    bn.allow(an.peer_id());
    let mut b_events = b.events;
    an.send_via(bn.peer_id(), Some(&bn.addr_bytes()), b"hi")
        .await
        .unwrap();
    while !matches!(
        b_events.recv().await.expect("a message"),
        Event::Message { .. }
    ) {}

    // B echoes datagrams and stamps frames' arrival.
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, usize)>();
    let mut b_media = b.media;
    let echo = bn.clone();
    let a_id = an.peer_id();
    tokio::spawn(async move {
        while let Some(m) = b_media.recv().await {
            match m {
                Media::Datagram { data, .. } => echo.send_datagram(a_id, data),
                Media::Frame { data, .. } => {
                    let sent = u64::from_le_bytes(data[..8].try_into().unwrap());
                    let _ = frame_tx.send((now_us() - sent, data.len()));
                }
                _ => {}
            }
        }
    });
    let mut a_media = a.media;
    let (rtt_tx, mut rtt_rx) = tokio::sync::mpsc::unbounded_channel::<f64>();
    tokio::spawn(async move {
        while let Some(m) = a_media.recv().await {
            if let Media::Datagram { data, .. } = m {
                let sent = u64::from_le_bytes(data[..8].try_into().unwrap());
                let _ = rtt_tx.send((now_us() - sent) as f64 / 1000.0);
            }
        }
    });

    // Warm up.
    for _ in 0..20 {
        an.send_datagram(bn.peer_id(), Bytes::from(now_us().to_le_bytes().to_vec()));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    while rtt_rx.try_recv().is_ok() {}

    let voice = |label: &'static str, an: Node, bpeer| async move {
        let mut sent = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        for _ in 0..250 {
            tick.tick().await;
            let mut p = now_us().to_le_bytes().to_vec();
            p.resize(120, 0); // a voice packet with its header
            an.send_datagram(bpeer, Bytes::from(p));
            sent += 1;
        }
        (label, sent)
    };

    // 1. Voice alone.
    let (label, sent) = voice("voice alone", an.clone(), bn.peer_id()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut rtts: Vec<f64> = std::iter::from_fn(|| rtt_rx.try_recv().ok()).collect();
    println!(
        "{label:<28} rtt p50 {:6.2} ms  p99 {:6.2} ms  lost {:5.1}%",
        pct(&mut rtts, 50),
        pct(&mut rtts, 99),
        100.0 * (sent - rtts.len()) as f64 / sent as f64
    );

    // 2. Voice while 1080p60 video streams (60 KB frames = 29 Mbit/s, a
    // keyframe-heavy worst case), one frame per QUIC stream.
    for (name, frame_size, fps) in [
        ("voice + 1080p60 (7 Mbit/s)", 14_600usize, 60u64),
        ("voice + 1080p60 (29 Mbit/s)", 60_000, 60),
        ("voice + 150 KB keyframes x10/s", 150_000, 10),
    ] {
        let video = {
            let an = an.clone();
            let bpeer = bn.peer_id();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(1000 / fps));
                let stop = Instant::now() + Duration::from_secs(5);
                let mut sent = 0;
                while Instant::now() < stop {
                    tick.tick().await;
                    let mut f = now_us().to_le_bytes().to_vec();
                    f.resize(frame_size, 1);
                    let an = an.clone();
                    tokio::spawn(async move {
                        let _ = an.send_frame(bpeer, &f).await;
                    });
                    sent += 1;
                }
                sent
            })
        };
        let (_, vsent) = voice(name, an.clone(), bn.peer_id()).await;
        let frames_sent = video.await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut rtts: Vec<f64> = std::iter::from_fn(|| rtt_rx.try_recv().ok()).collect();
        let frames: Vec<(u64, usize)> = std::iter::from_fn(|| frame_rx.try_recv().ok()).collect();
        let mut lat: Vec<f64> = frames.iter().map(|f| f.0 as f64 / 1000.0).collect();
        let mbit = frames.iter().map(|f| f.1).sum::<usize>() as f64 * 8.0 / 5.0 / 1e6;
        println!(
            "{name:<28} rtt p50 {:6.2} ms  p99 {:6.2} ms  lost {:5.1}%  | frames {}/{} p50 {:6.1} ms p99 {:6.1} ms {:5.1} Mbit/s",
            pct(&mut rtts, 50),
            pct(&mut rtts, 99),
            100.0 * vsent.saturating_sub(rtts.len()) as f64 / vsent as f64,
            frames.len(),
            frames_sent,
            pct(&mut lat, 50),
            pct(&mut lat, 99),
            mbit
        );
    }
    an.shutdown().await;
    bn.shutdown().await;
}
