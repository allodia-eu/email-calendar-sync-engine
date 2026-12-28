//! Every kind of write that changes the stored mail is told to the watcher, and nothing else is.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use engine_core::{
    error::FailureClass,
    ids::AccountId,
    mail::{Category, LabelId},
    sync::{SyncState, SyncUpdate},
};

use super::{
    TestObject, acct, email_scope, lease_request,
    outbox_cases::{
        FLAGGED, SEEN, accepted, flag, passes_over, queue, refused, server_reports, settle, stored,
        unknown,
    },
    pk,
    scope_cases::{apply_in, message, other_scope, store_message, sync_page},
};
use crate::{
    ChangedMessages, LabelRewrite, MAX_NAMED_MESSAGES, MailChanged,
    apply::{ApplyBatch, DerivedWrite},
    lease::{Clock, ManualClock},
    read::StoreRead,
    store::Store,
};

/// What a store's watcher was told and nobody has asked about yet.
pub(super) struct Told(Arc<Mutex<Vec<MailChanged>>>);

impl Told {
    pub(super) fn of<S: Store>(store: &S) -> Self {
        let told = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&told);
        store.watch_mail(Arc::new(move |change: &MailChanged| {
            heard.lock().unwrap().push(change.clone());
        }));
        Self(told)
    }

    /// The keys told of `account` since the last call, in order. No other account was named.
    pub(super) fn keys(&self, account: &AccountId) -> Vec<String> {
        let mut keys = BTreeSet::new();
        for change in self.0.lock().unwrap().drain(..) {
            assert_eq!(&change.account, account);
            let ChangedMessages::Keys(named) = change.messages else {
                panic!("few enough to name");
            };
            keys.extend(named.iter().map(|key| key.as_str().to_owned()));
        }
        keys.into_iter().collect()
    }

    fn all(&self) -> Vec<MailChanged> {
        self.0.lock().unwrap().drain(..).collect()
    }
}

/// A message stored, one taken out by name, and one a whole listing no longer holds. A write that
/// is refused, or that touches no message, tells nothing.
pub(super) async fn a_sync_tells_what_it_stored_and_removed<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let (account, told) = (acct("acct-watch-sync"), Told::of(store));
    let scope = email_scope(&account);
    let mail = ["m1", "m2", "m3"].map(|key| (key, None, ["inbox"].as_slice()));
    apply_in(store, &account, &scope, "s1", &mail).await;
    assert_eq!(told.keys(&account), ["m1", "m2", "m3"]);
    passes_over(store, &account, clock.now()).await;
    assert_eq!(told.keys(&account), [""; 0]);

    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("sync", 300))
        .await
        .unwrap();
    let (derived, cursor) = (DerivedWrite::empty(), SyncState::new("s2"));
    let named = SyncUpdate::<TestObject>::delta(vec![], vec![pk("m1")]);
    let whole = SyncUpdate::<TestObject>::snapshot(vec![], [pk("m2")].into());
    for (update, gone) in [(named, "m1"), (whole, "m3")] {
        let batch = ApplyBatch::new(&update, &derived, &[], &cursor);
        store.apply_sync_update(&claim.lease, batch).await.unwrap();
        assert_eq!(told.keys(&account), [gone]);
    }

    let stale = claim.lease.clone();
    store.release_sync_scope(claim.lease).await.unwrap();
    store
        .claim_sync_scope(account.clone(), &scope, lease_request("later", 300))
        .await
        .unwrap();
    let update = SyncUpdate::<TestObject>::delta(vec![], vec![pk("m2")]);
    let batch = ApplyBatch::new(&update, &derived, &[], &cursor);
    store.apply_sync_update(&stale, batch).await.unwrap_err();
    assert_eq!(told.keys(&account), [""; 0]);
}

/// An arrival that joins two conversations names the messages it moves, in every folder.
pub(super) async fn an_arrival_tells_the_messages_it_threads_anew<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-watch-thread");
    let (inbox, sent) = (email_scope(&account), other_scope(&account));
    let one = [message("m1", "Inbox", &["b@example.com"], &[])];
    sync_page(store, &account, &inbox, "s1", &one).await;
    let other = [message("m2", "Sent", &["c@example.com"], &[])];
    sync_page(store, &account, &sent, "s1", &other).await;

    let told = Told::of(store);
    let ids = ["b@example.com", "c@example.com"];
    let joins = [message("m3", "Inbox", &["a@example.com"], &ids)];
    sync_page(store, &account, &inbox, "s2", &joins).await;
    assert_eq!(told.keys(&account), ["m1", "m2", "m3"]);
}

