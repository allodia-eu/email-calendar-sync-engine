//! Contract cases of [`MailAfter`]: the order, where a page starts and stops, and what the store
//! says it can speak for.

use engine_core::{
    ids::AccountId,
    mail::{MailPosition, Message},
    membership::Memberships,
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow},
};

use super::{acct, commit_mail, commit_mailboxes, email_scope, pk};
use crate::{HeldMail, MailAfter, MailPlace, store::Store};

/// Commits `mail`, each `(key, mailboxes, arrival)`, to the account's mail scope.
async fn seed<S: Store>(
    store: &S,
    account: &AccountId,
    mail: &[(&str, &[&str], &str)],
    cursor: Option<&SyncState>,
) {
    let message = |(key, mailboxes, arrival): &(&str, &[&str], &str)| {
        let mailboxes = mailboxes.iter().map(|id| (*id).try_into().unwrap());
        let mut message = Message::new(
            (*key).try_into().unwrap(),
            Memberships::new(mailboxes).unwrap(),
        );
        message.received_at = Some(arrival.parse().unwrap());
        message
    };
    let messages = mail.iter().map(message).collect();
    commit_mail(store, &email_scope(account), messages, cursor).await;
}

fn at(date: &str, key: &str) -> MailPosition {
    MailPosition {
        date: Some(date.parse().unwrap()),
        key: pk(key),
    }
}

fn place(account: &AccountId, mailbox: &str, after: Option<&MailPosition>) -> MailPlace {
    MailPlace {
        account: account.clone(),
        mailbox: mailbox.try_into().unwrap(),
        after: after.cloned(),
    }
}

/// The one answer to one place.
async fn held<S: MailAfter>(store: &S, place: MailPlace, limit: usize) -> HeldMail {
    let mut held = store.mail_after(&[place], limit).await.unwrap();
    assert_eq!(held.len(), 1);
    held.remove(0)
}

/// The keys held after `after`, and whether there are more.
async fn read<S: MailAfter>(
    store: &S,
    account: &AccountId,
    after: Option<&MailPosition>,
    limit: usize,
) -> (Vec<String>, bool) {
    match held(store, place(account, "inbox", after), limit).await {
        HeldMail::Held { rows, more, .. } => {
            let keys = rows.iter().map(|row| row.mail.key.as_str().to_owned());
            (keys.collect(), more)
        }
        other => panic!("a pass has finished: {other:?}"),
    }
}

/// Newest first with equal dates by key descending, from the top and from any place, whether or
/// not a message is at it; one mailbox of one account, and nothing else.
pub(super) async fn mail_is_read_from_a_place<S: Store + MailAfter>(store: &S) {
    let (a, b) = (acct("a"), acct("b"));
    let cursor = SyncState::new("s1");
    let noon = "2026-03-10T12:00:00Z";
    let mail = [
        ("k2", &["inbox"][..], noon),
        ("K3", &["inbox", "project"], noon),
        ("k10", &["inbox"], noon),
        ("filed", &["project"], noon),
        ("older", &["inbox"], "2026-03-10T11:59:59Z"),
        ("newer", &["inbox"], "2026-03-10T12:00:00.5Z"),
    ];
    seed(store, &a, &mail, Some(&cursor)).await;
    seed(store, &b, &[("theirs", &["inbox"], noon)], Some(&cursor)).await;

    // Bytes, not letters or numbers: `k2` over `k10` over `K3`.
    let all = ["newer", "k2", "k10", "K3", "older"].map(str::to_owned);
    assert_eq!(read(store, &a, None, 10).await, (all.to_vec(), false));
    assert_eq!(read(store, &a, None, 5).await, (all.to_vec(), false));
    assert_eq!(read(store, &a, None, 2).await, (all[..2].to_vec(), true));
    for (index, key) in all.iter().enumerate() {
        let date = match key.as_str() {
            "newer" => "2026-03-10T12:00:00.5Z",
            "older" => "2026-03-10T11:59:59Z",
            _ => noon,
        };
        let place = at(date, key);
        assert_eq!(
            read(store, &a, Some(&place), 10).await,
            (all[index + 1..].to_vec(), false),
            "after {key}"
        );
    }
    // No message is here, and none has to be.
    let gone = at(noon, "k1z");
    assert_eq!(
        read(store, &a, Some(&gone), 1).await,
        (vec!["k10".to_owned()], true)
    );
}

