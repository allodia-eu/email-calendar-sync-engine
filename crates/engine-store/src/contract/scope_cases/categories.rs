//! Categories: a state axis of their own, stored as a membership kind beside keywords and
//! mailboxes, and replaced only by a change that carries them.

use engine_core::{
    mail::{Category, Keyword, MailState, MailStateChange, SystemKeyword},
    search_index::{MembershipKind, MembershipRow, project_state_change},
    sync::{SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    state_change::seeded_row,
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

async fn listed<S: StoreRead>(store: &S, account: &engine_core::ids::AccountId) -> MailListRow {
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

/// A message's categories are read back with its row, and a state change replaces them only
/// when it carries them: silence (a provider with no categories, or a change saying nothing
/// about them) leaves them standing, and an empty set clears them.
pub(in crate::contract) async fn categories_are_kept_until_a_change_carries_them<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-categories");
    let scope = email_scope(&account);
    let key = pk("m1");
    let apply = |derived: DerivedWrite, objects: Vec<TestObject>, cursor: &'static str| {
        let account = account.clone();
        let scope = scope.clone();
        async move {
            let claim = store
                .claim_sync_scope(account, &scope, lease_request("worker", 300))
                .await
                .unwrap();
            let update = SyncUpdate::delta(objects, vec![]);
            store
                .apply_sync_update(
                    &claim.lease,
                    ApplyBatch::new(&update, &derived, &[], &SyncState::new(cursor)),
                )
                .await
                .unwrap();
            store.release_sync_scope(claim.lease).await.unwrap();
        }
    };

    let mut seed = DerivedWrite::empty();
    seed.messages = vec![seeded_row("m1")];
    seed.memberships = vec![
        MembershipRow {
            key: key.clone(),
            kind: MembershipKind::Mailbox,
            value: "inbox".to_owned(),
        },
        MembershipRow {
            key: key.clone(),
            kind: MembershipKind::Category,
            value: "Rode categorie".to_owned(),
        },
    ];
    apply(seed, vec![TestObject::new("m1", "payload")], "c-1").await;
    assert_eq!(
        listed(store, &account).await.categories,
        vec![category("Rode categorie")]
    );

    // A mark-read from a provider that says nothing about categories.
    let mut silent = DerivedWrite::empty();
    silent.push_state_change(project_state_change(&MailStateChange::keywords(
        key.clone(),
        [Keyword::system(SystemKeyword::Seen)].into_iter().collect(),
    )));
    apply(silent, vec![], "c-2").await;
    let row = listed(store, &account).await;
    assert!(row.mail.flags.seen());
    assert_eq!(
        row.categories,
        vec![category("Rode categorie")],
        "silence on the axis leaves it alone"
    );

    // Graph reports the whole set: one category replaced by two.
    let mut replaced = DerivedWrite::empty();
    replaced.push_state_change(project_state_change(&MailStateChange::new(
        key.clone(),
        MailState::default().with_categories(
            [category("Groen"), category("Project X")]
                .into_iter()
                .collect(),
        ),
    )));
    apply(replaced, vec![], "c-3").await;
    let row = listed(store, &account).await;
    let mut names: Vec<_> = row.categories.iter().map(Category::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["Groen", "Project X"]);
    assert_eq!(
        row.keywords,
        Vec::<Keyword>::new(),
        "the change carried no keyword"
    );
    assert_eq!(
        row.mailboxes.len(),
        1,
        "nor any filing, so the folder stays"
    );

    // An empty set is a real answer: the last category came off.
    let mut cleared = DerivedWrite::empty();
    cleared.push_state_change(project_state_change(&MailStateChange::new(
        key,
        MailState::default().with_categories(std::collections::BTreeSet::new()),
    )));
    apply(cleared, vec![], "c-4").await;
    assert_eq!(
        listed(store, &account).await.categories,
        Vec::<Category>::new()
    );
}
