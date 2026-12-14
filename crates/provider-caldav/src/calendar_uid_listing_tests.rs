//! The set of `UID`s a calendar holds, listed once: what an import asks per object after it. The
//! per-object lookup has its own tests (`calendar_import_tests`).

use std::sync::Arc;

use engine_provider::import::CalendarImporter;

use super::tests::{EVENT, HELD_HREF, NONE_HELD, PROPS, account, event, ours, target};
use crate::{
    CalDavProvider,
    import_limits::MAX_AGE,
    test_support::{Replay, ok, status, wrote},
    transport::DavMethod,
    uid_listing::{Held, Listings},
};

/// A `sync-collection` answer listing one member, with `data` as the property `prop` names.
pub(super) fn listing(href: &str, prop: &str, data: &str) -> String {
    format!(
        "<D:multistatus xmlns:D=\"DAV:\" xmlns:A=\"urn:ietf:params:xml:ns:caldav\" \
         xmlns:B=\"urn:ietf:params:xml:ns:carddav\"><D:response><D:href>{href}</D:href>\
         <D:propstat><D:prop><D:getetag>\"1\"</D:getetag>{data_prop}</D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\
         <D:sync-token>t1</D:sync-token></D:multistatus>",
        data_prop = if data.is_empty() {
            String::new()
        } else {
            format!("<{prop}><![CDATA[{data}]]></{prop}>")
        },
    )
}

const ONLY_UID: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:capture-1@example.com\r\n\
                        END:VEVENT\r\nEND:VCALENDAR\r\n";

async fn listed(after: Vec<crate::response::HttpResponse>) -> (CalDavProvider, Arc<Replay>) {
    let (mut provider, replay) = target(after).await;
    provider.uid_listings = Listings::default();
    (provider, replay)
}

fn reports(replay: &Replay) -> Vec<String> {
    replay
        .reads()
        .iter()
        .filter(|read| read.0 == DavMethod::Report)
        .map(|read| read.3.clone())
        .collect()
}

#[tokio::test]
async fn events_are_stored_after_one_listing_and_no_lookup() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, Some("\"e1\"")),
        wrote(201, Some("\"e2\"")),
    ])
    .await;
    let second = EVENT.replace("capture-1@", "capture-2@");

    for text in [EVENT, second.as_str()] {
        let answers = provider.import_events(&account(), &[event(text)]).await;
        assert!(!answers[0].as_ref().expect("stored").already_there);
    }

    let asked = reports(&replay);
    assert_eq!(asked.len(), 1, "one listing, no lookup per event");
    assert!(asked[0].contains("sync-collection"), "{}", asked[0]);
    assert!(asked[0].contains(r#"<c:prop name="UID"/>"#), "{}", asked[0]);
    assert_eq!(replay.writes().len(), 2);
}

#[tokio::test]
async fn a_uid_the_listing_holds_is_linked_with_no_request_and_no_write() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", ONLY_UID)),
        ok(PROPS),
    ])
    .await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    let held = answers[0].as_ref().expect("linked");
    assert!(held.already_there);
    assert_eq!(
        held.key.as_ref().map(engine_core::ids::EventId::as_str),
        Some(HELD_HREF)
    );
    assert!(replay.writes().is_empty());
    assert_eq!(reports(&replay).len(), 1);
    let checked = replay.reads();
    let check = checked.last().expect("the address was checked");
    assert_eq!(
        (check.0, check.1.as_str()),
        (DavMethod::Propfind, HELD_HREF)
    );
    assert_eq!(check.2, "0");
}

#[tokio::test]
async fn what_the_provider_stored_is_held_for_the_next_call() {
    let (provider, replay) =
        listed(vec![ok(PROPS), ok(NONE_HELD), wrote(201, None), ok(PROPS)]).await;

    provider.import_events(&account(), &[event(EVENT)]).await;
    let again = provider.import_events(&account(), &[event(EVENT)]).await;

    let held = again[0].as_ref().expect("linked");
    assert!(held.already_there);
    assert_eq!(held.key, Some(ours()));
    assert_eq!(replay.writes().len(), 1, "stored once");
}

