use std::collections::BTreeSet;

use engine_core::{error::FailureClass, ids::ProviderKey, mail::Category};
use engine_provider::MailEdit;
use serde_json::{Value, json};

use crate::{
    categories::Categories,
    mutate::edit_mail,
    test_support::{FakeRoute, RequestLog, fake_client_logged},
    transport::GraphClient,
};

/// A message's categories read alone, as a live mailbox answered it: a weak `@odata.etag` beside
/// an empty list.
const MESSAGE_CATEGORIES: &str = include_str!("../tests/fixtures/mail/message_categories.json");

fn names(names: &[&str]) -> BTreeSet<Category> {
    names
        .iter()
        .map(|name| Category::new(*name).unwrap())
        .collect()
}

fn recolour(add: &[&str], remove: &[&str]) -> MailEdit {
    MailEdit::SetCategories {
        target: ProviderKey::new("message-1").unwrap(),
        add: names(add),
        remove: names(remove),
    }
}

/// A message carrying `held`, whose `PATCH` answers `patch`.
fn client(held: &[&str], patch: FakeRoute) -> (GraphClient, RequestLog) {
    let held = json!({ "id": "message-1", "@odata.etag": "W/\"etag-1\"", "categories": held });
    let (client, _, requests) = fake_client_logged(vec![
        ("$select=id,categories", Ok(held)),
        ("/messages/message-1", patch),
    ]);
    (client, requests)
}

fn patched(requests: &RequestLog) -> Vec<Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, ..)| *method == "PATCH")
        .filter_map(|(_, _, body)| body.clone())
        .collect()
}

#[tokio::test]
async fn a_category_change_writes_the_whole_list_with_only_those_names_changed() {
    let (client, requests) = client(&["Red", "Follow up", "Green"], Ok(json!({})));
    let receipt = edit_mail(
        &client,
        &Categories::new(Vec::new()),
        &recolour(&["Blue"], &["red"]),
    )
    .await
    .unwrap();
    assert_eq!(receipt.message_key.as_str(), "message-1");
    assert_eq!(
        patched(&requests),
        [json!({ "categories": ["Follow up", "Green", "Blue"] })],
        "a name is matched ignoring case, and every other category stays in its place"
    );
}

#[tokio::test]
async fn a_name_already_held_in_another_case_is_not_added_twice() {
    let (client, requests) = client(&["blue"], Ok(json!({})));
    edit_mail(
        &client,
        &Categories::new(Vec::new()),
        &recolour(&["Blue"], &[]),
    )
    .await
    .unwrap();
    assert!(
        patched(&requests).is_empty(),
        "nothing to change, nothing sent"
    );
}

#[tokio::test]
async fn a_message_changed_since_it_was_read_is_tried_again() {
    let (client, _) = client(&["Red"], Err((412, json!({}))));
    let err = edit_mail(
        &client,
        &Categories::new(Vec::new()),
        &recolour(&["Blue"], &[]),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.class(),
        FailureClass::Retryable,
        "the next attempt reads the categories again"
    );
}

#[tokio::test]
async fn a_message_read_with_no_categories_gets_only_the_new_one() {
    let held: Value = serde_json::from_str(MESSAGE_CATEGORIES).unwrap();
    let (client, _, requests) = fake_client_logged(vec![
        ("$select=id,categories", Ok(held)),
        ("/messages/message-1", Ok(json!({}))),
    ]);
    edit_mail(
        &client,
        &Categories::new(Vec::new()),
        &recolour(&["Blue"], &["Red"]),
    )
    .await
    .unwrap();
    assert_eq!(patched(&requests), [json!({ "categories": ["Blue"] })]);
}
