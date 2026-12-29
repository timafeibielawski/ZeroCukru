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
    driver: tokio::task::JoinHandle<()>,
}

async fn start(dir: tempfile::TempDir, unlocked: store::Unlocked) -> Peer {
    start_on(dir, unlocked, None).await
}

async fn start_on(
    dir: tempfile::TempDir,
    unlocked: store::Unlocked,
    bind_only: Option<std::net::SocketAddr>,
) -> Peer {
    let config = zc_net::Config {
        use_relays: false,
        bind_only,
        ..Default::default()
    };
    start_with(dir, unlocked, config).await
}

async fn start_with(
    dir: tempfile::TempDir,
    unlocked: store::Unlocked,
    config: zc_net::Config,
) -> Peer {
    let (app, streams) = App::open(dir.path(), unlocked, config).await.unwrap();
    let crate::app::Streams {
        mut events,
        mut media,
        mut internal,
    } = streams;
    let app = Arc::new(Mutex::new(app));
    let (tx, out) = mpsc::unbounded_channel();
    let driver = app.clone();
    let driver_task = tokio::spawn(async move {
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
    Peer {
        app,
        out,
        dir,
        driver: driver_task,
    }
}

async fn peer() -> Peer {
    peer_on(None).await
}

async fn peer_on(bind_only: Option<std::net::SocketAddr>) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let unlocked = store::create(dir.path(), "pw", Identity::generate().unwrap()).unwrap();
    start_on(dir, unlocked, bind_only).await
}

/// Restarts a peer that was already shut down, from its saved profile.
async fn reopen(p: Peer) -> Peer {
    let Peer {
        app, dir, driver, ..
    } = p;
    // The driver and the app keep each other alive; stop the driver so the
    // old node (and its port) really goes away, as when a process exits.
    driver.abort();
    let _ = driver.await;
    drop(app);
    tokio::time::sleep(Duration::from_millis(200)).await;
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

#[test]
fn invites_are_found_in_messages() {
    use crate::app::find_invite;
    let code = zc_core::code::generate().unwrap();
    let ticket = format!("zc1{}", "aB3_-".repeat(60));
    for t in [
        code.clone(),
        format!("  {}\n", code.to_lowercase()),
        format!("Join my group with this code: {code}\nGet it: https://github.com/a/b-c"),
        format!("({code})."),
    ] {
        assert_eq!(find_invite(&t).as_ref(), Some(&code), "{t}");
    }
    for t in [ticket.clone(), format!("here:\n{ticket}\nsee you")] {
        assert_eq!(find_invite(&t).as_ref(), Some(&ticket));
    }
    for t in ["", "hello", "zc1short", "https://example.com/zc1-abcd-efgh"] {
        assert_eq!(find_invite(t), None, "{t}");
    }
}

/// On the real internet: a friend joins with nothing but the short code,
/// also after the inviter restarted; it opens once.
/// `cargo test -p zerocukru --lib joined_by_a_short_code -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn joined_by_a_short_code() {
    async fn online(dir: tempfile::TempDir, new: bool) -> Peer {
        let unlocked = if new {
            store::create(dir.path(), "pw", Identity::generate().unwrap()).unwrap()
        } else {
            store::unlock(dir.path(), "pw").unwrap()
        };
        start_with(dir, unlocked, zc_net::Config::default()).await
    }
    let fresh = || online(tempfile::tempdir().unwrap(), true);
    let (alice, bob, carol) = tokio::join!(fresh(), fresh(), fresh());
    alice.cmd("/create pals").await;
    let mut codes = vec![];
    for _ in 0..2 {
        let lines = alice.cmd("/invite").await.join("\n");
        codes.push(lines.lines().find_map(zc_core::code::parse).unwrap());
    }
    println!("{codes:?}");
    let t = std::time::Instant::now();
    let said = bob.cmd(&format!("/join {}", codes[0].to_lowercase())).await;
    assert!(said[0].contains("Joined \"pals\""), "{said:?}");
    println!("joined after {:?}", t.elapsed());
    let err = carol.cmd_err(&format!("/join {}", codes[0])).await;
    assert!(err.contains("already used"), "{err}");
    let nobodys = zc_core::code::generate().unwrap();
    let err = carol.cmd_err(&format!("/join {nobodys}")).await;
    assert!(err.contains("No invite under that code"), "{err}");

    let Peer {
        app, dir, driver, ..
    } = alice;
    app.lock().await.flush_saves();
    let node = app.lock().await.test_parts().1;
    node.shutdown().await;
    driver.abort();
    let _ = driver.await;
    drop(app);
    let alice = online(dir, false).await;
    // The used code is gone, the other one still opens.
    assert_eq!(alice.app.lock().await.open_codes(), codes[1..]);
    let t = std::time::Instant::now();
    let said = carol.cmd(&format!("/join {}", codes[1])).await;
    assert!(said[0].contains("Joined \"pals\""), "{said:?}");
    println!("after a restart: joined after {:?}", t.elapsed());
}

/// Both members restart (new processes, no relays or lookups): they still
/// find each other, because each keeps its port and saves where the other
/// last reached it from.
#[tokio::test(flavor = "multi_thread")]
async fn both_restart_and_still_meet() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    alice.cmd("/create pair").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"pair\"").await;
    bob.cmd("first").await;
    alice.expect("first").await;
    alice.cmd("second").await;
    bob.expect("second").await;

    alice.app.lock().await.shutdown().await;
    bob.app.lock().await.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = std::fs::read_to_string(alice.dir.path().join(crate::app::PORT_FILE)).unwrap();
    let mut alice = reopen(alice).await;
    let mut bob = reopen(bob).await;
    let after = alice.app.lock().await.node_port();
    assert_eq!(after, before.trim().parse().ok(), "kept its port");
    alice.cmd("after both restarted").await;
    bob.expect("after both restarted").await;
    bob.cmd("and back").await;
    alice.expect("and back").await;
}

/// The app opens on the group and channel that were open last, in every
/// group, and copes with ones that are gone.
#[tokio::test(flavor = "multi_thread")]
async fn it_opens_where_it_was_left() {
    let open = |s: &crate::app::Snapshot| {
        let channel = s.channels.iter().find(|c| c.current).unwrap();
        (
            s.groups[s.current.unwrap()].name.clone(),
            channel.name.clone(),
        )
    };
    let is = |g: &str, c: &str| (g.to_string(), c.to_string());
    let alice = peer().await;
    for g in ["one", "two"] {
        alice.cmd(&format!("/create {g}")).await;
        alice.cmd("/channel new games").await;
        alice.cmd("/channel new music").await;
    }
    let number = |s: &crate::app::Snapshot, name: &str| {
        s.groups.iter().position(|g| g.name == name).unwrap() + 1
    };
    let snap = alice.app.lock().await.snapshot();
    let (one, two) = (number(&snap, "one"), number(&snap, "two"));

    // Whichever group comes first in the list, both are tried.
    let mut alice = alice;
    for (last, other, name) in [(one, two, "one"), (two, one, "two")] {
        alice.cmd(&format!("/use {other}")).await;
        alice.cmd("/channel 2").await;
        alice.cmd(&format!("/use {last}")).await;
        alice.cmd("/channel 3").await;
        // As in a crash: nothing is said or done on the way out.
        alice = reopen(alice).await;
        let snap = alice.app.lock().await.snapshot();
        assert_eq!(open(&snap), is(name, "music"));
        alice.cmd(&format!("/use {other}")).await;
        let snap = alice.app.lock().await.snapshot();
        assert_eq!(open(&snap).1, "games", "the other group's own channel");
    }

    // The open channel is deleted: back to general, also after a restart.
    alice.cmd("/channel delete").await;
    let alice = reopen(alice).await;
    let snap = alice.app.lock().await.snapshot();
    assert_eq!(open(&snap), is("one", "general"));
    // The open group is left: the other one, on its channel.
    alice.cmd("/leavegroup").await;
    let alice = reopen(alice).await;
    let snap = alice.app.lock().await.snapshot();
    assert_eq!(open(&snap), is("two", "music"));
}

