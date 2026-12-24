//! Gated live integration: a list paged by its own order, against the Stalwart harness.
//!
//! The offline suite answers from a scripted server, which cannot show that a real one takes
//! `before` and `after` on `receivedAt` as the RFC has them, to the second, or how it orders equal
//! dates. The pages expected here are the rule applied, in this file, to the ids the server gave
//! out and the dates the messages were filed with. **Each page is read by a process of its own**,
//! which is handed the continuation as a string and nothing else.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_account_keyset -- --nocapture
//! ```

use core::num::NonZeroU32;
use std::process::Command;

use engine_api::Engine;
use engine_core::{ids::ProviderKey, sync::SyncWindow};
use engine_provider::{Account, TieBound, query_page};
use engine_search::{
    AnsweredBy, Continuation, MailListQuery, MailSource, Onward, PageRequest, QueryPage, Rest,
    SourceCoverage,
};
use engine_sync::{IgnoreCommits, StreamTuning};
use provider_jmap::{Credentials, JmapAccount, JmapConfig, JmapProvider};
use serde_json::{Value, json};

#[allow(
    dead_code,
    reason = "shared with the suites on the feed and guarded writes"
)]
mod own_mailbox;
use own_mailbox::OwnMailbox;

const CHILD: &str = "KEYSET_PAGE";
const ENTRY: &str = "one_page_in_a_process_of_its_own";
/// Before the child's answer in its output, which the test runner writes to as well.
const ANSWER: &str = "page: ";

/// The messages filed for a test, and the rule applied to them.
struct Filed(Vec<(String, String)>);

impl Filed {
    /// Newest first, equal dates by id descending. Every date is written alike, to the second and
    /// in UTC, so both compare as text.
    fn listed(&self) -> Vec<&str> {
        let mut mail: Vec<(&str, &str)> = self.0.iter().map(|(at, id)| (&**at, &**id)).collect();
        mail.sort_unstable_by(|a, b| b.cmp(a));
        mail.into_iter().map(|(_, id)| id).collect()
    }

    fn remove(&mut self, key: &str) {
        self.0.retain(|(_, id)| id != key);
    }
}

/// Files `count` messages of each second in `seconds`, in an order that is not the list's.
fn file(own: &OwnMailbox, mailbox: &str, seconds: &[(&str, usize)]) -> Filed {
    let mut filed = Vec::new();
    for (at, count) in seconds {
        for n in 0..*count {
            let id = own.plant(mailbox, &format!("{mailbox} {n} of {at}"), at);
            filed.push(((*at).to_owned(), id.as_str().to_owned()));
        }
    }
    Filed(filed)
}

/// Two mailboxes' worth of days, several messages in some seconds, with a second on each side of
/// one.
const DAYS: &[(&str, usize)] = &[
    ("2026-03-04T10:00:00Z", 1),
    ("2026-03-07T09:00:00Z", 5),
    ("2026-03-07T08:59:59Z", 1),
    ("2026-03-01T00:00:00Z", 2),
    ("2026-03-07T09:00:01Z", 1),
    ("2026-02-28T23:59:59Z", 1),
    ("2026-03-06T12:00:00Z", 3),
];

/// One page as another process reads it: the ids, and what asks for the next.
struct Page {
    ids: Vec<String>,
    next: Option<String>,
    more: bool,
    total: Option<u64>,
}

