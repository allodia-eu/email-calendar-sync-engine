//! The steps of `live_href_spelling.rs` that are not a name's lifecycle: the verified delete behind
//! a proxy, and the checks that run once per collection.

use engine_core::{dav_href::DavHref, error::FailureClass};

use super::{
    NAMES, Raw, Server,
    proxy::{self, Behaviour, Response},
    rig::Rig,
};

/// The `UID`s every name run covers: each awkward name with the canonical name another client
/// writes it under, and (`None`) the `UID`s the adapter creates, each under a hash name.
pub fn names() -> Vec<(String, Option<&'static str>)> {
    let mut all: Vec<(String, Option<&'static str>)> = NAMES
        .iter()
        .map(|(uid, name)| ((*uid).to_owned(), Some(*name)))
        .collect();
    all.push(("u".repeat(252), None));
    all.push(("with/slash".to_owned(), None));
    all.push(("made+by=adapter(1)".to_owned(), None));
    all
}

pub fn ext(card: bool) -> &'static str {
    if card { "vcf" } else { "ics" }
}

pub fn object_body(card: bool, uid: &str, title: &str) -> String {
    if card {
        format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{title}\r\nEND:VCARD\r\n")
    } else {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//href-spelling//EN\r\nBEGIN:VEVENT\r\n\
             UID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T090000Z\r\n\
             DTEND:20260105T100000Z\r\nSUMMARY:{title}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }
}

pub fn content_type(card: bool) -> &'static str {
    if card { "text/vcard" } else { "text/calendar" }
}

pub fn stem(id: &str, card: bool) -> String {
    id.rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(&format!(".{}", ext(card))))
        .expect("a resource name")
        .to_owned()
}

/// Step 10: behind a proxy that `404`s every member path but the listed spelling.
#[allow(
    clippy::cognitive_complexity,
    reason = "one step of the live scenario: a proxy, then the writes through it that are \
              compared with each other"
)]
pub async fn verified_delete(
    server: &Server,
    card: bool,
    raw: &Raw,
    uid: &str,
    listed_path: &str,
    id: &str,
    label: &str,
) {
    let Some(upstream) = server.addr.as_deref() else {
        eprintln!("  step 10 not run over TLS: {label}");
        return;
    };
    // The member's name as the server lists it; the collection part is the adapter's own.
    let last = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let allowed = last(listed_path);
    let ext = ext(card);
    let proxy = proxy::start(
        upstream,
        Behaviour {
            intercept: Box::new(move |request| {
                let member = request.path.ends_with(&format!(".{ext}"));
                (member && request.path.rsplit('/').next() != Some(allowed.as_str()))
                    .then(|| Response::status(404))
            }),
            rewrite: Box::new(|_, response| response),
        },
    );
    let plant = |title: &'static str| async move {
        let put = raw
            .send(
                "PUT",
                listed_path,
                &[("Content-Type", content_type(card))],
                &object_body(card, uid, title),
            )
            .await;
        assert!(
            (200..300).contains(&put.status),
            "{label}: seed {}",
            put.status
        );
    };
    plant("To delete").await;
    let behind = Rig::connect_via(server, card, &proxy.addr).await;
    let synced = behind.sync(None).await;
    assert_eq!(synced.changed.len(), 1, "{label}: read through the proxy");
    behind
        .delete(&synced.changed[0], None)
        .await
        .unwrap_or_else(|e| panic!("{label}: verified delete: {e}"));
    let seen = proxy.seen.lock().unwrap().clone();
    assert_eq!(
        raw.send("GET", listed_path, &[], "").await.status,
        404,
        "{label}: deleted; the proxy saw {:?}",
        seen.iter()
            .map(|s| (&s.method, &s.path, s.status))
            .collect::<Vec<_>>()
    );
    let deletes: Vec<_> = seen
        .iter()
        .filter(|s| s.method == "DELETE")
        .map(|s| (s.path.clone(), s.status))
        .collect();
    if last(listed_path) == last(id) {
        assert_eq!(
            deletes.len(),
            1,
            "{label}: no spelling to correct: {deletes:?}"
        );
        assert!((200..300).contains(&deletes[0].1), "{label}");
    } else {
        assert_eq!(deletes.len(), 2, "{label}: {deletes:?}");
        assert_eq!(last(&deletes[0].0), last(id), "{label}: canonical first");
        assert_eq!(
            deletes[0].1, 404,
            "{label}: the canonical spelling is refused"
        );
        assert_eq!(
            last(&deletes[1].0),
            last(listed_path),
            "{label}: re-sent where it was listed"
        );
        assert!((200..300).contains(&deletes[1].1), "{label}");
        assert!(
            seen.iter().any(|s| s.method == "PROPFIND"
                && s.path.ends_with(&format!(".{ext}"))
                && last(&s.path) != last(id)),
            "{label}: the ladder asked for the member in another spelling"
        );
    }
    // Only the member is asked for: the collection is never read to verify a 404.
    let first_delete = seen
        .iter()
        .position(|s| s.method == "DELETE")
        .expect("a delete");
    assert!(
        seen[first_delete..]
            .iter()
            .all(|s| s.path != server.collection(card)),
        "{label}: the collection was read after the delete was refused"
    );
    // A guard that went stale is a conflict, end to end, and nothing is deleted.
    plant("Stale guard").await;
    let synced = behind.sync(None).await;
    let held = synced.changed[0].etag.clone().expect("an ETag");
    let changed = raw
        .send(
            "PUT",
            listed_path,
            &[("Content-Type", content_type(card)), ("If-Match", &held)],
            &object_body(card, uid, "Moved on"),
        )
        .await;
    assert!(
        (200..300).contains(&changed.status),
        "{label}: {}",
        changed.status
    );
    let err = behind
        .delete(&synced.changed[0], None)
        .await
        .expect_err("a stale guard");
    assert_eq!(err.class(), FailureClass::Conflict, "{label}: {err}");
    assert_eq!(
        raw.send("GET", listed_path, &[], "").await.status,
        200,
        "{label}: still there"
    );
    raw.send("DELETE", listed_path, &[], "").await;
    eprintln!("  step 10 ok: {label}");
}

