//! A stored delta link whose token Graph cannot read (`400`, "Badly formed token.") starts its
//! listing over, once; every other `400` ends the pass, and so does this one to a first listing.
//! What a refusal of a later page does, `410` included, is in `refused_page_tests`.

use std::sync::{Arc, Mutex};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, CalendarId, MailboxId},
    sync::SyncState,
    time::{Horizon, TimeZoneId},
};
use engine_http::test_server::{reply, scripted};
use engine_provider::{
    CalendarSync, ContactSourceSync, ContactsProvider, Provider, ProviderResult,
};

use super::*;
use crate::{
    GraphCalendarProvider, GraphClient, GraphContactProvider, GraphProvider, cal_cursor,
    test_support::{retry, tls, user_agent},
};

pub(super) const MAIL: &str = include_str!("../tests/fixtures/error/mail_delta_token_bad.json");
pub(super) const CALENDAR: &str =
    include_str!("../tests/fixtures/error/calendar_delta_token_bad.json");
pub(super) const CONTACTS: &str =
    include_str!("../tests/fixtures/error/contacts_delta_token_bad.json");
const NO_WINDOW: &str = include_str!("../tests/fixtures/error/calendar_window_missing.json");
const BAD_SELECT: &str = include_str!("../tests/fixtures/error/bad_request.json");
pub(super) const EMPTY: &str = r#"{"value":[],"@odata.deltaLink":"https://graph.test/fresh"}"#;

/// The three listings that keep a delta link, with what Graph answers each to a token it cannot
/// read.
const LISTINGS: [(Listing, &str); 3] = [
    (Listing::Mail, MAIL),
    (Listing::Calendar, CALENDAR),
    (Listing::Contacts, CONTACTS),
];

#[derive(Debug, Clone, Copy)]
pub(super) enum Listing {
    Mail,
    Calendar,
    Contacts,
}

impl Listing {
    /// One pass, from the delta link `stored` or from nothing: whether it was a snapshot, and the
    /// link it ended at.
    pub(super) async fn pass(
        self,
        client: GraphClient,
        stored: Option<&str>,
    ) -> ProviderResult<(bool, String)> {
        let account = AccountId::try_from("acct-1").unwrap();
        let plain = stored.map(SyncState::new);
        match self {
            Self::Mail => {
                let folder = MailboxId::try_from("folder-inbox").unwrap();
                let sync = GraphProvider::new(client, folder)
                    .sync_email(&account, plain.as_ref())
                    .await?;
                Ok((sync.is_snapshot(), sync.next_cursor.as_str().to_owned()))
            }
            Self::Calendar => {
                let window = Horizon::new(
                    "2026-08-01T00:00:00Z".parse().unwrap(),
                    "2026-11-01T00:00:00Z".parse().unwrap(),
                )
                .unwrap();
                let zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();
                let calendar = CalendarId::try_from("cal-1").unwrap();
                let cursor = stored.map(cal_cursor::taken);
                let sync = GraphCalendarProvider::new(client, zone)
                    .sync_events(&account, &calendar, cursor.as_ref(), window)
                    .await?;
                let link = cal_cursor::link(&sync.next_cursor).unwrap().to_owned();
                Ok((sync.is_snapshot(), link))
            }
            Self::Contacts => {
                let ContactSourceSync::Available {
                    sync,
                    cursor_recovered,
                } = GraphContactProvider::personal(client)
                    .sync_contacts(&account, plain.as_ref())
                    .await?
                else {
                    panic!("the account's own contacts are always available");
                };
                assert_eq!(cursor_recovered, stored.is_some() && sync.is_snapshot());
                Ok((sync.is_snapshot(), sync.next_cursor.as_str().to_owned()))
            }
        }
    }
}

/// A client whose server gives `answers` in turn, a stored link on that server, and the requests
/// it read.
pub(super) fn serving(answers: &[(&str, &str)]) -> (GraphClient, String, Arc<Mutex<Vec<String>>>) {
    let answers = answers
        .iter()
        .map(|(status, body)| reply(status, "application/json", body))
        .collect();
    let (base, seen) = scripted(answers);
    let client = GraphClient::with_base("token", &base, tls(), &retry(), &user_agent()).unwrap();
    (client, format!("{base}/stored?$deltatoken=cut"), seen)
}

/// Which of the requests in `seen` were for the stored link.
pub(super) fn for_the_link(seen: &Mutex<Vec<String>>) -> Vec<bool> {
    let seen = seen.lock().unwrap();
    seen.iter()
        .map(|request| request.starts_with("GET /stored?"))
        .collect()
}

#[track_caller]
fn failed(listing: Listing, result: ProviderResult<(bool, String)>, cause: &str) {
    let error = result.expect_err("the pass fails");
    assert_eq!(error.class(), FailureClass::Permanent, "{listing:?}");
    let answered = error.cause().expect("what Graph answered").to_string();
    assert_eq!(answered, cause, "{listing:?}");
}

#[tokio::test]
async fn a_stored_token_graph_cannot_read_starts_the_listing_over() {
    for (listing, unreadable) in LISTINGS {
        let (client, stored, seen) = serving(&[("400 Bad Request", unreadable), ("200 OK", EMPTY)]);
        let ended = listing.pass(client, Some(&stored)).await.unwrap();
        assert_eq!(
            ended,
            (true, "https://graph.test/fresh".to_owned()),
            "{listing:?}"
        );
        assert_eq!(for_the_link(&seen), [true, false], "{listing:?}");
    }
}

