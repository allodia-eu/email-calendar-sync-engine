//! A member of a calendar that cannot be read is named beside the others, which are read.

use engine_core::sync::{SyncState, SyncUpdate};

use crate::{
    canonical_edge_tests::{entry, listing, objects, present, unreadable},
    dav_ids::DavCalendarId,
    multiget::Multigets,
    sync::sync_events,
    test_support::{Replay, dav, ok},
};

/// Three members: one that reads, one whose start is no time, and a task.
fn page() -> String {
    listing(
        &[
            entry("/c/good.ics", "good", "Good"),
            entry("/c/bad.ics", "bad", "Bad").replace("20260105T090000Z", "after lunch"),
            entry("/c/task.ics", "task", "Task").replace("VEVENT", "VTODO"),
        ],
        "t1",
    )
}

async fn read(
    page: &str,
    cursor: Option<&str>,
) -> engine_provider::ScopeSync<engine_core::calendar::Event> {
    let calendar = DavCalendarId::from(dav("/c/"));
    let cursor = cursor.map(SyncState::new);
    let exec = Replay::new(vec![ok(page)]);
    sync_events(&exec, &Multigets::default(), &calendar, cursor.as_ref())
        .await
        .unwrap()
}

/// The task is no event: it stays present, so nothing stored is lost, and is not reported.
#[tokio::test]
async fn a_snapshot_names_the_event_it_cannot_read_and_not_a_task() {
    let sync = read(&page(), None).await;

    let read: Vec<&str> = objects(&sync)
        .iter()
        .map(|event| event.id.as_str())
        .collect();
    assert_eq!(read, ["/c/good.ics"]);
    assert_eq!(present(&sync), ["/c/bad.ics", "/c/good.ics", "/c/task.ics"]);
    let [(key, reason)] = unreadable(&sync)[..] else {
        panic!("one event is named: {:?}", sync.unreadable());
    };
    assert_eq!(key, "/c/bad.ics");
    assert!(
        reason.contains("DATE-TIME") && !reason.contains("lunch"),
        "{reason}"
    );
    assert_eq!(
        sync.next_cursor.as_str(),
        "dav1:t1",
        "the epoch keeps the names"
    );
}

#[tokio::test]
async fn a_delta_names_the_event_it_cannot_read_and_removes_nothing() {
    let sync = read(&page(), Some("dav1:t0")).await;

    let SyncUpdate::Delta {
        changed, removed, ..
    } = &sync.update
    else {
        panic!("a cursor gives a delta");
    };
    assert_eq!(changed.len(), 1);
    assert_eq!(removed.as_slice(), []);
    assert_eq!(unreadable(&sync)[0].0, "/c/bad.ics");
}

/// A collection listed inside the calendar has no body to be without.
#[tokio::test]
async fn a_collection_inside_the_calendar_is_not_named() {
    let inner = "<D:response><D:href>/c/inner/</D:href><D:propstat><D:prop><D:getetag>\"e\"</D:getetag>\
                 </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>";
    let page = listing(
        &[inner.to_owned(), entry("/c/good.ics", "good", "Good")],
        "t1",
    );
    assert_eq!(unreadable(&read(&page, None).await), []);
}
