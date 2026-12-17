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
    let (app, mut events) = App::open(dir.path(), unlocked, config).await.unwrap();
    let app = Arc::new(Mutex::new(app));
    let (tx, out) = mpsc::unbounded_channel();
    let driver = app.clone();
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            let lines = driver
                .lock()
                .await
                .handle(ev)
                .unwrap_or_else(|e| vec![format!("! {e}")]);
            for l in lines {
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
        let wait = async {
            loop {
                let line = self.out.recv().await.expect("peer stopped");
                if line.contains(needle) {
                    return line;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), wait)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {needle:?}"))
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
