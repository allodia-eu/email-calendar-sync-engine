//! The contract of canonical ids, checked on the wire: every id an adapter method returns, and
//! every target it sends, is its own canonical spelling; a multiget's `<href>`s are the listing's
//! (`DavHref::respell(x) == x`). A refused member, kept verbatim in a snapshot's `present`, is the
//! one exception, and none is listed here.
//!
//! The executor under test wraps the replay one and records every target it is handed, so a code
//! path that builds a request from an id in any other spelling fails whichever server's bytes
//! drove it.

use core::fmt::Write as _;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::{
    calendar::Event,
    dav_href::DavHref,
    ids::{AccountId, CalendarId},
    sync::SyncUpdate,
};
use engine_provider::{
    CalendarSync, CalendarWrites, EventDeletion, EventDraft, EventEdit, EventPatch,
    IgnoreConnectSteps, PatchTarget,
};

use crate::{
    CalDavProvider,
    error::CalDavError,
    spelling_fixture_tests::{Capture, NEXTCLOUD_CAL, SABREDAV_CAL, STALWART_CAL},
    target::Target,
    test_support::{Replay, ok, options, wrote},
    transport::{DavExecutor, DavMethod, HttpResponse, WriteRequest, WriteTarget},
};

/// Whether `text` is a canonical href: respelling it changes nothing.
fn is_canonical(text: &str) -> bool {
    DavHref::respell(text).is_ok_and(|respelled| respelled == text)
}

/// Every `<d:href>` a request body names.
fn body_hrefs(body: &str) -> Vec<&str> {
    body.split("<d:href>")
        .skip(1)
        .filter_map(|rest| rest.split("</d:href>").next())
        .collect()
}

/// A replay executor that notes every id-shaped thing sent through it.
struct Checking {
    inner: Arc<Replay>,
    sent: Mutex<Vec<String>>,
    /// The `<href>`s of multiget bodies, which name members as the listing did.
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl DavExecutor for Checking {
    async fn send(
        &self,
        method: DavMethod,
        target: Target<'_>,
        depth: &str,
        body: String,
    ) -> Result<HttpResponse, CalDavError> {
        {
            let mut sent = self.sent.lock().unwrap();
            if let Target::Href(href) = target {
                sent.push(href.as_str().to_owned());
            }
            self.asked
                .lock()
                .unwrap()
                .extend(body_hrefs(&body).into_iter().map(str::to_owned));
        }
        self.inner.send(method, target, depth, body).await
    }

    async fn send_write(&self, request: WriteRequest) -> Result<HttpResponse, CalDavError> {
        if let WriteTarget::Href(href) = &request.href {
            self.sent.lock().unwrap().push(href.as_str().to_owned());
        }
        self.inner.send_write(request).await
    }
}

/// Lets a test keep a handle after the executor is moved into a provider.
#[async_trait]
impl DavExecutor for Arc<Checking> {
    async fn send(
        &self,
        method: DavMethod,
        target: Target<'_>,
        depth: &str,
        body: String,
    ) -> Result<HttpResponse, CalDavError> {
        (**self).send(method, target, depth, body).await
    }