/// Reads a page of `mailboxes` in a new process.
fn page(own: &OwnMailbox, mailboxes: &[&str], limit: u32, continuation: Option<&str>) -> Page {
    let (user, password) = own.auth();
    let ids: Vec<String> = mailboxes
        .iter()
        .map(|name| own.mailbox(name).as_str().to_owned())
        .collect();
    let spec = json!({
        "base": format!("http://{}", own.upstream),
        "user": user,
        "password": password,
        "mailboxes": ids,
        "limit": limit,
        "continuation": continuation,
    });
    let child = Command::new(std::env::current_exe().unwrap())
        .args([ENTRY, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, spec.to_string())
        .output()
        .expect("the child ran");
    let out = String::from_utf8_lossy(&child.stdout);
    let errors = String::from_utf8_lossy(&child.stderr);
    let answer = out
        .lines()
        .find_map(|line| Some(line.split_once(ANSWER)?.1));
    let answer = answer.unwrap_or_else(|| panic!("the child gave no page: {errors}"));
    let answer: Value = serde_json::from_str(answer).unwrap();
    assert_eq!(answer["coverage"], "whole", "{answer}");
    let ids = answer["ids"].as_array().unwrap().iter();
    Page {
        ids: ids.map(|id| id.as_str().unwrap().to_owned()).collect(),
        next: answer["next"].as_str().map(str::to_owned),
        more: answer["more"] == true,
        total: answer["total"].as_u64(),
    }
}

/// The child's half of [`page`]; as a test of the suite it does nothing.
#[tokio::test]
async fn one_page_in_a_process_of_its_own() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let spec: Value = serde_json::from_str(&spec).unwrap();
    let text = |name: &str| spec[name].as_str().unwrap();
    let account = connect(text("base"), (text("user"), text("password"))).await;
    let id = account.info().account;
    let mailboxes = spec["mailboxes"].as_array().unwrap().iter();
    let sources = mailboxes
        .map(|mailbox| MailSource::new(id.clone(), mailbox.as_str().unwrap().try_into().unwrap()));
    let query = MailListQuery::newest(sources);
    let limit = u32::try_from(spec["limit"].as_u64().unwrap()).unwrap();
    let mut request = first(limit);
    request.continuation = spec["continuation"].as_str().map(Continuation::new);
    let page = served(&account, &query, &request).await;
    let whole = |coverage: &SourceCoverage| *coverage == SourceCoverage::Whole;
    let coverage = if page.coverage.values().all(whole) {
        "whole".to_owned()
    } else {
        format!("{:?}", page.coverage)
    };
    assert!(!page.reaches_above);
    let ids: Vec<&str> = page.rows.iter().map(|row| row.mail.key.as_str()).collect();
    let answer = json!({
        "ids": ids,
        "next": page.next.as_ref().map(Continuation::as_str),
        "more": page.more(),
        "total": page.total,
        "coverage": coverage,
    });
    println!("{ANSWER}{answer}");
}

async fn connect(base: &str, (user, password): (&str, &str)) -> JmapAccount {
    let config = JmapConfig::new(
        base,
        Credentials::basic(user, password),
        engine_http::test_server::user_agent(),
    );
    let provider = JmapProvider::connect(config).await.expect("connect");
    JmapAccount::new(provider, "live".try_into().unwrap())
}

async fn served(account: &JmapAccount, query: &MailListQuery, request: &PageRequest) -> QueryPage {
    query_page(&[account], query, request, TieBound::default())
        .await
        .unwrap()
}

fn first(limit: u32) -> PageRequest {
    let now = "2026-04-01T12:00:00Z".parse().unwrap();
    PageRequest::first(NonZeroU32::new(limit).unwrap(), now)
}

/// Every page of a mailbox is the rule applied to what is in it, and so is a list of two.
#[tokio::test]
async fn pages_are_the_rule_applied_to_the_servers_ids() {
    let Some(own) = OwnMailbox::new("keysetpages") else {
        return;
    };
    let mut filed = file(&own, "Filed", DAYS);
    let list = filed.listed();

    let whole = page(&own, &["Filed"], 50, None);
    assert_eq!(whole.ids, list);
    assert_eq!((whole.total, whole.more), (Some(14), false));
    assert_eq!(whole.next, None);
    let mut next = None;
    for (number, expected) in list.chunks(2).enumerate() {
        let read = page(&own, &["Filed"], 2, next.as_deref());
        assert_eq!(read.ids, expected, "page {number}");
        assert_eq!(read.next.is_some(), number < 6);
        next = read.next;
    }

    filed.0.extend(file(&own, "inbox", DAYS).0);
    let both = page(&own, &["Filed", "inbox"], 50, None);
    assert_eq!(both.ids, filed.listed());
    assert_eq!(both.next, None);
}

