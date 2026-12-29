//! A list leaves out what a queued move or delete takes out of its folder, for as long as the
//! queue lists it, whatever the grouping.

use core::time::Duration;

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Mailbox, MailboxKind, MailboxRole},
    sync::{SyncScope, SyncState, SyncUpdate},
    write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
};
use engine_provider::MailEdit;

use super::{
    super::{
        acct, email_scope, lease_request, mailbox_scope, pk,
        scope_cases::{INBOX, apply_threaded, inbox, other_scope, page, places},
    },
    keyword_edits::{accepted, refused, settle},
    let_go::unknown,
    removals::pass,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::{Clock, ManualClock},
    list_page::MailListGrouping::{self, Conversations, Messages},
    read::StoreRead,
    store::Store,
};

type Folder = [(AccountId, MailboxId)];

const DAYS: [Option<&str>; 3] = [
    Some("2026-04-01T00:00:00Z"),
    Some("2026-04-02T00:00:00Z"),
    Some("2026-04-03T00:00:00Z"),
];

fn id(name: &str) -> MailboxId {
    name.try_into().unwrap()
}

async fn queue<S: Store>(
    store: &S,
    account: &AccountId,
    name: &str,
    edit: MailEdit,
) -> PendingOpId {
    let op = PendingOp::new(
        IdempotencyKey::new(name).unwrap(),
        PendingOpKind::MailEdit,
        ResourceKey::of_message(edit.target()),
        serde_json::to_value(edit).unwrap(),
    );
    store.enqueue_pending_op(account.clone(), op).await.unwrap()
}

/// Queues the move of `key` from the inbox to the archive.
async fn archive<S: Store>(store: &S, account: &AccountId, key: &str) -> PendingOpId {
    let edit = MailEdit::MoveTo {
        target: pk(key),
        destination: id("archive"),
        source: Some(id("inbox")),
    };
    queue(store, account, &format!("archive-{key}"), edit).await
}

/// Where the entries of the whole list stand.
async fn standing<S: StoreRead>(
    store: &S,
    folder: &Folder,
    grouping: MailListGrouping,
) -> Vec<String> {
    let page = page(store, folder, grouping, None, 9).await;
    assert!(!page.more);
    let keys = places(&page.entries);
    keys.into_iter().map(str::to_owned).collect()
}

/// What `list_mail_changes` answers for `key`: where the entries stand, and what is gone.
async fn became<S: StoreRead>(
    store: &S,
    folder: &Folder,
    grouping: MailListGrouping,
    account: &AccountId,
    key: &str,
) -> (Vec<String>, Vec<ProviderKey>) {
    let asked = [pk(key)];
    let changes = store.list_mail_changes(folder, grouping, account, &asked);
    let changes = changes.await.unwrap();
    let keys = places(&changes.current).into_iter().map(str::to_owned);
    (keys.collect(), changes.gone)
}

/// Two messages of one conversation in the inbox with another between them, and a reply in Sent.
async fn talk<S: Store + StoreRead>(store: &S, a: &AccountId) {
    let mail = [
        ("m1", DAYS[0], Some("talk"), INBOX),
        ("m2", DAYS[1], None, INBOX),
        ("m3", DAYS[2], Some("talk"), INBOX),
        ("reply", DAYS[2], Some("talk"), &["sent"]),
    ];
    apply_threaded(store, a, &email_scope(a), "t-1", &mail).await;
}

/// The newest message of a conversation is moved away: the conversation drops below another, to
/// its next message in the folder, and is on the page of that place, without the one that left.
pub(in crate::contract) async fn a_conversation_stands_at_its_newest_message_left<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-hidden-newest");
    let folder = [inbox(&a)];
    talk(store, &a).await;
    archive(store, &a, "m3").await;
    for (grouping, left) in [
        (Messages, ["m1"].as_slice()),
        (Conversations, &["reply", "m1"]),
    ] {
        let first = page(store, &folder, grouping, None, 1).await;
        assert_eq!((places(&first.entries), first.more), (vec!["m2"], true));
        let after = &first.entries[0].place;
        let next = page(store, &folder, grouping, Some(after), 1).await;
        assert_eq!((places(&next.entries), next.more), (vec!["m1"], false));
        let members = next.entries[0].members.iter();
        let members = members.map(|row| row.mail.key.as_str());
        assert_eq!(members.collect::<Vec<_>>(), left);
    }
    let of_talk = became(store, &folder, Conversations, &a, "m3").await;
    assert_eq!(of_talk, (vec!["m1".to_owned()], vec![pk("m3")]));
    let of_message = became(store, &folder, Messages, &a, "m3").await;
    assert_eq!(of_message, (vec![], vec![pk("m3")]));
}

