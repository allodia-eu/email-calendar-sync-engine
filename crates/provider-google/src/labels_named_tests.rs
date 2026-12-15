//! A label that stands for a registered keyword is not one of the account's labels: it is left
//! out of the list, and no change creates, renames or touches it.

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    mail::{Keyword, LabelId},
};
use engine_provider::{KeywordName, LabelChange, MailLabels};
use serde_json::json;

use crate::{
    GmailProvider,
    test_support::{Request, recording_client},
};

fn account() -> AccountId {
    AccountId::try_from("a").unwrap()
}

fn label(id: &str) -> LabelId {
    LabelId::Mailbox(MailboxId::try_from(id).unwrap())
}

fn list() -> serde_json::Value {
    json!({ "labels": [
        { "id": "Label_1", "name": "Work", "type": "user" },
        { "id": "Label_2", "name": "project x", "type": "user" },
        { "id": "Label_3", "name": "Projekt X", "type": "user" },
        { "id": "Label_4", "name": "Clients", "type": "user" },
        { "id": "Label_5", "name": "Clients/Project X", "type": "user" },
    ]})
}

fn provider() -> (
    GmailProvider,
    std::sync::Arc<std::sync::Mutex<Vec<Request>>>,
) {
    let (client, log) = recording_client(vec![
        ("GET /users/me/labels", Ok(list())),
        ("PATCH /users/me/labels/Label_1", Ok(json!({}))),
        ("PATCH /users/me/labels/Label_4", Ok(json!({}))),
    ]);
    let named = KeywordName::new(Keyword::new("project-x").unwrap(), "Project X")
        .unwrap()
        .also_known_as("Projekt X")
        .also_known_as("Clients/Project X");
    (
        GmailProvider::new(client).with_keyword_names(vec![named]),
        log,
    )
}

fn writes(log: &std::sync::Mutex<Vec<Request>>) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .count()
}

#[tokio::test]
async fn a_label_under_any_name_of_a_keyword_is_left_out_of_the_list() {
    let (provider, _) = provider();
    let labels = provider.list_labels(&account()).await.unwrap();
    let names: Vec<_> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Work", "Clients"]);
}

#[tokio::test]
async fn no_change_creates_renames_recolours_or_deletes_a_keywords_label() {
    let (provider, log) = provider();
    for change in [
        LabelChange::Create {
            name: "PROJECT X".into(),
            colour: None,
        },
        LabelChange::Rename {
            target: label("Label_1"),
            name: "Projekt X".into(),
        },
        LabelChange::Rename {
            target: label("Label_2"),
            name: "Other".into(),
        },
        LabelChange::Recolour {
            target: label("Label_3"),
            colour: None,
        },
        LabelChange::Delete {
            target: label("Label_2"),
        },
        LabelChange::Rename {
            target: label("Label_4"),
            name: "Customers".into(),
        },
        LabelChange::Delete {
            target: label("Label_4"),
        },
    ] {
        let err = provider
            .change_label(&account(), &change)
            .await
            .unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState, "{change:?}");
    }
    assert_eq!(writes(&log), 0);
}

#[tokio::test]
async fn a_parent_of_a_keywords_label_is_recoloured_and_one_read_serves_each_change() {
    let (provider, log) = provider();
    let change = LabelChange::Recolour {
        target: label("Label_4"),
        colour: None,
    };
    provider.change_label(&account(), &change).await.unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|r| r.method == "GET").count(), 1);
    assert_eq!(log.iter().filter(|r| r.method != "GET").count(), 1);
}

#[tokio::test]
async fn a_label_of_the_person_is_still_changed() {
    let (provider, log) = provider();
    let change = LabelChange::Recolour {
        target: label("Label_1"),
        colour: None,
    };
    provider.change_label(&account(), &change).await.unwrap();
    assert_eq!(writes(&log), 1);
}
