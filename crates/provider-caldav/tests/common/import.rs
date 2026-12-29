//! The live calendar import scenario, run against every harness server (Stalwart, SabreDAV,
//! Nextcloud): create a calendar, import into it, import again, meet a `UID` someone else
//! stored, and find it all through the target's own delta from the import cursor.
//!
//! What only a real server can answer, and why each step is here:
//!
//! - `MKCALENDAR` with a name, a description and a colour, and whether the server keeps them (the
//!   read-back is the receipt).
//! - Whether the importer's `PUT`, `calendar-query` and `PROPFIND` are shapes the server takes.
//! - **The `UID` lookup.** SabreDAV stores a second object with a `UID` it holds
//!   (`docs/spec-deviations.md`, SABREDAV-1), so on that server the lookup is the only thing
//!   between an import and a duplicate; [`a_uid_someone_else_stored_is_linked`] is the check that
//!   fails there without it.
//! - That the stored meeting carries `SCHEDULE-AGENT=CLIENT` on every party the server reads. That
//!   nobody is *told* is a separate live proof, with a control that is told
//!   (`tests/scheduling/import.rs`, Stalwart).

use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId, EventId, Uid},
    raw::RawIcal,
    sync::SyncUpdate,
    version::{ETag, RevisionTokens},
};
use engine_provider::{
    CalendarSync, CalendarWrites, EventWrite, NewCalendar, Provider,
    import::{EventImport, EventReplacement, ImportedEvent, ReplaceOutcome},
};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};

/// Where a harness server is and who signs in, for the one request the engine has no verb for:
/// removing the scratch calendar again.
pub(crate) struct DavServer {
    pub(crate) base: String,
    pub(crate) user: String,
    pub(crate) pass: String,
    /// Whether the server refuses a second object with a `UID` the calendar holds (Stalwart and
    /// Nextcloud do; SabreDAV stores it).
    pub(crate) refuses_second_uid: bool,
}

/// The name every scratch calendar this scenario makes is given, so a run interrupted before its
/// cleanup is swept by the next.
const SCRATCH: &str = "Import scratch (live suite)";

