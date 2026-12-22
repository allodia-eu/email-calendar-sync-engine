//! What a failed calendar or contact write tells its caller: unconfirmed where the write may
//! have been applied, and the server's own class everywhere else, which means it was not.
//!
//! Through the real transport against `engine_http::test_server`.

use std::time::Duration;

use engine_core::{
    contact::{ContactCard, ContactDraft},
    error::FailureClass,
    ids::{AccountId, AddressBookId, CalendarId, ContactId, EventId, Uid},
    membership::Memberships,
    time::{CalendarDateTime, UtcDateTime},
};
use engine_http::test_server::{SilentServer, held_until, reply};
use engine_provider::{ContactsProvider, EventDeletion, EventDraft, ProviderError};
use tokio::net::TcpListener;

use crate::{
    GoogleClient, GoogleContactProvider,
    test_support::{retry, tls, user_agent},
};

/// Longer than any bound under test, so only a missing bound reaches it.
const GUARD: Duration = Duration::from_hours(1);

fn account() -> AccountId {
    AccountId::try_from("account-1").unwrap()
}

fn client(base: &str) -> GoogleClient {
    GoogleClient::with_base("token", base, tls(), &retry(), &user_agent()).expect("client")
}

fn draft() -> EventDraft {
    let at =
        |hour: u8| CalendarDateTime::utc(format!("2026-08-01T{hour:02}:00:00").parse().unwrap());
    EventDraft::new(
        CalendarId::try_from("cal1").unwrap(),
        Uid::new("evt-1@test.local").unwrap(),
        "Planning",
        at(9),
        at(10),
        UtcDateTime::new(2026, 7, 14, 10, 0, 0).unwrap(),
    )
}

async fn create(base: &str) -> Result<EventId, ProviderError> {
    crate::cal_write::create_event(&client(base), "cal1", &draft())
        .await
        .map(|receipt| receipt.event)
}

async fn delete(base: &str) -> Result<(), ProviderError> {
    let deletion = EventDeletion::unconditional(
        EventId::try_from("cal1/e1").unwrap(),
        Uid::new("evt-1@test.local").unwrap(),
    );
    crate::cal_write::delete_event(&client(base), &deletion).await
}

fn card_draft() -> ContactDraft {
    let book = AddressBookId::try_from("google-connections").unwrap();
    ContactDraft {
        address_book: book.clone(),
        card: ContactCard::new(
            ContactId::try_from("ignored").unwrap(),
            Memberships::of_one(book),
        ),
    }
}

