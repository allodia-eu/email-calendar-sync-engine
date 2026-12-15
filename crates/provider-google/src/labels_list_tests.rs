//! Offline tests of the label list: the requests each change sends, in order, with their bodies.
//! The list below follows the documented `users.labels.list` shape; the colour pairs are those
//! Gmail returns for a label that has one.

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    mail::{LabelColour, LabelColours, LabelId, Rgb},
};
use engine_provider::{LabelChange, MailLabels};
use serde_json::json;

use crate::{
    GmailProvider,
    test_support::{FakeRoute, Request, recording_client},
};

fn account() -> AccountId {
    AccountId::try_from("a").unwrap()
}

fn red() -> LabelColour {
    LabelColour::new("#cc3a21".parse().unwrap()).with_text("#ffffff".parse().unwrap())
}

fn label(id: &str) -> LabelId {
    LabelId::Mailbox(MailboxId::try_from(id).unwrap())
}

fn list() -> serde_json::Value {
    json!({ "labels": [
        { "id": "INBOX", "name": "INBOX", "type": "system" },
        { "id": "Label_1", "name": "Work", "type": "user",
          "color": { "backgroundColor": "#cc3a21", "textColor": "#ffffff" } },
        { "id": "Label_2", "name": "Work/Clients", "type": "user" },
        { "id": "Label_3", "name": "Home", "type": "user" },
    ]})
}

fn provider(
    routes: Vec<(&str, FakeRoute)>,
) -> (
    GmailProvider,
    std::sync::Arc<std::sync::Mutex<Vec<Request>>>,
) {
    let (client, log) = recording_client(routes);
    (GmailProvider::new(client), log)
}

fn writes(log: &std::sync::Mutex<Vec<Request>>) -> Vec<Request> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .cloned()
        .collect()
}

#[test]
fn the_support_is_listed_nested_and_renamed_in_place() {
    let (provider, _) = provider(vec![]);
    let support = provider.label_support(&account());
    assert!(support.listed);
    assert_eq!(support.nesting, Some('/'));
    assert_eq!(support.max_name_len, Some(225));
    let LabelColours::Palette(palette) = support.colours else {
        panic!("a palette");
    };
    assert!(palette.contains(&red()));
    assert!(palette.iter().all(|c| c.text.is_some()));
}

#[tokio::test]
async fn the_list_holds_user_labels_with_their_colour() {
    let (provider, _) = provider(vec![("GET /users/me/labels", Ok(list()))]);

    let labels = provider.list_labels(&account()).await.unwrap();

    let names: Vec<_> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Work", "Work/Clients", "Home"]);
    assert_eq!(labels[0].id, label("Label_1"));
    assert_eq!(labels[0].colour, Some(red()));
    assert_eq!(labels[1].colour, None);
}

#[tokio::test]
async fn a_create_sends_the_whole_name_and_the_colour() {
    let (provider, log) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        (
            "POST /users/me/labels",
            Ok(json!({ "id": "Label_9", "name": "Work/New", "type": "user" })),
        ),
    ]);
    let change = LabelChange::Create {
        name: "Work/New".into(),
        colour: Some(red()),
    };

    let receipt = provider.change_label(&account(), &change).await.unwrap();

    assert_eq!(receipt.label, Some(label("Label_9")));
    let sent = writes(&log);
    assert_eq!(sent.len(), 1);
    let body = sent[0].body.as_ref().unwrap();
    assert_eq!(body["name"], "Work/New");
    assert_eq!(
        body["color"],
        json!({ "backgroundColor": "#cc3a21", "textColor": "#ffffff" })
    );
}

#[tokio::test]
async fn a_create_meets_the_label_an_earlier_attempt_made() {
    let (provider, log) = provider(vec![("GET /users/me/labels", Ok(list()))]);
    let change = LabelChange::Create {
        name: "Work".into(),
        colour: Some(red()),
    };

    let receipt = provider.change_label(&account(), &change).await.unwrap();

    assert_eq!(receipt.label, Some(label("Label_1")));
    assert_eq!(writes(&log).len(), 0);
}

#[tokio::test]
async fn a_create_of_a_name_another_label_has_in_another_colour_conflicts() {
    let (provider, log) = provider(vec![("GET /users/me/labels", Ok(list()))]);
    let change = LabelChange::Create {
        name: "Work".into(),
        colour: None,
    };

    let err = provider
        .change_label(&account(), &change)
        .await
        .unwrap_err();

    assert_eq!(err.class(), FailureClass::Conflict);
    assert_eq!(writes(&log).len(), 0);
}

#[tokio::test]
async fn a_rename_patches_the_label_and_every_label_beneath_it() {
    let (provider, log) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        ("PATCH /users/me/labels", Ok(json!({}))),
    ]);
    let change = LabelChange::Rename {
        target: label("Label_1"),
        name: "Job".into(),
    };

    let receipt = provider.change_label(&account(), &change).await.unwrap();

    assert_eq!(receipt.label, Some(label("Label_1")));
    let sent: Vec<_> = writes(&log)
        .into_iter()
        .map(|r| {
            (
                r.url.rsplit('/').next().unwrap().to_owned(),
                r.body.unwrap()["name"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("Label_2".to_owned(), json!("Job/Clients")),
            ("Label_1".to_owned(), json!("Job"))
        ]
    );
}

#[tokio::test]
async fn a_recolour_patches_the_colour_and_none_clears_it() {
    let (provider, log) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        ("PATCH /users/me/labels/Label_3", Ok(json!({}))),
    ]);
    let green = LabelColour::new("#149e60".parse().unwrap()).with_text(Rgb::new(255, 255, 255));
    for colour in [Some(green), None] {
        let change = LabelChange::Recolour {
            target: label("Label_3"),
            colour,
        };
        provider.change_label(&account(), &change).await.unwrap();
    }

    let sent = writes(&log);
    assert_eq!(
        sent[0].body,
        Some(json!({ "color": { "backgroundColor": "#149e60", "textColor": "#ffffff" } }))
    );
    assert_eq!(sent[1].body, Some(json!({ "color": null })));
}

