//! A folder's list as conversations: a page at a time, and by the messages that changed.

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::SyncScope,
};

use super::{
    super::{acct, email_scope, pk},
    mail::keys,
    mailbox_page::delete,
    mailbox_window::apply_threaded,
};
use crate::{
    conversation::{ConversationPage, MailConversation},
    lease::ManualClock,
    place::MailPlace,
    read::StoreRead,
    store::Store,
};

type Folder = [(AccountId, MailboxId)];

const INBOX: &[&str] = &["inbox"];
const SENT: &[&str] = &["sent"];

fn inbox(account: &AccountId) -> (AccountId, MailboxId) {
    (account.clone(), "inbox".try_into().unwrap())
}

/// The key each conversation stands at.
fn places(conversations: &[MailConversation]) -> Vec<&str> {
    let keys = conversations.iter().map(|found| found.place.key.as_str());
    keys.collect()
}

async fn page<S: StoreRead>(
    store: &S,
    folders: &Folder,
    after: Option<&MailPlace>,
    limit: usize,
) -> ConversationPage {
    let page = store.list_conversations(folders, after, limit);
    page.await.unwrap()
}

/// Where the conversations stand on each page from the top, `limit` a page.
async fn pages<S: StoreRead>(store: &S, folders: &Folder, limit: usize) -> Vec<Vec<String>> {
    let (mut read, mut after) = (Vec::new(), None);
    loop {
        let page = page(store, folders, after.as_ref(), limit).await;
        let keys = places(&page.conversations);
        read.push(keys.into_iter().map(str::to_owned).collect());
        if !page.more {
            return read;
        }
        assert!(read.len() < 20, "pages that do not end: {read:?}");
        after = page.conversations.last().map(|last| last.place.clone());
    }
}

/// Five pages over two accounts' inboxes, all but one conversation of one second: each stands once,
/// in the order of the message list (account, then key, descending), wherever a page ends. One
/// thread id on both accounts is two conversations, and a message with no thread is its own.
pub(in crate::contract) async fn conversations_stand_at_their_newest_message_in_the_folder<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-talk-a"), acct("acct-talk-b"));
    let (old, second) = (Some("2026-03-01T00:00:00Z"), Some("2026-04-01T00:00:00Z"));
    let later = Some("2026-05-01T00:00:00Z");
    let of_a = [
        ("a1", second, Some("one"), INBOX),
        ("a2", second, Some("two"), INBOX),
        ("a3", second, Some("one"), INBOX),
        ("a4", second, None, INBOX),
        ("a5", second, None, INBOX),
        ("a6", second, Some("six"), INBOX),
        // Its newest message is the reply in Sent, which does not move it up.
        ("old", old, Some("answered"), INBOX),
        ("reply", later, Some("answered"), SENT),
        ("only-sent", later, Some("elsewhere"), SENT),
    ];
    apply_threaded(store, &a, &email_scope(&a), "t-1", &of_a).await;
    let of_b = [
        ("b1", second, Some("one"), INBOX),
        ("b2", second, Some("b-two"), INBOX),
        ("b3", second, Some("b-two"), INBOX),
        ("b4", second, None, INBOX),
    ];
    apply_threaded(store, &b, &email_scope(&b), "t-1", &of_b).await;

    let both = [inbox(&a), inbox(&b)];
    let standing = ["b4", "b3", "b1", "a6", "a5", "a4", "a3", "a2", "old"];
    assert_eq!(pages(store, &both, 2).await.len(), 5);
    for limit in 1..=10 {
        let read = pages(store, &both, limit).await;
        assert!(read.iter().rev().skip(1).all(|page| page.len() == limit));
        assert_eq!(read.concat(), standing, "{limit} a page");
    }

    let last = page(store, &both, None, 9)
        .await
        .conversations
        .pop()
        .unwrap();
    assert_eq!(keys(&last.members), [pk("reply"), pk("old")]);
    let nothing = page(store, &[], None, 9).await;
    assert!(nothing.conversations.is_empty() && !nothing.more);
}