/// Both messages of a conversation are moved away: it is not listed, nor counted as one that
/// follows. One refused and one withdrawn, each is back where it was.
pub(in crate::contract) async fn a_queued_move_hides_its_message_until_it_is_refused<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-hidden-refused");
    let folder = [inbox(&a)];
    talk(store, &a).await;
    let newest = archive(store, &a, "m3").await;
    let last = archive(store, &a, "m1").await;
    for grouping in [Messages, Conversations] {
        let first = page(store, &folder, grouping, None, 1).await;
        assert_eq!((places(&first.entries), first.more), (vec!["m2"], false));
        let gone = became(store, &folder, grouping, &a, "m1").await;
        assert_eq!(gone, (vec![], vec![pk("m1")]));
    }

    settle(store, &a, newest, refused(FailureClass::Permanent)).await;
    store.cancel_pending_op(a.clone(), last).await.unwrap();
    assert_eq!(standing(store, &folder, Messages).await, ["m3", "m2", "m1"]);
    assert_eq!(standing(store, &folder, Conversations).await, ["m3", "m2"]);
    for grouping in [Messages, Conversations] {
        let back = became(store, &folder, grouping, &a, "m3").await;
        assert_eq!(back, (vec!["m3".to_owned()], vec![]));
    }
}

/// Accepted, or its answer lost: hidden until a pass that began later has ended, which shows what
/// the server holds.
pub(in crate::contract) async fn a_settled_move_hides_its_message_until_a_sync<
    S: Store + StoreRead,
>(
    store: &S,
    clock: &ManualClock,
) {
    for (name, outcome) in [("accepted", accepted(&pk("m1"))), ("lost", unknown())] {
        let a = acct(&format!("acct-hidden-{name}"));
        let (scope, folder) = (email_scope(&a), [inbox(&a)]);
        let mail = [("m1", DAYS[0], None, INBOX)];
        apply_threaded(store, &a, &scope, "t-1", &mail).await;
        let op = archive(store, &a, "m1").await;
        let before = clock.now();
        clock.advance(Duration::from_millis(120));
        settle(store, &a, op, outcome).await;
        clock.advance(Duration::from_millis(120));
        pass(store, &scope, &[], before, true).await;
        for grouping in [Messages, Conversations] {
            assert_eq!(standing(store, &folder, grouping).await, [""; 0], "{name}");
        }
        pass(store, &scope, &[], clock.now(), true).await;
        for grouping in [Messages, Conversations] {
            assert_eq!(standing(store, &folder, grouping).await, ["m1"], "{name}");
        }
    }
}

/// One message key on two accounts, moved away on one: the unified list keeps the other's.
pub(in crate::contract) async fn a_removal_hides_nothing_of_another_account<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-hidden-a"), acct("acct-hidden-b"));
    for account in [&a, &b] {
        let mail = [("m1", DAYS[0], Some("talk"), INBOX)];
        apply_threaded(store, account, &email_scope(account), "t-1", &mail).await;
    }
    archive(store, &a, "m1").await;
    let both = [inbox(&a), inbox(&b)];
    for grouping in [Messages, Conversations] {
        let left = page(store, &both, grouping, None, 9).await;
        assert_eq!(left.entries.len(), 1);
        assert_eq!(left.entries[0].place.account, b);
        let gone = became(store, &both, grouping, &a, "m1").await;
        assert_eq!(gone, (vec![], vec![pk("m1")]));
        let there = became(store, &both, grouping, &b, "m1").await;
        assert_eq!(there, (vec!["m1".to_owned()], vec![]));
    }
}

fn with_role(name: &str, role: MailboxRole) -> Mailbox {
    let mut mailbox = Mailbox::new(id(name), name);
    mailbox.role = Some(role);
    mailbox
}

async fn list_folders<S: Store>(store: &S, scope: &SyncScope, folders: Vec<Mailbox>) {
    let account = scope.account().clone();
    let claim = store.claim_sync_scope(account, scope, lease_request("folders", 300));
    let claim = claim.await.unwrap();
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("f-1"));
    let update = SyncUpdate::delta(folders, vec![]);
    let batch = ApplyBatch::new(&update, &derived, &[], &cursor);
    store.apply_sync_update(&claim.lease, batch).await.unwrap();
}

