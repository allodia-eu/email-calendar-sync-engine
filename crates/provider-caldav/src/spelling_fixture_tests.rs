//! One object, one id, whichever server listed it and however it was written.
//!
//! The fixtures (`tests/fixtures/spelling/`) are what Stalwart, SabreDAV, Nextcloud, Fastmail,
//! iCloud and Google each answered to a snapshot of a calendar and an address book holding six
//! names, `plus+eq=`, `at@colon:paren()`, `café`, `sp ace`, `pct%` and `q!$&'*,;`, written by
//! another client in the canonical spelling (Google's calendar without `sp ace`, which it stores
//! as `sp+ace` and never serves again). Each server lists them its own way (`README.md`). Each test
//! names the change that turns it red.

use std::sync::Arc;

use engine_core::{
    dav_href::DavHref,
    ids::{AccountId, CalendarId, Uid},
    sync::{SyncScope, SyncUpdate},
};
use engine_provider::{
    CalendarSync, ContactSourceSync, ContactsProvider, IgnoreConnectSteps, ScopeSync,
};

use crate::{
    CalDavProvider, CardDavProvider,
    carddav_ops::new_card,
    carddav_tests::{BOOKS, PRINCIPAL as CARD_PRINCIPAL},
    test_support::{Replay, ok, options},
};

/// The six names, as UIDs.
const UIDS: [&str; 6] = [
    "plus+eq=",
    "at@colon:paren()",
    "café",
    "sp ace",
    "pct%",
    "q!$&'*,;",
];

/// The id the engine names each of them by: the canonical spelling.
const NAMES: [&str; 6] = [
    "plus%2Beq%3D",
    "at@colon:paren()",
    "caf%C3%A9",
    "sp%20ace",
    "pct%25",
    "q%21%24%26%27%2A%2C%3B",
];

/// The canonical name of `uid`, one of [`UIDS`].
fn name_of(uid: &str) -> &'static str {
    NAMES[UIDS
        .iter()
        .position(|known| *known == uid)
        .expect("one of the six")]
}

/// One server's capture.
pub(crate) struct Capture {
    /// The collection, as that server lists it.
    pub(crate) collection: &'static str,
    /// The collection, as the engine names it.
    pub(crate) canonical: &'static str,
    pub(crate) sync: &'static str,
    /// The multiget answer that fills a sync answer without bodies (iCloud, Google).
    pub(crate) multiget: Option<&'static str>,
    pub(crate) removed: &'static str,
    /// The UIDs the collection holds.
    pub(crate) uids: &'static [&'static str],
    /// The UID of the object the second fixture's delta removes.
    pub(crate) removed_uid: &'static str,
}

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("../tests/fixtures/spelling/", $name))
    };
}

