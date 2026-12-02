//! A `404` to a keyed write is verified before it is believed, and a read that is not found is
//! asked again in the other spellings (`crate::keyed`). Each test names the step it reverts.

use core::fmt::Write as _;
use std::sync::Arc;

use engine_core::error::FailureClass;

use crate::{
    CalDavError,
    keyed::Keyed,
    target::Target,
    test_support::{Replay, dav, ok, status, wrote},
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest, WriteTarget},
};

/// The collection's listing with each member's ETag, as a `PROPFIND` of it at Depth 1 answers.
fn listing(members: &[(&str, &str)]) -> String {
    let mut entries = String::new();
    for (href, etag) in members {
        let _ = write!(
            entries,
            "<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:getetag>{etag}</D:getetag>\
             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        );
    }
    format!(
        "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/c/</D:href><D:propstat><D:prop>\
         <D:getetag>\"c\"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>\
         </D:response>{entries}</D:multistatus>"
    )
}

fn keyed(responses: Vec<crate::transport::HttpResponse>) -> (Keyed, Arc<Replay>) {
    let replay = Arc::new(Replay::new(responses));
    (Keyed::new(Box::new(replay.clone())), replay)
}

fn delete(href: &str, precondition: Precondition) -> WriteRequest {
    WriteRequest {
        method: DavMethod::Delete,
        href: dav(href).into(),
        content_type: None,
        precondition,
        body: String::new(),
    }
}

fn put(href: &str, precondition: Precondition) -> WriteRequest {
    WriteRequest {
        method: DavMethod::Put,
        href: dav(href).into(),
        content_type: Some("text/calendar"),
        precondition,
        body: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_owned(),
    }
}

fn if_match(etag: &str) -> Precondition {
    Precondition::IfMatch(etag.to_owned())
}

/// A server that did not take the canonical spelling answers the `DELETE` `404` for a member it
/// lists, showing the ETag the caller read. The write is sent once more to the spelling it listed,
/// with that ETag. Red when step 3 is gone: the delete then reports success with the object still
/// there.
#[tokio::test]
async fn a_delete_the_server_does_not_recognise_is_resent_to_the_listed_href() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "\"listed\"")])),
        wrote(204, None),
    ]);

    let answer = exec
        .send_write(delete("/c/a%2Bb.ics", if_match("\"listed\"")))
        .await
        .unwrap();

    assert_eq!(answer.status, 204);
    let writes = replay.writes();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0].href, "/c/a%2Bb.ics");
    assert_eq!(writes[1].href, WriteTarget::Listed("/c/a+b.ics".to_owned()));
    assert_eq!(writes[1].precondition, if_match("\"listed\""));
    assert_eq!(
        replay.reads().len(),
        1,
        "one listing, asked of the collection"
    );
    assert_eq!(replay.reads()[0].1, "/c/");
    assert_eq!(replay.reads()[0].2, "1");
}

/// A guarded `PUT` that meets the same refusal is re-sent the same way. A schedule-tag guard
/// cannot be read off a listing, so it goes to the listed href as it is, for the server to hold.
/// Red when only a `DELETE` is verified, or when the guard is replaced by the listing's ETag.
#[tokio::test]
async fn a_guarded_put_is_resent_under_its_own_guard() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "\"listed\"")])),
        wrote(204, Some("\"new\"")),
    ]);

    let answer = exec
        .send_write(put(
            "/c/a%2Bb.ics",
            Precondition::IfScheduleTagMatch("\"tag\"".to_owned()),
        ))
        .await
        .unwrap();

    assert_eq!(answer.etag.as_deref(), Some("\"new\""));
    let writes = replay.writes();
    assert_eq!(writes[1].method, DavMethod::Put);
    assert_eq!(writes[1].body, writes[0].body);
    assert_eq!(
        writes[1].precondition,
        Precondition::IfScheduleTagMatch("\"tag\"".to_owned())
    );
}

/// A collection that lists no such member means the object is gone: the `404` stands, and nothing
/// is sent again. Red when a missing member is re-sent, or read as an error.
#[tokio::test]
async fn a_member_a_complete_listing_lacks_is_gone() {
    let (exec, replay) = keyed(vec![wrote(404, None), ok(&listing(&[]))]);

    let answer = exec
        .send_write(delete("/c/a.ics", if_match("\"e\"")))
        .await
        .unwrap();

    assert_eq!(answer.status, 404);
    assert_eq!(replay.writes().len(), 1);
}

