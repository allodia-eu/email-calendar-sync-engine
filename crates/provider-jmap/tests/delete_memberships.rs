//! What deleting a message for good does where it is filed in several mailboxes on the server,
//! whatever the store knew when the delete was asked for: against a server that holds state, with a
//! second client changing it, and with the deletes an earlier engine left waiting in a store file.

#[path = "mailboxes_server/mod.rs"]
mod mailboxes_server;

use core::time::Duration;
use std::{collections::BTreeMap, path::Path};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
};
use engine_provider::{MailEdit, Provider, ProviderError};
use engine_store::{ManualClock, StoreRead, WorkerId};
use engine_sync::drain_outbox;
use mailboxes_server::{Server, names, serve};
use provider_jmap::JmapProvider;
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

fn message() -> ProviderKey {
    ProviderKey::new("m1").unwrap()
}

async fn delete(provider: &JmapProvider) -> Result<(), ProviderError> {
    let receipt = provider
        .edit_mail(&account(), &MailEdit::delete(message()))
        .await?;
    assert_eq!(receipt.message_key, message());
    Ok(())
}

/// Where the message is after a delete, and what the delete answered.
async fn deleted_from(server: Server) -> (Result<(), ProviderError>, Vec<String>, Vec<Value>) {
    let (server, provider) = serve(server).await;
    let answer = delete(&provider).await;
    let server = server.lock().unwrap();
    let filed = server.messages.get("m1");
    let filed = filed.map_or_else(Vec::new, |(filed, _)| filed.iter().cloned().collect());
    (answer, filed, server.writes.clone())
}

/// In Trash and in a folder: it leaves Trash, under the state its mailboxes were read at.
#[tokio::test]
async fn a_message_filed_elsewhere_too_only_leaves_trash() {
    let (answer, filed, writes) =
        deleted_from(Server::holding(&[("m1", &["bin", "work", "in"])])).await;
    answer.unwrap();
    assert_eq!(filed, ["in", "work"]);
    let patch = json!({ "m1": { "mailboxIds/bin": null } });
    let write = json!({ "accountId": "c", "ifInState": "1", "update": patch });
    assert_eq!(writes, [write]);
}

#[tokio::test]
async fn a_message_in_trash_alone_is_destroyed() {
    let (answer, filed, writes) = deleted_from(Server::holding(&[("m1", &["bin"])])).await;
    answer.unwrap();
    assert_eq!(filed, [""; 0]);
    let write = json!({ "accountId": "c", "ifInState": "1", "destroy": ["m1"] });
    assert_eq!(writes, [write]);
}

/// A second client files the message in a folder after its mailboxes were read: the server refuses
/// the write, and the next read finds the folder.
#[tokio::test]
async fn a_folder_added_since_the_read_is_kept() {
    let mut server = Server::holding(&[("m1", &["bin"])]);
    server.meanwhile = vec![("m1", &["bin", "work"])];
    let (answer, filed, writes) = deleted_from(server).await;
    answer.unwrap();
    assert_eq!(filed, ["work"]);
    assert_eq!(writes.len(), 2);
}

/// An account that changes under every attempt is asked again later, by the outbox.
#[tokio::test]
async fn a_delete_gives_way_to_an_account_that_keeps_changing() {
    let mut server = Server::holding(&[("m1", &["bin"])]);
    server.meanwhile = vec![("m1", &["bin"]); 100];
    let (answer, filed, writes) = deleted_from(server).await;
    let err = answer.unwrap_err();
    assert_eq!(err.class(), FailureClass::Retryable, "{err}");
    assert!(!err.requires_confirmation(), "nothing was made: {err}");
    assert_eq!(filed, ["bin"]);
    assert!(writes.len() < 10, "{}", writes.len());
}

/// Taken out of Trash by another client since: nobody wants it gone any more.
#[tokio::test]
async fn a_message_that_has_left_trash_is_not_destroyed() {
    for filed in [&["in"][..], &["in", "work"]] {
        let (answer, left, writes) = deleted_from(Server::holding(&[("m1", filed)])).await;
        assert_eq!(answer.unwrap_err().class(), FailureClass::Conflict);
        assert_eq!(left, filed);
        assert_eq!(writes, [Value::Null; 0]);
    }
}

#[tokio::test]
async fn a_message_that_is_gone_already_is_deleted() {
    let (answer, _, writes) = deleted_from(Server::holding(&[])).await;
    answer.unwrap();
    assert_eq!(writes, [Value::Null; 0]);
}

