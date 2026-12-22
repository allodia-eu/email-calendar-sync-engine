//! The keyword labels offline: what is sent, in which order, and what is not sent at all.

use std::sync::Arc;

use engine_core::{
    error::FailureClass,
    mail::{Keyword, LabelId, keyword_for_label},
};
use engine_provider::{LabelChange, MailLabels, Provider};
use serde_json::{Value, json};

use crate::{
    JmapProvider,
    provider::provider_test_support::{FakeExecutor, account},
    request::capability,
};

/// A session for account `c` whose `/get` takes `get` objects and `/set` takes `set`.
fn session(get: usize, set: usize) -> Value {
    json!({
        "capabilities": { capability::CORE: { "maxObjectsInGet": get, "maxObjectsInSet": set },
                          capability::MAIL: {} },
        "primaryAccounts": { capability::MAIL: "c" },
        "accounts": { "c": { "accountCapabilities": { capability::MAIL: {} } } },
        "apiUrl": "https://mail.test.local/jmap/",
        "downloadUrl": "https://mail.test.local/download/{accountId}/{blobId}/{name}",
        "uploadUrl": "https://mail.test.local/upload/{accountId}/"
    })
}

fn over(get: usize, set: usize, responses: Vec<Value>) -> (JmapProvider, Arc<FakeExecutor>) {
    let exec = Arc::new(FakeExecutor::from_session(&session(get, set), responses));
    (JmapProvider::with_executor(Box::new(exec.clone())), exec)
}

fn queried(ids: &[&str]) -> Value {
    json!({ "methodResponses": [["Email/query", { "accountId": "c", "ids": ids }, "0"]] })
}

fn set(updated: &[&str], not_updated: &Value) -> Value {
    let updated: serde_json::Map<String, Value> = updated
        .iter()
        .map(|id| ((*id).to_owned(), Value::Null))
        .collect();
    json!({ "methodResponses": [["Email/set", { "accountId": "c", "updated": updated,
                                                  "notUpdated": not_updated }, "0"]] })
}

fn keyword(text: &str) -> LabelId {
    LabelId::Keyword(Keyword::new(text).unwrap())
}

fn calls(exec: &FakeExecutor) -> Vec<(String, Value)> {
    exec.requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            let call = &request["methodCalls"][0];
            (call[0].as_str().unwrap().to_owned(), call[1].clone())
        })
        .collect()
}

#[tokio::test]
async fn the_account_keeps_no_list_and_a_create_names_the_minted_keyword() {
    let (provider, exec) = over(500, 100, vec![]);
    let labels = provider.mail_labels().expect("labels are offered");
    assert!(!labels.label_support(&account()).listed);
    assert_eq!(labels.list_labels(&account()).await.unwrap().len(), 0);

    let create = LabelChange::Create {
        name: "Réunion 1".into(),
        colour: None,
    };
    let receipt = labels.change_label(&account(), &create).await.unwrap();

    let expected = keyword_for_label("Réunion 1").unwrap();
    assert_eq!(receipt.label, Some(LabelId::Keyword(expected)));
    assert!(calls(&exec).is_empty(), "a create sends nothing");
}

#[tokio::test]
async fn a_rename_and_a_recolour_send_nothing_and_answer_the_same_label() {
    let (provider, exec) = over(500, 100, vec![]);
    let target = keyword("work");
    for change in [
        LabelChange::Rename {
            target: target.clone(),
            name: "Job".into(),
        },
        LabelChange::Recolour {
            target: target.clone(),
            colour: None,
        },
    ] {
        let receipt = provider.change_label(&account(), &change).await.unwrap();
        assert_eq!(receipt.label, Some(target.clone()));
    }
    assert_eq!(calls(&exec).len(), 0);
}