/// A lookup that is not a clean, complete `207` makes the write an error: a `500`, a throttle, a
/// refusal and a listing cut at a limit alike. Red when a failed lookup is read as "gone".
#[tokio::test]
async fn a_lookup_that_is_not_clean_and_complete_is_an_error() {
    let truncated = "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/c/</D:href>\
        <D:status>HTTP/1.1 507 Insufficient Storage</D:status></D:response></D:multistatus>";
    for lookup in [
        status(500, ""),
        status(429, ""),
        status(403, ""),
        status(200, "<D:multistatus xmlns:D=\"DAV:\"/>"),
        ok(truncated),
    ] {
        let (exec, replay) = keyed(vec![wrote(404, None), lookup]);
        let err = exec
            .send_write(delete("/c/a.ics", if_match("\"e\"")))
            .await
            .unwrap_err();
        assert!(
            matches!(err, CalDavError::Status { .. } | CalDavError::Incomplete(_)),
            "{err:?}"
        );
        assert_eq!(replay.writes().len(), 1, "nothing is re-sent");
    }
}

/// A write with no guard cannot tell the object it meant from one another client has created
/// since, so over a listed member it is an error and never repeated. Red when it is re-sent.
#[tokio::test]
async fn an_unguarded_write_over_a_listed_member_is_an_error() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "\"listed\"")])),
    ]);

    let err = exec
        .send_write(delete("/c/a%2Bb.ics", Precondition::None))
        .await
        .unwrap_err();

    assert_eq!(err.failure_class(), FailureClass::Conflict);
    assert_eq!(replay.writes().len(), 1);
}

/// A second `404` is an error, never success. Red when a re-sent `404` is let through.
#[tokio::test]
async fn a_second_404_is_an_error() {
    let (exec, _) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "\"listed\"")])),
        wrote(404, None),
    ]);

    let err = exec
        .send_write(delete("/c/a%2Bb.ics", if_match("\"listed\"")))
        .await
        .unwrap_err();

    assert!(
        matches!(err, CalDavError::Status { status: 404, .. }),
        "{err:?}"
    );
}

/// One listing serves a sweep of deletes of members already gone. Red when each `404` asks again.
#[tokio::test]
async fn one_listing_serves_a_sweep_of_five() {
    let mut responses = vec![wrote(404, None), ok(&listing(&[]))];
    responses.extend((0..4).map(|_| wrote(404, None)));
    let (exec, replay) = keyed(responses);

    for name in ["a", "b", "c", "d", "e"] {
        let answer = exec
            .send_write(delete(&format!("/c/{name}.ics"), if_match("\"e\"")))
            .await
            .unwrap();
        assert_eq!(answer.status, 404);
    }

    assert_eq!(replay.reads().len(), 1, "one listing for the five");
    assert_eq!(replay.writes().len(), 5);
}

/// A write of this adapter's own that lands changes the collection, so the listing is asked again
/// afterwards. Red when a landed write leaves the cached listing in place.
#[tokio::test]
async fn a_landed_write_drops_the_listing() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[])),
        wrote(201, None),
        wrote(404, None),
        ok(&listing(&[])),
    ]);

    exec.send_write(delete("/c/a.ics", if_match("\"e\"")))
        .await
        .unwrap();
    exec.send_write(put("/c/b.ics", Precondition::IfNoneMatch))
        .await
        .unwrap();
    exec.send_write(delete("/c/c.ics", if_match("\"e\"")))
        .await
        .unwrap();

    assert_eq!(replay.reads().len(), 2);
}

/// A create that is refused as missing is the collection's, not a spelling's: it is not verified.
/// Red when an `If-None-Match` `PUT` is looked up.
#[tokio::test]
async fn a_create_is_not_verified() {
    let (exec, replay) = keyed(vec![wrote(404, None)]);

    let answer = exec
        .send_write(put("/c/a.ics", Precondition::IfNoneMatch))
        .await
        .unwrap();

    assert_eq!(answer.status, 404);
    assert!(replay.reads().is_empty());
}

