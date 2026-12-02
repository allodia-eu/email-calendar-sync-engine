//! The edges of canonical ids: what a server lists that no probe produced, what an old host
//! passes in, and what a cursor from before the epoch means. Each test names the change that
//! turns it red.

use std::sync::Arc;

use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId},
    sync::{SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarSync, ContactSourceSync, ContactsProvider, IgnoreConnectSteps, ScopeSync,
};

use crate::{
    CalDavError, CalDavProvider, CardDavProvider,
    carddav_tests::{BOOKS, PRINCIPAL as CARD_PRINCIPAL},
    dav_ids::DavCalendarId,
    discovery::list_calendars,
    multiget::Multigets,
    sync::sync_events,
    test_support::{Replay, dav, ok, options},
};

/// One listed event: `href` as the server wrote it, its UID and its title.
fn entry(href: &str, uid: &str, title: &str) -> String {
    format!(
        "<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:getetag>\"e-{title}\"</D:getetag>\
         <C:calendar-data>BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\n\
         UID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T090000Z\r\n\
         DTEND:20260105T100000Z\r\nSUMMARY:{title}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n\
         </C:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
    )
}

fn listing(entries: &[String], token: &str) -> String {
    format!(
        "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">{}\
         <D:sync-token>{token}</D:sync-token></D:multistatus>",
        entries.concat()
    )
}

const COLLECTION: &str = "/c/";

fn calendar() -> DavCalendarId {
    DavCalendarId::from(dav(COLLECTION))
}

async fn read(body: &str) -> ScopeSync<Event> {
    let exec = Replay::new(vec![ok(body)]);
    sync_events(&exec, &Multigets::default(), &calendar(), None)
        .await
        .expect("sync")
}

fn objects(sync: &ScopeSync<Event>) -> Vec<&Event> {
    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    objects.iter().collect()
}

fn present(sync: &ScopeSync<Event>) -> Vec<&str> {
    let SyncUpdate::Snapshot { present, .. } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    present
        .iter()
        .map(engine_core::ids::ProviderKey::as_str)
        .collect()
}

/// A raw `é`, a `%` that starts no escape and a trailing `%` read as the bytes they are and are
/// written canonically: a request is always ASCII, which SabreDAV needs and Nextcloud's `400` on
/// a stray `%` asks for. Red when a listed href is kept as it came.
#[tokio::test]
async fn raw_and_malformed_bytes_become_canonical_ids() {
    let sync = read(&listing(
        &[
            entry("/c/café.ics", "a", "A"),
            entry("/c/a%zzb.ics", "b", "B"),
            entry("/c/100%.ics", "c", "C"),
        ],
        "t1",
    ))
    .await;
    let ids: Vec<&str> = objects(&sync)
        .iter()
        .map(|event| event.id.as_str())
        .collect();
    assert_eq!(ids, ["/c/caf%C3%A9.ics", "/c/a%25zzb.ics", "/c/100%25.ics"]);
}

/// Yahoo lists `%40` as `%2540` (YAHOO-8). The id is the listed form, which reads to `uid%40x`
/// and writes back unchanged, so a write's `400` retry (`double_encoding_tests`) still reaches the
/// resource. Red when the doubled escape is read twice.
#[tokio::test]
async fn a_doubly_encoded_listing_is_its_own_id() {
    let sync = read(&listing(
        &[entry(
            "/c/uid%2540example.invalid.ics",
            "uid@example.invalid",
            "Y",
        )],
        "t1",
    ))
    .await;
    assert_eq!(
        objects(&sync)[0].id.as_str(),
        "/c/uid%2540example.invalid.ics"
    );
}

/// A member whose href does not parse is not stored, and stays in `present` under the href as the
/// server wrote it, so a row stored under it survives the snapshot. Red when the carve-out is
/// dropped (the row would be tombstoned) or when the member is stored.
#[tokio::test]
async fn a_refused_member_is_kept_in_present_and_never_stored() {
    let sync = read(&listing(
        &[
            entry("/c/good.ics", "good", "Good"),
            entry("/c/../bad.ics", "bad", "Bad"),
        ],
        "t1",
    ))
    .await;
    let ids: Vec<&str> = objects(&sync)
        .iter()
        .map(|event| event.id.as_str())
        .collect();
    assert_eq!(ids, ["/c/good.ics"], "the refused member is not stored");
    assert_eq!(present(&sync), ["/c/../bad.ics", "/c/good.ics"]);
}

