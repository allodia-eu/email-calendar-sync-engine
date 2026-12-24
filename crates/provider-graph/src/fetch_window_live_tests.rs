//! Gated live: the date-paged listing of a window against the server's own `$count` and the
//! filtered delta over the same window, on the account's fullest top-level folder.
//!
//! Reads only, and prints counts only. Whether Graph cuts the delta shows on a mailbox with more
//! than 5,000 messages in that folder; the listing is checked on any. Skips unless
//! `GRAPH_ACCESS_TOKEN` is set.

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, ProviderKey},
    sync::SyncWindow,
};
use engine_provider::{MessageDetail, Provider};
use futures_util::StreamExt;

use super::{
    super::{messages_page, page_size},
    *,
};
use crate::GraphProvider;

const READING: Reading<'static> = Reading {
    detail: MessageDetail::Identity,
    names: &[],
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

/// The top-level folder with the most messages, and how many it has.
async fn fullest_folder(client: &GraphClient) -> (MailboxId, u64) {
    let url = client.url("/mailFolders?$top=100&$select=id,totalItemCount");
    let folders = client.all_values(&url, "mailFolders").await.unwrap();
    let fullest = folders
        .iter()
        .max_by_key(|folder| folder["totalItemCount"].as_u64())
        .expect("a mailbox has folders");
    let id = MailboxId::try_from(fullest["id"].as_str().unwrap()).unwrap();
    (id, fullest["totalItemCount"].as_u64().unwrap())
}

/// The server's own count of the messages in `folder` from `floor` on.
async fn count(client: &GraphClient, folder: &MailboxId, floor: CalendarDate) -> usize {
    let url = client.url(&format!(
        "/mailFolders/{}/messages?$count=true&$top=1&$select=id{}",
        folder.as_str(),
        since_filter(floor),
    ));
    let page = client.get(&url).await.unwrap();
    let count = page["@odata.count"].as_u64().expect("a count");
    usize::try_from(count).unwrap()
}

fn keys(messages: &[Message]) -> impl Iterator<Item = ProviderKey> {
    messages.iter().map(|message| message.id.key().clone())
}

#[tokio::test]
async fn live_the_date_paged_listing_names_every_message_in_the_window() {
    let Some(client) = client() else {
        eprintln!("skipping: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let (folder, _) = fullest_folder(&client).await;
    let floor = CalendarDate::new(2000, 1, 1).unwrap();
    let count = count(&client, &folder, floor).await;

    let mut delta = BTreeSet::new();
    let mut next = None;
    loop {
        let (page, floor) = (next.as_ref(), Some(floor));
        let page = messages_page(&client, &folder, None, page, floor, READING, 0)
            .await
            .unwrap();
        delta.extend(page.present);
        next = page.next_page;
        if next.is_none() {
            break;
        }
    }

    // Small pages on a small folder, so that it takes several.
    let size = if count > 1_000 { page_size(0) } else { 7 };
    let mut listing = WindowListing::new(&client, &folder, floor, READING, size);
    let (mut listed, mut pages) = (BTreeSet::new(), 0);
    loop {
        let page = listing.next().await.unwrap();
        pages += 1;
        listed.extend(keys(&page.messages));
        if page.rest != Rest::More {
            assert_eq!(page.rest, Rest::Nothing);
            break;
        }
    }
    let delta_count = delta.len();
    eprintln!(
        "$count {count}, delta {delta_count}, listing {} in {pages} pages",
        listed.len()
    );
    assert_eq!(listed.len(), count);
    assert!(delta.is_subset(&listed));
    assert!(
        delta == listed || may_be_capped(delta_count),
        "the delta was cut at a length the adapter does not check"
    );
}

/// A whole pass over a window of about 5,000 messages, which the adapter reads a second time by
/// date before it says what is gone.
#[tokio::test]
async fn live_a_pass_near_the_cap_lists_its_window_whole() {
    let Some(client) = client() else {
        eprintln!("skipping: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let (folder, held) = fullest_folder(&client).await;
    if held <= 5_100 {
        eprintln!("skipping: the fullest folder holds {held} messages");
        return;
    }
    let url = client.url(&format!(
        "/mailFolders/{}/messages?$select=receivedDateTime{NEWEST_FIRST}&$top=1&$skip=5000",
        folder.as_str()
    ));
    let page = client.get(&url).await.unwrap();
    let at: UtcDateTime = page["value"][0]["receivedDateTime"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let floor = CalendarDate::new(at.year(), at.month(), at.day()).unwrap();
    let count = count(&client, &folder, floor).await;
    assert!(may_be_capped(count), "a day of {count} messages");

    let provider = GraphProvider::new(client, folder).with_message_detail(MessageDetail::Identity);
    let account = AccountId::try_from("live").unwrap();
    let window = SyncWindow::since(floor).into();
    let mut stream = provider.stream_email(&account, None, window, 0, 0);
    let (mut present, mut changed, mut named) = (BTreeSet::new(), 0, 0);
    let mut reconciles = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        changed += chunk.changed.len();
        named += chunk.present.len();
        reconciles = chunk.is_reconcile_final();
        present.extend(chunk.present);
    }
    eprintln!("$count {count}, handed over {changed}, named {named} times");
    assert_eq!((present.len(), changed), (count, count));
    assert!(named >= 2 * count, "the window was listed twice");
    assert!(reconciles);
}
