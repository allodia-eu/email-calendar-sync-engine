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
    transport::{DavExecutor, DavMethod, HttpResponse, Precondition, WriteRequest, WriteTarget},
};

/// The member's answer to a Depth 0 `PROPFIND` for its ETag.
fn member(etag: &str) -> HttpResponse {
    let mut body = String::new();
    let _ = write!(
        body,
        "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/c/x</D:href><D:propstat><D:prop>\
         <D:getetag>{etag}</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>\
         </D:response></D:multistatus>"
    );
    ok(&body)
}

fn keyed(responses: Vec<HttpResponse>) -> (Keyed, Arc<Replay>) {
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

/// A name whose four spellings differ: `@` and `+` are escaped in some of them and not others.
const NAME: &str = "/c/a@example.org+c.ics";
const RUNGS: [&str; 4] = [
    "/c/a@example.org%2Bc.ics",
    "/c/a@example.org%2bc.ics",
    "/c/a@example.org+c.ics",
    "/c/a%40example.org%2Bc.ics",
];

/// A server that did not take the canonical spelling answers the `DELETE` `404` for a member it
/// has. The member is asked for in each spelling in turn (a Depth 0 `PROPFIND`), and when one
/// answers, the write is sent once more to that spelling with the caller's ETag. Red when the
/// ladder stops early, or the re-send is gone (the delete then reports success with the object
/// still there).
#[tokio::test]
async fn a_delete_is_resent_to_whichever_spelling_the_server_answers_in() {
    for hit in 0..4 {
        let mut responses = vec![wrote(404, None)];
        responses.extend((0..hit).map(|_| status(404, "")));
        responses.push(member("\"e\""));
        responses.push(wrote(204, None));
        let (exec, replay) = keyed(responses);

        let answer = exec
            .send_write(delete(NAME, if_match("\"e\"")))
            .await
            .unwrap();

        assert_eq!(answer.status, 204, "rung {hit}");
        let writes = replay.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].href, NAME.replace('+', "%2B").as_str());
        assert_eq!(
            writes[1].href,
            WriteTarget::listed_for_test(RUNGS[hit]),
            "rung {hit}"
        );
        assert_eq!(writes[1].precondition, if_match("\"e\""));
        let reads = replay.reads();
        assert_eq!(reads.len(), hit + 1);
        assert!(
            reads
                .iter()
                .all(|read| read.0 == DavMethod::Propfind && read.2 == "0"),
            "only members are asked for, never the collection"
        );
        assert_eq!(reads[hit].1, RUNGS[hit]);
    }
}

/// A guarded `PUT` that meets the same refusal is re-sent the same way. A schedule-tag guard
/// cannot be compared with an ETag, so it goes to the spelling that answered as it is, for the
/// server to hold. Red when only a `DELETE` is verified, or the guard is replaced.
#[tokio::test]
async fn a_guarded_put_is_resent_under_its_own_guard() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        member("\"listed\""),
        wrote(204, Some("\"new\"")),
    ]);

    let answer = exec
        .send_write(put(
            NAME,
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

/// Every spelling answers `404`: the object is gone, the first `404` stands and nothing is sent
/// again. This is a retried `DELETE` whose answer was lost, on a collection of any size: the
/// member is asked for, the collection never is. Red when a missing member is re-sent or read as
/// an error, or when the collection is listed.
#[tokio::test]
async fn a_member_every_spelling_lacks_is_gone() {
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        status(404, ""),
        status(410, ""),
        status(404, ""),
        status(404, ""),
    ]);

    let answer = exec
        .send_write(delete(NAME, if_match("\"e\"")))
        .await
        .unwrap();

    assert_eq!(answer.status, 404);
    assert_eq!(replay.writes().len(), 1);
    assert_eq!(replay.reads().len(), 4);
    assert!(replay.reads().iter().all(|read| read.2 == "0"));
}

/// A server that refuses an odd spelling with a `400`, or answers a missing member with a
/// `207` naming it `404` or naming nothing, has not found it: the next spelling is asked, and a
/// member no spelling finds is gone. Red when a later `400` or a not-found `207` ends the check.
#[tokio::test]
async fn a_later_spelling_refused_or_reported_missing_is_not_found() {
    let not_found = ok(
        "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/c/x</D:href>\
         <D:status>HTTP/1.1 404 Not Found</D:status></D:response></D:multistatus>",
    );
    let (exec, replay) = keyed(vec![
        wrote(404, None),
        status(404, ""),
        status(400, ""),
        not_found,
        // A multistatus naming nothing says nothing is there.
        ok("<D:multistatus xmlns:D=\"DAV:\"></D:multistatus>"),
    ]);

    let answer = exec
        .send_write(delete(NAME, if_match("\"e\"")))
        .await
        .unwrap();

    assert_eq!(answer.status, 404);
    assert_eq!(replay.writes().len(), 1);
    assert_eq!(replay.reads().len(), 4);
}

