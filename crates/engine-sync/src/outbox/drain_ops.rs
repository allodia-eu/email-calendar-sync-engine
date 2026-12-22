//! Running one op a drain claimed: the kinds it dispatches, the provider call each comes to, and
//! what the store made of the answer.

use core::time::Duration;

use engine_core::{
    error::FailureClass,
    ids::{AccountId, ProviderKey},
    write::{PendingOpKind, PendingOutcome},
};
use engine_provider::{
    Draft, DraftReceipt, LabelChange, MailEdit, MessageReport, Provider, SentCopy,
};
use engine_store::{LeasedPendingOp, Store, StoreError, StoreRead};

use super::{
    changing,
    drafts::DraftPut,
    drain_report::{DrainOutcome, WithdrawnOp},
    mail::still_to_make,
    mailbox_plan::MailboxChange,
    record_failure,
    submit::Attempt,
    write_applied,
};
use crate::SyncError;

/// The writes this pass runs: exactly the kinds whose provider call is complete in the
/// stored payload.
///
/// A type rather than a subset of [`PendingOpKind`] checked by hand, so [`run_one`] and
/// [`run_write`] match exhaustively. The alternative leaves a fallback arm for kinds
/// [`MailOp::of`] already excluded: unreachable, untestable, and one edit away from
/// being neither. A send is its own variant because it runs under a hand-over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MailOp {
    Submit,
    Write(Write),
}

/// The writes that send nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Write {
    Edit,
    Report,
    DraftPut,
    DraftDelete,
    Mailbox,
    Label,
}

impl MailOp {
    /// The write a pass runs for an op of `kind`, or `None` for a kind whose provider call needs
    /// more than the payload.
    pub(super) fn of(kind: PendingOpKind) -> Option<Self> {
        Some(match kind {
            PendingOpKind::MailSubmit => Self::Submit,
            PendingOpKind::MailEdit => Self::Write(Write::Edit),
            PendingOpKind::MailReport => Self::Write(Write::Report),
            PendingOpKind::MailDraftPut => Self::Write(Write::DraftPut),
            PendingOpKind::MailDraftDelete => Self::Write(Write::DraftDelete),
            PendingOpKind::MailboxEdit => Self::Write(Write::Mailbox),
            PendingOpKind::MailLabelEdit => Self::Write(Write::Label),
            PendingOpKind::CalendarCreate
            | PendingOpKind::CalendarPatch
            | PendingOpKind::CalendarDocument
            | PendingOpKind::CalendarRsvp
            | PendingOpKind::CalendarDelete
            | PendingOpKind::ContactCreate
            | PendingOpKind::ContactPatch
            | PendingOpKind::ContactDelete => return None,
        })
    }
}

/// What running one op produced: its outcome, the key it resolved to if any, and the ops it took
/// the place of.
pub(super) struct Ran {
    pub(super) outcome: DrainOutcome,
    pub(super) key: Option<ProviderKey>,
    pub(super) withdrawn: Vec<WithdrawnOp>,
}

impl Ran {
    /// An outcome that names nothing: a failure, a park, or a write with no key to keep.
    const fn bare(outcome: DrainOutcome) -> Self {
        Self {
            outcome,
            key: None,
            withdrawn: Vec::new(),
        }
    }

    /// A success that resolved to `key`.
    const fn keyed(outcome: DrainOutcome, key: ProviderKey) -> Self {
        Self {
            outcome,
            key: Some(key),
            withdrawn: Vec::new(),
        }
    }
}