#[tokio::test(flavor = "multi_thread")]
async fn channels_admins_and_deleting_a_group() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    alice.cmd("/create club").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"club\"").await;

    // The admin's channel passes at once, for everyone.
    let out = alice.cmd("/channel new Board Games").await;
    assert!(
        out.iter().any(|l| l.contains("#board-games created")),
        "{out:?}"
    );
    bob.expect("#board-games created").await;
    let names = |s: &crate::app::Snapshot| {
        s.channels
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>()
    };
    bob.until("bob sees both channels", |s| {
        names(s) == ["general", "board-games"]
    })
    .await;

    // Messages stay in their channel.
    bob.cmd("/channel 2").await;
    bob.cmd("gg").await;
    alice.expect("gg").await;
    alice
        .until("gg is not in #general", |s| {
            !s.messages.iter().any(|m| m.text == "gg")
        })
        .await;
    alice.cmd("/channel 2").await;
    alice
        .until("gg is in #board-games", |s| {
            s.messages.iter().any(|m| m.text == "gg")
        })
        .await;

    // A plain member can't change channels; the admin can.
    let err = bob.cmd_err("/channel rename arcade").await;
    assert!(err.contains("Only admins"), "{err}");
    alice.cmd("/channel rename arcade").await;
    bob.expect("#board-games is now #arcade").await;

    // Only admins rename the group; names stop at 10 characters.
    let err = bob.cmd_err("/renamegroup club").await;
    assert!(err.contains("Only admins"), "{err}");
    alice.cmd("/renamegroup night owls club").await;
    bob.until("group renamed", |s| {
        s.groups.iter().any(|g| g.name == "night owls")
    })
    .await;

    // Channels and admins survive a restart.
    alice.app.lock().await.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let alice = reopen(alice).await;
    alice
        .until("channels kept", |s| {
            names(s) == ["general", "arcade"] && s.admin
        })
        .await;

    // Alice makes Bob an admin. He still can't delete the group or take
    // her admin away: she created it.
    let bob_id = bob.app.lock().await.peer_id().short();
    let alice_id = alice.app.lock().await.peer_id().short();
    alice.cmd(&format!("/admin {bob_id} on")).await;
    bob.expect("is now an admin").await;
    let err = bob.cmd_err("/deletegroup").await;
    assert!(err.contains("created the group"), "{err}");
    let err = bob.cmd_err(&format!("/admin {alice_id} off")).await;
    assert!(err.contains("creator"), "{err}");
    bob.until("bob is admin", |s| s.admin && !s.creator).await;
    let out = alice.cmd("/deletegroup").await;
    assert!(
        out.iter().any(|l| l.contains("deleted by its creator")),
        "{out:?}"
    );
    bob.expect("deleted by its creator").await;
    bob.until("group gone", |s| s.groups.is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_a_group_takes_only_you_out() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create club").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"club\"").await;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    bob.until("bob sees three", |s| s.members.len() == 3).await;

    let out = carol.cmd("/leavegroup").await;
    assert!(
        out.iter().any(|l| l.contains("You left \"club\"")),
        "{out:?}"
    );
    carol
        .until("carol has no group", |s| s.groups.is_empty())
        .await;
    // From Carol herself, or from Bob's removal of her if that came first:
    // the two are worded differently.
    alice.expect(" left ").await;
    for p in [&mut alice, &mut bob] {
        p.until("two left", |s| s.members.len() == 2).await;
    }

    // The keys moved on without Carol, and the rest still talk.
    alice.cmd("still here").await;
    bob.expect("still here").await;
}

/// Alice's group with Bob and Carol in it, everyone knowing everyone.
async fn club_of_three() -> (Peer, Peer, Peer) {
    let (mut alice, bob, carol) = (peer().await, peer().await, peer().await);
    alice.cmd("/create club").await;
    for p in [&bob, &carol] {
        let t = ticket(&alice.cmd("/invite").await);
        p.cmd(&format!("/join {t}")).await;
        alice.expect("joined \"club\"").await;
    }
    bob.until("bob sees three", |s| s.members.len() == 3).await;
    (alice, bob, carol)
}

async fn id_of(p: &Peer) -> String {
    p.app.lock().await.peer_id().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_remove_members() {
    let (mut alice, mut bob, mut carol) = club_of_three().await;
    let (a, b, c) = (id_of(&alice).await, id_of(&bob).await, id_of(&carol).await);

    // Only admins, never the creator, and not yourself.
    let err = bob.cmd_err(&format!("/kick {c}")).await;
    assert!(err.contains("Only admins"), "{err}");
    alice.cmd(&format!("/admin {b} on")).await;
    bob.expect("is now an admin").await;
    let err = bob.cmd_err(&format!("/kick {a}")).await;
    assert!(err.contains("creator"), "{err}");
    let err = alice.cmd_err(&format!("/kick {a}")).await;
    assert!(err.contains("leave the group"), "{err}");
    // An invite Bob made while he was an admin.
    let from_bob = ticket(&bob.cmd("/invite").await);
    alice.expect("made an invite").await;

    let bob_key = bob.app.lock().await.peer_id();
    let out = alice.cmd(&format!("/kick {b}")).await;
    assert!(out[0].contains("removed"), "{out:?}");
    bob.expect("You were removed from \"club\"").await;
    bob.until("bob's group is gone", |s| s.groups.is_empty())
        .await;
    for p in [&alice, &carol] {
        p.until("two left", |s| s.members.len() == 2).await;
    }

    // The rest talk on, with keys Bob doesn't have.
    alice.cmd("just us now").await;
    carol.expect("just us now").await;
    carol.cmd("indeed").await;
    alice.expect("indeed").await;

    // His own invite doesn't bring him back, wherever he takes it.
    {
        let mut app = alice.app.lock().await;
        let why = app.test_ticket(bob_key, &from_bob).unwrap_err().to_string();
        assert!(why.contains("no longer an admin"), "{why}");
    }
    // A new one does, as a plain member.
    let t = ticket(&alice.cmd("/invite").await);
    let out = bob.cmd(&format!("/join {t}")).await;
    assert!(out[0].contains("with 3 members"), "{out:?}");
    carol
        .until("bob is back", |s| {
            s.members.len() == 3 && s.members.iter().any(|m| m.id == b && !m.admin)
        })
        .await;
    bob.cmd("hello again").await;
    carol.expect("hello again").await;
    alice.expect("hello again").await;
}

/// Removed while away: they hear it when they come back, even after the
/// admin's PC restarted.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_removed_while_away_hears_it() {
    let (alice, bob, carol) = club_of_three().await;
    let b = id_of(&bob).await;
    bob.app.lock().await.shutdown().await;
    carol.app.lock().await.shutdown().await;
    alice.cmd(&format!("/kick {b}")).await;
    alice.cmd("while you were out").await;
    alice.app.lock().await.shutdown().await;
    let alice = reopen(alice).await;

    let mut bob = reopen(bob).await;
    bob.expect("You were removed from \"club\"").await;
    bob.until("bob's group is gone", |s| s.groups.is_empty())
        .await;
    // Carol was away too: she loses Bob and nothing else.
    let carol = reopen(carol).await;
    carol
        .until("carol caught up", |s| {
            s.members.len() == 2 && s.messages.iter().any(|m| m.text == "while you were out")
        })
        .await;
    alice.until("two left", |s| s.members.len() == 2).await;
}

