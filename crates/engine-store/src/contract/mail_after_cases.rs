//! Contract cases of [`MailAfter`]: the order, where a page starts and stops, and what the store
//! says it can speak for.

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{MailPosition, Message},
    membership::Memberships,
    sync::{MailboxWindows, StampedCursor, SyncState, SyncWindow},
};

use super::{acct, commit_mail, email_scope, pk};
use crate::{HeldMail, MailAfter, store::Store};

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

fn inbox() -> MailboxId {
    "inbox".try_into().unwrap()
}

fn at(date: &str, key: &str) -> MailPosition {
    MailPosition {
        date: Some(date.parse().unwrap()),
        key: pk(key),
    }
}

/// The keys held after `after`, and whether there are more.
async fn read<S: MailAfter>(
    store: &S,
    account: &AccountId,
    after: Option<&MailPosition>,
    limit: usize,
) -> (Vec<String>, bool) {
    match store
        .mail_after(account, &inbox(), after, limit)
        .await
        .unwrap()
    {
        HeldMail::Held { rows, more, .. } => {
            let keys = rows.iter().map(|row| row.mail.key.as_str().to_owned());
            (keys.collect(), more)
        }
        HeldMail::NotHeld => panic!("a pass has finished"),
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
    let held = async || store.mail_after(&a, &inbox(), None, 10).await.unwrap();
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
