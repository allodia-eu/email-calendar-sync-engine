//! The JMAP feed ends every pass explicitly, at the server's state or short of it and saying so.
//!
//! Against `BoundedServer`, which pages its own change log: a reader's copy, kept from the feed's
//! items alone, is compared with what the server holds.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::Keyword,
    sync::{MailboxWindows, StampedCursor, SyncState, SyncWindow},
};
use engine_provider::{
    Account, Checkpoint, Collected, Coverage, FeedItem, FeedTuning, PassFailure, PassOutcome,
    Provider, Stopped,
};
use serde_json::{Value, json};

use super::JmapAccount;
use crate::{
    JmapProvider,
    email_band::{carried, split},
    provider::{
        bounded_server::{BoundedServer, email},
        provider_test_support::{FakeExecutor, account, over, provider, recording},
    },
};

const LIMIT: usize = 500;

/// Two changes a page.
const PAGED: FeedTuning = FeedTuning {
    fetch_batch: 2,
    chunk_size: 0,
};

/// A server that fixes a walk's end when the walk begins, holding messages 0 to 9.
fn server() -> Arc<BoundedServer> {
    let server = Arc::new(BoundedServer::new(LIMIT).with_fixed_walks());
    server.seed("Email", (0..10).map(email));
    server
}

fn jmap(server: &Arc<BoundedServer>) -> JmapAccount {
    let provider = JmapProvider::with_executor(Box::new(server.clone()));
    JmapAccount::new(provider, account())
}

fn flagged(n: usize) -> Value {
    let mut email = email(n);
    email["keywords"] = json!({ "$flagged": true });
    email
}

fn moved(n: usize) -> Value {
    let mut email = email(n);
    email["mailboxIds"] = json!({ "archive": true });
    email
}

fn id(n: usize) -> String {
    email(n)["id"].as_str().unwrap().to_owned()
}

fn at(jmap: &JmapAccount, state: &str) -> Checkpoint {
    Checkpoint::new(jmap.scope(), SyncState::new(state))
}

fn whole() -> MailboxWindows {
    MailboxWindows::new(SyncWindow::full())
}

async fn items(
    jmap: &JmapAccount,
    from: Option<&Checkpoint>,
    tuning: FeedTuning,
) -> Result<Vec<FeedItem>, PassFailure> {
    let scope = jmap.scope();
    let mut pass = jmap
        .mail_feed()
        .unwrap()
        .pass(&scope, from, whole(), tuning);
    let mut seen = Vec::new();
    loop {
        seen.push(pass.next().await?);
        if matches!(seen.last(), Some(FeedItem::End(_))) {
            return Ok(seen);
        }
    }
}

fn end(items: &[FeedItem]) -> &PassOutcome {
    match items.last() {
        Some(FeedItem::End(outcome)) => outcome,
        other => panic!("no outcome: {other:?}"),
    }
}

fn checkpoints(items: &[FeedItem]) -> Vec<&str> {
    let states = items.iter().filter_map(|item| match item {
        FeedItem::Checkpoint(at) => Some(at.state().as_str()),
        _ => None,
    });
    states.collect()
}

/// A reader's copy: what each message is flagged with and filed in.
type Copy = BTreeMap<String, (Vec<Keyword>, Vec<MailboxId>)>;

fn read_into(copy: &mut Copy, items: &[FeedItem]) {
    fn entry<'a>(
        keywords: &BTreeSet<Keyword>,
        filed: impl IntoIterator<Item = &'a MailboxId>,
    ) -> (Vec<Keyword>, Vec<MailboxId>) {
        let keywords = keywords.iter().cloned().collect();
        (keywords, filed.into_iter().cloned().collect())
    }
    for item in items {
        let FeedItem::Changes(_, changes) = item else {
            continue;
        };
        for message in &changes.changed {
            let key = message.id.key().as_str().to_owned();
            copy.insert(key, entry(&message.keywords, message.mailboxes.iter()));
        }
        for patch in &changes.patched {
            let filed = patch.state.mailboxes.as_ref().expect("JMAP files in place");
            let state = entry(&patch.state.keywords, filed.iter());
            copy.insert(patch.key.as_str().to_owned(), state);
        }
        for key in &changes.removed {
            copy.remove(key.as_str());
        }
    }
}