/// What the dialog promises: a new invite brings back someone who left.
#[tokio::test(flavor = "multi_thread")]
async fn someone_who_left_comes_back_with_a_new_invite() {
    let (mut alice, bob, carol) = club_of_three().await;
    bob.cmd("/leavegroup").await;
    for p in [&alice, &carol] {
        p.until("two left", |s| s.members.len() == 2).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let bob = reopen(bob).await;
    let t = ticket(&alice.cmd("/invite").await);
    let out = bob.cmd(&format!("/join {t}")).await;
    assert!(out[0].contains("with 3 members"), "{out:?}");
    bob.cmd("missed me?").await;
    alice.expect("missed me?").await;
}

/// Removed in the middle of a call: out of it at once, for everyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_is_out_of_the_call() {
    let (alice, bob, carol) = club_of_three().await;
    let b = bob.app.lock().await.peer_id();
    // What everyone says about themselves after joining is out of the way.
    tokio::time::sleep(Duration::from_millis(500)).await;
    bob.app.lock().await.test_say_voice(true);
    for p in [&alice, &carol] {
        p.until("bob in voice", |s| {
            s.members.iter().any(|m| m.in_voice && m.key == b.0)
        })
        .await;
    }
    alice.cmd(&format!("/kick {b}")).await;
    for p in [&alice, &carol] {
        p.until("two left", |s| s.members.len() == 2).await;
        assert!(!p.app.lock().await.test_voice().contains(&b));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_chat_and_catch_up() {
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

    // Only admins make invites (Alice made the group, so she is one).
    let err = bob.cmd_err("/invite").await;
    assert!(err.contains("Only admins"), "{err}");
    let t2 = ticket(&alice.cmd("/invite").await);

    assert!(carol.cmd(&format!("/join {t2}")).await[0].contains("with 3 members"));
    bob.expect("joined \"friends\"").await;
    // The order goes by whole seconds, and these came within one.
    tokio::time::sleep(Duration::from_secs(3)).await;
    carol.cmd("hey both").await;
    alice.expect("hey both").await;
    bob.expect("hey both").await;

    // History rule: Carol can't see messages from before she joined.
    let history = carol.cmd("/history").await.join("\n");
    assert!(!history.contains("hello alice"), "{history}");
    assert!(history.contains("hey both"));

    // Carol began with an empty chat; hers still comes after the older ones.
    let history = bob.cmd("/history").await.join("\n");
    let at = |t: &str| {
        history
            .find(t)
            .unwrap_or_else(|| panic!("no {t}: {history}"))
    };
    assert!(at("hello alice") < at("hi bob") && at("hi bob") < at("hey both"));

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

/// A file in several pieces reaches Bob from Alice, then Carol gets it
/// from Bob alone after Alice, who shared it, goes offline.
#[tokio::test(flavor = "multi_thread")]
async fn files_come_from_anyone_who_has_them() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    let mut carol = peer().await;
    alice.cmd("/create crew").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"crew\"").await;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"crew\"").await;
    bob.until("Bob sees Carol", |s| s.members.len() == 3).await;

    let data: Vec<u8> = (0..zc_files::PIECE * 2 + 4321)
        .map(|i| (i * 7 % 253) as u8)
        .collect();
    let file = alice.dir.path().join("big.bin");
    std::fs::write(&file, &data).unwrap();
    alice.cmd(&format!("/file {}", file.display())).await;
    let line = bob.expect("/download ").await;
    let id = line.rsplit(' ').next().unwrap().to_string();
    bob.cmd(&format!("/download {id}")).await;
    bob.expect("Download finished").await;

    carol.expect("/download ").await;
    alice.app.lock().await.shutdown().await;
    carol.cmd(&format!("/download {id}")).await;
    carol.expect("Download finished").await;
    let snap = carol.app.lock().await.snapshot();
    let shared = snap.messages.iter().find_map(|m| m.file.clone()).unwrap();
    assert_eq!(shared.state, crate::app::FileState::Ready);
}

