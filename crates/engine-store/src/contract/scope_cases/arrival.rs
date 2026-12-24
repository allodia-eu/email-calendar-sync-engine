//! When a message arrived, where the server gave no time or none that can be read: the row is
//! dated by the device, once.

use core::time::Duration;

use engine_core::{
    ids::AccountId,
    mail::MailFlags,
    search_index::{MailRow, MailStateRow},
    sync::{SyncState, SyncUpdate},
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

/// Applies one update carrying `rows`, read by a pass that began at `began` where one is named.
async fn apply<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    update: SyncUpdate<TestObject>,
    derived: DerivedWrite,
    began: Option<UtcDateTime>,
) {
    let scope = email_scope(account);
    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("worker", 300))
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
