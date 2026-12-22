//! A store file with edits waiting in its outbox, as an engine at schema version 28 wrote it
//! after a sync against the seeded harness (`tests/fixtures/README.md`).
//!
//! These tests hold the file to its manifest, and check which of the waiting edits this engine
//! still runs: none that would undo an edit the server has already made.

use core::time::Duration;
use std::path::{Path, PathBuf};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    sync::SyncScope,
    write::{
        IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome, ResourceKey,
        StateEdit,
    },
};
use engine_provider::MailEdit;
use engine_store::{
    ClaimRejection, LeaseRequest, MailSelector, ManualClock, PendingOpClaim, PendingOpState, Store,
    StoreRead, WorkerId,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn manifest() -> Value {
    let text = std::fs::read_to_string(fixture("queued_edits.json")).expect("manifest");
    serde_json::from_str(&text).expect("JSON")
}

/// A copy of the file, which opening it with a later engine may migrate.
fn copy(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("store.db");
    std::fs::copy(fixture("queued_edits.db"), &path).expect("copy");
    path
}

fn open(path: &Path) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2027-01-01T00:00:00Z".parse().expect("instant"));
    SqliteStore::open(path, clock).expect("open")
}

fn account(manifest: &Value) -> AccountId {
    AccountId::try_from(manifest["account"].as_str().expect("text")).expect("account id")
}

/// The manifest's operations in `state`.
fn operations<'a>(manifest: &'a Value, state: &str) -> Vec<&'a Value> {
    manifest["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .filter(|op| op["state"] == state)
        .collect()
}

/// The ten edits as today's type makes them, in the order they were queued: what each stored
/// payload and each line of the manifest must read as.
fn edits() -> [MailEdit; 10] {
    let key = |id: &str| ProviderKey::new(id).expect("key");
    let mailbox = |id: &str| MailboxId::try_from(id).expect("mailbox id");
    let (inbox, archive, projects) = (mailbox("a"), mailbox("h"), mailbox("i"));
    [
        MailEdit::delete(key("b2aaaaap")),
        MailEdit::delete(key("caaaaaaq")),
        MailEdit::set_flagged(key("ceaaaaar"), true),
        MailEdit::move_from(key("ciaaaaas"), inbox.clone(), archive.clone()),
        MailEdit::move_from(key("cmaaaaat"), inbox.clone(), archive),
        MailEdit::mark_seen(key("cqaaaaau"), false),
        MailEdit::set_flagged(key("ceaaaaar"), false),
        MailEdit::move_from(key("ciaaaaas"), inbox, projects),
        MailEdit::mark_seen(key("cmaaaaat"), true),
        MailEdit::mark_seen(key("cqaaaaau"), true),
    ]
}

/// The change the store shows for `edit` while it is queued, as the outbox records it.
fn shown(edit: &MailEdit) -> Option<StateEdit> {
    match edit {
        MailEdit::SetKeywords {
            target,
            add,
            remove,
        } => Some(StateEdit::keywords(target.clone(), add, remove)),
        _ => None,
    }
}

fn id(op: &Value) -> PendingOpId {
    serde_json::from_value(op["op"].clone()).expect("an op id")
}

