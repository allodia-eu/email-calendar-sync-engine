//! The default calendar a CalDAV server names (RFC 6638 §9.2): read off the principal or its
//! scheduling inbox, and matched to the listed calendar by canonical href.

use engine_core::{calendar::Calendar, ids::AccountId, sync::SyncUpdate};
use engine_provider::{CalendarSync, IgnoreConnectSteps};

use super::{mark, principal_default_calendar};
use crate::{
    CalDavProvider,
    test_support::{Replay, dav, ok, options, status},
    transport::{DavMethod, HttpResponse},
};

const NS: &str = r#"xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav""#;

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

/// The answer to a principal `PROPFIND` carrying `props` inside its `200` propstat.
fn principal(props: &str) -> HttpResponse {
    ok(&format!(
        "<D:multistatus {NS}><D:response><D:href>/p/alice/</D:href><D:propstat><D:prop>\
         <C:calendar-home-set><D:href>/cal/alice/</D:href></C:calendar-home-set>{props}\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    ))
}

fn default_url(href: &str) -> String {
    format!(
        "<C:schedule-default-calendar-URL><D:href>{href}</D:href></C:schedule-default-calendar-URL>"
    )
}

const INBOX: &str =
    "<C:schedule-inbox-URL><D:href>/cal/alice/inbox/</D:href></C:schedule-inbox-URL>";

/// The answer to the inbox `PROPFIND`: the property when `href` is given, a `404` propstat
/// otherwise.
fn inbox_answer(href: Option<&str>) -> HttpResponse {
    let (prop, code) = match href {
        Some(href) => (default_url(href), "200 OK"),
        None => (
            "<C:schedule-default-calendar-URL/>".to_owned(),
            "404 Not Found",
        ),
    };
    ok(&format!(
        "<D:multistatus {NS}><D:response><D:href>/cal/alice/inbox/</D:href><D:propstat>\
         <D:prop>{prop}</D:prop><D:status>HTTP/1.1 {code}</D:status></D:propstat></D:response>\
         </D:multistatus>"
    ))
}

fn calendar(href: &str) -> String {
    format!(
        "<D:response><D:href>{href}</D:href><D:propstat><D:prop>\
         <D:resourcetype><D:collection/><C:calendar/></D:resourcetype></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
    )
}

/// A home listing `personal` second, as a server lists a secondary calendar first.
fn listing() -> HttpResponse {
    ok(&format!(
        "<D:multistatus {NS}>{}{}</D:multistatus>",
        calendar("/cal/alice/work/"),
        calendar("/cal/alice/personal/")
    ))
}

/// The defaults of the calendars the provider lists, in order, once it has connected to a
/// principal answering `principal_props` and listed the home, followed by `more` answers to the
/// reads the listing prompts: the principal again, then possibly its inbox.
async fn defaults(principal_props: &str, more: Vec<HttpResponse>) -> Vec<bool> {
    let mut responses = vec![
        ok(&format!(
            "<D:multistatus {NS}><D:response><D:href>/</D:href><D:propstat><D:prop>\
             <D:current-user-principal><D:href>/p/alice/</D:href></D:current-user-principal>\
             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\
             </D:multistatus>"
        )),
        principal(principal_props),
        options(None),
        listing(),
        principal(principal_props),
    ];
    responses.extend(more);
    let provider = CalDavProvider::with_executor(
        Box::new(Replay::new(responses)),
        "/.well-known/caldav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("connect");
    let listed = provider.sync_calendars(&account(), None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = listed.sync.update else {
        panic!("a snapshot");
    };
    objects.iter().map(|calendar| calendar.is_default).collect()
}

#[tokio::test]
async fn the_calendar_the_principal_names_is_the_default_wherever_it_is_listed() {
    let flags = defaults(&default_url("/cal/alice/personal/"), vec![]).await;
    assert_eq!(flags, [false, true]);
}

#[tokio::test]
async fn a_principal_without_it_is_asked_through_its_inbox() {
    let flags = defaults(INBOX, vec![inbox_answer(Some("/cal/alice/personal/"))]).await;
    assert_eq!(flags, [false, true]);
}

#[tokio::test]
async fn a_server_that_names_none_leaves_every_calendar_unmarked() {
    // Neither the principal nor the inbox carries it.
    assert_eq!(
        defaults(INBOX, vec![inbox_answer(None)]).await,
        [false, false]
    );
    // No inbox to ask either, and an inbox that refuses the read altogether.
    assert_eq!(defaults("", vec![]).await, [false, false]);
    assert_eq!(defaults(INBOX, vec![status(403, "")]).await, [false, false]);
}

#[tokio::test]
async fn the_principal_asks_for_the_property_and_the_inbox_for_nothing_else() {
    let exec = Replay::new(vec![principal(INBOX), inbox_answer(None)]);
    principal_default_calendar(&exec, "/p/alice/")
        .await
        .unwrap();
    let reads = exec.reads();
    assert_eq!(reads.len(), 2);
    assert!(reads[0].3.contains("<c:schedule-default-calendar-URL/>"));
    assert_eq!(
        (&reads[1].0, reads[1].1.as_str(), reads[1].2.as_str()),
        (&DavMethod::Propfind, "/cal/alice/inbox/", "0")
    );
    assert!(reads[1].3.contains("<c:schedule-default-calendar-URL/>"));
}

#[tokio::test]
async fn an_href_resolves_against_the_response_that_named_it() {
    // The principal answers on another origin than the home and names the calendar by path:
    // the path is that origin's.
    let exec = Replay::new(vec![principal(&default_url("/cal/alice/personal/"))])
        .with_home("https://front.example.org/");
    let named = principal_default_calendar(&exec, "https://shard.example.org/p/alice/")
        .await
        .unwrap()
        .expect("named");
    assert_eq!(
        named.as_str(),
        "https://shard.example.org/cal/alice/personal/"
    );
}

#[test]
fn a_calendar_matches_whatever_the_spelling_of_its_href() {
    let id = |href: &str| {
        engine_core::ids::CalendarId::from(crate::dav_ids::DavCalendarId::from(dav(href)))
    };
    let named = |raw: &str| {
        engine_core::dav_href::DavHref::collection(
            raw,
            &engine_core::dav_href::HrefContext::unbound(),
        )
        .expect("a readable href")
    };
    let mut calendars = vec![
        Calendar::new(id("/cal/alice/work/"), "Work".to_owned()),
        Calendar::new(id("/cal/alice/caf%C3%A9/"), "Mine".to_owned()),
    ];
    // The same name in other hex case, and without the trailing slash.
    mark(&mut calendars, Some(named("/cal/alice/caf%c3%a9")));
    assert_eq!(
        calendars.iter().map(|c| c.is_default).collect::<Vec<_>>(),
        [false, true]
    );
    // One that is not listed marks none; none named changes nothing.
    mark(&mut calendars, Some(named("/cal/alice/gone")));
    assert!(calendars.iter().all(|c| !c.is_default));
    mark(&mut calendars, None);
    assert!(calendars.iter().all(|c| !c.is_default));
}
