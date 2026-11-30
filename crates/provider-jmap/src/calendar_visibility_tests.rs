//! `Calendar::is_visible` from JMAP's `isVisible`.

use super::*;

#[test]
fn a_calendar_is_visible_as_the_server_says_and_unknown_where_it_does_not() {
    // JMAP Calendars: `isVisible` is not `isSubscribed`; absent is unreported.
    let visible = |extra: serde_json::Value| {
        let mut object = serde_json::json!({ "id": "c", "isSubscribed": true });
        object
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        calendar_from_json(&object).unwrap().is_visible
    };
    assert_eq!(visible(serde_json::json!({})), None);
    assert_eq!(
        visible(serde_json::json!({ "isVisible": true })),
        Some(true)
    );
    assert_eq!(
        visible(serde_json::json!({ "isVisible": false })),
        Some(false)
    );
    let hidden_but_subscribed = calendar_from_json(
        &serde_json::json!({ "id": "c", "isSubscribed": true, "isVisible": false }),
    )
    .unwrap();
    assert!(hidden_but_subscribed.is_subscribed && hidden_but_subscribed.is_visible == Some(false));
}