/// A report that lists one id under two raw spellings keeps the first: the store holds one row
/// per id. Red when both are returned.
#[tokio::test]
async fn two_spellings_of_one_id_keep_the_first() {
    let sync = read(&listing(
        &[
            entry("/c/a+b.ics", "ab", "First"),
            entry("/c/a%2bb.ics", "ab", "Second"),
        ],
        "t1",
    ))
    .await;
    let found = objects(&sync);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "First");
    assert_eq!(present(&sync), ["/c/a%2Bb.ics"]);
}

/// A cursor without the epoch is no cursor: the first request is a snapshot's (an empty token),
/// where `dav1:ctag:` is read as the CTag it holds. Red when the epoch is stripped after the CTag
/// test, which would take `ctag:c-1` for a CTag and `dav1:ctag:c-1` for a sync-token.
#[tokio::test]
async fn only_a_cursor_with_the_epoch_is_continued() {
    let exec = Replay::new(vec![ok(&listing(&[], "t2"))]);
    let stale = SyncState::new("ctag:c-1");
    let sync = sync_events(&exec, &Multigets::default(), &calendar(), Some(&stale))
        .await
        .unwrap();
    assert!(
        sync.is_snapshot(),
        "a cursor of an older rule is a snapshot"
    );
    {
        let reads = exec.reads();
        assert_eq!(reads[0].0, crate::transport::DavMethod::Report);
        assert!(
            reads[0].3.contains("<d:sync-token></d:sync-token>"),
            "{}",
            reads[0].3
        );
    }
    assert_eq!(sync.next_cursor.as_str(), "dav1:t2");

    let exec = Replay::new(vec![ok(
        "<D:multistatus xmlns:D=\"DAV:\" xmlns:CS=\"http://calendarserver.org/ns/\"><D:response>\
         <D:href>/c/</D:href><D:propstat><D:prop><CS:getctag>c-1</CS:getctag></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
    )]);
    let held = SyncState::new("dav1:ctag:c-1");
    let sync = sync_events(&exec, &Multigets::default(), &calendar(), Some(&held))
        .await
        .unwrap();
    assert!(!sync.is_snapshot(), "an unmoved CTag is an empty delta");
    assert_eq!(exec.reads()[0].0, crate::transport::DavMethod::Propfind);
    assert_eq!(sync.next_cursor.as_str(), "dav1:ctag:c-1");
}

/// The healing snapshot a cursor of the old rule gets cannot be a part of the collection: one the
/// server cuts and gives no token to continue from fails the pass, with nothing applied. Red when
/// the short listing is returned as the whole.
#[tokio::test]
async fn a_snapshot_that_cannot_be_continued_fails_the_pass() {
    let cut = "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\
        <D:response><D:href>/c/</D:href><D:status>HTTP/1.1 507 Insufficient Storage</D:status>\
        </D:response></D:multistatus>";
    let exec = Replay::new(vec![ok(cut)]);
    let stale = SyncState::new("urn:stalwart:davsync:1");
    let err = sync_events(&exec, &Multigets::default(), &calendar(), Some(&stale))
        .await
        .unwrap_err();
    assert!(matches!(err, CalDavError::Incomplete(_)), "{err:?}");
}

/// An address book told a cursor of the old rule reports it was recovered from, and reads a
/// snapshot. Red when the epoch is not stripped, or recovery is not reported.
#[tokio::test]
async fn an_address_book_reads_an_old_cursor_as_a_recovered_snapshot() {
    let replay = Arc::new(Replay::new(vec![
        ok(CARD_PRINCIPAL),
        options(Some("1, 3, addressbook")),
        ok(BOOKS),
        ok("<D:multistatus xmlns:D=\"DAV:\"><D:sync-token>t-9</D:sync-token></D:multistatus>"),
    ]));
    let provider = CardDavProvider::with_executor(
        Box::new(replay.clone()),
        "/.well-known/carddav",
        "default",
        &IgnoreConnectSteps,
    )
    .await
    .unwrap();
    let result = provider
        .sync_contacts(&account(), Some(&SyncState::new("t-1")))
        .await
        .unwrap();
    let ContactSourceSync::Available {
        sync,
        cursor_recovered,
    } = result
    else {
        panic!("available");
    };
    assert!(cursor_recovered);
    assert!(matches!(sync.update, SyncUpdate::Snapshot { .. }));
    assert_eq!(sync.next_cursor.as_str(), "dav1:t-9");
    assert!(
        replay
            .reads()
            .last()
            .unwrap()
            .3
            .contains("<d:sync-token></d:sync-token>")
    );
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

const HOME_LIST: &str = "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\
    <D:response><D:href>https://p01-caldav.example.net:443/1234/calendars/work/</D:href>\
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype>\
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\
    <D:response><D:href>https://shard.example.org:443/1234/calendars/shared/</D:href>\
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype>\
    </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>";

/// iCloud-shaped hrefs: a collection on the home's own origin is a path (the port dropped with
/// the origin); one on another host stays absolute, its default port dropped. Red when the home
/// is taken from the configured server, or an absolute href is kept as listed.
#[tokio::test]
async fn an_absolute_collection_is_a_path_on_the_home_and_absolute_elsewhere() {
    let exec = Replay::new(vec![ok(HOME_LIST)]).with_home("https://p01-caldav.example.net/");
    let listed = list_calendars(&exec, "/1234/calendars/").await.unwrap();
    let ids: Vec<&str> = listed
        .iter()
        .map(|(calendar, ..)| calendar.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "/1234/calendars/work/",
            "https://shard.example.org/1234/calendars/shared/"
        ]
    );
}

