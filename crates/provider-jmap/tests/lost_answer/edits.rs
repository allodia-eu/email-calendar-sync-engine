//! What a mail write becomes on a real server when the server made it and its answer was lost,
//! whichever protocol carries it.
//!
//! For each verb the first request is made and its answer lost, another client undoes the change
//! on a connection of its own, and the outbox is drained twice more once every backoff is over. A
//! write made again would undo what the other client did, store a second draft, or destroy a
//! message somebody undeleted.

use core::{fmt, time::Duration};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    membership::Memberships,
    raw::RawMime,
};
use engine_provider::{MailEdit, MailboxEdit, MailboxWrites, Provider, import::MessageImport};
use engine_store::{MailSelector, ManualClock, PendingOpState, Store, StoreRead, WorkerId};
use engine_sync::{DrainOutcome, IgnoreCommits, StreamTuning, drain_outbox, sync_mail};
use store_sqlite::SqliteStore;

mod scene;
use scene::{Scene, flagged};

const TTL: Duration = Duration::from_mins(5);

/// The verbs whose answer is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Flag,
    Move,
    Delete,
    Report,
    DraftSave,
    FolderCreate,
    FolderRename,
    FolderDelete,
    LabelDelete,
}

const VERBS: [Verb; 9] = [
    Verb::Flag,
    Verb::Move,
    Verb::Delete,
    Verb::Report,
    Verb::DraftSave,
    Verb::FolderCreate,
    Verb::FolderRename,
    Verb::FolderDelete,
    Verb::LabelDelete,
];

/// One account on a live server.
pub(crate) trait Site {
    type Provider: Provider + MailboxWrites;

    /// The account over a connection that loses nothing, bound to `mailbox` where the protocol
    /// binds one.
    async fn direct(&self, mailbox: &MailboxId) -> Self::Provider;

    /// The account over a proxy that loses the answer to the first request of `verb`, and how
    /// many such requests the server was given.
    async fn losing(&self, verb: Verb) -> (Self::Provider, Arc<AtomicUsize>);

    /// Whether another client can undelete a deleted message; elsewhere it is gone.
    const UNDELETES: bool = false;

    /// Undeletes the message `key` as another client.
    async fn undelete(&self, _key: &ProviderKey) {}
}

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn unique(what: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{what} {nanos}")
}

/// What became of one verb.
struct Became {
    verb: Verb,
    outcome: DrainOutcome,
    requests: usize,
    state: Option<PendingOpState>,
    stands: bool,
    shown_as_held: bool,
}

impl Became {
    fn is_unknown_and_left_alone(&self) -> bool {
        let settled = if self.verb == Verb::DraftSave {
            PendingOpState::NeedsConfirmation
        } else {
            PendingOpState::Cancelled
        };
        matches!(self.outcome, DrainOutcome::AwaitingConfirmation { .. })
            && self.requests == 1
            && self.state == Some(settled)
            && self.stands
            && self.shown_as_held
    }
}

impl fmt::Display for Became {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?}: {:?}, {} request(s), {:?}, the other client's change stands: {}, shown as the \
             server has it: {}",
            self.verb, self.outcome, self.requests, self.state, self.stands, self.shown_as_held
        )
    }
}

/// Runs every verb on `site`, then fails once with all that were made again, reported as anything
/// but unknown, or left showing what the server does not hold.
pub(crate) async fn check<S: Site>(site: &S) {
    let inbox = MailboxId::try_from("INBOX").unwrap();
    let mut wrong = Vec::new();
    for verb in VERBS {
        let direct = site.direct(&inbox).await;
        let names = [unique("Lost edit"), unique("Lost edit target")];
        let mut made = Vec::new();
        for name in &names {
            let create = MailboxEdit::create(name.clone(), None);
            let receipt = direct.edit_mailbox(&account(), &create).await.unwrap();
            made.push(receipt.mailbox.expect("the create names its folder"));
        }
        let scene = Scene {
            site,
            folder: made.remove(0),
            other: made.remove(0),
            message_id: format!("{}@test.local", unique("lost-edit").replace(' ', "-")),
        };
        let became = one(&scene, verb, &names[1]).await;
        scene
            .clear(&[names[0].clone(), names[1].clone(), scene.made_name()])
            .await;
        eprintln!("{became}");
        if !became.is_unknown_and_left_alone() {
            wrong.push(became.to_string());
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn one<S: Site>(scene: &Scene<'_, S>, verb: Verb, name: &str) -> Became {
    let direct = scene.site.direct(&scene.folder).await;
    if verb != Verb::DraftSave {
        let raw = format!(
            "From: a@test.local\r\nTo: b@test.local\r\nSubject: Lost\r\nMessage-ID: <{}>\r\n\r\n\
             Body\r\n",
            scene.message_id
        );
        let import = MessageImport::new(
            RawMime::new(raw),
            Memberships::new([scene.folder.clone()]).unwrap(),
        );
        let importer = direct.mail_importer().expect("a writable mail account");
        for stored in importer.import_messages(&account(), &[import]).await {
            stored.expect("import the case's message");
        }
    }
    let key = match verb {
        Verb::DraftSave => ProviderKey::new("unused").unwrap(),
        _ => scene.only(&scene.folder).await.id.key().clone(),
    };
    if verb == Verb::LabelDelete {
        scene.set_label(key.clone()).await;
    }

    let clock = ManualClock::new("2026-01-02T03:04:05Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    let worker = || WorkerId::new("live");
    let sync = async || {
        sync_mail(
            core::slice::from_ref(&direct),
            &store,
            &account(),
            worker(),
            TTL,
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
        .await;
    };
    sync().await;
    let (kind, payload) = scene.op(verb, &key).await;
    let op = if verb == Verb::Flag {
        let edit = MailEdit::set_flagged(key.clone(), true);
        engine_sync::queue_mail_edit(&store, &account(), "flag", &edit)
            .await
            .unwrap()
    } else {
        store
            .enqueue_pending_op(
                account(),
                engine_core::write::PendingOp::new(
                    engine_core::write::IdempotencyKey::new("queued").unwrap(),
                    kind,
                    engine_core::write::ResourceKey::new("resource").unwrap(),
                    payload,
                ),
            )
            .await
            .unwrap()
    };

    let (provider, requests) = scene.site.losing(verb).await;
    let drain = async || {
        drain_outbox(&provider, &store, &account(), worker(), TTL)
            .await
            .unwrap()
    };
    let mut report = drain().await;
    let outcome = report.attempted.remove(0).outcome;
    scene.undo(verb, &key, name).await;
    if verb == Verb::Delete {
        let undeleted = !scene.copies(&scene.folder).await.is_empty();
        assert_eq!(
            undeleted,
            S::UNDELETES,
            "what the other client was to leave"
        );
    }
    for _ in 0..2 {
        clock.advance(Duration::from_hours(48));
        drain().await;
    }
    let stands = scene.stands(verb, name).await;
    let shown_as_held = if verb == Verb::Flag {
        sync().await;
        let shown = store
            .list_mail(&[account()], MailSelector::Keys(&[key]), 1)
            .await
            .unwrap();
        shown.len() == 1 && !shown[0].keywords.contains(&flagged())
    } else {
        true
    };
    Became {
        verb,
        outcome,
        requests: requests.load(Ordering::SeqCst),
        state: store.pending_op_state(op).await.unwrap(),
        stands,
        shown_as_held,
    }
}