/// A recurring meeting with a moved occurrence: the override has parties of its own.
fn meeting(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Live suite//Import//EN\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;TZID=Europe/Amsterdam:20270104T100000\r\n\
         DTEND;TZID=Europe/Amsterdam:20270104T103000\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
         SUMMARY:Imported standup\r\n\
         ORGANIZER;CN=Organizer:mailto:organizer@example.com\r\n\
         ATTENDEE;CN=Guest;PARTSTAT=ACCEPTED;ROLE=REQ-PARTICIPANT:mailto:guest@example.com\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n\
         END:VEVENT\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID;TZID=Europe/Amsterdam:20270105T100000\r\n\
         DTSTART;TZID=Europe/Amsterdam:20270105T110000\r\n\
         DTEND;TZID=Europe/Amsterdam:20270105T113000\r\nSUMMARY:Imported standup (moved)\r\n\
         ORGANIZER;CN=Organizer:mailto:organizer@example.com\r\n\
         ATTENDEE;CN=Guest;PARTSTAT=TENTATIVE:mailto:guest@example.com\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// An all-day event with no parties.
fn holiday(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Live suite//Import//EN\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART;VALUE=DATE:20270301\r\nDTEND;VALUE=DATE:20270302\r\n\
         SUMMARY:Imported holiday\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// A task, which is not an event.
const TASK: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Live suite//Import//EN\r\n\
                    BEGIN:VTODO\r\nUID:live-import-task@example.com\r\n\
                    DTSTAMP:20260101T000000Z\r\nSUMMARY:Not an event\r\nEND:VTODO\r\n\
                    END:VCALENDAR\r\n";

/// The whole scenario: create, import, re-import, link, and read it back from the cursor.
pub(crate) async fn import_round_trip(
    provider: &CalDavProvider,
    account: &AccountId,
    server: &DavServer,
) {
    sweep(provider, account, server).await;
    let new = NewCalendar::new(SCRATCH)
        .with_description("Imported by the live suite")
        .with_color("#FF8800FF");
    let creator = provider
        .calendar_collections()
        .expect("CalDAV creates calendars");
    let calendar = creator
        .create_calendar(account, &new)
        .await
        .expect("MKCALENDAR");
    assert_eq!(calendar.name, SCRATCH);
    assert_eq!(
        calendar.description.as_deref(),
        Some("Imported by the live suite")
    );
    assert_eq!(calendar.color.as_deref(), Some("#FF8800FF"));
    assert!(calendar.access.may_write);

    let outcome = imports_into(provider, account, &calendar.id, server).await;
    remove(server, &calendar.id).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// Runs the import steps, catching a failure so the calendar is removed either way.
async fn imports_into(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    server: &DavServer,
) -> Result<(), Box<dyn std::any::Any + Send>> {
    use futures_util::FutureExt;
    std::panic::AssertUnwindSafe(steps(provider, account, calendar, server))
        .catch_unwind()
        .await
}

async fn steps(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    server: &DavServer,
) {
    // Every harness server is one where silence is known: Stalwart and Nextcloud advertise
    // scheduling (RFC 6638 §7.1), and the SabreDAV fixture's principal has no scheduling inbox or
    // outbox, so it has nothing to send with.
    let importer = provider
        .calendar_importer()
        .expect("CalDAV imports where the import is known to tell nobody");
    let limits = importer
        .calendar_import_limits(account, calendar)
        .await
        .expect("limits");
    assert!(
        limits.max_event_size().is_some(),
        "every harness states one"
    );
    let cursor = importer
        .import_cursor(account, calendar)
        .await
        .expect("cursor");

    let (standup, day) = (
        "live-import-standup@example.com",
        "live-import-holiday@example.com",
    );
    let batch = [
        EventImport::new(RawIcal::new(meeting(standup)), calendar.clone()),
        EventImport::new(RawIcal::new(holiday(day)), calendar.clone()),
        EventImport::new(RawIcal::new(TASK), calendar.clone()),
        EventImport::new(RawIcal::new(meeting(standup)), calendar.clone()),
    ];
    let answers = importer.import_events(account, &batch).await;
    assert_eq!(answers.len(), 4);
    let first = answers[0].as_ref().expect("the meeting is stored");
    assert!(!first.already_there);
    assert!(first.key.is_some(), "CalDAV names what it stored");
    assert!(
        !answers[1]
            .as_ref()
            .expect("the day is stored")
            .already_there
    );
    assert!(
        answers[2].as_ref().unwrap_err().is_item_unavailable(),
        "a task is not an event"
    );
    assert_eq!(
        answers[3].as_ref().expect("the second copy is linked"),
        &ImportedEvent::existing(first.key.clone()),
        "a UID the batch just stored is not stored twice"
    );

    let again = importer.import_events(account, &batch[..2]).await;
    for (answer, earlier) in again.iter().zip(&answers) {
        let answer = answer.as_ref().expect("a re-import is answered");
        assert!(answer.already_there, "a re-import stores nothing");
        assert_eq!(answer.key, earlier.as_ref().unwrap().key);
    }

    let foreign = a_uid_someone_else_stored_is_linked(provider, account, calendar, server).await;

    let delta = provider
        .sync_events(account, calendar, Some(&cursor), super::whole())
        .await
        .expect("the delta from the import cursor");
    let listed: Vec<Event> = match delta.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    };
    let uids: Vec<&str> = listed.iter().map(|event| event.uid.as_str()).collect();
    for uid in [standup, day, foreign.as_str()] {
        assert_eq!(
            uids.iter().filter(|listed| **listed == uid).count(),
            1,
            "{uid} once in the delta: {uids:?}"
        );
    }
    let stored = listed
        .iter()
        .find(|event| event.uid.as_str() == standup)
        .expect("the meeting");
    // The id the import answered is the id the target lists: what a host records is what it
    // will read back.
    for (answer, uid) in answers.iter().zip([standup, day]) {
        let listed_id = &listed
            .iter()
            .find(|event| event.uid.as_str() == uid)
            .expect("listed")
            .id;
        assert_eq!(
            answer.as_ref().unwrap().key.as_ref(),
            Some(listed_id),
            "{uid}"
        );
    }
    stored_as_sent(stored, &meeting(standup), calendar);
    a_deleted_object_is_stored_again(provider, account, calendar, server).await;
    a_changed_event_is_stored_over_its_copy(provider, account, calendar, server).await;
}

/// The importer's replacement: stored while the copy is at the version last seen, refused once it
/// is not, and refused where the copy was deleted. The parties are the harness's own.
async fn a_changed_event_is_stored_over_its_copy(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    server: &DavServer,
) {
    let source = meeting("live-import-replaced@example.com").replace("@example.com", "@test.local");
    let item = |text: &str| EventImport::new(RawIcal::new(text), calendar.clone());
    let importer = provider.calendar_importer().expect("CalDAV imports");
    let stored = importer.import_events(account, &[item(&source)]).await;
    let stored = stored[0].as_ref().expect("stored");
    let key = stored.key.clone().expect("named");
    let url = format!("{}{}", server.base, key.as_str());
    let replace = async |text: &str, seen: &RevisionTokens| {
        let copy = EventReplacement::new(item(text), key.clone(), seen.clone());
        let mut answers = importer.replace_events(account, &[copy]).await;
        answers.remove(0).expect("answered")
    };

    let renamed = source.replace("SUMMARY:Imported standup", "SUMMARY:Renamed standup");
    let ReplaceOutcome::Replaced(now) = replace(&renamed, &stored.revisions).await else {
        panic!("the copy is at the version the import answered");
    };
    assert!(now.etag.is_some(), "every harness names a new version");
    let read = reqwest::Client::new()
        .get(&url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("read the copy");
    let listed = read.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(now.etag.as_ref().map(ETag::as_str), Some(listed.as_str()));
    assert!(read.text().await.unwrap().contains("Renamed standup"));

    assert_eq!(
        replace(&source, &stored.revisions).await,
        ReplaceOutcome::Changed
    );
    // The same bytes again: Stalwart stores nothing and leaves the `ETag` out.
    assert!(matches!(
        replace(&renamed, &now).await,
        ReplaceOutcome::Replaced(_)
    ));
    let gone = reqwest::Client::new()
        .delete(&url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("another client deletes the copy");
    assert!(gone.status().is_success(), "{}", gone.status());
    assert_eq!(replace(&source, &now).await, ReplaceOutcome::Gone);
}

/// An object the provider stored and listed, deleted by another client: importing its event again
/// stores it, where an answer from the provider's own set would link to a dead address.
async fn a_deleted_object_is_stored_again(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    server: &DavServer,
) {
    let uid = "live-import-deleted@example.com";
    let importer = provider.calendar_importer().expect("CalDAV imports");
    let batch = [EventImport::new(
        RawIcal::new(holiday(uid)),
        calendar.clone(),
    )];
    let first = importer.import_events(account, &batch).await;
    let first = first[0].as_ref().expect("stored");
    assert!(!first.already_there, "{first:?}");
    let url = format!("{}{}", server.base, first.key.as_ref().unwrap().as_str());
    let gone = reqwest::Client::new()
        .delete(url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("another client deletes the event");
    assert!(gone.status().is_success(), "{}", gone.status());

    let again = importer.import_events(account, &batch).await;
    let again = again[0].as_ref().expect("stored again");
    assert!(
        !again.already_there,
        "a dead address is not linked: {again:?}"
    );
    let third = importer.import_events(account, &batch).await;
    assert!(third[0].as_ref().expect("linked").already_there);
}

/// Objects stored under another name with a `UID` the import then brings: linked to them, never
/// stored beside them. Returns the first `UID`.
///
/// The first is stored before the importing provider connects, so its listing holds it, on every
/// server. The second is stored after the listing: a server that refuses a second `UID` names the
/// holder and the import links to it; SabreDAV stores the duplicate, so the step is skipped there.
async fn a_uid_someone_else_stored_is_linked(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    server: &DavServer,
) -> String {
    let uid = "live-import-foreign@example.com";
    let elsewhere = another_client_stores(provider, account, calendar, uid).await;
    let fresh = CalDavProvider::connect(CalDavConfig::new(
        server.base.clone(),
        Credentials::Basic {
            username: server.user.clone(),
            password: server.pass.clone(),
        },
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("a provider that lists the calendar after the other client stored it");
    let linked = import_foreign(&fresh, account, calendar, uid).await;
    assert!(linked.already_there, "a held UID is linked: {linked:?}");
    assert_eq!(linked.key.as_ref(), Some(&elsewhere));

    if server.refuses_second_uid {
        let late = "live-import-foreign-late@example.com";
        let elsewhere = another_client_stores(provider, account, calendar, late).await;
        // `fresh` listed the calendar before this object existed.
        let linked = import_foreign(&fresh, account, calendar, late).await;
        assert!(
            linked.already_there,
            "the server's refusal is read: {linked:?}"
        );
        assert_eq!(linked.key.as_ref(), Some(&elsewhere));
    }
    uid.to_owned()
}

/// Stores an event under a name of its own, as another client does, and returns that name.
async fn another_client_stores(
    provider: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    uid: &str,
) -> EventId {
    let elsewhere =
        EventId::try_from(format!("{}someone-else-{uid}.ics", calendar.as_str()).as_str()).unwrap();
    provider
        .put_event(
            account,
            &EventWrite::creating(
                elsewhere.clone(),
                Uid::new(uid).unwrap(),
                RawIcal::new(holiday(uid)),
            ),
        )
        .await
        .expect("another client stores the event");
    elsewhere
}

async fn import_foreign(
    importing: &CalDavProvider,
    account: &AccountId,
    calendar: &CalendarId,
    uid: &str,
) -> ImportedEvent {
    let answers = importing
        .calendar_importer()
        .expect("CalDAV imports")
        .import_events(
            account,
            &[EventImport::new(
                RawIcal::new(holiday(uid)),
                calendar.clone(),
            )],
        )
        .await;
    answers.into_iter().next().unwrap().expect("answered")
}

/// The meeting as stored reads as the one sent, every party left to the client.
fn stored_as_sent(stored: &Event, sent: &str, calendar: &CalendarId) {
    let ical = stored
        .raw_ical
        .as_ref()
        .expect("raw")
        .as_str()
        .replace("\r\n ", "")
        .replace("\n ", "");
    let parties: Vec<&str> = ical
        .lines()
        .filter(|line| line.starts_with("ORGANIZER") || line.starts_with("ATTENDEE"))
        .collect();
    assert_eq!(
        parties.len(),
        4,
        "master and override, organizer and guest: {ical}"
    );
    assert!(
        parties
            .iter()
            .all(|line| line.to_ascii_uppercase().contains("SCHEDULE-AGENT=CLIENT")),
        "{parties:?}"
    );
    let original = engine_ical::parse_calendar_object(sent, stored.id.clone(), calendar.clone())
        .expect("the source parses");
    assert_eq!(stored.title, original.title);
    assert_eq!(stored.start, original.start);
    assert_eq!(stored.participants.len(), original.participants.len());
    assert_eq!(stored.recurrence, original.recurrence);
    assert_eq!(stored.alerts.len(), original.alerts.len());
}

/// Removes every scratch calendar an interrupted run left behind.
async fn sweep(provider: &CalDavProvider, account: &AccountId, server: &DavServer) {
    for calendar in super::calendars(provider, account).await {
        if calendar.name == SCRATCH {
            remove(server, &calendar.id).await;
        }
    }
}

/// `DELETE` of a calendar collection, which no engine verb does.
async fn remove(server: &DavServer, calendar: &CalendarId) {
    let url = format!("{}{}", server.base, calendar.as_str());
    let answer = reqwest::Client::new()
        .delete(url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("DELETE the scratch calendar");
    assert!(answer.status().is_success(), "{}", answer.status());
}
