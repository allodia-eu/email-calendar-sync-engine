//! A store file with edits waiting in its outbox, as an engine at schema version 28 wrote it
//! after a sync against the seeded harness (`tests/fixtures/README.md`).
//!
//! These tests hold the file to its manifest, so that a test about what a later engine does with
//! the waiting edits starts from facts. They say nothing about which of them should run.

use core::time::Duration;
use std::path::{Path, PathBuf};

use engine_core::{ids::AccountId, sync::SyncScope, write::PendingOpKind};
use engine_store::{LeaseRequest, ManualClock, PendingOpState, Store, StoreRead, WorkerId};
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

#[tokio::test]
async fn the_outbox_lists_every_waiting_edit_of_the_manifest() {
    let dir = tempfile::tempdir().expect("temp dir");
    let manifest = manifest();
    let store = open(&copy(&dir));
    let rows = store
        .list_pending_ops(account(&manifest))
        .await
        .expect("outbox");
    let listed: Vec<Value> = rows
        .iter()
        .map(|row| {
            assert_eq!(row.kind, Some(PendingOpKind::MailEdit));
            assert_eq!(row.state, PendingOpState::Pending);
            json!({
                "op": row.id,
                "idempotency_key": row.idempotency_key,
                "edit": row.payload,
                "attempts": row.attempts,
                "next_attempt_at": row.next_attempt_at,
            })
        })
        .collect();
    let waiting: Vec<Value> = operations(&manifest, "Pending")
        .into_iter()
        .map(|op| {
            json!({
                "op": op["op"],
                "idempotency_key": op["idempotency_key"],
                "edit": op["edit"],
                "attempts": op["attempts"],
                "next_attempt_at": op["next_attempt_at"],
            })
        })
        .collect();
    assert_eq!(waiting.len(), 7);
    assert_eq!(listed, waiting);
}

/// Read raw: the store keeps a settled edit as a row without its payload, so what is left of it is
/// its resource, and the state change where it was one.
#[test]
fn the_file_holds_the_succeeded_edits_without_their_payload() {
    let dir = tempfile::tempdir().expect("temp dir");
    let manifest = manifest();
    let conn = Connection::open(copy(&dir)).expect("raw open");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("version");
    assert_eq!(json!(version), manifest["schema_version"]);

    let settled = operations(&manifest, "Succeeded");
    assert_eq!(settled.len(), 3);
    for op in settled {
        let (state, resource, change, payloads): (String, String, Option<String>, i64) = conn
            .query_row(
                "SELECT state, resource_key, keyword_edit,
                        (SELECT count(*) FROM pending_op_payload WHERE op_id = pending_op.id)
                   FROM pending_op WHERE id = ?1",
                [op["op"].as_i64().expect("id")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("row");
        let (verb, edit) = op["edit"]
            .as_object()
            .and_then(|edit| edit.iter().next())
            .expect("an edit");
        assert_eq!(state, "Succeeded");
        assert_eq!(
            resource,
            format!("mail:{}", edit["target"].as_str().expect("target"))
        );
        assert_eq!(change.is_some(), verb == "SetKeywords", "{op}");
        assert_eq!(payloads, 0, "{op}");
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
