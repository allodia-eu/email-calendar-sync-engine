//! One mailbox's counts: the same numbers the account-wide count gives that mailbox, read alone.

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, MailFlags, SystemKeyword},
    search_index::{MembershipKind, MembershipRow},
    sync::{SyncScope, SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    mail::row,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    read::{MailboxCounts, StoreRead},
    store::Store,
};

/// One message to store: its key, whether it is read, and the mailboxes it is filed in. A key
/// starting `undated` stores the message without a date, which the counts must still include.
type Filed = (&'static str, bool, &'static [&'static str]);

async fn apply_in<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    mail: &[Filed],
) {
    let mut derived = DerivedWrite::empty();
    for (key, seen, mailboxes) in mail {
        let date = (!key.starts_with("undated")).then_some("2026-01-01T00:00:00Z");
        let mut message = row(key, date, None);
        if *seen {
            message.flags = MailFlags::from_keywords(&[Keyword::system(SystemKeyword::Seen)]);
        }
        derived.messages.push(message);
        for mailbox in *mailboxes {
            derived.memberships.push(MembershipRow {
                key: pk(key),
                kind: MembershipKind::Mailbox,
                value: (*mailbox).to_owned(),
            });
        }
    }
    let update = SyncUpdate::delta(
        mail.iter()
            .map(|(key, ..)| TestObject::new(key, "body"))
            .collect(),
        vec![],
    );
    let claim = store
        .claim_sync_scope(account.clone(), scope, lease_request("worker", 300))
        .await
        .unwrap();
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new("counts-of-1")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

/// `mailbox_counts_of` agrees with `mailbox_counts` for every mailbox of the account, whatever the
/// scope shape: one scope with a message in several mailboxes (JMAP, Gmail), a scope per folder
/// (IMAP, Graph), the same mailbox key held by another account (not counted), and a mailbox that
/// holds nothing (zero counts, where the account-wide map has no entry).
pub(in crate::contract) async fn mailbox_counts_of_agrees_with_the_account_wide_counts<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let shared = acct("acct-counts-of-shared");
    apply_in(
        store,
        &shared,
        &email_scope(&shared),
        &[
            ("a", false, &["inbox"]),
            ("b", true, &["inbox", "work"]),
            ("c", false, &["inbox", "work", "starred"]),
            ("d", true, &["archive"]),
            ("undated", false, &["inbox"]),
        ],
    )
    .await;
    let folders = acct("acct-counts-of-folders");
    let folder = |name: &str| SyncScope::ImapMailbox {
        account: folders.clone(),
        mailbox: id(name),
    };
    apply_in(
        store,
        &folders,
        &folder("inbox"),
        &[("a", false, &["inbox"]), ("b", true, &["inbox"])],
    )
    .await;
    // The same key in another folder's scope is a message of its own.
    apply_in(
        store,
        &folders,
        &folder("sent"),
        &[("a", false, &["sent"]), ("z", true, &["sent"])],
    )
    .await;
    // Another account files into the same mailbox keys.
    let other = acct("acct-counts-of-other");
    apply_in(
        store,
        &other,
        &email_scope(&other),
        &[
            ("o1", false, &["inbox", "sent"]),
            ("o2", false, &["inbox"]),
            ("o3", false, &["work"]),
        ],
    )
    .await;

    let of = |total, unread| MailboxCounts { total, unread };
    for account in [&shared, &folders, &other] {
        let all = store.mailbox_counts(account).await.unwrap();
        assert!(!all.is_empty());
        for (mailbox, counts) in &all {
            assert_eq!(
                &store.mailbox_counts_of(account, mailbox).await.unwrap(),
                counts,
                "{account:?} / {mailbox:?}"
            );
        }
    }
    let counts_of = |account: &AccountId, name: &str| {
        let mailbox = id(name);
        let account = account.clone();
        async move { store.mailbox_counts_of(&account, &mailbox).await.unwrap() }
    };
    assert_eq!(counts_of(&shared, "inbox").await, of(4, 3));
    assert_eq!(counts_of(&shared, "work").await, of(2, 1));
    assert_eq!(counts_of(&folders, "inbox").await, of(2, 1));
    assert_eq!(counts_of(&folders, "sent").await, of(2, 1));
    assert_eq!(counts_of(&other, "inbox").await, of(2, 2));
    for (account, name) in [
        (&shared, "sent"),
        (&shared, "empty"),
        (&folders, "work"),
        (&acct("acct-counts-of-never-synced"), "inbox"),
    ] {
        assert_eq!(counts_of(account, name).await, of(0, 0), "{name}");
    }
}