/// Nothing is claimed before a pass has finished, and then no more than its depth.
pub(super) async fn a_store_says_what_it_can_speak_for<S: Store + MailAfter>(store: &S) {
    let a = acct("a");
    let held = async || held(store, place(&a, "inbox", None), 10).await;
    assert_eq!(held().await, HeldMail::NotHeld);
    let mail = [
        ("in", &["inbox"][..], "2026-03-15T00:00:00Z"),
        ("before", &["inbox"], "2026-03-14T23:59:59Z"),
    ];
    seed(store, &a, &mail, None).await;
    assert_eq!(
        held().await,
        HeldMail::NotHeld,
        "a page of a pass is no pass"
    );

    let window = SyncWindow::since("2026-03-15".parse().unwrap());
    let cursor = StampedCursor::new(SyncState::new("s1"), MailboxWindows::new(window)).to_state();
    seed(store, &a, &[], Some(&cursor)).await;
    let HeldMail::Held { rows, more, since } = held().await else {
        panic!("a pass has finished");
    };
    assert_eq!(since, Some("2026-03-15T00:00:00Z".parse().unwrap()));
    assert_eq!(rows.len(), 1, "the row under the floor is not vouched for");
    assert_eq!((rows[0].mail.key.as_str(), more), ("in", false));

    seed(store, &a, &[], Some(&SyncState::new("s2"))).await;
    let HeldMail::Held { rows, since, .. } = held().await else {
        panic!("a pass has finished");
    };
    assert_eq!((rows.len(), since), (2, None));
}

/// Several places are answered in the order asked for, each for its own mailbox and account.
pub(super) async fn several_places_are_read_at_once<S: Store + MailAfter>(store: &S) {
    let (a, b) = (acct("a"), acct("b"));
    let cursor = SyncState::new("s1");
    let mail = [
        ("k1", &["inbox"][..], "2026-03-11T12:00:00Z"),
        ("k2", &["inbox", "project"], "2026-03-10T12:00:00Z"),
    ];
    seed(store, &a, &mail, Some(&cursor)).await;
    let theirs = [("k1", &["inbox"][..], "2026-03-12T12:00:00Z")];
    seed(store, &b, &theirs, Some(&cursor)).await;
    let k1 = at("2026-03-11T12:00:00Z", "k1");
    let places = [
        place(&b, "inbox", None),
        place(&a, "project", None),
        place(&a, "inbox", Some(&k1)),
        place(&acct("c"), "inbox", None),
    ];
    let read = store.mail_after(&places, 1).await.unwrap();
    let read: Vec<Option<(&str, &str)>> = read
        .iter()
        .map(|held| match held {
            HeldMail::Held { rows, more, .. } => {
                assert!(!more);
                Some((rows[0].account.as_str(), rows[0].mail.key.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        read,
        [
            Some(("b", "k1")),
            Some(("a", "k2")),
            Some(("a", "k2")),
            None
        ]
    );
    assert_eq!(store.mail_after(&[], 1).await.unwrap(), []);
}

/// A mailbox a finished list of them does not name is missing, unless mail is filed in it: the
/// mail may have been synced after the list. Until there is a list nothing says so.
pub(super) async fn a_mailbox_nobody_has_is_told_from_an_empty_one<S: Store + MailAfter>(
    store: &S,
) {
    let a = acct("a");
    let read = async |mailbox: &str| held(store, place(&a, mailbox, None), 10).await;
    let empty = HeldMail::Held {
        rows: vec![],
        more: false,
        since: None,
    };
    let mail = [("k1", &["fresh"][..], "2026-03-11T12:00:00Z")];
    seed(store, &a, &mail, Some(&SyncState::new("s1"))).await;
    assert_eq!(read("gone").await, empty);

    let list = SyncScope::JmapType {
        account: a.clone(),
        data_type: JmapDataType::Mailbox,
    };
    commit_mailboxes(store, &list, &["inbox", "archive"]).await;
    assert_eq!(read("gone").await, HeldMail::NoSuchMailbox);
    assert_eq!(read("archive").await, empty);
    assert!(matches!(read("fresh").await, HeldMail::Held { rows, .. } if rows.len() == 1));
    // Another account's list says nothing of this one's.
    let b = held(store, place(&acct("b"), "gone", None), 10).await;
    assert_eq!(b, HeldMail::NotHeld);
}