#[test]
fn the_manifest_names_the_ten_edits() {
    let manifest = manifest();
    let named: Vec<MailEdit> = manifest["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|op| serde_json::from_value(op["edit"].clone()).expect("a mail edit"))
        .collect();
    assert_eq!(named, edits());
}

/// Whether a later edit, which the server made, replaced waiting operation `op`: the flag taken off
/// again, and the message moved elsewhere.
fn is_replaced(op: &Value) -> bool {
    [3, 4].contains(&op["op"].as_i64().expect("id"))
}

/// Through the store: each edit still to be made reads as the edit it was, and its row stands where
/// the attempt left it.
#[tokio::test]
async fn the_outbox_lists_every_edit_still_to_be_made_and_can_still_read_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let manifest = manifest();
    let store = open(&copy(&dir));
    let rows = store
        .list_pending_ops(account(&manifest))
        .await
        .expect("outbox");
    let waiting = operations(&manifest, "Pending");
    assert_eq!(waiting.len(), 7);
    let waiting: Vec<&Value> = waiting.into_iter().filter(|op| !is_replaced(op)).collect();
    assert_eq!(rows.len(), waiting.len());
    let edits = edits();
    for (row, op) in rows.iter().zip(waiting) {
        assert_eq!(row.id, id(op));
        let edit: MailEdit = serde_json::from_value(row.payload.clone()).expect("a mail edit");
        assert_eq!(&edit, edit_of(&edits, op), "{op}");
        assert_eq!(row.kind, Some(PendingOpKind::MailEdit));
        assert_eq!(row.state, PendingOpState::Pending);
        assert_eq!(
            row.resource_key.as_str(),
            format!("mail:{}", edit.target().as_str())
        );
        assert_eq!(json!(row.idempotency_key), op["idempotency_key"]);
        assert_eq!(json!(row.attempts), op["attempts"]);
        assert_eq!(json!(row.next_attempt_at), op["next_attempt_at"]);
        let failure = (row.attempts > 0).then_some(FailureClass::Retryable);
        assert_eq!(row.failure_class, failure, "{op}");
    }
    let settled = operations(&manifest, "Succeeded");
    assert_eq!(settled.len(), 3);
    for op in settled {
        let state = store.pending_op_state(id(op)).await.expect("state");
        assert_eq!(state, Some(PendingOpState::Succeeded), "{op}");
    }
}

/// Of the edits an earlier engine left waiting, the two that a later one replaced never run, and
/// neither holds its message back. The others run in the order they were asked for: the mark as
/// read, due at once, waits for the mark as unread, whose failed attempt is not due yet.
#[tokio::test]
async fn an_earlier_engines_edits_run_in_order_without_the_replaced_ones() {
    let dir = tempfile::tempdir().expect("temp dir");
    let account = account(&manifest());
    let path = copy(&dir);
    let clock = ManualClock::new("2026-12-22T13:35:00Z".parse().expect("instant"));
    let store = SqliteStore::open(&path, clock.clone()).expect("open");
    let request = || LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5));
    let claim = async |op: u64| {
        store
            .claim_pending_op(account.clone(), PendingOpId::new(op), request())
            .await
            .expect("claim")
    };
    let batch = async || {
        let leased = store
            .claim_pending_ops(account.clone(), request(), 10)
            .await
            .expect("claim");
        let ids: Vec<u64> = leased.iter().map(|op| op.id.get()).collect();
        (ids, leased)
    };
    let behind = PendingOpClaim::Refused(ClaimRejection::Behind);
    assert_eq!(claim(10).await, behind);
    assert_eq!(batch().await.0, [0_u64; 0]);

    // A new edit of a message whose waiting edit was replaced has nothing in front of it.
    for (n, message) in ["ceaaaaar", "ciaaaaas"].into_iter().enumerate() {
        let op = PendingOp::new(
            IdempotencyKey::new(format!("new-{n}")).expect("key"),
            PendingOpKind::MailEdit,
            ResourceKey::new(format!("mail:{message}")).expect("resource"),
            json!({}),
        );
        let op = store.enqueue_pending_op(account.clone(), op).await;
        let claimed = claim(op.expect("enqueue").get()).await;
        assert!(matches!(claimed, PendingOpClaim::Leased(_)), "{claimed:?}");
    }

    clock.advance(Duration::from_mins(1));
    let (ids, leased) = batch().await;
    assert_eq!(ids, [1, 2, 5, 6]);
    for op in [3, 4] {
        assert_eq!(
            claim(op).await,
            PendingOpClaim::Refused(ClaimRejection::Settled),
            "{op}"
        );
    }
    let made = PendingOutcome::Succeeded {
        provider_key: ProviderKey::new("cqaaaaau").expect("key"),
    };
    let unread = &leased[3].lease;
    store.mark_pending_op(unread, made).await.expect("mark");
    assert_eq!(batch().await.0, [10]);
}

