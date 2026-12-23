//! How a pass over the account's mail pages.

use super::*;

/// The number of messages upserted across a drained pass's chunks.
fn upserted(chunks: &[EmailChunk]) -> usize {
    chunks.iter().map(|c| c.changed.len()).sum()
}

/// A synthetic `Email/query`+`Email/get` page response (one minimal email per id),
/// so snapshot paging can be driven offline without a multi-page fixture.
fn email_query_page(ids: &[&str], position: usize, total: usize) -> Value {
    let list: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "id": id, "mailboxIds": { "a": true } }))
        .collect();
    json!({
        "methodResponses": [
            ["Email/query", { "accountId": "c", "queryState": "q", "position": position, "ids": ids, "total": total }, "0"],
            ["Email/get", { "accountId": "c", "state": "sX", "list": list, "notFound": [] }, "1"]
        ]
    })
}

/// A synthetic ids-only `Email/query` response: one page of the listing that closes a walk of
/// more than one page.
fn email_listing_page(ids: &[&str], position: usize, total: Option<usize>) -> Value {
    let mut query =
        json!({ "accountId": "c", "queryState": "q", "position": position, "ids": ids });
    if let Some(total) = total {
        query["total"] = json!(total);
    }
    json!({ "methodResponses": [["Email/query", query, "0"]] })
}

#[tokio::test]
async fn email_snapshot_pages_chain_until_exhausted() {
    // Three emails over two internal pages of two (fetch_batch = 2): the stream drains
    // both and yields a reconciling pass whose present set covers all three.
    let p = provider(vec![
        email_query_page(&["e1", "e2"], 0, 3),
        email_query_page(&["e3"], 2, 3),
        email_listing_page(&["e1", "e2"], 0, Some(3)),
        email_listing_page(&["e3"], 2, Some(3)),
    ]);

    let chunks = drain(p.stream_email(&account(), None, SyncWindow::full().into(), 2, 0)).await;
    assert_eq!(upserted(&chunks), 3);
    let present: usize = chunks.iter().map(|c| c.present.len()).sum();
    assert_eq!(present, 3, "every snapshot id rides the reconcile chunks");
    // The pass total shows from the first commit; the last chunk tombstones+advances.
    assert_eq!(chunks[0].total, Some(3));
    assert!(chunks.last().unwrap().is_reconcile_final());
}

#[tokio::test]
async fn email_snapshot_without_total_pages_until_a_short_page() {
    // A server that omits `total` (no `calculateTotal` support): paging must keep
    // going while pages come back full and stop on the first short page.
    let page = |ids: &[&str]| {
        let list: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "id": id, "mailboxIds": { "a": true } }))
            .collect();
        json!({
            "methodResponses": [
                ["Email/query", { "accountId": "c", "queryState": "q", "position": 0, "ids": ids }, "0"],
                ["Email/get", { "accountId": "c", "state": "sX", "list": list, "notFound": [] }, "1"]
            ]
        })
    };
    let p = provider(vec![
        page(&["e1", "e2"]),
        page(&["e3"]),
        email_listing_page(&["e1", "e2"], 0, None),
        email_listing_page(&["e3"], 0, None),
    ]);

    let chunks = drain(p.stream_email(&account(), None, SyncWindow::full().into(), 2, 0)).await;
    assert_eq!(chunks[0].total, None, "no total advertised");
    assert_eq!(upserted(&chunks), 3, "both pages drained despite no total");
}

#[tokio::test]
async fn email_delta_pages_follow_has_more_changes() {
    // Page one reports more changes and resolves a created id; page two finishes
    // and reports a destroy. The continuation resumes from page one's newState.
    let page1 = json!({
        "methodResponses": [
            ["Email/changes", { "newState": "s2", "hasMoreChanges": true, "created": ["e1"], "updated": [], "destroyed": [] }, "0"],
            ["Email/get", { "state": "s2", "list": [{ "id": "e1", "mailboxIds": { "a": true } }], "notFound": [] }, "1"],
            ["Email/get", { "state": "s2", "list": [], "notFound": [] }, "2"]
        ]
    });
    let page2 = json!({
        "methodResponses": [
            ["Email/changes", { "newState": "s3", "hasMoreChanges": false, "created": [], "updated": [], "destroyed": ["e0"] }, "0"],
            ["Email/get", { "state": "s3", "list": [], "notFound": [] }, "1"],
            ["Email/get", { "state": "s3", "list": [], "notFound": [] }, "2"]
        ]
    });
    let p = provider(vec![page1, page2]);

    let chunks = drain(p.stream_email(
        &account(),
        Some(&SyncState::new("s1")),
        SyncWindow::full().into(),
        1,
        0,
    ))
    .await;
    // An additive delta: one created upsert, one destroyed key, advancing to s3.
    assert_eq!(upserted(&chunks), 1);
    let removed: usize = chunks.iter().map(|c| c.removed.len()).sum();
    assert_eq!(removed, 1);
    let last = chunks.last().unwrap();
    assert!(!last.is_reconcile_final(), "a delta never tombstones");
    assert_eq!(last.advance_to.as_ref().unwrap().as_str(), "s3");
    assert!(
        !last.is_cut_short(),
        "a delta that reached its end is whole"
    );
}

#[tokio::test]
async fn a_delta_that_ends_early_past_its_first_page_says_so() {
    // Page two meets `cannotCalculateChanges`: the pass ends at page one's state, cut short.
    let page1 = json!({
        "methodResponses": [
            ["Email/changes", { "newState": "s2", "hasMoreChanges": true, "created": ["e1"], "updated": [], "destroyed": [] }, "0"],
            ["Email/get", { "state": "s2", "list": [{ "id": "e1", "mailboxIds": { "a": true } }], "notFound": [] }, "1"],
            ["Email/get", { "state": "s2", "list": [], "notFound": [] }, "2"]
        ]
    });
    let stuck =
        json!({ "methodResponses": [["error", { "type": "cannotCalculateChanges" }, "0"]] });
    let p = provider(vec![page1, stuck]);
    let chunks = drain(p.stream_email(
        &account(),
        Some(&SyncState::new("s1")),
        SyncWindow::full().into(),
        1,
        0,
    ))
    .await;
    let last = chunks.last().unwrap();
    assert_eq!(last.advance_to.as_ref().unwrap().as_str(), "s2");
    assert!(last.is_cut_short() && upserted(&chunks) == 1);
}
