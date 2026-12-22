//! Unit tests for the crate-root store wiring: `Debug` redaction and the
//! normalizer-version / per-scope cursor-clear reconciliation.

use engine_store::ManualClock;

use super::SqliteStore;

#[test]
fn debug_is_redacted() {
    // The Debug form must not expose the connection (it may map sensitive data).
    let store = SqliteStore::open_in_memory(ManualClock::new(
        "2026-01-01T00:00:00Z".parse().expect("valid instant"),
    ))
    .expect("open");
    let rendered = format!("{store:?}");
    assert!(rendered.contains("SqliteStore"));
    assert!(rendered.contains(".."));
}

#[test]
fn a_normalizer_version_change_clears_sync_cursors() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::migrations::migrate(&mut conn).unwrap();

    // A synced scope carries a cursor; reconciling at the same version keeps it.
    super::reconcile_normalizer_version(&mut conn, 1).unwrap();
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token, cursor, collection_tag)
         VALUES ('s', 'a', 1, 'c1', 't1')",
        [],
    )
    .unwrap();
    super::reconcile_normalizer_version(&mut conn, 1).unwrap();
    let cursor: Option<String> = conn
        .query_row(
            "SELECT cursor FROM sync_scope WHERE scope_key = 's'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        cursor.as_deref(),
        Some("c1"),
        "unchanged version keeps cursors"
    );

    // A bump clears the cursor, so the next sync re-snapshots + re-normalizes, and the
    // collection tag with it: a calendar whose tag has not moved is otherwise skipped as
    // unchanged, and keeps the old projection.
    super::reconcile_normalizer_version(&mut conn, 2).unwrap();
    let (cursor, tag): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT cursor, collection_tag FROM sync_scope WHERE scope_key = 's'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(cursor, None, "a version bump clears cursors");
    assert_eq!(tag, None, "a version bump clears collection tags");
}

/// Two openers of one store both find an older normalizer version; the first records the new one
/// and syncs a scope before the second gets to write.
#[test]
fn a_second_opener_keeps_the_cursors_synced_since_the_first_recorded_the_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut first = rusqlite::Connection::open(&path).unwrap();
    crate::migrations::migrate(&mut first).unwrap();
    let mut second = rusqlite::Connection::open(&path).unwrap();
    assert!(!super::normalizer_version_is(&first, 2).unwrap());
    assert!(!super::normalizer_version_is(&second, 2).unwrap());

    super::record_normalizer_version(&mut first, 2).unwrap();
    first
        .execute(
            "INSERT INTO sync_scope (scope_key, account, token, cursor, lease_expiry)
             VALUES ('s', 'a', 5, 'c1', '2099-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    super::record_normalizer_version(&mut second, 2).unwrap();

    assert_eq!(
        cursor_token_lease(&first),
        (
            Some("c1".to_owned()),
            5,
            Some("2099-01-01T00:00:00Z".to_owned())
        )
    );
}

/// A newer build may upgrade the store after an older one has checked its schema. The older one
/// then neither clears the cursors nor records its own normalizer version over the newer one's.
#[test]
fn an_older_build_leaves_the_normalizer_version_of_a_store_a_newer_one_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut newer = rusqlite::Connection::open(&path).unwrap();
    let schema = crate::migrations::migrate(&mut newer).unwrap().version;
    let mut older = rusqlite::Connection::open(&path).unwrap();

    newer
        .execute_batch(&format!("PRAGMA user_version = {};", schema + 1))
        .unwrap();
    newer
        .execute_batch(
            "INSERT INTO meta (key, value) VALUES ('normalizer_version', '3');
             INSERT INTO sync_scope (scope_key, account, token, cursor)
             VALUES ('s', 'a', 5, 'c1');",
        )
        .unwrap();
    let refused = super::reconcile_normalizer_version(&mut older, 2).unwrap_err();

    assert!(
        refused.to_string().contains("newer than this build"),
        "{refused}"
    );
    assert_eq!(cursor_token_lease(&newer), (Some("c1".to_owned()), 5, None));
    assert!(super::normalizer_version_is(&newer, 3).unwrap());
}

/// A scope mid-sync: a cursor plus a live lease under fencing token 5.
fn scope_mid_sync() -> rusqlite::Connection {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    crate::migrations::migrate(&mut conn).unwrap();
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token, cursor, lease_expiry) \
             VALUES ('s', 'a', 5, 'c1', '2099-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn
}