/// Screen frames reach the viewer straight from the network, without
/// waiting for the app's event loop (which is busy with chat and saving).
#[tokio::test(flavor = "multi_thread")]
async fn frames_skip_the_event_loop() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create screens").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"screens\"").await;
    let alice_id = alice.app.lock().await.peer_id();
    let bob_id = bob.app.lock().await.peer_id();
    let shared = {
        let mut app = bob.app.lock().await;
        let (g, _, media) = app.test_parts();
        media.watch(g.unwrap(), alice_id).unwrap();
        media.shared.clone()
    };
    let (g, node) = {
        let mut app = alice.app.lock().await;
        let (g, node, _) = app.test_parts();
        (g.unwrap(), node)
    };
    // Hold Bob's event loop the whole time: frames must arrive anyway.
    let held = bob.app.lock().await;
    for seq in 1..=5 {
        drop(
            node.send_frame(bob_id, &crate::media::frame_packet(g, seq, &[0u8; 2000]))
                .await
                .unwrap(),
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while shared.frames_received() < 5 {
        assert!(std::time::Instant::now() < deadline, "frames didn't arrive");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(held);
}

/// Sends `to` one frame of `from`'s first stream and waits until it is
/// counted.
async fn send_frame_to(from: &Peer, to: &Peer, seq: u32) {
    send_slot_frame(from, to, seq, 0).await;
}

/// The same for one of `from`'s streams.
async fn send_slot_frame(from: &Peer, to: &Peer, seq: u32, slot: u8) {
    let to_id = to.app.lock().await.peer_id();
    let (from_id, g, node) = {
        let mut app = from.app.lock().await;
        let id = app.peer_id();
        let (g, node, _) = app.test_parts();
        (id, g.unwrap(), node)
    };
    let shared = to.app.lock().await.test_parts().2.shared.clone();
    let id = crate::media::StreamId {
        peer: from_id,
        slot,
    };
    let before = shared.frames_received_of(id);
    let mut packet = crate::media::frame_packet(g, seq, &[0u8; 2000]);
    packet[8] |= slot << 1;
    drop(node.send_frame(to_id, &packet).await.unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while shared.frames_received_of(id) == before {
        assert!(
            std::time::Instant::now() < deadline,
            "frame {seq} from {from_id} didn't arrive (bob {to_id}, {:?})",
            to.app.lock().await.snapshot().watches
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Alice and Carol, with Bob watching both (no real capture or call).
async fn watching_two() -> (Peer, Peer, Peer) {
    let mut alice = peer().await;
    let bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create screens").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"screens\"").await;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    bob.until("bob sees three", |s| s.members.len() == 3).await;
    // A newcomer's greeting clears what we thought they were doing: let the
    // greetings arrive before watching.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let alice_id = alice.app.lock().await.peer_id();
    let carol_id = carol.app.lock().await.peer_id();
    {
        let mut app = bob.app.lock().await;
        let (g, _, media) = app.test_parts();
        media.watch(g.unwrap(), alice_id).unwrap();
        media.watch(g.unwrap(), carol_id).unwrap();
        // Again: nothing changes.
        media.watch(g.unwrap(), alice_id).unwrap();
    }
    (alice, bob, carol)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_streams_can_be_watched_at_once() {
    let (alice, bob, carol) = watching_two().await;
    let alice_id = alice.app.lock().await.peer_id();
    let carol_id = carol.app.lock().await.peer_id();
    let watches = bob.app.lock().await.snapshot().watches;
    let ids: Vec<String> = watches.into_iter().map(|w| w.1).collect();
    assert_eq!(ids, [alice_id.to_string(), carol_id.to_string()]);
    send_frame_to(&alice, &bob, 1).await;
    send_frame_to(&carol, &bob, 1).await;
    // Four at most.
    let mut app = bob.app.lock().await;
    let (g, _, media) = app.test_parts();
    let g = g.unwrap();
    let other = |n: u8| Identity::from_secret(&[n; 32]).peer_id();
    media.watch(g, other(1)).unwrap();
    media.watch(g, other(2)).unwrap();
    let err = media.watch(g, other(3)).unwrap_err().to_string();
    assert!(err.contains("watching 4 streams already"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_sharer_stopping_leaves_the_other_watched() {
    let (alice, bob, carol) = watching_two().await;
    let carol_id = carol.app.lock().await.peer_id().to_string();
    alice.app.lock().await.test_send_stream_end();
    bob.until("only carol is watched", |s| {
        s.watches.len() == 1 && s.watches[0].1 == carol_id
    })
    .await;
    send_frame_to(&carol, &bob, 1).await;
}

/// Every viewer tuning in makes the streamer tell everything again; the
/// channels must keep their order through that.
#[tokio::test(flavor = "multi_thread")]
async fn telling_again_keeps_the_channel_order() {
    let (alice, bob, _carol) = watching_two().await;
    let alice_id = alice.app.lock().await.peer_id();
    let starts = |s: &crate::app::Snapshot| -> Vec<std::time::Instant> {
        let a = s.members.iter().find(|m| m.key == alice_id.0).unwrap();
        a.streams.iter().map(|s| s.since).collect()
    };
    let tell = async |last: &str| {
        let live = [(0, "Chrome"), (1, "Camera"), (2, last)];
        alice.app.lock().await.test_send_streams(&live);
        bob.until("bob hears it", |s| {
            let a = s.members.iter().find(|m| m.key == alice_id.0).unwrap();
            a.streams
                .last()
                .is_some_and(|l| l.name.as_deref() == Some(last))
        })
        .await;
        starts(&bob.app.lock().await.snapshot())
    };
    let first = tell("one").await;
    assert_eq!(first.len(), 3);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(tell("two").await, first);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_member_can_stream_several_things() {
    let (alice, bob, _carol) = watching_two().await;
    let alice_id = alice.app.lock().await.peer_id();
    let names = |s: &crate::app::Snapshot| -> Vec<(String, Option<String>)> {
        let a = s.members.iter().find(|m| m.key == alice_id.0).unwrap();
        a.streams
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect()
    };
    let (first, second) = (alice_id.to_string(), format!("{alice_id}/1"));
    alice
        .app
        .lock()
        .await
        .test_send_streams(&[(0, "Chrome"), (1, "Cam\nera"), (9, "bogus")]);
    // Names are cleaned, and nobody has a tenth stream.
    bob.until("bob sees both of alice's streams", |s| {
        names(s)
            == [
                (first.clone(), Some("Chrome".into())),
                (second.clone(), Some("Camera".into())),
            ]
    })
    .await;
    {
        let mut app = bob.app.lock().await;
        let (g, _, media) = app.test_parts();
        let id: crate::media::StreamId = second.parse().unwrap();
        media.watch(g.unwrap(), id).unwrap();
    }
    // Each frame reaches its own stream only.
    let shared = bob.app.lock().await.test_parts().2.shared.clone();
    send_slot_frame(&alice, &bob, 1, 1).await;
    assert_eq!(shared.frames_received_of(alice_id), 0);
    send_slot_frame(&alice, &bob, 1, 0).await;

    // The first one ending leaves the second on.
    alice.app.lock().await.test_send_streams(&[(1, "Camera")]);
    bob.until("only alice's second stream is left", |s| {
        names(s) == [(second.clone(), Some("Camera".into()))]
            && !s.watches.iter().any(|w| w.1 == first)
            && s.watches.iter().any(|w| w.1 == second)
    })
    .await;
    send_slot_frame(&alice, &bob, 2, 1).await;
}

/// Two real captures, a screen and a window, from one app to another over
/// QUIC, decoded there; stopping one leaves the other running.
/// `cargo test -p zerocukru --lib two_live_streams -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn two_live_streams_from_one_member() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create screens").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"screens\"").await;
    alice.cmd("/voice").await;
    bob.cmd("/voice").await;
    let window = zc_video::sources()
        .into_iter()
        .find_map(|s| match s.source {
            zc_video::Source::Window(id) => Some(id),
            _ => None,
        })
        .expect("open a window first");
    println!("{:?}", alice.cmd("/share").await);
    println!("{:?}", alice.cmd(&format!("/share window {window}")).await);
    let err = alice.cmd_err(&format!("/share window {window}")).await;
    assert!(err.contains("already"), "{err}");
    let id = alice.app.lock().await.peer_id();
    bob.until("bob sees two streams", |s| {
        s.members.iter().any(|m| m.streams.len() == 2)
    })
    .await;
    bob.cmd(&format!("/watch {id}")).await;
    bob.cmd(&format!("/watch {id}/1")).await;
    alice
        .until("alice counts bob on both", |s| {
            s.sharing.iter().map(|s| s.viewers).eq([1, 1])
        })
        .await;
    let shared = bob.app.lock().await.test_parts().2.shared.clone();
    let second = crate::media::StreamId { peer: id, slot: 1 };
    let shown = |s: crate::media::StreamId| shared.video_of(s).map(|(n, i)| (n, i.width, i.height));
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while shown(id.into()).is_none() || shown(second).is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "no picture: {:?} {:?}",
            shown(id.into()),
            shown(second)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("first {:?}, second {:?}", shown(id.into()), shown(second));
    alice.cmd("/unshare 0").await;
    bob.until("only the window is left", |s| {
        s.watches.len() == 1 && s.watches[0].1 == second.to_string()
    })
    .await;
    // A new viewer's keyframe still gets through on the later stream.
    bob.cmd("/unwatch").await;
    bob.cmd(&format!("/watch {second}")).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while shown(second).is_none() {
        assert!(std::time::Instant::now() < deadline, "no picture again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The free number is used again, as older versions need.
    alice.cmd("/share").await;
    let slots: Vec<u8> = alice
        .app
        .lock()
        .await
        .snapshot()
        .sharing
        .iter()
        .map(|s| s.slot)
        .collect();
    assert_eq!(slots, [0, 1]);
    alice.cmd("/voice off").await;
    assert!(alice.app.lock().await.snapshot().sharing.is_empty());
    bob.until("nothing is left", |s| {
        s.watches.is_empty() && s.members.iter().all(|m| m.streams.is_empty())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unwatch_stops_one_stream_or_all() {
    let (alice, bob, carol) = watching_two().await;
    let alice_id = alice.app.lock().await.peer_id();
    let carol_id = carol.app.lock().await.peer_id();
    bob.cmd(&format!("/unwatch {alice_id}")).await;
    let snap = bob.app.lock().await.snapshot();
    assert_eq!(snap.watches.len(), 1);
    assert_eq!(snap.watching.unwrap().1, carol_id.to_string());
    {
        let mut app = bob.app.lock().await;
        let (g, _, media) = app.test_parts();
        media.watch(g.unwrap(), alice_id).unwrap();
    }
    bob.cmd("/unwatch").await;
    let snap = bob.app.lock().await.snapshot();
    assert!(snap.watches.is_empty() && snap.watching.is_none());
}

/// Three members; Carol is away while the group is deleted. When she comes
/// back she hears it is gone, with the signed deletion, even though the deleter has
/// restarted since.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_group_goes_for_members_who_were_away() {
    let mut alice = peer().await;
    let mut bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create club").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"club\"").await;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    bob.until("bob sees three", |s| s.members.len() == 3).await;
    carol
        .until("carol sees three", |s| s.members.len() == 3)
        .await;

    carol.app.lock().await.shutdown().await;
    let out = alice.cmd("/deletegroup").await;
    assert!(
        out.iter().any(|l| l.contains("deleted by its creator")),
        "{out:?}"
    );
    bob.expect("deleted by its creator").await;

    alice.app.lock().await.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _alice = reopen(alice).await;
    let mut carol = reopen(carol).await;
    carol.expect("deleted by its creator").await;
    carol
        .until("carol's group gone", |s| s.groups.is_empty())
        .await;
}

/// Everyone else leaves while Carol is away: she drops the group when she
/// hears it from all of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_everyone_left_goes_too() {
    let mut alice = peer().await;
    let bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create club").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"club\"").await;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    carol
        .until("carol sees three", |s| s.members.len() == 3)
        .await;

    carol.app.lock().await.shutdown().await;
    bob.cmd("/leavegroup").await;
    alice.until("bob gone", |s| s.members.len() == 2).await;
    alice.cmd("/leavegroup").await;

    let mut carol = reopen(carol).await;
    carol.expect("Everyone else has left").await;
    carol
        .until("carol's group gone", |s| s.groups.is_empty())
        .await;
}

/// What a viewer really sees, end to end: real capture, the encoder, local
/// QUIC, the decoder and the pacer. Needs a moving picture on screen;
/// ZC_FPS_WINDOW names a window to share (the main screen otherwise).
/// `cargo test --release -p zerocukru viewer_fps -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn viewer_fps() {
    // `ZC_LINK=kbps,delay_ms,loss_percent,queue_ms` puts a link like that
    // from Alice to Bob (`ZC_LINK_BACK` the other way; open by default).
    // Alice then listens on IPv6 loopback only and Bob on IPv4 only, so the
    // link is the one way between them.
    let spec = std::env::var("ZC_LINK").ok();
    let (mut alice, bob) = match spec {
        Some(_) => (
            peer_on(Some("[::1]:0".parse().unwrap())).await,
            peer_on(Some("127.0.0.1:0".parse().unwrap())).await,
        ),
        None => (peer().await, peer().await),
    };
    let link = match spec {
        Some(spec) => {
            let (an, bn) = (
                alice.app.lock().await.test_parts().1,
                bob.app.lock().await.test_parts().1,
            );
            let back = std::env::var("ZC_LINK_BACK").map_or_else(
                |_| crate::netem::Shape::open(crate::netem::Shape::parse(&spec).delay),
                |b| crate::netem::Shape::parse(&b),
            );
            let l = crate::netem::Link::start(
                an.bound()[0],
                bn.bound()[0],
                crate::netem::Shape::parse(&spec),
                back,
            );
            an.advertise_instead(Some(zc_net::direct_addr(an.peer_id(), l.to_a)));
            bn.advertise_instead(Some(zc_net::direct_addr(bn.peer_id(), l.to_b)));
            println!("link: {spec} (back: {back:?})");
            Some(l)
        }
        None => None,
    };
    alice.cmd("/create screens").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"screens\"").await;
    let alice_id = alice.app.lock().await.peer_id();
    // Streams are for people in the call.
    alice.cmd("/voice").await;
    bob.cmd("/voice").await;
    let source = match std::env::var("ZC_FPS_WINDOW") {
        Ok(title) => {
            let s = zc_video::sources()
                .into_iter()
                .find(|s| s.title == title)
                .expect("open that window first");
            match s.source {
                zc_video::Source::Window(id) => format!("window {id}"),
                _ => String::new(),
            }
        }
        Err(_) => String::new(),
    };
    let out = alice.cmd(&format!("/share {source}")).await;
    println!("{out:?}");
    bob.until("bob sees the share", |s| {
        s.members.iter().any(|m| !m.streams.is_empty())
    })
    .await;
    bob.cmd(&format!("/watch {alice_id}")).await;
    let (shared, a_shared) = {
        let b = bob.app.lock().await.test_parts().2.shared.clone();
        let a = alice.app.lock().await.test_parts().2.shared.clone();
        (b, a)
    };
    let secs: u64 = std::env::var("ZC_FPS_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    let mut samples = vec![];
    let started = std::time::Instant::now();
    let mut next_report = 1;
    while started.elapsed().as_secs() < secs {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let s = started.elapsed().as_secs();
        if s >= 6 {
            samples.push(shared.fps());
        }
        if s >= next_report {
            next_report = s + 1;
            if s >= 6 && s.is_multiple_of(3) {
                for (k, v) in a_shared
                    .diagnostics()
                    .into_iter()
                    .chain(shared.diagnostics())
                {
                    println!("  t={s:>2}s [{k}] {v}");
                }
            }
        }
    }
    if let Some(l) = &link {
        let c = |c: &crate::netem::Counters| {
            use std::sync::atomic::Ordering::Relaxed;
            format!(
                "{} packets, {:.1} MB, {} lost, {} overflowed",
                c.packets.load(Relaxed),
                c.bytes.load(Relaxed) as f64 / 1e6,
                c.lost.load(Relaxed),
                c.overflowed.load(Relaxed)
            )
        };
        println!("link forward: {}", c(&l.a_to_b));
        println!("link back:    {}", c(&l.b_to_a));
    }
    samples.sort_unstable();
    let n = samples.len() as f64;
    let mean = samples.iter().sum::<usize>() as f64 / n;
    let below = |x: usize| samples.iter().filter(|v| **v < x).count() as f64 / n * 100.0;
    println!(
        "viewer fps: min {} p5 {} median {} max {}, mean {mean:.1}; under 30: {:.0}% of the time, under 29: {:.0}%, under 25: {:.0}%",
        samples[0],
        samples[samples.len() / 20],
        samples[samples.len() / 2],
        samples[samples.len() - 1],
        below(30),
        below(29),
        below(25),
    );
}

/// Authors edit and delete their own messages; nobody else can; it all
/// survives a restart.
#[tokio::test(flavor = "multi_thread")]
async fn authors_edit_and_delete_their_own_messages() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create edits").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"edits\"").await;

    alice.cmd("frist").await;
    alice.cmd("second").await;
    bob.until("bob sees both", |s| s.messages.len() == 2).await;
    let id_of = |s: &crate::app::Snapshot, text: &str| {
        s.messages
            .iter()
            .find(|m| m.text == text)
            .unwrap()
            .id
            .clone()
    };
    let first = id_of(&bob.app.lock().await.snapshot(), "frist");

    // Bob can't touch Alice's message, here or on Alice's side.
    let err = bob.cmd_err(&format!("/edit {first} hacked")).await;
    assert!(err.contains("your own"), "{err}");
    let err = bob.cmd_err(&format!("/delete {first}")).await;
    assert!(err.contains("your own"), "{err}");

    alice.cmd(&format!("/edit {first} first")).await;
    bob.until("bob sees the edit", |s| {
        s.messages.iter().any(|m| m.text == "first" && m.edited)
    })
    .await;

    // A forged edit from Bob's side of the wire is refused on arrival:
    // the check is on who sent it.
    bob.app
        .lock()
        .await
        .test_forge_edit(hex_id(&first), "forged");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        alice
            .app
            .lock()
            .await
            .snapshot()
            .messages
            .iter()
            .all(|m| m.text != "forged")
    );

    let second = id_of(&alice.app.lock().await.snapshot(), "second");
    alice.cmd(&format!("/delete {second}")).await;
    bob.until("bob no longer sees it", |s| {
        s.messages.len() == 1 && s.messages[0].text == "first"
    })
    .await;

    // Restart: the edit and the deletion are kept.
    alice.app.lock().await.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let alice = reopen(alice).await;
    alice
        .until("alice's edits kept", |s| {
            s.messages.len() == 1 && s.messages[0].text == "first" && s.messages[0].edited
        })
        .await;
}

fn hex_id(s: &str) -> [u8; 32] {
    let mut id = [0u8; 32];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap();
    }
    id
}

/// A profile picture reaches the group, and removing it does too.
#[tokio::test(flavor = "multi_thread")]
async fn bob_sees_alices_picture() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create faces").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"faces\"").await;

    let file = alice.dir.path().join("me.png");
    let img = image::RgbaImage::from_fn(200, 120, |x, y| image::Rgba([x as u8, y as u8, 90, 255]));
    img.save(&file).unwrap();
    alice.cmd(&format!("/picture {}", file.display())).await;
    let alice_id = alice.app.lock().await.peer_id().to_string();
    bob.until("bob has the picture", |s| {
        s.pictures
            .iter()
            .any(|(id, img)| *id == alice_id && !img.is_empty())
    })
    .await;
    let mine = alice.app.lock().await.snapshot();
    let got = bob.app.lock().await.snapshot();
    let find = |s: &crate::app::Snapshot| {
        s.pictures
            .iter()
            .find(|(id, _)| *id == alice_id)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(find(&mine), find(&got), "the same small square");
    let decoded = image::load_from_memory(&find(&got)).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (128, 128));

    alice.cmd("/picture remove").await;
    bob.until("picture gone", |s| {
        s.pictures.iter().all(|(id, _)| *id != alice_id)
    })
    .await;
}

/// The call sounds shipped in the app decode, and stay short and quiet.
#[test]
fn call_sounds_decode() {
    for (name, bytes) in [
        ("join", &include_bytes!("../assets/sounds/join.wav")[..]),
        ("leave", &include_bytes!("../assets/sounds/leave.wav")[..]),
    ] {
        let s = zc_voice::wav::decode_stereo_48k(bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        let secs = s.len() as f32 / 2.0 / 48_000.0;
        let peak = s.iter().fold(0f32, |a, x| a.max(x.abs()));
        assert!((0.1..2.0).contains(&secs), "{name}: {secs}s");
        assert!(peak > 0.01 && peak < 0.5, "{name}: peak {peak}");
    }
}

#[tokio::test]
async fn offline_applies_at_once_and_listening_round_trips() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create presence").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"presence\"").await;
    let bob_name = bob.app.lock().await.snapshot().me;
    let state_of = |s: &crate::app::Snapshot| {
        s.members
            .iter()
            .find(|m| m.name == bob_name)
            .map(|m| (m.online, m.listening))
    };
    alice
        .until("bob online", |s| state_of(s) == Some((true, false)))
        .await;

    // Bob goes away with nothing running: Alice sees him listening, then
    // online again when he comes back.
    bob.app.lock().await.set_away(true);
    alice
        .until("bob listening", |s| state_of(s) == Some((true, true)))
        .await;
    bob.app.lock().await.set_away(false);
    alice
        .until("bob online again", |s| state_of(s) == Some((true, false)))
        .await;

    // His goodbye shows him offline while the connection is still up.
    bob.app.lock().await.say_offline();
    alice
        .until("bob offline", |s| state_of(s) == Some((false, false)))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_are_only_for_people_in_the_call() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create tv").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"tv\"").await;
    let alice_id = alice.app.lock().await.peer_id();

    // Alice can't share without being in the call.
    let err = alice.cmd_err("/share").await;
    assert!(err.contains("Join the voice call"), "{err}");

    // Bob sees a stream announced, but outside the call he can't tune it.
    bob.app.lock().await.test_announce_stream(alice_id);
    let err = bob.cmd_err(&format!("/watch {alice_id}")).await;
    assert!(err.contains("Join the voice call to watch"), "{err}");
    assert!(bob.app.lock().await.snapshot().watching.is_none());

    // In the call he can; leaving it stops watching at once. A machine
    // with no sound card (like GitHub's) can't join a call at all.
    let joined = bob.app.lock().await.command("/voice").await;
    if let Err(e) = joined {
        assert!(e.to_string().contains("audio device"), "{e}");
        return;
    }
    bob.cmd(&format!("/watch {alice_id}")).await;
    assert!(bob.app.lock().await.snapshot().watching.is_some());
    bob.cmd("/voice off").await;
    assert!(bob.app.lock().await.snapshot().watching.is_none());
}

/// Who is in the call stays right when messages about it get lost.
#[tokio::test(flavor = "multi_thread")]
async fn voice_list_heals_itself() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create talk").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"talk\"").await;
    let alice_id = alice.app.lock().await.peer_id();
    let bob_id = bob.app.lock().await.peer_id();
    let sees = |s: &crate::app::Snapshot, id: zc_core::PeerId| {
        s.members.iter().any(|m| m.key == id.0 && m.in_voice)
    };

    // A machine with no sound card can't join a call at all.
    if let Err(e) = alice.app.lock().await.command("/voice").await {
        assert!(e.to_string().contains("audio device"), "{e}");
        return;
    }
    bob.until("bob sees alice", |s| sees(s, alice_id)).await;

    // Bob missed it: her next reminder puts her back.
    bob.app.lock().await.test_voice().clear();
    alice.app.lock().await.test_voice_beat_due();
    alice.app.lock().await.voice_tick();
    bob.until("bob sees alice again", |s| sees(s, alice_id))
        .await;

    // Bob missed that she left: she says it again.
    bob.app.lock().await.deaf = true;
    alice.cmd("/voice off").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    bob.app.lock().await.deaf = false;
    assert!(sees(&bob.app.lock().await.snapshot(), alice_id));
    alice.app.lock().await.voice_tick();
    bob.until("bob sees that alice left", |s| !sees(s, alice_id))
        .await;

    // Bob's connection is gone, so he can't be in the call.
    alice.app.lock().await.test_voice().insert(bob_id);
    assert!(alice.app.lock().await.voice_tick().is_empty());
    assert!(sees(&alice.app.lock().await.snapshot(), bob_id));
    // She misses his goodbye.
    alice.app.lock().await.deaf = true;
    bob.app.lock().await.shutdown().await;
    for _ in 0..100 {
        alice.app.lock().await.voice_tick();
        if !sees(&alice.app.lock().await.snapshot(), bob_id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("bob is still in the call");
}

/// People in the call hear others join and leave, however they leave;
/// people outside it hear nothing.
#[tokio::test(flavor = "multi_thread")]
async fn others_hear_joins_and_leaves() {
    let mut alice = peer().await;
    let mut carol = peer().await;
    let bob = peer().await;
    alice.cmd("/create talk").await;
    for p in [&bob, &carol] {
        let t = ticket(&alice.cmd("/invite").await);
        p.cmd(&format!("/join {t}")).await;
        alice.expect("joined \"talk\"").await;
    }
    // A machine with no sound card can't join a call at all.
    if let Err(e) = alice.app.lock().await.command("/voice").await {
        assert!(e.to_string().contains("audio device"), "{e}");
        return;
    }
    let heard = async |p: &Peer| p.app.lock().await.test_chimes().clone();
    alice.app.lock().await.test_chimes().clear();
    bob.app.lock().await.test_say_voice(true);
    alice.expect("joined voice").await;
    assert_eq!(heard(&alice).await, [true]);
    bob.app.lock().await.test_say_voice(false);
    alice.expect("left voice").await;
    assert_eq!(heard(&alice).await, [true, false]);
    // Closing the app without leaving first sounds the same, at once.
    bob.app.lock().await.test_say_voice(true);
    alice.expect("joined voice").await;
    bob.app.lock().await.say_offline();
    alice.expect("left voice").await;
    assert_eq!(heard(&alice).await, [true, false, true, false]);
    carol.expect("left voice").await;
    assert!(heard(&carol).await.is_empty());
}

/// Voices are placed by who joined the call first, also for someone who hears
/// of them in another order.
#[tokio::test(flavor = "multi_thread")]
async fn voices_sit_in_the_order_people_came() {
    let mut alice = peer().await;
    let bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create talk").await;
    for p in [&bob, &carol] {
        let t = ticket(&alice.cmd("/invite").await);
        p.cmd(&format!("/join {t}")).await;
        alice.expect("joined \"talk\"").await;
    }
    let bob_id = bob.app.lock().await.peer_id();
    let carol_id = carol.app.lock().await.peer_id();
    bob.app.lock().await.test_say_voice_since(30);
    alice.expect("joined voice").await;
    assert_eq!(alice.app.lock().await.test_seat(bob_id), Some(0.0));
    carol.app.lock().await.test_say_voice_since(600);
    alice.expect("joined voice").await;
    for _ in 0..100 {
        let a = alice.app.lock().await;
        if (a.test_seat(carol_id), a.test_seat(bob_id)) == (Some(2.0), Some(-1.0)) {
            return;
        }
        drop(a);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("carol came first");
}

/// Missing the moment someone is added no longer cuts a member off until
/// they restart: they ask for the keys when they can't read a message.
#[tokio::test(flavor = "multi_thread")]
async fn missed_keys_are_asked_for() {
    let mut alice = peer().await;
    let bob = peer().await;
    let carol = peer().await;
    alice.cmd("/create keys").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"keys\"").await;
    bob.app.lock().await.deaf = true;
    let t = ticket(&alice.cmd("/invite").await);
    carol.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"keys\"").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    bob.app.lock().await.deaf = false;
    assert_eq!(bob.app.lock().await.snapshot().members.len(), 2);
    alice.app.lock().await.send_text("anyone here?").unwrap();
    bob.until("bob knows carol", |s| s.members.len() == 3).await;
}

