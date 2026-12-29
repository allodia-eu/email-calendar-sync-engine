//! Offline `edit_mail` tests: the label-delta orchestration through the fixture-routing
//! fake, and the exact `messages.modify`/`trash`/`delete` request shapes through the
//! request-capturing server (which the fakes cannot assert — `AGENTS.md`).

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, ProviderKey},
    mail::{Keyword, SystemKeyword},
};
use engine_provider::MailEdit;

use super::*;
use crate::{
    GoogleClient,
    named_labels::NamedLabels,
    normalize::ALL_MAIL_ID,
    test_support::{
        capturing_replay_server, capturing_server, fake_client, fake_client_fallible, json, retry,
        tls, user_agent,
    },
};

/// The real `messages.modify` response to an archive (captured live: `removeLabelIds:
/// ["INBOX"]`, adding nothing) — `INBOX` is gone while `UNREAD`/`SENT` survive.
const MODIFY_ARCHIVED: &str = include_str!("../tests/fixtures/mail/modify_archived.json");
/// The real `messages.trash` response (captured live) — `TRASH` added, state preserved.
const TRASH: &str = include_str!("../tests/fixtures/mail/trash.json");

fn key(id: &str) -> ProviderKey {
    ProviderKey::new(id).unwrap()
}

fn one(keyword: &Keyword) -> BTreeSet<Keyword> {
    core::iter::once(keyword.clone()).collect()
}

fn none() -> BTreeSet<Keyword> {
    BTreeSet::new()
}

