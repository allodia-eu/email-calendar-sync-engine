//! The same server synced through the feed and through `stream_email` ends in the same store, by
//! the same requests.

use std::sync::{Arc, Mutex};

use engine_core::{error::FailureClass, sync::MailboxWindows};
use engine_store::ManualClock;
use engine_sync::{SyncCommit, SyncError};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use super::sync_support::*;
use crate::provider::{
    bounded_server::{BoundedServer, TypeStore, email},
    provider_test_support::account,
};

/// One account on its own server, read one way.
struct Side {
    path: Path,
    server: Arc<BoundedServer>,
    store: TestStore,
    clock: ManualClock,
}

impl Side {
    /// A server holding messages 0 to 9, synced once within `window`.
    async fn synced(path: Path, server: BoundedServer, window: &MailboxWindows) -> Self {
        seed_mailboxes(&server, &["inbox", "archive"]);
        server.seed("Email", (0..10).map(email));
        let clock = clock();
        let side = Self {
            path,
            server: Arc::new(server),
            store: SqliteStore::open_in_memory(clock.clone()).unwrap(),
            clock,
        };
        side.pass(window).await.unwrap();
        side
    }

    /// One pass, with the calls it made.
    async fn pass(&self, window: &MailboxWindows) -> Result<Vec<Value>, FailureClass> {
        let from = self.server.request_count();
        let report = pass(self.path, &self.server, (&self.store, &account()), window).await;
        match report.first_error() {
            None => Ok(mail_calls(&self.server, from)),
            Some(SyncError::Provider(error)) => Err(error.class()),
            Some(other) => panic!("{other}"),
        }
    }

    /// The number of the next pass's first request for mail, which the mailboxes' goes before.
    fn first_request(&self) -> usize {
        self.server.request_count() + 1
    }

    async fn held(&self) -> Held {
        held(&self.store, &account()).await
    }

    async fn cursor(&self) -> String {
        let cursor = cursor(&self.store, &account()).await;
        cursor.to_state().as_str().to_owned()
    }

    /// The provider's own part of it, without the depth stored beside it.
    async fn cursor_alone(&self) -> String {
        let cursor = cursor(&self.store, &account()).await;
        cursor.into_cursor().as_str().to_owned()
    }

    /// Whether the store holds what the server does, message for message.
    async fn holds_what_the_server_does(&self) -> bool {
        let fresh = SqliteStore::open_in_memory(clock()).unwrap();
        pass(self.path, &self.server, (&fresh, &account()), &full()).await;
        self.held().await == held(&fresh, &account()).await
    }
}

/// Both ways, over servers made alike.
async fn both(server: impl Fn() -> BoundedServer, window: &MailboxWindows) -> [Side; 2] {
    let feed = Side::synced(Path::Feed, server(), window).await;
    let stream = Side::synced(Path::Stream, server(), window).await;
    assert_eq!(feed.held().await, stream.held().await);
    assert_eq!(feed.cursor().await, stream.cursor().await);
    let calls = [&feed, &stream].map(|side| mail_calls(&side.server, 0));
    assert_eq!(calls[0], calls[1]);
    [feed, stream]
}

fn plain() -> BoundedServer {
    BoundedServer::new(500)
}

/// The state each `Email/changes` of `calls` asked from.
fn walked_from(calls: &[Value]) -> Vec<&str> {
    let changes = calls.iter().filter(|call| call[0] == "Email/changes");
    changes
        .map(|call| call[1]["sinceState"].as_str().unwrap())
        .collect()
}

/// Flags, moves, arrivals and deletions, some to one message twice: eight changes, four pages.
fn mixed(store: &mut TypeStore) {
    store.upsert(flagged(1));
    store.upsert(email(10));
    store.upsert(moved(2));
    store.destroy(&id(3));
    store.upsert(moved(10));
    store.upsert(email(11));
    store.upsert(email(1));
    store.destroy(&id(11));
}

