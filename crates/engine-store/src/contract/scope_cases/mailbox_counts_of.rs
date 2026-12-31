//! One mailbox's counts: the same numbers the account-wide count gives that mailbox, read alone.

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, MailFlags, SystemKeyword},
    search_index::{MailStateRow, MembershipKind, MembershipRow},
    sync::{SyncScope, SyncState, SyncUpdate},
    version::RevisionTokens,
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
/// starting `undated` names no arrival for the message, which the counts must still include.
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

/// Applies one batch to `scope`: `removed` tombstoned and `state` written.
async fn change<S: Store>(
    store: &S,
    account: &AccountId,
    scope: &SyncScope,
    removed: Vec<&str>,
    state: Vec<MailStateRow>,
) {
    let mut derived = DerivedWrite::empty();
    derived.state_changes = state;
    let update = SyncUpdate::<TestObject>::delta(vec![], removed.into_iter().map(pk).collect());
    let claim = store
        .claim_sync_scope(account.clone(), scope, lease_request("worker", 300))
        .await
        .unwrap();
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new("counts-of-2")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

/// The state of `key`: its keywords, and the mailboxes it is filed in where the change says so.
fn state(key: &str, keywords: &[SystemKeyword], mailboxes: Option<&[&str]>) -> MailStateRow {
    let keywords: Vec<Keyword> = keywords.iter().map(|k| Keyword::system(*k)).collect();
    MailStateRow {
        key: pk(key),
        flags: MailFlags::from_keywords(&keywords),
        keywords: keywords.iter().map(|k| k.as_str().to_owned()).collect(),
        mailboxes: mailboxes.map(|m| m.iter().map(|m| (*m).to_owned()).collect()),
        categories: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    }
}

/// Both counting reads follow every change to the stored mail: a message read and unread again,
/// made a draft, moved, filed in a second mailbox, and deleted, with a second scope of the account
/// filing mail in the same mailbox throughout. A change to a message the store does not hold
/// counts nowhere.
pub(in crate::contract) async fn mailbox_counts_follow_every_change<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-counts-follow");
    let main = email_scope(&account);
    let second = SyncScope::ImapMailbox {
        account: account.clone(),
        mailbox: id("inbox"),
    };
    // (total, unread) of the inbox and of `work`, as each read gives them.
    let expect = async |step: &str, inbox: (usize, usize), work: (usize, usize)| {
        let all = store.mailbox_counts(&account).await.unwrap();
        for (name, (total, unread)) in [("inbox", inbox), ("work", work), ("empty", (0, 0))] {
            let counts = MailboxCounts { total, unread };
            let one = store.mailbox_counts_of(&account, &id(name)).await.unwrap();
            assert_eq!(one, counts, "{step}: {name} alone");
            let wide = (total > 0).then_some(&counts);
            assert_eq!(all.get(&id(name)), wide, "{step}: {name} of all");
        }
    };
    expect("nothing stored", (0, 0), (0, 0)).await;
    let first: [Filed; 2] = [("a", false, &["inbox"]), ("b", true, &["inbox"])];
    apply_in(store, &account, &main, &first).await;
    expect("stored", (2, 1), (0, 0)).await;
    apply_in(store, &account, &second, &[("a", false, &["inbox"])]).await;
    expect("a second scope files there", (3, 2), (0, 0)).await;

    let read = [SystemKeyword::Seen];
    let steps: [(&str, MailStateRow, _, _); 7] = [
        ("read", state("a", &read, None), (3, 1), (0, 0)),
        ("unread again", state("a", &[], None), (3, 2), (0, 0)),
        (
            "a draft",
            state("a", &[SystemKeyword::Draft], None),
            (3, 1),
            (0, 0),
        ),
        (
            "flagged and answered",
            state(
                "a",
                &[SystemKeyword::Flagged, SystemKeyword::Answered],
                None,
            ),
            (3, 2),
            (0, 0),
        ),
        ("moved", state("a", &[], Some(&["work"])), (2, 1), (1, 1)),
        (
            "in two mailboxes",
            state("a", &[], Some(&["inbox", "work"])),
            (3, 2),
            (1, 1),
        ),
        (
            "not held",
            state("unknown", &[], Some(&["inbox"])),
            (3, 2),
            (1, 1),
        ),
    ];
    for (step, row, inbox, work) in steps {
        change(store, &account, &main, vec![], vec![row]).await;
        expect(step, inbox, work).await;
    }
    change(store, &account, &main, vec!["a"], vec![]).await;
    expect("deleted", (2, 1), (0, 0)).await;
}