/// Two peers in one group whose only way to each other is a link like `spec`.
async fn linked(spec: &str) -> (Peer, Peer, crate::netem::Link) {
    use crate::netem::{Link, Shape};
    let mut alice = peer_on(Some("[::1]:0".parse().unwrap())).await;
    let bob = peer_on(Some("127.0.0.1:0".parse().unwrap())).await;
    let (an, bn) = (
        alice.app.lock().await.test_parts().1,
        bob.app.lock().await.test_parts().1,
    );
    let shape = Shape::parse(spec);
    let link = Link::start(an.bound()[0], bn.bound()[0], shape, shape);
    an.advertise_instead(Some(zc_net::direct_addr(an.peer_id(), link.to_a)));
    bn.advertise_instead(Some(zc_net::direct_addr(bn.peer_id(), link.to_b)));
    alice.cmd("/create talk").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"talk\"").await;
    (alice, bob, link)
}

/// A few packets lost on the way delay some messages past others; all of
/// them can still be read.
#[tokio::test(flavor = "multi_thread")]
async fn a_burst_over_a_bad_line_arrives_whole() {
    let (alice, bob, _link) = linked("0,25,8").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    for i in 0..60 {
        alice
            .app
            .lock()
            .await
            .send_text(&format!("line {i}"))
            .unwrap();
    }
    bob.until("bob has all sixty", |s| s.messages.len() == 60)
        .await;
}

