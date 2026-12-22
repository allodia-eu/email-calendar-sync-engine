//! A store that an earlier engine used for a while and handed back.
//!
//! That engine knows nothing of a change let go. A sync of its own writes the message as the server
//! reports it and leaves the server set recorded for the change behind, which by then is out of
//! date: what the message shows is the server's word, and the set is not.

use core::time::Duration;
use std::path::Path;

use engine_core::{
    ids::{AccountId, MailboxId, MessageId, ProviderKey},
    mail::{Keyword, Message, SystemKeyword},
    membership::Memberships,
    search_index::project_message,
    sync::{JmapDataType, SyncScope, SyncState, SyncUpdate},
    write::{
        IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome, ResourceKey,
        StateEdit,
    },
};
use engine_store::{
    ApplyBatch, Clock, DerivedWrite, LeaseRequest, MailSelector, ManualClock, PendingOpClaim,
    Store, StoreRead, WorkerId,
};
use rusqlite::Connection;
use store_sqlite::SqliteStore;

fn account() -> AccountId {
    AccountId::try_from("acct").expect("account id")
}

fn request() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

/// A pass that read `messages`, and ended.
async fn sync(store: &SqliteStore<ManualClock>, clock: &ManualClock, messages: Vec<Message>) {
    let scope = SyncScope::JmapType {
        account: account(),
        data_type: JmapDataType::Email,
    };
    let claim = store
        .claim_sync_scope(account(), &scope, request())
        .await
        .expect("claim");
    let mut derived = DerivedWrite::empty();
    for message in &messages {
        derived.push_mail(project_message(message));
    }
    let (update, cursor) = (SyncUpdate::delta(messages, vec![]), SyncState::new("s"));
    let batch = ApplyBatch::new(&update, &derived, &[], &cursor).observed_from(clock.now());
    store
        .apply_sync_update(&claim.lease, batch)
        .await
        .expect("apply");
    store
        .release_sync_scope(claim.lease)
        .await
        .expect("release");
}

async fn queue_flag(store: &SqliteStore<ManualClock>, name: &str) -> PendingOpId {
    let key = ProviderKey::new("m1").expect("key");
    let flagged = [Keyword::system(SystemKeyword::Flagged)].into();
    let op = PendingOp::new(
        IdempotencyKey::new(name).expect("key"),
        PendingOpKind::MailEdit,
        ResourceKey::new("mail:m1").expect("resource"),
        serde_json::json!({}),
    )
    .with_state_edit(StateEdit::keywords(key, &flagged, &[].into()));
    store
        .enqueue_pending_op(account(), op)
        .await
        .expect("enqueue")
}

/// `(seen, flagged)` as the store shows the message.
async fn shown(store: &SqliteStore<ManualClock>) -> (bool, bool) {
    let rows = store
        .list_mail(&[account()], MailSelector::Newest, 1)
        .await
        .expect("list");
    (rows[0].mail.flags.seen(), rows[0].mail.flags.flagged())
}

/// A store with the message's flag let go, and then the message read by an earlier engine's sync,
/// which found it read and not flagged.
async fn handed_back(path: &Path, clock: &ManualClock) -> SqliteStore<ManualClock> {
    let store = SqliteStore::open(path, clock.clone()).expect("open");
    let message = Message::new(
        MessageId::try_from("m1").expect("message id"),
        Memberships::of_one(MailboxId::try_from("inbox").expect("mailbox id")),
    );
    sync(&store, clock, vec![message]).await;
    let op = queue_flag(&store, "flag").await;
    let PendingOpClaim::Leased(leased) = store
        .claim_pending_op(account(), op, request())
        .await
        .expect("claim")
    else {
        panic!("a fresh op is claimable");
    };
    let unknown = PendingOutcome::NeedsConfirmation {
        detail: "the reply never came".to_owned(),
    };
    store
        .mark_pending_op(&leased.lease, unknown)
        .await
        .expect("mark");
    assert_eq!(shown(&store).await, (false, true));
    drop(store);

    let conn = Connection::open(path).expect("raw open");
    let scope: String = conn
        .query_row("SELECT scope_key FROM message", [], |row| row.get(0))
        .expect("scope");
    conn.execute("UPDATE message SET flags = 1", [])
        .expect("flags");
    conn.execute("DELETE FROM membership WHERE kind = 'keyword'", [])
        .expect("flag removed");
    conn.execute(
        "INSERT INTO membership (scope_key, provider_key, kind, value)
         VALUES (?1, 'm1', 'keyword', '$seen')",
        [scope],
    )
    .expect("read mark");
    drop(conn);
    clock.advance(Duration::from_secs(5));
    let store = SqliteStore::open(path, clock.clone()).expect("open again");
    assert_eq!(shown(&store).await, (true, false));
    store
}

fn clock() -> ManualClock {
    ManualClock::new("2026-01-01T00:00:00Z".parse().expect("instant"))
}

#[tokio::test]
async fn a_pass_with_nothing_to_report_keeps_what_the_earlier_engine_read() {
    let (dir, clock) = (tempfile::tempdir().expect("temp dir"), clock());
    let store = handed_back(&dir.path().join("store.db"), &clock).await;
    sync(&store, &clock, Vec::new()).await;
    assert_eq!(shown(&store).await, (true, false));
}

#[tokio::test]
async fn a_new_change_shows_on_top_of_what_the_earlier_engine_read() {
    let (dir, clock) = (tempfile::tempdir().expect("temp dir"), clock());
    let store = handed_back(&dir.path().join("store.db"), &clock).await;
    let again = queue_flag(&store, "flag-again").await;
    assert_eq!(shown(&store).await, (true, true));
    sync(&store, &clock, Vec::new()).await;
    assert_eq!(shown(&store).await, (true, true));
    store
        .cancel_pending_op(account(), again)
        .await
        .expect("withdrawn");
    assert_eq!(shown(&store).await, (true, false));
}
