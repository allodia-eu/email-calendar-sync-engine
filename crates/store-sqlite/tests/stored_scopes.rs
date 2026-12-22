//! The bytes a sync scope is stored under, and the cursor beside them.
//!
//! A scope's stored key is the JSON of its [`SyncScope`], and it is the primary key its cursor is
//! found by. A key that changes by one byte is a scope the store has never seen: the account is
//! fetched again from the start, and the old rows stay behind. `tests/fixtures/stored_scopes.jsonl`
//! holds the bytes of every shape the adapters construct, and these tests hold the store to them.

use core::time::Duration;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use engine_core::{
    ids::{AccountId, AddressBookId, CalendarId, DavCollectionId, MailboxId, ProviderKey},
    sync::{
        JmapDataType, Keyed, MailboxWindows, NoPatch, StampedCursor, SyncObject, SyncScope,
        SyncState, SyncUpdate, SyncWindow,
    },
};
use engine_store::{ApplyBatch, DerivedWrite, LeaseRequest, ManualClock, Store, WorkerId};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use store_sqlite::SqliteStore;

/// One `sync_scope` row as stored. JSON escaping is exact, so each string is the column's bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    scope_key: String,
    account: String,
    cursor: String,
}

#[derive(Serialize, Deserialize)]
struct Object {
    key: ProviderKey,
}

impl Keyed for Object {
    fn provider_key(&self) -> &ProviderKey {
        &self.key
    }
}

impl SyncObject for Object {
    type Patch = NoPatch;
}

/// The name of a scope's shape. No wildcard arm: a shape added to [`SyncScope`] does not compile
/// here until it is named, and [`every_shape_has_a_recorded_row`] then asks for its row.
fn shape(scope: &SyncScope) -> &'static str {
    match scope {
        SyncScope::JmapType { data_type, .. } => match data_type {
            JmapDataType::Email => "JmapType Email",
            JmapDataType::Mailbox => "JmapType Mailbox",
            JmapDataType::Calendar => "JmapType Calendar",
            JmapDataType::CalendarEvent => "JmapType CalendarEvent",
            JmapDataType::AddressBook => "JmapType AddressBook",
            JmapDataType::ContactCard => "JmapType ContactCard",
            // No adapter constructs a scope of any other type.
            _ => "JmapType of a type nothing syncs",
        },
        SyncScope::ImapMailboxList { .. } => "ImapMailboxList",
        SyncScope::ImapMailbox { .. } => "ImapMailbox",
        SyncScope::DavCollectionList { .. } => "DavCollectionList",
        SyncScope::DavCollection { .. } => "DavCollection",
        SyncScope::GraphFolderList { .. } => "GraphFolderList",
        SyncScope::GraphFolder { .. } => "GraphFolder",
        SyncScope::GraphCalendarList { .. } => "GraphCalendarList",
        SyncScope::GraphCalendar { .. } => "GraphCalendar",
        SyncScope::GraphContactFolderList { .. } => "GraphContactFolderList",
        SyncScope::GraphContacts { .. } => "GraphContacts",
        SyncScope::GraphOrgContacts { .. } => "GraphOrgContacts",
        SyncScope::GraphDirectoryUsers { .. } => "GraphDirectoryUsers",
        SyncScope::GmailMessages { .. } => "GmailMessages",
        SyncScope::GmailLabelList { .. } => "GmailLabelList",
        SyncScope::GoogleCalendarList { .. } => "GoogleCalendarList",
        SyncScope::GoogleCalendar { .. } => "GoogleCalendar",
        SyncScope::GoogleContactSourceList { .. } => "GoogleContactSourceList",
        SyncScope::GoogleContacts { .. } => "GoogleContacts",
        SyncScope::GoogleOtherContacts { .. } => "GoogleOtherContacts",
        SyncScope::GoogleDirectoryPeople { .. } => "GoogleDirectoryPeople",
        SyncScope::GoogleContactGroups { .. } => "GoogleContactGroups",
        SyncScope::CardDavAddressBookList { .. } => "CardDavAddressBookList",
        SyncScope::CardDavAddressBook { .. } => "CardDavAddressBook",
    }
}

/// How many names [`shape`] gives to scopes an adapter constructs: six JMAP types and the
/// twenty-three other variants.
const SHAPES: usize = 29;

fn account(id: &str) -> AccountId {
    AccountId::try_from(id).expect("account id")
}

fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).expect("mailbox id")
}

fn calendar(id: &str) -> CalendarId {
    CalendarId::try_from(id).expect("calendar id")
}

fn address_book(id: &str) -> AddressBookId {
    AddressBookId::try_from(id).expect("address book id")
}

fn since(date: &str) -> SyncWindow {
    SyncWindow::since(date.parse().expect("date"))
}

