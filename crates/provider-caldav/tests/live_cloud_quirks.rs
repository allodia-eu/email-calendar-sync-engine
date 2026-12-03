//! Gated live test of what Yahoo's and Google's DAV servers do to a write and a listing, and how
//! the adapter copes (`docs/spec-deviations.md`, YAHOO-17 to YAHOO-21 and GOOGLE-4). Each test
//! runs when its account's `HREF_<NAME>_*` settings are set and is skipped otherwise:
//! `HREF_YAHOO_USER` and `HREF_YAHOO_PASS` (an app password), `HREF_GOOGLE_USER` and
//! `HREF_GOOGLE_TOKEN` (an OAuth access token with the `carddav` scope). Everything a test makes
//! is deleted before it ends.

use std::panic::AssertUnwindSafe;

use engine_core::{
    calendar::Event,
    contact::{ContactCard, ContactDraft, ContactName, NameComponent, NameComponentKind},
    ids::{AccountId, CalendarId, ContactId, Uid},
    membership::Memberships,
    sync::SyncUpdate,
    time::{CalendarDateTime, Horizon, UtcDateTime},
};
use engine_provider::{
    CalendarCollections, CalendarSync, CalendarWrites, ContactSourceSync, ContactsProvider,
    EventDraft, NewCalendar,
};
use futures_util::FutureExt;
use provider_caldav::{CalDavConfig, CalDavProvider, CardDavConfig, CardDavProvider, Credentials};

fn account() -> AccountId {
    AccountId::try_from("cloud-quirks-live").unwrap()
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// A short tag no earlier run used, so names never meet a leftover.
fn tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{:x}", nanos % 0xff_ffff)
}

/// The raw client that cleans up: a request with the account's credential, its answer's status.
async fn raw(credentials: &Credentials, method: &str, url: &str) -> u16 {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::new();
    let request = client.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), url);
    let request = match credentials {
        Credentials::Basic { username, password } => request.basic_auth(username, Some(password)),
        Credentials::Bearer(token) => request.bearer_auth(token),
        _ => request,
    };
    request
        .send()
        .await
        .expect("a raw request")
        .status()
        .as_u16()
}

fn yahoo() -> Option<Credentials> {
    Some(Credentials::Basic {
        username: env("HREF_YAHOO_USER")?,
        password: env("HREF_YAHOO_PASS")?,
    })
}

fn draft(calendar: &CalendarId, uid: &str, start: &str) -> EventDraft {
    let at = |time: &str| CalendarDateTime::utc(time.parse().unwrap());
    let end = format!("{}T10:00:00", &start[..10]);
    EventDraft::new(
        calendar.clone(),
        Uid::new(uid).unwrap(),
        "Cloud quirks",
        at(start),
        at(&end),
        UtcDateTime::new(2026, 12, 3, 8, 0, 0).unwrap(),
    )
}

