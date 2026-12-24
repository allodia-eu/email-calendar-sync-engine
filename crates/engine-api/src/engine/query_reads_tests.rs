//! The shared suite over both stores, and the store's own ending.

use engine_core::{
    ids::AccountId,
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow},
    time::UtcDateTime,
};
use engine_search::{
    ContinuationError, MailListQuery, PageRequest, QueryPage,
    conformance::{Mail, World, run_all, run_copy},
};
use engine_store::{ManualClock, Store, contract::commit_mail, mem::MemStore};
use store_sqlite::SqliteStore;

use super::page;
use crate::{ApiError, Engine};

fn clock() -> ManualClock {
    ManualClock::new("2026-04-01T12:00:00Z".parse::<UtcDateTime>().unwrap())
}

/// Puts `world`'s mail in `store`, as finished passes over the accounts that answer.
async fn fill<S: Store>(store: &S, world: &World, query: &MailListQuery) {
    let mut accounts: Vec<&AccountId> = query.sources.iter().map(|s| &s.account).collect();
    accounts.dedup();
    for account in accounts {
        let scope = SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Email,
        };
        let window = world
            .copy_since
            .map_or_else(SyncWindow::full, SyncWindow::since);
        let end = StampedCursor::new(SyncState::new("s1"), MailboxWindows::new(window));
        let end = world.answers(account).then(|| end.to_state());
        let mail = world.mail(account).iter().map(Mail::message).collect();
        commit_mail(store, &scope, mail, end.as_ref()).await;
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
    assert_eq!(run_all(from_memory).await, 9);
}

#[tokio::test]
async fn the_sqlite_store_answers_as_the_rule_says() {
    assert_eq!(run_all(from_sqlite).await, 9);
}

/// Each store hands a list on to the other, which has the same mail without the end.
#[tokio::test]
async fn a_copy_that_ends_is_continued_by_another_store() {
    let whole = |world: &World| {
        let mut world = world.clone();
        world.copy_since = None;
        world
    };
    let memory = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_memory(&whole(world), query, request).await
    };
    let sqlite = async |world: &World, query: &MailListQuery, request: &PageRequest| {
        from_sqlite(&whole(world), query, request).await
    };
    assert_eq!(run_copy(from_sqlite, memory).await, 2);
    assert_eq!(run_copy(from_memory, sqlite).await, 2);
}
