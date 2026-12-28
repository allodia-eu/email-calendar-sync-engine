//! The counts equal what the rows say, whatever wrote them, and a file whose triggers are missing
//! or another build's gets them at the next open.

use core::time::Duration;
use std::path::Path;

use engine_core::{
    ids::{AccountId, MailboxId, MessageId, ProviderKey},
    mail::{Keyword, MailFlags, MailState, MailStateChange, Message, SystemKeyword},
    membership::Memberships,
    search_index::{project_message, project_state_change},
    sync::{SyncScope, SyncState, SyncUpdate, SyncWindow},
    time::CalendarDate,
    write::{
        IdempotencyKey, PendingOp, PendingOpId, PendingOpKind, PendingOutcome, ResourceKey,
        StateEdit,
    },
};
use engine_store::{
    ApplyBatch, DerivedWrite, LeaseRequest, ManualClock, PendingOpClaim, Store, StoreRead, WorkerId,
};

use super::*;
use crate::{SqliteStore, convert};

type Counts = BTreeMap<(String, String), (i64, i64)>;

const HELD: &str = "SELECT scope_key, mailbox, total, unread FROM mailbox_count";

/// What the rows say, with the unread rule of [`MailFlags`] rather than the one in SQL.
fn counted(conn: &Connection) -> Counts {
    let filed = sql::query_all(
        conn,
        "SELECT b.scope_key, b.value, m.flags FROM membership b
           JOIN message m USING (scope_key, provider_key) WHERE b.kind = 'mailbox'",
        [],
        |row| Ok(((row.get(0)?, row.get(1)?), row.get::<_, u32>(2)?)),
    )
    .unwrap();
    let mut counts = Counts::new();
    for (mailbox, flags) in filed {
        let entry = counts.entry(mailbox).or_default();
        entry.0 += 1;
        entry.1 += i64::from(MailFlags::from_bits(flags).is_unread());
    }
    counts
}

fn held(conn: &Connection) -> Counts {
    counts(conn, HELD).unwrap()
}

/// A SplitMix64 stream, so that a script is the same on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % bound as u64).unwrap()
    }

    fn key(&mut self) -> ProviderKey {
        ProviderKey::new(format!("m{}", self.below(25))).unwrap()
    }

    fn mailboxes(&mut self) -> Memberships<MailboxId> {
        let mut filed = Memberships::of_one(mailbox(self.below(4)));
        if self.below(3) == 0 {
            filed.insert(mailbox(self.below(4)));
        }
        filed
    }

    fn keywords(&mut self) -> BTreeSet<Keyword> {
        [
            SystemKeyword::Seen,
            SystemKeyword::Draft,
            SystemKeyword::Flagged,
        ]
        .into_iter()
        .filter(|_| self.below(3) == 0)
        .map(Keyword::system)
        .collect()
    }

    fn message(&mut self) -> Message {
        let key = self.key();
        let id = MessageId::try_from(key.as_str()).unwrap();
        let mut message = Message::new(id, self.mailboxes());
        message.keywords = self.keywords();
        let day = 1 + self.below(28);
        message.received_at = Some(format!("2026-03-{day:02}T00:00:00Z").parse().unwrap());
        message
    }

    fn edit(&mut self) -> StateEdit {
        let key = self.key();
        if self.below(2) == 0 {
            StateEdit::keywords(key, &self.keywords(), &self.keywords())
        } else {
            let one = |n| BTreeSet::from([mailbox(n)]);
            StateEdit::mailboxes(key, &one(self.below(4)), &one(self.below(4)))
        }
    }
}

fn mailbox(n: usize) -> MailboxId {
    MailboxId::try_from(format!("box-{n}").as_str()).unwrap()
}

fn account(name: &str) -> AccountId {
    AccountId::try_from(name).unwrap()
}

fn scope(account: &AccountId, folder: usize) -> SyncScope {
    SyncScope::ImapMailbox {
        account: account.clone(),
        mailbox: mailbox(folder),
    }
}

fn clock() -> ManualClock {
    ManualClock::new("2026-06-01T00:00:00Z".parse().unwrap())
}

fn lease() -> LeaseRequest {
    LeaseRequest::new(WorkerId::new("worker"), Duration::from_mins(5))
}

