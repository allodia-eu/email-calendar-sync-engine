//! The newest mail filed in chosen mailboxes: what a folder's list and a unified inbox read.

use engine_core::{
    ids::{AccountId, MailboxId, ThreadId},
    search_index::{MembershipKind, MembershipRow},
    sync::{SyncScope, SyncState, SyncUpdate},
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
type Filed<'a> = (&'a str, Option<&'a str>, &'a [&'a str]);

/// A [`Filed`] message and the thread it is on: its key, date, thread and mailboxes.
pub(in crate::contract) type Threaded<'a> =
    (&'a str, Option<&'a str>, Option<&'a str>, &'a [&'a str]);

async fn apply<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    cursor: &str,
    mail: &[Filed<'_>],
) {
    apply_in(store, account, &email_scope(account), cursor, mail).await;
}

pub(in crate::contract) async fn apply_in<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    cursor: &str,
    mail: &[Filed<'_>],
) {
    let alone = mail
        .iter()
        .map(|(key, date, filed)| (*key, *date, None, *filed));
    apply_threaded(store, account, scope, cursor, &alone.collect::<Vec<_>>()).await;
}

/// [`apply_in`], each message on the thread it names.
pub(in crate::contract) async fn apply_threaded<S: Store + StoreRead>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    cursor: &str,
    mail: &[Threaded<'_>],
) {
    let mut derived = DerivedWrite::empty();
    for (key, date, thread, mailboxes) in mail {
        let thread = thread.map(|thread| ThreadId::try_from(thread).unwrap());
        derived.messages.push(row(key, *date, thread.as_ref()));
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
/// several of the named mailboxes once, and nothing for an empty list.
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
            ("a-inbox-oldest", Some("2023-01-01T00:00:00Z"), &["inbox"]),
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
                .list_mail(&accounts, MailSelector::FiledIn(&pairs, None), limit)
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
            pk("a-inbox-oldest")
        ],
        "one mailbox, newest first; the same key on account b is not selected"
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
            pk("a-inbox-oldest")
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
            pk("a-inbox-oldest")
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
            MailSelector::FiledIn(&[(b.clone(), id("inbox"))], None),
            usize::MAX,
        )
        .await
        .unwrap();
    assert_eq!(keys(&only_a), vec![]);
}

/// One account with several mail scopes (the IMAP shape: a scope per folder), the same key in two
/// of them, and dates that tie: `FiledIn` orders this mail as `Newest` does (the later scope also
/// has the greater keys), lists the key held in two scopes once, and takes a repeated pair once.
pub(in crate::contract) async fn filed_in_reads_the_scopes_of_an_account_as_one_list<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-window-scopes");
    let folder = |name: &str| SyncScope::ImapMailbox {
        account: account.clone(),
        mailbox: id(name),
    };
    let tie = Some("2026-04-01T00:00:00Z");
    let newer = Some("2026-05-01T00:00:00Z");
    apply_in(
        store,
        &account,
        &folder("f1"),
        "s-1",
        &[
            ("x1", tie, &["inbox"]),
            ("x2", tie, &["inbox"]),
            ("dup", newer, &["inbox"]),
            ("elsewhere", newer, &["other"]),
        ],
    )
    .await;
    apply_in(
        store,
        &account,
        &folder("f2"),
        "s-1",
        &[
            ("y1", tie, &["inbox"]),
            ("dup", newer, &["inbox"]),
            ("oldest", Some("2023-01-01T00:00:00Z"), &["inbox"]),
        ],
    )
    .await;

    let accounts = [account.clone()];
    let pairs = [
        (account.clone(), id("inbox")),
        (account.clone(), id("inbox")),
    ];
    let newest = store
        .list_mail(&accounts, MailSelector::Newest, usize::MAX)
        .await
        .unwrap();
    let mut expected: Vec<_> = keys(&newest)
        .into_iter()
        .filter(|key| key.as_str() != "elsewhere")
        .collect();
    assert_eq!(
        expected,
        ["dup", "dup", "y1", "x2", "x1", "oldest"].map(pk),
        "ties break on scope then key, descending; dup is held in both scopes"
    );
    expected.dedup();
    for limit in [usize::MAX, 5, 4, 1] {
        let rows = store
            .list_mail(&accounts, MailSelector::FiledIn(&pairs, None), limit)
            .await
            .unwrap();
        assert_eq!(
            keys(&rows),
            expected[..expected.len().min(limit)],
            "limit {limit}"
        );
    }
}