    async fn send_write(&self, request: WriteRequest) -> Result<HttpResponse, CalDavError> {
        (**self).send_write(request).await
    }
}

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

/// A listing of `capture`'s members with no bodies, so a sync fetches them by multiget.
fn bodiless(capture: &Capture) -> String {
    let mut out = String::new();
    let mut rest = capture.sync;
    while let Some(start) = rest.find("<d:href>").or_else(|| rest.find("<D:href>")) {
        let tail = &rest[start + 8..];
        let end = tail.find('<').unwrap();
        let href = &tail[..end];
        if !href.ends_with('/') {
            let _ = write!(
                out,
                "<D:response><D:href>{href}</D:href><D:propstat><D:prop><D:getetag>\"e\"</D:getetag>\
                 </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
            );
        }
        rest = &tail[end..];
    }
    format!("<D:multistatus xmlns:D=\"DAV:\">{out}<D:sync-token>t</D:sync-token></D:multistatus>")
}

async fn through_a_whole_life(capture: &Capture) {
    let inner = Arc::new(Replay::new(vec![
        ok(include_str!("../tests/fixtures/principal.xml")),
        options(Some("1, 3, calendar-access")),
        ok(&bodiless(capture)),
        ok(capture.sync),
        // The writes below: a patch, a put, a delete (the create is the first of them).
        wrote(201, Some("\"c\"")),
        wrote(204, Some("\"p\"")),
        wrote(204, Some("\"u\"")),
        wrote(204, None),
    ]));
    let checking = Arc::new(Checking {
        inner: inner.clone(),
        sent: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
    });
    let provider = CalDavProvider::with_executor(
        Box::new(checking.clone()),
        "/.well-known/caldav",
        &IgnoreConnectSteps,
    )
    .await
    .expect("discovery");
    let calendar = CalendarId::try_from(capture.collection).unwrap();

    let synced = provider
        .sync_events(&account(), &calendar, None, crate::test_support::whole())
        .await
        .expect("sync");
    let SyncUpdate::Snapshot { objects, present } = &synced.update else {
        panic!("a snapshot");
    };
    assert_eq!(objects.len(), 6);
    let mut returned: Vec<String> = objects
        .iter()
        .map(|event| event.id.as_str().to_owned())
        .collect();
    returned.extend(present.iter().map(|key| key.as_str().to_owned()));

    // Every write verb, on an event handed back by the sync and on one asked for by an old id.
    let event: &Event = &objects[0];
    let mut old = event.clone();
    old.id = engine_core::ids::EventId::try_from(event.id.as_str().replace('@', "%40").as_str())
        .unwrap();
    let created = provider
        .create_event(
            &account(),
            &EventDraft::new(
                calendar.clone(),
                engine_core::ids::Uid::new("made+new=1@test.local").unwrap(),
                "New",
                engine_core::time::CalendarDateTime::utc("2026-06-25T14:00:00".parse().unwrap()),
                engine_core::time::CalendarDateTime::utc("2026-06-25T15:00:00".parse().unwrap()),
                engine_core::time::UtcDateTime::new(2026, 6, 20, 8, 0, 0).unwrap(),
            ),
        )
        .await
        .expect("create");
    returned.push(created.event.as_str().to_owned());
    let edit = EventEdit::new(
        &old,
        PatchTarget::Series,
        EventPatch::new(engine_core::time::UtcDateTime::new(2026, 6, 20, 8, 0, 0).unwrap())
            .summary("Renamed"),
    );
    let patched = provider
        .patch_event(&account(), &old, &edit)
        .await
        .expect("patch");
    returned.push(patched.event.as_str().to_owned());
    provider
        .delete_event(&account(), Some(&old), &EventDeletion::of(&old))
        .await
        .expect("delete");

    for id in returned {
        assert!(is_canonical(&id), "returned {id}");
    }
    let sent = checking.sent.lock().unwrap().clone();
    assert!(sent.len() >= 5, "{sent:?}");
    // A multiget names each member as the listing it fills in did, not canonically.
    let asked = checking.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 6, "{asked:?}");
    for href in asked {
        assert!(
            capture.sync.contains(&href),
            "asked {href}, which no listing named"
        );
    }
    for target in sent {
        assert!(is_canonical(&target), "sent {target}");
    }
    let _ = inner;
}

#[tokio::test]
async fn stalwart_ids_and_requests_are_canonical() {
    through_a_whole_life(&STALWART_CAL).await;
}

#[tokio::test]
async fn sabredav_ids_and_requests_are_canonical() {
    through_a_whole_life(&SABREDAV_CAL).await;
}

#[tokio::test]
async fn nextcloud_ids_and_requests_are_canonical() {
    through_a_whole_life(&NEXTCLOUD_CAL).await;
}