/// Syncs `changed`, and the state of `moved`, into `scope`; a `snapshot` drops the rest of it.
async fn sync(
    store: &SqliteStore<ManualClock>,
    scope: &SyncScope,
    changed: Vec<Message>,
    moved: Vec<MailStateChange>,
    removed: Vec<ProviderKey>,
    snapshot: bool,
) {
    let mut derived = DerivedWrite::empty();
    for message in &changed {
        derived.push_mail(project_message(message));
    }
    for change in &moved {
        derived.push_state_change(project_state_change(change));
    }
    let update = if snapshot {
        let present = changed.iter().map(|m| m.id.key().clone()).collect();
        SyncUpdate::snapshot(changed, present)
    } else {
        SyncUpdate::delta(changed, removed).with_patched(moved)
    };
    let account = scope.account().clone();
    let claim = store.claim_sync_scope(account, scope, lease()).await;
    let lease = claim.unwrap().lease;
    let cursor = SyncState::new("s");
    let batch = ApplyBatch::new(&update, &derived, &[], &cursor);
    store.apply_sync_update(&lease, batch).await.unwrap();
    store.release_sync_scope(lease).await.unwrap();
}

async fn queue(
    store: &SqliteStore<ManualClock>,
    account: &AccountId,
    n: usize,
    edit: StateEdit,
) -> PendingOpId {
    let op = PendingOp::new(
        IdempotencyKey::new(format!("edit-{n}")).unwrap(),
        PendingOpKind::MailEdit,
        ResourceKey::new(format!("mail:{}", edit.key.as_str())).unwrap(),
        serde_json::json!({}),
    )
    .with_state_edit(edit);
    store.enqueue_pending_op(account.clone(), op).await.unwrap()
}

/// Every way the store has of changing a message or where it is filed, in a random order: the
/// counts equal the rows after each, and a recount finds nothing to correct.
#[tokio::test]
async fn the_counts_follow_every_write_path() {
    let accounts = [account("a"), account("b")];
    let mut done = [0_usize; 10];
    for seed in 0..4 {
        let store = SqliteStore::open_in_memory(clock()).unwrap();
        let mut rng = Rng(seed);
        let mut queued: Vec<(AccountId, PendingOpId, ProviderKey)> = Vec::new();
        for step in 0..250 {
            let account = accounts[rng.below(2)].clone();
            let scope = scope(&account, rng.below(2));
            let some = 1 + rng.below(6);
            // The rare ones empty much of the store, so most steps are of the others.
            let what = [0, 0, 0, 0, 1, 1, 1, 2, 3, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9][rng.below(19)];
            done[what] += 1;
            match what {
                0 => {
                    let changed = (0..some).map(|_| rng.message()).collect();
                    sync(&store, &scope, changed, vec![], vec![], false).await;
                }
                1 => {
                    let moved = MailState::with_keywords(rng.keywords()).filed_in(rng.mailboxes());
                    let changes = vec![
                        MailStateChange::keywords(rng.key(), rng.keywords()),
                        MailStateChange::new(rng.key(), moved),
                    ];
                    sync(&store, &scope, vec![], changes, vec![], false).await;
                }
                2 => {
                    let removed = (0..some).map(|_| rng.key()).collect();
                    sync(&store, &scope, vec![], vec![], removed, false).await;
                }
                3 => {
                    let edit = rng.edit();
                    let key = edit.key.clone();
                    let op = queue(&store, &account, step, edit).await;
                    queued.push((account, op, key));
                }
                // Undone before it was sent, or sent and accepted or refused.
                4 | 5 if !queued.is_empty() => {
                    let (account, op, key) = queued.swap_remove(rng.below(queued.len()));
                    if what == 4 {
                        store.cancel_pending_op(account, op).await.unwrap();
                    } else if let PendingOpClaim::Leased(op) =
                        store.claim_pending_op(account, op, lease()).await.unwrap()
                    {
                        let outcome = if rng.below(2) == 0 {
                            PendingOutcome::Succeeded { provider_key: key }
                        } else {
                            PendingOutcome::Failed {
                                class: engine_core::error::FailureClass::Permanent,
                                retry_after: None,
                            }
                        };
                        store.mark_pending_op(&op.lease, outcome).await.unwrap();
                    }
                }
                6 => {
                    let floor = CalendarDate::new(2026, 3, 1 + u8::try_from(some).unwrap());
                    let window = SyncWindow::since(floor.unwrap());
                    let pruned = store.prune_account_mail_outside_window(&account, window);
                    pruned.await.unwrap();
                }
                7 => {
                    let listed = (0..15).map(|_| rng.message()).collect::<Vec<_>>();
                    let unique: BTreeMap<_, _> =
                        listed.into_iter().map(|m| (m.id.clone(), m)).collect();
                    let listed = unique.into_values().collect();
                    sync(&store, &scope, listed, vec![], vec![], true).await;
                }
                8 => {
                    let mail = engine_core::sync::SearchDomain::Mail;
                    store.forget_account_domain(&account, mail).await.unwrap();
                }
                9 => {
                    store.forget_account(&account).await.unwrap();
                    queued.retain(|(of, ..)| *of != account);
                }
                _ => {}
            }
            let (held, counted) = store
                .call(|conn| Ok((held(conn), counted(conn))))
                .await
                .unwrap();
            assert_eq!(held, counted, "seed {seed}, step {step}: {what}");
        }
        assert_eq!(store.recount_mailboxes().await.unwrap(), 0);
    }
    assert!(done.iter().all(|&times| times > 5), "{done:?}");
}

