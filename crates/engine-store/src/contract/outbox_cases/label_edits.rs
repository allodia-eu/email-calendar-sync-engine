//! A queued label change is shown the way a keyword change is ([`StateEdit`]), on its own axis:
//! a category change on the message's categories, a mailbox change (a Gmail label) on the
//! mailboxes it is filed in. A change to one axis never rewrites another.

use std::collections::BTreeSet;

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Category, Keyword, MailFlags, MailState, MailStateChange, SystemKeyword},
    search_index::{MailRow, MembershipKind, MembershipRow, project_state_change},
    sync::{SyncState, SyncUpdate},
    time::UtcDateTime,
    version::RevisionTokens,
    write::StateEdit,
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    keyword_edits::{accepted, queue, refused, settle},
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    read::{MailListRow, MailSelector, StoreRead},
    store::Store,
};

fn category(name: &str) -> Category {
    Category::new(name).unwrap()
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

fn membership(key: &ProviderKey, kind: MembershipKind, value: &str) -> MembershipRow {
    MembershipRow {
        key: key.clone(),
        kind,
        value: value.to_owned(),
    }
}

/// Stores flagged message `key`, filed in `mailboxes` and carrying category `Red`.
async fn stored<S: Store>(store: &S, account: &AccountId, key: &ProviderKey, mailboxes: &[&str]) {
    let scope = email_scope(account);
    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("sync", 300))
        .await
        .unwrap();
    let flagged = Keyword::system(SystemKeyword::Flagged);
    let mut derived = DerivedWrite::empty();
    derived.messages = vec![MailRow {
        key: key.clone(),
        thread_id: None,
        message_id: None,
        date_utc: Some("2026-01-03T00:00:00Z".parse::<UtcDateTime>().unwrap()),
        flags: MailFlags::from_keywords(&BTreeSet::from([flagged.clone()])),
        has_attachment: false,
        importance: engine_core::mail::Importance::Normal,
        size_octets: None,
        from_name: None,
        from_addr: None,
        subject: Some("Hello".to_owned()),
        preview: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    }];
    derived.memberships = vec![
        membership(key, MembershipKind::Keyword, flagged.as_str()),
        membership(key, MembershipKind::Category, "Red"),
    ];
    derived.memberships.extend(
        mailboxes
            .iter()
            .map(|id| membership(key, MembershipKind::Mailbox, id)),
    );
    let update = SyncUpdate::delta(vec![TestObject::new(key.as_str(), "payload")], vec![]);
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new("s1")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

/// A sync reporting that `key` is flagged and carries `categories`, and saying nothing of where
/// it is filed.
async fn server_reports<S: Store>(
    store: &S,
    account: &AccountId,
    key: &ProviderKey,
    categories: &[&str],
) {
    let scope = email_scope(account);
    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("sync", 300))
        .await
        .unwrap();
    let state = MailState::with_keywords(BTreeSet::from([Keyword::system(SystemKeyword::Flagged)]))
        .with_categories(categories.iter().map(|name| category(name)).collect());
    let mut derived = DerivedWrite::empty();
    derived.push_state_change(project_state_change(&MailStateChange::new(
        key.clone(),
        state,
    )));
    let empty: SyncUpdate<TestObject> = SyncUpdate::delta(vec![], vec![]);
    let cursor = SyncState::new("s2");
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&empty, &derived, &[], &cursor),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

async fn shown<S: StoreRead>(store: &S, account: &AccountId) -> MailListRow {
    let mut rows = store
        .list_mail(
            core::slice::from_ref(account),
            MailSelector::Newest,
            usize::MAX,
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

fn categories(row: &MailListRow) -> Vec<&str> {
    row.categories.iter().map(Category::as_str).collect()
}

fn mailboxes(row: &MailListRow) -> Vec<&str> {
    row.mailboxes.iter().map(MailboxId::as_str).collect()
}

/// Both label axes show a queued change at once and keep it over a sync; each settles on its
/// own, and neither touches the keywords.
pub(in crate::contract) async fn a_queued_label_change_shows_on_its_own_axis<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-label-queued");
    let key = pk("m1");
    stored(store, &account, &key, &["INBOX"]).await;

    let none = BTreeSet::new();
    let recolour = queue(
        store,
        &account,
        "categories",
        StateEdit::categories(
            key.clone(),
            &BTreeSet::from([category("Blue")]),
            &BTreeSet::from([category("Red")]),
        ),
    )
    .await;
    let label = queue(
        store,
        &account,
        "label",
        StateEdit::mailboxes(key.clone(), &BTreeSet::from([mailbox("Label_1")]), &none),
    )
    .await;
    let row = shown(store, &account).await;
    assert_eq!(
        categories(&row),
        ["Blue"],
        "the category change shows at once"
    );
    assert_eq!(mailboxes(&row), ["INBOX", "Label_1"], "so does the label");
    assert!(row.mail.flags.flagged(), "the keywords are untouched");

    // Another client added a category meanwhile; the server has not seen ours yet.
    server_reports(store, &account, &key, &["Green", "Red"]).await;
    let row = shown(store, &account).await;
    assert_eq!(
        categories(&row),
        ["Blue", "Green"],
        "the sync's category lands, and the queued change stays on top of it"
    );
    assert_eq!(mailboxes(&row), ["INBOX", "Label_1"]);

    settle(store, &account, recolour, accepted(&key)).await;
    settle(store, &account, label, refused(FailureClass::Permanent)).await;
    let row = shown(store, &account).await;
    assert_eq!(
        categories(&row),
        ["Blue", "Green"],
        "the accepted change stays"
    );
    assert_eq!(mailboxes(&row), ["INBOX"], "the refused label goes back");
    assert!(row.mail.flags.flagged());
}

/// A message filed only under the label being taken off stays listed where it was: a message is
/// always filed somewhere, and where it lands (Gmail's archive) is the next sync's to say.
pub(in crate::contract) async fn a_queued_change_never_leaves_a_message_in_no_mailbox<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-label-last");
    let key = pk("m1");
    stored(store, &account, &key, &["Label_1"]).await;

    queue(
        store,
        &account,
        "unlabel",
        StateEdit::mailboxes(
            key.clone(),
            &BTreeSet::new(),
            &BTreeSet::from([mailbox("Label_1")]),
        ),
    )
    .await;
    assert_eq!(mailboxes(&shown(store, &account).await), ["Label_1"]);
}
