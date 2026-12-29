//! A folder's list read a page at a time, each page from where the last one ended.

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    sync::{SyncScope, SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, lease_request, pk},
    mail::keys,
    mailbox_window::apply_in,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    place::MailPlace,
    read::{MailListRow, MailSelector, StoreRead},
    store::Store,
};

async fn page<S: StoreRead>(
    store: &S,
    mailboxes: &[(AccountId, MailboxId)],
    after: Option<&MailPlace>,
    limit: usize,
) -> Vec<MailListRow> {
    let accounts: Vec<_> = mailboxes.iter().map(|(owner, _)| owner.clone()).collect();
    let select = MailSelector::FiledIn(mailboxes, after);
    store.list_mail(&accounts, select, limit).await.unwrap()
}

/// The keys from `after` to the end of the list, `limit` rows a page.
async fn rest<S: StoreRead>(
    store: &S,
    mailboxes: &[(AccountId, MailboxId)],
    mut after: Option<MailPlace>,
    limit: usize,
) -> Vec<ProviderKey> {
    let mut found = Vec::new();
    loop {
        let rows = page(store, mailboxes, after.as_ref(), limit).await;
        found.extend(keys(&rows));
        if rows.len() < limit {
            return found;
        }
        after = rows.last().map(MailListRow::place);
    }
}

pub(super) async fn delete<S: Store + StoreRead>(store: &S, scope: &SyncScope, key: &str) {
    let account = scope.account().clone();
    let claim = store
        .claim_sync_scope(account, scope, lease_request("worker", 300))
        .await
        .unwrap();
    let update = SyncUpdate::<TestObject>::delta(vec![], vec![pk(key)]);
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("deleted"));
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &cursor),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

/// Two accounts' inboxes as one list, one of them kept in two scopes, most of it in one second:
/// pages of any length give every message once, one held in both scopes included, and in the list's
/// order (date, account, then key, descending). Mail that arrives above a place, or goes there, the
/// place's own message included, changes nothing after it.
pub(in crate::contract) async fn pages_after_a_place_join_into_the_list_whatever_changes_above_it<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-page-a"), acct("acct-page-b"));
    let folder = |account: &AccountId, name: &str| SyncScope::ImapMailbox {
        account: account.clone(),
        mailbox: name.try_into().unwrap(),
    };
    let second = Some("2026-04-01T00:00:00Z");
    let (inbox, older): (&[&str], _) = (&["inbox"], Some("2026-03-01T00:00:00Z"));
    // The keys of the two scopes interleave, and `k4` is in both.
    let first = [
        ("k1", second, inbox),
        ("k4", second, inbox),
        ("k5", second, inbox),
        ("other", second, &["other"]),
        ("a-old", older, inbox),
    ];
    apply_in(store, &a, &folder(&a, "f1"), "p-1", &first).await;
    let other_scope = ["k2", "k3", "k4"].map(|key| (key, second, inbox));
    apply_in(store, &a, &folder(&a, "f2"), "p-1", &other_scope).await;
    let of_b = [
        ("b-new", Some("2026-05-01T00:00:00Z"), inbox),
        ("k2", second, inbox),
        ("k9", second, inbox),
        ("b-old", older, inbox),
    ];
    apply_in(store, &b, &folder(&b, "f1"), "p-1", &of_b).await;

    let id = |account: &AccountId| (account.clone(), MailboxId::try_from("inbox").unwrap());
    let both = [id(&a), id(&b)];
    let list = [
        "b-new", "k9", "k2", "k5", "k4", "k3", "k2", "k1", "b-old", "a-old",
    ]
    .map(pk);
    for limit in 1..=11 {
        let read = rest(store, &both, None, limit).await;
        assert_eq!(read, list, "{limit} a page");
    }

    let top = page(store, &both, None, 4).await;
    assert_eq!(keys(&top), list[..4]);
    let place = top.last().map(MailListRow::place);
    let above = [
        ("a-new", Some("2026-06-01T00:00:00Z"), inbox),
        ("k6", second, inbox),
    ];
    apply_in(store, &a, &folder(&a, "f1"), "p-2", &above).await;
    delete(store, &folder(&b, "f1"), "k9").await;
    delete(store, &folder(&a, "f1"), "k5").await;
    assert_eq!(rest(store, &both, place, 2).await, list[4..]);
}
