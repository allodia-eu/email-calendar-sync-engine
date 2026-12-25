//! Gated live test of canonical DAV ids against Stalwart, SabreDAV and Nextcloud, calendars and
//! address books, and against iCloud's calendars and Fastmail's calendars and address books
//! (`docs/design/canonical-dav-hrefs.md`, "Test plan"). Each harness runs when its `*_HTTP_ADDR`
//! is set (`STALWART_HTTP_ADDR`, `SABREDAV_HTTP_ADDR`, `NEXTCLOUD_HTTP_ADDR`), each cloud account
//! when its `HREF_<NAME>_*` are ([`href_spelling::cloud`]), and is skipped otherwise. Stalwart is
//! driven as `carol@test.local`, which no other live test uses. Steps 6 and 10 stand a proxy in
//! front of the server and run on the harnesses only.
//!
//! Every test makes a scratch collection of its own, puts what it needs in it, and deletes the
//! objects afterwards, and the collection where the server really deletes one (Nextcloud keeps
//! it in a trash, so its collection is reused). Each awkward name, written by another client in
//! its canonical spelling, and three `UID`s the adapter creates under a hash name (a long one, 252
//! bytes: the longest Nextcloud takes in a card, whose `uid` column holds 255; one holding a `/`;
//! one holding sub-delims) go through steps 1 to 5 and 10 of the note's plan; steps 6 to 8 run
//! once per collection:
//!
//! 1. the object's id is canonical and is the id a snapshot lists, once, in the spelling the server
//!    is expected to list it in; a create's receipt id is that id;
//! 2. another client changes it in another spelling with `If-Match`: the delta holds the receipt's
//!    id, removes nothing, and a patch with the delta's ETag succeeds;
//! 3. the CTag path, called directly, gives the same id;
//! 4. the spelling the server listed is given to a patch and a delete, and both succeed;
//! 5. an object seeded in an old spelling and deleted by another client in a third is removed by
//!    the delta's `404`;
//! 6. a proxy strips `calendar-data`, so the sync fills the bodies by multiget: each member once;
//! 7. the collection named as `%40` and as `@` is one collection;
//! 8. a cursor from before the epoch gives a snapshot of canonical ids;
//! 10. behind a proxy that `404`s every member path but the listed spelling, a delete is verified
//!     by the ladder and re-sent end to end, and a stale guard is a conflict. This runs for each
//!     name whose listed spelling differs from the canonical one; a name the server lists
//!     canonically is deleted at once.

mod href_spelling;

use engine_core::dav_href::DavHref;
use href_spelling::{
    COLLECTION, DISPLAY, Raw, Server,
    rig::Rig,
    steps::{collection_steps, content_type, ext, names, object_body, stem, verified_delete},
    strict_lower,
};
use tokio::sync::Mutex;

/// One live test at a time: they share the servers' scratch collections.
static SERIAL: Mutex<()> = Mutex::const_new(());

/// Makes the scratch collection if it is not there, and empties it.
async fn prepare(server: &Server, card: bool, raw: &Raw) {
    let path = server.collection(card);
    let body = if card {
        format!(
            "<?xml version=\"1.0\"?><d:mkcol xmlns:d=\"DAV:\" xmlns:a=\"urn:ietf:params:xml:ns:carddav\"><d:set><d:prop><d:resourcetype><d:collection/><a:addressbook/></d:resourcetype><d:displayname>{DISPLAY}</d:displayname></d:prop></d:set></d:mkcol>"
        )
    } else {
        format!(
            "<?xml version=\"1.0\"?><c:mkcalendar xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:set><d:prop><d:displayname>{DISPLAY}</d:displayname></d:prop></d:set></c:mkcalendar>"
        )
    };
    let made = raw
        .send(
            if card { "MKCOL" } else { "MKCALENDAR" },
            &path,
            &[("Content-Type", "application/xml")],
            &body,
        )
        .await;
    assert!(
        matches!(made.status, 201 | 403 | 405 | 409),
        "making {path}: {}",
        made.status
    );
    clear(server, card, raw).await;
}