/// Seventy messages of one second, in pages that all end inside it. Ids are given out in turn, so
/// by here some are longer than others, and the server's own order of equal dates (by when they
/// were filed) is no longer the order of their bytes.
#[tokio::test]
async fn seventy_messages_of_one_second_are_paged_by_id() {
    let Some(own) = OwnMailbox::new("keysetties") else {
        return;
    };
    let filed = file(&own, "Filed", &[("2026-03-07T09:00:00Z", 70)]);
    let list = filed.listed();
    let query = json!({
        "filter": { "inMailbox": own.mailbox("Filed").as_str() },
        "sort": [{ "property": "receivedAt", "isAscending": false }],
    });
    let (_, answer) = own.call("Email/query", query);
    let servers = answer["ids"].as_array().unwrap().iter();
    let servers: Vec<&str> = servers.filter_map(Value::as_str).collect();
    assert_ne!(servers, list, "or this shows nothing about ties");
    let mut next = None;
    for expected in list.chunks(30) {
        let read = page(&own, &["Filed"], 30, next.as_deref());
        assert_eq!(read.ids, expected);
        next = read.next;
    }
    assert_eq!(next, None);
}

/// Two messages change places between two pages of a list of both their mailboxes: one that was
/// given goes to the mailbox read less far down, and one that was not goes the other way. Neither
/// comes twice, and neither is left out.
#[tokio::test]
async fn a_message_moved_between_two_pages_is_given_once() {
    let Some(own) = OwnMailbox::new("keysetmoved") else {
        return;
    };
    let mut filed = file(&own, "Filed", DAYS);
    filed
        .0
        .extend(file(&own, "inbox", &[("2026-03-02T10:00:00Z", 3)]).0);
    let list = filed.listed();
    let both = ["Filed", "inbox"];
    let one = page(&own, &both, 3, None);
    assert_eq!(one.ids, list[..3]);

    let refile = |id: &str, mailbox: &str| {
        let mailbox = own.mailbox(mailbox);
        let patch = json!({ "mailboxIds": { mailbox.as_str(): true } });
        own.update(&ProviderKey::new(id).unwrap(), &patch);
    };
    refile(list[0], "inbox");
    let inbox = own.mailbox("inbox");
    let waiting = own.mail();
    let unread = list[3..]
        .iter()
        .find(|id| waiting[**id].1.contains(inbox.as_str()));
    refile(unread.expect("the inbox has not been read"), "Filed");

    let rest = page(&own, &both, 50, one.next.as_deref());
    assert_eq!(rest.ids, list[3..]);
    assert_eq!(rest.next, None);
}

/// The message a page ended at is destroyed before the next is asked for: at a day of its own,
/// and inside a second that others share.
#[tokio::test]
async fn the_message_a_page_ended_at_is_destroyed() {
    let Some(own) = OwnMailbox::new("keysetgone") else {
        return;
    };
    let mut filed = file(&own, "Filed", DAYS);
    let mut next: Option<String> = None;
    let mut read: Vec<String> = Vec::new();
    // The first page ends at the second of the five messages of one second, and the fourth among
    // the three of another.
    for size in [1, 2, 3, 2, 50] {
        let expected: Vec<String> = filed
            .listed()
            .into_iter()
            .filter(|id| !read.iter().any(|seen| seen == id))
            .take(size)
            .map(str::to_owned)
            .collect();
        let limit = u32::try_from(size).unwrap();
        let got = page(&own, &["Filed"], limit, next.as_deref());
        assert_eq!(got.ids, expected);
        let last = got.ids.last().expect("a row").clone();
        own.destroy(&ProviderKey::new(last.clone()).unwrap());
        filed.remove(&last);
        read.extend(got.ids);
        next = got.next;
    }
    assert_eq!(next, None);
    assert_eq!(read.len(), 14, "every message once");
}