/// A read that answers `404` is asked again in the strict spelling, then the literal one, and the
/// first answer that is not `404` or `400` is the answer. Red when the ladder stops at the
/// canonical spelling.
#[tokio::test]
async fn a_read_not_found_is_asked_in_the_strict_spelling() {
    let (exec, replay) = keyed(vec![status(404, ""), status(200, "BEGIN:VCALENDAR")]);
    let href = dav("/c/a@example.org+c.ics");

    let answer = exec
        .send(DavMethod::Get, Target::Href(&href), "0", String::new())
        .await
        .unwrap();

    assert_eq!(answer.status, 200);
    let seen = replay.seen();
    assert_eq!(
        seen[0].1, "/c/a@example.org%2Bc.ics",
        "the canonical spelling first"
    );
    assert_eq!(
        seen[1].1, "/c/a%40example.org%2Bc.ics",
        "then the strict one"
    );
    assert_eq!(seen.len(), 2);
}

#[tokio::test]
async fn a_read_refused_with_a_400_is_asked_in_the_literal_spelling_next() {
    let (exec, replay) = keyed(vec![
        status(400, ""),
        status(404, ""),
        status(200, "BEGIN:VCALENDAR"),
    ]);
    let href = dav("/c/a@example.org+c.ics");

    let answer = exec
        .send(DavMethod::Get, Target::Href(&href), "0", String::new())
        .await
        .unwrap();

    assert_eq!(answer.status, 200);
    assert_eq!(
        replay.seen()[2].1,
        "/c/a@example.org+c.ics",
        "the literal spelling last"
    );
}

/// A member that is not found in any spelling is not found: the first answer comes back, after
/// two more asks at most. Red when the ladder asks again forever or hides the answer.
#[tokio::test]
async fn a_read_not_found_anywhere_is_not_found() {
    let (exec, replay) = keyed(vec![status(404, "a"), status(404, "b"), status(404, "c")]);
    let href = dav("/c/a@example.org+c.ics");

    let answer = exec
        .send(DavMethod::Get, Target::Href(&href), "0", String::new())
        .await
        .unwrap();

    assert_eq!((answer.status, answer.body.as_str()), (404, "a"));
    assert_eq!(replay.seen().len(), 3);
}

/// The ladder is for one member: a collection read, and a target a server issued, are asked once.
#[tokio::test]
async fn only_a_members_read_climbs_the_ladder() {
    let (exec, replay) = keyed(vec![status(404, ""), status(404, "")]);
    let collection = dav("/c/");

    exec.send(
        DavMethod::Propfind,
        Target::Href(&collection),
        "1",
        String::new(),
    )
    .await
    .unwrap();
    exec.send(
        DavMethod::Get,
        Target::Issued("/c/a@example.org.ics"),
        "0",
        String::new(),
    )
    .await
    .unwrap();

    assert_eq!(replay.seen().len(), 2);
}

/// A card with no `UID` is found by the listing, which names members, not by a `UID` query: the
/// delete of one the server refused by spelling is re-sent to the href it listed. Red when the
/// lookup needs a `UID`.
#[tokio::test]
async fn a_contact_without_a_uid_is_found_in_the_listing() {
    use engine_core::{
        ids::{AccountId, AddressBookId, ContactId},
        version::{ETag, RevisionTokens},
    };
    use engine_provider::{ContactsProvider, IgnoreConnectSteps};

    use crate::{
        CardDavProvider,
        carddav_tests::{BOOKS, PRINCIPAL},
        test_support::options,
    };

    let replay = Arc::new(Replay::new(vec![
        ok(PRINCIPAL),
        options(Some("1, 3, addressbook")),
        ok(BOOKS),
        wrote(404, None),
        ok(&listing(&[(
            "/dav/addressbooks/alice/default/a+b.vcf",
            "\"listed\"",
        )])),
        wrote(204, None),
    ]));
    let provider = CardDavProvider::with_executor(
        Box::new(replay.clone()),
        "/.well-known/carddav",
        "default",
        &IgnoreConnectSteps,
    )
    .await
    .unwrap();
    let mut card = engine_vcard::parse(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Nameless\r\nEND:VCARD\r\n",
        ContactId::try_from("/dav/addressbooks/alice/default/a%2bb.vcf").unwrap(),
        AddressBookId::try_from("/dav/addressbooks/alice/default/").unwrap(),
    )
    .unwrap();
    assert!(card.uid.is_none());
    card.revisions = RevisionTokens::from_etag(ETag::new("\"listed\""));

    provider
        .delete_contact(&AccountId::try_from("acct").unwrap(), &card)
        .await
        .unwrap();

    let writes = replay.writes();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0].href, "/dav/addressbooks/alice/default/a%2Bb.vcf");
    assert_eq!(
        writes[1].href,
        WriteTarget::Listed("/dav/addressbooks/alice/default/a+b.vcf".to_owned())
    );
}