/// A queued change is told when it shows, when it is withdrawn or refused, when the server's word
/// replaces it, and when a pass ends without it.
pub(super) async fn a_queued_change_is_told_as_it_comes_and_goes<S: Store + StoreRead>(
    store: &S,
    clock: &ManualClock,
) {
    let (account, key) = (acct("acct-watch-edit"), pk("m1"));
    stored(store, &account, &key, &[]).await;
    let told = Told::of(store);

    let withdrawn = queue(store, &account, "withdrawn", flag(&key, true)).await;
    assert_eq!(told.keys(&account), ["m1"]);
    store
        .cancel_pending_op(account.clone(), withdrawn)
        .await
        .unwrap();
    assert_eq!(told.keys(&account), ["m1"]);

    let op = queue(store, &account, "refused", flag(&key, true)).await;
    assert_eq!(told.keys(&account), ["m1"]);
    settle(store, &account, op, refused(FailureClass::Permanent)).await;
    assert_eq!(told.keys(&account), ["m1"]);

    let op = queue(store, &account, "accepted", flag(&key, true)).await;
    settle(store, &account, op, accepted(&key)).await;
    assert_eq!(told.keys(&account), ["m1"]);
    server_reports(store, &account, &key, &[SEEN, FLAGGED], None).await;
    assert_eq!(told.keys(&account), ["m1"]);

    let op = queue(store, &account, "lost", flag(&key, false)).await;
    settle(store, &account, op, unknown()).await;
    assert_eq!(told.keys(&account), ["m1"]);
    clock.advance(core::time::Duration::from_secs(5));
    passes_over(store, &account, clock.now()).await;
    assert_eq!(told.keys(&account), ["m1"]);
}

/// Renaming a label, and removing one, names the messages that carry it.
pub(super) async fn a_label_rewrite_tells_the_messages_that_carry_it<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-watch-label");
    store_message(store, &account, "m1", &[], &["Work"]).await;
    store_message(store, &account, "m2", &[], &["Home"]).await;
    let told = Told::of(store);
    let label = |name: &str| LabelId::Category(Category::new(name).unwrap());
    let rename = LabelRewrite::new(&label("Work"), Some(&label("Clients"))).unwrap();
    store
        .rewrite_account_label(&account, &rename)
        .await
        .unwrap();
    assert_eq!(told.keys(&account), ["m1"]);
    let strip = LabelRewrite::new(&label("Home"), None).unwrap();
    store.rewrite_account_label(&account, &strip).await.unwrap();
    assert_eq!(told.keys(&account), ["m2"]);
}

/// A forgotten folder names every message it held.
pub(super) async fn a_forgotten_folder_tells_what_it_held<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-watch-forget");
    let (kept, gone) = (email_scope(&account), other_scope(&account));
    let mail = |key| [(key, None, ["inbox"].as_slice())];
    apply_in(store, &account, &kept, "s1", &mail("m1")).await;
    apply_in(store, &account, &gone, "s1", &mail("m2")).await;
    let told = Told::of(store);
    let claim = store
        .claim_sync_scope(account.clone(), &gone, lease_request("sync", 300))
        .await
        .unwrap();
    store.forget_scope(claim.lease).await.unwrap();
    assert_eq!(told.keys(&account), ["m2"]);
}

/// A write of more messages than are named says so for its account, once; one of exactly as many
/// names them. A watcher that panics fails neither the write nor the watcher after it.
pub(super) async fn a_large_write_tells_its_account_and_a_panic_stops_nothing<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let account = acct("acct-watch-large");
    store.watch_mail(Arc::new(|_: &MailChanged| panic!("a watcher's own fault")));
    let told = Told::of(store);
    let names: Vec<_> = (0..=MAX_NAMED_MESSAGES)
        .map(|at| format!("m{at}"))
        .collect();
    let mail: Vec<_> = names
        .iter()
        .map(|key| (key.as_str(), None, ["inbox"].as_slice()))
        .collect();
    let scope = email_scope(&account);
    apply_in(store, &account, &scope, "s1", &mail[1..]).await;
    assert_eq!(told.keys(&account).len(), MAX_NAMED_MESSAGES);
    let other = other_scope(&account);
    apply_in(store, &account, &other, "s1", &mail).await;
    let all = MailChanged {
        account: account.clone(),
        messages: ChangedMessages::All,
    };
    assert_eq!(told.all(), [all]);
    assert_eq!(
        store.object_keys(&other).await.unwrap().len(),
        names.len(),
        "the write stands"
    );
}