/// What goes on between two passes and during the second.
type Script = fn(&Side);

#[tokio::test]
async fn both_ways_end_in_the_same_store_by_the_same_requests() {
    let scripts: [(&str, Script); 6] = [
        ("nothing", |_| {}),
        ("many pages", |side| side.server.change("Email", mixed)),
        ("changes between the pages", |side| {
            side.server.change("Email", mixed);
            let first = side.first_request();
            side.server.change_after(first, "Email", |store| {
                store.upsert(email(12));
                store.upsert(flagged(4));
                store.upsert(moved(1));
            });
            let destroy = |store: &mut TypeStore| store.destroy(&id(12));
            side.server.change_after(first + 1, "Email", destroy);
        }),
        ("a state the server has forgotten", |side| {
            side.server.change("Email", |store| {
                mixed(store);
                store.forget_log();
            });
        }),
        ("a state forgotten between the pages", |side| {
            side.server.change("Email", mixed);
            let first = side.first_request();
            side.server
                .change_after(first, "Email", TypeStore::forget_log);
        }),
        ("changes while the mailbox is listed", |side| {
            side.server.change("Email", TypeStore::forget_log);
            side.server.change("Email", |store| {
                store.upsert(flagged(5));
                store.forget_log();
            });
            let first = side.first_request();
            side.server.change_after(first + 1, "Email", mixed);
        }),
    ];
    for (name, script) in scripts {
        let [feed, stream] = both(plain, &full()).await;
        for side in [&feed, &stream] {
            script(side);
        }
        // The second meets what the script did; the third what that left behind.
        for pass in ["second", "third"] {
            let calls = feed.pass(&full()).await.unwrap();
            assert_eq!(calls, stream.pass(&full()).await.unwrap(), "{name}: {pass}");
            assert_eq!(feed.held().await, stream.held().await, "{name}: {pass}");
            assert_eq!(feed.cursor().await, stream.cursor().await, "{name}: {pass}");
        }
        for side in [feed, stream] {
            assert!(side.holds_what_the_server_does().await, "{name}");
        }
    }
}

/// A server that fixes where a walk ends when it begins may say there is no more while it is
/// behind. Both ways walk once more, and have the rest in the same pass.
#[tokio::test]
async fn both_ways_walk_once_more_on_a_server_that_is_behind() {
    let [feed, stream] = both(|| plain().with_fixed_walks(), &full()).await;
    for side in [&feed, &stream] {
        side.server.change("Email", mixed);
        let arrival = |store: &mut TypeStore| store.upsert(email(12));
        let first = side.first_request();
        side.server.change_after(first, "Email", arrival);
    }
    let calls = feed.pass(&full()).await.unwrap();
    assert_eq!(calls, stream.pass(&full()).await.unwrap());
    assert_eq!(
        walked_from(&calls),
        ["10", "12..18", "14..18", "16..18", "18"]
    );
    for side in [&feed, &stream] {
        assert!(side.holds_what_the_server_does().await, "{:?}", side.path);
    }
    assert_eq!(feed.cursor().await, stream.cursor().await);
}

/// Mail that lands within every request leaves each answer behind. A pass walks once more and
/// ends: the second walk began inside it, so it holds everything from before it.
#[tokio::test]
async fn both_ways_walk_once_more_at_most() {
    let [feed, stream] = both(plain, &full()).await;
    for side in [&feed, &stream] {
        for n in 10..13 {
            let arrival = move |store: &mut TypeStore| store.upsert(email(n));
            side.server.change_within("Email/changes", "Email", arrival);
        }
        let calls = side.pass(&full()).await.unwrap();
        assert_eq!(walked_from(&calls), ["10", "10"], "{:?}", side.path);
        assert_eq!(side.cursor_alone().await, "11", "{:?}", side.path);
    }
    assert_eq!(feed.held().await, stream.held().await);
}