/// Steps 6 to 8, once per collection.
pub async fn collection_steps(server: &Server, card: bool, raw: &Raw, rig: &Rig) {
    let (collection, ext) = (server.collection(card), ext(card));
    let label = format!("{} {}", server.name, if card { "card" } else { "event" });
    let mut expected = Vec::new();
    for (uid, name) in names() {
        if let Some(put_name) = name.map(|name| server.listed_name(name)) {
            let path = format!("{}{put_name}.{ext}", server.listed_collection(card));
            let put = raw
                .send(
                    "PUT",
                    &path,
                    &[("Content-Type", content_type(card))],
                    &object_body(card, &uid, "Seed"),
                )
                .await;
            assert!(
                (200..300).contains(&put.status),
                "{label}: seed {uid}: {}",
                put.status
            );
            expected.push(format!("{collection}{}.{ext}", name.unwrap()));
        }
    }
    expected.sort();

    // 6. A proxy strips the bodies: the sync fills them by multiget, one member each.
    if let Some(upstream) = server.addr.as_deref() {
        strip_bodies(server, card, upstream, &expected, &label).await;
    } else {
        eprintln!("  step 6 not run over TLS: {label}");
    }

    // 7. The collection named as `%40` and as `@` is one collection.
    let encoded = collection.replace('@', "%40");
    if card {
        let other = Rig::connect_to(server, true, &server.base, &encoded).await;
        assert_eq!(other.scope_key(), rig.scope_key(), "{label}: one scope");
        assert_eq!(other.collection(), rig.collection());
        let mut again: Vec<String> = other
            .sync(None)
            .await
            .changed
            .iter()
            .map(|i| i.id.clone())
            .collect();
        again.sort();
        assert_eq!(again, expected, "{label}: %40");
    } else {
        for spelling in [collection.clone(), encoded.clone()] {
            let id = engine_core::ids::CalendarId::try_from(spelling.as_str()).unwrap();
            let mut again: Vec<String> = rig
                .sync_calendar_id(&id, None)
                .await
                .changed
                .iter()
                .map(|i| i.id.clone())
                .collect();
            again.sort();
            assert_eq!(again, expected, "{label}: {spelling}");
        }
    }
    eprintln!("  step 7 ok: {label}");

    // 8. A cursor from before the epoch, taken from a raw sync, gives a snapshot of canonical ids.
    let token = super::sync_token(&raw.sync(&server.listed_collection(card), "").await.body);
    let healed = rig.sync(Some(&token)).await;
    assert!(healed.snapshot, "{label}");
    assert!(healed.next.starts_with("dav1:"), "{label}: {}", healed.next);
    let mut ids: Vec<String> = healed.changed.iter().map(|i| i.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, expected, "{label}");
    assert!(ids.iter().all(|id| DavHref::respell(id).unwrap() == *id));
    if card {
        assert!(healed.recovered, "{label}: a recovered cursor is said so");
    }
    eprintln!("  step 8 ok: {label}");
}

/// Step 6: behind a proxy that strips the bodies from every sync answer.
async fn strip_bodies(
    server: &Server,
    card: bool,
    upstream: &str,
    expected: &[String],
    label: &str,
) {
    let tag = if card {
        "address-data"
    } else {
        "calendar-data"
    };
    let stripped = proxy::start(
        upstream,
        Behaviour {
            intercept: Box::new(|_| None),
            rewrite: Box::new(move |request, mut response| {
                if request.method == "REPORT" && request.body.contains("sync-collection") {
                    response.body = proxy::strip_element(&response.body, tag);
                }
                response
            }),
        },
    );
    let behind = Rig::connect_via(server, card, &stripped.addr).await;
    let filled = behind.sync(None).await;
    let mut ids: Vec<String> = filled.changed.iter().map(|i| i.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, expected, "{label}: each member once, by multiget");
    let multigets = stripped
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.body.contains("multiget"))
        .count();
    assert!(
        multigets >= 1,
        "{label}: the bodies were fetched by multiget"
    );
    eprintln!("  step 6 ok: {label} ({multigets} multiget)");
}