/// A store synced back to a day lists its mail to there, and the server goes on from the same
/// continuation. Read together, no page shows where the one took over from the other.
#[tokio::test]
async fn a_synced_copy_ends_and_the_server_goes_on() {
    let Some(own) = OwnMailbox::new("keysetcopy") else {
        return;
    };
    let filed = file(&own, "Filed", DAYS);
    let list = filed.listed();
    let account = connect(&format!("http://{}", own.upstream), own.auth()).await;
    let id = account.info().account;
    let provider = own.provider_at(&format!("http://{}", own.upstream)).await;
    let engine = Engine::open_in_memory().unwrap();
    let window = SyncWindow::since("2026-03-06".parse().unwrap());
    let tuning = StreamTuning {
        window: window.into(),
        ..StreamTuning::default()
    };
    let report = engine
        .sync_mail(&[provider], &id, tuning, &IgnoreCommits)
        .await;
    println!("synced: {report:?}");

    let source = MailSource::new(id, own.mailbox("Filed"));
    let query = MailListQuery::newest([source.clone()]);
    let ids = |page: &QueryPage| -> Vec<String> {
        let rows = page.rows.iter();
        rows.map(|row| row.mail.key.as_str().to_owned()).collect()
    };
    // Ten messages from the 6th on, four before.
    let local = engine.query_mail(&query, &first(4)).await.unwrap();
    assert_eq!(ids(&local), list[..4]);
    let next = first(50).after(local.next.expect("more"));
    let local = engine.query_mail(&query, &next).await.unwrap();
    assert_eq!(ids(&local), list[4..10]);
    let ended = SourceCoverage::EndsAt {
        since: "2026-03-06T00:00:00Z".parse().unwrap(),
        reached: true,
        rest: Rest::Elsewhere,
    };
    assert_eq!(local.coverage.values().next(), Some(&ended));

    let next = first(50).after(local.next.expect("the list goes on"));
    let remote = served(&account, &query, &next).await;
    assert_eq!(ids(&remote), list[10..]);
    assert_eq!(remote.next, None);

    // The rows look the same from either.
    let local = engine.query_mail(&query, &first(10)).await.unwrap();
    let remote = served(&account, &query, &first(10)).await;
    assert_eq!(local.rows, remote.rows);

    // The third page has two rows of the store's and two of the server's.
    let mut request = first(4);
    let mut by = Vec::new();
    for (number, expected) in list.chunks(4).enumerate() {
        let page = engine.list_mail(&[&account], &query, &request).await;
        let page = page.unwrap();
        assert_eq!(ids(&page), expected, "page {number}");
        assert!(!page.reaches_above);
        by.push(page.answered_by[&source]);
        let Some(next) = page.next else {
            assert_eq!((number, page.onward), (3, Onward::Ended));
            assert_eq!(page.coverage[&source], SourceCoverage::Whole);
            break;
        };
        request = request.following(next, request.now);
    }
    let store = AnsweredBy::Store;
    assert_eq!(by, [store, store, AnsweredBy::Both, AnsweredBy::Server]);
}

/// More messages in one second than the bound: the list stops above them and says so, and a
/// larger bound goes on from there.
#[tokio::test]
async fn a_crowded_second_stops_the_list_until_it_is_read_whole() {
    let Some(own) = OwnMailbox::new("keysetcrowd") else {
        return;
    };
    let filed = file(&own, "Filed", DAYS);
    let list = filed.listed();
    let account = connect(&format!("http://{}", own.upstream), own.auth()).await;
    let source = MailSource::new(account.info().account, own.mailbox("Filed"));
    let query = MailListQuery::newest([source.clone()]);
    let four = TieBound(NonZeroU32::new(4).unwrap());
    let page = query_page(&[&account], &query, &first(3), four).await;
    let page = page.unwrap();
    assert_eq!(page.rows.len(), 1);
    let stopped = SourceCoverage::StopsAt {
        at: "2026-03-07T09:00:00Z".parse().unwrap(),
        bound: 4,
        rest: Rest::Elsewhere,
    };
    assert_eq!(page.coverage[&source], stopped);
    assert_eq!(page.onward, Onward::Elsewhere);
    let next = page.next.expect("the list goes on");
    // Asked the same again it gets nowhere, and says that this is not the end.
    let same = first(3).after(next.clone());
    let again = query_page(&[&account], &query, &same, four).await.unwrap();
    assert_eq!((again.rows.len(), again.onward), (0, Onward::Elsewhere));
    assert!(again.next.is_some());
    let next = first(50).after(next);
    let five = TieBound(NonZeroU32::new(5).unwrap());
    let page = query_page(&[&account], &query, &next, five).await.unwrap();
    let ids: Vec<&str> = page.rows.iter().map(|row| row.mail.key.as_str()).collect();
    assert_eq!(ids, list[1..]);
}
