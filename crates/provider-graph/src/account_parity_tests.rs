//! The feed against `stream_email` over the same server: the same messages, the same cursors in
//! both directions, and nothing a reader may take for absent.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use engine_core::{
    ids::ProviderKey,
    sync::{SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    EmailChunk, MessageDetail, PagedPass, PagedStep, PassMode, Provider, Stopped,
};
use serde_json::{Value, json};

use super::{
    tests::{at, folder, host, items, netted},
    *,
};
use crate::{
    GraphClient,
    capped_folder_fake::{CAP, Capped, Change, Folder, Order},
    test_support::fake_client_logged,
};

/// 2026-01-01T00:00:00Z, the first instant of the window.
const FLOOR: i64 = 1_767_225_600;

fn window() -> MailboxWindows {
    SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap()).into()
}

fn hourly(count: usize) -> Vec<(String, i64)> {
    (0_i64..)
        .take(count)
        .map(|n| (format!("m{n}"), (FLOOR + n * 3_600) * 1000))
        .collect()
}

/// An account over a folder of `messages`, and the folder.
fn serving(messages: Vec<(String, i64)>) -> (GraphAccount, Arc<Mutex<Folder>>) {
    let folder = Arc::new(Mutex::new(Folder::new(messages)));
    let transport = Box::new(Capped(Arc::clone(&folder)));
    let client = GraphClient::with_transport(transport, "https://graph.test".to_owned());
    (super::tests::account(client), folder)
}

const TUNING: FeedTuning = FeedTuning {
    fetch_batch: 20,
    chunk_size: 7,
};

async fn streamed(account: &GraphAccount, from: Option<&SyncState>) -> Vec<EmailChunk> {
    let host = host();
    let (batch, chunk) = (TUNING.fetch_batch, TUNING.chunk_size);
    let mut stream = (account.provider).stream_email(&host, from, window(), batch, chunk);
    let mut chunks = Vec::new();
    while let Some(chunk) = stream.next().await {
        chunks.push(chunk.unwrap());
    }
    chunks
}

/// What a pass named: the messages handed over, the keys destroyed and the keys present, in the
/// order they came.
type Named = (Vec<String>, Vec<String>, Vec<String>);

fn named(
    parts: impl Iterator<Item = (Vec<ProviderKey>, Vec<ProviderKey>, Vec<ProviderKey>)>,
) -> Named {
    let mut all = Named::default();
    let text = |keys: Vec<ProviderKey>| keys.into_iter().map(|key| key.as_str().to_owned());
    for (changed, removed, present) in parts {
        all.0.extend(text(changed));
        all.1.extend(text(removed));
        all.2.extend(text(present));
    }
    all
}

fn by_the_stream(chunks: &[EmailChunk]) -> Named {
    named(chunks.iter().map(|chunk| {
        let changed = chunk.changed.iter().map(|m| m.id.key().clone()).collect();
        (changed, chunk.removed.clone(), chunk.present.clone())
    }))
}

fn by_the_feed(items: &[FeedItem]) -> Named {
    named(items.iter().filter_map(|item| {
        let FeedItem::Changes(_, item) = item else {
            return None;
        };
        let changed = item.changed.iter().map(|m| m.id.key().clone()).collect();
        Some((changed, item.removed.clone(), item.present.clone()))
    }))
}

