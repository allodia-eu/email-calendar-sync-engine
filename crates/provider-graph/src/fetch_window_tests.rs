use engine_provider::MessageDetail;
use serde_json::json;

use super::*;
use crate::{
    readable::Unreadable,
    test_support::{fake_client, fake_client_logged},
};

fn inbox() -> MailboxId {
    MailboxId::try_from("folder-inbox").unwrap()
}

fn page(received: &[&str], more: bool) -> Value {
    let value: Vec<Value> = received
        .iter()
        .map(|at| {
            json!({
                "id": format!("at {at}"),
                "parentFolderId": "folder-inbox",
                "receivedDateTime": at,
            })
        })
        .collect();
    let mut page = json!({ "value": value });
    if more {
        page["@odata.nextLink"] = json!("https://graph.test/not-followed-by-date?$skip=2");
    }
    page
}

fn listing<'a>(client: &'a GraphClient, folder: &'a MailboxId) -> WindowListing<'a> {
    let reading = Reading {
        detail: MessageDetail::Identity,
        names: &[],
        unreadable: Unreadable::Fails,
        gone: None,
    };
    let floor = CalendarDate::new(2026, 4, 1).unwrap();
    WindowListing::new(client, folder, floor, reading, 2)
}

/// The second page is asked for by the date the first ended at, a second later, and the server's
/// own link is not followed.
#[tokio::test]
async fn each_page_is_asked_for_by_date() {
    let first = page(&["2026-04-09T10:00:00Z", "2026-04-08T23:59:59Z"], true);
    let last = page(&["2026-04-08T23:59:59Z", "2026-04-02T08:00:00Z"], false);
    let (client, _, requests) =
        fake_client_logged(vec![("%20lt%20", Ok(last)), ("/messages?", Ok(first))]);
    let folder = inbox();
    let mut listing = listing(&client, &folder);
    assert_eq!(listing.next().await.unwrap().rest, Rest::More);
    let end = listing.next().await.unwrap();
    assert_eq!((end.messages.len(), end.rest), (2, Rest::Nothing));

    let requests = requests.lock().unwrap();
    let asked: Vec<&str> = (requests.iter())
        .map(|(_, url, _)| url.split_once("&$filter=").unwrap().1)
        .collect();
    assert_eq!(
        asked,
        [
            "receivedDateTime%20ge%202026-04-01T00:00:00Z\
             &$orderby=receivedDateTime%20desc&$top=2",
            "receivedDateTime%20ge%202026-04-01T00:00:00Z\
             %20and%20receivedDateTime%20lt%202026-04-09T00:00:00Z\
             &$orderby=receivedDateTime%20desc&$top=2",
        ]
    );
}

/// A page that cannot say how far it reached is asked for once more at the largest size, and from
/// there the server's own links are followed, each of them once.
#[tokio::test]
async fn a_page_that_reaches_no_further_is_followed_by_the_servers_links() {
    let rising = page(&["2026-04-08T10:00:00Z", "2026-04-09T10:00:00Z"], true);
    let undated = page(&["2026-04-09T10:00:00Z", "no date"], true);
    for unusable in [rising, undated, page(&[], true)] {
        let last = page(&["2026-04-02T08:00:00Z"], false);
        for (linked, rest) in [
            (last, vec![Rest::More, Rest::Unproven]),
            // A page that links to itself.
            (unusable.clone(), vec![Rest::More, Rest::Unproven]),
        ] {
            let (client, _, requests) = fake_client_logged(vec![
                ("/not-followed-by-date", Ok(linked)),
                ("/messages?", Ok(unusable.clone())),
            ]);
            let folder = inbox();
            let mut listing = listing(&client, &folder);
            let mut met = Vec::new();
            while met.last().is_none_or(|rest| *rest == Rest::More) {
                met.push(listing.next().await.unwrap().rest);
            }
            assert_eq!(met, rest);
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(requests[1].1.ends_with("&$top=1000"));
        }
    }
}

#[tokio::test]
async fn the_count_is_asked_for_under_the_same_filter() {
    for (answer, count) in [(json!({ "@odata.count": 7 }), Some(7)), (json!({}), None)] {
        let (client, _, requests) = fake_client_logged(vec![("/messages?", Ok(answer))]);
        let folder = inbox();
        assert_eq!(listing(&client, &folder).count().await.unwrap(), count);
        assert_eq!(
            requests.lock().unwrap()[0].1,
            "https://graph.test/me/mailFolders/folder-inbox/messages?$count=true&$top=1\
             &$select=id&$filter=receivedDateTime%20ge%202026-04-01T00:00:00Z"
        );
    }
}

#[tokio::test]
async fn an_answer_that_is_no_listing_is_an_error() {
    let client = fake_client(vec![("/messages?", json!({}))]);
    let folder = inbox();
    let error = listing(&client, &folder).next().await.unwrap_err();
    assert!(matches!(error, GraphError::Protocol { .. }), "{error:?}");
}
