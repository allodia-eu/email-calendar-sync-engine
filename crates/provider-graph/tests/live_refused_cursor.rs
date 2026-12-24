//! Gated live check of a delta link Graph itself refuses: a mail folder, a calendar and the
//! contacts each start over, end with exactly what a first listing holds, and the cursor each ends
//! at is followed by a delta. A `400` that says anything else about the link fails the pass.
//!
//! A link cannot be aged on demand, so each listing is handed its own link with the token of
//! another listing, which Graph reads and answers `410 SyncStateInvalid`. A token cut short, or
//! with one character changed, Graph cannot read: `400 BadRequest`, "Badly formed token.". The
//! test asserts each answer on the bare request first: a link Graph would follow proves nothing.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` is set; see `live_provider.rs` for how to mint one. The
//! account needs a second calendar, and the token `Contacts.ReadWrite`. Reads only. Run with
//! `--test-threads=1`.

mod common;

use std::collections::BTreeSet;

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, ProviderKey},
    sync::{SyncObject, SyncState, SyncUpdate},
};
use engine_provider::{CalendarSync, ContactSourceSync, ContactsProvider, Provider, ProviderError};
use provider_graph::{GraphClient, GraphContactProvider, GraphProvider};
use serde_json::{Value, json};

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

/// `cursor` with a token Graph cannot read: cut to half its length, and with the character in its
/// middle changed. (Graph still reads a token that lacks only its last character.)
fn unreadable(cursor: &SyncState) -> [SyncState; 2] {
    let (own, token) = cursor.as_str().split_once(TOKEN).expect("a delta token");
    let (kept, rest) = token.split_at(token.len() / 2);
    let changed = if rest.starts_with('A') { 'B' } else { 'A' };
    [
        SyncState::new(format!("{own}{TOKEN}{kept}")),
        SyncState::new(format!("{own}{TOKEN}{kept}{changed}{}", &rest[1..])),
    ]
}

/// `cursor` with `query` in place of its own.
fn with_query(cursor: &SyncState, query: &str) -> SyncState {
    let (own, _) = cursor.as_str().split_once('?').expect("a query");
    SyncState::new(format!("{own}?{query}"))
}

/// Each cursor Graph refuses in a way that starts `cursor`'s listing over, asserted on the bare
/// request: `cursor` with the token of `other`, and with a token Graph cannot read.
async fn refused(token: &str, cursor: &SyncState, other: &SyncState) -> [SyncState; 3] {
    let foreign = with_token_of(cursor, other);
    let (status, body) = answer(token, &foreign).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (410, &json!("SyncStateInvalid"))
    );
    let [cut, changed] = unreadable(cursor);
    for stored in [&cut, &changed] {
        let (status, body) = answer(token, stored).await;
        let error = &body["error"];
        assert_eq!((status, &error["code"]), (400, &json!("BadRequest")));
        assert_eq!(error["message"], "Badly formed token.");
    }
    [foreign, cut, changed]
}

/// Asserts that a pass ended at Graph's `400` with `code`.
fn failed(error: &ProviderError, code: &str) {
    assert_eq!(error.class(), FailureClass::Permanent);
    let cause = error.cause().expect("what Graph answered").to_string();
    assert_eq!(cause, format!("HTTP 400 {code}"));
}

/// What Graph answers to the link in `cursor`.
async fn answer(token: &str, cursor: &SyncState) -> (u16, Value) {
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
    (status, response.json().await.expect("a JSON body"))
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
    let link = first.next_cursor;
    let keys = listed(first.update, |message| message.id.key());
    assert!(!keys.is_empty(), "the inbox holds a message");

    for stored in refused(&token, &link, &other.next_cursor).await {
        let recovered = inbox.sync_email(&account, Some(&stored)).await.unwrap();
        let next = inbox
            .sync_email(&account, Some(&recovered.next_cursor))
            .await
            .unwrap();
        assert!(!next.is_snapshot(), "the new cursor is followed");
        assert_eq!(listed(recovered.update, |message| message.id.key()), keys);
    }

    let stored = with_query(&link, "$select=nothing");
    let error = inbox.sync_email(&account, Some(&stored)).await.unwrap_err();
    failed(&error, "RequestBroker--ParseUri");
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
    let link = first.next_cursor;
    let keys = listed(first.update, |event| event.id.key());
    assert!(!keys.is_empty(), "the calendar holds an event");

    for stored in refused(&token, &link, &other.unwrap().next_cursor).await {
        let recovered = provider
            .sync_events(&account, &calendar.id, Some(&stored))
            .await
            .unwrap();
        let next = provider
            .sync_events(&account, &calendar.id, Some(&recovered.next_cursor))
            .await
            .unwrap();
        assert!(!next.is_snapshot(), "the new cursor is followed");
        assert_eq!(listed(recovered.update, |event| event.id.key()), keys);
    }

    // A link without its token asks for a new listing, and Graph wants a time window for that.
    let stored = with_query(&link, "");
    let error = provider
        .sync_events(&account, &calendar.id, Some(&stored))
        .await
        .unwrap_err();
    failed(&error, "ErrorInvalidParameter");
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
        } = contacts.sync_contacts(&account, cursor).await?
        else {
            panic!("the account's own contacts are always available");
        };
        Ok::<_, ProviderError>((sync, cursor_recovered))
    };
    let (first, _) = pass(None).await.unwrap();
    // A calendar's token: a mail link's names mail fields, which contacts refuse with `400`.
    let provider = common::calendar_provider(&token);
    let calendars = provider.sync_calendars(&account, None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = calendars.sync.update else {
        panic!("the calendar list is always a snapshot");
    };
    let calendar = &objects.first().expect("a calendar").id;
    let other = provider.sync_events(&account, calendar, None).await;
    let link = first.next_cursor;
    let keys = listed(first.update, |card| card.id.key());
    assert!(!keys.is_empty(), "the account holds a contact");

    for stored in refused(&token, &link, &other.unwrap().next_cursor).await {
        let (recovered, cursor_recovered) = pass(Some(&stored)).await.unwrap();
        assert!(cursor_recovered);
        let (next, cursor_recovered) = pass(Some(&recovered.next_cursor)).await.unwrap();
        assert!(!next.is_snapshot() && !cursor_recovered);
        assert_eq!(listed(recovered.update, |card| card.id.key()), keys);
    }

    let stored = with_query(&link, "$select=nothing");
    failed(
        &pass(Some(&stored)).await.unwrap_err(),
        "RequestBroker--ParseUri",
    );
}
