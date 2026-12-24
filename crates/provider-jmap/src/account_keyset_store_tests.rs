//! The list a host with a store reads (`Engine::list_mail`): the shared suite over a store and the
//! scripted servers together, and what it asks them.

use engine_core::sync::{MailboxWindows, SyncWindow};
use engine_provider::NotConnected;
use engine_search::conformance::run_store_and_servers;

use super::*;

/// How much of the mail the store holds in a run of the suite.
#[derive(Clone, Copy)]
enum Holds {
    /// As much as the case says, which is all of it where it says nothing.
    AsTheCaseSays,
    /// What arrived since the middle of what most cases read.
    TheNewest,
    /// Nothing has been synced yet.
    Nothing,
}

/// The page by an engine that opens its file anew for it, and servers it has not asked before.
async fn from_both(
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
    (holds, max_objects_in_get): (Holds, usize),
) -> Answer {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    match holds {
        Holds::AsTheCaseSays => fill(&path, world, query, request.now).await,
        Holds::TheNewest => {
            let world = world.clone().held_everywhere_since("2026-03-15");
            fill(&path, &world, query, request.now).await;
        }
        Holds::Nothing => {}
    }
    let accounts = accounts_of(world, query, max_objects_in_get);
    let engine = Engine::open(&path).unwrap();
    let page = engine.list_mail(&as_given(&accounts), query, request).await;
    refused(page)
}

#[tokio::test]
async fn a_store_and_servers_answer_as_the_rule_says_whatever_the_store_holds() {
    for holds in [Holds::AsTheCaseSays, Holds::TheNewest, Holds::Nothing] {
        let answer = async |world: &World, query: &MailListQuery, request: &PageRequest| {
            from_both(world, query, request, (holds, 500)).await
        };
        assert_eq!(run_all(answer).await, 15);
    }
}

#[tokio::test]
async fn a_list_goes_on_where_the_store_ends_as_far_as_the_servers_do() {
    let capped = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_both(world, query, request, (Holds::AsTheCaseSays, 4)).await
    };
    assert_eq!(run_store_and_servers(capped).await, 14);
}

/// Two mailboxes of one account and one of another, a message a day in each, of which the store
/// holds the newest three days.
struct Counted {
    _dir: tempfile::TempDir,
    engine: Engine,
    servers: Vec<Arc<ListServer>>,
    query: MailListQuery,
}

impl Counted {
    async fn new() -> Self {
        let days = |ids: &str, mailbox: &'static str| -> Vec<(String, String, &'static str)> {
            let of = |day: usize| {
                let at = format!("2026-03-{day:02}T09:00:00Z");
                (format!("{ids}{day:02}"), at, mailbox)
            };
            (1..=9).map(of).collect()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.sqlite");
        let now = first(1).now;
        let store = SqliteStore::open(&path, ManualClock::new(now)).unwrap();
        let mail = [
            ("a", [days("i", "inbox"), days("p", "project")].concat()),
            ("b", days("x", "inbox")),
        ];
        let mut servers = Vec::new();
        for (account, mail) in mail {
            let objects: Vec<Value> = mail
                .iter()
                .map(|(id, at, mailbox)| email(id, at.as_str(), &[mailbox]))
                .collect();
            let account: AccountId = account.try_into().unwrap();
            let scope = SyncScope::JmapType {
                account: account.clone(),
                data_type: JmapDataType::Email,
            };
            let window = SyncWindow::since("2026-03-07".parse().unwrap());
            let end = StampedCursor::new(SyncState::new("s"), MailboxWindows::new(window));
            let messages = objects.iter();
            let messages = messages.map(|object| crate::mail::message_from_json(object).unwrap());
            commit_mail(&store, &scope, messages.collect(), Some(&end.to_state())).await;
            servers.push(Arc::new(ListServer::new(objects, 500)));
        }
        drop(store);
        let source = |account: &str, mailbox: &str| {
            MailSource::new(account.try_into().unwrap(), mailbox.try_into().unwrap())
        };
        Self {
            engine: Engine::open(&path).unwrap(),
            _dir: dir,
            servers,
            query: MailListQuery::newest([
                source("a", "inbox"),
                source("a", "project"),
                source("b", "inbox"),
            ]),
        }
    }

    /// The page, and how many requests it took of each account.
    async fn page(&self, request: &PageRequest) -> (QueryPage, [usize; 2]) {
        let accounts = [
            jmap(&self.servers[0], &id()),
            jmap(&self.servers[1], &"b".try_into().unwrap()),
        ];
        let accounts = as_given(&accounts);
        let page = self.engine.list_mail(&accounts, &self.query, request);
        let page = page.await.unwrap();
        let taken = |n: usize| std::mem::take(&mut *self.servers[n].requests.lock().unwrap());
        let requests = [taken(0).len(), taken(1).len()];
        (page, requests)
    }
}

