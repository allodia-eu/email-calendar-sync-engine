//! A multiget is asked in the spelling the sync listed each member under, once, and its answers are
//! keyed canonically (`multiget::fill_bodies`).

use crate::{
    canonical_edge_tests::{entry, listing, objects, present},
    dav_ids::DavCalendarId,
    multiget::Multigets,
    sync::sync_events,
    test_support::{Replay, dav, ok},
};

const COLLECTION: &str = "/c/";

fn calendar() -> DavCalendarId {
    DavCalendarId::from(dav(COLLECTION))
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
