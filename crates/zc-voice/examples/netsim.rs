//! Compares ways of sending voice over simulated links.
//! `cargo run --release -p zc-voice --example netsim`

use zc_voice::JitterConfig;
use zc_voice::sim::{self, Approach, Link};

fn main() {
    let seconds = 120;
    let seeds = 3;
    let signal = sim::speech(seconds * 50);
    let adaptive = JitterConfig::default();
    let old_jitter = JitterConfig {
        adaptive: false,
        wait_for_late: false,
        ..JitterConfig::default()
    };
    let approaches = [
        Approach {
            name: "0.2.0 (fixed 40ms, 24k)",
            bitrate: 24_000,
            fec: true,
            fec_loss: 10,
            redundancy: 0,
            dred: 0,
            jitter: old_jitter,
        },
        Approach {
            name: "0.2.1 (adaptive, 40k)",
            bitrate: 40_000,
            fec: true,
            fec_loss: 10,
            redundancy: 0,
            dred: 0,
            jitter: adaptive,
        },
        Approach {
            name: "FEC off",
            bitrate: 40_000,
            fec: false,
            fec_loss: 0,
            redundancy: 0,
            dred: 0,
            jitter: adaptive,
        },
        Approach {
            name: "FEC planned for 25%",
            bitrate: 40_000,
            fec: true,
            fec_loss: 25,
            redundancy: 0,
            dred: 0,
            jitter: adaptive,
        },
        Approach {
            name: "RED x1 + FEC",
            bitrate: 32_000,
            fec: true,
            fec_loss: 10,
            redundancy: 1,
            dred: 0,
            jitter: adaptive,
        },
        Approach {
            name: "RED x2 + FEC",
            bitrate: 28_000,
            fec: true,
            fec_loss: 10,
            redundancy: 2,
            dred: 0,
            jitter: adaptive,
        },
        Approach {
            name: "adaptive, margin 20ms",
            bitrate: 40_000,
            fec: true,
            fec_loss: 10,
            redundancy: 0,
            dred: 0,
            jitter: JitterConfig {
                margin_ms: 20.0,
                ..adaptive
            },
        },
    ];
    // Buffer tuning, all with one redundant copy and FEC.
    let red1 = |name, jitter| Approach {
        name,
        bitrate: 32_000,
        fec: true,
        fec_loss: 10,
        redundancy: 1,
        dred: 0,
        jitter,
    };
    let tuning = [
        red1("tune: slack 2, decay .9985", adaptive),
        red1(
            "tune: slack 1, decay .996",
            JitterConfig {
                drain_slack: 1,
                peak_decay: 0.996,
                ..adaptive
            },
        ),
        red1(
            "tune: slack 0, decay .995",
            JitterConfig {
                drain_slack: 0,
                peak_decay: 0.995,
                ..adaptive
            },
        ),
        red1(
            "tune: slack 0, decay .99, margin 5",
            JitterConfig {
                drain_slack: 0,
                peak_decay: 0.99,
                margin_ms: 5.0,
                ..adaptive
            },
        ),
        red1(
            "tune: slack 1, decay .995, min 1",
            JitterConfig {
                drain_slack: 1,
                peak_decay: 0.995,
                min_frames: 1,
                ..adaptive
            },
        ),
    ];
    let approaches: Vec<Approach> = approaches.into_iter().chain(tuning).collect();
    let only: Option<String> = std::env::args().nth(1);
    for approach in &approaches {
        if only.as_deref().is_some_and(|o| !approach.name.contains(o)) {
            continue;
        }
        let packets = sim::encode(approach, &signal).expect("encoder");
        println!("\n== {} ==", approach.name);
        println!(
            "{:<12} {:>8} {:>8} {:>10} {:>9} {:>9} {:>7}",
            "link", "quality", "guessed", "breaks/min", "delay", "p95", "kbit/s"
        );
        for link in Link::presets() {
            let r = sim::average(&link, approach, &packets, seeds);
            println!(
                "{:<12} {:>6.1}dB {:>7.2}% {:>10.1} {:>7.0}ms {:>7.0}ms {:>7.1}",
                link.name, r.quality, r.guessed, r.breaks_per_min, r.delay_avg, r.delay_p95, r.kbps
            );
        }
    }
}