#[tokio::test]
async fn a_delete_removes_the_label_alone_and_its_sublabels_stay() {
    let (provider, log) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        ("DELETE /users/me/labels/", Ok(serde_json::Value::Null)),
    ]);

    let receipt = provider
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Label_1"),
            },
        )
        .await
        .unwrap();

    assert_eq!(receipt.label, None);
    let sent = writes(&log);
    let urls: Vec<_> = sent
        .iter()
        .map(|r| (r.method, r.url.rsplit('/').next().unwrap()))
        .collect();
    assert_eq!(urls, [("DELETE", "Label_1")]);
}

#[tokio::test]
async fn a_delete_of_a_label_already_gone_is_done() {
    let (provider, log) = provider(vec![("GET /users/me/labels", Ok(list()))]);

    provider
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Label_77"),
            },
        )
        .await
        .unwrap();

    assert_eq!(writes(&log).len(), 0);
}

#[tokio::test]
async fn a_change_the_account_cannot_hold_is_refused_before_anything_is_sent() {
    let (provider, log) = provider(vec![("GET /users/me/labels", Ok(list()))]);
    let off_palette = LabelColour::new("#123456".parse().unwrap()).with_text(Rgb::new(0, 0, 0));
    let keyword = LabelId::Keyword(engine_core::mail::Keyword::new("tag").unwrap());
    for change in [
        LabelChange::Create {
            name: "X".into(),
            colour: Some(off_palette),
        },
        LabelChange::Recolour {
            target: label("Label_1"),
            colour: Some(off_palette),
        },
        LabelChange::Delete { target: keyword },
    ] {
        let err = provider
            .change_label(&account(), &change)
            .await
            .unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState);
    }
    assert_eq!(log.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn a_create_of_a_name_a_system_label_has_conflicts_in_any_case() {
    let (provider, log) = provider(vec![("GET /users/me/labels", Ok(list()))]);
    for name in ["INBOX", "inbox"] {
        let change = LabelChange::Create {
            name: name.into(),
            colour: None,
        };
        let err = provider
            .change_label(&account(), &change)
            .await
            .unwrap_err();
        assert_eq!(err.class(), FailureClass::Conflict, "{name}");
    }
    assert_eq!(writes(&log).len(), 0);
}

#[tokio::test]
async fn a_create_that_differs_only_in_case_conflicts() {
    let (provider, _) = provider(vec![("GET /users/me/labels", Ok(list()))]);
    let change = LabelChange::Create {
        name: "work".into(),
        colour: Some(red()),
    };
    let err = provider
        .change_label(&account(), &change)
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
}

#[tokio::test]
async fn a_409_from_gmail_on_a_create_is_a_conflict() {
    let (provider, _) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        (
            "POST /users/me/labels",
            Err((
                409,
                json!({ "error": { "code": 409, "message": "Label name exists or conflicts", "status": "ALREADY_EXISTS" } }),
            )),
        ),
    ]);
    let change = LabelChange::Create {
        name: "New".into(),
        colour: None,
    };
    let err = provider
        .change_label(&account(), &change)
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
}

#[tokio::test]
async fn the_text_colour_given_is_sent_when_gmail_allows_it_and_its_own_otherwise() {
    let (provider, log) = provider(vec![
        ("GET /users/me/labels", Ok(list())),
        ("PATCH /users/me/labels/Label_3", Ok(json!({}))),
    ]);
    let background = Rgb::new(0xcc, 0x3a, 0x21);
    let dark_text = LabelColour::new(background).with_text(Rgb::new(0, 0, 0));
    let odd_text = LabelColour::new(background).with_text(Rgb::new(1, 2, 3));
    let no_text = LabelColour::new(background);
    for colour in [dark_text, odd_text, no_text] {
        let change = LabelChange::Recolour {
            target: label("Label_3"),
            colour: Some(colour),
        };
        provider.change_label(&account(), &change).await.unwrap();
    }
    let texts: Vec<_> = writes(&log)
        .iter()
        .map(|r| r.body.as_ref().unwrap()["color"]["textColor"].clone())
        .collect();
    assert_eq!(
        texts,
        [json!("#000000"), json!("#ffffff"), json!("#ffffff")]
    );
}

#[tokio::test]
async fn a_captured_list_reads_as_user_labels_with_their_colour_pair() {
    let captured: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/mail/labels_coloured.json")).unwrap();
    let (provider, _) = provider(vec![("GET /users/me/labels", Ok(captured))]);
    let labels = provider.list_labels(&account()).await.unwrap();
    let coloured = labels
        .iter()
        .find(|label| label.name == "zz-engine-test-fixture")
        .expect("the test label is listed");
    assert_eq!(
        coloured.colour,
        Some(LabelColour::new("#16a765".parse().unwrap()).with_text("#ffffff".parse().unwrap()))
    );
    assert!(
        labels.iter().all(|label| label.name != "INBOX"),
        "system labels are no labels"
    );
    let nested = labels
        .iter()
        .find(|label| label.name == "Fixture Label/Nested")
        .expect("a nested label keeps its whole name");
    assert_eq!(nested.colour, None);
}