/// Thirty messages of one conversation on top, and more of them than are read at once further
/// down: a page still holds as many conversations as were asked for.
pub(in crate::contract) async fn a_page_counts_conversations_and_not_their_messages<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-talk-long");
    let mut mail: Vec<(String, &str, Option<&str>)> = Vec::new();
    mail.extend((0..30).map(|n| (format!("top{n:02}"), "2026-06-02T00:00:00Z", Some("top"))));
    mail.push(("next".to_owned(), "2026-06-01T00:00:00Z", None));
    mail.extend((0..300).map(|n| (format!("low{n:03}"), "2026-05-02T00:00:00Z", Some("low"))));
    mail.push(("last".to_owned(), "2026-05-01T00:00:00Z", None));
    let rows = mail
        .iter()
        .map(|(key, date, thread)| (key.as_str(), Some(*date), *thread, INBOX));
    let rows: Vec<_> = rows.collect();
    apply_threaded(store, &a, &email_scope(&a), "t-1", &rows).await;

    let folder = [inbox(&a)];
    let first = page(store, &folder, None, 3).await;
    assert_eq!(places(&first.conversations), ["top29", "next", "low299"]);
    assert!(first.more);
    let sizes = first.conversations.iter().map(|found| found.members.len());
    assert_eq!(sizes.collect::<Vec<_>>(), [30, 1, 300]);
    let after = &first.conversations[2].place;
    let rest = page(store, &folder, Some(after), 3).await;
    assert_eq!(places(&rest.conversations), ["last"]);
    assert!(!rest.more);
}

/// The message a page ended on is deleted, and mail arrives above it: the next page starts where
/// it would have. A conversation that lost the message it stood at stands at its next one.
pub(in crate::contract) async fn a_deleted_message_leaves_the_place_of_its_page<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-talk-deleted");
    let (scope, folder) = (email_scope(&a), [inbox(&a)]);
    let day = |n: u8| format!("2026-04-{n:02}T00:00:00Z");
    let days = [day(9), day(8), day(7), day(6), day(5)];
    let first = [
        ("m9", Some(days[0].as_str()), Some("nine"), INBOX),
        ("m8", Some(days[1].as_str()), Some("eight"), INBOX),
        ("m7", Some(days[2].as_str()), None, INBOX),
        ("m6", Some(days[3].as_str()), Some("eight"), INBOX),
        ("m5", Some(days[4].as_str()), Some("nine"), INBOX),
    ];
    apply_threaded(store, &a, &scope, "t-1", &first).await;
    let top = page(store, &folder, None, 2).await;
    assert_eq!(places(&top.conversations), ["m9", "m8"]);
    let after = &top.conversations[1].place;

    delete(store, &scope, "m8").await;
    let new = [("m10", Some("2026-05-01T00:00:00Z"), None, INBOX)];
    apply_threaded(store, &a, &scope, "t-2", &new).await;
    let next = page(store, &folder, Some(after), 5).await;
    assert_eq!(places(&next.conversations), ["m7", "m6"]);
}

/// Changed messages, to the conversations they are in now. One archived, or deleted, out of a
/// conversation leaves the rest of it; a conversation with nothing left in the folder is gone,
/// and so is a message that is stored no more or never was.
pub(in crate::contract) async fn a_conversation_that_left_the_folder_is_gone_from_it<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-talk-changed");
    let (scope, folder): (SyncScope, _) = (email_scope(&a), [inbox(&a)]);
    let archive: &[&str] = &["archive"];
    let [d1, d2, d3, d4] = [1, 2, 3, 4].map(|n| format!("2026-04-0{n}T00:00:00Z"));
    let (d1, d2) = (Some(d1.as_str()), Some(d2.as_str()));
    let (d3, d4) = (Some(d3.as_str()), Some(d4.as_str()));
    let first = [
        ("left", d1, Some("left"), INBOX),
        ("left-too", d2, Some("left"), INBOX),
        ("stays", d1, Some("part"), INBOX),
        ("archived", d3, Some("part"), INBOX),
        ("rest", d2, Some("cut"), INBOX),
        ("deleted", d4, Some("cut"), INBOX),
        ("single", d4, None, INBOX),
        ("untouched", d4, None, INBOX),
    ];
    apply_threaded(store, &a, &scope, "t-1", &first).await;
    let moved = [
        ("left", d1, Some("left"), archive),
        ("left-too", d2, Some("left"), archive),
        ("archived", d3, Some("part"), archive),
    ];
    apply_threaded(store, &a, &scope, "t-2", &moved).await;
    delete(store, &scope, "deleted").await;
    delete(store, &scope, "single").await;

    let asked = [
        "stays", "left", "archived", "deleted", "rest", "single", "unknown",
    ]
    .map(pk);
    let changes = store.conversations_of(&folder, &a, &asked).await.unwrap();
    assert_eq!(places(&changes.current), ["rest", "stays"]);
    assert_eq!(keys(&changes.current[0].members), [pk("rest")]);
    let part = keys(&changes.current[1].members);
    assert_eq!(part, [pk("archived"), pk("stays")]);
    assert_eq!(
        changes.gone,
        ["left", "deleted", "single", "unknown"].map(pk)
    );

    // The same keys on another account name nothing in this folder.
    let other = acct("acct-talk-other");
    let none = store.conversations_of(&folder, &other, &asked[..1]).await;
    assert_eq!(none.unwrap().gone, asked[..1]);
}