/// What the server holds, read whole.
async fn held(jmap: &JmapAccount) -> Copy {
    let mut copy = Copy::new();
    let snapshot = items(jmap, None, FeedTuning::default()).await.unwrap();
    assert!(matches!(
        end(&snapshot),
        PassOutcome::Complete {
            fell_back: false,
            ..
        }
    ));
    read_into(&mut copy, &snapshot);
    copy
}

/// The walk's end is fixed when it begins, so what lands between its pages lies behind it: the
/// pass walks on, and the reader has all of it.
#[tokio::test]
async fn a_delta_reaches_what_changed_between_its_pages() {
    let server = server();
    let jmap = jmap(&server);
    let mut copy = held(&jmap).await;
    let from = at(&jmap, &server.state("Email"));
    server.change("Email", |store| {
        store.upsert(email(10));
        store.upsert(flagged(1));
        store.upsert(moved(2));
        store.destroy(&id(3));
    });
    server.change_after(server.request_count(), "Email", |store| {
        store.upsert(email(11));
        store.upsert(moved(1));
        store.upsert(email(2));
        store.destroy(&id(10));
    });

    let seen = items(&jmap, Some(&from), PAGED).await.unwrap();

    let PassOutcome::Exhausted { from: began, to } = end(&seen) else {
        panic!("a delta that reached its end says so: {seen:?}");
    };
    assert_eq!((began, to.state().as_str()), (&from, "18"));
    assert_eq!(checkpoints(&seen), ["12..14", "14", "16..18", "18"]);
    read_into(&mut copy, &seen);
    assert_eq!(copy, held(&jmap).await);
}

/// The first walk is an earlier pass's, whose end lies before this pass began.
#[tokio::test]
async fn a_resumed_walk_goes_on_to_what_changed_since_it_was_interrupted() {
    let server = server();
    let jmap = jmap(&server);
    let from = at(&jmap, "10");
    server.change("Email", |store| {
        for n in 10..14 {
            store.upsert(email(n));
        }
    });
    let scope = jmap.scope();
    let mut cut = jmap
        .mail_feed()
        .unwrap()
        .pass(&scope, Some(&from), whole(), PAGED);
    let resume = loop {
        if let FeedItem::Checkpoint(at) = cut.next().await.unwrap() {
            break at;
        }
    };
    assert_eq!(resume.state().as_str(), "12..14");
    server.change("Email", |store| {
        store.upsert(flagged(0));
        store.destroy(&id(10));
    });

    let seen = items(&jmap, Some(&resume), PAGED).await.unwrap();

    let PassOutcome::Exhausted { to, .. } = end(&seen) else {
        panic!("exhausted: {seen:?}");
    };
    assert_eq!(to.state().as_str(), server.state("Email"));
}

/// Everything from before the pass is held after one more walk, so an account in constant change
/// does not keep the pass going.
#[tokio::test]
async fn an_account_that_keeps_changing_still_lets_the_pass_end() {
    let server = server();
    let jmap = jmap(&server);
    let from = at(&jmap, "10");
    server.change("Email", |store| {
        for n in 10..13 {
            store.upsert(email(n));
        }
    });
    let before = server.state("Email");
    for request in 0..20 {
        server.change_after(request, "Email", move |store| {
            store.upsert(email(20 + request));
        });
    }
    let seen = items(&jmap, Some(&from), PAGED).await.unwrap();
    let PassOutcome::Exhausted { to, .. } = end(&seen) else {
        panic!("exhausted: {seen:?}");
    };
    let reached: usize = to.state().as_str().parse().unwrap();
    assert!(reached >= before.parse().unwrap(), "{reached} of {before}");
    assert!(server.request_count() < 6, "{}", server.request_count());
}

#[tokio::test]
async fn a_delta_of_nothing_is_exhausted_in_one_request() {
    let server = server();
    let jmap = jmap(&server);
    let from = at(&jmap, "10");
    let seen = items(&jmap, Some(&from), PAGED).await.unwrap();
    let to = from.clone();
    assert_eq!(
        seen,
        [
            FeedItem::Checkpoint(from.clone()),
            FeedItem::End(PassOutcome::Exhausted { from, to }),
        ]
    );
    assert_eq!(server.request_count(), 1);
}