/// A kind of listing: its name, the messages, how the server is set up for the pass, and whether
/// the stream reconciles it.
type Case = (&'static str, Vec<(String, i64)>, fn(&mut Folder), bool);

/// Every kind of listing the capped folder can answer with.
fn listings() -> Vec<Case> {
    let mut crowded = hourly(CAP + 30);
    crowded.extend((0..1_100).map(|n| (format!("same{n}"), (FLOOR + 90) * 1000)));
    vec![
        ("empty", Vec::new(), |_| {}, true),
        ("below the cap", hourly(CAP - 1), |_| {}, true),
        ("cut", hourly(CAP + 30), |_| {}, true),
        ("cut in a crowded second", crowded, |_| {}, false),
        (
            "out of order",
            hourly(1_100),
            |server| server.list_order = Order::Any,
            false,
        ),
        (
            "nothing to check it by",
            hourly(CAP + 30),
            |server| {
                server.fail_counts = Some(400);
                server.fail_lists = Some(400);
            },
            false,
        ),
        (
            "changed while it was read",
            hourly(CAP + 30),
            |server| {
                server.before_second_round = vec![Change::Leaves("m79")];
                server.before_count = vec![
                    Change::Leaves("m7"),
                    Change::Arrives("new", (FLOOR + 90 * 3_600) * 1000),
                ];
            },
            true,
        ),
    ]
}

/// A listing the stream reconciles and one it does not, first or in a lost link's place: the feed
/// names the same messages in the same order, ends at the same cursor, and finishes nothing.
#[tokio::test]
async fn a_listing_names_what_the_stream_names_and_never_finishes() {
    for (case, messages, set_up, reconciles) in listings() {
        for expired in [false, true] {
            let served = || {
                let (account, folder) = serving(messages.clone());
                let link = folder.lock().unwrap().link();
                if expired {
                    folder.lock().unwrap().expire();
                }
                set_up(&mut folder.lock().unwrap());
                (account, expired.then(|| SyncState::new(link)))
            };
            let (account, from) = served();
            let chunks = streamed(&account, from.as_ref()).await;
            let last = chunks.last().unwrap();
            assert_eq!(last.is_reconcile_final(), reconciles, "{case}");

            let (account, from) = served();
            let from = from.map(|link| at(&account, link.as_str()));
            let (items, failure) = items(&account, from.as_ref(), window(), TUNING).await;
            assert!(failure.is_none(), "{case}: {failure:?}");
            assert_eq!(by_the_feed(&items), by_the_stream(&chunks), "{case}");
            let after = if expired {
                ListedAfter::LostCheckpoint
            } else {
                ListedAfter::NoCheckpoint
            };
            let at = Checkpoint::new(
                account.scopes().remove(0),
                last.advance_to.clone().expect("a cursor"),
            );
            let end = PassOutcome::Listed { at, after };
            assert_eq!(items.last(), Some(&FeedItem::End(end)), "{case}");

            let (account, from) = served();
            let from = from.map(|link| super::tests::at(&account, link.as_str()));
            let scope = account.scopes().remove(0);
            let mut pass = PagedPass::start(&account, &scope, from.as_ref(), window(), TUNING);
            let why = loop {
                match pass.next().await.unwrap() {
                    PagedStep::Changes(..) => {}
                    PagedStep::Unfinished(part) => break part.why(),
                    step => panic!("{case}: {step:?}"),
                }
            };
            assert_eq!(why, Stopped::Listed(after), "{case}");
        }
    }
}

/// A host goes from the stream to the feed and back without a new sync.
#[tokio::test]
async fn each_continues_the_others_cursor() {
    let (account, folder) = serving(hourly(9));
    let first = streamed(&account, None).await;
    let stored = first.last().unwrap().advance_to.clone().unwrap();

    folder.lock().unwrap().delete("m3");
    let from = at(&account, stored.as_str());
    let read = items(&account, Some(&from), window(), TUNING).await;
    let (changes, end) = netted(read.0);
    assert_eq!(super::tests::names(&changes.removed), ["m3"]);
    assert!(matches!(end, PassOutcome::Exhausted { .. }), "{end:?}");

    folder.lock().unwrap().delete("m4");
    let chunks = streamed(&account, Some(end.checkpoint().state())).await;
    assert!(chunks.iter().all(|chunk| chunk.mode == PassMode::Additive));
    assert_eq!(by_the_stream(&chunks).1, ["m4"]);
}

/// Messages that cannot be read count among those the delta listed, wherever they were listed:
/// they hide no cut, cost no listing of their own, and are named once.
#[tokio::test]
async fn an_unreadable_message_is_named_once_in_a_cut_listing_too() {
    for (cap, lists) in [(usize::MAX, false), (CAP, true)] {
        let mut messages = hourly(CAP + 30);
        for (hour, id) in [(3, "bad-old"), (70, "bad-new")] {
            messages.push((id.to_owned(), (FLOOR + hour * 3_600 + 60) * 1000));
        }
        let (account, folder) = serving(messages);
        folder.lock().unwrap().cap = cap;
        let (items, failure) = items(&account, None, window(), TUNING).await;
        assert!(failure.is_none(), "{failure:?}");
        let mut unreadable = Vec::new();
        for item in &items {
            if let FeedItem::Changes(_, changes) = item {
                unreadable.extend(changes.unreadable.iter().map(|key| key.as_str().to_owned()));
            }
        }
        assert_eq!(unreadable, ["bad-new", "bad-old"], "{cap}");
        let present: BTreeSet<_> = by_the_feed(&items).2.into_iter().collect();
        let folder = folder.lock().unwrap();
        assert!(present == folder.keys(), "{cap}: every message is named");
        assert_eq!(by_the_feed(&items).0.len(), CAP + 30, "{cap}");
        assert_eq!(folder.list_requests() > 0, lists, "{cap}");
    }
}

/// The scopes and cursors an earlier engine stored are the feed's, to the byte: a link is asked for
/// as it stands, and a cursor that holds none lists the folder again.
#[tokio::test]
async fn every_recorded_cursor_is_continued_under_its_recorded_scope() {
    let recorded = include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl");
    let mut continued = 0;
    for row in recorded.lines() {
        let row: Value = serde_json::from_str(row).unwrap();
        let (key, cursor) = (&row["scope_key"], row["cursor"].as_str().unwrap());
        let scope: SyncScope = serde_json::from_str(key.as_str().unwrap()).unwrap();
        let SyncScope::GraphFolder {
            account: owner,
            folder: held,
        } = &scope
        else {
            continue;
        };
        let answer = json!({ "value": [], "@odata.deltaLink": "https://graph.test/new" });
        let (client, _, requests) = fake_client_logged(vec![("/messages/delta", Ok(answer))]);
        let (detail, link) = match cursor.strip_prefix("identity ") {
            Some(link) => (MessageDetail::Identity, link),
            None => (MessageDetail::Full, cursor),
        };
        let provider = GraphProvider::new(client, folder("folder-inbox"));
        let account = GraphAccount::new(provider.with_message_detail(detail), owner.clone())
            .with_folders(vec![held.clone()]);
        let offered = account.scope_for(held).expect("the folder's scope");
        let stored = serde_json::to_string(offered.scope()).unwrap();
        assert_eq!(Some(stored.as_str()), key.as_str());

        let from = Checkpoint::new(offered, SyncState::new(cursor));
        let all = SyncWindow::full().into();
        let (_, end) = netted(items(&account, Some(&from), all, TUNING).await.0);
        let asked = requests.lock().unwrap()[0].1.clone();
        // The client puts the link on the origin it talks to.
        if let Some(link) = link.strip_prefix("https://graph.microsoft.com/v1.0") {
            assert_eq!(asked, format!("https://graph.test{link}"));
            assert!(matches!(end, PassOutcome::Exhausted { .. }), "{end:?}");
        } else {
            let first = format!("/mailFolders/{}/messages/delta?$select=", held.as_str());
            assert!(asked.contains(&first), "{asked}");
            assert!(matches!(end, PassOutcome::Listed { .. }), "{end:?}");
        }
        assert_eq!(end.checkpoint().scope().scope(), &scope);
        continued += 1;
    }
    assert_eq!(continued, 3);
}