/// A reply lifts a conversation past the place between two page reads: the later page is without
/// it, and the reply's key brings it. A message that joins two conversations makes them one, and
/// one that leaves makes them two again, each found by asking with the members that were shown.
pub(in crate::contract) async fn a_conversation_that_moves_is_found_by_its_messages<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-talk-moves");
    let (scope, folder) = (email_scope(&a), [inbox(&a)]);
    let (d1, d2) = (Some("2026-04-01T00:00:00Z"), Some("2026-04-02T00:00:00Z"));
    let (d3, d4) = (Some("2026-04-03T00:00:00Z"), Some("2026-04-04T00:00:00Z"));
    let first = [
        ("top", d3, Some("top"), INBOX),
        ("mid", d2, Some("mid"), INBOX),
        ("low", d1, Some("low"), INBOX),
    ];
    apply_threaded(store, &a, &scope, "t-1", &first).await;
    let top = page(store, &folder, None, 1).await;
    let reply = [("reply", d4, Some("low"), INBOX)];
    apply_threaded(store, &a, &scope, "t-2", &reply).await;
    let next = page(store, &folder, Some(&top.conversations[0].place), 5).await;
    assert_eq!(places(&next.conversations), ["mid"]);
    let lifted = store.conversations_of(&folder, &a, &[pk("reply")]).await;
    let lifted = lifted.unwrap().current;
    assert_eq!(places(&lifted), ["reply"]);
    assert_eq!(keys(&lifted[0].members), [pk("reply"), pk("low")]);

    let shown = ["top", "mid"].map(pk);
    for (thread, expected) in [("top", &["top"][..]), ("mid", &["top", "mid"])] {
        let moved = [("mid", d2, Some(thread), INBOX)];
        apply_threaded(store, &a, &scope, thread, &moved).await;
        let changes = store.conversations_of(&folder, &a, &shown).await.unwrap();
        assert_eq!(places(&changes.current), expected);
        let members = changes
            .current
            .iter()
            .flat_map(|found| keys(&found.members));
        assert_eq!(members.collect::<Vec<_>>(), shown);
        assert_eq!(changes.gone, []);
    }
}

/// One conversation in two folders of an account stands in each at its newest message there, and
/// once in the two read as one list.
pub(in crate::contract) async fn a_conversation_in_two_folders_stands_once_in_both<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-talk-folders");
    let day = Some("2026-04-01T00:00:00Z");
    let mail = [
        ("m1", day, Some("talk"), INBOX),
        ("m2", day, Some("talk"), SENT),
        ("m3", day, Some("other"), INBOX),
    ];
    apply_threaded(store, &a, &email_scope(&a), "t-1", &mail).await;
    let sent = (a.clone(), MailboxId::try_from("sent").unwrap());
    assert_eq!(pages(store, &[inbox(&a)], 5).await.concat(), ["m3", "m1"]);
    assert_eq!(
        pages(store, std::slice::from_ref(&sent), 5).await.concat(),
        ["m2"]
    );
    let both = [inbox(&a), sent];
    for limit in [1, 5] {
        assert_eq!(pages(store, &both, limit).await.concat(), ["m3", "m2"]);
    }
}
