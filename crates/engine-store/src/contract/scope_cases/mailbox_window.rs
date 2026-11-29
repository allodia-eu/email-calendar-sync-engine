//! The newest mail filed in chosen mailboxes: what a folder's list and a unified inbox read.

use engine_core::{
    ids::{AccountId, MailboxId},
    search_index::{MembershipKind, MembershipRow},
    sync::{SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    mail::{keys, row},
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    read::{MailSelector, StoreRead},
    store::Store,
};

/// One message to store: its key, date, and the mailboxes it is filed in.
type Filed = (&'static str, Option<&'static str>, &'static [&'static str]);

async fn apply<S: Store + StoreRead>(store: &S, account: &AccountId, cursor: &str, mail: &[Filed]) {
    let mut derived = DerivedWrite::empty();
    for (key, date, mailboxes) in mail {
        derived.messages.push(row(key, *date, None));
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
        .claim_sync_scope(
            account.clone(),
            &email_scope(account),
            lease_request("worker", 300),
        )
        .await
        .unwrap();
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new(cursor)),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

/// `MailSelector::FiledIn` selects the newest mail filed in any named `(account, mailbox)` pair,
/// each mailbox matched within its own account only, ordered like `Newest`, a message filed in
/// several of the named mailboxes once, undated mail last, and nothing for an empty list.
pub(in crate::contract) async fn the_newest_mail_filed_in_chosen_mailboxes_is_one_ordered_window<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-window-a"), acct("acct-window-b"));
    apply(
        store,
        &a,
        "w-1",
        &[
            ("a-inbox-new", Some("2026-05-01T09:00:00Z"), &["inbox"]),
            ("a-inbox-old", Some("2024-01-01T00:00:00Z"), &["inbox"]),
            ("a-inbox-undated", None, &["inbox"]),
            ("a-both", Some("2025-06-01T09:00:00Z"), &["inbox", "work"]),
            ("a-work", Some("2025-07-01T09:00:00Z"), &["work"]),
            ("a-archive", Some("2026-06-01T09:00:00Z"), &["archive"]),
        ],
    )
    .await;
    apply(
        store,
        &b,
        "w-1",
        &[
            ("b-inbox", Some("2025-12-01T09:00:00Z"), &["inbox"]),
            ("b-work", Some("2026-07-01T09:00:00Z"), &["work"]),
        ],
    )
    .await;
    let read = |pairs: Vec<(AccountId, MailboxId)>, limit: usize| {
        let accounts: Vec<AccountId> = vec![a.clone(), b.clone()];
        async move {
            let rows = store
                .list_mail(&accounts, MailSelector::FiledIn(&pairs), limit)
                .await
                .unwrap();
            keys(&rows)
        }
    };

    assert_eq!(
        read(vec![(a.clone(), id("inbox"))], usize::MAX).await,
        vec![
            pk("a-inbox-new"),
            pk("a-both"),
            pk("a-inbox-old"),
            pk("a-inbox-undated")
        ],
        "one mailbox, newest first, undated last; the same key on account b is not selected"
    );
    assert_eq!(
        read(
            vec![(a.clone(), id("inbox")), (b.clone(), id("inbox"))],
            usize::MAX
        )
        .await,
        vec![
            pk("a-inbox-new"),
            pk("b-inbox"),
            pk("a-both"),
            pk("a-inbox-old"),
            pk("a-inbox-undated")
        ],
        "a unified inbox is one ordered answer across accounts"
    );
    assert_eq!(
        read(
            vec![(a.clone(), id("inbox")), (a.clone(), id("work"))],
            usize::MAX
        )
        .await,
        vec![
            pk("a-inbox-new"),
            pk("a-work"),
            pk("a-both"),
            pk("a-inbox-old"),
            pk("a-inbox-undated")
        ],
        "a message filed in two named mailboxes appears once"
    );
    assert_eq!(
        read(vec![(a.clone(), id("inbox")), (b.clone(), id("inbox"))], 2).await,
        vec![pk("a-inbox-new"), pk("b-inbox")],
        "the newest `limit`"
    );
    assert_eq!(
        read(vec![(b.clone(), id("archive"))], usize::MAX).await,
        vec![],
        "another account's mailbox of that name is not this account's"
    );
    assert!(read(vec![], usize::MAX).await.is_empty(), "no mailboxes");
    assert!(
        read(vec![(a.clone(), id("inbox"))], 0).await.is_empty(),
        "a limit of none"
    );
    // The account list bounds the read: a pair for an account not asked about selects nothing.
    let only_a = store
        .list_mail(
            std::slice::from_ref(&a),
            MailSelector::FiledIn(&[(b.clone(), id("inbox"))]),
            usize::MAX,
        )
        .await
        .unwrap();
    assert_eq!(keys(&only_a), vec![]);
}
