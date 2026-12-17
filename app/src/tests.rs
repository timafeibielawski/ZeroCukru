//! End-to-end: real peers in one process, talking over local QUIC.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use zc_core::Identity;

use crate::app::App;
use crate::store;

struct Peer {
    app: Arc<Mutex<App>>,
    out: mpsc::UnboundedReceiver<String>,
    dir: tempfile::TempDir,
}

async fn start(dir: tempfile::TempDir, unlocked: store::Unlocked) -> Peer {
    let config = zc_net::Config { use_relays: false };
    let (app, streams) = App::open(dir.path(), unlocked, config).await.unwrap();
    let crate::app::Streams {
        mut events,
        mut media,
        mut internal,
    } = streams;
    let app = Arc::new(Mutex::new(app));
    let (tx, out) = mpsc::unbounded_channel();
    let driver = app.clone();
    tokio::spawn(async move {
        loop {
            let lines = tokio::select! {
                Some(ev) = events.recv() => driver.lock().await.handle(ev),
                Some(ev) = internal.recv() => driver.lock().await.internal_event(ev),
                Some(m) = media.recv() => {
                    driver.lock().await.media_event(m);
                    continue;
                }
                else => break,
            };
            for l in lines.unwrap_or_else(|e| vec![format!("! {e}")]) {
                let _ = tx.send(l);
            }
        }
    });
    Peer { app, out, dir }
}

async fn peer() -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let unlocked = store::create(dir.path(), "pw", Identity::generate().unwrap()).unwrap();
    start(dir, unlocked).await
}

/// Restarts a peer that was already shut down, from its saved profile.
async fn reopen(p: Peer) -> Peer {
    let dir = p.dir;
    let unlocked = store::unlock(dir.path(), "pw").unwrap();
    let p = start(dir, unlocked).await;
    p.app.lock().await.startup_sync().unwrap();
    p
}

impl Peer {
    async fn cmd(&self, line: &str) -> Vec<String> {
        self.app.lock().await.command(line).await.unwrap()
    }

    async fn cmd_err(&self, line: &str) -> String {
        self.app
            .lock()
            .await
            .command(line)
            .await
            .expect_err("command should fail")
            .to_string()
    }

    /// Waits for an output line containing `needle`.
    async fn expect(&mut self, needle: &str) -> String {
        let mut seen = vec![];
        let wait = async {
            loop {
                let line = self.out.recv().await.expect("peer stopped");
                if line.contains(needle) {
                    return line;
                }
                seen.push(line);
            }
        };
        match tokio::time::timeout(Duration::from_secs(15), wait).await {
            Ok(line) => line,
            Err(_) => panic!("timed out waiting for {needle:?}; saw {seen:#?}"),
        }
    }
}

impl Peer {
    /// Waits until the window's view of the app satisfies `ok`.
    async fn until(&self, what: &str, ok: impl Fn(&crate::app::Snapshot) -> bool) {
        for _ in 0..150 {
            if ok(&self.app.lock().await.snapshot()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting until {what}");
    }
}

fn ticket(lines: &[String]) -> String {
    lines
        .iter()
        .flat_map(|l| l.lines())
        .find(|l| l.starts_with("zc1"))
        .expect("no ticket in output")
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_vote_chat_and_catch_up() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    let carol = peer().await;

    // A solo creator's invite passes immediately.
    alice.cmd("/create friends").await;
    let t1 = ticket(&alice.cmd("/invite").await);
    assert!(bob.cmd(&format!("/join {t1}")).await[0].contains("Joined \"friends\" with 2 members"));
    alice.expect("joined \"friends\"").await;

    bob.cmd("hello alice").await;
    alice.expect("hello alice").await;
    alice.cmd("hi bob").await;
    bob.expect("hi bob").await;

    // Tickets are single-use.
    assert!(
        carol
            .cmd_err(&format!("/join {t1}"))
            .await
            .contains("already used")
    );

    // With two members, an invite needs both votes.
    let out = alice.cmd("/invite").await;
    assert!(out[0].contains("needs a majority vote"), "{out:?}");
    bob.expect("proposes to invite").await;
    bob.cmd("/vote 1 yes").await;
    let approved = alice.expect("Invite approved").await;
    let t2 = approved
        .lines()
        .find(|l| l.starts_with("zc1"))
        .unwrap()
        .to_string();

    assert!(carol.cmd(&format!("/join {t2}")).await[0].contains("with 3 members"));
    bob.expect("joined \"friends\"").await;
    carol.cmd("hey both").await;
    alice.expect("hey both").await;
    bob.expect("hey both").await;

    // History rule: Carol can't see messages from before she joined.
    let history = carol.cmd("/history").await.join("\n");
    assert!(!history.contains("hello alice"), "{history}");
    assert!(history.contains("hey both"));

    // Bob goes offline, misses a message, and catches up on restart.
    bob.app.lock().await.shutdown().await;
    alice.cmd("while you were away").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut bob = reopen(bob).await;
    bob.expect("while you were away").await;
    let history = bob.cmd("/history").await.join("\n");
    assert!(history.contains("hello alice"), "history survives restart");
}

#[tokio::test(flavor = "multi_thread")]
async fn names_and_file_download() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    alice.cmd("/name Alice").await;
    alice.cmd("/create crew").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"crew\"").await;
    bob.cmd("/name Bob").await;

    // Names travel as signals; chat shows them instead of key prefixes.
    bob.until("Bob knows Alice's name", |s| {
        s.members.iter().any(|m| m.name == "Alice")
    })
    .await;
    alice.cmd("hello").await;
    bob.expect("<Alice> hello").await;

    let file = alice.dir.path().join("notes.txt");
    std::fs::write(&file, b"meet at eight").unwrap();
    alice.cmd(&format!("/file {}", file.display())).await;
    let line = bob.expect("/download ").await;
    let id = line.rsplit(' ').next().unwrap().to_string();
    let snap = bob.app.lock().await.snapshot();
    let shared = snap.messages.iter().find_map(|m| m.file.clone()).unwrap();
    assert_eq!(shared.state, crate::app::FileState::Available);

    bob.cmd(&format!("/download {id}")).await;
    bob.expect("Download finished").await;
    alice.expect("Sent \"notes.txt\" to Bob").await;
    let snap = bob.app.lock().await.snapshot();
    let shared = snap.messages.iter().find_map(|m| m.file.clone()).unwrap();
    assert_eq!(shared.state, crate::app::FileState::Ready);
    assert!(snap.members.iter().any(|m| m.name == "Alice" && !m.me));
    alice
        .until("Alice knows Bob's name", |s| {
            s.members.iter().any(|m| m.name == "Bob" && !m.me)
        })
        .await;
}
