//! What the server refuses or leaves out, and the accounts that cannot ask at all.

use super::*;

#[tokio::test]
async fn other_failures_of_the_post_keep_their_usual_class() {
    let (provider, _) = stalwart("busy", Some(AUTO)).await;
    // A garbage 200 is a protocol failure, not a report.
    let error = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.class(), FailureClass::Permanent);

    let replay = Arc::new(Replay::new(vec![
        ok(&root("/dav/pal/alice%40test.local/")),
        ok(STALWART_PRINCIPAL),
        options(Some(AUTO)),
        status(503, ""),
    ]));
    let provider = connect(replay).await;
    let error = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.class(), FailureClass::Retryable);
}

fn schedule_response(body: &str) -> String {
    format!(
        r#"<A:schedule-response xmlns:D="DAV:" xmlns:A="urn:ietf:params:xml:ns:caldav">{body}</A:schedule-response>"#
    )
}

fn calendar_of(person: &str, free_busy: &str) -> String {
    format!(
        "<A:calendar-data><![CDATA[BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VFREEBUSY\r\n\
         DTSTART:20260401T000000Z\r\nDTEND:20260402T000000Z\r\nATTENDEE:mailto:{person}\r\n{free_busy}\
         END:VFREEBUSY\r\nEND:VCALENDAR\r\n]]></A:calendar-data>"
    )
}

#[tokio::test]
async fn each_failure_is_that_persons_alone_and_an_address_left_out_is_not_answered() {
    let carol = calendar_of(
        "carol@test.local",
        "FREEBUSY:20260401T090000Z/20260401T100000Z\r\n",
    );
    let broken = calendar_of("dave@test.local", "FREEBUSY:garbage\r\n");
    let answer = schedule_response(&format!(
        "<A:response><A:recipient><D:href>MAILTO:Carol@Test.Local</D:href></A:recipient>\
         <A:request-status>2.0;Success</A:request-status>{carol}</A:response>\
         <A:response><A:recipient><D:href>mailto:erin@test.local</D:href></A:recipient>\
         <A:request-status>3.8;erin@test.local refuses</A:request-status></A:response>\
         <A:response><A:recipient><D:href>mailto:dave@test.local</D:href></A:recipient>\
         <A:request-status>2.0;Success</A:request-status>{broken}</A:response>\
         <A:response><A:recipient><D:href>mailto:frank@test.local</D:href></A:recipient>\
         <A:request-status>5.1;Service unavailable</A:request-status></A:response>\
         <A:response><A:recipient><D:href>mailto:stranger@test.local</D:href></A:recipient>\
         <A:request-status>2.0;Success</A:request-status></A:response>"
    ));
    let (provider, _) = stalwart(&answer, Some(AUTO)).await;
    let report = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &[
                "carol@test.local",
                "erin@test.local",
                "dave@test.local",
                "frank@test.local",
                "gina@test.local",
            ],
        ),
    )
    .await
    .unwrap();

    assert_eq!(
        answered(&report, "carol@test.local").1.len(),
        1,
        "matched case-insensitively"
    );
    let unknown = |address: &str| match report.get(&who(address)).unwrap() {
        PersonBusy::Unknown {
            reason,
            server_status,
        } => (*reason, server_status.clone()),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        unknown("erin@test.local"),
        (BusyUnknown::NotPermitted, Some("3.8".to_owned()))
    );
    assert_eq!(
        unknown("dave@test.local"),
        (BusyUnknown::NotAnswered, Some("2.0".to_owned()))
    );
    assert_eq!(
        unknown("frank@test.local"),
        (BusyUnknown::NotAnswered, Some("5.1".to_owned()))
    );
    assert_eq!(unknown("gina@test.local"), (BusyUnknown::NotAnswered, None));
}

#[tokio::test]
async fn sabredav_without_its_scheduling_plugin_cannot_be_asked() {
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/principals/alice@test.local/")),
        ok(SABREDAV_PRINCIPAL),
        options(Some("1, 3, calendar-access")),
    ]));
    let provider = connect(Arc::clone(&replay)).await;
    assert!(provider.free_busy().is_none());
    assert!(provider.rooms().is_none());
    assert!(replay.writes().is_empty(), "and nothing was ever posted");
    // The POST the server would answer is what that absence saves.
    assert!(SABREDAV_501.contains("NotImplemented"));
}

