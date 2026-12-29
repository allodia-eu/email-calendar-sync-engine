//! An account's labels: the list it keeps, replaced whole, and the labels its messages carry.

use engine_core::{
    ids::AccountId,
    mail::{Category, Keyword, Label, LabelColour, LabelId, Rgb},
    search_index::{MembershipKind, MembershipRow},
    sync::{SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    state_change::seeded_row,
};
use crate::{
    LabelRewrite,
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    read::StoreRead,
    store::Store,
};

fn keyword_label(text: &str) -> LabelId {
    LabelId::Keyword(Keyword::new(text).unwrap())
}

fn category_label(text: &str) -> LabelId {
    LabelId::Category(Category::new(text).unwrap())
}

/// Stores one message of `account` carrying the given keyword and category memberships.
pub(in crate::contract) async fn store_message<S: Store>(
    store: &S,
    account: &AccountId,
    key: &str,
    keywords: &[&str],
    categories: &[&str],
) {
    let scope = email_scope(account);
    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("labels", 300))
        .await
        .unwrap();
    let mut derived = DerivedWrite::empty();
    derived.messages = vec![seeded_row(key)];
    let row = |kind, value: &&str| MembershipRow {
        key: pk(key),
        kind,
        value: (*value).to_owned(),
    };
    derived.memberships = keywords
        .iter()
        .map(|value| row(MembershipKind::Keyword, value))
        .chain(
            categories
                .iter()
                .map(|value| row(MembershipKind::Category, value)),
        )
        .collect();
    let update = SyncUpdate::delta(vec![TestObject::new(key, "payload")], vec![]);
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new("c-1")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

/// Replacing the list replaces it whole and in order, an empty list clears it, a colour
/// survives the round trip, and one account's list is not another's.
pub(in crate::contract) async fn replacing_an_accounts_labels_replaces_the_whole_list<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (one, two) = (acct("acct-labels-1"), acct("acct-labels-2"));
    assert_eq!(store.account_labels(&one).await.unwrap(), vec![]);

    let red = LabelColour::new(Rgb::new(0xff, 0, 0)).with_text(Rgb::new(0xff, 0xff, 0xff));
    let first = vec![
        Label::new(category_label("Work"), "Work").with_colour(Some(red)),
        Label::new(category_label("Home"), "Home"),
    ];
    store.replace_account_labels(&one, &first).await.unwrap();
    assert_eq!(store.account_labels(&one).await.unwrap(), first);

    let second = vec![Label::new(category_label("Travel"), "Travel")];
    store.replace_account_labels(&one, &second).await.unwrap();
    assert_eq!(
        store.account_labels(&one).await.unwrap(),
        second,
        "a label the new list lacks is gone"
    );

    store
        .replace_account_labels(&two, &[Label::new(keyword_label("tag"), "tag")])
        .await
        .unwrap();
    assert_eq!(store.account_labels(&one).await.unwrap(), second);
    assert_eq!(store.account_labels(&two).await.unwrap().len(), 1);

    store.replace_account_labels(&one, &[]).await.unwrap();
    assert_eq!(store.account_labels(&one).await.unwrap(), vec![]);
    assert_eq!(store.account_labels(&two).await.unwrap().len(), 1);
}

/// The labels in use are the distinct label keywords and categories of the account's messages:
/// a protocol's own keyword and a junk verdict are not labels, and another account's messages
/// do not count.
pub(in crate::contract) async fn labels_in_use_come_from_the_messages_memberships<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (one, two) = (acct("acct-in-use-1"), acct("acct-in-use-2"));
    assert!(store.labels_in_use(&one).await.unwrap().is_empty());

    store_message(
        store,
        &one,
        "m1",
        &["$seen", "$flagged", "junk", "project", "$label1"],
        &["Work"],
    )
    .await;
    store_message(
        store,
        &one,
        "m2",
        &["project", "$forwarded"],
        &["Work", "Home"],
    )
    .await;
    store_message(store, &two, "m1", &["elsewhere"], &["Other"]).await;

    let in_use = store.labels_in_use(&one).await.unwrap();
    assert_eq!(
        in_use.into_iter().collect::<Vec<_>>(),
        {
            let mut expected = vec![
                keyword_label("$label1"),
                keyword_label("project"),
                category_label("Home"),
                category_label("Work"),
            ];
            expected.sort();
            expected
        },
        "each label once; no system keyword, no verdict, nothing of the other account"
    );
    assert_eq!(store.labels_in_use(&two).await.unwrap().len(), 2);
}

/// A stored value the id types reject is no label, and does not fail the read.
pub(in crate::contract) async fn a_stored_value_that_is_no_label_is_skipped<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-odd-values");
    store_message(store, &account, "m1", &["", "fine"], &["   ", "Ok"]).await;
    assert_eq!(
        store
            .labels_in_use(&account)
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [keyword_label("fine"), category_label("Ok")]
    );
}

/// Renaming a label rewrites it on every message of the account and no other, a category
/// matching ignoring case; removing it strips it; a message that has the new name too keeps one.
pub(in crate::contract) async fn rewriting_a_label_changes_every_message_of_the_account<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (one, two) = (acct("acct-rewrite-1"), acct("acct-rewrite-2"));
    store_message(store, &one, "m1", &["project"], &["Work", "Clients"]).await;
    store_message(store, &one, "m2", &["project", "other"], &["work"]).await;
    store_message(store, &two, "m1", &["project"], &["Work"]).await;

    let rename =
        LabelRewrite::new(&category_label("Work"), Some(&category_label("Clients"))).unwrap();
    store.rewrite_account_label(&one, &rename).await.unwrap();
    assert_eq!(
        store
            .labels_in_use(&one)
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [
            keyword_label("other"),
            keyword_label("project"),
            category_label("Clients")
        ]
    );
    let rows = store
        .list_mail(
            core::slice::from_ref(&one),
            crate::read::MailSelector::Newest,
            usize::MAX,
        )
        .await
        .unwrap();
    assert!(
        rows.iter().all(|row| row.categories.len() == 1),
        "a message that held both names keeps one"
    );

    let strip = LabelRewrite::new(&keyword_label("project"), None).unwrap();
    store.rewrite_account_label(&one, &strip).await.unwrap();
    assert_eq!(
        store
            .labels_in_use(&one)
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [keyword_label("other"), category_label("Clients")]
    );

    assert_eq!(
        store
            .labels_in_use(&two)
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [keyword_label("project"), category_label("Work")],
        "another account keeps its own"
    );
    assert!(
        LabelRewrite::new(
            &LabelId::Mailbox(engine_core::ids::MailboxId::try_from("label-1").unwrap()),
            None
        )
        .is_none(),
        "a mailbox label is left to the sync"
    );
}
