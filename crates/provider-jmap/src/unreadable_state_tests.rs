//! A stored state the server answers with `invalidArguments` starts its scope over with a
//! snapshot, in every kind of object, as one it answers with `cannotCalculateChanges` does.

use engine_core::sync::SyncState;
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider, ScopeSync};
use serde_json::{Value, json};

use super::{
    JmapProvider,
    provider_test_support::{account, provider},
};

const STORED: &str = "no-state-of-this-server";

/// A server that cannot read the state, and holds nothing of `kind`.
fn rejecting(kind: &str) -> JmapProvider {
    let refused = json!({ "methodResponses": [
        ["error", { "type": "invalidArguments", "description": "Failed to parse sinceState" }, "0"]
    ]});
    let get = json!({ "accountId": "c", "state": "s9", "list": [], "notFound": [] });
    let calls = if kind == "Calendar" {
        // A server lists its containers without a query.
        json!([["Calendar/get", get, "0"]])
    } else {
        let query =
            json!({ "accountId": "c", "queryState": "q", "ids": [], "position": 0, "total": 0 });
        json!([
            [format!("{kind}/query"), query, "0"],
            [format!("{kind}/get"), get, "1"]
        ])
    };
    provider(vec![
        refused,
        Value::from_iter([("methodResponses", calls)]),
    ])
}

fn assert_starts_over<T: engine_core::sync::SyncObject>(sync: &ScopeSync<T>) {
    assert!(sync.update.is_snapshot());
    assert_eq!(sync.next_cursor.as_str(), "s9");
}

#[tokio::test]
async fn mail_and_mailboxes_start_over() {
    let stored = SyncState::new(STORED);
    let mail = rejecting("Email")
        .sync_email(&account(), Some(&stored))
        .await;
    assert_starts_over(&mail.unwrap());
    let mailboxes = rejecting("Mailbox")
        .sync_mailboxes(&account(), Some(&stored))
        .await;
    assert_starts_over(&mailboxes.unwrap());
}

#[tokio::test]
async fn calendars_events_and_contacts_start_over() {
    let stored = SyncState::new(STORED);
    let calendars = rejecting("Calendar")
        .sync_calendars(&account(), Some(&stored))
        .await;
    assert_starts_over(&calendars.unwrap().sync);
    let calendar = engine_core::ids::CalendarId::try_from("any").unwrap();
    let window = engine_core::time::Horizon::new(
        "2000-01-01T00:00:00Z".parse().unwrap(),
        "2100-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let events = rejecting("CalendarEvent")
        .sync_events(&account(), &calendar, Some(&stored), window)
        .await;
    assert_starts_over(&events.unwrap());

    let contacts = rejecting("ContactCard")
        .sync_contacts(&account(), Some(&stored))
        .await;
    let ContactSourceSync::Available {
        sync,
        cursor_recovered: true,
    } = contacts.unwrap()
    else {
        panic!("the contacts start over");
    };
    assert_starts_over(&sync);
}
