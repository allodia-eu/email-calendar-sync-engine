//! A folder's list as messages: a page at a time, and by the messages that changed.

use engine_core::ids::{AccountId, MailboxId};

use super::{
    super::{acct, email_scope, pk},
    mail::keys,
    mailbox_page::delete,
    mailbox_window::apply_threaded,
};
use crate::{
    lease::ManualClock,
    list_page::{MailListEntry, MailListGrouping, MailListPage},
    place::MailPlace,
    read::StoreRead,
    store::Store,
};

const MESSAGES: MailListGrouping = MailListGrouping::Messages;

pub(in crate::contract) type Folder = [(AccountId, MailboxId)];

pub(in crate::contract) const INBOX: &[&str] = &["inbox"];
pub(in crate::contract) const SENT: &[&str] = &["sent"];

pub(in crate::contract) fn inbox(account: &AccountId) -> (AccountId, MailboxId) {
    (account.clone(), "inbox".try_into().unwrap())
}

/// The key each entry stands at.
pub(in crate::contract) fn places(entries: &[MailListEntry]) -> Vec<&str> {
    let keys = entries.iter().map(|entry| entry.place.key.as_str());
    keys.collect()
}

pub(in crate::contract) async fn page<S: StoreRead>(
    store: &S,
    folders: &Folder,
    grouping: MailListGrouping,
    after: Option<&MailPlace>,
    limit: usize,
) -> MailListPage {
    let page = store.list_mail_page(folders, grouping, after, limit);
    page.await.unwrap()
}

/// Where the entries stand on each page from the top, `limit` a page.
pub(in crate::contract) async fn pages<S: StoreRead>(
    store: &S,
    folders: &Folder,
    grouping: MailListGrouping,
    limit: usize,
) -> Vec<Vec<String>> {
    let (mut read, mut after) = (Vec::new(), None);
    loop {
        let page = page(store, folders, grouping, after.as_ref(), limit).await;
        let keys = places(&page.entries);
        read.push(keys.into_iter().map(str::to_owned).collect());
        if !page.more {
            return read;
        }
        assert!(read.len() < 20, "pages that do not end: {read:?}");
        after = page.entries.last().map(|last| last.place.clone());
    }
}

/// Two accounts' inboxes, most of the mail of one second: each message is an entry of one,
/// whatever thread it is on, in the order of the message list wherever a page ends. A page that
/// ends on the last message says that nothing follows.
pub(in crate::contract) async fn a_list_of_messages_is_paged_by_message<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-flat-a"), acct("acct-flat-b"));
    let (old, second) = (Some("2026-03-01T00:00:00Z"), Some("2026-04-01T00:00:00Z"));
    let of_a = [
        ("a1", second, Some("one"), INBOX),
        ("a2", second, Some("one"), INBOX),
        ("old", old, Some("one"), INBOX),
        ("sent", second, Some("one"), SENT),
    ];
    apply_threaded(store, &a, &email_scope(&a), "t-1", &of_a).await;
    let of_b = [
        ("b1", second, Some("one"), INBOX),
        ("b2", None, None, INBOX),
    ];
    apply_threaded(store, &b, &email_scope(&b), "t-1", &of_b).await;

    let both = [inbox(&a), inbox(&b)];
    let standing = ["b1", "a2", "a1", "old", "b2"];
    for limit in 1..=6 {
        let read = pages(store, &both, MESSAGES, limit).await;
        assert_eq!(read.len(), 5_usize.div_ceil(limit), "{limit} a page");
        assert_eq!(read.concat(), standing, "{limit} a page");
    }
    let first = page(store, &both, MESSAGES, None, 4).await;
    assert!(first.more);
    assert!(first.entries.iter().all(|entry| {
        let [alone] = entry.members.as_slice() else {
            return false;
        };
        alone.place() == entry.place
    }));
    assert!(!page(store, &both, MESSAGES, None, 5).await.more);
    let nothing = page(store, &[], MESSAGES, None, 5).await;
    assert!(nothing.entries.is_empty() && !nothing.more);
}

/// Changed messages, to what the list shows of each: one that moved in, or stayed, by itself, and
/// one that moved out, was deleted, never was or is another account's as gone.
pub(in crate::contract) async fn a_changed_message_is_in_the_list_or_gone_from_it<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-flat-changed");
    let (scope, folder) = (email_scope(&a), [inbox(&a)]);
    let (d1, d2) = (Some("2026-04-01T00:00:00Z"), Some("2026-04-02T00:00:00Z"));
    let first = [
        ("stays", d1, Some("talk"), INBOX),
        ("in", d2, Some("talk"), SENT),
        ("out", d2, Some("talk"), INBOX),
        ("deleted", d2, None, INBOX),
        ("untouched", d2, Some("talk"), INBOX),
    ];
    apply_threaded(store, &a, &scope, "t-1", &first).await;
    let moved = [
        ("in", d2, Some("talk"), INBOX),
        ("out", d2, Some("talk"), SENT),
    ];
    apply_threaded(store, &a, &scope, "t-2", &moved).await;
    delete(store, &scope, "deleted").await;

    let asked = ["out", "stays", "in", "deleted", "unknown"].map(pk);
    let changes = store.list_mail_changes(&folder, MESSAGES, &a, &asked).await;
    let changes = changes.unwrap();
    assert_eq!(places(&changes.current), ["in", "stays"]);
    assert_eq!(keys(&changes.current[0].members), [pk("in")]);
    assert_eq!(changes.gone, ["out", "deleted", "unknown"].map(pk));

    let other = acct("acct-flat-other");
    let none = store.list_mail_changes(&folder, MESSAGES, &other, &asked[1..2]);
    assert_eq!(none.await.unwrap().gone, asked[1..2]);
}