#[tokio::test]
async fn a_server_with_an_outbox_that_does_not_advertise_scheduling_cannot_be_asked() {
    let (provider, _) = stalwart(STALWART_ANSWER, Some("1, 3, calendar-access")).await;
    assert!(provider.free_busy().is_none());
    assert!(provider.rooms().is_none());
}

#[tokio::test]
async fn a_server_that_schedules_but_names_no_outbox_cannot_be_asked() {
    // Advertising the class without a principal that has an outbox: nowhere to post.
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/principals/alice@test.local/")),
        ok(SABREDAV_PRINCIPAL),
        options(Some(AUTO)),
    ]));
    assert!(connect(replay).await.free_busy().is_none());
}

#[tokio::test]
async fn a_principal_discovery_did_not_read_is_asked_for_its_outbox_on_first_use() {
    // A server that returns the home from the start URL leaves the principal unread.
    let replay = Arc::new(Replay::new(vec![
        ok(LENIENT_PRINCIPAL),
        options(Some(AUTO)),
        ok(STALWART_PRINCIPAL),
        status(200, STALWART_ANSWER),
    ]));
    let provider = connect(Arc::clone(&replay)).await;
    assert!(provider.free_busy().is_some());
    let report = ask(
        &provider,
        &query(
            "2026-03-18T08:00:00Z",
            "2026-03-18T12:00:00Z",
            &["alice@test.local"],
        ),
    )
    .await
    .unwrap();
    assert_eq!(answered(&report, "alice@test.local").1.len(), 1);
    assert!(replay.writes()[0].href.as_str().contains("/dav/itip/alice"));
}

#[tokio::test]
async fn an_account_with_no_calendar_address_cannot_ask() {
    let no_address = STALWART_PRINCIPAL.replace(
        "<A:calendar-user-address-set><D:href>mailto:alice@test.local</D:href></A:calendar-user-address-set>",
        "",
    );
    assert_ne!(no_address, STALWART_PRINCIPAL);
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/dav/pal/alice%40test.local/")),
        ok(&no_address),
        options(Some(AUTO)),
    ]));
    let provider = connect(Arc::clone(&replay)).await;
    let error = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.class(), FailureClass::InvalidState);
    assert!(replay.writes().is_empty());
}

#[test]
fn whole_days_widens_an_end_that_is_not_midnight_and_keeps_one_that_is() {
    let widened = |from: &str, to: &str| whole_days(&range(from, to)).unwrap().to_string();
    assert_eq!(
        widened("2026-04-01T08:15:00Z", "2026-04-01T09:00:00Z"),
        "2026-04-01T00:00:00Z/2026-04-02T00:00:00Z"
    );
    assert_eq!(
        widened("2026-04-01T00:00:00Z", "2026-04-03T00:00:00Z"),
        "2026-04-01T00:00:00Z/2026-04-03T00:00:00Z"
    );
    assert_eq!(
        widened("2026-12-31T22:00:00Z", "2026-12-31T23:59:59Z"),
        "2026-12-31T00:00:00Z/2027-01-01T00:00:00Z"
    );
}

fn part(attendee: Option<&str>, free_busy: &str) -> String {
    let who = attendee.map_or(String::new(), |who| format!("ATTENDEE:mailto:{who}\r\n"));
    format!(
        "BEGIN:VFREEBUSY\r\nDTSTART:20260401T000000Z\r\nDTEND:20260402T000000Z\r\n{who}{free_busy}END:VFREEBUSY\r\n"
    )
}

fn response(recipient: &str, status: &str, parts: &[String]) -> String {
    let data = if parts.is_empty() {
        String::new()
    } else {
        format!(
            "<A:calendar-data><![CDATA[BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\n{}END:VCALENDAR\r\n]]></A:calendar-data>",
            parts.concat()
        )
    };
    format!(
        "<A:response><A:recipient><D:href>mailto:{recipient}</D:href></A:recipient><A:request-status>{status}</A:request-status>{data}</A:response>"
    )
}

