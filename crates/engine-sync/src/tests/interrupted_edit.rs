//! A write that is no send, cut off with its process: whether the next process makes it again
//! turns on whether it had begun to leave.

use engine_core::write::PendingOpId;
use engine_provider::before_change;
use tokio::sync::Notify;

use super::*;
use crate::{create_calendar_event, edit_mail};

const TTL: Duration = Duration::from_mins(5);

/// A provider that never finishes a write, whose process ends once one has got as far as `cut`.
struct Cut {
    at: At,
    reached: Notify,
    /// Whether it says that it records its changes.
    records: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    /// Still connecting.
    Connecting,
    /// The change went out, and no answer came.
    Handed,
}

impl Cut {
    fn new(cut: At, records: bool) -> Self {
        Self {
            at: cut,
            reached: Notify::new(),
            records,
        }
    }

    async fn write<T>(&self) -> ProviderResult<T> {
        if self.at == At::Handed {
            before_change().await?;
        }
        self.reached.notify_one();
        core::future::pending().await
    }

    /// Runs `work` until a write has got as far as the cut, and ends it there.
    async fn end(&self, work: impl Future) {
        tokio::select! {
            _ = work => panic!("the write never finishes"),
            () = self.reached.notified() => {}
        }
    }
}

#[async_trait::async_trait]
impl Provider for Cut {
    fn connection_info(&self) -> ConnectionInfo {
        let capabilities = Capabilities::none().with_mail();
        ConnectionInfo::new(if self.records {
            capabilities.with_changes_recorded()
        } else {
            capabilities
        })
    }

    async fn edit_mail(
        &self,
        _account: &AccountId,
        _edit: &MailEdit,
    ) -> ProviderResult<MailEditReceipt> {
        self.write().await
    }
}

impl CalendarSync for Cut {}

impl engine_provider::MailboxWrites for Cut {}

#[async_trait::async_trait]
impl CalendarWrites for Cut {
    async fn create_event(
        &self,
        _account: &AccountId,
        _draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        self.write().await
    }
}

fn store() -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-07-06T00:00:00Z".parse().unwrap());
    SqliteStore::open_in_memory(clock).unwrap()
}

/// What the next process finds of the one write in the outbox.
async fn after_the_restart(store: &SqliteStore<ManualClock>) -> Option<PendingOpState> {
    assert_eq!(store.recover_interrupted_ops().await.unwrap(), 1);
    store.pending_op_state(PendingOpId::new(1)).await.unwrap()
}

#[tokio::test]
async fn an_edit_cut_off_while_connecting_is_made_again() {
    for (cut, left) in [
        (At::Connecting, PendingOpState::Pending),
        (At::Handed, PendingOpState::Cancelled),
    ] {
        let store = store();
        let provider = Cut::new(cut, true);
        let acct = account();
        let edit = MailEdit::delete(ProviderKey::new("m1").unwrap());
        let worker = WorkerId::new("first-process");
        provider
            .end(edit_mail(
                &provider,
                &store,
                &acct,
                worker,
                TTL,
                "delete-m1",
                &edit,
            ))
            .await;
        assert_eq!(after_the_restart(&store).await, Some(left));
        if left == PendingOpState::Pending {
            // Offline this time, and no harm done: a drain takes it up.
            let drain = drain_outbox(&provider, &store, &acct, WorkerId::new("next"), TTL);
            provider.end(drain).await;
            assert_eq!(after_the_restart(&store).await, Some(left));
        }
    }
}

/// The words of a new event are in the outbox alone until the server has them.
#[tokio::test]
async fn an_event_cut_off_while_connecting_keeps_its_words() {
    let store = store();
    let provider = Cut::new(At::Connecting, true);
    let acct = account();
    let draft = super::calendar_write::draft("event-1");
    let worker = WorkerId::new("first-process");
    provider
        .end(create_calendar_event(
            &provider, &store, &acct, worker, TTL, "create-1", &draft,
        ))
        .await;
    assert_eq!(
        after_the_restart(&store).await,
        Some(PendingOpState::Pending)
    );
    let rows = store.list_pending_ops(acct).await.unwrap();
    assert_eq!(rows[0].payload, serde_json::to_value(&draft).unwrap());
}

/// Nothing says where an adapter that makes no promise was cut off.
#[tokio::test]
async fn a_write_by_an_adapter_that_records_nothing_may_have_been_made() {
    let store = store();
    let provider = Cut::new(At::Connecting, false);
    let acct = account();
    let edit = MailEdit::delete(ProviderKey::new("m1").unwrap());
    let worker = WorkerId::new("first-process");
    provider
        .end(edit_mail(
            &provider,
            &store,
            &acct,
            worker,
            TTL,
            "delete-m1",
            &edit,
        ))
        .await;
    assert_eq!(
        after_the_restart(&store).await,
        Some(PendingOpState::Cancelled)
    );
}
