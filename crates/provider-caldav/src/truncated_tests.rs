//! A listing the server stopped partway (RFC 6578 §3.6: a `507` for the request-URI) is
//! continued with the token it returned, and never passes as the whole collection.
//! The pages are Stalwart's, scrubbed (`tests/fixtures/README.md`).

use std::sync::Arc;

use engine_core::{
    calendar::Event,
    error::FailureClass,
    ids::AccountId,
    sync::{SyncState, SyncUpdate},
};
use engine_provider::{ContactSourceSync, ContactsProvider, IgnoreConnectSteps, ScopeSync};

use crate::{
    CalDavError, CardDavProvider,
    carddav_tests::{BOOKS, PRINCIPAL},
    dav_ids::DavCalendarId,
    multiget::Multigets,
    sync::sync_events,
    test_support::{Replay, dav, ok, options, status},
};

const COLLECTION: &str = "/dav/cal/alice%40test.local/default/";
const PAGE_1: &str = include_str!("../tests/fixtures/truncated/stalwart-sync-page1.xml");
const PAGE_2: &str = include_str!("../tests/fixtures/truncated/stalwart-sync-page2.xml");
const PAGE_1_TOKEN: &str = "urn:stalwart:davsync:23b2:i1200000f9e00000003";
const FINAL_TOKEN: &str = "urn:stalwart:davsync:23b2";

fn calendar() -> DavCalendarId {
    DavCalendarId::from(dav(COLLECTION))
}

async fn sync(exec: &Replay, cursor: Option<&SyncState>) -> Result<ScopeSync<Event>, CalDavError> {
    sync_events(exec, &Multigets::default(), &calendar(), cursor).await
}

#[tokio::test]
async fn a_truncated_snapshot_is_continued_with_the_token_it_returned() {
    let exec = Replay::new(vec![ok(PAGE_1), ok(PAGE_2)]);

    let result = sync(&exec, None).await.unwrap();

    let SyncUpdate::Snapshot { objects, present } = &result.update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!(objects.len(), 3, "both pages are read");
    assert_eq!(present.len(), 3, "so nothing past the first page is absent");
    assert_eq!(result.next_cursor.as_str(), format!("dav1:{FINAL_TOKEN}"));
    let reads = exec.reads();
    assert_eq!(reads.len(), 2);
    assert!(reads[0].3.contains("<d:sync-token></d:sync-token>"));
    assert!(
        reads[1]
            .3
            .contains(&format!("<d:sync-token>{PAGE_1_TOKEN}</d:sync-token>")),
        "{}",
        reads[1].3
    );
}

#[tokio::test]
async fn a_truncated_delta_is_continued_too() {
    let exec = Replay::new(vec![ok(PAGE_1), ok(PAGE_2)]);
    let cursor = SyncState::new("dav1:urn:stalwart:davsync:1");

    let result = sync(&exec, Some(&cursor)).await.unwrap();

    let SyncUpdate::Delta { changed, .. } = &result.update else {
        panic!("a held token reads a delta");
    };
    assert_eq!(changed.len(), 3);
    assert_eq!(result.next_cursor.as_str(), format!("dav1:{FINAL_TOKEN}"));
}

