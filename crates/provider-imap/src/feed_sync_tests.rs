//! The same folder synced through the feed, and through `stream_email` as by a wrapper that does
//! not forward the feed, ends in the same store by the same commands.

use core::time::Duration;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, Mailbox, SystemKeyword},
    sync::{MailboxWindows, SyncScope, SyncState, SyncWindow, Widening},
    time::CalendarDate,
};
use engine_provider::{
    CalendarSync, CalendarWrites, ConnectionInfo, EmailStream, MailboxWrites, Provider,
    ProviderResult, ScopeSync,
};
use engine_store::{MailSelector, ManualClock, Store, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, MailSyncReport, StreamTuning, sync_mail};
use store_sqlite::SqliteStore;
use tokio::io::DuplexStream;

use crate::{
    ImapProvider,
    mock_folder::{BEFORE, CLOSED, Folder, INSIDE, serve},
};

struct Streamed(ImapProvider<DuplexStream>);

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
        batch: usize,
        chunk: usize,
    ) -> EmailStream<'a> {
        self.0.stream_email(account, cursor, window, batch, chunk)
    }

    fn widen_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: &'a SyncState,
        widening: &'a Widening,
        batch: usize,
        chunk: usize,
    ) -> EmailStream<'a> {
        self.0.widen_email(account, cursor, widening, batch, chunk)
    }
}
impl CalendarSync for Streamed {}
impl CalendarWrites for Streamed {}
impl MailboxWrites for Streamed {}

/// What happens to the folder as it is sent a command, and the answer if not its own.
type Script = fn(&str, &mut Folder) -> Option<String>;

/// One pass of both sides: what happens to the folder before it and during it, the year its window
/// begins with, the UIDs held after it, and whether [`change`] is in, which flags UID 1.
struct Step(fn(&mut Folder), Script, Option<i32>, &'static [u32], bool);

/// One folder on a server of its own, and the store it is synced into one way.
struct Side {
    feed: bool,
    folder: Arc<Mutex<Folder>>,
    store: SqliteStore<ManualClock>,
}

impl Side {
    fn of(folder: &Folder, feed: bool) -> Self {
        let clock = ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap());
        let folder = Arc::new(Mutex::new(folder.clone()));
        let store = SqliteStore::open_in_memory(clock).unwrap();
        Self {
            feed,
            folder,
            store,
        }
    }

    /// One pass on a session of its own, two messages a group, and the commands it sent for mail.
    async fn pass(&self, atom: &str, step: &Step) -> (MailSyncReport, Vec<String>) {
        let &Step(before, during, since, ..) = step;
        let folder = Arc::clone(&self.folder);
        before(&mut folder.lock().unwrap());
        let answer = move |command: &str, served: &mut Folder| {
            if command.starts_with("LIST ") {
                return Some("* LIST () \"/\" INBOX\r\n* STATUS INBOX (UNSEEN 0)\r\n".to_owned());
            }
            let mut folder = folder.lock().unwrap();
            let answer = during(command, &mut folder);
            served.clone_from(&folder);
            answer
        };
        let (conn, sent) = serve(&["LIST-STATUS", atom], Folder::of(0), Box::new(answer)).await;
        let inner = ImapProvider::with_connection(conn, "INBOX".try_into().unwrap());
        let year = |year| SyncWindow::since(CalendarDate::new(year, 1, 1).unwrap());
        let tuning = StreamTuning::new(2, 0).within(since.map_or_else(SyncWindow::full, year));
        let (id, worker, ttl) = (account(), WorkerId::new("w"), Duration::from_mins(5));
        let (store, seen) = (&self.store, &IgnoreCommits);
        let report = if self.feed {
            sync_mail(&[inner], store, &id, worker, ttl, tuning, seen).await
        } else {
            sync_mail(&[Streamed(inner)], store, &id, worker, ttl, tuning, seen).await
        };
        let sent = sent.lock().unwrap();
        let commands = sent.lines().map(|line| line.split_once(' ').unwrap().1);
        let mail = commands.filter(|command| !command.starts_with("LIST "));
        (report, mail.map(str::to_owned).collect())
    }

    /// Each message as stored and as listed with the cursor, and which there are, flagged or not.
    async fn held(&self) -> (String, BTreeMap<String, bool>) {
        let (account, mailbox) = (account(), MailboxId::try_from("INBOX").unwrap());
        let scope = SyncScope::ImapMailbox { account, mailbox };
        let mut objects = self.store.scope_objects(&scope).await.unwrap();
        objects.sort_by(|(a, _), (b, _)| a.cmp(b));
        let cursor = self
            .store
            .load_sync_state(self::account(), &scope)
            .await
            .unwrap();
        let cursor = cursor.as_ref().map(SyncState::as_str);
        let accounts = [self::account()];
        let rows = self.store.list_mail(&accounts, MailSelector::Newest, 100);
        let mut rows = rows.await.unwrap();
        rows.sort_by(|a, b| a.mail.key.cmp(&b.mail.key));
        let flag = Keyword::system(SystemKeyword::Flagged);
        let flags = rows.iter().map(|row| {
            (
                row.mail.key.as_str().to_owned(),
                row.keywords.contains(&flag),
            )
        });
        (format!("{objects:?} {rows:?} {cursor:?}"), flags.collect())
    }
}