#[tokio::test]
async fn a_delete_takes_the_keyword_off_every_message_in_batches() {
    // Pages of two ids to query, batches of two to set.
    let (provider, exec) = over(
        2,
        2,
        vec![
            queried(&["e1", "e2"]),
            queried(&["e3"]),
            queried(&[]),
            set(&["e1", "e2"], &json!({})),
            set(&["e3"], &json!({})),
        ],
    );

    let receipt = provider
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: keyword("work"),
            },
        )
        .await
        .unwrap();

    assert_eq!(receipt.label, None);
    let sent = calls(&exec);
    let methods: Vec<&str> = sent.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        methods,
        [
            "Email/query",
            "Email/query",
            "Email/query",
            "Email/set",
            "Email/set"
        ]
    );
    assert_eq!(sent[0].1["filter"], json!({ "hasKeyword": "work" }));
    assert_eq!(
        sent[0].1["sort"],
        json!([{ "property": "receivedAt", "isAscending": true }])
    );
    assert_eq!(sent[0].1["position"], 0);
    assert_eq!(sent[1].1["position"], 2);
    assert_eq!(sent[2].1["position"], 3);
    assert_eq!(
        sent[3].1["update"],
        json!({ "e1": { "keywords/work": null }, "e2": { "keywords/work": null } })
    );
    assert_eq!(
        sent[4].1["update"],
        json!({ "e3": { "keywords/work": null } })
    );
}

#[tokio::test]
async fn a_keyword_nobody_carries_is_deleted_with_nothing_set() {
    let (provider, exec) = over(500, 100, vec![queried(&[])]);
    provider
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: keyword("work"),
            },
        )
        .await
        .unwrap();
    assert_eq!(calls(&exec).len(), 1);
}

fn delete() -> LabelChange {
    LabelChange::Delete {
        target: keyword("work"),
    }
}

#[tokio::test]
async fn a_message_that_went_meanwhile_is_done() {
    let gone = json!({ "e1": { "type": "notFound" } });
    let (provider, _) = over(
        500,
        100,
        vec![queried(&["e1"]), queried(&[]), set(&[], &gone)],
    );
    provider.change_label(&account(), &delete()).await.unwrap();
}

#[tokio::test]
async fn a_message_the_account_may_not_change_is_left_and_the_rest_are_done() {
    let forbidden = json!({ "e1": { "type": "forbidden" } });
    let (provider, exec) = over(
        500,
        1,
        vec![
            queried(&["e1", "e2"]),
            queried(&[]),
            set(&[], &forbidden),
            set(&["e2"], &json!({})),
        ],
    );
    provider.change_label(&account(), &delete()).await.unwrap();
    let sets = calls(&exec)
        .iter()
        .filter(|(m, _)| m == "Email/set")
        .count();
    assert_eq!(sets, 2, "the second batch ran after the first was refused");
}

#[tokio::test]
async fn any_other_refusal_ends_the_delete_unconfirmed_after_every_batch_ran() {
    let refused = json!({ "e1": { "type": "serverFail" } });
    let (provider, exec) = over(
        500,
        1,
        vec![
            queried(&["e1", "e2"]),
            queried(&[]),
            set(&[], &refused),
            set(&["e2"], &json!({})),
        ],
    );
    let err = provider
        .change_label(&account(), &delete())
        .await
        .unwrap_err();
    // The second message lost the keyword, so the delete is not started again by itself.
    assert!(err.requires_confirmation(), "{err:?}");
    let sets = calls(&exec)
        .iter()
        .filter(|(m, _)| m == "Email/set")
        .count();
    assert_eq!(sets, 2);
}

#[tokio::test]
async fn a_server_that_answers_fewer_ids_than_asked_for_is_paged_to_the_end() {
    // The page asked for is 500; the server clamps to two and says nothing.
    let (provider, exec) = over(
        500,
        100,
        vec![
            queried(&["e1", "e2"]),
            queried(&["e3", "e4"]),
            queried(&[]),
            set(&["e1", "e2", "e3", "e4"], &json!({})),
        ],
    );
    provider.change_label(&account(), &delete()).await.unwrap();
    let sent = calls(&exec);
    let update = sent.last().unwrap().1["update"].as_object().unwrap().len();
    assert_eq!(update, 4, "{sent:?}");
}

#[tokio::test]
async fn a_keyword_the_protocol_uses_itself_is_refused_before_anything_is_sent() {
    let (provider, exec) = over(500, 100, vec![]);
    for own in ["$seen", "$junk", "$forwarded", "junk"] {
        let err = provider
            .change_label(
                &account(),
                &LabelChange::Delete {
                    target: keyword(own),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState, "{own}");
    }
    assert_eq!(calls(&exec).len(), 0);
}

#[tokio::test]
async fn a_label_of_another_axis_is_refused_before_anything_is_sent() {
    let (provider, exec) = over(500, 100, vec![]);
    let other = LabelId::Category(engine_core::mail::Category::new("Blue").unwrap());
    let err = provider
        .change_label(&account(), &LabelChange::Delete { target: other })
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    assert_eq!(calls(&exec).len(), 0);
}
