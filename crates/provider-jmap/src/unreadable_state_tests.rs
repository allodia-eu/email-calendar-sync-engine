//! A stored state the server answers with `invalidArguments` starts its scope over with a
//! snapshot, in every kind of object, as one it answers with `cannotCalculateChanges` does; but not
//! where the server answers so for its own state too.

use engine_core::{error::FailureClass, sync::SyncState};
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider, ScopeSync};
use serde_json::{Value, json};

use super::{
    JmapProvider,
    provider_test_support::{account, provider, recording},
};

const STORED: &str = "no-state-of-this-server";

fn refused() -> Value {
    json!({ "methodResponses": [
        ["error", { "type": "invalidArguments", "description": "Failed to parse sinceState" }, "0"]
    ]})
}

/// The state `kind` is at now.
fn current(kind: &str) -> Value {
    json!({ "methodResponses": [
        [format!("{kind}/get"), { "accountId": "c", "state": "s9", "list": [], "notFound": [] }, "0"]
    ]})
}

/// A server that cannot read the state, but can read its own, and holds nothing of `kind`.
fn rejecting(kind: &str) -> JmapProvider {
    let nothing_new = json!({ "methodResponses": [
        [format!("{kind}/changes"), { "oldState": "s9", "newState": "s9", "hasMoreChanges": false,
            "created": [], "updated": [], "destroyed": [] }, "0"]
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
        refused(),
        current(kind),
        nothing_new,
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

/// Stated a limit of no objects, a server refuses `maxChanges: 0`, whatever the state. Starting
/// over would answer every pass with the whole scope and never say why.
#[tokio::test]
async fn a_server_that_refuses_its_own_state_too_fails_the_pass() {
    let stored = SyncState::new(STORED);
    let refusing = |kind: &str| recording(vec![refused(), current(kind), refused()]);
    let (jmap, server) = refusing("Email");
    let mail = jmap.sync_email(&account(), Some(&stored)).await;
    let error = mail.unwrap_err();
    assert_eq!(error.class(), FailureClass::Permanent, "{error}");
    assert!(error.detail().contains("invalidArguments"), "{error}");
    let requests = server.requests.lock().unwrap().clone();
    let asked = |n: usize| &requests[n]["methodCalls"][0][1]["sinceState"];
    assert_eq!((asked(0), asked(2)), (&json!(STORED), &json!("s9")));

    let (jmap, _) = refusing("Mailbox");
    let mailboxes = jmap.sync_mailboxes(&account(), Some(&stored)).await;
    assert_eq!(mailboxes.unwrap_err().class(), FailureClass::Permanent);
    let (jmap, _) = refusing("Calendar");
    let calendars = jmap.sync_calendars(&account(), Some(&stored)).await;
    assert_eq!(calendars.unwrap_err().class(), FailureClass::Permanent);
}