#[tokio::test]
async fn a_member_listed_without_its_data_leaves_the_lookup_to_each_object() {
    // iCloud answers a `sync-collection` with `getetag` only: no `UID` held is not known.
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", "")),
        ok(NONE_HELD),
        wrote(201, None),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let second = EVENT.replace("capture-1@", "capture-2@");

    for text in [EVENT, second.as_str()] {
        let answers = provider.import_events(&account(), &[event(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    let asked = reports(&replay);
    assert_eq!(asked.len(), 3, "the listing once, then a lookup per event");
    assert!(asked[1].contains("calendar-query") && asked[2].contains("calendar-query"));
}

#[tokio::test]
async fn a_server_that_refuses_the_report_is_not_asked_again() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        status(501, ""),
        ok(NONE_HELD),
        wrote(201, None),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let second = EVENT.replace("capture-1@", "capture-2@");

    for text in [EVENT, second.as_str()] {
        let answers = provider.import_events(&account(), &[event(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    assert_eq!(reports(&replay).len(), 3);
}

#[tokio::test]
async fn a_listing_that_fails_for_the_server_answers_the_event_unstored() {
    let (provider, replay) = listed(vec![ok(PROPS), status(503, "busy")]).await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(answers[0].is_err());
    assert!(replay.writes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_listing_is_made_again_once_it_is_old() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", ONLY_UID)),
        ok(PROPS),
    ])
    .await;
    let other = EVENT.replace("capture-1@", "capture-2@");
    provider.import_events(&account(), &[event(&other)]).await;
    tokio::time::advance(MAX_AGE + core::time::Duration::from_secs(1)).await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(answers[0].as_ref().expect("linked").already_there);
    assert_eq!(reports(&replay).len(), 2);
}

#[tokio::test]
async fn an_object_deleted_since_the_listing_is_stored_again() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", ONLY_UID)),
        // The executor asks a missing address once more in its other spelling.
        status(404, ""),
        status(404, ""),
        wrote(201, None),
        ok(PROPS),
    ])
    .await;

    let stored = provider.import_events(&account(), &[event(EVENT)]).await;
    let again = provider.import_events(&account(), &[event(EVENT)]).await;

    let stored = stored[0].as_ref().expect("stored");
    assert!(!stored.already_there, "{stored:?}");
    assert_eq!(stored.key, Some(ours()));
    assert_eq!(replay.writes().len(), 1);
    assert!(again[0].as_ref().expect("linked").already_there);
}

#[tokio::test]
async fn a_check_the_server_fails_answers_the_event_unstored() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", ONLY_UID)),
        status(503, "busy"),
    ])
    .await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(answers[0].is_err());
    assert!(replay.writes().is_empty());
}

#[tokio::test]
async fn an_event_whose_uid_does_not_read_leaves_the_lookup_to_each_object() {
    let nameless =
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", nameless)),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(!answers[0].as_ref().expect("stored").already_there);
    assert!(reports(&replay)[1].contains("calendar-query"));
}

#[tokio::test]
async fn a_task_in_the_calendar_holds_no_uid_the_set_needs() {
    let task =
        "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t@example.com\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(&listing(HELD_HREF, "A:calendar-data", task)),
        wrote(201, None),
    ])
    .await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(!answers[0].as_ref().expect("stored").already_there);
    assert_eq!(reports(&replay).len(), 1, "the set is trusted");
}

#[tokio::test]
async fn a_listing_cut_short_leaves_the_lookup_to_each_object() {
    let cut = "<D:multistatus xmlns:D=\"DAV:\"><D:response>\
               <D:href>/dav/cal/alice%40test.local/work/</D:href>\
               <D:status>HTTP/1.1 507 Insufficient Storage</D:status></D:response></D:multistatus>";
    let (provider, replay) =
        listed(vec![ok(PROPS), ok(cut), ok(NONE_HELD), wrote(201, None)]).await;

    let answers = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(!answers[0].as_ref().expect("stored").already_there);
    assert!(reports(&replay)[1].contains("calendar-query"));
}

#[tokio::test(start_paused = true)]
async fn a_refresh_that_fails_is_asked_for_again_on_the_next_object() {
    let (provider, replay) = listed(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
        ok(PROPS),
        status(503, "busy"),
        ok(&listing(ours().as_str(), "A:calendar-data", ONLY_UID)),
        ok(PROPS),
    ])
    .await;
    provider.import_events(&account(), &[event(EVENT)]).await;
    tokio::time::advance(MAX_AGE + core::time::Duration::from_secs(1)).await;

    let failed = provider.import_events(&account(), &[event(EVENT)]).await;
    let retried = provider.import_events(&account(), &[event(EVENT)]).await;

    assert!(failed[0].is_err());
    assert!(retried[0].as_ref().expect("linked").already_there);
    assert_eq!(reports(&replay).len(), 3);
}

#[tokio::test]
async fn two_imports_of_one_uid_store_it_once() {
    let (provider, replay) =
        listed(vec![ok(PROPS), ok(NONE_HELD), wrote(201, None), ok(PROPS)]).await;

    let (account, batch) = (account(), [event(EVENT)]);
    let (first, second) = tokio::join!(
        provider.import_events(&account, &batch),
        provider.import_events(&account, &batch),
    );

    let answers = [first, second].map(|answers| answers.into_iter().next().unwrap().unwrap());
    assert_eq!(answers.iter().filter(|a| a.already_there).count(), 1);
    assert_eq!(replay.writes().len(), 1);
}

#[tokio::test]
async fn concurrent_first_uses_make_one_listing() {
    let listings = Listings::default();
    let collection = crate::test_support::dav("/dav/cal/alice/work/");
    let made = core::sync::atomic::AtomicUsize::new(0);
    let list = || async {
        made.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(Some(std::collections::BTreeMap::new()))
    };

    let (one, two) = tokio::join!(
        listings.find(&collection, "a", list),
        listings.find(&collection, "b", list),
    );

    assert_eq!((one.unwrap(), two.unwrap()), (Held::Free, Held::Free));
    assert_eq!(made.load(core::sync::atomic::Ordering::SeqCst), 1);
}
