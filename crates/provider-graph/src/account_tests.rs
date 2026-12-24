//! A folder's pass as a feed: which end each kind of pass reaches, what it refuses, and what it
//! names.

use engine_core::{
    error::FailureClass,
    ids::ProviderKey,
    sync::{SyncState, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    Collected, FeedChanges, FeedItem, ListedAfter, MessageDetail, NetChanges, PassFailure,
    PassOutcome, Provider, RAW_STATE_FEED, Stopped, SyncKind,
};
use serde_json::{Value, json};

use super::*;
use crate::{
    GraphClient,
    test_support::{FakeRoute, fake_client_fallible, fake_client_logged, json as parsed},
};

const SNAPSHOT: &str = include_str!("../tests/fixtures/mail/messages_delta_snapshot.json");
const CHANGED: &str = include_str!("../tests/fixtures/mail/messages_delta_changed.json");
const REMOVED: &str = include_str!("../tests/fixtures/mail/messages_delta_removed.json");
const STATE: &str = include_str!("../tests/fixtures/mail/message_state.json");
const EXPIRED: &str = include_str!("../tests/fixtures/error/sync_state_invalid.json");
const UNREADABLE_TOKEN: &str = include_str!("../tests/fixtures/error/mail_delta_token_bad.json");

pub(super) const STORED: &str =
    "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=A";
pub(super) const FRESH: &str =
    "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=B";
const NEXT: &str = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$skiptoken=2";

pub(super) fn host() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

pub(super) fn folder(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

/// The account of a client, its provider bound to the inbox.
pub(super) fn account(client: GraphClient) -> GraphAccount {
    GraphAccount::new(GraphProvider::new(client, folder("folder-inbox")), host())
}

/// The account of a server that answers `routes`.
pub(super) fn answering(routes: Vec<(&str, FakeRoute)>) -> GraphAccount {
    account(fake_client_fallible(routes))
}

pub(super) fn at(account: &GraphAccount, state: &str) -> Checkpoint {
    Checkpoint::new(account.scopes().remove(0), SyncState::new(state))
}

/// Every item of a pass over the first scope, and how it failed if it did.
pub(super) async fn items(
    account: &GraphAccount,
    from: Option<&Checkpoint>,
    window: MailboxWindows,
    tuning: FeedTuning,
) -> (Vec<FeedItem>, Option<PassFailure>) {
    let scope = account.scopes().remove(0);
    let mut pass = account.pass(&scope, from, window, tuning);
    let mut items = Vec::new();
    loop {
        match pass.next().await {
            Ok(FeedItem::End(end)) => {
                items.push(FeedItem::End(end));
                return (items, None);
            }
            Ok(item) => items.push(item),
            Err(failure) => return (items, Some(failure)),
        }
    }
}

/// A whole pass over everything: its changes, netted, and its end.
pub(super) async fn pass(account: &GraphAccount, from: Option<&str>) -> (FeedChanges, PassOutcome) {
    let from = from.map(|state| at(account, state));
    let all = SyncWindow::full().into();
    let (items, failure) = items(account, from.as_ref(), all, FeedTuning::default()).await;
    assert!(failure.is_none(), "{failure:?}");
    netted(items)
}

pub(super) fn netted(mut items: Vec<FeedItem>) -> (FeedChanges, PassOutcome) {
    let Some(FeedItem::End(end)) = items.pop() else {
        panic!("a pass that did not fail has an end");
    };
    let mut net = NetChanges::default();
    for item in items {
        let FeedItem::Changes(_, changes) = item else {
            panic!("nothing inside a pass can be resumed from: {item:?}");
        };
        net.absorb(changes);
    }
    (net.into_changes(), end)
}

pub(super) fn names(keys: &[ProviderKey]) -> Vec<&str> {
    keys.iter().map(ProviderKey::as_str).collect()
}

pub(super) fn changed(changes: &FeedChanges) -> Vec<&str> {
    let ids = changes.changed.iter();
    ids.map(|message| message.id.key().as_str()).collect()
}

pub(super) fn message(id: &str) -> Value {
    json!({ "id": id, "parentFolderId": "folder-inbox", "@odata.etag": "e" })
}

pub(super) fn removed(id: &str) -> Value {
    json!({ "id": id, "@removed": { "reason": "deleted" } })
}

pub(super) fn ending(entries: &[Value]) -> Value {
    json!({ "value": entries, "@odata.deltaLink": FRESH })
}

fn continued(entries: &[Value]) -> Value {
    json!({ "value": entries, "@odata.nextLink": NEXT })
}

fn refused(status: u16, body: &str) -> FakeRoute {
    Err((status, parsed(body)))
}

#[test]
fn the_feed_lists_the_folders_it_was_given_and_promises_no_absence() {
    let of = |id: &str| {
        let folder = folder(id);
        let account = host();
        FeedScope::new(SyncScope::GraphFolder { account, folder }, RAW_STATE_FEED)
    };
    let bound = answering(vec![]);
    assert_eq!(bound.scopes(), [of("folder-inbox")]);
    assert_eq!(
        bound.scopes()[0].scope(),
        &bound.provider.email_scope(&host())
    );
    assert_eq!(bound.scope_for(&folder("folder-archive")), None);

    let whole = bound.with_folders(vec![folder("folder-sent"), folder("folder-inbox")]);
    assert_eq!(whole.scopes(), [of("folder-sent"), of("folder-inbox")]);
    let sent = whole.scope_for(&folder("folder-sent"));
    assert_eq!(sent, Some(of("folder-sent")));
    assert_eq!(whole.scope_for(&folder("folder-later")), None);

    assert_eq!(whole.guarantee(), FeedGuarantee::MayLag);
    assert!(!whole.guarantee().proves_absence());
    assert_eq!(whole.info().account, host());
    assert!(whole.mail_feed().is_some());
    assert!(whole.mail_writes().is_none());
    // The provider offers no feed, so its mail is synced by its stream.
    assert!(whole.provider.mail_feed(&host()).is_none());
}

#[tokio::test]
async fn a_scope_or_a_checkpoint_that_is_not_the_feeds_is_refused_before_any_request() {
    let (client, _, requests) = fake_client_logged(vec![]);
    let account = account(client);
    let own = account.scopes().remove(0);
    let other = SyncScope::GraphFolder {
        account: host(),
        folder: folder("folder-archive"),
    };
    let other = FeedScope::new(other, RAW_STATE_FEED);
    let version = FeedScope::new(own.scope().clone(), RAW_STATE_FEED + 1);
    let bound_to = |scope: &FeedScope| Checkpoint::new(scope.clone(), SyncState::new(STORED));
    for (scope, from) in [
        (&other, None),
        (&version, None),
        (&own, Some(bound_to(&other))),
        (&own, Some(bound_to(&version))),
    ] {
        let window = SyncWindow::full().into();
        let mut pass = account.pass(scope, from.as_ref(), window, FeedTuning::default());
        let refusal = pass.next().await;
        assert!(matches!(refusal, Err(PassFailure::InvalidCursor)));
    }
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_delta_that_reaches_a_new_link_is_exhausted_and_still_finishes_nothing() {
    let first = continued(&[message("m1"), removed("m2")]);
    let last = ending(&[message("m3"), removed("m1")]);
    let account = answering(vec![("skiptoken=2", Ok(last)), ("deltatoken=A", Ok(first))]);
    let (changes, end) = pass(&account, Some(STORED)).await;
    assert_eq!(changed(&changes), ["m3"]);
    assert_eq!(names(&changes.removed), ["m2", "m1"]);
    assert_eq!(changes.present, []);
    let (from, to) = (at(&account, STORED), at(&account, FRESH));
    assert_eq!(end, PassOutcome::Exhausted { from, to });

    let (scope, from) = (account.scopes().remove(0), at(&account, STORED));
    let (all, tuning) = (SyncWindow::full().into(), FeedTuning::default());
    let read = Collected::read(&account, &scope, Some(&from), all, tuning).await;
    let Ok(Collected::Unfinished(part)) = read else {
        panic!("a feed that may lag finishes nothing: {read:?}");
    };
    assert_eq!(part.why(), Stopped::MayLag);
    assert_eq!(part.resume(), &at(&account, FRESH));
}

/// The captured answers: a lightweight change is a change of state, and a deletion a removed key.
#[tokio::test]
async fn a_state_change_and_a_deletion_are_reported_as_such() {
    let account = answering(vec![
        ("deltatoken=A", Ok(parsed(CHANGED))),
        ("$select=id,isRead", Ok(parsed(STATE))),
    ]);
    let (changes, _) = pass(&account, Some(STORED)).await;
    assert_eq!(changes.patched.len(), 1);
    assert_eq!(changes.patched[0].key.as_str(), "message-3");
    assert_eq!(changes.changed, []);

    let account = answering(vec![("deltatoken=A", Ok(parsed(REMOVED)))]);
    let (changes, _) = pass(&account, Some(STORED)).await;
    assert_eq!(names(&changes.removed), ["message-1"]);
}

/// With immutable ids a moved message keeps its key, so the folder it left removes a key that the
/// folder it came to lists.
#[tokio::test]
async fn a_moved_message_leaves_one_folder_and_arrives_in_the_other() {
    let mut moved = message("m1");
    moved["parentFolderId"] = json!("folder-archive");
    let account = answering(vec![
        ("deltatoken=IN", Ok(ending(&[removed("m1")]))),
        ("deltatoken=AR", Ok(ending(&[moved]))),
    ])
    .with_folders(vec![folder("folder-inbox"), folder("folder-archive")]);
    let mut seen = Vec::new();
    for (scope, token) in account.scopes().iter().zip(["IN", "AR"]) {
        let link = SyncState::new(format!("https://graph.test/delta?$deltatoken={token}"));
        let from = Checkpoint::new(scope.clone(), link);
        let window = SyncWindow::full().into();
        let read = Collected::read(&account, scope, Some(&from), window, FeedTuning::default());
        let Ok(Collected::Unfinished(part)) = read.await else {
            panic!("unfinished");
        };
        assert_eq!(part.resume().scope(), scope);
        seen.push(part.into_seen().into_parts());
    }
    assert_eq!(names(&seen[0].destroyed), ["m1"]);
    let arrived = &seen[1].messages[0];
    assert_eq!(arrived.id.key().as_str(), "m1");
    assert!(arrived.mailboxes.contains(&folder("folder-archive")));
}

#[tokio::test]
async fn a_first_pass_is_a_listing_after_no_checkpoint() {
    let account = answering(vec![("messages/delta", Ok(parsed(SNAPSHOT)))]);
    let (changes, end) = pass(&account, None).await;
    assert_eq!((changes.changed.len(), changes.present.len()), (3, 3));
    let PassOutcome::Listed { at, after } = end else {
        panic!("{end:?}");
    };
    assert_eq!(after, ListedAfter::NoCheckpoint);
    assert!(at.state().as_str().contains("deltatoken"));
}

/// Whatever keeps a checkpoint from being continued, the listing in its place says that it was
/// lost: a refusal of the link, a link opened at another detail, and a cursor that holds none.
#[tokio::test]
async fn a_checkpoint_that_cannot_be_continued_ends_as_a_listing_that_lost_it() {
    let identity = format!("identity {STORED}");
    for (stored, refusal, asked) in [
        (STORED, refused(410, EXPIRED), 2),
        (STORED, refused(400, UNREADABLE_TOKEN), 2),
        (identity.as_str(), refused(410, EXPIRED), 1),
        ("graph-pending", refused(410, EXPIRED), 1),
    ] {
        let (client, _, requests) = fake_client_logged(vec![
            ("deltatoken=A", refusal),
            ("messages/delta", Ok(ending(&[message("m1")]))),
        ]);
        let account = account(client);
        let (changes, end) = pass(&account, Some(stored)).await;
        assert_eq!(names(&changes.present), ["m1"], "{stored}");
        let after = ListedAfter::LostCheckpoint;
        let at = at(&account, FRESH);
        assert_eq!(end, PassOutcome::Listed { at, after }, "{stored}");
        assert_eq!(requests.lock().unwrap().len(), asked, "{stored}");
    }
}

/// Graph says that a round is complete by a new link. A last page without one is a short answer:
/// a delta goes on from where it began, and a listing begins again.
#[tokio::test]
async fn an_answer_that_ends_without_a_link_is_not_a_whole_one() {
    let short = json!({ "value": [message("m1")] });
    let account = answering(vec![("messages/delta", Ok(short))]);
    let (changes, end) = pass(&account, Some(STORED)).await;
    assert_eq!(changed(&changes), ["m1"]);
    let baseline = at(&account, STORED);
    assert_eq!(end, PassOutcome::CutShort { at: baseline });

    let (_, end) = pass(&account, None).await;
    let pending = end.checkpoint().state().as_str().to_owned();
    for (from, after) in [
        (None, ListedAfter::NoCheckpoint),
        (Some(pending.as_str()), ListedAfter::LostCheckpoint),
    ] {
        let at = at(&account, &pending);
        let (_, end) = pass(&account, from).await;
        assert_eq!(end, PassOutcome::Listed { at, after });
    }
}

/// A link keeps the filter it was opened under, and Microsoft documents that a filtered delta
/// "returns only up to 5,000 messages". A round that names as many may have been cut there.
#[tokio::test]
async fn a_delta_as_long_as_the_cap_is_not_called_exhausted() {
    for (named, exhausted) in [(4_999, true), (5_000, false), (5_001, false)] {
        let entries: Vec<_> = (0..named).map(|n| removed(&format!("m{n}"))).collect();
        let (first, last) = entries.split_at(2_000);
        let account = answering(vec![
            ("skiptoken=2", Ok(ending(last))),
            ("deltatoken=A", Ok(continued(first))),
        ]);
        let (changes, end) = pass(&account, Some(STORED)).await;
        assert_eq!(changes.removed.len(), named);
        let to = at(&account, FRESH);
        let expected = if exhausted {
            let from = at(&account, STORED);
            PassOutcome::Exhausted { from, to }
        } else {
            PassOutcome::Progress { at: to }
        };
        assert_eq!(end, expected, "{named}");
    }
}

/// Nothing within a pass can be resumed from, so one that fails on a later page is asked again
/// from its baseline, and names the first page's changes again.
#[tokio::test]
async fn a_pass_that_fails_midway_is_resumed_from_its_baseline() {
    let gone = parsed(EXPIRED);
    for (from, status, class) in [
        (Some(STORED), 503, FailureClass::Retryable),
        (Some(STORED), 410, FailureClass::NeedsResync),
        (None, 503, FailureClass::Retryable),
    ] {
        let first = || Ok(continued(&[message("m1")]));
        let broken = answering(vec![
            ("skiptoken=2", Err((status, gone.clone()))),
            ("messages/delta", first()),
        ]);
        let baseline = from.map(|state| at(&broken, state));
        let (scope, all) = (broken.scopes().remove(0), SyncWindow::full().into());
        let tuning = FeedTuning::default();
        let read = Collected::read(&broken, &scope, baseline.as_ref(), all, tuning).await;
        let failed = read.expect_err("the page failed");
        assert!(failed.reached.is_none(), "no checkpoint before the end");
        let PassFailure::Failed(error) = failed.failure else {
            panic!("the provider's failure");
        };
        assert_eq!(error.class(), class);

        let mended = answering(vec![
            ("skiptoken=2", Ok(ending(&[message("m2")]))),
            ("messages/delta", first()),
        ]);
        let (changes, end) = pass(&mended, from).await;
        assert_eq!(changed(&changes), ["m1", "m2"]);
        assert_eq!(end.checkpoint(), &at(&mended, FRESH));
    }
}

/// The first request is bounded by the folder's own window. A link carries the bound it was opened
/// under and is followed as it is, whatever the pass is asked for.
#[tokio::test]
async fn a_listing_is_read_within_the_folders_own_window() {
    let since = |month| SyncWindow::since(CalendarDate::new(2026, month, 1).unwrap());
    let other = MailboxWindows::new(since(9)).deepen(folder("folder-sent"), since(2));
    let own = other.clone().deepen(folder("folder-inbox"), since(4));
    for (window, floor) in [(other, "2026-09-01"), (own, "2026-04-01")] {
        let (client, _, requests) = fake_client_logged(vec![
            ("messages/delta", Ok(ending(&[]))),
            ("$count=true", Ok(json!({ "@odata.count": 0 }))),
        ]);
        let account = account(client);
        let tuning = FeedTuning::default();
        let (_, end) = netted(items(&account, None, window.clone(), tuning).await.0);
        assert!(matches!(end, PassOutcome::Listed { .. }));
        let from = at(&account, STORED);
        items(&account, Some(&from), window, tuning).await;

        let requests = requests.lock().unwrap();
        let filter = format!("$filter=receivedDateTime%20ge%20{floor}T00:00:00Z");
        assert!(requests[0].1.contains(&filter), "{}", requests[0].1);
        assert!(requests[1].1.contains(&filter), "{}", requests[1].1);
        assert_eq!(requests[2].1, STORED);
        assert_eq!(requests.len(), 3);
    }
}

#[tokio::test]
async fn a_page_is_handed_on_in_items_of_the_size_asked() {
    let entries = [message("m1"), message("m2"), message("m3")];
    let account = answering(vec![("messages/delta", Ok(ending(&entries)))]);
    let tuning = FeedTuning {
        fetch_batch: 0,
        chunk_size: 2,
    };
    let (items, _) = items(&account, None, SyncWindow::full().into(), tuning).await;
    let sizes: Vec<_> = (items.iter())
        .filter_map(|item| match item {
            FeedItem::Changes(SyncKind::Snapshot, changes) => {
                Some((changes.changed.len(), changes.present.len()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(sizes, [(2, 3), (1, 0)]);
}

#[tokio::test]
async fn an_identity_listing_is_continued_at_its_own_detail() {
    let provider = GraphProvider::new(
        fake_client_fallible(vec![("messages/delta", Ok(ending(&[message("m1")])))]),
        folder("folder-inbox"),
    );
    let account = GraphAccount::new(
        provider.with_message_detail(MessageDetail::Identity),
        host(),
    );
    let stored = format!("identity {STORED}");
    let (_, end) = pass(&account, Some(&stored)).await;
    let to = at(&account, &format!("identity {FRESH}"));
    let from = at(&account, &stored);
    assert_eq!(end, PassOutcome::Exhausted { from, to });
}

#[path = "account_unreadable_tests.rs"]
mod unreadable;