/// Runs one claimed op and records its outcome under the lease it was claimed with. `None`
/// when the outcome could not be recorded because the op is no longer this pass's.
pub(super) async fn run_one<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    op: MailOp,
    ttl: Duration,
) -> Result<Option<Ran>, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    match op {
        MailOp::Submit => send(provider, store, account, leased, ttl).await,
        // A write whose lease was recovered under it (a lapsed lease, or another process's
        // start-up recovery) is no longer this pass's: it must not stop the rest of the queue.
        MailOp::Write(write) => match run_write(provider, store, account, leased, write).await {
            Ok(ran) => Ok(Some(ran)),
            Err(
                SyncError::Store(StoreError::StaleLease)
                | SyncError::Unrecorded(StoreError::StaleLease),
            ) => Ok(None),
            Err(err) => Err(err),
        },
    }
}

/// Runs one claimed send (`submit::attempt`).
async fn send<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    ttl: Duration,
) -> Result<Option<Ran>, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let Some(draft) = decode::<Draft>(store, leased).await? else {
        return Ok(Some(Ran::bare(undecodable("draft"))));
    };
    Ok(Some(
        match super::submit::attempt(provider, store, account, leased, &draft, ttl).await? {
            Attempt::Delivered(receipt) => {
                let outcome = match receipt.sent_copy {
                    SentCopy::Filed => DrainOutcome::Succeeded,
                    SentCopy::Unfiled { detail } => DrainOutcome::SentNotFiled { detail },
                };
                Ran::keyed(outcome, receipt.email_key)
            }
            Attempt::Found(found) => Ran::keyed(DrainOutcome::Succeeded, found.key),
            Attempt::Unknown(err) => Ran::bare(DrainOutcome::AwaitingConfirmation {
                detail: err.detail().to_owned(),
            }),
            Attempt::Refused(err) => Ran::bare(settled(store, leased, &err).await?),
            Attempt::Superseded(_) => return Ok(None),
        },
    ))
}

/// Runs one claimed write that is not a send.
async fn run_write<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    leased: &LeasedPendingOp,
    write: Write,
) -> Result<Ran, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let capabilities = provider.connection_info().capabilities;
    match write {
        Write::DraftPut => {
            let Some(request) = decode::<DraftPut>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("draft put")));
            };
            let put = provider.put_draft(
                account,
                &request.draft,
                request.replacing.as_ref(),
                &request.metadata,
            );
            match changing(store, &leased.lease, capabilities, put).await {
                Ok(DraftReceipt { key, .. }) => {
                    write_applied(store, leased, key.clone()).await?;
                    // The key travels back in the report, because it is not necessarily
                    // the one that went in: a caller that queued this save while offline
                    // has to learn what the draft is stored under before it saves again,
                    // or it stores a second copy beside the first.
                    Ok(Ran::keyed(DrainOutcome::Succeeded, key))
                }
                Err(err) => settle(store, leased, &err).await.map(Ran::bare),
            }
        }
        Write::DraftDelete => {
            let Some(key) = decode::<ProviderKey>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("draft delete")));
            };
            let deleted = provider.delete_draft(account, &key);
            match changing(store, &leased.lease, capabilities, deleted).await {
                Ok(()) => {
                    write_applied(store, leased, key.clone()).await?;
                    Ok(Ran::keyed(DrainOutcome::Succeeded, key))
                }
                Err(err) => settle(store, leased, &err).await.map(Ran::bare),
            }
        }
        Write::Mailbox => {
            let Some(change) = decode::<MailboxChange>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("folder change")));
            };
            let made = super::mailbox::run(provider, store, account, leased, &change).await?;
            let (outcome, key) = match made.mailbox {
                Ok(mailbox) => (DrainOutcome::Succeeded, mailbox.map(|id| id.key().clone())),
                Err(err) => (settled(store, leased, &err).await?, None),
            };
            Ok(Ran {
                outcome,
                key,
                withdrawn: made.withdrawn,
            })
        }
        Write::Label => {
            let Some(change) = decode::<LabelChange>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("label change")));
            };
            match super::label::run(provider, store, account, leased, &change).await? {
                Ok(applied) => Ok(Ran {
                    outcome: DrainOutcome::Succeeded,
                    key: applied.label.map(|id| {
                        ProviderKey::new(id.to_string()).expect("a label id's text is never empty")
                    }),
                    withdrawn: Vec::new(),
                }),
                Err(err) => Ok(Ran::bare(settled(store, leased, &err).await?)),
            }
        }
        Write::Edit => {
            let Some(edit) = decode::<MailEdit>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("mail edit")));
            };
            let edit = still_to_make(&edit, leased.op.state_edit.as_ref());
            let edited = provider.edit_mail(account, &edit);
            match changing(store, &leased.lease, capabilities, edited).await {
                Ok(receipt) => {
                    let edited = receipt.message_key.clone();
                    write_applied(store, leased, receipt.message_key).await?;
                    Ok(Ran::keyed(DrainOutcome::Succeeded, edited))
                }
                Err(err) => settle(store, leased, &err).await.map(Ran::bare),
            }
        }
        Write::Report => {
            let Some(report) = decode::<MessageReport>(store, leased).await? else {
                return Ok(Ran::bare(undecodable("message report")));
            };
            let reported = provider.report_message(account, &report);
            match changing(store, &leased.lease, capabilities, reported).await {
                Ok(receipt) => {
                    let reported = receipt.message_key.clone();
                    write_applied(store, leased, receipt.message_key).await?;
                    Ok(Ran::keyed(DrainOutcome::Succeeded, reported))
                }
                Err(err) => settle(store, leased, &err).await.map(Ran::bare),
            }
        }
    }
}