fn cursor_token_lease(conn: &rusqlite::Connection) -> (Option<String>, i64, Option<String>) {
    conn.query_row(
        "SELECT cursor, token, lease_expiry FROM sync_scope WHERE scope_key = 's'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}

#[test]
fn clearing_a_cursor_fences_off_the_pass_holding_it() {
    // Freed without a new token, the pass would still commit its cursor back over the clear.
    let conn = scope_mid_sync();
    super::clear_one_cursor(&conn, "s").unwrap();
    assert_eq!(cursor_token_lease(&conn), (None, 6, None));
}

#[test]
fn a_reset_fences_off_every_pass_holding_a_scope() {
    let conn = scope_mid_sync();
    super::clear_sync_cursors(&conn).unwrap();
    assert_eq!(cursor_token_lease(&conn), (None, 6, None));
}

#[tokio::test]
async fn the_expansion_window_round_trips_and_is_lease_gated() {
    use core::time::Duration;

    use engine_core::{
        ids::AccountId,
        sync::{JmapDataType, SyncScope},
        time::{ExpansionWindow, Horizon, TimeZoneId, TzdataVersion},
    };
    use engine_store::{LeaseRequest, Store, StoreError, StoreRead, WorkerId};

    let store = SqliteStore::open_in_memory(ManualClock::new(
        "2026-01-01T00:00:00Z".parse().expect("valid instant"),
    ))
    .expect("open");
    let account = AccountId::try_from("acct-1").unwrap();
    let scope = SyncScope::JmapType {
        account: account.clone(),
        data_type: JmapDataType::CalendarEvent,
    };
    let window = ExpansionWindow::new(
        Horizon::new(
            "2026-01-01T00:00:00Z".parse().unwrap(),
            "2026-12-31T00:00:00Z".parse().unwrap(),
        )
        .unwrap(),
        TimeZoneId::iana("Europe/Amsterdam").unwrap(),
        TzdataVersion::new("2026f"),
    );

    // A scope nothing has expanded has no window — which is what makes a reconcile before
    // the first sync refusable rather than a silently empty calendar.
    assert_eq!(store.expansion_window(&scope).await.unwrap(), None);

    let req = LeaseRequest::new(WorkerId::new("w-1"), Duration::from_mins(1));
    let claim = store
        .claim_sync_scope(account.clone(), &scope, req.clone())
        .await
        .unwrap();
    store
        .set_expansion_window(&claim.lease, &window)
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();

    assert_eq!(
        store.expansion_window(&scope).await.unwrap(),
        Some(window.clone()),
        "the horizon and the zone both survive the round trip"
    );

    // It is written under the scope's fencing token, exactly like the rows it describes: a
    // worker whose lease has been superseded cannot move the window out from under the one
    // that owns the scope now.
    let superseded = store.claim_sync_scope(account, &scope, req).await.unwrap();
    store.abandon_sync_leases().await.unwrap();
    assert!(matches!(
        store.set_expansion_window(&superseded.lease, &window).await,
        Err(StoreError::StaleLease)
    ));
}

#[tokio::test]
async fn a_file_store_reads_through_a_connection_that_cannot_write() {
    // `query_only` on the readers is what makes the read/write routing checkable at
    // all: without it a write handed to `read` would quietly take a reader's lock,
    // succeed, and leave the split looking correct while it silently serialized
    // again. The on-disk contract run is the gate this pragma arms.
    let dir = tempfile::tempdir().expect("temp dir");
    let store = SqliteStore::open(
        dir.path().join("readers.sqlite"),
        ManualClock::new("2026-01-01T00:00:00Z".parse().expect("valid instant")),
    )
    .expect("open file store");

    let insert = "INSERT INTO meta (key, value) VALUES ('probe', '1')";
    let refused = store
        .read(move |conn| {
            conn.execute(insert, [])
                .map_err(|err| engine_store::StoreError::Backend(err.to_string()))
        })
        .await;
    assert!(
        refused.is_err_and(|err| matches!(
            err,
            engine_store::StoreError::Backend(message) if message.contains("readonly")
        )),
        "a reader must refuse a write outright"
    );

    // The same statement on the writer succeeds, so the refusal above is the routing
    // and not a broken schema.
    store
        .call(move |conn| Ok(conn.execute(insert, []).expect("the writer accepts it")))
        .await
        .unwrap();
    let stored = store
        .read(|conn| {
            Ok(conn
                .query_row("SELECT value FROM meta WHERE key = 'probe'", [], |row| {
                    row.get::<_, String>(0)
                })
                .expect("read it back"))
        })
        .await
        .unwrap();
    assert_eq!(stored, "1", "a reader sees the writer's committed row");
}

/// A row enqueued before v14 has no kind, so nothing can say which request type its
/// payload is. It must be **listed** (a host has to be able to see it and clear it) and
/// never **claimed** (attempting it would mean guessing which provider verb to run).
///
/// This is the shape a store carries after upgrading with work already stuck in it.
#[tokio::test]
async fn a_pre_v14_row_is_listed_and_cancellable_but_never_claimed() {
    use engine_core::{
        ids::{AccountId, ProviderKey},
        write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
    };
    use engine_store::{
        ClaimRejection, LeaseRequest, PendingOpClaim, PendingOpState, Store, StoreRead, WorkerId,
    };

    let store = SqliteStore::open_in_memory(ManualClock::new(
        "2026-01-01T00:00:00Z".parse().expect("valid instant"),
    ))
    .expect("open");
    let account = AccountId::new(ProviderKey::new("acct-legacy").unwrap());

    // Write the row the way a pre-v14 build did: every queue column at its default.
    store
        .call(|conn| {
            conn.execute(
                "INSERT INTO pending_op
                     (account, idempotency_key, resource_key, depends_on, state, token,
                      lease_expiry)
                 VALUES ('acct-legacy', 'edit:1757942400:7', 'mail:imap:v1:u42@INBOX', '[]',
                         'Pending', 0, NULL)",
                [],
            )
            .expect("seed a pre-v14 row");
            conn.execute(
                "INSERT INTO pending_op_payload (op_id, payload) VALUES (last_insert_rowid(), 'null')",
                [],
            )
            .expect("seed its payload");
            Ok(())
        })
        .await
        .unwrap();
    let op = PendingOpId::new(1);

    // Listed, and honest about what it is: the kind was never recorded.
    let rows = store.list_pending_ops(account.clone()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, op);
    assert_eq!(rows[0].kind, None);
    assert_eq!(rows[0].state, PendingOpState::Pending);

    // Never claimed, by either claim: a drainer must not guess at it.
    assert_eq!(
        store
            .claim_pending_op(
                account.clone(),
                op,
                LeaseRequest::new(WorkerId::new("drainer"), core::time::Duration::from_mins(5)),
            )
            .await
            .unwrap(),
        PendingOpClaim::Refused(ClaimRejection::Unknown)
    );
    assert_eq!(
        store
            .claim_pending_ops(
                account.clone(),
                LeaseRequest::new(WorkerId::new("drainer"), core::time::Duration::from_mins(5)),
                10,
            )
            .await
            .unwrap(),
        []
    );

    // It holds nothing back either: a new edit of its message goes out.
    let edit = PendingOp::new(
        IdempotencyKey::new("edit").unwrap(),
        PendingOpKind::MailEdit,
        ResourceKey::new("mail:imap:v1:u42@INBOX").unwrap(),
        serde_json::Value::Null,
    );
    let edit = store
        .enqueue_pending_op(account.clone(), edit)
        .await
        .unwrap();
    let request = LeaseRequest::new(WorkerId::new("driver"), core::time::Duration::from_mins(5));
    let claim = store.claim_pending_op(account.clone(), edit, request).await;
    assert!(matches!(claim, Ok(PendingOpClaim::Leased(_))), "{claim:?}");

    // And a host can clear it, which is the only way it ever leaves the queue.
    assert_eq!(
        store.cancel_pending_op(account.clone(), op).await.unwrap(),
        None
    );
    let left = store.list_pending_ops(account).await.unwrap();
    assert_eq!(left.iter().map(|row| row.id).collect::<Vec<_>>(), [edit]);
}

/// A pre-v14 row an older build left `InFlight` under a lease that has since lapsed: no claim
/// leases it now, so nothing else ever releases it. Recovery must, or it holds its resource
/// against every batch claim and refuses the host's withdrawal as "in flight" for ever.
#[tokio::test]
async fn a_pre_v14_row_left_in_flight_is_released_and_cancellable() {
    use engine_core::{
        ids::{AccountId, ProviderKey},
        write::{IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, ResourceKey},
    };
    use engine_store::{LeaseRequest, PendingOpState, Store, StoreRead, WorkerId};

    let store = SqliteStore::open_in_memory(ManualClock::new(
        "2026-01-01T00:00:00Z".parse().expect("valid instant"),
    ))
    .expect("open");
    let account = AccountId::new(ProviderKey::new("acct-legacy").unwrap());
    store
        .call(|conn| {
            conn.execute(
                "INSERT INTO pending_op
                     (account, idempotency_key, resource_key, depends_on, state, token,
                      lease_expiry)
                 VALUES ('acct-legacy', 'edit:1757942400:7', 'mail:imap:v1:u42@INBOX', '[]',
                         'InFlight', 1, '2025-12-31T23:00:00Z')",
                [],
            )
            .expect("seed a pre-v14 row in flight");
            conn.execute(
                "INSERT INTO pending_op_payload (op_id, payload) VALUES (last_insert_rowid(), 'null')",
                [],
            )
            .expect("seed its payload");
            Ok(())
        })
        .await
        .unwrap();
    let legacy = PendingOpId::new(1);

    // A current write to the same resource is not held behind the dead legacy lease.
    store
        .enqueue_pending_op(
            account.clone(),
            PendingOp::new(
                IdempotencyKey::new("edit:new").unwrap(),
                PendingOpKind::MailEdit,
                ResourceKey::new("mail:imap:v1:u42@INBOX").unwrap(),
                serde_json::Value::Null,
            ),
        )
        .await
        .unwrap();
    let claimed = store
        .claim_pending_ops(
            account.clone(),
            LeaseRequest::new(WorkerId::new("drainer"), core::time::Duration::from_mins(5)),
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        claimed.len(),
        1,
        "the legacy row's dead lease holds nothing"
    );

    let rows = store.list_pending_ops(account.clone()).await.unwrap();
    let row = rows.iter().find(|row| row.id == legacy).expect("listed");
    assert_eq!(row.state, PendingOpState::Pending);
    assert_eq!(
        store
            .cancel_pending_op(account.clone(), legacy)
            .await
            .unwrap(),
        None
    );
}
