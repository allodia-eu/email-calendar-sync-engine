//! When a message arrived, where the server gave no time or none that can be read: the row is
//! dated by the device, once.

use core::time::Duration;
use std::collections::BTreeMap;

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::MailFlags,
    search_index::{MailRow, MailStateRow},
    sync::{SyncScope, SyncState, SyncUpdate},
    time::UtcDateTime,
    version::RevisionTokens,
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    mail::row,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    read::{MailSelector, StoreRead},
    store::Store,
};

const HOUR: Duration = Duration::from_hours(1);

fn at(text: &str) -> UtcDateTime {
    text.parse().unwrap()
}

/// Applies one update to the account's email scope ([`apply_in`]).
async fn apply<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    update: SyncUpdate<TestObject>,
    derived: DerivedWrite,
    began: Option<UtcDateTime>,
) {
    let scope = email_scope(account);
    apply_in(store, account, &scope, update, derived, began).await;
}

/// Applies one update to `scope`, read by a pass that began at `began` where one is named.
async fn apply_in<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    update: SyncUpdate<TestObject>,
    derived: DerivedWrite,
    began: Option<UtcDateTime>,
) {
    let claim = store
        .claim_sync_scope(account.clone(), scope, lease_request("worker", 300))
        .await
        .unwrap();
    let cursor = SyncState::new("arrival");
    let mut batch = ApplyBatch::new(&update, &derived, &[], &cursor);
    if let Some(began) = began {
        batch = batch.observed_from(began);
    }
    store.apply_sync_update(&claim.lease, batch).await.unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

/// A delta reporting `message` whole.
fn whole(message: MailRow) -> (SyncUpdate<TestObject>, DerivedWrite) {
    let object = TestObject::new(message.key.as_str(), "body");
    let mut derived = DerivedWrite::empty();
    derived.messages.push(message);
    (SyncUpdate::delta(vec![object], vec![]), derived)
}

async fn arrived<S: StoreRead>(store: &S, account: &AccountId, key: &str) -> Option<UtcDateTime> {
    let rows = store
        .list_mail(
            core::slice::from_ref(account),
            MailSelector::Keys(&[pk(key)]),
            usize::MAX,
        )
        .await
        .unwrap();
    rows.first().expect("the message is stored").mail.date_utc
}

/// A message the server gave no arrival for is dated by when it was first stored. A later delta,
/// re-snapshot or state change that gives none either leaves that date; an arrival the server does
/// give replaces it, and is not lost again; a message dropped and stored anew arrives anew.
pub(in crate::contract) async fn a_message_without_an_arrival_is_dated_once_by_the_device<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-arrival");
    let first = at("2026-01-01T00:00:00Z");

    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(arrived(store, &account, "m1").await, Some(first));

    clock.advance(HOUR);
    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(
        arrived(store, &account, "m1").await,
        Some(first),
        "seen again in a delta"
    );

    clock.advance(HOUR);
    let (_, derived) = whole(row("m1", None, None));
    let snapshot = SyncUpdate::snapshot(
        vec![TestObject::new("m1", "body")],
        core::iter::once(pk("m1")).collect(),
    );
    apply(store, &account, snapshot, derived, None).await;
    assert_eq!(
        arrived(store, &account, "m1").await,
        Some(first),
        "seen again in a snapshot"
    );

    let mut derived = DerivedWrite::empty();
    derived.push_state_change(MailStateRow {
        key: pk("m1"),
        flags: MailFlags::default(),
        keywords: vec!["$seen".to_owned()],
        mailboxes: None,
        categories: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    });
    let update: SyncUpdate<TestObject> = SyncUpdate::delta(vec![], vec![]);
    apply(store, &account, update, derived, None).await;
    assert_eq!(
        arrived(store, &account, "m1").await,
        Some(first),
        "marked as read"
    );

    let (update, derived) = whole(row("m1", Some("2025-06-01T09:00:00Z"), None));
    apply(store, &account, update, derived, None).await;
    let given = Some(at("2025-06-01T09:00:00Z"));
    assert_eq!(
        arrived(store, &account, "m1").await,
        given,
        "the server's word replaces the device's"
    );
    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(arrived(store, &account, "m1").await, given);

    let gone: SyncUpdate<TestObject> = SyncUpdate::delta(vec![], vec![pk("m1")]);
    apply(store, &account, gone, DerivedWrite::empty(), None).await;
    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(
        arrived(store, &account, "m1").await,
        Some(at("2026-01-01T02:00:00Z")),
        "stored anew"
    );
}

