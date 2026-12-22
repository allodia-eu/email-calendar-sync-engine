//! The background drainer: the pass that finally attempts what the inline drivers
//! recorded and left behind.
//!
//! The inline drivers run one op at the moment a user asks for it. Anything that failed
//! stayed durably enqueued and nothing came back for it, so a write attempted without a
//! network silently never happened (issue #60). This is what comes back.
//!
//! **It claims only what it can run.** A pass reads the account's queue, keeps the ops
//! whose [`PendingOpKind`] it dispatches, and takes each one under a *targeted* claim. The
//! batch claim would lease whatever is runnable, including kinds this pass cannot
//! dispatch, and an op leased by a worker that will not resolve it is held for its whole
//! lease: the failure #202 removed from the inline path, which must not come back here.
//!
//! **Mail only, so far.** A draft, a mail edit, a report and a folder change
//! are complete in the payload: the provider call takes the account and the request and
//! nothing else (a folder change reads the folder list first, from the same provider). A
//! calendar patch or delete takes the `base` event *beside* the request, so draining one
//! means re-reading it from the store and re-applying the stored intent to it, which is
//! also the conflict recovery and is its own piece of work. Until then those ops stay
//! queued, untouched and counted as deferred, rather than being leased and abandoned.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{ids::AccountId, write::PendingOpId};
use engine_provider::Provider;
use engine_store::{
    ClaimRejection, LeaseRequest, PendingOpClaim, PendingOpRow, PendingOpState, Store, StoreRead,
    WorkerId,
};

pub use super::drain_report::{DrainOutcome, DrainReport, DrainedOp, WithdrawnOp};
use super::{
    drain_ops::{MailOp, run_one},
    turns::queue_of,
};
use crate::SyncError;

/// Attempts every op in `account`'s outbox that is due and that this pass can dispatch.
///
/// Ops on one thing go in the order they were asked for, but for a change that has to be made
/// before an older one or that takes its place. One that a later op has made pointless while both
/// waited is withdrawn, and the report names it ([`WithdrawnOp`]).
///
/// The host decides *when*: on reconnect (it owns the reachability signal), after a sync,
/// or when a user asks. The engine polls nothing — a timer here would wake a dead network
/// on a battery.
///
/// # Errors
///
/// Returns [`SyncError::Store`] if the queue cannot be read or an outcome cannot be
/// recorded, and [`SyncError::Unrecorded`] where that outcome is a send that was delivered
/// or may have been. A **provider** failure is not an error: it is recorded against its op and
/// reported in the [`DrainReport`], because one unreachable recipient must not stop the
/// rest of the queue going out.
///
/// An error ends the pass without its report. What was made is recorded, and what was withdrawn is
/// `Cancelled`; a host that needs to know reads the outbox again.
pub async fn drain_outbox<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
    worker: WorkerId,
    ttl: Duration,
) -> Result<DrainReport, SyncError>
where
    P: Provider,
    S: Store + StoreRead,
{
    let mut pass = Pass {
        provider,
        store,
        account,
        worker,
        ttl,
        done: BTreeSet::new(),
        stuck: BTreeSet::new(),
        report: DrainReport::default(),
    };
    for row in store.list_pending_ops(account.clone()).await? {
        match dispatchable(&row) {
            Some(op) => pass.take(&row, op).await?,
            None => pass.report.deferred += usize::from(!row.state.is_terminal()),
        }
    }
    Ok(pass.report)
}

/// The write this pass would run for `row`, or `None` to leave it alone.
///
/// Three reasons to leave one: it carries no kind (enqueued before the store recorded
/// one, so nothing says which request type its payload is), it is not `Pending` (in
/// flight under someone else's lease, or awaiting a confirmation no retry may resolve),
/// or it is a kind whose provider call needs more than the payload.
fn dispatchable(row: &PendingOpRow) -> Option<MailOp> {
    if row.state != PendingOpState::Pending {
        return None;
    }
    MailOp::of(row.kind?)
}

/// One pass over an account's outbox.
struct Pass<'a, P, S> {
    provider: &'a P,
    store: &'a S,
    account: &'a AccountId,
    worker: WorkerId,
    ttl: Duration,
    /// The ops this pass is finished with, whatever became of them.
    done: BTreeSet<PendingOpId>,
    /// The ops that wait on another that did not succeed, or not yet: they hold nothing back.
    stuck: BTreeSet<PendingOpId>,
    report: DrainReport,
}

impl<P: Provider, S: Store + StoreRead> Pass<'_, P, S> {
    /// Gives op `row` its turn: first to each op that goes before it or takes its place, then to
    /// itself, unless one of those waits still.
    async fn take(&mut self, row: &PendingOpRow, op: MailOp) -> Result<(), SyncError> {
        // What it waits on may have gone out since it was tried in the turn of another.
        self.stuck.remove(&row.id);
        while !self.done.contains(&row.id) {
            let (queue, withdrawn) =
                queue_of(self.store, self.account, &row.resource_key, &self.stuck).await?;
            self.report.withdrawn.extend(withdrawn);
            let other = queue
                .taking_the_turn_of(row.id, &self.done)
                .and_then(|(id, kind)| Some((id, MailOp::of(kind)?)));
            let (id, op) = other.unwrap_or((row.id, op));
            let goes_on = self.run(id, op, queue.turn_of(id)).await?;
            if id != row.id && self.stuck.contains(&id) {
                self.done.remove(&id);
            }
            if !goes_on && self.done.insert(row.id) {
                self.report.deferred += 1;
            }
        }
        Ok(())
    }

    /// Claims op `id` in `turn` and runs it. `false` where it waits still, and so does every op
    /// that is to follow it.
    async fn run(
        &mut self,
        id: PendingOpId,
        op: MailOp,
        turn: Option<PendingOpId>,
    ) -> Result<bool, SyncError> {
        self.done.insert(id);
        let req = LeaseRequest::new(self.worker.clone(), self.ttl).in_turn_of(turn);
        // Targeted: this pass leases exactly the op it is about to run. A refusal is the
        // store's answer that the op is not this pass's to take (still backing off, behind
        // an older op that is, or on a resource with a live write), not a failure.
        let (store, account) = (self.store, self.account);
        let leased = match store.claim_pending_op(account.clone(), id, req).await? {
            PendingOpClaim::Leased(leased) => leased,
            // Settled since the queue was read, or behind an op that is counted itself where any
            // pass will still run it.
            PendingOpClaim::Refused(ClaimRejection::Settled) => return Ok(true),
            PendingOpClaim::Refused(ClaimRejection::DependencyUnmet) => {
                self.stuck.insert(id);
                return Ok(true);
            }
            PendingOpClaim::Refused(_) => {
                self.report.deferred += 1;
                return Ok(false);
            }
        };
        let running = run_one(self.provider, store, account, &leased, op, self.ttl);
        let Some(ran) = super::holding(store, &leased.lease, self.ttl, running).await? else {
            // Another worker took the op over while this pass was cut off from it.
            self.report.deferred += 1;
            return Ok(false);
        };
        let waits = matches!(ran.outcome, DrainOutcome::Parked { .. });
        self.report.withdrawn.extend(ran.withdrawn);
        self.report.attempted.push(DrainedOp {
            id,
            kind: leased.op.kind,
            outcome: ran.outcome,
            provider_key: ran.key,
        });
        Ok(!waits)
    }
}