#[tokio::test]
async fn a_delta_the_server_cannot_calculate_is_a_complete_snapshot_that_fell_back() {
    let server = server();
    let jmap = jmap(&server);
    let feed = jmap.mail_feed().unwrap();
    let old = at(&jmap, "3");
    let scope = jmap.scope();
    let pass = Collected::read(feed, &scope, Some(&old), whole(), FeedTuning::default()).await;
    let Ok(Collected::Finished(finished)) = pass else {
        panic!("a snapshot is whole: {pass:?}");
    };
    let window = whole();
    let everything = Coverage::Everything {
        window,
        fell_back: true,
    };
    assert_eq!(finished.coverage(), &everything);
    assert_eq!(finished.to().state().as_str(), "10");
    assert_eq!(finished.changes().present.len(), 10);
    assert!(finished.covers(feed, &MailboxId::try_from("any").unwrap(), None));
}

fn delta(new_state: &str, more: bool, created: &[&str]) -> Value {
    let list: Vec<Value> = created
        .iter()
        .map(|id| json!({ "id": id, "mailboxIds": { "a": true } }))
        .collect();
    json!({ "methodResponses": [
        ["Email/changes", { "newState": new_state, "hasMoreChanges": more, "created": created, "updated": [], "destroyed": ["gone"] }, "0"],
        ["Email/get", { "state": new_state, "list": list, "notFound": [] }, "1"],
        ["Email/get", { "state": new_state, "list": [], "notFound": [] }, "2"]
    ]})
}

fn stuck() -> Value {
    json!({ "methodResponses": [["error", { "type": "cannotCalculateChanges" }, "0"]] })
}

#[tokio::test]
async fn a_delta_stuck_past_its_first_page_is_cut_short_there() {
    let jmap = JmapAccount::new(
        provider(vec![delta("s2", true, &["e1"]), stuck()]),
        account(),
    );
    let (scope, from) = (jmap.scope(), at(&jmap, "s1"));
    let feed = jmap.mail_feed().unwrap();
    let pass = Collected::read(feed, &scope, Some(&from), whole(), FeedTuning::default()).await;
    let Ok(Collected::Unfinished(part)) = pass else {
        panic!("not whole: {pass:?}");
    };
    assert_eq!(
        (part.why(), part.resume()),
        (Stopped::CutShort, &at(&jmap, "s2"))
    );
    assert_eq!(part.seen().messages().len(), 1);
    assert_eq!(part.seen().destroyed()[0].as_str(), "gone");
}

#[tokio::test]
async fn a_failed_page_fails_the_pass_with_its_class() {
    let failed = json!({ "methodResponses": [["error", { "type": "serverFail" }, "0"]] });
    let jmap = JmapAccount::new(
        provider(vec![delta("s2", true, &["e1"]), failed]),
        account(),
    );
    let from = at(&jmap, "s1");
    let answer = items(&jmap, Some(&from), PAGED).await;
    assert!(
        matches!(&answer, Err(PassFailure::Failed(e)) if e.class().is_retryable()),
        "{answer:?}"
    );
}

/// A cursor may hold a widening's place beside the `Email` state. The server is asked with the
/// state alone; a delta keeps the place, and a snapshot drops it.
#[tokio::test]
async fn a_band_in_progress_is_kept_by_a_delta_and_dropped_by_a_snapshot() {
    let server = server();
    let jmap = jmap(&server);
    server.change("Email", |store| store.upsert(email(10)));
    let from = at(&jmap, "band:x00001 x00002\n10");
    let seen = items(&jmap, Some(&from), PAGED).await.unwrap();
    assert_eq!(checkpoints(&seen), ["band:x00001 x00002\n11"]);
    assert!(matches!(
        end(&seen),
        PassOutcome::Exhausted { to, .. } if to.state().as_str() == "band:x00001 x00002\n11"
    ));

    let old = at(&jmap, "band:x00001\n3");
    let seen = items(&jmap, Some(&old), PAGED).await.unwrap();
    assert!(matches!(
        end(&seen),
        PassOutcome::Complete { to, fell_back: true, .. } if to.state().as_str() == "11"
    ));
}