/// The delta keeps its cursor and its depth until the band has ended, whichever way it was read,
/// and the band itself is `widen_email`'s on both.
#[tokio::test]
async fn a_widening_and_a_narrower_window_go_as_before() {
    let [feed, stream] = both(plain, &since(2026, 4)).await;
    for (depth, n) in [((2025, 4), 20), ((2026, 6), 30)] {
        let window = since(depth.0, depth.1);
        for side in [&feed, &stream] {
            side.server.change("Email", |store| {
                store.upsert(flagged(6));
                store.upsert(email(n));
                store.upsert(with(n + 1, "receivedAt", json!("2026-07-01T10:00:00Z")));
            });
        }
        let calls = feed.pass(&window).await.unwrap();
        assert_eq!(calls, stream.pass(&window).await.unwrap());
        assert_eq!(calls[0][0], "Email/changes");
        let banded = calls.iter().any(|call| call[0] == "Email/query");
        assert_eq!(
            banded,
            depth == (2025, 4),
            "only a deeper window has a band"
        );
        assert_eq!(feed.held().await, stream.held().await);
        assert_eq!(feed.cursor().await, stream.cursor().await);
        let covered = cursor(&feed.store, &account()).await.covered().clone();
        assert_eq!(covered, window);
        // Message `n` is from January 2026: outside the last window, inside the one before it.
        let held = feed.held().await;
        assert_eq!(held.keys().contains(&id(n).as_str()), n == 20);
        assert!(held.keys().contains(&id(n + 1).as_str()));
    }
}

/// Neither way stores a cursor past a message it cannot read: each fails, with the same failure,
/// until the message can be read. The feed's cursor stands at the page before it, the stream's
/// where the pass began.
#[tokio::test]
async fn both_ways_fail_on_a_message_that_cannot_be_read() {
    let [feed, stream] = both(plain, &full()).await;
    for side in [&feed, &stream] {
        side.server.change("Email", |store| {
            store.upsert(email(10));
            store.upsert(flagged(1));
            store.upsert(unreadable(11));
            store.upsert(email(12));
        });
        for _ in 0..2 {
            assert_eq!(side.pass(&full()).await, Err(FailureClass::Permanent));
        }
    }
    assert_eq!(feed.held().await, stream.held().await);
    assert!(feed.held().await.keys().contains(&id(10).as_str()));
    assert!(!feed.held().await.keys().contains(&id(12).as_str()));
    for (side, stands_at) in [(&feed, "12"), (&stream, "10")] {
        let stored = cursor(&side.store, &account()).await;
        assert_eq!(stored.cursor().as_str(), stands_at);
    }
}

/// A first sync fails on it alike, and stores no cursor.
#[tokio::test]
async fn both_ways_fail_a_first_sync_on_a_message_that_cannot_be_read() {
    let mut held_after = Vec::new();
    for path in [Path::Feed, Path::Stream] {
        let server = Arc::new(plain());
        seed_mailboxes(&server, &["inbox"]);
        let emails = [email(0), email(1), email(2), unreadable(3), email(4)];
        server.seed("Email", emails);
        let store = SqliteStore::open_in_memory(clock()).unwrap();
        let report = pass(path, &server, (&store, &account()), &full()).await;
        let Some(SyncError::Provider(error)) = report.first_error() else {
            panic!("the pass fails");
        };
        assert_eq!(error.class(), FailureClass::Permanent);
        let scope = email_scope(&account());
        let state = engine_store::Store::load_sync_state(&store, account(), &scope).await;
        assert!(state.unwrap().is_none());
        held_after.push(held(&store, &account()).await);
    }
    assert_eq!(held_after[0].keys(), [id(0), id(1)]);
    assert_eq!(held_after[0], held_after[1]);
}

