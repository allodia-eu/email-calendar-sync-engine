//! A new event's id asked through `dyn Provider`, the way a host that holds a boxed adapter
//! asks it: the same answer the adapter's own creates and imports use.

use std::sync::Arc;

use engine_core::{
    dav_href::DavHref,
    ids::{CalendarId, Uid},
};
use engine_provider::{IgnoreConnectSteps, Provider};

use crate::{
    CalDavProvider,
    test_support::{Replay, ok, options},
};

const PRINCIPAL: &str = include_str!("../tests/fixtures/principal.xml");

async fn boxed() -> Box<dyn Provider> {
    let replay = Arc::new(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, calendar-access")),
    ]));
    let provider =
        CalDavProvider::with_executor(Box::new(replay), "/.well-known/caldav", &IgnoreConnectSteps)
            .await
            .expect("discovery");
    Box::new(provider)
}

fn default_calendar() -> CalendarId {
    CalendarId::try_from("/dav/cal/alice%40test.local/default/").unwrap()
}

#[tokio::test]
async fn a_new_event_is_named_by_its_uid_with_the_at_sign_kept() {
    let provider = boxed().await;
    // Kept as `@`, the form Stalwart, SabreDAV and Nextcloud list the object under, so the id
    // a host reads back by is the id the server reports.
    let minted = provider
        .new_event_id(
            &default_calendar(),
            &Uid::new("meeting-9@test.local").unwrap(),
        )
        .unwrap();
    assert_eq!(
        minted.as_str(),
        "/dav/cal/alice@test.local/default/meeting-9@test.local.ics"
    );
}

#[tokio::test]
async fn a_uid_too_long_to_be_a_resource_name_is_named_by_its_hash() {
    let provider = boxed().await;
    let uid = Uid::new("0".repeat(300)).unwrap();
    let minted = provider.new_event_id(&default_calendar(), &uid).unwrap();
    let name = minted
        .as_str()
        .strip_prefix("/dav/cal/alice@test.local/default/")
        .and_then(|rest| rest.strip_suffix(".ics"))
        .expect("a resource in the calendar it was given");
    assert_eq!(name, crate::href::hashed_name(uid.as_str().as_bytes()));
}

#[tokio::test]
async fn a_calendar_named_by_anything_but_its_href_is_refused() {
    let provider = boxed().await;
    let err = provider
        .new_event_id(
            &CalendarId::try_from("work").unwrap(),
            &Uid::new("x@test.local").unwrap(),
        )
        .unwrap_err();
    assert_eq!(err.class(), engine_core::error::FailureClass::Permanent);
}

/// The resource name (without `.ics`) a new object with `uid` is stored under, as the mint rule
/// of `DavHref::mint` gives it.
fn resource_name(uid: &str) -> String {
    let minted = DavHref::mint(&crate::test_support::dav("/c/"), uid.as_bytes(), "ics");
    minted
        .as_str()
        .strip_prefix("/c/")
        .and_then(|name| name.strip_suffix(".ics"))
        .expect("a name inside the collection")
        .to_owned()
}

#[test]
fn a_uid_names_its_resource_verbatim_until_nextcloud_could_not_hold_it() {
    assert_eq!(
        resource_name("capture-1@example.com"),
        "capture-1@example.com"
    );
    // A `urn:uuid:` UID is its own name; one that would need an escape or a `( )` is named by
    // its hash, so no server's reading of an escape can strand the object.
    assert_eq!(
        resource_name("urn:uuid:00124367-cad7-8ac6-b2e4-ccfa4a8c9779"),
        "urn:uuid:00124367-cad7-8ac6-b2e4-ccfa4a8c9779"
    );
    assert_eq!(
        resource_name("a(b)c"),
        crate::href::hashed_name("a(b)c".as_bytes())
    );
    assert_eq!(
        resource_name("a+b;c"),
        crate::href::hashed_name("a+b;c".as_bytes())
    );
    // An Outlook meeting UID, 112 hex characters, is its own name.
    let outlook = format!("040000008200E00074C5B7101A82E008{}", "0".repeat(80));
    assert_eq!(resource_name(&outlook), outlook);
    // 251 bytes plus `.ics` is the longest name Nextcloud stored (measured).
    let longest = "u".repeat(251);
    assert_eq!(resource_name(&longest), longest);
    let hashed = resource_name(&"u".repeat(252));
    assert!(hashed.starts_with("sha256-"), "{hashed}");
    assert_eq!(hashed.len(), "sha256-".len() + 64);
    assert_eq!(
        hashed,
        resource_name(&"u".repeat(252)),
        "the same UID, the same name"
    );
}

#[test]
fn a_calendar_is_named_by_its_collection_href_alone() {
    let cx = engine_core::dav_href::HrefContext::unbound();
    let named = |id: &str| {
        crate::dav_ids::DavCalendarId::incoming(&CalendarId::try_from(id).unwrap(), &cx)
            .map(|calendar| calendar.href().as_str().to_owned())
    };
    // An absolute collection path is used with its trailing slash.
    assert_eq!(named("/shared/team").unwrap(), "/shared/team/");
    // A full-URL href (as some servers return) keeps its origin.
    assert_eq!(
        named("https://dav.example.com/cal/x/").unwrap(),
        "https://dav.example.com/cal/x/"
    );
    // A bare name would be a second spelling of a listed calendar, with a scope of its own.
    assert!(named("work").is_err());
}