/// An id is read against the home the connection settled on, never the server it was configured
/// with: a connect that is redirected to a shard names its calendars as a direct connect does.
/// Red when the context is taken from the configured base URL.
#[tokio::test]
async fn redirect_then_settle_gives_the_ids_of_a_direct_connect() {
    use crate::{
        CalDavConfig, Credentials,
        test_support::{mock_server_capturing, multistatus, options_response},
    };
    let listing = multistatus(
        "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\
         <D:response><D:href>/123/calendars/work/</D:href><D:propstat><D:prop>\
         <D:resourcetype><D:collection/><C:calendar/></D:resourcetype></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
    );
    let naming = |home: &str| {
        multistatus(&format!(
            "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:response>\
             <D:href>/</D:href><D:propstat><D:prop><C:calendar-home-set><D:href>{home}</D:href>\
             </C:calendar-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>\
             </D:response></D:multistatus>"
        ))
    };
    let credentials = || Credentials::Basic {
        username: "alice".to_owned(),
        password: "secret".to_owned(),
    };
    let ids = async |base: String| {
        let provider = CalDavProvider::connect(CalDavConfig::new(
            base,
            credentials(),
            engine_http::test_server::user_agent(),
        ))
        .await
        .expect("connect");
        let listed = provider
            .sync_calendars(&account(), None)
            .await
            .expect("calendars");
        let SyncUpdate::Snapshot { objects, .. } = listed.sync.update else {
            panic!("a snapshot");
        };
        objects
            .iter()
            .map(|calendar| calendar.id.as_str().to_owned())
            .collect::<Vec<_>>()
    };

    // Redirected: the configured server names a home on another origin.
    let shard = mock_server_capturing(vec![
        multistatus("<D:multistatus xmlns:D=\"DAV:\"/>"),
        options_response("1, calendar-access"),
        listing.clone(),
    ])
    .0;
    let front = mock_server_capturing(vec![naming(&format!("{shard}/123/calendars/"))]).0;
    let redirected = ids(front).await;

    // Direct: the server the home is on is the one configured.
    let direct_server = mock_server_capturing(vec![
        naming("/123/calendars/"),
        multistatus("<D:multistatus xmlns:D=\"DAV:\"/>"),
        options_response("1, calendar-access"),
        listing,
    ])
    .0;
    let direct = ids(direct_server).await;

    assert_eq!(direct, ["/123/calendars/work/"]);
    assert_eq!(redirected, direct);
}

/// A principal, and the owner cache, are one entry across two spellings of one principal. Red when
/// the cache is keyed on the raw URL.
#[tokio::test]
async fn an_owner_is_one_cache_entry_across_spellings() {
    let dave = "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\
        <d:response><d:href>/p/</d:href><d:propstat><d:prop><c:calendar-user-address-set>\
        <d:href>mailto:dave@example.test</d:href></c:calendar-user-address-set></d:prop>\
        <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
    let exec = Replay::new(vec![ok(dave)]);
    let owners = crate::owners::Owners::default();
    let me = Some("https://dav.example.test/principals/alice/");
    for owner in [
        "https://dav.example.test/principals/dave%40example.test/",
        "https://dav.example.test/principals/dave@example.test",
    ] {
        assert_eq!(
            owners
                .address_of(&exec, Some(owner), me)
                .await
                .unwrap()
                .as_deref(),
            Some("dave@example.test")
        );
    }
    assert_eq!(exec.reads().len(), 1);
}