/// Yahoo files a new calendar under a number (YAHOO-21), lists only the events near today
/// (YAHOO-20) and refuses a `UID` holding `:` (YAHOO-17). The calendar is found, every event is
/// synced, from 1950 to 2150, and the refused event is the object's refusal.
#[tokio::test]
async fn yahoo_calendars_are_found_read_whole_and_refuse_by_object() {
    let Some(credentials) = yahoo() else {
        eprintln!("skipping: HREF_YAHOO_* is unset");
        return;
    };
    let ua = engine_http::test_server::user_agent();
    let provider = CalDavProvider::connect(CalDavConfig::new(
        "https://caldav.calendar.yahoo.com/",
        credentials.clone(),
        ua,
    ))
    .await
    .expect("connect");
    let name = format!("cloud quirks live {}", tag());
    let calendar = provider
        .create_calendar(&account(), &NewCalendar::new(name.as_str()))
        .await
        .expect("the calendar is found where Yahoo filed it");
    assert_eq!(calendar.name, name);
    let id = calendar.id.clone();
    let url = format!("https://caldav.calendar.yahoo.com{}", id.as_str());
    let outcome = async {
        for (uid, start) in [
            ("quirk-1950", "1950-01-05T09:00:00"),
            ("quirk-now", "2026-12-20T09:00:00"),
            ("quirk-2150", "2150-01-05T09:00:00"),
        ] {
            provider
                .create_event(&account(), &draft(&id, uid, start))
                .await
                .unwrap_or_else(|err| panic!("create {uid}: {err}"));
        }
        let refused = provider
            .create_event(
                &account(),
                &draft(&id, "quirk:refused", "2026-12-21T09:00:00"),
            )
            .await
            .expect_err("Yahoo refuses a UID with a colon");
        assert!(refused.is_item_unavailable(), "{refused}");
        let whole = Horizon::new(
            "2026-11-01T00:00:00Z".parse().unwrap(),
            "2027-01-01T00:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let synced = provider
            .sync_events(&account(), &id, None, whole)
            .await
            .expect("a pass");
        let SyncUpdate::Snapshot { objects, .. } = synced.update else {
            panic!("a first pass is a snapshot");
        };
        let mut uids: Vec<String> = objects
            .iter()
            .map(|event: &Event| event.uid.as_str().to_owned())
            .collect();
        uids.sort();
        assert_eq!(uids, ["quirk-1950", "quirk-2150", "quirk-now"]);
    };
    let result = AssertUnwindSafe(outcome).catch_unwind().await;
    assert_eq!(raw(&credentials, "DELETE", &url).await / 100, 2, "dropped");
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

/// Yahoo answers a create of a card bearing only the name of another with `204`, and keeps
/// nothing (YAHOO-19): the second create is the object's refusal, never a success.
#[tokio::test]
async fn yahoo_contacts_refuse_a_twin_the_server_folded() {
    let Some(credentials) = yahoo() else {
        eprintln!("skipping: HREF_YAHOO_* is unset");
        return;
    };
    let user = env("HREF_YAHOO_USER").unwrap();
    let book = format!("/dav/{user}/Contacts/");
    let provider = CardDavProvider::connect(
        CardDavConfig::new(
            "https://carddav.address.yahoo.com/",
            credentials.clone(),
            engine_http::test_server::user_agent(),
        )
        .with_address_book(book.as_str()),
    )
    .await
    .expect("connect");
    let name = format!("Twin {}", tag());
    let card = |uid: &str| {
        let destination = provider
            .contact_destination()
            .expect("writable")
            .address_book;
        let mut card = ContactCard::new(
            ContactId::try_from("ignored-on-create").unwrap(),
            Memberships::of_one(destination.clone()),
        );
        card.uid = Some(Uid::new(uid).unwrap());
        // A name in parts and nothing else: Yahoo refuses a card without `N` or an email
        // (YAHOO-22), and folds one bearing only the name of another.
        card.name = Some(ContactName {
            full: Some(name.clone()),
            components: vec![
                NameComponent::new(NameComponentKind::Given, "Twin"),
                NameComponent::new(NameComponentKind::Surname, name.trim_start_matches("Twin ")),
            ],
            ..ContactName::default()
        });
        ContactDraft {
            address_book: destination,
            card,
        }
    };
    let first = provider
        .create_contact(&account(), &card(&format!("{name}-a").replace(' ', "-")))
        .await
        .expect("the first is stored");
    let second = provider
        .create_contact(&account(), &card(&format!("{name}-b").replace(' ', "-")))
        .await;
    let url = format!(
        "https://carddav.address.yahoo.com{}",
        first.contact.as_str()
    );
    assert_eq!(
        raw(&credentials, "DELETE", &url).await / 100,
        2,
        "cleaned up"
    );
    let refused = second.expect_err("the twin was folded, not stored");
    assert!(refused.is_item_unavailable(), "{refused}");
}

/// Google names a card by an id of its own and says so in `Location` (GOOGLE-4): the receipt
/// carries that id, a sync lists the card under it, and a create sent again lands on the same card.
#[tokio::test]
async fn google_contacts_are_keyed_by_the_id_google_gives() {
    let (Some(user), Some(token)) = (env("HREF_GOOGLE_USER"), env("HREF_GOOGLE_TOKEN")) else {
        eprintln!("skipping: HREF_GOOGLE_* is unset");
        return;
    };
    let credentials = Credentials::Bearer(token);
    let base = format!("https://www.googleapis.com/carddav/v1/principals/{user}/");
    let book = format!("/carddav/v1/principals/{user}/lists/default/");
    let provider = CardDavProvider::connect(
        CardDavConfig::new(
            base.as_str(),
            credentials.clone(),
            engine_http::test_server::user_agent(),
        )
        .with_address_book(book.as_str()),
    )
    .await
    .expect("connect");
    let destination = provider
        .contact_destination()
        .expect("writable")
        .address_book;
    let mut card = ContactCard::new(
        ContactId::try_from("ignored-on-create").unwrap(),
        Memberships::of_one(destination.clone()),
    );
    let uid = format!("cloud-quirks-{}@example.com", tag());
    card.uid = Some(Uid::new(uid.as_str()).unwrap());
    card.name = Some(ContactName {
        full: Some("Cloud Quirks".to_owned()),
        ..ContactName::default()
    });
    let draft = ContactDraft {
        address_book: destination,
        card,
    };
    let first = provider
        .create_contact(&account(), &draft)
        .await
        .expect("created");
    let id = first.contact.as_str().to_owned();
    let outcome = async {
        assert!(
            !std::path::Path::new(&id)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("vcf"))
                && id.starts_with(book.as_str()),
            "Google's own id: {id}"
        );
        let again = provider
            .create_contact(&account(), &draft)
            .await
            .expect("a create sent again lands on the card");
        assert_eq!(again.contact.as_str(), id);
        let ContactSourceSync::Available { sync, .. } = provider
            .sync_contacts(&account(), None)
            .await
            .expect("a pass")
        else {
            panic!("available");
        };
        let SyncUpdate::Snapshot { present, .. } = sync.update else {
            panic!("a first pass is a snapshot");
        };
        assert!(
            present.iter().any(|key| key.as_str() == id),
            "listed under the receipt's id"
        );
    };
    let result = AssertUnwindSafe(outcome).catch_unwind().await;
    let url = format!("https://www.googleapis.com{id}");
    assert_eq!(
        raw(&credentials, "DELETE", &url).await / 100,
        2,
        "cleaned up"
    );
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