/// Nowhere to leave it from: the account has no Trash, and the message is destroyed.
#[tokio::test]
async fn an_account_without_trash_destroys() {
    let mut server = Server::holding(&[("m1", &["in", "work"])]);
    server.mailboxes = json!([{ "id": "in", "role": "inbox" }, { "id": "work" }]);
    let (answer, filed, _) = deleted_from(server).await;
    answer.unwrap();
    assert_eq!(filed, [""; 0]);
}

/// A move out of a folder keeps what the message is filed in besides; one that names no folder
/// leaves it in the destination alone.
#[tokio::test]
async fn a_move_out_of_a_folder_keeps_the_other_ones() {
    let mailbox = |id: &str| MailboxId::try_from(id).unwrap();
    for (edit, filed) in [
        (
            MailEdit::move_from(message(), mailbox("in"), mailbox("bin")),
            &["bin", "work"][..],
        ),
        (
            MailEdit::move_from(message(), mailbox("work"), mailbox("work")),
            &["in", "work"],
        ),
        (MailEdit::move_to(message(), mailbox("bin")), &["bin"]),
    ] {
        let (server, provider) = serve(Server::holding(&[("m1", &["in", "work"])])).await;
        provider.edit_mail(&account(), &edit).await.unwrap();
        assert_eq!(
            server.lock().unwrap().messages["m1"].0,
            names(filed),
            "{edit:?}"
        );
    }
}

/// The edits an earlier engine left waiting in a store file, drained against the mailboxes the
/// server had then (`store-sqlite/tests/fixtures/README.md`): of the two deletes, the message filed
/// in a folder too leaves Trash alone, and the one in Trash alone is destroyed. The move made while
/// offline runs, and neither of the two edits that later ones replaced does.
#[tokio::test]
async fn deletes_an_earlier_engine_left_waiting_follow_the_servers_mailboxes() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../store-sqlite/tests/fixtures");
    let manifest = std::fs::read_to_string(fixtures.join("queued_edits.json")).unwrap();
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    std::fs::copy(fixtures.join("queued_edits.db"), &path).unwrap();

    let recorded = &manifest["server_state"];
    let set = |ids: &Value| ids.as_object().unwrap().keys().cloned().collect();
    let mut server = Server::holding(&[]);
    server.mailboxes = recorded["mailboxes"].clone();
    let mut ids = BTreeMap::new();
    for (name, message) in recorded["messages"].as_object().unwrap() {
        let id = message["id"].as_str().unwrap().to_owned();
        let held = (set(&message["mailboxIds"]), set(&message["keywords"]));
        server.messages.insert(id.clone(), held);
        ids.insert(name.as_str(), id);
    }
    let named = |name: &str| {
        let list = recorded["mailboxes"].as_array().unwrap();
        let found = list.iter().find(|mailbox| mailbox["name"] == name);
        found.unwrap()["id"].as_str().unwrap()
    };
    let (inbox, archive, projects) = (named("Inbox"), named("Archive"), named("Projects"));

    let (server, provider) = serve(server).await;
    let clock = ManualClock::new("2027-01-01T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open(&path, clock).unwrap();
    let account = AccountId::try_from(manifest["account"].as_str().unwrap()).unwrap();
    let ttl = Duration::from_mins(1);
    let report = drain_outbox(&provider, &store, &account, WorkerId::new("w"), ttl)
        .await
        .unwrap();
    assert_eq!((report.delivered(), report.deferred), (5, 0), "{report:?}");
    assert_eq!(store.list_pending_ops(account).await.unwrap(), []);

    let server = server.lock().unwrap();
    assert_eq!(server.writes.len(), 5);
    let filed = |name: &str| {
        server
            .messages
            .get(&ids[name])
            .map(|(filed, _)| filed.clone())
    };
    assert_eq!(filed("filed_twice"), Some(names(&[projects])));
    assert_eq!(filed("trash_only"), None);
    assert_eq!(filed("moved_twice"), Some(names(&[projects])));
    assert_eq!(filed("moved_then_read"), Some(names(&[archive])));
    assert_eq!(filed("flagged_then_unflagged"), Some(names(&[inbox])));
    let has = |name: &str, keyword: &str| server.messages[&ids[name]].1.contains(keyword);
    assert!(!has("flagged_then_unflagged", "$flagged"));
    assert!(has("unread_then_read", "$seen"));
}
