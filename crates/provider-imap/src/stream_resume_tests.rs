//! A backfill that carries on where an interrupted one stopped, and how it ends.

use engine_provider::ListedAfter;

use super::*;

#[tokio::test]
async fn a_backfill_resumes_below_its_watermark() {
    // A prior cursor at watermark 6 means UIDs 6..=8 are already synced; the resume
    // fetches only below it (high = 5), newest-first: groups 3:5, 1:2.
    let select = select_resp("a2", 1000, 9, 8);
    let server = script(&[
        GREETING,
        LOGIN_OK,
        &select,
        &fetch_resp("a3", &[3, 4, 5]),
        &fetch_resp("a4", &[1, 2]),
        "* SEARCH 1 2 3 4 5 6 7 8\r\na5 OK done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;

    let chunks = drain(&mut conn, Some("v1000;n9;g2;b6"), 3, 0).await;
    // Two group chunks (last completes); the already-synced group (6:8) is NOT refetched.
    assert_eq!(chunks.len(), 2);
    assert_eq!(key_of(&chunks[0], 0), "imap:v1000:u3@INBOX");
    assert_eq!(
        chunks[0].advance_to.as_ref().unwrap().as_str(),
        "v1000;n9;g2;b3"
    );
    // No `;r`: a resumed backfill did not reconcile, so the next pass may not skip the folder.
    assert_eq!(
        chunks[1].advance_to.as_ref().unwrap().as_str(),
        "v1000;n9;g2"
    );
    // A resume saw only part of the set this session, so it completes additively (no
    // tombstone) rather than reconciling against a partial present set.
    assert!(chunks.iter().all(|c| !c.is_reconcile_final()));
    // Nor can it say which messages are gone, and a host that decides from the pass is told so.
    let unproven = |chunk: &EmailChunk| chunk.unproven();
    assert_eq!(
        chunks.iter().map(unproven).collect::<Vec<_>>(),
        [None, Some(ListedAfter::NoCheckpoint)]
    );
    let sent = written(&recorded);
    assert!(
        !sent.contains("UID FETCH 6:8"),
        "already-synced group not refetched"
    );
    assert!(sent.contains("UID FETCH 3:5"));
}

/// A cursor of an older sync starts the folder over. Interrupted after its first group, that
/// backfill is resumed from a cursor of this one, which has to remember the older: with QRESYNC the
/// deltas that follow never tell what was expunged between the two.
#[tokio::test]
async fn a_resumed_backfill_remembers_the_cursor_it_replaced() {
    let select = select_resp("a2", 1000, 9, 8);
    let server = script(&[
        GREETING,
        LOGIN_OK,
        &select,
        &fetch_resp("a3", &[6, 7, 8]),
        &fetch_resp("a4", &[3, 4, 5]),
        &fetch_resp("a5", &[1, 2]),
    ]);
    let (mut conn, _) = logged_in(server).await;
    let started = drain(&mut conn, Some("v1000;n9;m41"), 3, 0).await;
    let reached = started[0].advance_to.clone().unwrap();
    assert_eq!(reached.as_str(), "v1000;n9;g2;x;b6");

    // Resumed with groups left, and with none.
    for (cursor, groups) in [(reached.as_str(), 2), ("v1000;n9;g2;x;b1", 0)] {
        let rest = [fetch_resp("a3", &[3, 4, 5]), fetch_resp("a4", &[1, 2])];
        let mut server = vec![GREETING, LOGIN_OK, &select];
        server.extend(rest[..groups].iter().map(String::as_str));
        server.push("* SEARCH 1 2 3 4 5 6 7 8\r\na5 OK done\r\n");
        let server = script(&server);
        let (mut conn, recorded) = logged_in(server).await;
        let chunks = drain(&mut conn, Some(cursor), 3, 0).await;
        let last = chunks.last().unwrap();
        assert_eq!(last.unproven(), Some(ListedAfter::LostCheckpoint));
        assert_eq!(last.advance_to.as_ref().unwrap().as_str(), "v1000;n9;g2");
        assert!(!last.is_reconcile_final());
        assert_eq!(written(&recorded).matches("UID FETCH").count(), groups);
    }
}