#[tokio::test]
async fn a_server_is_asked_once_a_page_and_not_for_one_the_store_has() {
    let list = Counted::new().await;
    let (page, requests) = list.page(&first(6)).await;
    assert_eq!(listed(&page), ["x09", "p09", "i09", "x08", "p08", "i08"]);
    assert_eq!(requests, [0, 0], "the store has the page");
    // The last three the store has, and the first of the servers'. Each account is asked once, for
    // two mailboxes or for one.
    let next = first(4).following(page.next.unwrap(), first(1).now);
    let (page, requests) = list.page(&next).await;
    assert_eq!(listed(&page), ["x07", "p07", "i07", "x06"]);
    assert_eq!(requests, [1, 1]);
    // Below all of the copies. A place takes two queries, and they go in the same request.
    let next = first(100).following(page.next.unwrap(), first(1).now);
    let (page, requests) = list.page(&next).await;
    assert_eq!(page.rows.len(), 17);
    assert_eq!((page.onward, requests), (Onward::Ended, [1, 1]));
}

#[tokio::test]
async fn a_page_that_ends_inside_a_second_takes_one_request_more_of_that_account() {
    let mut mail = a_message_a_day();
    for (n, day) in [5, 5, 4, 4].into_iter().enumerate() {
        let mailbox = ["inbox", "project"][n % 2];
        let at = format!("2026-03-{day:02}T09:00:00Z");
        mail.push(email(&format!("e{day:02}-{n}"), at, &[mailbox]));
        let at = format!("2026-03-{day:02}T09:00:00Z");
        mail.push(email(&format!("f{day:02}-{n}"), at, &[mailbox]));
    }
    let server = Arc::new(ListServer::new(mail, 500));
    let account = jmap(&server, &id());
    let engine = Engine::open_in_memory().unwrap();
    let source = |mailbox: &str| MailSource::new(id(), mailbox.try_into().unwrap());
    let query = MailListQuery::newest([source("inbox"), source("project")]);
    let page = engine.list_mail(&[&account], &query, &first(5)).await;
    let page = page.unwrap();
    assert_eq!(listed(&page), ["d09", "d08", "d07", "d06", "f05-1"]);
    // Both mailboxes are cut inside a second, and those are read together.
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    let next = first(50).after(page.next.unwrap());
    let page = engine.list_mail(&[&account], &query, &next).await.unwrap();
    let rest = [
        "f05-0", "e05-1", "e05-0", "d05", "f04-3", "f04-2", "e04-3", "e04-2", "d04", "d03", "d02",
        "d01",
    ];
    assert_eq!(listed(&page), rest);
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}

/// More mailboxes than one request takes calls for are asked for in several, and each is answered
/// for itself. The scripted server refuses a request with too many.
#[tokio::test]
async fn an_account_with_many_mailboxes_is_asked_in_several_requests() {
    let mailboxes = ["inbox", "project", "archive", "sent", "elsewhere"];
    let mail = mailboxes.iter().zip(1..).map(|(mailbox, day)| {
        let at = format!("2026-03-{day:02}T09:00:00Z");
        email(&format!("m{day}"), at, &[mailbox])
    });
    let mut server = ListServer::new(mail.collect(), 500);
    server.fails = vec!["sent"];
    let server = Arc::new(server);
    let source = |mailbox: &str| MailSource::new(id(), mailbox.try_into().unwrap());
    let gone = ["gone"].into_iter();
    let query = MailListQuery::newest(mailboxes.into_iter().chain(gone).map(source));
    let page = ask(&server, &query, &first(9)).await;
    assert_eq!(listed(&page), ["m5", "m3", "m2", "m1"]);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    let gone = SourceCoverage::Unavailable(Unavailable::NoSuchMailbox);
    assert_eq!(page.coverage[&source("gone")], gone);
    assert!(matches!(
        page.coverage[&source("sent")],
        SourceCoverage::Unavailable(Unavailable::Failed { .. })
    ));
    assert_eq!(page.coverage[&source("inbox")], SourceCoverage::Whole);
}

/// A mailbox whose first sync has not finished is read from its server from the first page on, also
/// where the store could fill that page with the others' mail.
#[tokio::test]
async fn a_mailbox_that_is_not_synced_yet_is_in_the_first_page() {
    let list = Counted::new().await;
    let new = email("new", "2026-03-09T12:00:00Z", &["inbox"]);
    let server = Arc::new(ListServer::new(vec![new], 500));
    let c: AccountId = "c".try_into().unwrap();
    let account = jmap(&server, &c);
    let source = MailSource::new(c, "inbox".try_into().unwrap());
    let mut query = list.query.clone();
    query.sources.insert(source.clone());
    let page = list.engine.list_mail(&[&account], &query, &first(3)).await;
    let page = page.unwrap();
    assert_eq!(listed(&page), ["new", "x09", "p09"]);
    assert_eq!(page.answered_by[&source], AnsweredBy::Server);
}