/// Start-up settles, in the rows themselves, the two edits a later one had replaced before this
/// engine opened the file: a claim may never come, and an earlier engine that opens the file again
/// would run them. The message is shown as the later one left it.
#[tokio::test]
async fn start_up_settles_what_an_earlier_engine_left_waiting() {
    let dir = tempfile::tempdir().expect("temp dir");
    let account = account(&manifest());
    let path = copy(&dir);
    let flagged = async |store: &SqliteStore<ManualClock>| {
        let key = [ProviderKey::new("ceaaaaar").expect("key")];
        let rows = store
            .list_mail(core::slice::from_ref(&account), MailSelector::Keys(&key), 1)
            .await
            .expect("read");
        rows[0].mail.flags.flagged()
    };
    let store = open(&path);
    assert!(flagged(&store).await, "as the earlier engine showed it");
    let recovered = store.recover_interrupted_ops().await.expect("recover");
    assert_eq!(recovered, 0, "none was in flight");
    assert!(!flagged(&store).await);
    drop(store);

    let conn = Connection::open(&path).expect("raw open");
    let waiting: Vec<i64> = conn
        .prepare("SELECT id FROM pending_op WHERE state = 'Pending' ORDER BY id")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<rusqlite::Result<_>>()
        .expect("rows");
    assert_eq!(waiting, [1, 2, 5, 6, 10]);
    let payloads: i64 = conn
        .query_row("SELECT count(*) FROM pending_op_payload", [], |r| r.get(0))
        .expect("count");
    assert_eq!(payloads, 5);
}

/// The edit that `op` of the manifest is.
fn edit_of<'a>(edits: &'a [MailEdit; 10], op: &Value) -> &'a MailEdit {
    let index = usize::try_from(op["op"].as_i64().expect("id")).expect("positive") - 1;
    &edits[index]
}

/// A check of the frozen file and not of the engine: its columns that no read of the store
/// returns, over every row, so that a file recorded wrongly or with a row too many is noticed. Of
/// the engine it holds only that the recorded [`StateEdit`] still reads.
#[test]
fn the_recorded_rows_are_the_manifests_and_no_others() {
    let dir = tempfile::tempdir().expect("temp dir");
    let manifest = manifest();
    let conn = Connection::open(copy(&dir)).expect("raw open");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("version");
    assert_eq!(json!(version), manifest["schema_version"]);

    let count: i64 = conn
        .query_row("SELECT count(*) FROM pending_op", [], |r| r.get(0))
        .expect("count");
    let edits = edits();
    assert_eq!(usize::try_from(count).expect("a count"), edits.len());
    for op in manifest["operations"].as_array().expect("operations") {
        let edit = edit_of(&edits, op);
        let (state, resource, depends_on, change, payloads): (
            String,
            String,
            String,
            Option<String>,
            i64,
        ) = conn
            .query_row(
                "SELECT state, resource_key, depends_on, keyword_edit,
                        (SELECT count(*) FROM pending_op_payload WHERE op_id = pending_op.id)
                   FROM pending_op WHERE id = ?1",
                [op["op"].as_i64().expect("id")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .expect("row");
        assert_eq!(json!(state), op["state"]);
        assert_eq!(resource, format!("mail:{}", edit.target().as_str()));
        assert_eq!(depends_on, "[]", "{op}");
        let change: Option<StateEdit> =
            change.map(|text| serde_json::from_str(&text).expect("a state edit"));
        assert_eq!(change, shown(edit), "{op}");
        // A settled edit keeps its row and loses its payload.
        assert_eq!(payloads, i64::from(state == "Pending"), "{op}");
    }
}

/// The store and the server state in the manifest are of one moment.
#[tokio::test]
async fn the_mail_scope_resumes_from_the_state_the_server_was_in() {
    let dir = tempfile::tempdir().expect("temp dir");
    let manifest = manifest();
    let account = account(&manifest);
    let store = open(&copy(&dir));
    let scope: SyncScope = serde_json::from_value(json!({
        "JmapType": {"account": account, "data_type": "Email"}
    }))
    .expect("scope");
    let request = LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5));
    let claim = store
        .claim_sync_scope(account, &scope, request)
        .await
        .expect("claim");
    assert_eq!(
        json!(claim.state.expect("a cursor")),
        manifest["server_state"]["email_state"]
    );
}