const BUSY: &str = "FREEBUSY:20260401T090000Z/20260401T100000Z\r\n";

async fn ask_bob(body: &str) -> PersonBusy {
    let (provider, _) = stalwart(&schedule_response(body), Some(AUTO)).await;
    let report = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap();
    report.get(&who("bob@test.local")).unwrap().clone()
}

#[tokio::test]
async fn the_part_naming_the_recipient_is_preferred_and_an_unnamed_one_must_be_alone() {
    let named = part(Some("bob@test.local"), BUSY);
    let other = part(Some("erin@test.local"), "");
    let unnamed = part(None, "FREEBUSY:20260401T120000Z/20260401T130000Z\r\n");

    // An unnamed part before the named one does not win.
    let answered = ask_bob(&response(
        "bob@test.local",
        "2.0;Success",
        &[unnamed.clone(), named.clone()],
    ))
    .await;
    assert!(
        matches!(&answered, PersonBusy::Answered { periods, .. } if periods.len() == 1
            && periods[0].span.to_string() == "2026-04-01T09:00:00Z/2026-04-01T10:00:00Z"),
        "{answered:?}"
    );
    // A single unnamed part is taken as the recipient's.
    assert!(matches!(
        ask_bob(&response(
            "bob@test.local",
            "2.0;Success",
            std::slice::from_ref(&unnamed)
        ))
        .await,
        PersonBusy::Answered { .. }
    ));
    // Two unnamed parts, or an unnamed one beside another person's, are nobody's.
    for parts in [vec![unnamed.clone(), unnamed.clone()], vec![unnamed, other]] {
        assert!(
            matches!(
                ask_bob(&response("bob@test.local", "2.0;Success", &parts)).await,
                PersonBusy::Unknown {
                    reason: BusyUnknown::NotAnswered,
                    ..
                }
            ),
            "{parts:?}"
        );
    }
}

#[tokio::test]
async fn a_recipient_listed_twice_with_different_outcomes_is_not_answered() {
    let busy = part(Some("bob@test.local"), BUSY);
    let free = part(Some("bob@test.local"), "");
    let differing = [
        response("bob@test.local", "2.0;Success", std::slice::from_ref(&busy)),
        response("Bob@test.local", "2.0;Success", &[free]),
    ]
    .concat();
    assert!(matches!(
        ask_bob(&differing).await,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            server_status: None
        }
    ));
    let mixed = [
        response("bob@test.local", "2.0;Success", std::slice::from_ref(&busy)),
        response("bob@test.local", "3.7;gone", &[]),
    ]
    .concat();
    assert!(matches!(
        ask_bob(&mixed).await,
        PersonBusy::Unknown {
            reason: BusyUnknown::NotAnswered,
            ..
        }
    ));
    // The same answer twice is that answer.
    let same = [
        response("bob@test.local", "2.0;Success", std::slice::from_ref(&busy)),
        response("bob@test.local", "2.0;Success", &[busy]),
    ]
    .concat();
    assert!(matches!(ask_bob(&same).await, PersonBusy::Answered { .. }));
}

#[tokio::test]
async fn a_forbidden_post_that_says_when_to_come_back_keeps_its_usual_class() {
    let mut limited = status(403, "");
    limited.retry_after = Some(core::time::Duration::from_secs(30));
    let replay = Arc::new(Replay::new(vec![
        ok(&root("/dav/pal/alice%40test.local/")),
        ok(STALWART_PRINCIPAL),
        options(Some(AUTO)),
        limited,
    ]));
    let provider = connect(replay).await;
    let error = ask(
        &provider,
        &query(
            "2026-04-01T08:00:00Z",
            "2026-04-01T18:00:00Z",
            &["bob@test.local"],
        ),
    )
    .await
    .unwrap_err();
    assert_ne!(error.class(), FailureClass::InvalidState);
}