/// Mail on JMAP, IMAP, Graph and Gmail. Email cursors are stored as the sync layer stores them:
/// bare over the whole history, and stamped with the depth they cover otherwise.
fn mail_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |id: &str, data_type| SyncScope::JmapType {
        account: account(id),
        data_type,
    };
    let imap = |id: &str| SyncScope::ImapMailbox {
        account: account("imap"),
        mailbox: mailbox(id),
    };
    let folder = "AAMkAGI2TGuLAAA=";
    let covered = MailboxWindows::new(since("2026-04-01"))
        .deepen(mailbox("Sent\\Old"), since("2020-01-01"))
        .deepen(mailbox("Archive"), SyncWindow::full());
    vec![
        (
            jmap("jmap", JmapDataType::Mailbox),
            SyncState::new("sabcdq"),
        ),
        (jmap("jmap", JmapDataType::Email), SyncState::new("sabcdr")),
        (
            jmap("jmap-window", JmapDataType::Email),
            StampedCursor::new(SyncState::new("sabcds"), covered.clone()).to_state(),
        ),
        (
            jmap("jmap-widening", JmapDataType::Email),
            StampedCursor::new(SyncState::new("sabcdt"), covered)
                .widening_to(
                    MailboxWindows::new(since("2025-04-01"))
                        .deepen(mailbox("Archive"), SyncWindow::full())
                        .deepen(mailbox("Sent\\Old"), since("2020-01-01")),
                )
                .band_begun()
                .to_state(),
        ),
        (
            SyncScope::ImapMailboxList {
                account: account("imap"),
            },
            SyncState::new("imap-folders"),
        ),
        (
            imap("INBOX"),
            SyncState::new("v1782900000;n4392;g1;m715194045007;r"),
        ),
        // A first sync that has not reached the bottom, in a folder whose name JSON escapes.
        (
            imap("Projets/Été \"2026\"\\Überblick"),
            SyncState::new("v1782900001;n900;g1;b450"),
        ),
        (
            SyncScope::GraphFolderList {
                account: account("graph"),
            },
            SyncState::new("graph-folders"),
        ),
        (
            SyncScope::GraphFolder {
                account: account("graph"),
                folder: mailbox(folder),
            },
            SyncState::new(format!(
                "https://graph.microsoft.com/v1.0/me/mailFolders('{folder}')/messages/delta\
                 ?$deltatoken=bWFpbA"
            )),
        ),
        (
            SyncScope::GmailLabelList {
                account: account("gmail"),
            },
            SyncState::new("gmail-labels"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail"),
            },
            SyncState::new("987654"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail-backfill"),
            },
            SyncState::new("backfill;h=987654;l=INBOX;p=09876543210987654321"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail-over-imap"),
            },
            SyncState::new("imap;a=1.4392.715194.4100;s=2.12.715001.3;t=-"),
        ),
    ]
}

/// Calendars on JMAP, CalDAV, Graph and Google.
fn calendar_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |data_type| SyncScope::JmapType {
        account: account("jmap"),
        data_type,
    };
    let collection = |href: &str| SyncScope::DavCollection {
        account: account("dav"),
        collection: DavCollectionId::try_from(href).expect("collection id"),
    };
    let graph = "AAMkAGI2TGuLCAL=";
    vec![
        (jmap(JmapDataType::Calendar), SyncState::new("sabcdu")),
        (jmap(JmapDataType::CalendarEvent), SyncState::new("sabcdv")),
        (
            SyncScope::DavCollectionList {
                account: account("dav"),
            },
            SyncState::new("caldav-calendar-list"),
        ),
        (
            collection("/dav/cal/alice@test.local/default/"),
            SyncState::new("dav1:urn:stalwart:davsync:16"),
        ),
        // A server without sync-tokens, and a path that keeps its percent-encoding.
        (
            collection("/remote.php/dav/calendars/alice/%C3%A9quipe%20A/"),
            SyncState::new("dav1:ctag:\"3145\""),
        ),
        (
            SyncScope::GraphCalendarList {
                account: account("graph"),
            },
            SyncState::new("graph-calendars"),
        ),
        (
            SyncScope::GraphCalendar {
                account: account("graph"),
                calendar: calendar(graph),
            },
            SyncState::new(format!(
                "utc-series https://graph.microsoft.com/v1.0/me/calendars/{graph}/calendarView/\
                 delta?$deltatoken=Y2Fs"
            )),
        ),
        (
            SyncScope::GoogleCalendarList {
                account: account("google"),
            },
            SyncState::new("google-calendars"),
        ),
        (
            SyncScope::GoogleCalendar {
                account: account("google"),
                calendar: calendar("team@example.com"),
            },
            SyncState::new("v1;CPDAlvWDx70CEPDAlvWDx70CGAU="),
        ),
    ]
}

