//! Gated live integration: a list continued from the last row a host holds, on the server and in
//! the store a sync filled.
//!
//! The offline suite answers from canned pages, so it cannot show that the server takes `anchor`
//! beside `collapseThreads`. The orders expected here are written by hand.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_list_from_a_place -- --nocapture
//! ```

use engine_api::{Engine, IgnoreCommits, MailListRow, StreamTuning};
use engine_core::{ids::ProviderKey, mail::Message};
use engine_provider::{Account, ListFrom, ListPage, MailList};
use provider_jmap::JmapAccount;
use serde_json::json;

#[allow(
    dead_code,
    reason = "shared with the suites on the feed and guarded writes"
)]
mod own_mailbox;
use own_mailbox::OwnMailbox;

async fn page(jmap: &JmapAccount, list: &MailList, from: &ListFrom, limit: u32) -> ListPage {
    let queries = jmap.mail_queries().unwrap();
    queries.page(list, from, limit).await.unwrap()
}

fn after(page: &ListPage) -> ListFrom {
    ListFrom::After(page.messages.last().unwrap().id.key().clone())
}

/// The rows from `from` to the end, a page of `limit` at a time.
async fn rest(jmap: &JmapAccount, list: &MailList, from: ListFrom, limit: u32) -> Vec<Message> {
    let mut from = from;
    let mut rows = Vec::new();
    loop {
        let page = page(jmap, list, &from, limit).await;
        assert!(!page.from_top);
        if page.messages.is_empty() {
            return rows;
        }
        from = after(&page);
        rows.extend(page.messages);
    }
}

fn subjects(messages: &[Message]) -> Vec<&str> {
    let subject = |m: &'_ Message| m.envelope.subject.is_some();
    assert!(messages.iter().all(subject), "a row has its subject");
    let subjects = messages.iter();
    subjects
        .filter_map(|m| m.envelope.subject.as_deref())
        .collect()
}

/// Conversations `c1` to `c5` in the inbox, each a first message in May and a reply in June, the
/// fifth the newest. The keys, the first messages' before the replies'.
fn plant_conversations(own: &OwnMailbox) -> Vec<ProviderKey> {
    let mut keys = Vec::new();
    for (month, re) in [(5, ""), (6, "Re: ")] {
        for n in 1..=5 {
            let received = format!("2026-0{month}-0{n}T08:00:00Z");
            let (subject, id, first) = (
                format!("{re}c{n}"),
                format!("m{month}{n}"),
                format!("m5{n}"),
            );
            let parent = (month == 6).then_some(first.as_str());
            keys.push(own.plant_reply("inbox", &subject, &received, &id, parent));
        }
    }
    keys
}

const REPLIES: [&str; 5] = ["Re: c5", "Re: c4", "Re: c3", "Re: c2", "Re: c1"];
const FIRSTS: [&str; 5] = ["c5", "c4", "c3", "c2", "c1"];
const TOP: ListFrom = ListFrom::Position(0);

#[tokio::test]
async fn pages_after_the_last_row_join_into_the_list_collapsed_and_not() {
    let Some(own) = OwnMailbox::new("placejoin") else {
        return;
    };
    plant_conversations(&own);
    let jmap = own.jmap().await;
    let conversations = MailList::conversations(own.mailbox("inbox"));
    let rows = rest(&jmap, &conversations, TOP, 2).await;
    assert_eq!(subjects(&rows), REPLIES);
    let messages = MailList::messages(own.mailbox("inbox"));
    let rows = rest(&jmap, &messages, TOP, 3).await;
    assert_eq!(subjects(&rows), [REPLIES, FIRSTS].concat());
}

#[tokio::test]
async fn a_conversation_moved_away_above_the_place_skips_nothing_below_it() {
    let Some(own) = OwnMailbox::new("placemoved") else {
        return;
    };
    let keys = plant_conversations(&own);
    let jmap = own.jmap().await;
    let list = MailList::conversations(own.mailbox("inbox"));
    let first = page(&jmap, &list, &TOP, 2).await;
    assert_eq!(subjects(&first.messages), REPLIES[..2]);

    // Both messages of the newest conversation leave the inbox.
    let filed = json!({ "mailboxIds": { own.mailbox("Filed").as_str(): true } });
    own.update(&keys[4], &filed);
    own.update(&keys[9], &filed);

    let by_number = page(&jmap, &list, &ListFrom::Position(2), 2).await;
    assert_eq!(subjects(&by_number.messages), REPLIES[3..], "c3 is skipped");
    let rows = rest(&jmap, &list, after(&first), 2).await;
    assert_eq!(subjects(&rows), REPLIES[2..]);
}

#[tokio::test]
async fn a_place_whose_message_is_destroyed_answers_from_the_top_and_says_so() {
    let Some(own) = OwnMailbox::new("placegone") else {
        return;
    };
    let keys = plant_conversations(&own);
    let jmap = own.jmap().await;
    let conversations = MailList::conversations(own.mailbox("inbox"));
    let messages = MailList::messages(own.mailbox("inbox"));
    let first = page(&jmap, &conversations, &TOP, 2).await;
    assert!(!first.from_top);
    own.destroy(&keys[8]);
    for list in [&conversations, &messages] {
        let page = page(&jmap, list, &after(&first), 2).await;
        assert!(page.from_top);
        assert_eq!(page.position, 0);
        assert_eq!(subjects(&page.messages), ["Re: c5", "Re: c3"]);
    }
}

#[tokio::test]
async fn seventy_messages_of_one_second_are_each_listed_once() {
    let Some(own) = OwnMailbox::new("placetied") else {
        return;
    };
    let mut planted: Vec<ProviderKey> = (0..70)
        .map(|n| own.plant("inbox", &format!("tied {n:02}"), "2026-03-04T10:00:00Z"))
        .collect();
    planted.sort();
    let jmap = own.jmap().await;
    let inbox = own.mailbox("inbox");
    for list in [
        MailList::messages(inbox.clone()),
        MailList::conversations(inbox),
    ] {
        let rows = rest(&jmap, &list, TOP, 20).await;
        let mut keys: Vec<_> = rows.iter().map(|m| m.id.key().clone()).collect();
        keys.sort();
        assert_eq!(keys, planted);
    }
}

#[tokio::test]
async fn a_synced_mailbox_is_paged_from_the_store_in_the_same_order() {
    let Some(own) = OwnMailbox::new("placestored") else {
        return;
    };
    plant_conversations(&own);
    own.plant("Filed", "elsewhere", "2026-06-03T09:00:00Z");
    let engine = Engine::open_in_memory().unwrap();
    let account = "live".try_into().unwrap();
    let provider = own.provider_at(&format!("http://{}", own.upstream)).await;
    let tuning = StreamTuning::new(0, 0);
    let report = engine
        .sync_mail(&[provider], &account, tuning, &IgnoreCommits)
        .await;
    assert!(report.is_ok(), "{report:?}");

    let inbox = [(account, own.mailbox("inbox"))];
    let mut rows: Vec<MailListRow> = Vec::new();
    for held in [3, 6, 9, 10] {
        let place = rows.last().map(MailListRow::place);
        let page = engine.mailbox_page(&inbox, place.as_ref(), 3).await;
        rows.extend(page.unwrap());
        assert_eq!(rows.len(), held);
    }
    let read: Vec<_> = rows
        .iter()
        .filter_map(|r| r.mail.subject.as_deref())
        .collect();
    assert_eq!(read, [REPLIES, FIRSTS].concat());
}