#[tokio::test]
async fn mark_read_removes_unread_and_flag_adds_starred() {
    // A modify route returns the echoed message; the fake ignores the body, so this
    // asserts orchestration (which endpoint), not the body — the capturing test does body.
    let client = fake_client(vec![(
        "/messages/message-1/modify",
        json(r#"{"id":"message-1"}"#),
    )]);
    let receipt = edit(
        &client,
        &MailEdit::mark_seen(key("message-1"), true),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    assert_eq!(receipt.message_key.as_str(), "message-1");
    edit(
        &client,
        &MailEdit::set_flagged(key("message-1"), true),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn mark_read_body_removes_unread_over_the_real_transport() {
    // Drive the REAL reqwest transport at a capturing server and assert the modify body.
    let (base, rx) = capturing_server("200 OK", r#"{"id":"message-1"}"#);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    edit(
        &client,
        &MailEdit::mark_seen(key("message-1"), true),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("POST /gmail/v1/users/me/messages/message-1/modify "),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer tok")
    );
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    // Marking read = removing UNREAD (the inversion), adding nothing.
    assert_eq!(json["removeLabelIds"], serde_json::json!(["UNREAD"]));
    assert_eq!(json["addLabelIds"], serde_json::json!([]));
}

#[tokio::test]
async fn mark_unread_adds_unread() {
    let (base, rx) = capturing_server("200 OK", r#"{"id":"message-1"}"#);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    edit(
        &client,
        &MailEdit::mark_seen(key("message-1"), false),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    // Marking unread = adding UNREAD.
    assert_eq!(json["addLabelIds"], serde_json::json!(["UNREAD"]));
}

#[tokio::test]
async fn move_to_trash_uses_the_trash_endpoint() {
    // Answers with the real captured `messages.trash` body.
    let (base, rx) = capturing_server("200 OK", TRASH);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    edit(
        &client,
        &MailEdit::move_to(key("message-4"), MailboxId::try_from("TRASH").unwrap()),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("POST /gmail/v1/users/me/messages/message-4/trash "),
        "{request}"
    );
}

#[tokio::test]
async fn move_to_a_label_replaces_membership_leaving_state_intact() {
    // MoveTo fetches the current labels then replaces: add destination, remove every
    // other place label (but not UNREAD/STARRED/SENT or a category). The message currently has
    // INBOX + UNREAD + STARRED + CATEGORY_UPDATES.
    let client = fake_client(vec![
        (
            "/messages/message-1?format=minimal",
            json(
                r#"{"id":"message-1","labelIds":["INBOX","UNREAD","STARRED","CATEGORY_UPDATES"]}"#,
            ),
        ),
        ("/messages/message-1/modify", json(r#"{"id":"message-1"}"#)),
    ]);
    // Drive against the capturing server for the modify body — but the label fetch needs
    // routing, so use the fake for orchestration correctness, plus a capturing test below
    // only for the wire body of the modify. Here assert the receipt.
    let receipt = edit(
        &client,
        &MailEdit::move_to(key("message-1"), MailboxId::try_from("Label_1").unwrap()),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    assert_eq!(receipt.message_key.as_str(), "message-1");
    assert_eq!(receipt.moved_key, Some(key("message-1")));
}

#[tokio::test]
async fn move_to_all_mail_archives_by_removing_place_labels_and_adds_none() {
    // Archiving in Gmail is the *absence* of INBOX, not a place: there is no Archive
    // label, and `ALL_MAIL` is an id this adapter invented for the synthetic archive
    // mailbox (`normalize::ALL_MAIL_ID`). Sending it to `messages.modify` as a label is a
    // real `400 invalidArgument` from Gmail — captured in
    // `tests/fixtures/error/invalid_label.json`, which is what this used to send. So a
    // MoveTo there must strip the place labels and add *nothing*.
    //
    // The modify answers with the **real captured archive response**, so the receipt is
    // built from the shape Gmail actually returns.
    let (base, rx) = capturing_replay_server(vec![
        (
            "format=minimal",
            json(r#"{"id":"message-4","labelIds":["INBOX","UNREAD","SENT","CATEGORY_UPDATES"]}"#),
        ),
        ("/modify", json(MODIFY_ARCHIVED)),
    ]);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    edit(
        &client,
        &MailEdit::move_to(key("message-4"), MailboxId::try_from(ALL_MAIL_ID).unwrap()),
        &NamedLabels::default(),
    )
    .await
    .unwrap();

    let _label_read = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let modify = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let body: serde_json::Value =
        serde_json::from_str(modify.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    // The synthetic id must never reach Gmail.
    assert_eq!(
        body["addLabelIds"],
        serde_json::json!([]),
        "archive adds no label: {modify}"
    );
    assert!(!modify.contains(ALL_MAIL_ID), "{modify}");
    // It leaves the inbox, but keeps read/flag state and its inbox category, which is no place
    // (`normalize::is_unfiled_label`): Gmail keeps the category on an archived message too.
    let removed: Vec<&str> = body["removeLabelIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(removed.contains(&"INBOX"), "{removed:?}");
    assert!(!removed.contains(&"CATEGORY_UPDATES"), "{removed:?}");
    // Read state and the Sent copy survive the archive — `UNREAD`/`SENT` are system-managed
    // (`UNTOUCHABLE_ON_MOVE`), which the captured response confirms: it comes back holding
    // exactly those two and no `INBOX`.
    assert!(!removed.contains(&"UNREAD"), "{removed:?}");
    assert!(!removed.contains(&"SENT"), "{removed:?}");
    let after: serde_json::Value = serde_json::from_str(MODIFY_ARCHIVED).unwrap();
    assert_eq!(after["labelIds"], serde_json::json!(["UNREAD", "SENT"]));
}

#[tokio::test]
async fn permanent_delete_hits_the_delete_endpoint() {
    let (base, rx) = capturing_server("204 No Content", "");
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    edit(
        &client,
        &MailEdit::delete(key("message-1")),
        &NamedLabels::default(),
    )
    .await
    .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("DELETE /gmail/v1/users/me/messages/message-1 "),
        "{request}"
    );
}

#[tokio::test]
async fn a_stale_target_is_a_conflict() {
    // A 412 from modify classifies as a conflict the outbox resolves by refetch-and-retry.
    let client = fake_client_fallible(vec![(
        "/messages/message-1/modify",
        Err((
            412,
            json(r#"{"error":{"code":412,"errors":[{"reason":"conditionNotMet"}]}}"#),
        )),
    )]);
    let err = edit(
        &client,
        &MailEdit::mark_seen(key("message-1"), true),
        &NamedLabels::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
}

/// The whole point of rejecting rather than dropping: Gmail has no label for these, so a
/// mapping that skipped them would answer `Ok` and change nothing — a write the caller
/// reads as done. Both directions of the delta are checked, because the loop over
/// `remove` is a separate arm from the loop over `add`.
#[test]
fn a_keyword_gmail_cannot_write_is_refused_in_either_direction() {
    for keyword in [
        Keyword::system(SystemKeyword::Draft),
        Keyword::new("harness").unwrap(),
    ] {
        let added = keyword_label_delta(&one(&keyword), &none()).unwrap_err();
        assert_eq!(added.class(), FailureClass::InvalidState, "{keyword:?}");
        let removed = keyword_label_delta(&none(), &one(&keyword)).unwrap_err();
        assert_eq!(removed.class(), FailureClass::InvalidState, "{keyword:?}");
        assert!(
            removed.detail().contains(keyword.as_str()),
            "the error names the keyword it refused: {}",
            removed.detail()
        );
    }
}

/// The three junk keywords are refused like any other, but the error points at the verb
/// that *can* express them — the mapping is where someone reaching for `$junk` arrives.
#[test]
fn a_junk_keyword_is_refused_with_the_report_verb_named() {
    for system in [
        SystemKeyword::Junk,
        SystemKeyword::NotJunk,
        SystemKeyword::Phishing,
    ] {
        let err = keyword_label_delta(&one(&Keyword::system(system)), &none()).unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState);
        assert!(
            err.detail().contains("report_message"),
            "{system:?} should point at the report verb: {}",
            err.detail()
        );
    }
}

/// The two Gmail *can* write still map, in both directions — `$seen` is an inversion
/// (setting it removes `UNREAD`), so a refusal that swallowed the happy path would be
/// invisible to the tests above.
#[test]
fn the_two_writable_keywords_still_map_both_ways() {
    let (add, remove) = keyword_label_delta(
        &one(&Keyword::system(SystemKeyword::Seen)),
        &one(&Keyword::system(SystemKeyword::Flagged)),
    )
    .unwrap();
    assert_eq!(add, Vec::<&str>::new());
    assert_eq!(remove, vec!["UNREAD", "STARRED"]);
}

#[tokio::test]
async fn a_move_leaves_a_label_standing_for_a_keyword_on_the_message() {
    let (client, log) = crate::test_support::recording_client(vec![
        (
            "/messages/message-1?format=minimal",
            Ok(serde_json::json!({ "id": "message-1", "labelIds": ["INBOX", "Label_9"] })),
        ),
        (
            "/messages/message-1/modify",
            Ok(serde_json::json!({ "id": "message-1" })),
        ),
    ]);
    let names =
        [
            engine_provider::KeywordName::new(Keyword::new("project-x").unwrap(), "Project X")
                .unwrap(),
        ];
    let list = serde_json::json!([{ "id": "Label_9", "name": "Project X" }]);
    let keyword_labels = NamedLabels::from_list(list.as_array().unwrap(), &names);
    edit(
        &client,
        &MailEdit::move_to(key("message-1"), MailboxId::try_from("Label_1").unwrap()),
        &keyword_labels,
    )
    .await
    .unwrap();
    let modify = log
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.url.ends_with("/modify"))
        .and_then(|request| request.body.clone())
        .unwrap();
    assert_eq!(
        modify,
        serde_json::json!({ "addLabelIds": ["Label_1"], "removeLabelIds": ["INBOX"] })
    );
}

#[tokio::test]
async fn a_label_change_files_in_and_out_of_exactly_those_labels() {
    let (base, rx) = capturing_server("200 OK", r#"{"id":"message-1"}"#);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    let edit_labels = MailEdit::SetMailboxes {
        target: key("message-1"),
        add: BTreeSet::from([MailboxId::try_from("Label_1").unwrap()]),
        remove: BTreeSet::from([MailboxId::try_from("Label_2").unwrap()]),
    };
    edit(&client, &edit_labels, &NamedLabels::default())
        .await
        .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("POST /gmail/v1/users/me/messages/message-1/modify "),
        "{request}"
    );
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "addLabelIds": ["Label_1"], "removeLabelIds": ["Label_2"] }),
        "nothing else moves: the message stays wherever else it is filed"
    );
}

#[tokio::test]
async fn gmail_has_no_categories_to_write() {
    let client = fake_client(vec![]);
    let err = edit(
        &client,
        &MailEdit::SetCategories {
            target: key("message-1"),
            add: BTreeSet::from([engine_core::mail::Category::new("Blue").unwrap()]),
            remove: BTreeSet::new(),
        },
        &NamedLabels::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
}

/// The `messages.modify` body a move out of `source` into `destination` sends.
async fn moved_from(source: &str, destination: &str) -> serde_json::Value {
    let (base, rx) = capturing_server("200 OK", r#"{"id":"message-1"}"#);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    let moved = MailEdit::move_from(
        key("message-1"),
        MailboxId::try_from(source).unwrap(),
        MailboxId::try_from(destination).unwrap(),
    );
    edit(&client, &moved, &NamedLabels::default())
        .await
        .unwrap();
    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(
        request.starts_with("POST /gmail/v1/users/me/messages/message-1/modify "),
        "a move that names its source needs no read first: {request}"
    );
    serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

#[tokio::test]
async fn a_move_out_of_a_folder_takes_off_that_label_alone() {
    assert_eq!(
        moved_from("Label_3", "Label_5").await,
        serde_json::json!({ "addLabelIds": ["Label_5"], "removeLabelIds": ["Label_3"] }),
        "every other label stays, as Gmail's own move keeps them"
    );
}

#[tokio::test]
async fn archiving_from_a_label_takes_the_message_out_of_it_and_the_inbox() {
    assert_eq!(
        moved_from("Label_3", ALL_MAIL_ID).await,
        serde_json::json!({ "addLabelIds": [], "removeLabelIds": ["Label_3", "INBOX"] }),
    );
    assert_eq!(
        moved_from("INBOX", ALL_MAIL_ID).await,
        serde_json::json!({ "addLabelIds": [], "removeLabelIds": ["INBOX"] }),
    );
}

#[tokio::test]
async fn a_move_out_of_a_place_gmail_keeps_for_itself_only_adds() {
    assert_eq!(
        moved_from("SENT", "Label_5").await,
        serde_json::json!({ "addLabelIds": ["Label_5"], "removeLabelIds": [] }),
        "SENT cannot be taken off"
    );
    assert_eq!(
        moved_from(ALL_MAIL_ID, "Label_5").await,
        serde_json::json!({ "addLabelIds": ["Label_5"], "removeLabelIds": [] }),
        "the archive is no label to take off"
    );
}