/// What a keyed executor does not check it hands on unchanged: the home, the origin rules and the
/// negotiated versions are the live client's. Red when a forwarder answers for the fake instead.
#[tokio::test]
async fn a_keyed_executor_forwards_everything_it_does_not_check() {
    use crate::test_support::options;

    let (exec, replay) = keyed(vec![
        options(Some("1, calendar-access")),
        status(200, "bytes"),
    ]);

    assert_eq!(exec.absolute("/c/"), "/c/");
    assert!(exec.trust_origin("https://dav.example.net/").is_ok());
    assert!(exec.sends_credential_to("/c/"));
    assert!(!exec.authenticate_unasked("/c/"));
    assert_eq!(exec.settle_on("/c/"), "/c/");
    assert!(exec.http_version().is_none());
    assert!(exec.tls_version().is_none());
    assert_eq!(
        exec.href_context(),
        engine_core::dav_href::HrefContext::unbound()
    );
    let advertised = exec.send_options(Target::Issued("/c/")).await.unwrap();
    assert!(advertised.advertises("calendar-access"));
    assert_eq!(
        exec.get_bytes(Target::Issued("/p.png")).await.unwrap(),
        b"bytes"
    );
    assert_eq!(replay.seen().len(), 2);
}

/// The caller's guard is never weakened: a listing that shows another ETag than the one the
/// caller read means the object changed since, and the answer is the `412` an `If-Match` mismatch
/// gives, with nothing re-sent. Red when the re-send takes the listing's ETag (it would overwrite).
#[tokio::test]
async fn a_listing_with_another_etag_is_a_conflict_and_nothing_is_resent() {
    for write in [
        delete("/c/a%2Bb.ics", if_match("\"read\"")),
        put("/c/a%2Bb.ics", if_match("\"read\"")),
    ] {
        let (exec, replay) = keyed(vec![
            wrote(404, None),
            ok(&listing(&[("/c/a+b.ics", "\"newer\"")])),
        ]);

        let err = exec.send_write(write).await.unwrap_err();

        assert_eq!(err.failure_class(), FailureClass::Conflict);
        assert_eq!(replay.writes().len(), 1, "nothing is re-sent");
    }
}

/// ETags are compared as opaque tags: a weak or unquoted spelling of the same tag is the same tag.
#[tokio::test]
async fn the_same_etag_in_another_notation_is_still_the_same_etag() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "W/\"t\"")])),
        wrote(204, None),
    ]);

    exec.send_write(delete("/c/a%2Bb.ics", if_match("t")))
        .await
        .unwrap();

    assert_eq!(replay.writes().len(), 2);
}

/// A cached listing that has gone stale can only cause a conflict: the object was changed after
/// it was listed, the caller read the newer ETag, and the stale entry shows the older one. Red
/// when the re-send takes the cached ETag.
#[tokio::test]
async fn a_stale_cached_listing_gives_a_conflict_never_an_overwrite() {
    let (exec, replay) = keyed(vec![
        // A delete of a member that is gone caches the listing, which shows a+b at "v1".
        wrote(404, None),
        ok(&listing(&[("/c/a+b.ics", "\"v1\"")])),
        // Another client then changes a+b to "v2", which the caller reads.
        wrote(404, None),
    ]);

    exec.send_write(delete("/c/gone.ics", if_match("\"v1\"")))
        .await
        .unwrap();
    let err = exec
        .send_write(delete("/c/a%2Bb.ics", if_match("\"v2\"")))
        .await
        .unwrap_err();

    assert_eq!(err.failure_class(), FailureClass::Conflict);
    assert_eq!(replay.writes().len(), 2, "the stale entry re-sent nothing");
}