/// Any other answer to the lookup is an error: a `5xx`, a throttle, a refusal, and a `200` that
/// is not a multistatus alike. Red when a failed lookup is read as "gone".
#[tokio::test]
async fn a_lookup_that_is_not_a_clean_answer_is_an_error() {
    for lookup in [
        status(500, ""),
        status(429, ""),
        status(403, ""),
        status(200, "<D:multistatus xmlns:D=\"DAV:\"/>"),
    ] {
        let (exec, replay) = keyed(vec![wrote(404, None), lookup]);
        let err = exec
            .send_write(delete(NAME, if_match("\"e\"")))
            .await
            .unwrap_err();
        assert!(matches!(err, CalDavError::Status { .. }), "{err:?}");
        assert_eq!(replay.writes().len(), 1, "nothing is re-sent");
    }
}

/// An unguarded write cannot tell the object it meant from one another client has created since,
/// so over a member that is there it is a `412` and never repeated. Red when it is re-sent.
#[tokio::test]
async fn an_unguarded_write_over_a_member_that_is_there_is_an_error() {
    let (exec, replay) = keyed(vec![wrote(404, None), member("\"listed\"")]);

    let err = exec
        .send_write(delete(NAME, Precondition::None))
        .await
        .unwrap_err();

    assert_eq!(err.failure_class(), FailureClass::Conflict);
    assert_eq!(replay.writes().len(), 1);
}

/// A second `404` is an error, never success. Red when a re-sent `404` is let through.
#[tokio::test]
async fn a_second_404_is_an_error() {
    let (exec, _) = keyed(vec![wrote(404, None), member("\"e\""), wrote(404, None)]);

    let err = exec
        .send_write(delete(NAME, if_match("\"e\"")))
        .await
        .unwrap_err();

    assert!(
        matches!(err, CalDavError::Status { status: 404, .. }),
        "{err:?}"
    );
}

/// The caller's guard is never weakened: a member showing another ETag than the one the caller
/// read has changed since, and the answer is the `412` an `If-Match` mismatch gives, with nothing
/// re-sent. Red when the re-send takes the ETag the lookup gave (it would overwrite).
#[tokio::test]
async fn a_member_with_another_etag_is_a_conflict_and_nothing_is_resent() {
    for write in [
        delete(NAME, if_match("\"read\"")),
        put(NAME, if_match("\"read\"")),
    ] {
        let (exec, replay) = keyed(vec![wrote(404, None), member("\"newer\"")]);

        let err = exec.send_write(write).await.unwrap_err();

        assert_eq!(err.failure_class(), FailureClass::Conflict);
        assert_eq!(replay.writes().len(), 1, "nothing is re-sent");
    }
}

/// ETags are compared as opaque tags: a weak or unquoted spelling of the same tag is the same tag.
#[tokio::test]
async fn the_same_etag_in_another_notation_is_still_the_same_etag() {
    let (exec, replay) = keyed(vec![wrote(404, None), member("W/\"t\""), wrote(204, None)]);

    exec.send_write(delete(NAME, if_match("t"))).await.unwrap();

    assert_eq!(replay.writes().len(), 2);
}

/// A sweep of deletes of members already gone asks for each member, and never keeps an answer: an
/// object created between two of them is found by the second. Red when an answer is cached.
#[tokio::test]
async fn nothing_is_remembered_between_writes() {
    let mut responses = vec![wrote(404, None)];
    responses.extend((0..4).map(|_| status(404, "")));
    responses.extend([wrote(404, None), member("\"e\""), wrote(204, None)]);
    let (exec, replay) = keyed(responses);

    exec.send_write(delete(NAME, if_match("\"e\"")))
        .await
        .unwrap();
    let again = exec
        .send_write(delete(NAME, if_match("\"e\"")))
        .await
        .unwrap();

    assert_eq!(
        again.status, 204,
        "the second sees the member that is there now"
    );
    assert_eq!(replay.writes().len(), 3);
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

/// A card with no `UID` is found by asking for the member, which needs no `UID`: the delete of one
/// the server refused by spelling is re-sent to the spelling that answered. Red when the lookup
/// needs a `UID`.
#[tokio::test]
async fn a_contact_without_a_uid_is_found_by_its_href() {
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
        status(404, ""),
        status(404, ""),
        member("\"listed\""),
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
        WriteTarget::listed_for_test("/dav/addressbooks/alice/default/a+b.vcf")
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