/// Records a provider failure and reports what the store made of it: queued again, settled, or
/// never to be repeated because its outcome is unknown.
///
/// The store owns that decision (`store-and-sync.md`): it counts the attempt and compares
/// the class against the attempt bound. Reading the state back after the write is what
/// keeps this from being a second, disagreeing copy of the rule.
async fn settle<S: Store + StoreRead>(
    store: &S,
    leased: &LeasedPendingOp,
    err: &engine_provider::ProviderError,
) -> Result<DrainOutcome, SyncError> {
    record_failure(store, leased, err).await?;
    settled(store, leased, err).await
}

/// Whether the store parked or settled a failure already recorded against `leased`.
async fn settled<S: Store + StoreRead>(
    store: &S,
    leased: &LeasedPendingOp,
    err: &engine_provider::ProviderError,
) -> Result<DrainOutcome, SyncError> {
    if err.requires_confirmation() {
        return Ok(DrainOutcome::AwaitingConfirmation {
            detail: err.detail().to_owned(),
        });
    }
    let class = err.class();
    let row = store
        .list_waiting_ops(leased.lease.account().clone(), &leased.op.resource_key)
        .await?
        .into_iter()
        .find(|row| row.id == leased.id);
    Ok(match row {
        Some(row) => DrainOutcome::Parked {
            class,
            attempts: row.attempts,
        },
        // Settled: the class was not retryable, or the attempts ran out.
        None => DrainOutcome::Failed { class },
    })
}

/// Deserialises a claimed op's payload into the request its kind names, settling the op
/// as permanently failed and returning `None` when it cannot be read.
///
/// A pass must not abort here. One op whose payload this build cannot read would
/// otherwise stop every op behind it draining, for ever, and the unreadable one is not
/// coming back however many times it is tried.
async fn decode<T: serde::de::DeserializeOwned>(
    store: &impl Store,
    leased: &LeasedPendingOp,
) -> Result<Option<T>, SyncError> {
    let Ok(request) = serde_json::from_value(leased.op.payload.clone()) else {
        store
            .mark_pending_op(
                &leased.lease,
                PendingOutcome::Failed {
                    class: FailureClass::Permanent,
                    retry_after: None,
                },
            )
            .await?;
        return Ok(None);
    };
    Ok(Some(request))
}

/// The outcome for an op whose payload could not be read.
fn undecodable(what: &str) -> DrainOutcome {
    DrainOutcome::Undecodable {
        detail: format!("queued {what} could not be read by this build"),
    }
}
