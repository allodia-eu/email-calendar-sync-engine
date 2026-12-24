//! A stored delta link that is followed, and whose second page Graph refuses, by either refusal
//! that starts a listing over on the first page.
//!
//! What the first page changed has been read, so the pass fails. Contacts are handed on only at the
//! end of their pass, so theirs starts over for as long as it has read no changed card.

use engine_core::error::FailureClass;
use engine_http::test_server::{reply, scripted};
use serde_json::{Value, json};

use super::unreadable_token_tests::{
    CALENDAR, CONTACTS, EMPTY, Listing, MAIL, for_the_link, serving,
};

const EXPIRED: &str = include_str!("../tests/fixtures/error/sync_state_invalid.json");
const EVENT: &str = include_str!("../tests/fixtures/calendar/event_single.json");

/// The two refusals: the status line, the answer to `unreadable`'s listing, and how a pass that
/// ends at it is classed and told.
fn refusals(
    unreadable: &'static str,
) -> [(&'static str, &'static str, FailureClass, &'static str); 2] {
    [
        (
            "410 Gone",
            EXPIRED,
            FailureClass::NeedsResync,
            "HTTP 410 SyncStateInvalid",
        ),
        (
            "400 Bad Request",
            unreadable,
            FailureClass::Permanent,
            "HTTP 400 BadRequest",
        ),
    ]
}

/// A first page that holds `item`, and names its next one on the server at `base`.
fn first_page(item: &Value, base: &str) -> String {
    json!({ "value": [item], "@odata.nextLink": format!("{base}/next?$skiptoken=t") }).to_string()
}

#[tokio::test]
async fn a_refused_second_page_after_a_change_ends_the_pass() {
    let message = json!({ "id": "m1", "parentFolderId": "folder-inbox", "@odata.etag": "e" });
    let event: Value = serde_json::from_str(EVENT).unwrap();
    let card = json!({ "id": "c1", "displayName": "Ada" });
    for (listing, item, unreadable) in [
        (Listing::Mail, message, MAIL),
        (Listing::Calendar, event, CALENDAR),
        (Listing::Contacts, card, CONTACTS),
    ] {
        for (status, body, class, cause) in refusals(unreadable) {
            let refusal = reply(status, "application/json", body);
            let (pages, seen_pages) = scripted(vec![refusal]);
            let first = first_page(&item, &pages);
            let (client, stored, seen) = serving(&[("200 OK", &first), ("200 OK", EMPTY)]);
            let error = listing.pass(client, Some(&stored)).await.expect_err(cause);
            let answered = error.cause().map(ToString::to_string);
            assert_eq!(answered.as_deref(), Some(cause), "{listing:?}");
            assert_eq!(error.class(), class, "{listing:?}");
            assert_eq!(for_the_link(&seen), [true], "{listing:?}: no new listing");
            assert_eq!(seen_pages.lock().unwrap().len(), 1, "{listing:?}");
        }
    }
}

#[tokio::test]
async fn a_refused_second_page_after_removals_alone_starts_the_contacts_over() {
    let gone = json!({ "id": "c1", "@removed": { "reason": "deleted" } });
    for (status, body, ..) in refusals(CONTACTS) {
        let (pages, seen_pages) = scripted(vec![reply(status, "application/json", body)]);
        let first = first_page(&gone, &pages);
        let (client, stored, seen) = serving(&[("200 OK", &first), ("200 OK", EMPTY)]);
        let ended = Listing::Contacts.pass(client, Some(&stored)).await;
        let fresh = "https://graph.test/fresh".to_owned();
        assert_eq!(ended.unwrap(), (true, fresh), "{status}");
        assert_eq!(for_the_link(&seen), [true, false], "{status}");
        assert_eq!(seen_pages.lock().unwrap().len(), 1, "{status}");
    }
}
