//! Gated live: the count and the date-paged listing of a window, against the filtered delta over
//! the same window.
//!
//! Beside the code and not in `tests/`, because a whole pass reads the listing only where Graph cut
//! its delta, which it was not seen to do. Reads only, and prints counts only. Whether Graph cuts
//! the delta shows on a mailbox with more than 5,000 messages in one top-level folder: `delta` is
//! then lower than `$count`. Skips unless `GRAPH_ACCESS_TOKEN` is set, and passes over a folder
//! whose count changes while it is read.

use std::collections::BTreeSet;

use engine_core::{ids::AccountId, sync::SyncWindow};
use engine_provider::{MessageDetail, PageToken, Provider};
use futures_util::StreamExt;

use super::{
    super::{ListedPage, listed_page, page_size, well_known_id},
    *,
};
use crate::{GraphProvider, readable::Unreadable};

const READING: Reading<'static> = Reading {
    detail: MessageDetail::Identity,
    names: &[],
    unreadable: Unreadable::Fails,
    gone: None,
};

fn client() -> Option<GraphClient> {
    let token = std::env::var("GRAPH_ACCESS_TOKEN").ok()?;
    let client = GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    );
    Some(client.expect("client"))
}

/// The top-level folder with the most messages, and a floor that leaves about 5,000 of them.
async fn fullest_folder(client: &GraphClient) -> (MailboxId, CalendarDate) {
    let url = client.url("/mailFolders?$top=100&$select=id,totalItemCount");
    let folders = client.all_values(&url, "mailFolders").await.unwrap();
    let fullest = folders
        .iter()
        .max_by_key(|folder| folder["totalItemCount"].as_u64())
        .expect("a mailbox has folders");
    let folder = MailboxId::try_from(fullest["id"].as_str().unwrap()).unwrap();
    let url = client.url(&format!(
        "/mailFolders/{}/messages?$select=receivedDateTime{NEWEST_FIRST}&$top=1&$skip=5000",
        folder.as_str()
    ));
    let page = client.get(&url).await.unwrap();
    let floor = page["value"][0]["receivedDateTime"].as_str().map(|at| {
        let at: UtcDateTime = at.parse().unwrap();
        CalendarDate::new(at.year(), at.month(), at.day()).unwrap()
    });
    (folder, floor.unwrap_or_else(everything))
}

fn everything() -> CalendarDate {
    CalendarDate::new(2000, 1, 1).unwrap()
}

#[tokio::test]
async fn live_the_count_and_the_listing_name_every_message_the_delta_does() {
    let Some(client) = client() else {
        eprintln!("skipping: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let deleted = well_known_id(&client, "deleteditems").await.unwrap();
    let fullest = fullest_folder(&client).await.0;
    for (name, folder) in [("fullest", fullest), ("Deleted Items", deleted)] {
        let floor = everything();
        let of = |size| WindowListing::new(&client, &folder, floor, READING, size);
        let count = of(1).count().await.unwrap().expect("a count");

        let (mut delta, mut entries, mut next) = (BTreeSet::new(), 0, None::<PageToken>);
        loop {
            let (page, floor) = (next.as_ref(), Some(floor));
            let ListedPage {
                page, without_id, ..
            } = listed_page(&client, &folder, None, page, floor, READING, 0)
                .await
                .unwrap();
            entries += page.present.len();
            delta.extend(page.present);
            for key in &without_id {
                delta.remove(key);
            }
            next = page.next_page;
            if next.is_none() {
                break;
            }
        }

        // Small pages on a small folder, so that it takes several.
        let mut listing = of(if count > 1_000 { page_size(0) } else { 7 });
        let (mut listed, mut pages, mut rest) = (BTreeSet::new(), 0, Rest::More);
        while rest == Rest::More {
            let page = listing.next().await.unwrap();
            pages += 1;
            listed.extend(page.messages.iter().map(|message| message.id.key().clone()));
            rest = page.rest;
        }
        eprintln!(
            "{name}: $count {count}, delta {} of {entries} entries, listing {} in {pages} pages",
            delta.len(),
            listed.len()
        );
        if of(1).count().await.unwrap() != Some(count) {
            eprintln!("{name} changed meanwhile");
            continue;
        }
        assert_eq!(rest, Rest::Nothing);
        assert_eq!(listed.len(), count);
        assert!(delta.is_subset(&listed));
    }
}

/// A pass as a host runs it, and then the check on a delta that is taken to have ended after its
/// first page.
#[tokio::test]
async fn live_a_window_is_read_whole_from_a_whole_delta_and_from_a_cut_one() {
    let Some(client) = client() else {
        eprintln!("skipping: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let (folder, floor) = fullest_folder(&client).await;
    let listing = || WindowListing::new(&client, &folder, floor, READING, page_size(0));
    let count = listing().count().await.unwrap().expect("a count");

    let provider = GraphProvider::new(client.clone(), folder.clone())
        .with_message_detail(MessageDetail::Identity);
    let account = AccountId::try_from("live").unwrap();
    let window = SyncWindow::since(floor).into();
    let mut stream = provider.stream_email(&account, None, window, 0, 0);
    let (mut present, mut named, mut reconciles) = (BTreeSet::new(), 0, false);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        named += chunk.present.len();
        reconciles = chunk.is_reconcile_final();
        present.extend(chunk.present);
    }

    let (batch, reading) = (count.div_ceil(3).max(1), READING);
    let ListedPage {
        page: first,
        without_id,
        ..
    } = listed_page(&client, &folder, None, None, Some(floor), reading, batch)
        .await
        .unwrap();
    let mut listed = Listed::default();
    listed.add(&first, without_id);
    let (from_delta, mut left_out) = (first.changed.len(), 0);
    let mut check = WindowCheck::new(listing(), listed);
    while let Some(page) = check.next().await.unwrap() {
        left_out += page.messages.len();
    }
    eprintln!(
        "$count {count}; a pass named {} messages {named} times; cut after {from_delta}, the \
         check found {left_out}",
        present.len()
    );
    if listing().count().await.unwrap() != Some(count) {
        eprintln!("the folder changed meanwhile");
        return;
    }
    assert!(reconciles);
    assert!(present.len() >= count);
    assert!(check.is_whole());
    assert_eq!(from_delta + left_out, present.len());
}