/// An id a host stored in an old spelling is sent canonical by an RSVP too (a patch, a put and a
/// delete are covered beside the writes). Red when the incoming id is sent as given.
#[tokio::test]
async fn an_rsvp_for_an_old_spelling_is_sent_canonical() {
    use engine_core::{
        ids::EventId,
        raw::RawIcal,
        version::{ETag, RevisionTokens},
    };
    use engine_provider::{EventRsvp, RsvpResponse};

    let ical = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\n\
        UID:meeting-7@test.local\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T090000Z\r\n\
        DTEND:20260105T100000Z\r\nORGANIZER:mailto:boss@test.local\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@test.local\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let id =
        EventId::try_from("/dav/cal/alice%40test.local/default/meeting-7@test.local.ics").unwrap();
    let mut stored = engine_ical::parse_calendar_object(
        ical,
        id,
        CalendarId::try_from("/dav/cal/alice%40test.local/default/").unwrap(),
    )
    .unwrap();
    stored.raw_ical = Some(RawIcal::new(ical));
    stored.revisions = RevisionTokens::from_etag(ETag::new("\"v1\""));
    let exec = Replay::new(vec![crate::test_support::wrote(204, Some("\"v2\""))]);

    let receipt = crate::write::rsvp_event(
        &exec,
        &stored,
        &EventRsvp::to(&stored, "me@test.local", RsvpResponse::Accepted),
        false,
    )
    .await
    .unwrap();

    let canonical = "/dav/cal/alice@test.local/default/meeting-7@test.local.ics";
    assert_eq!(exec.writes()[0].href, canonical);
    assert_eq!(receipt.event.as_str(), canonical);
}

/// A multiget names each member once, in the spelling the report listed it under (the first, for
/// two raw spellings of one id); and Stalwart's habit of answering once per spelling asked lands
/// on one member, keyed canonically. Red when a member is asked for per spelling, or the answer
/// does not land on the canonical id.
#[tokio::test]
async fn a_multiget_names_each_member_once_in_one_spelling() {
    let bodiless = |href: &str| {
        format!(
            "<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:getetag>\"e\"</D:getetag>\
             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        )
    };
    let report = format!(
        "<D:multistatus xmlns:D=\"DAV:\">{}{}<D:sync-token>t1</D:sync-token></D:multistatus>",
        bodiless("/c/a+b.ics"),
        bodiless("/c/a%2bb.ics"),
    );
    let answer = listing(
        &[
            entry("/c/a+b.ics", "ab", "Body"),
            entry("/c/a%2Bb.ics", "ab", "Body"),
            entry("/c/a%2bb.ics", "ab", "Body"),
        ],
        "t1",
    );
    let exec = Replay::new(vec![ok(&report), ok(&answer)]);

    let sync = sync_events(&exec, &Multigets::default(), &calendar(), None)
        .await
        .unwrap();

    let reads = exec.reads();
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[1].3.matches("<d:href>").count(), 1, "{}", reads[1].3);
    assert!(
        reads[1].3.contains("<d:href>/c/a+b.ics</d:href>"),
        "as listed"
    );
    let found = objects(&sync);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id.as_str(), "/c/a%2Bb.ics");
}

/// A server that matches the `<href>`s of a multiget by exact string answers the canonical
/// spelling `404` for an object it has just listed, and a snapshot would tombstone it. The
/// multiget is asked in the spelling the listing gave. Red when the body is canonical.
#[tokio::test]
async fn a_multiget_a_server_matches_by_exact_string_still_finds_the_member() {
    use async_trait::async_trait;

    use crate::{
        error::CalDavError,
        target::Target,
        transport::{DavExecutor, DavMethod, HttpResponse, WriteRequest},
    };

    /// Lists `/c/a+b.ics`, and answers a multiget only for exactly that string.
    struct Exact;

    #[async_trait]
    impl DavExecutor for Exact {
        async fn send(
            &self,
            _method: DavMethod,
            _target: Target<'_>,
            _depth: &str,
            body: String,
        ) -> Result<HttpResponse, CalDavError> {
            let listed = "<D:response><D:href>/c/a+b.ics</D:href><D:propstat><D:prop>\
                <D:getetag>\"e\"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status>\
                </D:propstat></D:response>";
            if !body.contains("multiget") {
                return Ok(ok(&format!(
                    "<D:multistatus xmlns:D=\"DAV:\">{listed}<D:sync-token>t</D:sync-token>\
                     </D:multistatus>"
                )));
            }
            if body.contains("<d:href>/c/a+b.ics</d:href>") {
                return Ok(ok(&listing(&[entry("/c/a+b.ics", "ab", "Found")], "t")));
            }
            Ok(ok(
                "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/c/a%2Bb.ics</D:href>\
                <D:status>HTTP/1.1 404 Not Found</D:status></D:response></D:multistatus>",
            ))
        }

        async fn send_write(&self, _request: WriteRequest) -> Result<HttpResponse, CalDavError> {
            unreachable!("a read")
        }
    }

    let sync = sync_events(&Exact, &Multigets::default(), &calendar(), None)
        .await
        .unwrap();

    let found = objects(&sync);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "Found");
    assert_eq!(present(&sync), ["/c/a%2Bb.ics"], "not tombstoned");
}
