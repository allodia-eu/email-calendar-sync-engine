//! Gated live check that a stored cursor holding no link starts a mail folder, a calendar and the
//! contacts over, and that the cursor each ends at is followed by a delta.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` is set; see `live_provider.rs` for how to mint one. The
//! token must carry `Contacts.ReadWrite` for the contacts. Reads only: the inbox, the first
//! calendar and the default contact folder, each listed whole once. Run with `--test-threads=1`.

mod common;

use engine_core::{
    ids::MailboxId,
    sync::{SyncState, SyncUpdate},
};
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider};
use provider_graph::{GraphClient, GraphContactProvider, GraphProvider};

fn client(token: &str) -> GraphClient {
    GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client")
}

#[tokio::test]
async fn live_a_mail_cursor_without_a_link_starts_the_folder_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_mail_cursor_without_a_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let inbox = GraphProvider::new(client(&token), MailboxId::try_from("inbox").unwrap());
    let stored = SyncState::new("graph-pending");
    let sync = inbox.sync_email(&account, Some(&stored)).await.unwrap();
    assert!(sync.is_snapshot());
    let next = inbox
        .sync_email(&account, Some(&sync.next_cursor))
        .await
        .unwrap();
    assert!(!next.is_snapshot(), "the new cursor is followed");
}

#[tokio::test]
async fn live_a_calendar_cursor_without_a_link_starts_the_calendar_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_calendar_cursor_without_a_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let provider = common::calendar_provider(&token);
    let listed = provider.sync_calendars(&account, None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = listed.sync.update else {
        panic!("the calendar list is always a snapshot");
    };
    let calendar = &objects.first().expect("a calendar").id;
    let stored = SyncState::new("utc-series graph-cal-pending");
    let sync = provider
        .sync_events(&account, calendar, Some(&stored))
        .await
        .unwrap();
    assert!(sync.is_snapshot());
    let next = provider
        .sync_events(&account, calendar, Some(&sync.next_cursor))
        .await
        .unwrap();
    assert!(!next.is_snapshot(), "the new cursor is followed");
}

#[tokio::test]
async fn live_a_contact_cursor_without_a_link_starts_the_contacts_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_contact_cursor_without_a_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let contacts = GraphContactProvider::personal(client(&token));
    let stored = SyncState::new("zzzz");
    let ContactSourceSync::Available {
        sync,
        cursor_recovered,
    } = contacts
        .sync_contacts(&account, Some(&stored))
        .await
        .unwrap()
    else {
        panic!("the account's own contacts are always available");
    };
    assert!(sync.is_snapshot() && cursor_recovered);
    let ContactSourceSync::Available {
        sync,
        cursor_recovered,
    } = contacts
        .sync_contacts(&account, Some(&sync.next_cursor))
        .await
        .unwrap()
    else {
        panic!("the account's own contacts are always available");
    };
    assert!(!sync.is_snapshot() && !cursor_recovered);
}
