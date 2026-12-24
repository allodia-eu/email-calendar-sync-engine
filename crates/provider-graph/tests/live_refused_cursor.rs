//! Gated live check of a delta link Graph itself refuses: a mail folder, a calendar and the
//! contacts each start over, end with exactly what a first listing holds, and the cursor each ends
//! at is followed by a delta.
//!
//! A link cannot be aged on demand, so each listing is handed its own link with the token of
//! another listing. Graph reads such a token and answers `410 SyncStateInvalid`, which the test
//! asserts on the bare request first: a link Graph would follow proves nothing. A token Graph
//! cannot read at all is another refusal, `400 BadRequest`.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` is set; see `live_provider.rs` for how to mint one. The
//! account needs a second calendar, and the token `Contacts.ReadWrite`. Reads only. Run with
//! `--test-threads=1`.

mod common;

use std::collections::BTreeSet;

use engine_core::{
    ids::{MailboxId, ProviderKey},
    sync::{SyncObject, SyncState, SyncUpdate},
};
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider};
use provider_graph::{GraphClient, GraphContactProvider, GraphProvider};
use serde_json::Value;

const TOKEN: &str = "deltatoken=";

fn client(token: &str) -> GraphClient {
    GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client")
}

/// `cursor` with the delta token of `other` in place of its own.
fn with_token_of(cursor: &SyncState, other: &SyncState) -> SyncState {
    let (own, _) = cursor.as_str().split_once(TOKEN).expect("a delta token");
    let (_, others) = other.as_str().split_once(TOKEN).expect("a delta token");
    SyncState::new(format!("{own}{TOKEN}{others}"))
}

/// Asserts that Graph answers the link in `cursor` with `410 SyncStateInvalid`.
async fn refused(token: &str, cursor: &SyncState) {
    let start = cursor.as_str().find("https://").expect("a link");
    let response = engine_tls::TlsClientConfig::bundled()
        .reqwest_builder()
        .build()
        .expect("client")
        .get(&cursor.as_str()[start..])
        .bearer_auth(token)
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .expect("an answer");
    let status = response.status().as_u16();
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (410, Some("SyncStateInvalid"))
    );
}

/// The keys a snapshot holds, each listed once.
fn listed<T: SyncObject>(
    update: SyncUpdate<T>,
    key: impl Fn(&T) -> &ProviderKey,
) -> BTreeSet<ProviderKey> {
    let SyncUpdate::Snapshot { objects, present } = update else {
        panic!("expected a snapshot");
    };
    let keys: BTreeSet<_> = objects.iter().map(|object| key(object).clone()).collect();
    assert_eq!(keys.len(), objects.len(), "nothing is listed twice");
    assert_eq!(keys, present);
    keys
}

#[tokio::test]
async fn live_a_refused_mail_link_starts_the_folder_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_refused_mail_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let folder =
        |alias: &str| GraphProvider::new(client(&token), MailboxId::try_from(alias).unwrap());
    let inbox = folder("inbox");
    let first = inbox.sync_email(&account, None).await.unwrap();
    let other = folder("archive").sync_email(&account, None).await.unwrap();
    let stored = with_token_of(&first.next_cursor, &other.next_cursor);
    refused(&token, &stored).await;

    let recovered = inbox.sync_email(&account, Some(&stored)).await.unwrap();
    let next = inbox
        .sync_email(&account, Some(&recovered.next_cursor))
        .await
        .unwrap();
    assert!(!next.is_snapshot(), "the new cursor is followed");
    let keys = listed(recovered.update, |message| message.id.key());
    assert!(!keys.is_empty(), "the inbox holds a message");
    assert_eq!(keys, listed(first.update, |message| message.id.key()));
}

#[tokio::test]
async fn live_a_refused_calendar_link_starts_the_calendar_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_refused_calendar_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let provider = common::calendar_provider(&token);
    let calendars = provider.sync_calendars(&account, None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = calendars.sync.update else {
        panic!("the calendar list is always a snapshot");
    };
    let [calendar, second, ..] = objects.as_slice() else {
        panic!("the account needs a second calendar");
    };
    let first = provider.sync_events(&account, &calendar.id, None).await;
    let first = first.unwrap();
    let other = provider.sync_events(&account, &second.id, None).await;
    let stored = with_token_of(&first.next_cursor, &other.unwrap().next_cursor);
    refused(&token, &stored).await;

    let recovered = provider
        .sync_events(&account, &calendar.id, Some(&stored))
        .await
        .unwrap();
    let next = provider
        .sync_events(&account, &calendar.id, Some(&recovered.next_cursor))
        .await
        .unwrap();
    assert!(!next.is_snapshot(), "the new cursor is followed");
    let keys = listed(recovered.update, |event| event.id.key());
    assert!(!keys.is_empty(), "the calendar holds an event");
    assert_eq!(keys, listed(first.update, |event| event.id.key()));
}

#[tokio::test]
async fn live_a_refused_contact_link_starts_the_contacts_over() {
    let Some(token) = common::token() else {
        eprintln!("skipping live_a_refused_contact_link: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let account = common::account();
    let contacts = GraphContactProvider::personal(client(&token));
    let pass = async |cursor: Option<&SyncState>| {
        let ContactSourceSync::Available {
            sync,
            cursor_recovered,
        } = contacts.sync_contacts(&account, cursor).await.unwrap()
        else {
            panic!("the account's own contacts are always available");
        };
        (sync, cursor_recovered)
    };
    let (first, _) = pass(None).await;
    // A calendar's token: a mail link's names mail fields, which contacts refuse with `400`.
    let provider = common::calendar_provider(&token);
    let calendars = provider.sync_calendars(&account, None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = calendars.sync.update else {
        panic!("the calendar list is always a snapshot");
    };
    let calendar = &objects.first().expect("a calendar").id;
    let other = provider.sync_events(&account, calendar, None).await;
    let stored = with_token_of(&first.next_cursor, &other.unwrap().next_cursor);
    refused(&token, &stored).await;

    let (recovered, cursor_recovered) = pass(Some(&stored)).await;
    assert!(cursor_recovered);
    let (next, cursor_recovered) = pass(Some(&recovered.next_cursor)).await;
    assert!(!next.is_snapshot() && !cursor_recovered);
    let keys = listed(recovered.update, |card| card.id.key());
    assert!(!keys.is_empty(), "the account holds a contact");
    assert_eq!(keys, listed(first.update, |card| card.id.key()));
}