/// Either way continues the cursor the other stored.
#[tokio::test]
async fn each_way_continues_the_others_cursor() {
    for (first, then) in [(Path::Feed, Path::Stream), (Path::Stream, Path::Feed)] {
        let mut side = Side::synced(first, plain().with_fixed_walks(), &full()).await;
        side.path = then;
        side.server.change("Email", mixed);
        let calls = side.pass(&full()).await.unwrap();
        assert_eq!(calls[0][1]["sinceState"], "10", "{then:?}");
        assert!(calls.iter().all(|call| call[0] != "Email/query"));
        assert!(side.holds_what_the_server_does().await, "{then:?}");

        side.path = first;
        side.server.change("Email", |store| store.upsert(moved(7)));
        let calls = side.pass(&full()).await.unwrap();
        assert_eq!(calls[0][1]["sinceState"], "18", "{first:?}");
        assert!(side.holds_what_the_server_does().await, "{first:?}");
    }
}

/// A feed's pass that breaks off between two pages leaves a cursor whose walk ends where it was
/// fixed to. The server then makes a flag whose answer is lost. Whichever way resumes, it reads on
/// past that end before it speaks for the message: a pass that took the end for whole would settle
/// the flag as not made, and show the message without it.
#[tokio::test]
async fn an_unanswered_flag_made_after_a_resumed_walks_end_stays() {
    for then in [Path::Feed, Path::Stream] {
        let mut side = Side::synced(Path::Feed, plain().with_fixed_walks(), &full()).await;
        side.server.change("Email", |store| {
            store.upsert(email(10));
            store.upsert(flagged(1));
            store.upsert(unreadable(11));
        });
        assert!(side.pass(&full()).await.is_err());
        assert_eq!(side.cursor_alone().await, "12..13", "a page into the walk");
        side.server.change("Email", |store| store.upsert(email(11)));

        flag_unanswered((&side.store, &side.clock), &account(), 5).await;
        side.server
            .change("Email", |store| store.upsert(flagged(5)));
        side.path = then;
        let calls = side.pass(&full()).await.unwrap();
        assert!(side.holds_what_the_server_does().await, "{then:?}");
        assert_eq!(walked_from(&calls), ["12..13", "13"], "{then:?}");
        assert_eq!(side.cursor_alone().await, "15", "{then:?}");
    }
}

/// `(fetched, total)` of each commit, and how many messages it brought.
async fn progress(side: &Side, window: &MailboxWindows) -> Vec<(usize, Option<usize>, usize)> {
    let commits = Mutex::new(Vec::new());
    let scope = email_scope(&account());
    let observer = |commit: &SyncCommit<'_>| {
        if commit.scope == &scope {
            let told = (commit.fetched, commit.total, commit.upserted.len());
            commits.lock().unwrap().push(told);
        }
    };
    let into = (&side.store, &account());
    watched(side.path, &side.server, into, window, &observer).await;
    commits.into_inner().unwrap()
}

/// A listing tells its total and the same progress. A delta has none to tell, and the feed's
/// commits its cursor after every page rather than after the last.
#[tokio::test]
async fn progress_is_told_as_before() {
    let [feed, stream] = both(plain, &full()).await;
    for side in [&feed, &stream] {
        side.server.change("Email", TypeStore::forget_log);
        side.server.change("Email", |store| {
            store.destroy(&id(0));
            store.forget_log();
        });
    }
    let told = progress(&feed, &full()).await;
    assert_eq!(told, progress(&stream, &full()).await);
    assert_eq!(told.last(), Some(&(9, Some(9), 0)));

    for side in [&feed, &stream] {
        side.server.change("Email", |store| {
            for n in 10..14 {
                store.upsert(email(n));
            }
        });
    }
    let brought = |told: &[(usize, Option<usize>, usize)]| {
        let news = told.iter().filter(|(.., brought)| *brought > 0);
        news.copied().collect::<Vec<_>>()
    };
    let (feed, stream) = (
        progress(&feed, &full()).await,
        progress(&stream, &full()).await,
    );
    assert_eq!(brought(&feed), brought(&stream));
    assert_eq!(brought(&feed).last(), Some(&(4, None, 1)));
    assert_eq!((feed.len(), stream.len()), (6, 5));
}