/// Contacts on JMAP, CardDAV, Graph and Google.
fn contact_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |data_type| SyncScope::JmapType {
        account: account("jmap"),
        data_type,
    };
    let graph = |id: &str| SyncScope::GraphContacts {
        account: account("graph"),
        address_book: address_book(id),
    };
    let link = |path: &str| {
        SyncState::new(format!(
            "https://graph.microsoft.com/v1.0/{path}/delta?$deltatoken=Y29u"
        ))
    };
    let google = || account("google");
    vec![
        (jmap(JmapDataType::AddressBook), SyncState::new("sabcdw")),
        (jmap(JmapDataType::ContactCard), SyncState::new("sabcdx")),
        (
            SyncScope::CardDavAddressBookList {
                account: account("dav"),
            },
            SyncState::new("carddav-address-book-list"),
        ),
        (
            SyncScope::CardDavAddressBook {
                account: account("dav"),
                address_book: address_book("/dav/card/alice@test.local/default/"),
            },
            SyncState::new("dav1:urn:stalwart:davsync:17"),
        ),
        (
            SyncScope::GraphContactFolderList {
                account: account("graph"),
            },
            SyncState::new("graph-contact-folders"),
        ),
        (graph("graph-personal-root"), link("me/contacts")),
        (
            graph("AAMkAGI2TGuLCON="),
            link("me/contactFolders/AAMkAGI2TGuLCON=/contacts"),
        ),
        (
            SyncScope::GraphOrgContacts {
                account: account("graph"),
            },
            link("contacts"),
        ),
        (
            SyncScope::GraphDirectoryUsers {
                account: account("graph"),
            },
            link("users"),
        ),
        (
            SyncScope::GoogleContactSourceList { account: google() },
            SyncState::new("google-contact-sources"),
        ),
        (
            SyncScope::GoogleContacts { account: google() },
            SyncState::new("EKDAlvWDx70C"),
        ),
        (
            SyncScope::GoogleOtherContacts { account: google() },
            SyncState::new("EKDAlvWDx70D"),
        ),
        (
            SyncScope::GoogleDirectoryPeople { account: google() },
            SyncState::new("EKDAlvWDx70E"),
        ),
        (
            SyncScope::GoogleContactGroups { account: google() },
            SyncState::new("google-groups-snapshot"),
        ),
    ]
}

fn scopes() -> Vec<(SyncScope, SyncState)> {
    let mut all = mail_scopes();
    all.extend(calendar_scopes());
    all.extend(contact_scopes());
    all
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stored_scopes.jsonl")
}

fn recorded() -> Vec<Row> {
    std::fs::read_to_string(fixture())
        .expect("fixture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect()
}

fn open(path: &Path) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().expect("instant"));
    SqliteStore::open(path, clock).expect("open")
}

fn request() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

/// Commits every scope's cursor through the store's own claim and apply, and reads the rows back
/// raw.
async fn written(path: &Path) -> Vec<Row> {
    let store = open(path);
    for (scope, cursor) in &scopes() {
        let claim = store
            .claim_sync_scope(scope.account().clone(), scope, request())
            .await
            .expect("claim");
        assert_eq!(claim.state, None, "{scope:?} is listed twice");
        let update = SyncUpdate::<Object>::delta(vec![], vec![]);
        let derived = DerivedWrite::empty();
        store
            .apply_sync_update(
                &claim.lease,
                ApplyBatch::new(&update, &derived, &[], cursor),
            )
            .await
            .expect("apply");
        store
            .release_sync_scope(claim.lease)
            .await
            .expect("release");
    }
    drop(store);
    Connection::open(path)
        .expect("raw open")
        .prepare("SELECT scope_key, account, cursor FROM sync_scope ORDER BY scope_key")
        .expect("prepare")
        .query_map([], |r| {
            Ok(Row {
                scope_key: r.get(0)?,
                account: r.get(1)?,
                cursor: r.get(2)?,
            })
        })
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[tokio::test]
async fn every_scope_is_stored_under_the_recorded_bytes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rows = written(&dir.path().join("store.db")).await;
    assert_eq!(rows, recorded());
}

/// The other direction: a store holding the recorded rows, written raw, hands every scope its
/// cursor back, so its next pass asks for changes and not for everything.
#[tokio::test]
async fn a_store_holding_the_recorded_rows_resumes_every_scope() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("store.db");
    drop(open(&path));
    let conn = Connection::open(&path).expect("raw open");
    for row in recorded() {
        conn.execute(
            "INSERT INTO sync_scope (scope_key, account, token, cursor) VALUES (?1, ?2, 1, ?3)",
            (row.scope_key, row.account, row.cursor),
        )
        .expect("insert");
    }
    drop(conn);

    let store = open(&path);
    for (scope, cursor) in scopes() {
        let claim = store
            .claim_sync_scope(scope.account().clone(), &scope, request())
            .await
            .expect("claim");
        assert_eq!(claim.state, Some(cursor), "{scope:?} starts over");
    }
}

#[test]
fn every_shape_has_a_recorded_row() {
    let shapes: BTreeSet<&str> = recorded()
        .iter()
        .map(|row| shape(&serde_json::from_str(&row.scope_key).expect("a scope")))
        .collect();
    assert_eq!(shapes.len(), SHAPES, "{shapes:?}");
}

#[tokio::test]
#[ignore = "writes tests/fixtures/stored_scopes.jsonl"]
async fn record_the_stored_scopes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut lines = String::new();
    for row in written(&dir.path().join("store.db")).await {
        lines.push_str(&serde_json::to_string(&row).expect("encode"));
        lines.push('\n');
    }
    std::fs::write(fixture(), lines).expect("write");
}