/// Every set of flags counts as [`MailFlags::is_unread`] has it, stored so or changed to.
#[test]
fn unread_is_the_rule_of_the_flags() {
    let mut conn = store();
    for flags in 0..32 {
        file(&conn, &format!("m{flags}"), flags, "inbox");
    }
    assert_eq!(held(&conn), counted(&conn));
    for flags in 0..32 {
        conn.execute("UPDATE message SET flags = (flags + ?1) % 32", [flags])
            .unwrap();
        assert_eq!(held(&conn), counted(&conn));
    }
    assert_eq!(recount(&mut conn).unwrap(), 0);
}

/// No write path renames a mailbox or a message in place, and the counts would follow one that did,
/// a rename onto a row already there included.
#[test]
fn a_row_given_another_key_is_counted_where_it_went() {
    let conn = store();
    for key in ["m1", "m2"] {
        file(&conn, key, 0, "inbox");
    }
    conn.execute(
        "INSERT INTO membership (scope_key, provider_key, kind, value)
         VALUES ('s', 'm1', 'mailbox', 'work'), ('s', 'm3', 'mailbox', 'work')",
        [],
    )
    .unwrap();
    for rename in [
        "UPDATE OR IGNORE membership SET value = 'work' WHERE value = 'inbox'",
        "UPDATE message SET provider_key = 'm3', flags = 1 WHERE provider_key = 'm2'",
        "UPDATE membership SET kind = 'category' WHERE provider_key = 'm3'",
    ] {
        conn.execute(rename, []).unwrap();
        assert_eq!(held(&conn), counted(&conn), "{rename}");
    }
}

/// An empty store with one scope, `s`.
fn store() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    migrations::migrate(&mut conn).unwrap();
    add_scope(&conn, "s", "a");
    conn
}

fn add_scope(conn: &Connection, scope: &str, account: &str) {
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token) VALUES (?1, ?2, 1)",
        [scope, account],
    )
    .unwrap();
}

fn file(conn: &Connection, key: &str, flags: u32, mailbox: &str) {
    conn.execute(
        "INSERT INTO message (scope_key, provider_key, account, flags, has_attachment)
         SELECT scope_key, ?1, account, ?2, 0 FROM sync_scope",
        (key, flags),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO membership (scope_key, provider_key, kind, value)
         SELECT scope_key, ?1, 'mailbox', ?2 FROM sync_scope",
        (key, mailbox),
    )
    .unwrap();
}

/// A store file with one read and two unread messages in `inbox`, and a plain connection to it, as
/// a build that knows nothing of the counts holds one.
fn older_build(path: &Path) -> Connection {
    drop(SqliteStore::open(path, clock()).unwrap());
    let conn = Connection::open(path).unwrap();
    add_scope(&conn, &convert::scope_key(&scope(&account("a"), 0)), "a");
    for (key, flags) in [("m1", 0), ("m2", 1), ("m3", 0)] {
        file(&conn, key, flags, "inbox");
    }
    conn
}

/// Opens the file, and gives the counts of `inbox` it then holds and those its rows say.
fn reopened(path: &Path) -> [(i64, i64); 2] {
    drop(SqliteStore::open(path, clock()).unwrap());
    let conn = Connection::open(path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 28, "the counts are no schema step");
    assert!(installed(&conn, &objects()).unwrap());
    let inbox = |counts: Counts| counts.into_values().next().unwrap();
    [held(&conn), counted(&conn)].map(inbox)
}

#[test]
fn a_file_without_the_counts_gets_them_at_open_and_keeps_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let conn = older_build(&path);
    conn.execute_batch(
        "DROP TABLE mailbox_count;
         DROP TRIGGER mailbox_count_message_insert; DROP TRIGGER mailbox_count_message_flagged;
         DROP TRIGGER mailbox_count_message_update;
         DROP TRIGGER mailbox_count_message_delete; DROP TRIGGER mailbox_count_membership_insert;
         DROP TRIGGER mailbox_count_membership_update; DROP TRIGGER mailbox_count_membership_delete;",
    )
    .unwrap();
    assert_eq!(reopened(&path), [(3, 2), (3, 2)]);
}