/// After a lost connection people find each other again by themselves, and
/// hear what they missed: messages, edits and deletions.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_missed_comes_with_the_connection() {
    let mut alice = peer().await;
    let bob = peer().await;
    alice.cmd("/create talk").await;
    let t = ticket(&alice.cmd("/invite").await);
    bob.cmd(&format!("/join {t}")).await;
    alice.expect("joined \"talk\"").await;
    // A message from the second someone joined is not for them.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for text in ["first", "second"] {
        alice.app.lock().await.send_text(text).unwrap();
    }
    bob.until("bob has two", |s| s.messages.len() == 2).await;
    let id = |s: &crate::app::Snapshot, text: &str| {
        let m = s.messages.iter().find(|m| m.text == text);
        m.expect("the message").id.clone()
    };
    let (first, second) = {
        let s = alice.app.lock().await.snapshot();
        (id(&s, "first"), id(&s, "second"))
    };
    bob.app.lock().await.deaf = true;
    alice.cmd(&format!("/edit {first} changed")).await;
    alice.cmd(&format!("/delete {second}")).await;
    alice.app.lock().await.send_text("third").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let node = bob.app.lock().await.test_parts().1;
    node.drop_links();
    bob.app.lock().await.deaf = false;
    bob.until("bob has caught up", |s| {
        let texts: Vec<_> = s.messages.iter().map(|m| m.text.as_str()).collect();
        texts == ["changed", "third"]
    })
    .await;
}

