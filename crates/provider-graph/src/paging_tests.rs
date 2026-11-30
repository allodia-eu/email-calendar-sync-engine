//! Reading a collection to its end.

use serde_json::json;

use crate::test_support::{fake_client_fallible, fake_client_logged};

#[tokio::test]
async fn every_page_is_read_in_order() {
    let (client, _, log) = fake_client_logged(vec![
        ("skip=2", Ok(json!({ "value": [3] }))),
        (
            "/things",
            Ok(json!({ "value": [1, 2], "@odata.nextLink": "https://graph.test/things?skip=2" })),
        ),
    ]);
    let items = client
        .all_values("https://graph.test/things", "thing")
        .await;
    assert_eq!(items.unwrap(), [json!(1), json!(2), json!(3)]);
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_page_without_a_value_array_is_a_protocol_error() {
    let client = fake_client_fallible(vec![("/things", Ok(json!({})))]);
    let error = client
        .all_values("https://graph.test/things", "thing")
        .await;
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("thing response had no value array")
    );
}

#[tokio::test]
async fn a_next_link_seen_twice_ends_the_read() {
    let (client, _, log) = fake_client_logged(vec![(
        "/things",
        Ok(json!({ "value": [1], "@odata.nextLink": "https://graph.test/things?skip=1" })),
    )]);
    let error = client
        .all_values("https://graph.test/things", "thing")
        .await;
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("repeated a nextLink")
    );
    // The first page, then the page its link names, which names the same link again: it stops.
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_link_back_to_the_first_page_ends_the_read_without_fetching_it_again() {
    let (client, _, log) = fake_client_logged(vec![
        (
            "skip=2",
            Ok(
                json!({ "value": [2], "@odata.nextLink": "https://graph.microsoft.com/v1.0/things" }),
            ),
        ),
        (
            "/things",
            Ok(json!({ "value": [1], "@odata.nextLink": "https://graph.test/things?skip=2" })),
        ),
    ]);
    let error = client
        .all_values("https://graph.test/things", "thing")
        .await;
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("repeated a nextLink")
    );
    // A, then B: the link back to A is refused before A is fetched again.
    assert_eq!(log.lock().unwrap().len(), 2);
}