async fn create_contact(base: &str) -> Result<ContactId, ProviderError> {
    GoogleContactProvider::connections(client(base))
        .create_contact(&account(), &card_draft())
        .await
        .map(|receipt| receipt.contact)
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_reply_never_comes_may_have_been_applied() {
    for verb in ["create event", "delete event", "create contact"] {
        let server = SilentServer::start(Vec::new()).await;
        let write = async {
            match verb {
                "create event" => create(server.url()).await.map(drop),
                "delete event" => delete(server.url()).await,
                _ => create_contact(server.url()).await.map(drop),
            }
        };
        let outcome = held_until(server.has_received(1), tokio::time::timeout(GUARD, write))
            .await
            .expect("bounded");

        let err = outcome.expect_err("a silent server is a failure");
        assert!(err.requires_confirmation(), "{verb}: {err}");
        assert!(!err.is_retryable(), "{verb}: {err}");
        assert_eq!(server.received(), 1, "{verb}: written once, never again");
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_connection_never_completes_was_not_applied() {
    // Bound and never accepted: the TCP connect completes in the kernel and nothing answers
    // the TLS hello, so nothing can have been sent.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("https://{}", listener.local_addr().expect("address"));

    for outcome in [
        tokio::time::timeout(GUARD, create(&base))
            .await
            .expect("bounded")
            .map(drop),
        tokio::time::timeout(GUARD, create_contact(&base))
            .await
            .expect("bounded")
            .map(drop),
    ] {
        let err = outcome.expect_err("an unconnected write is not a success");
        assert!(err.is_retryable(), "{err}");
        assert!(!err.requires_confirmation(), "{err}");
    }
    drop(listener);
}

/// The answers that can follow a write the server carried out: a server error says nothing about
/// what was done before it, a gateway can give a timeout for a request it had passed on, and
/// nothing here follows a redirect.
const OPEN: [&str; 6] = [
    "500 Internal Server Error",
    "502 Bad Gateway",
    "503 Service Unavailable",
    "504 Gateway Timeout",
    "408 Request Timeout",
    "303 See Other",
];

/// A success that does not say what it made is no answer to a create; a `4xx` is the server's
/// own refusal.
#[tokio::test]
async fn only_an_answer_that_refuses_says_a_create_was_not_made() {
    for (status, body, class) in OPEN.map(|status| (status, "{}", None)).into_iter().chain([
        ("201 Created", "not json", None),
        ("201 Created", "", None),
        ("201 Created", "{}", None),
        ("403 Forbidden", "{}", Some(FailureClass::Permanent)),
        (
            "412 Precondition Failed",
            "{}",
            Some(FailureClass::Conflict),
        ),
    ]) {
        for contact in [false, true] {
            let server = SilentServer::start(vec![reply(status, "application/json", body)]).await;
            let err = if contact {
                create_contact(server.url()).await.map(drop)
            } else {
                create(server.url()).await.map(drop)
            }
            .expect_err(status);
            let what = format!("{status} {body:?} (contact: {contact}): {err}");
            assert_eq!(err.requires_confirmation(), class.is_none(), "{what}");
            if let Some(class) = class {
                assert_eq!(err.class(), class, "{what}");
            }
        }
    }
}

#[tokio::test]
async fn a_delete_the_server_refused_or_already_made_is_answered_as_such() {
    let not_found = r#"{"error":{"errors":[{"reason":"notFound"}],"code":404}}"#;
    let gone =
        SilentServer::start(vec![reply("404 Not Found", "application/json", not_found)]).await;
    delete(gone.url()).await.expect("already gone is done");
    for refusal in ["403 Forbidden", "404 Not Found"] {
        let refused = SilentServer::start(vec![reply(refusal, "application/json", "{}")]).await;
        let err = delete(refused.url()).await.expect_err(refusal);
        assert!(!err.requires_confirmation(), "{err}");
    }
    let gateway =
        SilentServer::start(vec![reply("504 Gateway Timeout", "application/json", "{}")]).await;
    let err = delete(gateway.url()).await.expect_err("no answer");
    assert!(err.requires_confirmation(), "{err}");
}

fn stored_event() -> engine_core::calendar::Event {
    let mut event = engine_core::calendar::Event::new(
        EventId::try_from("cal1/e1").unwrap(),
        Uid::new("evt-1@test.local").unwrap(),
        Memberships::of_one(CalendarId::try_from("cal1").unwrap()),
        draft().start,
    );
    event.revisions =
        engine_core::version::RevisionTokens::from_etag(engine_core::version::ETag::new("\"v1\""));
    event
}

/// What each write that changes an existing object makes of a `200` whose body is not JSON.
async fn changes_answered(base: &str) -> Vec<(&'static str, Result<(), ProviderError>)> {
    use engine_provider::{
        EventEdit, EventPatch, EventRsvp, Occurrence, PatchTarget, RsvpResponse,
    };

    let event = stored_event();
    let stamp = UtcDateTime::new(2026, 7, 14, 10, 0, 0).unwrap();
    let edit = |target| EventEdit::new(&event, target, EventPatch::new(stamp).summary("Renamed"));
    let occurrence = Occurrence::at(
        draft().start,
        UtcDateTime::new(2026, 8, 1, 9, 0, 0).unwrap(),
    );
    let rsvp = EventRsvp::to(&event, "me@test.local", RsvpResponse::Accepted);
    let mut card = ContactCard::new(
        ContactId::try_from("people/c1").unwrap(),
        Memberships::of_one(AddressBookId::try_from("google-connections").unwrap()),
    );
    card.revisions = event.revisions.clone();
    let mut patch = engine_core::contact::ContactPatch::default();
    patch.fields.insert(
        engine_core::contact::ContactField::Name,
        engine_core::contact::FieldPatch::Set(serde_json::json!({ "full": "Ada L." })),
    );
    let cal = client(base);
    vec![
        (
            "series patch",
            crate::cal_write::patch_event(&cal, &event, &edit(PatchTarget::Series))
                .await
                .map(drop),
        ),
        (
            "occurrence patch",
            crate::cal_write::patch_event(&cal, &event, &edit(PatchTarget::Instance(occurrence)))
                .await
                .map(drop),
        ),
        (
            "rsvp",
            crate::cal_write::rsvp_event(&cal, &event, &rsvp)
                .await
                .map(drop),
        ),
        (
            "contact patch",
            GoogleContactProvider::connections(client(base))
                .patch_contact(&account(), &card, &patch)
                .await
                .map(drop),
        ),
    ]
}

/// A write's status is its answer wherever the adapter needs nothing from the body, so a body
/// that is not JSON changes nothing there; where the receipt is read from it, it is an answer
/// nobody can read.
#[tokio::test]
async fn an_unreadable_body_matters_only_where_the_answer_is_needed() {
    for (status, needed) in [
        ("series patch", true),
        ("occurrence patch", false),
        ("rsvp", false),
        ("contact patch", false),
    ] {
        let server =
            SilentServer::start(vec![reply("200 OK", "application/json", "not json"); 4]).await;
        let (_, outcome) = changes_answered(server.url())
            .await
            .into_iter()
            .find(|(what, _)| *what == status)
            .expect("ran");
        match outcome {
            Ok(()) => assert!(!needed, "{status}: read as done"),
            Err(err) => {
                assert!(needed, "{status}: {err}");
                assert!(err.requires_confirmation(), "{status}: {err}");
            }
        }
    }
}

/// Every change to something that exists, on an answer that does not say whether it was made.
#[tokio::test]
async fn an_answer_that_refuses_nothing_leaves_every_change_unconfirmed() {
    let mut wrong = Vec::new();
    for status in OPEN {
        let server = SilentServer::start(vec![reply(status, "application/json", "{}"); 8]).await;
        let mut outcomes = changes_answered(server.url()).await;
        outcomes.push(("delete", delete(server.url()).await));
        outcomes.push(("automatic reply", set_reply(server.url()).await));
        for (what, outcome) in outcomes {
            let unconfirmed = outcome.is_err_and(|err| err.requires_confirmation());
            if !unconfirmed {
                wrong.push(format!("{status}: {what}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn set_reply(base: &str) -> Result<(), ProviderError> {
    use engine_provider::{Vacation, VacationPrecondition};

    let new = engine_core::vacation::VacationResponse::default();
    crate::GmailProvider::new(client(base))
        .set_vacation(&account(), VacationPrecondition::Unconditional, &new)
        .await
        .map(drop)
}

/// An identity the server answered with but that cannot be read keeps why, as the source.
#[tokio::test]
async fn an_unreadable_identity_keeps_its_parse_error() {
    let server = SilentServer::start(vec![reply(
        "201 Created",
        "application/json",
        r#"{"resourceName":""}"#,
    )])
    .await;
    let err = create_contact(server.url())
        .await
        .expect_err("no usable id");
    assert!(err.requires_confirmation(), "{err}");
    assert!(std::error::Error::source(&err).is_some(), "{err}");
}