/// With no connection at all, a list waits for the mail the device does not hold. An account left
/// out has no server to wait for.
#[tokio::test]
async fn an_account_that_is_not_connected_is_waited_for() {
    let list = Counted::new().await;
    let away = |account: &str| {
        let account = account.try_into().unwrap();
        NotConnected::new(account, FailureClass::Retryable)
    };
    let (a, b) = (away("a"), away("b"));
    let accounts: [&dyn Account; 2] = [&a, &b];
    let all = first(50);
    let page = list.engine.list_mail(&accounts, &list.query, &all).await;
    let page = page.unwrap();
    assert_eq!((page.rows.len(), page.onward), (9, Onward::Later));
    let page = list.engine.list_mail(&[], &list.query, &all).await;
    let page = page.unwrap();
    assert_eq!((page.rows.len(), page.onward), (9, Onward::Ended));
    let has_more = |coverage: &SourceCoverage| {
        let nowhere = Rest::Nowhere;
        matches!(coverage, SourceCoverage::EndsAt { reached: true, rest, .. } if *rest == nowhere)
    };
    assert!(page.coverage.values().all(has_more), "{:?}", page.coverage);
}

/// A mailbox read from its server alone is waited for where the list had read it to, by a host
/// with a store that has nothing yet and by one with none.
#[tokio::test]
async fn a_mailbox_only_its_server_has_is_waited_for_once_it_has_been_read() {
    let mailbox =
        |account: &str| MailSource::new(account.try_into().unwrap(), "inbox".try_into().unwrap());
    let query = MailListQuery::newest([mailbox("a"), mailbox("b")]);
    let of = |account: &str, days: &[u8]| {
        let mail = days.iter().map(|day| {
            let at = format!("2026-03-{day:02}T09:00:00Z");
            email(&format!("{account}{day}"), at, &["inbox"])
        });
        ListServer::new(mail.collect(), 500)
    };
    let engine = Engine::open_in_memory().unwrap();
    for has_a_store in [true, false] {
        let page = async |refuses: Option<u16>, request: &PageRequest| {
            let mut a = of("a", &[9, 6, 4]);
            a.refuses = refuses;
            let b = of("b", &[8, 7, 5, 3, 2]);
            let accounts = [
                jmap(&Arc::new(a), &id()),
                jmap(&Arc::new(b), &"b".try_into().unwrap()),
            ];
            let accounts = as_given(&accounts);
            if has_a_store {
                engine.list_mail(&accounts, &query, request).await.unwrap()
            } else {
                let ties = TieBound::default();
                query_page(&accounts, &query, request, ties).await.unwrap()
            }
        };
        let begun = page(None, &first(2)).await;
        assert_eq!(listed(&begun), ["a9", "b8"]);
        let second = first(2).after(begun.next.unwrap());
        let away = page(Some(503), &second).await;
        assert_eq!((listed(&away).len(), away.onward), (0, Onward::Later));
        let failed = SourceCoverage::Unavailable(Unavailable::Failed {
            class: FailureClass::Retryable,
            retry_after: None,
        });
        assert_eq!(away.coverage[&mailbox("a")], failed);
        let back = page(None, &first(2).after(away.next.unwrap())).await;
        assert_eq!(listed(&back), ["b7", "a6"]);
        assert!(!back.reaches_above);
        // A changed password does not pass by itself, and hides nothing of the other account.
        let refused = page(Some(401), &second).await;
        assert_eq!(listed(&refused), ["b7", "b5"]);
        assert!(refused.reaches_above);
        let third = first(2).after(refused.next.unwrap());
        // The list is past it now, so nothing waits for a server that is only overloaded.
        let away = page(Some(503), &third).await;
        assert_eq!(listed(&away), ["b3", "b2"]);
        assert_eq!((away.onward, away.reaches_above), (Onward::Later, true));
        let still = page(Some(401), &third).await;
        assert_eq!((still.onward, still.reaches_above), (Onward::Blocked, true));
        let signed_in = page(None, &third).await;
        assert_eq!(listed(&signed_in), ["a6", "a4"]);
        assert!(signed_in.reaches_above);
    }
}

/// The server gives the page and not the second it ends inside. Nothing read of that mailbox is
/// used, what the store has is given, and the list waits there.
#[tokio::test]
async fn a_second_that_cannot_be_read_ends_the_page_where_the_copy_does() {
    let list = Counted::new().await;
    let mut mail = a_message_a_day();
    mail.push(email("e02", "2026-03-02T09:00:00Z", &["inbox"]));
    let mut server = ListServer::new(mail, 500);
    server.answers = Some(1);
    let a = jmap(&Arc::new(server), &id());
    let b = jmap(&list.servers[1], &"b".try_into().unwrap());
    let accounts: [&dyn Account; 2] = [&a, &b];
    let all = first(6);
    let page = list.engine.list_mail(&accounts, &list.query, &all).await;
    let page = page.unwrap();
    assert_eq!(listed(&page), ["x09", "p09", "i09", "x08", "p08", "i08"]);
    // The inbox has four messages above the second that is cut, one short of a page.
    let next = first(5).after(page.next.unwrap());
    let page = list.engine.list_mail(&accounts, &list.query, &next).await;
    let page = page.unwrap();
    assert_eq!(listed(&page), ["x07", "p07", "i07"]);
    assert_eq!((page.onward, page.reaches_above), (Onward::Later, false));
}
