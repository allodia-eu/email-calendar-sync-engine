//! The shared suite over both stores, and the store's own ending.

use engine_core::{
    ids::AccountId,
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState},
    time::UtcDateTime,
};
use engine_search::{
    ContinuationError, MailListQuery, MailSource, PageRequest, QueryPage,
    conformance::{MAILBOXES, Mail, World, run_all, run_copy, run_past_ends},
};
use engine_store::{
    ManualClock, Store,
    contract::{commit_mail, commit_mailboxes},
    mem::MemStore,
};
use store_sqlite::SqliteStore;

use super::page;
use crate::{ApiError, Engine};

fn clock() -> ManualClock {
    ManualClock::new("2026-04-01T12:00:00Z".parse::<UtcDateTime>().unwrap())
}

/// Puts `world`'s mail in `store`, as finished passes over what answers. An account that answers
/// for all of its mailboxes has one scope for its mail, and any other one for each mailbox.
async fn fill<S: Store>(store: &S, world: &World, query: &MailListQuery) {
    let mut accounts: Vec<&AccountId> = query.sources.iter().map(|s| &s.account).collect();
    accounts.dedup();
    for account in accounts {
        let jmap = |data_type| SyncScope::JmapType {
            account: account.clone(),
            data_type,
        };
        commit_mailboxes(store, &jmap(JmapDataType::Mailbox), &MAILBOXES).await;
        let windows = world.held(account);
        let end = |windows| StampedCursor::new(SyncState::new("s1"), windows).to_state();
        let mail = world.mail(account);
        let own = MAILBOXES.map(|id| MailSource::new(account.clone(), id.try_into().unwrap()));
        if own.iter().all(|source| world.answers(source)) {
            let mail = mail.iter().map(Mail::message).collect();
            commit_mail(store, &jmap(JmapDataType::Email), mail, Some(&end(windows))).await;
            continue;
        }
        for source in own {
            let id = source.mailbox.key().as_str();
            let filed = mail.iter().filter(|mail| mail.mailboxes.contains(&id));
            let window = windows.window_for(&source.mailbox);
            let end = world
                .answers(&source)
                .then(|| end(MailboxWindows::new(window)));
            let scope = SyncScope::GraphFolder {
                account: account.clone(),
                folder: source.mailbox.clone(),
            };
            let filed = filed.map(Mail::message).collect();
            commit_mail(store, &scope, filed, end.as_ref()).await;
        }
    }
}

fn refused(answer: Result<QueryPage, ApiError>) -> Result<QueryPage, ContinuationError> {
    answer.map_err(|error| match error {
        ApiError::Continuation(refused) => refused,
        other => panic!("{other}"),
    })
}

async fn from_memory(
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
) -> Result<QueryPage, ContinuationError> {
    let store = MemStore::new(clock());
    fill(&store, world, query).await;
    refused(page(&store, query, request).await)
}

/// Every page is read by an engine that opens the file anew.
async fn from_sqlite(
    world: &World,
    query: &MailListQuery,
    request: &PageRequest,
) -> Result<QueryPage, ContinuationError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    let store = SqliteStore::open(&path, clock()).unwrap();
    fill(&store, world, query).await;
    drop(store);
    refused(
        Engine::open(&path)
            .unwrap()
            .query_mail(query, request)
            .await,
    )
}

#[tokio::test]
async fn the_memory_store_answers_as_the_rule_says() {
    assert_eq!(run_all(from_memory).await, 15);
}

#[tokio::test]
async fn the_sqlite_store_answers_as_the_rule_says() {
    assert_eq!(run_all(from_sqlite).await, 15);
}

/// Each store hands a list on to the other, which has the same mail without the end.
#[tokio::test]
async fn a_copy_that_ends_is_continued_by_another_store() {
    let memory = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_memory(&world.whole(), query, request).await
    };
    let sqlite = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_sqlite(&world.whole(), query, request).await
    };
    assert_eq!(run_copy(from_sqlite, memory).await, 4);
    assert_eq!(run_copy(from_memory, sqlite).await, 4);
    assert_eq!(run_past_ends(from_sqlite, memory).await, 2);
    assert_eq!(run_past_ends(from_memory, sqlite).await, 2);
}