#[tokio::test]
async fn a_second_refusal_in_the_same_pass_ends_it() {
    for (listing, unreadable) in LISTINGS {
        let refusal = ("400 Bad Request", unreadable);
        let (client, stored, seen) = serving(&[refusal, refusal, ("200 OK", EMPTY)]);
        let ended = listing.pass(client, Some(&stored)).await;
        failed(listing, ended, "HTTP 400 BadRequest");
        assert_eq!(for_the_link(&seen), [true, false], "{listing:?}");
    }
}

#[tokio::test]
async fn a_first_listing_answered_so_fails() {
    for (listing, unreadable) in LISTINGS {
        let (client, _, seen) = serving(&[("400 Bad Request", unreadable), ("200 OK", EMPTY)]);
        failed(
            listing,
            listing.pass(client, None).await,
            "HTTP 400 BadRequest",
        );
        assert_eq!(for_the_link(&seen), [false], "{listing:?}");
    }
}

/// The restarted listing's own next page, refused: no second restart.
#[tokio::test]
async fn a_later_page_of_a_restarted_listing_answered_so_fails() {
    for (listing, unreadable) in LISTINGS {
        let refusal = reply("400 Bad Request", "application/json", unreadable);
        // The page's server is another one, since a script is fixed before its address is known.
        let (pages, seen_pages) = scripted(vec![refusal.clone()]);
        let first = format!(r#"{{"value":[],"@odata.nextLink":"{pages}/next?$skiptoken=t"}}"#);
        let (client, stored, seen) = serving(&[
            ("400 Bad Request", unreadable),
            ("200 OK", &first),
            ("200 OK", EMPTY),
        ]);
        let ended = listing.pass(client, Some(&stored)).await;
        failed(listing, ended, "HTTP 400 BadRequest");
        assert_eq!(for_the_link(&seen), [true, false], "{listing:?}");
        assert_eq!(seen_pages.lock().unwrap().len(), 1, "{listing:?}");
    }
}

/// The two sources that read a `400` as a permission they lack do so only for one that is not about
/// the stored token: as a missing permission it would hide a listing that a new one repairs. What
/// Graph answers these two was not observed; the answer replayed is the personal contacts'.
#[tokio::test]
async fn an_optional_contact_source_starts_over_before_it_is_called_unavailable() {
    let account = AccountId::try_from("acct-1").unwrap();
    let refusal = ("400 Bad Request", CONTACTS);
    for source in [
        GraphContactProvider::organizational,
        GraphContactProvider::directory,
    ] {
        let (client, stored, seen) = serving(&[refusal, ("200 OK", EMPTY)]);
        let stored = SyncState::new(stored);
        let ended = source(client).sync_contacts(&account, Some(&stored)).await;
        let ContactSourceSync::Available {
            sync,
            cursor_recovered: true,
        } = ended.unwrap()
        else {
            panic!("the source starts over");
        };
        assert!(sync.is_snapshot());
        assert_eq!(for_the_link(&seen), [true, false]);

        // The new listing refused as well: then the source is what is refused.
        let (client, stored, seen) = serving(&[refusal, refusal, ("200 OK", EMPTY)]);
        let stored = SyncState::new(stored);
        let ended = source(client).sync_contacts(&account, Some(&stored)).await;
        assert!(matches!(ended, Ok(ContactSourceSync::Unavailable(_))));
        assert_eq!(for_the_link(&seen), [true, false]);
    }
}

#[tokio::test]
async fn any_other_bad_request_for_the_stored_link_fails() {
    for (listing, _) in LISTINGS {
        for (other, cause) in [
            (NO_WINDOW, "HTTP 400 ErrorInvalidParameter"),
            (BAD_SELECT, "HTTP 400 BadRequest"),
        ] {
            let (client, stored, seen) = serving(&[("400 Bad Request", other), ("200 OK", EMPTY)]);
            failed(listing, listing.pass(client, Some(&stored)).await, cause);
            assert_eq!(for_the_link(&seen), [true], "{listing:?}");
        }
    }
}

#[test]
fn only_the_status_the_code_and_the_message_together_say_a_token_cannot_be_read() {
    for unreadable in [MAIL, CALENDAR, CONTACTS] {
        assert!(is_refused(&GraphError::status(400, unreadable)));
        for status in [401, 403, 404, 429, 500] {
            assert!(
                !is_refused(&GraphError::status(status, unreadable)),
                "{status}"
            );
        }
        for (from, to) in [
            ("\"BadRequest\"", "\"ErrorInvalidParameter\""),
            ("Badly formed token.", "Badly formed request."),
            ("\"message\"", "\"detail\""),
        ] {
            let other = unreadable.replace(from, to);
            assert_ne!(other, unreadable);
            assert!(!is_refused(&GraphError::status(400, other)), "{to}");
        }
    }
    assert!(is_refused(&GraphError::status(410, "{}")));
    assert!(!is_refused(&GraphError::status(400, "not json")));
    assert!(!is_refused(&GraphError::protocol("no value array")));
}