fn account() -> AccountId {
    AccountId::try_from("imap-acct").unwrap()
}

/// The steps in turn, each way, on every kind of session. Answers the reports of the last.
async fn alike(folder: &Folder, steps: &[Step]) -> Vec<[MailSyncReport; 2]> {
    let mut last = Vec::new();
    for atom in ["QRESYNC", "CONDSTORE", "IMAP4rev1"] {
        let (feed, stream) = (Side::of(folder, true), Side::of(folder, false));
        for (nth, step) in steps.iter().enumerate() {
            let &Step(.., uids, changed) = step;
            let (by_feed, sent) = feed.pass(atom, step).await;
            let (by_stream, streamed) = stream.pass(atom, step).await;
            let name = format!("{atom}, step {nth}: {sent:?} and {streamed:?}");
            assert_eq!(sent, streamed, "{name}");
            let held = feed.held().await;
            assert_eq!(held, stream.held().await, "{name}");
            let expected = uids
                .iter()
                .map(|&uid| (format!("imap:v1000:u{uid}@INBOX"), changed && uid == 1));
            assert_eq!(held.1, expected.collect(), "{name}");
            let failed = |of: &MailSyncReport| of.first_error().map(ToString::to_string);
            assert_eq!(failed(&by_feed), failed(&by_stream), "{name}");
            if nth + 1 == steps.len() {
                last.push([by_feed, by_stream]);
            }
        }
    }
    last
}

fn still(_: &mut Folder) {}

fn quiet(_: &str, _: &mut Folder) -> Option<String> {
    None
}

/// Another client flags UID 1, removes UID 4 and moves UID 5 to another folder, and a message is
/// filed.
fn change(folder: &mut Folder) {
    folder.modseq += 1;
    folder.flagged.insert(1, folder.modseq);
    for uid in [4, 5] {
        folder.messages.remove(&uid);
        folder.vanished.insert(uid, folder.modseq);
    }
    folder.messages.insert(7, INSIDE);
    folder.uid_next = Some(8);
}

const FIRST: &[u32] = &[1, 2, 3, 4, 5, 6];
const CHANGED: &[u32] = &[1, 2, 3, 6, 7];

#[tokio::test]
async fn a_first_sync_and_the_deltas_after_it_end_alike() {
    let steps = [
        Step(still, quiet, None, FIRST, false),
        Step(change, quiet, None, CHANGED, true),
        Step(still, quiet, None, CHANGED, true),
    ];
    alike(&Folder::of(6), &steps).await;
}

/// The rest of a cut backfill removes nothing, and the pass after it lists the folder.
#[tokio::test]
async fn a_backfill_cut_and_resumed_ends_alike() {
    let cut: Script = |command, _| {
        let second_page = command.starts_with("UID FETCH 3:4 ");
        second_page.then(|| CLOSED.to_owned())
    };
    let steps = [
        Step(still, cut, None, &[5, 6], false),
        Step(change, quiet, None, &[1, 2, 3, 5, 6], true),
        Step(still, quiet, None, CHANGED, true),
    ];
    alike(&Folder::of(6), &steps).await;
}

#[tokio::test]
async fn a_window_and_its_widening_end_alike() {
    let mut folder = Folder::of(6);
    folder.messages.extend([(2, BEFORE), (3, BEFORE)]);
    let steps = [
        Step(still, quiet, Some(2026), &[1, 4, 5, 6], false),
        Step(change, quiet, Some(2025), CHANGED, true),
    ];
    alike(&folder, &steps).await;
}

/// Only the feed can say so. What is stored is the same.
#[tokio::test]
async fn a_withheld_message_is_counted_by_the_feed_alone() {
    let without: Script = |command, folder| {
        let arguments = command.strip_prefix("UID FETCH ")?;
        let mut rest = folder.clone();
        rest.messages.remove(&3);
        let content = arguments.contains("ENVELOPE");
        content.then(|| rest.fetch(arguments))
    };
    let step = Step(still, without, None, &[1, 2, 4], false);
    for reports in alike(&Folder::of(4), &[step]).await {
        assert_eq!(reports.map(|report| report.folders[0].withheld), [1, 0]);
    }
}