#[tokio::test]
async fn a_server_that_keeps_answering_the_same_token_is_an_incomplete_listing() {
    // The first page's token again: asking with it yields the same page, for ever.
    let exec = Replay::new(vec![ok(PAGE_1), ok(PAGE_1)]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
    assert_eq!(error.failure_class(), FailureClass::Permanent);
    assert_eq!(exec.reads().len(), 2, "it gave up at the repeat");
}

#[tokio::test]
async fn a_server_that_never_stops_truncating_is_bounded() {
    let pages: Vec<_> = (0..=crate::sync_pages::MAX_PAGES)
        .map(|n| ok(&PAGE_1.replace(PAGE_1_TOKEN, &format!("urn:stalwart:davsync:next-{n}"))))
        .collect();
    let exec = Replay::new(pages);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
    assert_eq!(exec.reads().len(), crate::sync_pages::MAX_PAGES);
}

#[tokio::test]
async fn a_truncated_answer_without_a_token_cannot_be_continued() {
    let exec = Replay::new(vec![ok(
        &PAGE_1.replace(&format!("<D:sync-token>{PAGE_1_TOKEN}</D:sync-token>"), "")
    )]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
}

#[tokio::test]
async fn a_continuation_page_without_a_token_is_an_incomplete_listing() {
    let page_2 = PAGE_2.replace(&format!("<D:sync-token>{FINAL_TOKEN}</D:sync-token>"), "");
    let exec = Replay::new(vec![ok(PAGE_1), ok(&page_2)]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
}

#[tokio::test]
async fn a_truncated_ctag_listing_is_an_error_not_a_snapshot() {
    // A PROPFIND has no token to continue with: a short listing would tombstone the rest.
    let ctag = r#"<D:multistatus xmlns:D="DAV:" xmlns:CS="http://calendarserver.org/ns/"><D:response><D:href>/dav/cal/alice%40test.local/default/</D:href><D:propstat><D:prop><CS:getctag>c-1</CS:getctag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
    let no_token = r#"<D:multistatus xmlns:D="DAV:"></D:multistatus>"#;
    let listing = PAGE_1.replace(&format!("<D:sync-token>{PAGE_1_TOKEN}</D:sync-token>"), "");
    let exec = Replay::new(vec![ok(no_token), ok(ctag), ok(&listing)]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
}

#[tokio::test]
async fn a_truncated_multiget_is_an_error_not_a_missing_body() {
    let bodiless = PAGE_2
        .replace("<A:calendar-data>", "<A:x-gone>")
        .replace("</A:calendar-data>", "</A:x-gone>");
    let truncated = PAGE_1.replace(&format!("<D:sync-token>{PAGE_1_TOKEN}</D:sync-token>"), "");
    let exec = Replay::new(vec![ok(&bodiless), ok(&truncated)]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
}

#[tokio::test]
async fn a_truncated_address_book_is_continued_through_the_shared_reader() {
    let page = |name: &str, truncated: bool| {
        let marker = if truncated {
            "<D:response><D:href>/dav/addressbooks/alice/default/</D:href><D:status>HTTP/1.1 507 Insufficient Storage</D:status></D:response>"
        } else {
            ""
        };
        let token = if truncated { "t-1" } else { "t-2" };
        format!(
            r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav/addressbooks/alice/default/{name}.vcf</D:href><D:propstat><D:prop><D:getetag>"e"</D:getetag><C:address-data>BEGIN:VCARD
VERSION:3.0
UID:{name}
FN:{name}
N:{name};;;;
END:VCARD
</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>{marker}<D:sync-token>{token}</D:sync-token></D:multistatus>"#
        )
    };
    let replay = Arc::new(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, addressbook")),
        ok(BOOKS),
        ok(&page("ada", true)),
        ok(&page("bob", false)),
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
        .sync_contacts(&AccountId::try_from("account-1").unwrap(), None)
        .await
        .unwrap();

    let ContactSourceSync::Available { sync, .. } = result else {
        panic!("expected available");
    };
    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!((objects.len(), present.len()), (2, 2));
    assert_eq!(sync.next_cursor.as_str(), "dav1:t-2");
}

#[tokio::test]
async fn a_refused_continuation_is_not_read_as_a_server_without_the_report() {
    // The first page proves the server does the report: a 400 on the next one must not send
    // the pass to the CTag path (which would read a short listing as the collection).
    for refusal in [status(400, ""), status(405, ""), status(501, "")] {
        let exec = Replay::new(vec![ok(PAGE_1), refusal]);

        let error = sync(&exec, None).await.unwrap_err();

        assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
        assert_eq!(exec.reads().len(), 2, "no CTag request followed");
    }
}

#[tokio::test]
async fn a_throttled_continuation_keeps_its_class() {
    let exec = Replay::new(vec![ok(PAGE_1), status(503, "")]);
    let error = sync(&exec, None).await.unwrap_err();
    assert_eq!(error.failure_class(), FailureClass::Retryable);
}

#[tokio::test]
async fn a_507_naming_the_collection_in_another_spelling_still_marks_a_truncation() {
    // Percent-encoding is the server's choice: `%40` and `@` name one path.
    let marked = |spelling: &str| {
        let marker = format!("<D:href>{COLLECTION}</D:href><D:status>");
        let last = PAGE_1.rfind(&marker).unwrap();
        let mut page = PAGE_1.to_owned();
        page.replace_range(
            last..last + marker.len(),
            &format!("<D:href>{spelling}</D:href><D:status>"),
        );
        page
    };
    let exec = Replay::new(vec![
        ok(&marked("/dav/cal/alice@test.local/default/")),
        ok(PAGE_2),
    ]);
    let result = sync(&exec, None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = &result.update else {
        panic!("snapshot");
    };
    assert_eq!(objects.len(), 3, "the second page was asked for");
}

#[tokio::test]
async fn the_collections_own_entry_is_skipped_whichever_way_it_is_spelled() {
    // One complete page: the collection's own entry and two members.
    let start = PAGE_1
        .find("<D:response><D:href>/dav/cal/alice%40test.local/default/</D:href><D:status>")
        .unwrap();
    let end = PAGE_1.find("<D:sync-token>").unwrap();
    let whole = format!("{}{}", &PAGE_1[..start], &PAGE_1[end..]);
    // Asked for with `@`, listed with `%40`; and the other way round.
    for (asked, listed) in [
        ("/dav/cal/alice@test.local/default/", whole.clone()),
        (
            COLLECTION,
            whole.replace("alice%40test.local", "alice@test.local"),
        ),
    ] {
        let exec = Replay::new(vec![ok(&listed)]);
        let result = sync_events(
            &exec,
            &Multigets::default(),
            &DavCalendarId::from(dav(asked)),
            None,
        )
        .await
        .unwrap();
        let SyncUpdate::Snapshot { present, .. } = &result.update else {
            panic!("snapshot");
        };
        assert_eq!(present.len(), 2, "the collection is not one of its members");
    }
}

#[tokio::test]
async fn a_member_changed_on_one_page_and_removed_on_the_next_is_removed() {
    let gone = PAGE_2.replace(
        "<D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0003.ics</D:href>",
        "<D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0001.ics</D:href><D:status>HTTP/1.1 404 Not Found</D:status></D:response><D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0003.ics</D:href>",
    );
    let exec = Replay::new(vec![ok(PAGE_1), ok(&gone)]);
    let cursor = SyncState::new("dav1:urn:stalwart:davsync:1");

    let result = sync(&exec, Some(&cursor)).await.unwrap();

    let SyncUpdate::Delta {
        changed, removed, ..
    } = &result.update
    else {
        panic!("delta");
    };
    assert_eq!(changed.len(), 2, "0002 and 0003 stand");
    assert_eq!(removed.len(), 1, "0001 was deleted after page one");
    assert!(removed[0].as_str().ends_with("truncated-0001.ics"));
}

#[tokio::test]
async fn a_member_removed_on_one_page_and_listed_on_the_next_is_present() {
    let gone = PAGE_1.replace(
        "<D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0001.ics</D:href>",
        "<D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0003.ics</D:href><D:status>HTTP/1.1 404 Not Found</D:status></D:response><D:response><D:href>/dav/cal/alice%40test.local/default/truncated-0001.ics</D:href>",
    );
    let exec = Replay::new(vec![ok(&gone), ok(PAGE_2)]);
    let cursor = SyncState::new("dav1:urn:stalwart:davsync:1");

    let result = sync(&exec, Some(&cursor)).await.unwrap();

    let SyncUpdate::Delta {
        changed, removed, ..
    } = &result.update
    else {
        panic!("delta");
    };
    assert_eq!(changed.len(), 3);
    assert_eq!(removed.as_slice(), []);
}

#[tokio::test]
async fn tokens_that_cycle_are_an_incomplete_listing() {
    let page = |token: &str| PAGE_1.replace(PAGE_1_TOKEN, token);
    let exec = Replay::new(vec![
        ok(&page("a")),
        ok(&page("b")),
        ok(&page("a")),
        ok(&page("b")),
    ]);

    let error = sync(&exec, None).await.unwrap_err();

    assert!(matches!(error, CalDavError::Incomplete(_)), "{error:?}");
    assert_eq!(
        exec.reads().len(),
        3,
        "it stops at the first token seen twice"
    );
}
