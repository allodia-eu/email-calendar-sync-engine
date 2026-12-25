//! What an earlier engine stored is continued through the feed: the server is asked from the
//! recorded state, and no scope is added or renamed.

use core::time::Duration;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use engine_core::{
    ids::AccountId,
    mail::Message,
    sync::{MailboxWindows, StampedCursor, SyncScope, SyncState, SyncUpdate},
};
use engine_store::{ApplyBatch, DerivedWrite, LeaseRequest, Store, StoreRead, WorkerId};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use super::sync_support::*;
use crate::provider::bounded_server::{BoundedServer, email};

fn fixture(name: &str) -> PathBuf {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    crates.join("../store-sqlite/tests/fixtures").join(name)
}

/// The `sync_scope` rows of the store file at `path`, as stored: the cursor by its key.
fn stored_rows(path: &std::path::Path) -> BTreeMap<String, Option<String>> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut rows = db
        .prepare("SELECT scope_key, cursor FROM sync_scope")
        .unwrap();
    let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
    rows.unwrap().map(Result::unwrap).collect()
}

/// A message `id`, filed in `mailbox`.
fn message(id: &str, mailbox: &str) -> Value {
    let mut email = email(0);
    email["id"] = json!(id);
    email["mailboxIds"] = json!({ mailbox: true });
    email
}

/// A store file holding every recorded cursor.
async fn recorded(path: &std::path::Path) -> Vec<(SyncScope, SyncState)> {
    let store = SqliteStore::open(path, clock()).unwrap();
    let mut rows = Vec::new();
    let lines = std::fs::read_to_string(fixture("stored_scopes.jsonl")).unwrap();
    for line in lines.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let scope: SyncScope = serde_json::from_str(row["scope_key"].as_str().unwrap()).unwrap();
        let account = AccountId::try_from(row["account"].as_str().unwrap()).unwrap();
        let state = SyncState::new(row["cursor"].as_str().unwrap());
        let lease = LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5));
        let claim = store.claim_sync_scope(account, &scope, lease);
        let lease = claim.await.unwrap().lease;
        let nothing = SyncUpdate::<Message>::delta(Vec::new(), Vec::new());
        let derived = DerivedWrite::empty();
        let batch = ApplyBatch::with_cursor(&nothing, &derived, &[], Some(&state));
        store.apply_sync_update(&lease, batch).await.unwrap();
        store.release_sync_scope(lease).await.unwrap();
        rows.push((scope, state));
    }
    rows
}

/// Bare, windowed, widening, and a widening with its place in the band.
#[tokio::test]
async fn every_recorded_mail_cursor_is_continued_from_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut continued = Vec::new();
    for (scope, state) in recorded(&path).await {
        let SyncScope::JmapType { account, .. } = &scope else {
            continue;
        };
        if scope != email_scope(account) {
            continue;
        }
        let before = stored_rows(&path);
        let stamped = StampedCursor::parse(state);
        let asked = stamped.target().unwrap_or(stamped.covered()).clone();
        let widens = stamped.target().is_some();
        let (state, place) = crate::email_band::split(&stamped.into_cursor());

        let server = Arc::new(BoundedServer::new(500).with_first_state(state.as_str()));
        seed_mailboxes(&server, &["a"]);
        let ids = ["eaaaaab", "eaaaaac", "eaaaaad"];
        server.seed("Email", ids.map(|id| message(id, "a")));
        let recent = |id| {
            let mut email = message(id, "a");
            email["receivedAt"] = json!("2026-12-01T10:00:00Z");
            email
        };
        server.change("Email", |store| store.upsert(recent("eaaaaae")));
        let store = SqliteStore::open(&path, clock()).unwrap();
        let report = pass(Path::Feed, &server, (&store, account), &asked).await;
        assert!(report.is_ok(), "{account:?}: {report:?}");

        let calls = mail_calls(&server, 0);
        assert_eq!(calls[0][0], "Email/changes", "{account:?}");
        assert_eq!(calls[0][1]["sinceState"], state.as_str(), "{account:?}");
        let query = calls.iter().find(|call| call[0] == "Email/query");
        assert_eq!(query.is_some(), widens, "{account:?}");
        let anchor = query.map(|query| query[1]["anchor"].clone());
        assert_eq!(
            anchor == Some(json!("eaaaaac")),
            place.is_some(),
            "{account:?}"
        );

        let held = held(&store, account).await;
        let read = match (widens, place.is_some()) {
            (false, _) => &["eaaaaae"][..],
            (true, true) => &["eaaaaad", "eaaaaae"],
            (true, false) => &["eaaaaab", "eaaaaac", "eaaaaad", "eaaaaae"],
        };
        assert_eq!(held.keys(), read, "{account:?}");
        let ended = cursor(&store, account).await;
        assert_eq!((ended.cursor().as_str(), ended.covered()), ("4", &asked));

        let mut after = stored_rows(&path);
        let key = serde_json::to_string(&scope).unwrap();
        after.insert(key.clone(), before[&key].clone());
        // The account's mailbox list is synced with its mail.
        let list = key.replace("Email", "Mailbox");
        after.remove(&list);
        let before = before.into_iter().filter(|(key, _)| *key != list);
        assert_eq!(after, before.collect(), "{account:?}");
        continued.push(account.as_str().to_owned());
    }
    continued.sort();
    for account in ["jmap", "jmap-band", "jmap-widening", "jmap-window"] {
        assert!(continued.iter().any(|name| name == account), "{account}");
    }
}

/// Over a file a store wrote: its mail and mailbox cursors go on, its waiting edits wait on, and
/// either way of reading leaves the same mail.
#[tokio::test]
async fn a_recorded_store_file_goes_on_from_its_cursors() {
    let mut ends = Vec::new();
    for path in [Path::Feed, Path::Stream] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("store.db");
        std::fs::copy(fixture("queued_edits.db"), &file).unwrap();
        let before = stored_rows(&file);
        let account = AccountId::try_from("jmap").unwrap();
        let store = SqliteStore::open(&file, clock()).unwrap();
        let waiting = store.list_pending_ops(account.clone()).await.unwrap();
        let keys = held(&store, &account).await.objects;
        assert_eq!(keys.len(), 20);

        let server = Arc::new(BoundedServer::new(500).with_first_state("sfa"));
        seed_mailboxes(&server, &["a", "h", "i"]);
        let messages = keys.iter().map(|(key, _)| message(key.as_str(), "a"));
        server.seed("Email", messages);
        server.change("Email", |store| {
            store.destroy(keys[0].0.as_str());
            store.upsert(message("zzz", "h"));
        });
        let window: MailboxWindows = full();
        let report = pass(path, &server, (&store, &account), &window).await;
        assert!(report.is_ok(), "{report:?}");

        let calls = mail_calls(&server, 0);
        assert_eq!(calls[0][1]["sinceState"], "sfa");
        assert!(calls.iter().all(|call| call[0] != "Email/query"));
        let after = stored_rows(&file);
        assert!(after.keys().eq(before.keys()), "{after:?}");
        assert_eq!(
            store.list_pending_ops(account.clone()).await.unwrap(),
            waiting
        );
        let held = held(&store, &account).await;
        assert_eq!(held.keys().len(), 20);
        assert!(held.keys().contains(&"zzz"));
        assert!(!held.keys().contains(&keys[0].0.as_str()));
        ends.push((held, cursor(&store, &account).await));
    }
    assert_eq!(ends[0], ends[1]);
}