/// The device's date is when the pass that first stored the message began reading the server.
/// Mail the server takes in while the pass runs, which only the next one reads, is then not older
/// than a message this one dated.
pub(in crate::contract) async fn a_message_without_an_arrival_is_dated_by_the_start_of_its_pass<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-arrival-pass");
    let began = at("2026-01-01T00:00:00Z");
    clock.advance(HOUR);
    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, Some(began)).await;
    assert_eq!(arrived(store, &account, "m1").await, Some(began));
}

/// A message the server gives no arrival for cannot have arrived after a pass that reads it
/// began, so a date later than that (a device clock that ran ahead when the message was first
/// stored) comes back to the pass's start. An arrival the server gives stands wherever it lies.
pub(in crate::contract) async fn a_date_ahead_of_the_pass_that_reads_it_comes_back<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-arrival-ahead");
    let ahead = at("2031-01-01T00:00:00Z");
    let (update, derived) = whole(row("m1", None, None));
    apply(store, &account, update, derived, Some(ahead)).await;
    let (update, derived) = whole(row("m2", Some("2031-01-01T00:00:00Z"), None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(arrived(store, &account, "m1").await, Some(ahead));

    for later in [HOUR, HOUR] {
        clock.advance(later);
        let (update, derived) = whole(row("m1", None, None));
        apply(store, &account, update, derived, None).await;
        assert_eq!(
            arrived(store, &account, "m1").await,
            Some(at("2026-01-01T01:00:00Z")),
            "brought back once, and kept from then on"
        );
    }
    let (update, derived) = whole(row("m2", Some("2031-01-01T00:00:00Z"), None));
    apply(store, &account, update, derived, None).await;
    assert_eq!(arrived(store, &account, "m2").await, Some(ahead));
}

/// Where the reader knows the latest a message can have arrived, one stored for the first time is
/// dated no later; one already held keeps its date, and an arrival the server gives stands.
pub(in crate::contract) async fn a_latest_arrival_bounds_only_a_message_stored_anew<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-arrival-latest");
    let latest = at("2025-03-31T23:59:59Z");
    let (update, derived) = whole(row("held", None, None));
    apply(store, &account, update, derived, None).await;

    clock.advance(HOUR);
    for (key, given, by, expected) in [
        ("held", None, latest, "2026-01-01T00:00:00Z"),
        ("new", None, latest, "2025-03-31T23:59:59Z"),
        (
            "given",
            Some("2025-06-01T09:00:00Z"),
            latest,
            "2025-06-01T09:00:00Z",
        ),
        // A bound later than the pass's start says nothing the start does not.
        (
            "late",
            None,
            at("2031-01-01T00:00:00Z"),
            "2026-01-01T01:00:00Z",
        ),
    ] {
        let (update, mut derived) = whole(row(key, given, None));
        derived.arrived_by.push((pk(key), by));
        apply(store, &account, update, derived, None).await;
        assert_eq!(
            arrived(store, &account, key).await,
            Some(at(expected)),
            "{key}"
        );
    }
}

/// Two of an account's scopes can hold one key, each with a date of its own: a message moved
/// between folders, until the folder it left has said so.
pub(in crate::contract) async fn arrivals_are_read_from_the_scope_asked<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let account = acct("acct-arrival-scopes");
    let folder = |id: &str| SyncScope::GraphFolder {
        account: account.clone(),
        folder: MailboxId::try_from(id).unwrap(),
    };
    for id in ["left", "entered"] {
        let (update, derived) = whole(row("m1", None, None));
        apply_in(store, &account, &folder(id), update, derived, None).await;
        clock.advance(HOUR);
    }
    let keys = [pk("m1"), pk("absent")];
    for (id, expected) in [
        ("left", "2026-01-01T00:00:00Z"),
        ("entered", "2026-01-01T01:00:00Z"),
    ] {
        let read = store.mail_arrivals(&folder(id), &keys).await.unwrap();
        assert_eq!(read, BTreeMap::from([(pk("m1"), at(expected))]), "{id}");
    }
    let unknown = store.mail_arrivals(&folder("unknown"), &keys).await;
    assert!(unknown.unwrap().is_empty());
    let none = store.mail_arrivals(&folder("left"), &[]).await;
    assert!(none.unwrap().is_empty());
}
