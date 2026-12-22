//! What changes that waited together leave on a real server, whichever protocol carries them: the
//! message is where it was last put, with the keywords it was given on the way.

use core::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Keyword, SystemKeyword},
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use engine_provider::{
    MailEdit, MailboxEdit, MailboxWrites, MessageReport, Provider, ReportVerdict,
    import::MessageImport,
};
use engine_store::{ManualClock, Store, WorkerId};
use engine_sync::{DrainReport, drain_outbox};
use store_sqlite::SqliteStore;

/// One account on a live server, bound to a mailbox where the protocol binds one.
pub(crate) trait Site {
    type Provider: Provider + MailboxWrites;

    async fn bound(&self, mailbox: &MailboxId) -> Self::Provider;
}

/// A change to the case's message, as its user asks for it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Change {
    /// Out of the first folder, into this one of the three.
    Move(usize),
    Junk(usize),
    NotJunk(usize),
    Read,
    Unread,
    Delete,
}

/// The three folders and the message one case works on.
pub(crate) struct Scene<'a, S> {
    site: &'a S,
    folders: Vec<MailboxId>,
    message_id: String,
}

pub(crate) fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

impl<'a, S: Site> Scene<'a, S> {
    /// The message in the first of three folders of its own.
    pub(crate) async fn new(site: &'a S) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let nanos = nanos.as_nanos();
        let direct = site.bound(&MailboxId::try_from("INBOX").unwrap()).await;
        let mut folders = Vec::new();
        for n in 0..3 {
            let create = MailboxEdit::create(format!("Waiting {n} {nanos}"), None);
            let made = direct.edit_mailbox(&account(), &create).await.unwrap();
            folders.push(made.mailbox.expect("the create names its folder"));
        }
        let message_id = format!("waiting-{nanos}@test.local");
        let raw = format!(
            "From: a@test.local\r\nTo: b@test.local\r\nSubject: Waiting\r\n\
             Message-ID: <{message_id}>\r\n\r\nBody\r\n"
        );
        let place = Memberships::new([folders[0].clone()]).unwrap();
        let import = MessageImport::new(RawMime::new(raw), place);
        let importer = direct.mail_importer().expect("a writable mail account");
        for stored in importer.import_messages(&account(), &[import]).await {
            stored.expect("import the case's message");
        }
        Self {
            site,
            folders,
            message_id,
        }
    }

    /// The message's key in folder `n`, and whether it is read and marked as junk there.
    pub(crate) async fn copy(&self, n: usize) -> Option<(ProviderKey, bool, bool)> {
        let folder = &self.folders[n];
        let direct = self.site.bound(folder).await;
        let synced = direct.sync_email(&account(), None).await.unwrap();
        let SyncUpdate::Snapshot { objects, .. } = synced.update else {
            panic!("a cursorless sync is a snapshot");
        };
        let mut copies = objects.into_iter().filter(|message| {
            let mut ids = message.envelope.message_id.iter();
            message.mailboxes.contains(folder) && ids.any(|id| id.as_str() == self.message_id)
        });
        let copy = copies.next()?;
        assert!(copies.next().is_none(), "one copy in {folder:?}");
        let has = |keyword| copy.keywords.contains(&Keyword::system(keyword));
        let (read, junk) = (has(SystemKeyword::Seen), has(SystemKeyword::Junk));
        Some((copy.id.key().clone(), read, junk))
    }

    /// Where the message is, and whether it is read and marked as junk there.
    pub(crate) async fn found(&self) -> Vec<(usize, bool, bool)> {
        let mut found = Vec::new();
        for n in 0..self.folders.len() {
            if let Some((_, read, junk)) = self.copy(n).await {
                found.push((n, read, junk));
            }
        }
        found
    }

    /// Makes `change` to the message `key` at once, as another client.
    #[allow(
        dead_code,
        reason = "only a server that gives a moved message a new key"
    )]
    pub(crate) async fn elsewhere(&self, key: &ProviderKey, to: usize) {
        let direct = self.site.bound(&self.folders[0]).await;
        let moved = MailEdit::move_to(key.clone(), self.folders[to].clone());
        direct.edit_mail(&account(), &moved).await.unwrap();
    }

    fn op(&self, n: usize, key: &ProviderKey, change: Change) -> PendingOp {
        let report = |verdict, to: usize| {
            let report = MessageReport::new(key.clone(), verdict, self.folders[to].clone());
            (
                PendingOpKind::MailReport,
                serde_json::to_value(report).unwrap(),
            )
        };
        let (kind, payload) = match change {
            Change::Junk(to) => report(ReportVerdict::Junk, to),
            Change::NotJunk(to) => report(ReportVerdict::NotJunk, to),
            Change::Move(_) | Change::Read | Change::Unread | Change::Delete => {
                let edit = match change {
                    Change::Move(to) => MailEdit::move_from(
                        key.clone(),
                        self.folders[0].clone(),
                        self.folders[to].clone(),
                    ),
                    Change::Delete => MailEdit::delete(key.clone()),
                    _ => MailEdit::mark_seen(key.clone(), matches!(change, Change::Read)),
                };
                return engine_sync::mail_edit_op(&n.to_string(), &edit).unwrap();
            }
        };
        PendingOp::new(
            IdempotencyKey::new(n.to_string()).unwrap(),
            kind,
            ResourceKey::new(format!("mail:{}", key.as_str())).unwrap(),
            payload,
        )
    }

    /// Queues `changes` to the message `key`, all of them waiting, and drains them.
    pub(crate) async fn drain(&self, key: &ProviderKey, changes: &[Change]) -> DrainReport {
        let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
        let store = SqliteStore::open_in_memory(clock).unwrap();
        for (n, change) in changes.iter().enumerate() {
            let op = self.op(n, key, *change);
            store.enqueue_pending_op(account(), op).await.unwrap();
        }
        let provider = self.site.bound(&self.folders[0]).await;
        let ttl = Duration::from_mins(5);
        drain_outbox(&provider, &store, &account(), WorkerId::new("live"), ttl)
            .await
            .unwrap()
    }

    pub(crate) async fn clear(self) {
        let inbox = MailboxId::try_from("INBOX").unwrap();
        let direct = self.site.bound(&inbox).await;
        for target in self.folders {
            let delete = MailboxEdit::Delete { target };
            direct.edit_mailbox(&account(), &delete).await.unwrap();
        }
    }
}

/// Runs every case on `site`, then fails once with all that left the message anywhere else.
pub(crate) async fn check<S: Site>(site: &S) {
    let mut wrong = Vec::new();
    for (changes, expected) in [
        (&[Change::Move(1), Change::Move(2)][..], (2, false, false)),
        (&[Change::Junk(1), Change::NotJunk(0)], (0, false, false)),
        (&[Change::Junk(1), Change::Move(2)], (2, false, false)),
        (&[Change::Move(1), Change::Read], (1, true, false)),
        (&[Change::Junk(1), Change::Read], (1, true, true)),
    ] {
        let scene = Scene::new(site).await;
        let (key, ..) = scene.copy(0).await.expect("the imported message");
        let report = scene.drain(&key, changes).await;
        let found = scene.found().await;
        scene.clear().await;
        eprintln!("{changes:?}: {found:?}");
        if found != [expected] {
            wrong.push(format!("{changes:?}: {found:?}, {report:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
