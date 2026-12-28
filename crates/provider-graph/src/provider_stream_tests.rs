//! A folder's message pass: snapshot and delta, paging, chunking, and the recovery when a stored
//! deltaLink has aged out.

use engine_provider::{
    Account, Bridged, Checkpoint, Collected, FeedTuning, ListedAfter, PassMode, Stopped,
};

use super::*;

#[tokio::test]
async fn snapshot_stream_reconciles_and_chunks_a_single_page() {
    // The initial pass (no cursor) is a snapshot → a reconciling pass whose present
    // set drives end-of-pass tombstoning. `chunk_size = 2` splits the 3-message page
    // into two content chunks, then a final marker tombstones and advances.
    let provider = GraphProvider::new(
        fake_client(vec![("messages/delta", json(SNAPSHOT))]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );

    let chunks = drain(&provider, None, 2).await;
    assert_eq!(upserted(&chunks), 3);
    let present: usize = chunks.iter().map(|c| c.present.len()).sum();
    assert_eq!(present, 3, "every snapshot id rides the reconcile chunks");
    // Graph consumer delta advertises no total, and only the final chunk advances.
    assert_eq!(chunks[0].total, None);
    assert_eq!(
        chunks.iter().filter(|c| c.advance_to.is_some()).count(),
        1,
        "intermediate chunks hold the cursor"
    );
    let last = chunks.last().unwrap();
    assert!(last.is_reconcile_final());
    assert!(
        last.advance_to
            .as_ref()
            .unwrap()
            .as_str()
            .contains("deltatoken")
    );
}

#[tokio::test]
async fn snapshot_stream_drains_multiple_pages() {
    // Page one reports an `@odata.nextLink`; page two is terminal (`@odata.deltaLink`).
    // The stream drains both before the final marker (skiptoken route first, so it
    // wins over the initial `messages/delta` substring match).
    let page1 = delta_page(
        &["m1"],
        "@odata.nextLink",
        "https://graph.microsoft.com/v1.0/me/mailFolders/folder-inbox/messages/delta?$skiptoken=PAGE2",
    );
    let page2 = delta_page(
        &["m2"],
        "@odata.deltaLink",
        "https://graph.microsoft.com/v1.0/me/mailFolders/folder-inbox/messages/delta?$deltatoken=FINAL",
    );
    let provider = GraphProvider::new(
        fake_client(vec![("skiptoken=PAGE2", page2), ("messages/delta", page1)]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );

    let chunks = drain(&provider, None, 0).await;
    assert_eq!(upserted(&chunks), 2, "both pages drained");
    let present: usize = chunks.iter().map(|c| c.present.len()).sum();
    assert_eq!(present, 2);
    let last = chunks.last().unwrap();
    assert!(last.is_reconcile_final());
    assert!(
        last.advance_to
            .as_ref()
            .unwrap()
            .as_str()
            .contains("deltatoken=FINAL")
    );
}

#[tokio::test]
async fn delta_stream_is_additive_and_advances_to_the_delta_link() {
    // A pass resumed from a cursor is a delta → additive (never tombstones). A full
    // changed entry (with `@odata.etag`) is used directly, and the terminal
    // `@odata.deltaLink` becomes the advanced cursor.
    let cursor = SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta-token-1");
    let provider = GraphProvider::new(
        fake_client(vec![("delta-token-1", json(CHANGED_FULL))]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );

    let chunks = drain(&provider, Some(&cursor), 0).await;
    assert_eq!(upserted(&chunks), 1);
    assert_eq!(chunks.iter().map(|c| c.present.len()).sum::<usize>(), 0);
    let last = chunks.last().unwrap();
    assert_eq!(last.mode, PassMode::Additive);
    assert!(!last.is_reconcile_final(), "a delta never tombstones");
    assert!(
        last.advance_to
            .as_ref()
            .unwrap()
            .as_str()
            .contains("deltatoken")
    );
}

/// A page fails whole and its cursor stays where it was, so a message that failed one would stop
/// its folder's sync at the same place every time.
#[tokio::test]
async fn a_message_with_an_unreadable_date_does_not_stop_its_folder() {
    let mut page = json(CHANGED_FULL);
    page["value"][0]["receivedDateTime"] = jval!("not-a-date");
    let cursor = SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta-token-1");
    let provider = GraphProvider::new(
        fake_client(vec![("delta-token-1", page)]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );
    let chunks = drain(&provider, Some(&cursor), 0).await;
    assert_eq!(upserted(&chunks), 1);
    assert!(chunks.last().unwrap().advance_to.is_some());
}

/// The body Graph actually returns once a stored deltaLink has aged out.
fn sync_state_not_found() -> serde_json::Value {
    jval!({
        "error": {
            "code": "SyncStateNotFound",
            "message": "The sync state generation is not found; generation=108;[highest=143]."
        }
    })
}

#[tokio::test]
async fn an_aged_out_delta_link_restarts_the_pass_as_a_full_snapshot() {
    // Graph expires a stored deltaLink and answers `410 SyncStateNotFound`. That cursor can
    // never produce a delta again, so the pass has to drop it and re-enumerate the folder.
    // Without that the folder is wedged for good: every pass replays the same dead cursor,
    // upserts nothing, and no new mail is ever delivered again.
    let cursor =
        SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta?$deltatoken=STALE");
    let provider = GraphProvider::new(
        fake_client_fallible(vec![
            ("deltatoken=STALE", Err((410, sync_state_not_found()))),
            ("messages/delta", Ok(json(SNAPSHOT))),
        ]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );

    let chunks = drain(&provider, Some(&cursor), 0).await;

    assert_eq!(
        upserted(&chunks),
        3,
        "the folder re-enumerated from scratch"
    );
    let last = chunks.last().unwrap();
    assert_eq!(
        last.mode,
        PassMode::Reconcile,
        "the recovered pass is a snapshot, so it reconciles instead of appending"
    );
    assert_eq!(
        chunks.iter().map(|c| c.present.len()).sum::<usize>(),
        3,
        "every re-enumerated id rides the present set the tombstoning is computed against"
    );
    assert!(
        !last.advance_to.as_ref().unwrap().as_str().contains("STALE"),
        "the dead cursor is replaced, never re-persisted"
    );
}

#[tokio::test]
async fn the_resync_restarts_the_whole_pass_so_every_page_feeds_the_present_set() {
    // Guards the *shape* of the recovery, not just that it recovers. Recovering only the one
    // failing call (refetching it without the cursor while later pages still carried it)
    // would leave those later pages classed `Delta`, contributing nothing to `present`, while
    // the pass as a whole reconciles from page one. End-of-pass tombstoning would then delete
    // every message those pages returned: a sync stall turned into data loss. So after the
    // fallback, *both* pages must feed `present`.
    let page1 = delta_page(
        &["m1"],
        "@odata.nextLink",
        "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$skiptoken=PAGE2",
    );
    let page2 = delta_page(
        &["m2"],
        "@odata.deltaLink",
        "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=FRESH",
    );
    let cursor = SyncState::new(
        "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=STALE",
    );
    let provider = GraphProvider::new(
        fake_client_fallible(vec![
            ("deltatoken=STALE", Err((410, sync_state_not_found()))),
            ("skiptoken=PAGE2", Ok(page2)),
            ("messages/delta", Ok(page1)),
        ]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );

    let chunks = drain(&provider, Some(&cursor), 0).await;

    assert_eq!(
        upserted(&chunks),
        2,
        "both pages of the restarted pass drained"
    );
    assert_eq!(
        chunks.iter().map(|c| c.present.len()).sum::<usize>(),
        2,
        "page two feeds `present` too, or the reconcile tombstones it"
    );
    assert!(chunks.last().unwrap().is_reconcile_final());
}

/// What the server destroyed while the deltaLink aged out is in no delta, so a host reading the
/// folder as an account's feed has to learn that this pass was a listing.
#[tokio::test]
async fn an_aged_out_delta_link_reads_as_a_listing_not_as_a_delta() {
    let link = "https://graph.test/me/mailFolders/folder-inbox/delta?$deltatoken=STORED";
    let read = async |from: Option<&str>, stored| {
        let provider = GraphProvider::new(
            fake_client_fallible(vec![
                ("deltatoken=STORED", stored),
                ("messages/delta", Ok(json(SNAPSHOT))),
            ]),
            MailboxId::try_from("folder-inbox").unwrap(),
        );
        let bridged = Bridged::new(provider, account());
        let feed = bridged.mail_feed().unwrap();
        let scope = feed.scopes().remove(0);
        let from = from.map(|link| Checkpoint::new(scope.clone(), SyncState::new(link)));
        let (window, tuning) = (SyncWindow::full().into(), FeedTuning::default());
        match Collected::read(feed, &scope, from.as_ref(), window, tuning).await {
            Ok(Collected::Unfinished(part)) => part.why(),
            other => panic!("a bridged pass that proves nothing: {other:?}"),
        }
    };
    let aged_out = || Err((410, sync_state_not_found()));
    let delta = read(Some(link), Ok(json(CHANGED_FULL))).await;
    assert_eq!(delta, Stopped::Unproven);
    let replaced = read(Some(link), aged_out()).await;
    assert_eq!(replaced, Stopped::Listed(ListedAfter::LostCheckpoint));
    let first = read(None, aged_out()).await;
    assert_eq!(first, Stopped::Listed(ListedAfter::NoCheckpoint));
}

/// A delta of the filtered cap's length or more is additive and ends at the new link as any other,
/// but unproven and cut short: nothing later names what the cap left out.
#[tokio::test]
async fn a_delta_as_long_as_the_filtered_cap_ends_unproven() {
    let cursor = SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta-token-1");
    let fresh = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=B";
    for (named, unproven) in [
        (4_999, None),
        (5_000, Some(ListedAfter::LostCheckpoint)),
        (5_001, Some(ListedAfter::LostCheckpoint)),
    ] {
        let entries: Vec<_> = (0..named)
            .map(|n| jval!({ "id": format!("m{n}"), "@removed": { "reason": "deleted" } }))
            .collect();
        let page = jval!({ "value": entries, "@odata.deltaLink": fresh });
        let provider = GraphProvider::new(
            fake_client(vec![("delta-token-1", page)]),
            MailboxId::try_from("folder-inbox").unwrap(),
        );
        let chunks = drain(&provider, Some(&cursor), 0).await;
        assert_eq!(chunks.iter().map(|c| c.removed.len()).sum::<usize>(), named);
        assert!(chunks.iter().all(|c| c.mode == PassMode::Additive));
        let last = chunks.last().unwrap();
        assert_eq!(last.advance_to, Some(SyncState::new(fresh)));
        assert_eq!(last.unproven(), unproven, "{named}");
        assert_eq!(last.is_cut_short(), unproven.is_some(), "{named}");
    }
}

/// A delta whose last page has no link ends additive at the cursor it began from, so the next pass
/// asks from there again.
#[tokio::test]
async fn a_delta_without_a_new_link_ends_at_the_cursor_it_began_from() {
    let cursor = SyncState::new("https://graph.test/me/mailFolders/folder-inbox/delta-token-1");
    let mut page = delta_page(&["m1"], "@odata.deltaLink", "");
    page.as_object_mut().unwrap().remove("@odata.deltaLink");
    let provider = GraphProvider::new(
        fake_client(vec![("delta-token-1", page)]),
        MailboxId::try_from("folder-inbox").unwrap(),
    );
    let chunks = drain(&provider, Some(&cursor), 0).await;
    assert_eq!(upserted(&chunks), 1);
    let last = chunks.last().unwrap();
    assert_eq!(last.mode, PassMode::Additive);
    assert_eq!(last.advance_to, Some(cursor));
    assert!(!last.is_cut_short());
    assert_eq!(last.unproven(), None);
}