/// Deletes every object in the scratch collection, as it is listed.
async fn clear(server: &Server, card: bool, raw: &Raw) {
    for href in raw.listing(&server.listed_collection(card)).await {
        raw.send("DELETE", &href, &[], "").await;
    }
}

async fn finish(server: &Server, card: bool, raw: &Raw) {
    clear(server, card, raw).await;
    if server.removes_collections {
        let gone = raw.send("DELETE", &server.collection(card), &[], "").await;
        assert!(
            matches!(gone.status, 204 | 200),
            "dropping: {}",
            gone.status
        );
    }
}

/// Steps 1 to 5 and 10 for one `UID`.
#[allow(
    clippy::cognitive_complexity,
    reason = "the numbered steps of one object's life, each depending on the one before"
)]
async fn lifecycle(
    server: &Server,
    card: bool,
    raw: &Raw,
    rig: &Rig,
    uid: &str,
    name: Option<&str>,
) {
    let label = format!(
        "{} {} {:?}",
        server.name,
        if card { "card" } else { "event" },
        &uid[..uid.len().min(12)]
    );
    let (collection, ext) = (server.collection(card), ext(card));

    // 1. An awkward name is written by another client, canonically, as another app would; any
    // other `UID` is created through the adapter, which names it by its hash. Either way the id is
    // canonical, a snapshot lists it once, and the server lists it as expected.
    let id = if let Some(name) = name {
        let path = format!("{collection}{name}.{ext}");
        let put = raw
            .send(
                "PUT",
                &path,
                &[("Content-Type", content_type(card)), ("If-None-Match", "*")],
                &object_body(card, uid, "Written elsewhere"),
            )
            .await;
        assert!(
            (200..300).contains(&put.status),
            "{label}: raw create {}",
            put.status
        );
        path
    } else {
        let (id, _) = rig.create(uid).await;
        let stem = stem(&id, card);
        assert!(
            stem.starts_with("sha256-") && stem.len() == 71,
            "{label}: a hash name: {stem}"
        );
        if let Some(minted) = rig.minted(uid) {
            assert_eq!(minted, id, "{label}: minted == receipt");
        }
        id
    };
    assert_eq!(DavHref::respell(&id).unwrap(), id, "{label}: canonical");
    let stem = stem(&id, card);
    let first = rig.sync(None).await;
    assert!(first.snapshot);
    assert_eq!(
        first
            .changed
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        [id.as_str()],
        "{label}"
    );
    assert_eq!(
        first.present.iter().filter(|key| **key == id).count(),
        1,
        "{label}: one row"
    );
    let listed_path = format!(
        "{}{}.{ext}",
        server.listed_collection(card),
        server.listed_name(&stem)
    );
    assert_eq!(
        raw.listing(&server.listed_collection(card)).await,
        std::slice::from_ref(&listed_path),
        "{label}: the spelling {} lists it in",
        server.name
    );
    eprintln!("  step 1 ok: {label}");

    // 2. Another client changes it in another spelling, with If-Match.
    let item = &first.changed[0];
    let third = format!("{collection}{}.{ext}", strict_lower(&stem));
    let put = raw
        .send(
            "PUT",
            &third,
            &[
                ("Content-Type", content_type(card)),
                ("If-Match", item.etag.as_deref().expect("an ETag")),
            ],
            &object_body(card, uid, "Changed elsewhere"),
        )
        .await;
    assert!(
        (200..300).contains(&put.status),
        "{label}: raw put {}",
        put.status
    );
    let delta = rig.sync(Some(&first.next)).await;
    assert!(!delta.snapshot, "{label}");
    assert_eq!(
        delta
            .changed
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        [id.as_str()],
        "{label}: one row"
    );
    assert!(delta.removed.is_empty(), "{label}: {:?}", delta.removed);
    let patched = rig
        .patch(&delta.changed[0], None)
        .await
        .unwrap_or_else(|e| panic!("{label}: patch: {e}"));
    assert_eq!(patched, id, "{label}");
    eprintln!("  step 2 ok: {label}");

    // 3. The CTag path, called directly: a cursor whose tag has moved.
    let by_ctag = rig.sync(Some("dav1:ctag:stale")).await;
    assert!(by_ctag.snapshot, "{label}");
    assert_eq!(
        by_ctag
            .changed
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        [id.as_str()],
        "{label}: ctag"
    );
    assert_eq!(by_ctag.present.iter().filter(|key| **key == id).count(), 1);
    eprintln!("  step 3 ok: {label}");

    // 4. The spelling the server listed goes to a patch and a delete.
    let current = rig.sync(None).await;
    let item = &current.changed[0];
    rig.patch(item, Some(&listed_path))
        .await
        .unwrap_or_else(|e| panic!("{label}: old-spelling patch: {e}"));
    let current = rig.sync(None).await;
    rig.delete(&current.changed[0], Some(&listed_path))
        .await
        .unwrap_or_else(|e| panic!("{label}: old-spelling delete: {e}"));
    assert_eq!(
        raw.send("GET", &id, &[], "").await.status,
        404,
        "{label}: gone"
    );
    let after = rig.sync(Some(&current.next)).await;
    assert_eq!(
        after.removed,
        std::slice::from_ref(&id),
        "{label}: removed by its id"
    );
    eprintln!("  step 4 ok: {label}");

    // 5. Seeded in the listed spelling, deleted by another client in a third.
    let cursor = rig.sync(None).await.next;
    let seeded = raw
        .send(
            "PUT",
            &listed_path,
            &[("Content-Type", content_type(card)), ("If-None-Match", "*")],
            &object_body(card, uid, "Seeded"),
        )
        .await;
    assert!(
        (200..300).contains(&seeded.status),
        "{label}: seed {}",
        seeded.status
    );
    let seen = rig.sync(Some(&cursor)).await;
    assert_eq!(
        seen.changed
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        [id.as_str()],
        "{label}: seed"
    );
    let gone = raw.send("DELETE", &third, &[], "").await;
    assert!(
        (200..300).contains(&gone.status),
        "{label}: {}",
        gone.status
    );
    let removed = rig.sync(Some(&seen.next)).await;
    assert_eq!(
        removed.removed,
        std::slice::from_ref(&id),
        "{label}: the 404 entry removes the row"
    );
    assert!(removed.changed.is_empty());
    eprintln!("  step 5 ok: {label}");

    verified_delete(server, card, raw, uid, &listed_path, &id, &label).await;
}