pub(crate) const STALWART_CAL: Capture = Capture {
    collection: "/dav/cal/carol%40test.local/hrefspelling/",
    canonical: "/dav/cal/carol@test.local/hrefspelling/",
    sync: fixture!("stalwart-cal-sync-initial.xml"),
    multiget: None,
    removed: fixture!("stalwart-cal-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};
pub(crate) const SABREDAV_CAL: Capture = Capture {
    collection: "/calendars/alice@test.local/hrefspelling/",
    canonical: "/calendars/alice@test.local/hrefspelling/",
    sync: fixture!("sabredav-cal-sync-initial.xml"),
    multiget: None,
    removed: fixture!("sabredav-cal-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};
pub(crate) const NEXTCLOUD_CAL: Capture = Capture {
    collection: "/remote.php/dav/calendars/alice/hrefspelling/",
    canonical: "/remote.php/dav/calendars/alice/hrefspelling/",
    sync: fixture!("nextcloud-cal-sync-initial.xml"),
    multiget: None,
    removed: fixture!("nextcloud-cal-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};
pub(crate) const STALWART_CARD: Capture = Capture {
    collection: "/dav/card/carol%40test.local/hrefspelling/",
    canonical: "/dav/card/carol@test.local/hrefspelling/",
    sync: fixture!("stalwart-card-sync-initial.xml"),
    multiget: None,
    removed: fixture!("stalwart-card-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};
pub(crate) const SABREDAV_CARD: Capture = Capture {
    collection: "/addressbooks/alice@test.local/hrefspelling/",
    canonical: "/addressbooks/alice@test.local/hrefspelling/",
    sync: fixture!("sabredav-card-sync-initial.xml"),
    multiget: None,
    removed: fixture!("sabredav-card-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};
pub(crate) const NEXTCLOUD_CARD: Capture = Capture {
    collection: "/remote.php/dav/addressbooks/users/alice/hrefspelling/",
    canonical: "/remote.php/dav/addressbooks/users/alice/hrefspelling/",
    sync: fixture!("nextcloud-card-sync-initial.xml"),
    multiget: None,
    removed: fixture!("nextcloud-card-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};

pub(crate) const FASTMAIL_CAL: Capture = Capture {
    collection: "/dav/calendars/user/alice@example.com/hrefspelling/",
    canonical: "/dav/calendars/user/alice@example.com/hrefspelling/",
    sync: fixture!("fastmail-cal-sync-initial.xml"),
    multiget: None,
    removed: fixture!("fastmail-cal-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "plus+eq=",
};
pub(crate) const ICLOUD_CAL: Capture = Capture {
    collection: "/1234567890/calendars/hrefspelling/",
    canonical: "/1234567890/calendars/hrefspelling/",
    sync: fixture!("icloud-cal-sync-initial.xml"),
    multiget: Some(fixture!("icloud-cal-multiget-listed.xml")),
    removed: fixture!("icloud-cal-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "at@colon:paren()",
};
pub(crate) const GOOGLE_CAL: Capture = Capture {
    collection: "/caldav/v2/alice%40example.com/events/",
    canonical: "/caldav/v2/alice@example.com/events/",
    sync: fixture!("google-cal-sync-delta.xml"),
    multiget: Some(fixture!("google-cal-multiget-listed.xml")),
    removed: fixture!("google-cal-sync-removed.xml"),
    uids: &["plus+eq=", "at@colon:paren()", "café", "pct%", "q!$&'*,;"],
    removed_uid: "plus+eq=",
};
pub(crate) const FASTMAIL_CARD: Capture = Capture {
    collection: "/dav/addressbooks/user/alice@example.com/hrefspelling/",
    canonical: "/dav/addressbooks/user/alice@example.com/hrefspelling/",
    sync: fixture!("fastmail-card-sync-initial.xml"),
    multiget: None,
    removed: fixture!("fastmail-card-sync-removed.xml"),
    uids: &UIDS,
    removed_uid: "q!$&'*,;",
};

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

const PRINCIPAL: &str = include_str!("../tests/fixtures/principal.xml");

/// A CalDAV provider over `replay`, after the connect-time requests.
async fn calendars(replay: &Arc<Replay>) -> CalDavProvider {
    CalDavProvider::with_executor(
        Box::new(replay.clone()),
        "/.well-known/caldav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery")
}

/// A CardDAV provider bound to `book`.
async fn books(replay: &Arc<Replay>, book: &str) -> CardDavProvider {
    CardDavProvider::with_executor(
        Box::new(replay.clone()),
        "/.well-known/carddav",
        book,
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery")
}

fn calendar_replay(extra: &[&str]) -> Arc<Replay> {
    let mut responses = vec![ok(PRINCIPAL), options(Some("1, 3, calendar-access"))];
    responses.extend(extra.iter().map(|body| ok(body)));
    Arc::new(Replay::new(responses))
}

fn book_replay(extra: &[&str]) -> Arc<Replay> {
    let mut responses = vec![
        ok(CARD_PRINCIPAL),
        options(Some("1, 3, addressbook")),
        ok(BOOKS),
    ];
    responses.extend(extra.iter().map(|body| ok(body)));
    Arc::new(Replay::new(responses))
}

/// The ids and UIDs of a calendar snapshot.
async fn event_ids(
    provider: &CalDavProvider,
    collection: &str,
    cursor: Option<&str>,
) -> ScopeSync<engine_core::calendar::Event> {
    let cursor = cursor.map(engine_core::sync::SyncState::new);
    provider
        .sync_events(
            &account(),
            &CalendarId::try_from(collection).unwrap(),
            cursor.as_ref(),
            crate::test_support::whole(),
        )
        .await
        .expect("sync")
}

fn snapshot_events(sync: &ScopeSync<engine_core::calendar::Event>) -> Vec<(String, String)> {
    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    objects
        .iter()
        .map(|event| (event.uid.as_str().to_owned(), event.id.as_str().to_owned()))
        .collect()
}

/// What a first sync of `capture` reads, in order.
fn first_sync(capture: &Capture) -> Vec<&'static str> {
    [Some(capture.sync), capture.multiget]
        .into_iter()
        .flatten()
        .collect()
}

async fn listed_ids_are_canonical(capture: &Capture) {
    let replay = calendar_replay(&first_sync(capture));
    let provider = calendars(&replay).await;
    let synced = event_ids(&provider, capture.collection, None).await;
    let listed = snapshot_events(&synced);
    assert_eq!(listed.len(), capture.uids.len(), "{listed:?}");
    for uid in capture.uids {
        // (Stalwart stores the last UID with its `,` and `;` escaped, so the listing is matched
        // by id, which is what a host compares.)
        let id = format!("{}{}.ics", capture.canonical, name_of(uid));
        assert!(
            listed.iter().any(|(_, listed)| *listed == id),
            "{uid} is listed as {id}: {listed:?}"
        );
        // A create of the same UID names it by its hash, a name no server spells two ways.
        let minted = provider
            .event_href(
                &CalendarId::try_from(capture.collection).unwrap(),
                &Uid::new(*uid).unwrap(),
            )
            .unwrap();
        assert_eq!(
            minted.as_str(),
            format!(
                "{}{}.ics",
                capture.canonical,
                crate::href::hashed_name(uid.as_bytes())
            )
        );
    }
}

/// Red when a listed href is taken as it came: the id then differs by server.
#[tokio::test]
async fn stalwart_lists_one_id_per_event() {
    listed_ids_are_canonical(&STALWART_CAL).await;
}

#[tokio::test]
async fn sabredav_lists_one_id_per_event() {
    listed_ids_are_canonical(&SABREDAV_CAL).await;
}

#[tokio::test]
async fn nextcloud_lists_one_id_per_event() {
    listed_ids_are_canonical(&NEXTCLOUD_CAL).await;
}

#[tokio::test]
async fn fastmail_lists_one_id_per_event() {
    listed_ids_are_canonical(&FASTMAIL_CAL).await;
}

#[tokio::test]
async fn icloud_lists_one_id_per_event() {
    listed_ids_are_canonical(&ICLOUD_CAL).await;
}

#[tokio::test]
async fn google_lists_one_id_per_event() {
    listed_ids_are_canonical(&GOOGLE_CAL).await;
}

/// The delta's `404` names the object in the server's listing spelling (lower-case hex on SabreDAV
/// and Nextcloud, whatever the `DELETE` used); it removes exactly the row the snapshot stored.
/// Red when a removal is keyed on the href as listed.
async fn removal_hits_the_stored_row(capture: &Capture) {
    let mut answers = first_sync(capture);
    answers.push(capture.removed);
    let replay = calendar_replay(&answers);
    let provider = calendars(&replay).await;
    let first = event_ids(&provider, capture.collection, None).await;
    let stored = snapshot_events(&first)
        .into_iter()
        .find(|(_, id)| id.ends_with(&format!("/{}.ics", name_of(capture.removed_uid))))
        .expect("the object that is removed next")
        .1;
    let second = event_ids(
        &provider,
        capture.collection,
        Some(first.next_cursor.as_str()),
    )
    .await;
    let SyncUpdate::Delta {
        changed, removed, ..
    } = &second.update
    else {
        panic!("a held cursor reads a delta");
    };
    assert_eq!(changed.as_slice(), []);
    assert_eq!(
        removed
            .iter()
            .map(engine_core::ids::ProviderKey::as_str)
            .collect::<Vec<_>>(),
        [stored.as_str()]
    );
}

#[tokio::test]
async fn a_stalwart_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&STALWART_CAL).await;
}

#[tokio::test]
async fn a_sabredav_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&SABREDAV_CAL).await;
}

#[tokio::test]
async fn a_nextcloud_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&NEXTCLOUD_CAL).await;
}

#[tokio::test]
async fn a_fastmail_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&FASTMAIL_CAL).await;
}

#[tokio::test]
async fn an_icloud_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&ICLOUD_CAL).await;
}

#[tokio::test]
async fn a_google_removal_names_the_stored_row() {
    removal_hits_the_stored_row(&GOOGLE_CAL).await;
}

/// The same for an address book: each card is listed under its canonical id, a create of its
/// `UID` names it by its hash, and a `404` entry removes the stored row.
async fn cards_agree(capture: &Capture) {
    let mut answers = first_sync(capture);
    answers.push(capture.removed);
    let replay = book_replay(&answers);
    let provider = books(&replay, capture.collection).await;
    let ContactSourceSync::Available { sync: first, .. } =
        provider.sync_contacts(&account(), None).await.unwrap()
    else {
        panic!("available");
    };
    let SyncUpdate::Snapshot { objects, present } = &first.update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!(objects.len(), capture.uids.len());
    assert_eq!(present.len(), capture.uids.len());
    let collection = DavHref::collection(
        capture.canonical,
        &engine_core::dav_href::HrefContext::unbound(),
    )
    .unwrap();
    for uid in capture.uids {
        let name = name_of(uid);
        let card = objects
            .iter()
            .find(|card| card.uid.as_ref().map(Uid::as_str) == Some(uid))
            .unwrap_or_else(|| panic!("{uid} is listed"));
        assert_eq!(card.id.as_str(), format!("{}{name}.vcf", capture.canonical));
        // The name a create would give it.
        let draft = engine_core::contact::ContactDraft {
            address_book: engine_core::ids::AddressBookId::try_from(capture.collection).unwrap(),
            card: card.clone(),
        };
        let (_, bytes) = new_card(&draft);
        assert_eq!(
            DavHref::mint(&collection, &bytes, "vcf").as_str(),
            format!(
                "{}{}.vcf",
                capture.canonical,
                crate::href::hashed_name(uid.as_bytes())
            )
        );
    }
    let stored = objects
        .iter()
        .find(|card| card.uid.as_ref().map(Uid::as_str) == Some(capture.removed_uid))
        .unwrap()
        .id
        .as_str()
        .to_owned();
    let ContactSourceSync::Available { sync: second, .. } = provider
        .sync_contacts(&account(), Some(&first.next_cursor))
        .await
        .unwrap()
    else {
        panic!("available");
    };
    let SyncUpdate::Delta { removed, .. } = &second.update else {
        panic!("a held cursor reads a delta");
    };
    assert_eq!(
        removed
            .iter()
            .map(engine_core::ids::ProviderKey::as_str)
            .collect::<Vec<_>>(),
        [stored.as_str()]
    );
}

#[tokio::test]
async fn stalwart_address_book_ids_agree() {
    cards_agree(&STALWART_CARD).await;
}

#[tokio::test]
async fn sabredav_address_book_ids_agree() {
    cards_agree(&SABREDAV_CARD).await;
}

#[tokio::test]
async fn nextcloud_address_book_ids_agree() {
    cards_agree(&NEXTCLOUD_CARD).await;
}

#[tokio::test]
async fn fastmail_address_book_ids_agree() {
    cards_agree(&FASTMAIL_CARD).await;
}

/// The scope an event is stored under is keyed by the collection's canonical href too, so a host
/// that holds the id Stalwart lists and one that holds the minted one share a scope.
#[tokio::test]
async fn a_calendar_scope_is_keyed_by_the_canonical_collection() {
    let replay = calendar_replay(&[]);
    let provider = calendars(&replay).await;
    let scope = provider.event_scope(
        &account(),
        &CalendarId::try_from(STALWART_CAL.collection).unwrap(),
    );
    let SyncScope::DavCollection { collection, .. } = scope else {
        panic!("a DAV collection scope");
    };
    assert_eq!(collection.as_str(), STALWART_CAL.canonical);
}