/// A permanent delete takes a message out of the folder with the Trash role, and one that is not
/// in it out of every folder.
pub(in crate::contract) async fn a_queued_delete_hides_from_the_stored_trash<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-hidden-trash");
    let folders = [("inbox", MailboxRole::Inbox), ("bin", MailboxRole::Trash)];
    let folders = folders.map(|(name, role)| with_role(name, role)).to_vec();
    list_folders(store, &mailbox_scope(&a), folders).await;

    let mail = [
        ("both", DAYS[0], None, ["inbox", "bin"].as_slice()),
        ("inbox", DAYS[1], None, INBOX),
    ];
    apply_threaded(store, &a, &email_scope(&a), "t-1", &mail).await;
    for key in ["both", "inbox"] {
        let delete = MailEdit::Delete { target: pk(key) };
        queue(store, &a, key, delete).await;
    }
    for grouping in [Messages, Conversations] {
        assert_eq!(standing(store, &[inbox(&a)], grouping).await, ["both"]);
        let bin = [(a.clone(), id("bin"))];
        assert_eq!(standing(store, &bin, grouping).await, [""; 0]);
    }
}

/// On an account that files by label (the kind of its stored scopes says so): a permanent delete
/// takes a trashed message out of its label as well, and archiving one out of a label, or moving it
/// from there to junk, takes it out of the inbox too, but not out of another label.
pub(in crate::contract) async fn a_labelled_message_leaves_what_its_provider_takes_off<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-hidden-labels");
    let mut folders = vec![
        with_role("inbox", MailboxRole::Inbox),
        with_role("bin", MailboxRole::Trash),
        with_role("archive", MailboxRole::Archive),
        with_role("spam", MailboxRole::Junk),
    ];
    folders.extend(["work", "home"].map(|name| {
        let mut label = Mailbox::new(id(name), name);
        label.kind = MailboxKind::Label;
        label
    }));
    let of = || account.clone();
    list_folders(store, &SyncScope::GmailLabelList { account: of() }, folders).await;
    let mail = [
        ("deleted", DAYS[0], None, ["bin", "work"].as_slice()),
        ("archived", DAYS[1], None, &["inbox", "work", "home"]),
        ("junked", DAYS[2], None, &["inbox", "work"]),
    ];
    let scope = SyncScope::GmailMessages { account: of() };
    apply_threaded(store, &account, &scope, "t-1", &mail).await;
    queue(store, &account, "delete", MailEdit::delete(pk("deleted"))).await;
    let archive = MailEdit::move_from(pk("archived"), id("work"), id("archive"));
    queue(store, &account, "archive", archive).await;
    let junk = MailEdit::move_from(pk("junked"), id("work"), id("spam"));
    queue(store, &account, "junk", junk).await;

    for grouping in [Messages, Conversations] {
        for (folder, left) in [
            ("bin", [].as_slice()),
            ("work", &[]),
            ("inbox", &[]),
            ("home", &["archived"]),
        ] {
            let list = [(of(), id(folder))];
            assert_eq!(standing(store, &list, grouping).await, left, "{folder}");
        }
    }
}

/// A moved message that both folders' scopes hold, in a list of both folders: it is listed once,
/// by the copy in the folder it went to.
pub(in crate::contract) async fn a_moved_message_shows_where_it_arrived<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-hidden-copy");
    let archived: &[&str] = &["archive"];
    for (scope, other, filed) in [
        (email_scope(&a), other_scope(&a), [INBOX, archived]),
        (other_scope(&a), email_scope(&a), [archived, INBOX]),
    ] {
        let copy = |filed| [("m1", DAYS[0], None, filed)];
        apply_threaded(store, &a, &scope, "t-1", &copy(filed[0])).await;
        apply_threaded(store, &a, &other, "t-1", &copy(filed[1])).await;
        archive(store, &a, "m1").await;
        let both = [inbox(&a), (a.clone(), id("archive"))];
        for grouping in [Messages, Conversations] {
            let listed = page(store, &both, grouping, None, 9).await;
            assert_eq!(places(&listed.entries), ["m1"]);
            let copies = listed.entries[0].members.iter().map(|row| &row.mailboxes);
            assert_eq!(copies.collect::<Vec<_>>(), [&[id("archive")]]);
        }
    }
}