async fn scenario(server: Option<Server>, card: bool) {
    let Some(server) = server else {
        eprintln!("skipping: the server's *_HTTP_ADDR or HREF_* is unset");
        return;
    };
    let _serial = SERIAL.lock().await;
    let raw = Raw::new(&server);
    prepare(&server, card, &raw).await;
    let rig = Rig::connect(&server, card).await;
    assert!(
        rig.collection().ends_with(&format!("/{COLLECTION}/")),
        "{}",
        rig.collection()
    );
    for (uid, name) in names() {
        lifecycle(&server, card, &raw, &rig, &uid, name).await;
    }
    collection_steps(&server, card, &raw, &rig).await;
    finish(&server, card, &raw).await;
}

#[tokio::test]
async fn stalwart_events() {
    scenario(href_spelling::stalwart(), false).await;
}

#[tokio::test]
async fn stalwart_contacts() {
    scenario(href_spelling::stalwart(), true).await;
}

#[tokio::test]
async fn sabredav_events() {
    scenario(href_spelling::sabredav(), false).await;
}

#[tokio::test]
async fn sabredav_contacts() {
    scenario(href_spelling::sabredav(), true).await;
}

#[tokio::test]
async fn nextcloud_events() {
    scenario(href_spelling::nextcloud(), false).await;
}

#[tokio::test]
async fn nextcloud_contacts() {
    scenario(href_spelling::nextcloud(), true).await;
}

#[tokio::test]
async fn icloud_events() {
    scenario(href_spelling::cloud("icloud", false), false).await;
}

#[tokio::test]
async fn fastmail_events() {
    scenario(href_spelling::cloud("fastmail", false), false).await;
}

#[tokio::test]
async fn fastmail_contacts() {
    scenario(href_spelling::cloud("fastmail", true), true).await;
}
