//! Offline tests for the folder listing: the walk of the tree, its paging, and the well-known
//! aliases that give folders their roles.

use engine_core::mail::MailboxRole;

use super::*;
use crate::test_support::{
    FakeRoute, answered_folder_routes, fake_client_fallible, folder_routes, json, replay_server,
};

fn folder(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

#[tokio::test]
async fn folders_resolve_roles_by_id_and_null_root_parents() {
    let mailboxes = folders(&fake_client_fallible(folder_routes()))
        .await
        .unwrap();
    let parent = |name: &str| {
        mailboxes
            .iter()
            .find(|m| m.name == name)
            .unwrap()
            .parent
            .clone()
    };
    // Every folder the mailbox root holds is top-level: its `parentFolderId` is the
    // `msgfolderroot`, which normalizes to no parent at all.
    assert_eq!(parent("Postvak IN"), None);
    assert_eq!(parent("Archiveren"), None);
    let role = |name: &str| {
        mailboxes
            .iter()
            .find(|m| m.name == name)
            .unwrap()
            .role
            .clone()
    };
    assert_eq!(role("Postvak IN"), Some(MailboxRole::Inbox));
    assert_eq!(role("Verzonden items"), Some(MailboxRole::Sent));
    assert_eq!(role("Postvak UIT"), None);
}

#[tokio::test]
async fn folders_walk_the_whole_tree_not_only_the_root() {
    // `/mailFolders` answers with one level. A folder nested under another is reachable
    // only through its parent's `childFolders`, and until the walk existed a Microsoft
    // account showed neither the folder nor one message in it.
    let mailboxes = folders(&fake_client_fallible(folder_routes()))
        .await
        .unwrap();
    let find = |name: &str| mailboxes.iter().find(|m| m.name == name).unwrap();
    // Eight top-level folders, plus the two the walk reached.
    assert_eq!(mailboxes.len(), 10);
    assert_eq!(
        find("Fixture parent").parent,
        Some(folder("folder-archive"))
    );
    // Two levels down, so the walk recurses rather than fetching one level of children.
    assert_eq!(find("Fixture child").parent, Some(folder("folder-extra-2")));
}

#[tokio::test]
async fn folders_drain_every_page_of_a_child_level() {
    // A child level pages like any other collection, and a page dropped here loses the
    // folders on it exactly as dropping the root's second page would.
    let page1 = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-child-a",
            "displayName": "Child A",
            "parentFolderId": "folder-archive"
        }],
        "@odata.nextLink":
            "https://graph.microsoft.com/v1.0/me/mailFolders/folder-archive/childFolders?$skiptoken=P2"
    });
    let page2 = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-child-b",
            "displayName": "Child B",
            "parentFolderId": "folder-archive"
        }]
    });
    let mut routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| !key.contains("/folder-archive/childFolders"))
        .collect();
    routes.push(("childFolders?$skiptoken=P2", Ok(page2)));
    routes.push(("/mailFolders/folder-archive/childFolders", Ok(page1)));
    let mailboxes = folders(&fake_client_fallible(routes)).await.unwrap();
    assert!(mailboxes.iter().any(|m| m.name == "Child A"));
    assert!(mailboxes.iter().any(|m| m.name == "Child B"));
}

#[tokio::test]
async fn folders_leave_a_childless_folder_unasked() {
    // `childFolderCount: 0` is the whole answer, so a mailbox of leaf folders costs one
    // request. Nothing routes a `childFolders` call here, and the fake fails an unrouted
    // URL, so a walk that asked anyway could not pass.
    let list = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-a",
            "displayName": "A",
            "parentFolderId": "folder-root"
        }]
    });
    let mut routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| !key.contains("childFolders") && *key != "/mailFolders?$top")
        .collect();
    routes.push(("mailFolders?$top", Ok(list)));
    assert_eq!(
        folders(&fake_client_fallible(routes)).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn folders_descend_when_a_payload_names_no_child_count() {
    // Only a stated `0` stops the walk. A payload that says nothing is asked, because the
    // cost of one needless request is a request, and the cost of guessing "none" is a
    // subtree of folders and all their mail missing with nothing reporting it.
    let list = serde_json::json!({
        "value": [{ "id": "folder-a", "displayName": "A", "parentFolderId": "folder-root" }]
    });
    let children = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-a-child",
            "displayName": "A child",
            "parentFolderId": "folder-a"
        }]
    });
    let mut routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| !key.contains("childFolders") && *key != "/mailFolders?$top")
        .collect();
    routes.push(("/mailFolders/folder-a/childFolders", Ok(children)));
    routes.push(("mailFolders?$top", Ok(list)));
    let mailboxes = folders(&fake_client_fallible(routes)).await.unwrap();
    assert!(mailboxes.iter().any(|m| m.name == "A child"));
}