#[tokio::test]
async fn an_item_holds_at_most_the_messages_asked_for() {
    let jmap = jmap(&server());
    let tuning = FeedTuning {
        fetch_batch: 0,
        chunk_size: 4,
    };
    let seen = items(&jmap, None, tuning).await.unwrap();
    let sizes = seen.iter().filter_map(|item| match item {
        FeedItem::Changes(_, changes) => Some(changes.changed.len()),
        _ => None,
    });
    assert_eq!(sizes.collect::<Vec<_>>(), [4, 4, 2]);
}

/// The feed and [`Provider::stream_email`] share their cursors.
#[tokio::test]
async fn the_feed_continues_a_cursor_the_provider_stored() {
    let server = server();
    let jmap = jmap(&server);
    let stored = jmap.provider.sync_email(&account(), None).await.unwrap();
    server.change("Email", |store| store.upsert(flagged(4)));
    let from = Checkpoint::new(jmap.scope(), stored.next_cursor);
    let seen = items(&jmap, Some(&from), PAGED).await.unwrap();
    let PassOutcome::Exhausted { to, .. } = end(&seen) else {
        panic!("continued: {seen:?}");
    };
    let next = jmap.provider.sync_email(&account(), Some(to.state())).await;
    assert_eq!(next.unwrap().next_cursor, *to.state());
}

#[tokio::test]
async fn a_session_without_mail_offers_no_mail() {
    let session = json!({
        "capabilities": { "urn:ietf:params:jmap:core": {} },
        "primaryAccounts": {},
        "apiUrl": "https://jmap.test.local/api/"
    });
    let (provider, _) = over(FakeExecutor::from_session(&session, Vec::new()));
    let jmap = JmapAccount::new(provider, account());
    assert!(jmap.mail_feed().is_none() && jmap.mail_writes().is_none());
    assert_eq!(jmap.info().account, account());
}

/// One byte more in the key and a stored account is fetched again from the start.
#[test]
fn the_scope_of_its_mail_is_the_stored_one_to_the_byte() {
    let mut read = BTreeSet::new();
    for line in include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let stored = row["scope_key"].as_str().unwrap();
        if !(stored.contains("JmapType") && stored.contains(r#""data_type":"Email""#)) {
            continue;
        }
        let id = AccountId::try_from(row["account"].as_str().unwrap()).unwrap();
        read.insert(id.as_str().to_owned());
        let jmap = JmapAccount::new(recording(Vec::new()).0, id);
        let [offered] = &jmap.mail_feed().unwrap().scopes()[..] else {
            panic!("one scope");
        };
        assert_eq!(serde_json::to_string(offered.scope()).unwrap(), stored);
    }
    for account in ["jmap", "jmap-band", "jmap-widening", "jmap-window"] {
        assert!(read.contains(account), "{account}");
    }
}

/// The place of a widening is told from the state, which is all the server is asked with.
#[test]
fn the_recorded_place_of_a_widening_is_read_beside_its_state() {
    let stored = include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["account"] == "jmap-band")
        .expect("recorded");
    let stored = SyncState::new(stored["cursor"].as_str().unwrap());
    let cursor = StampedCursor::parse(stored).into_cursor();
    let (state, place) = split(&cursor);
    assert_eq!(state.as_str(), "sabcdy");
    assert_eq!(carried(state, place.as_ref()), cursor);
}

/// How many messages a snapshot lists is told from its first page on, an empty mailbox's as none.
#[tokio::test]
async fn a_snapshot_says_how_many_messages_it_expects() {
    for held in [0, 3] {
        let server = Arc::new(BoundedServer::new(LIMIT));
        server.seed("Email", (0..held).map(email));
        let jmap = jmap(&server);
        let (feed, scope) = (jmap.mail_feed().unwrap(), jmap.scope());
        let mut pass = feed.pass(&scope, None, whole(), PAGED);
        let first = pass.next().await.unwrap();
        let FeedItem::Changes(_, changes) = first else {
            panic!("a total comes with changes: {first:?}");
        };
        assert_eq!(changes.total, Some(held));
    }
}