/// Someone who won't let us in is tried now and then, not over and over.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_door_is_not_hammered() {
    use std::sync::atomic::Ordering::Relaxed;
    let (alice, bob, link) = linked("0,1,0").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let alice_id = alice.app.lock().await.peer_id();
    let node = bob.app.lock().await.test_parts().1;
    node.disallow(alice_id);
    let before = link.a_to_b.packets.load(Relaxed);
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        alice.app.lock().await.voice_tick();
    }
    let sent = link.a_to_b.packets.load(Relaxed) - before;
    assert!(sent < 200, "{sent} packets in 4 seconds");
}

/// How long others wait for what we do.
/// `cargo test -p zerocukru --lib sync_times -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sync_times() {
    use std::sync::atomic::Ordering::Relaxed;
    async fn wait(p: &Peer, ok: impl Fn(&crate::app::Snapshot) -> bool) -> Option<Duration> {
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(45) {
            if ok(&p.app.lock().await.snapshot()) {
                return Some(t.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        None
    }
    let (alice, bob, link) = linked("0,20,0").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let alice_id = alice.app.lock().await.peer_id();
    alice.app.lock().await.send_text("one").unwrap();
    println!(
        "text: {:?}",
        wait(&bob, |s| s.messages.iter().any(|m| m.text == "one")).await
    );
    let sees =
        move |s: &crate::app::Snapshot| s.members.iter().any(|m| m.key == alice_id.0 && m.in_voice);
    // The command on this task, as in the app: what it sends goes out on
    // other threads while it is still busy.
    let bob = Arc::new(bob);
    for (cmd, on) in [("/voice", true), ("/voice off", false)] {
        let b = bob.clone();
        let seen = tokio::spawn(async move { wait(&b, |s| sees(s) == on).await });
        let t = std::time::Instant::now();
        let r = alice.app.lock().await.command(cmd).await.is_ok();
        let took = t.elapsed();
        println!(
            "{cmd}: ok {r}, seen after {:?}, itself took {took:?}",
            seen.await.unwrap()
        );
    }
    link.cut.store(true, Relaxed);
    alice.app.lock().await.send_text("two").unwrap();
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        alice.app.lock().await.voice_tick();
        bob.app.lock().await.voice_tick();
    }
    link.cut.store(false, Relaxed);
    println!(
        "text after a 15 s outage: {:?}",
        wait(&bob, |s| s.messages.iter().any(|m| m.text == "two")).await
    );
}

/// LAN play between three PCs, with pipes in place of the network cards.
#[tokio::test(flavor = "multi_thread")]
async fn lan_packets_reach_the_call_and_nobody_else() {
    use zc_lan::{PACKET, read_frame, test_packet, write_frame};
    let (alice, bob, carol) = watching_two().await;
    let ids = [
        alice.app.lock().await.peer_id(),
        bob.app.lock().await.peer_id(),
        carol.app.lock().await.peer_id(),
    ];
    let ips = zc_lan::addresses(&ids.map(|p| p.0));
    let [a, b, c] = ids.map(|p| ips[&p.0]);
    let mut cards = vec![];
    // Carol is in the group, but not in the call.
    let call = [ids[0], ids[1]];
    for (p, me) in [(&alice, 0), (&bob, 1), (&carol, 2)] {
        let mut app = p.app.lock().await;
        let (g, _, media) = app.test_parts();
        let peers: Vec<_> = call.into_iter().filter(|p| *p != ids[me]).collect();
        media.test_call(g.unwrap(), &ids, &peers);
        let (card, ours) = tokio::io::duplex(1 << 16);
        let lan = media.shared.lan.clone();
        tokio::spawn(async move { lan.carry(ours).await });
        cards.push(card);
    }
    let lan = bob.app.lock().await.test_parts().2.shared.lan.clone();
    let mut tries = 0;
    while !lan.view().friends.contains_key(&ids[0].0) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tries += 1;
        assert!(tries < 100, "bob never heard alice on the LAN");
    }
    assert_eq!(lan.view().me, Some(b));

    let everyone = std::net::Ipv4Addr::BROADCAST;
    for p in [
        test_packet(a, b, 5000, 445, b"files"),
        test_packet(c, b, 5000, 6112, b"as carol"),
        test_packet(a, c, 5000, 6112, b"to carol"),
        test_packet(a, everyone, 5000, 6112, b"who plays?"),
        test_packet(a, b, 5000, 6112, b"join"),
    ] {
        write_frame(&mut cards[0], PACKET, &p).await.unwrap();
    }
    // Carol talks into the call from outside.
    let p = test_packet(c, b, 5000, 6112, b"let me in");
    write_frame(&mut cards[2], PACKET, &p).await.unwrap();

    let mut got = vec![];
    while let Ok(Ok((_, p))) =
        tokio::time::timeout(Duration::from_secs(2), read_frame(&mut cards[1])).await
    {
        got.push(String::from_utf8_lossy(&p[28..]).into_owned());
    }
    got.sort();
    assert_eq!(got, ["join", "who plays?"]);
    let quiet = tokio::time::timeout(Duration::from_millis(300), read_frame(&mut cards[2])).await;
    assert!(quiet.is_err(), "carol got something");

    // A full-sized packet fits between two peers.
    let big = test_packet(b, a, 6112, 5000, &[7; zc_lan::MTU - 28]);
    write_frame(&mut cards[1], PACKET, &big).await.unwrap();
    let (_, p) = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut cards[0]))
        .await
        .expect("the big one got lost")
        .unwrap();
    assert_eq!(p, big);
}