/// The triggers are the file's, so a build without this code keeps the counts as it writes.
#[test]
fn the_writes_of_an_older_build_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let conn = older_build(&path);
    file(&conn, "m4", 0, "inbox");
    conn.execute_batch(
        "UPDATE message SET flags = 1 WHERE provider_key = 'm1';
         DELETE FROM message WHERE provider_key = 'm2';
         DELETE FROM membership WHERE provider_key = 'm2';",
    )
    .unwrap();
    assert_eq!(held(&conn), counted(&conn));
    assert_eq!(reopened(&path), [(3, 2), (3, 2)]);
}

/// A trigger that is gone, one another build wrote otherwise, and one this build does not have.
#[test]
fn a_file_with_other_triggers_is_repaired_and_counted_again() {
    for change in [
        "DROP TRIGGER mailbox_count_message_flagged;",
        "DROP TRIGGER mailbox_count_message_flagged;
         CREATE TRIGGER mailbox_count_message_flagged AFTER UPDATE ON message
         BEGIN UPDATE mailbox_count SET total = total + 7; END;",
        "CREATE TRIGGER mailbox_count_of_another_build AFTER UPDATE ON message
         BEGIN UPDATE mailbox_count SET total = total + 7; END;",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let conn = older_build(&path);
        conn.execute_batch(change).unwrap();
        conn.execute("UPDATE message SET flags = 1", []).unwrap();
        assert_ne!(held(&conn), counted(&conn), "{change}");
        assert_eq!(reopened(&path), [(3, 0), (3, 0)], "{change}");
    }
}

#[test]
fn a_mailbox_that_is_emptied_leaves_no_row() {
    let conn = store();
    file(&conn, "m1", 0, "inbox");
    file(&conn, "m2", 1, "inbox");
    conn.execute("DELETE FROM message WHERE provider_key = 'm1'", [])
        .unwrap();
    assert_eq!(held(&conn).into_values().next(), Some((1, 0)));
    conn.execute("DELETE FROM membership", []).unwrap();
    assert!(held(&conn).is_empty());
}

/// Wrong, missing and left over are each one mailbox that differed.
#[test]
fn a_recount_corrects_what_differs_and_says_how_many() {
    let mut conn = store();
    for (key, mailbox) in [("m1", "inbox"), ("m2", "sent"), ("m3", "work")] {
        file(&conn, key, 0, mailbox);
    }
    conn.execute_batch(
        "UPDATE mailbox_count SET unread = 5 WHERE mailbox = 'inbox';
         DELETE FROM mailbox_count WHERE mailbox = 'sent';
         INSERT INTO mailbox_count VALUES ('s', 'gone', 1, 1);",
    )
    .unwrap();
    assert_eq!(recount(&mut conn).unwrap(), 3);
    assert_eq!(held(&conn), counted(&conn));
    assert_eq!(recount(&mut conn).unwrap(), 0);
}

/// Another connection writes: a store that has the counts is opened without waiting for it, and one
/// that lacks them opens too, counts from the rows, and keeps them from the next open on.
#[tokio::test]
async fn an_open_beside_a_writer_waits_for_nothing_it_can_do_without() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let writer = older_build(&path);
    let mut conn = Connection::open(&path).unwrap();
    conn.busy_timeout(Duration::ZERO).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    install(&mut conn).expect("takes no write lock");
    writer
        .execute_batch("COMMIT; DROP TRIGGER mailbox_count_message_flagged; BEGIN IMMEDIATE;")
        .unwrap();
    writer.execute("UPDATE message SET flags = 1", []).unwrap();
    writer.execute_batch("COMMIT; BEGIN IMMEDIATE;").unwrap();
    install(&mut conn).expect_err("the lock is held");

    let store = SqliteStore::open(&path, clock()).expect("opens without the counts");
    assert!(!store.counts_kept);
    let (a, inbox) = (account("a"), MailboxId::try_from("inbox").unwrap());
    let right = engine_store::MailboxCounts {
        total: 3,
        unread: 0,
    };
    assert_eq!(store.mailbox_counts_of(&a, &inbox).await.unwrap(), right);
    assert_eq!(store.mailbox_counts(&a).await.unwrap()[&inbox], right);
    writer.execute_batch("COMMIT;").unwrap();
    let store = SqliteStore::open(&path, clock()).unwrap();
    assert!(store.counts_kept);
    assert_eq!(store.mailbox_counts_of(&a, &inbox).await.unwrap(), right);
}