#[tokio::test]
async fn folders_survive_a_child_count_that_names_only_hidden_folders() {
    // `childFolderCount` counts hidden children, which `childFolders` does not return,
    // so a folder can promise children and answer with an empty page (Conversation
    // History does exactly that). The pass carries on rather than failing.
    let mailboxes = folders(&fake_client_fallible(folder_routes()))
        .await
        .unwrap();
    assert!(mailboxes.iter().any(|m| m.name == "Gesprekgeschiedenis"));
}

#[tokio::test]
async fn folders_drain_every_page_of_the_list() {
    // A folder list paginated across two pages (`@odata.nextLink`) is fully
    // drained, not truncated at the first page.
    let page1 = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-a",
            "displayName": "A",
            "parentFolderId": "folder-root"
        }],
        "@odata.nextLink": "https://graph.microsoft.com/v1.0/me/mailFolders?$skiptoken=PAGE2"
    });
    let page2 = serde_json::json!({
        "value": [{
            "childFolderCount": 0,
            "id": "folder-b",
            "displayName": "B",
            "parentFolderId": "folder-root"
        }]
    });
    let mut routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| *key != "/mailFolders?$top")
        .collect();
    routes.push(("mailFolders?$top", Ok(page1)));
    routes.push(("skiptoken=PAGE2", Ok(page2)));
    let mailboxes = folders(&fake_client_fallible(routes)).await.unwrap();
    assert_eq!(mailboxes.len(), 2);
}

#[tokio::test]
async fn folders_skip_an_unprovisioned_well_known_alias() {
    // The `archive` alias is unrouted → the replay server 404s it → its role is
    // skipped, and the rest of the folder list still syncs. The Sync Issues aliases are
    // unrouted too, so they reach the real transport as a 404 as well.
    let routes: Vec<(&str, Value)> = answered_folder_routes()
        .into_iter()
        .filter(|(key, _)| *key != "/mailFolders/archive")
        .collect();
    let client = GraphClient::with_base(
        "t",
        replay_server(routes),
        crate::test_support::tls(),
        &crate::test_support::retry(),
        &crate::test_support::user_agent(),
    )
    .unwrap();
    let mailboxes = folders(&client).await.unwrap();
    // The Archive folder is present but roleless (its alias 404'd); a
    // provisioned alias still resolved.
    let archive = mailboxes.iter().find(|m| m.name == "Archiveren").unwrap();
    assert!(archive.role.is_none());
    assert!(mailboxes.iter().any(|m| m.role == Some(MailboxRole::Inbox)));
}

#[tokio::test]
async fn folders_address_a_shared_mailbox() {
    use crate::principal::MailboxPrincipal;
    // The first request (msgfolderroot) is routed ONLY under the
    // /users/{address} prefix, so the whole folder sync succeeds only if the
    // principal roots the URLs there, which proves that a shared mailbox is reachable.
    let mut routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| *key != "/mailFolders/msgfolderroot")
        .collect();
    routes.push((
        "/users/info@example.org/mailFolders/msgfolderroot",
        Ok(json(include_str!(
            "../tests/fixtures/wellknown/msgfolderroot.json"
        ))),
    ));
    let client = fake_client_fallible(routes)
        .with_principal(MailboxPrincipal::user("info@example.org").unwrap());
    assert!(folders(&client).await.is_ok());
}

#[tokio::test]
async fn folders_propagate_a_non_404_alias_failure() {
    // A non-404 failure on an alias (here the fake's protocol error for an
    // unrouted alias) is propagated, not silently skipped like a 404.
    let routes: Vec<(&str, FakeRoute)> = folder_routes()
        .into_iter()
        .filter(|(key, _)| *key != "/mailFolders/inbox")
        .collect();
    assert!(folders(&fake_client_fallible(routes)).await.is_err());
}
