//! One account synced two ways: through the feed `JmapProvider` offers, and through
//! `stream_email`, which a host's wrapper falls back to when it does not forward the feed.

use core::time::Duration;
use std::sync::Arc;

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MessageId, ProviderKey},
    mail::Mailbox,
    sync::{MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow, Widening},
    time::CalendarDate,
};
use engine_provider::{
    CalendarSync, CalendarWrites, ConnectionInfo, EmailStream, MailEdit, MailEditReceipt,
    MailLabels, MailboxWrites, Provider, ProviderError, ProviderResult, ScopeSync,
};
use engine_store::{MailSelector, ManualClock, Store, StoreRead, WorkerId};
use engine_sync::{
    IgnoreCommits, MailSyncReport, StreamTuning, SyncObserver, drain_outbox, queue_mail_edit,
    sync_mail,
};
use serde_json::{Value, json};
use store_sqlite::SqliteStore;

use crate::{
    JmapProvider,
    provider::bounded_server::{BoundedServer, email},
};

pub(super) type TestStore = SqliteStore<ManualClock>;

/// Which way a pass reads the mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Path {
    Feed,
    Stream,
}

/// A wrapper that forwards what a mail sync asks for except the feed, and to which no answer to an
/// edit ever comes back.
struct Streamed(JmapProvider);

#[async_trait]
impl Provider for Streamed {
    fn connection_info(&self) -> ConnectionInfo {
        self.0.connection_info()
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        self.0.mailbox_scope(account)
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        self.0.email_scope(account)
    }

    async fn sync_mailboxes(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        self.0.sync_mailboxes(account, cursor).await
    }

    fn stream_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        self.0
            .stream_email(account, cursor, window, fetch_batch, chunk_size)
    }

    fn widen_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: &'a SyncState,
        widening: &'a Widening,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        self.0
            .widen_email(account, cursor, widening, fetch_batch, chunk_size)
    }

    fn mail_labels(&self) -> Option<&dyn MailLabels> {
        self.0.mail_labels()
    }

    async fn edit_mail(&self, _: &AccountId, _: &MailEdit) -> ProviderResult<MailEditReceipt> {
        Err(ProviderError::needs_confirmation("the reply never came"))
    }
}
impl CalendarSync for Streamed {}
impl CalendarWrites for Streamed {}
impl MailboxWrites for Streamed {}

/// A pass over `server` into `store`, two messages a page and one a commit.
pub(super) async fn pass(
    path: Path,
    server: &Arc<BoundedServer>,
    (store, account): (&TestStore, &AccountId),
    window: &MailboxWindows,
) -> MailSyncReport {
    watched(path, server, (store, account), window, &IgnoreCommits).await
}

pub(super) async fn watched<O: SyncObserver>(
    path: Path,
    server: &Arc<BoundedServer>,
    (store, account): (&TestStore, &AccountId),
    window: &MailboxWindows,
    observer: &O,
) -> MailSyncReport {
    let provider = JmapProvider::with_executor(Box::new(server.clone()));
    let tuning = StreamTuning::new(2, 1).within(window.clone());
    let (worker, ttl) = (WorkerId::new("w"), Duration::from_mins(5));
    match path {
        Path::Feed => {
            let provider = [provider];
            sync_mail(&provider, store, account, worker, ttl, tuning, observer).await
        }
        Path::Stream => {
            let provider = [Streamed(provider)];
            sync_mail(&provider, store, account, worker, ttl, tuning, observer).await
        }
    }
}

/// Flags message `n` from the client, and loses the answer: the store shows the flag until a whole
/// pass says whether the server made it.
pub(super) async fn flag_unanswered(
    (store, clock): (&TestStore, &ManualClock),
    account: &AccountId,
    n: usize,
) {
    let target = MessageId::try_from(id(n).as_str()).unwrap();
    let flag = MailEdit::set_flagged(target.key().clone(), true);
    queue_mail_edit(store, account, "flag", &flag)
        .await
        .unwrap();
    let provider = JmapProvider::with_executor(Box::new(Arc::new(BoundedServer::new(500))));
    let (worker, ttl) = (WorkerId::new("w"), Duration::from_mins(5));
    drain_outbox(&Streamed(provider), store, account, worker, ttl)
        .await
        .unwrap();
    clock.advance(Duration::from_secs(5));
}

/// What a store holds of the account's mail: each message as stored, each row as listed.
#[derive(Debug, PartialEq)]
pub(super) struct Held {
    pub(super) objects: Vec<(ProviderKey, Value)>,
    rows: Vec<String>,
}

impl Held {
    pub(super) fn keys(&self) -> Vec<&str> {
        self.objects.iter().map(|(key, _)| key.as_str()).collect()
    }
}

pub(super) fn email_scope(account: &AccountId) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type: engine_core::sync::JmapDataType::Email,
    }
}

pub(super) async fn held(store: &TestStore, account: &AccountId) -> Held {
    let mut objects = store.scope_objects(&email_scope(account)).await.unwrap();
    objects.sort_by(|(a, _), (b, _)| a.cmp(b));
    let accounts = [account.clone()];
    let rows = store.list_mail(&accounts, MailSelector::Newest, usize::MAX);
    let mut rows: Vec<String> = rows
        .await
        .unwrap()
        .iter()
        .map(|row| format!("{row:?}"))
        .collect();
    rows.sort();
    Held { objects, rows }
}

/// The cursor stored for the account's mail, and the depth stored with it.
pub(super) async fn cursor(store: &TestStore, account: &AccountId) -> StampedCursor {
    let scope = email_scope(account);
    let state = store.load_sync_state(account.clone(), &scope);
    StampedCursor::parse(state.await.unwrap().expect("a cursor"))
}

/// The calls of `Email` methods the server answered from its request number `from` on.
pub(super) fn mail_calls(server: &BoundedServer, from: usize) -> Vec<Value> {
    let requests = server.requests.lock().unwrap();
    let calls = requests[from..]
        .iter()
        .flat_map(|request| request["methodCalls"].as_array().unwrap());
    calls
        .filter(|call| call[0].as_str().unwrap().starts_with("Email/"))
        .cloned()
        .collect()
}

pub(super) fn full() -> MailboxWindows {
    MailboxWindows::new(SyncWindow::full())
}

pub(super) fn since(year: u16, month: u8) -> MailboxWindows {
    SyncWindow::since(CalendarDate::new(year.into(), month, 1).unwrap()).into()
}

pub(super) fn clock() -> ManualClock {
    ManualClock::new("2027-01-01T00:00:00Z".parse().unwrap())
}

/// The mailboxes every server here holds.
pub(super) fn seed_mailboxes(server: &BoundedServer, ids: &[&str]) {
    let mailboxes = ids.iter().map(|id| json!({ "id": id, "name": id }));
    server.seed("Mailbox", mailboxes);
}

/// Message `n` with `property` set to `value`.
pub(super) fn with(n: usize, property: &str, value: Value) -> Value {
    let mut email = email(n);
    email[property] = value;
    email
}

pub(super) fn flagged(n: usize) -> Value {
    with(n, "keywords", json!({ "$flagged": true }))
}

pub(super) fn moved(n: usize) -> Value {
    with(n, "mailboxIds", json!({ "archive": true }))
}

/// Filed in no mailbox, which RFC 8621 §4.1.1 forbids: the message cannot be read.
pub(super) fn unreadable(n: usize) -> Value {
    with(n, "mailboxIds", json!({}))
}

pub(super) fn id(n: usize) -> String {
    email(n)["id"].as_str().unwrap().to_owned()
}
