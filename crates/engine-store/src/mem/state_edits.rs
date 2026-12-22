//! Showing a queued state change before the server confirms it: `MemStore`'s side of
//! [`StateEdit`]. The same three moments as `store-sqlite`'s `state_edits`, which carries the
//! reasoning; the contract suite holds the two to one behaviour.
//!
//! Each axis of a message's state ([`MembershipKind`]) is shown on its own: a change to one never
//! rewrites another.

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::{Keyword, MailFlags},
    search_index::{MembershipKind, MembershipRow},
    time::UtcDateTime,
    write::{PendingOpId, StateEdit},
};

use super::{Inner, ScopeCell, outbox::cancel_waiting_on};
use crate::outbox::PendingOpState;

/// What the server last reported on one axis of one message, while a change to it is queued.
pub(super) type ServerSetKey = (AccountId, ProviderKey, MembershipKind);

impl Inner {
    /// Shows `edit`, just queued by one of `account`'s ops.
    pub(super) fn state_edit_queued(&mut self, account: &AccountId, edit: &StateEdit) {
        let Some(held) = self.held_values(account, &edit.key, edit.kind) else {
            return;
        };
        let server = self
            .server_sets
            .entry((account.clone(), edit.key.clone(), edit.kind))
            .or_insert(held)
            .clone();
        let unsettled = self.shown_edits(account, &edit.key, edit.kind);
        self.show(
            account,
            &edit.key,
            edit.kind,
            &StateEdit::shown(&server, &unsettled),
        );
    }

    /// Re-applies the queued changes to the messages a sync of `scope`'s rows just wrote, on the
    /// axes it wrote for each
    /// ([`DerivedWrite::state_written`](crate::apply::DerivedWrite::state_written)); `finished`
    /// is whether the commit ends the pass.
    pub(super) fn state_edits_synced(
        &mut self,
        account: &AccountId,
        scope: &engine_core::sync::SyncScope,
        written: &[(ProviderKey, Vec<MembershipKind>)],
        observed_from: Option<UtcDateTime>,
        finished: bool,
    ) {
        let let_go: Vec<(PendingOpId, StateEdit)> = self
            .ops
            .iter()
            .filter(|(_, op)| op.account == *account && op.was_let_go())
            .filter(|(_, op)| observed_from.is_none_or(|from| op.settled_at <= Some(from)))
            .filter_map(|(id, op)| Some((*id, op.op.state_edit.clone()?)))
            .collect();
        for (key, axes) in written {
            for &kind in axes {
                let Some(cell) = self.scopes.get(scope) else {
                    return;
                };
                if !cell.messages.contains_key(key) {
                    break;
                }
                let server = row_values(cell, key, kind);
                for (op, edit) in &let_go {
                    if edit.key == *key && edit.kind == kind {
                        self.forget(*op);
                    }
                }
                let accepted = observed_from.map_or_default(|since| {
                    self.edits(account, key, kind, |op| {
                        op.state == PendingOpState::Succeeded
                            && op.settled_at.is_some_and(|at| at > since)
                    })
                });
                let unsettled = self.shown_edits(account, key, kind);
                if unsettled.is_empty() {
                    self.server_sets
                        .remove(&(account.clone(), key.clone(), kind));
                    if accepted.is_empty() {
                        continue;
                    }
                }
                let server = StateEdit::shown(&server, &accepted);
                if !unsettled.is_empty() {
                    self.server_sets
                        .insert((account.clone(), key.clone(), kind), server.clone());
                }
                self.show(account, key, kind, &StateEdit::shown(&server, &unsettled));
            }
        }
        if finished {
            for (op, edit) in let_go {
                self.unreported(account, scope, op, &edit);
            }
        }
    }

    /// Shows the server set of a message a finished pass of `scope` had nothing to say about,
    /// `op` having been let go before the pass began.
    fn unreported(
        &mut self,
        account: &AccountId,
        scope: &engine_core::sync::SyncScope,
        op: PendingOpId,
        edit: &StateEdit,
    ) {
        let forgotten = self.ops[&op].op.state_edit.is_none();
        let here =
            (self.scopes.get(scope)).is_some_and(|cell| cell.messages.contains_key(&edit.key));
        if forgotten || (!here && self.held_values(account, &edit.key, edit.kind).is_some()) {
            return;
        }
        self.forget(op);
        self.settle_state_edit(account, edit, PendingOpState::Cancelled);
    }

    /// Stops showing the change of `op`, which was let go and which the server has since spoken on.
    fn forget(&mut self, op: PendingOpId) {
        if let Some(cell) = self.ops.get_mut(&op) {
            cell.op.state_edit = None;
        }
    }

    /// Applies every change-carrying op that reached a terminal state since the last call:
    /// an accepted change joins the server set, one let go stays shown, any other drops out of what
    /// is shown. An op that will never succeed takes the ops that wait on it with it.
    ///
    /// One sweep after every outbox transition, rather than a call at each of the paths that
    /// can settle an op (an outcome, a cancellation, a recovered attempt whose retries ran out).
    pub(super) fn settle_state_edits(&mut self, now: UtcDateTime) {
        let cancelled: Vec<(AccountId, PendingOpId)> = (self.ops.iter())
            .filter(|(_, op)| op.state == PendingOpState::Cancelled && op.settled_at.is_none())
            .map(|(id, op)| (op.account.clone(), *id))
            .collect();
        for (account, id) in cancelled {
            cancel_waiting_on(&mut self.ops, &account, id);
        }
        let newly: Vec<(AccountId, StateEdit, PendingOpState)> = self
            .ops
            .values_mut()
            .filter(|op| op.state.is_terminal() && op.settled_at.is_none())
            .filter_map(|op| {
                op.settled_at = Some(now);
                op.op
                    .state_edit
                    .clone()
                    .map(|edit| (op.account.clone(), edit, op.state))
            })
            .collect();
        for (account, edit, state) in newly {
            self.settle_state_edit(&account, &edit, state);
        }
    }

    fn settle_state_edit(&mut self, account: &AccountId, edit: &StateEdit, state: PendingOpState) {
        let entry = (account.clone(), edit.key.clone(), edit.kind);
        let Some(mut server) = self.server_sets.get(&entry).cloned() else {
            return;
        };
        if state == PendingOpState::Succeeded {
            edit.apply_to(&mut server);
        }
        let unsettled = self.shown_edits(account, &edit.key, edit.kind);
        if unsettled.is_empty() {
            self.server_sets.remove(&entry);
        } else {
            self.server_sets.insert(entry, server.clone());
        }
        self.show(
            account,
            &edit.key,
            edit.kind,
            &StateEdit::shown(&server, &unsettled),
        );
    }

    /// The changes shown on top of `key`'s server set on `kind`, in the order they were queued:
    /// those unsettled, and those let go, each followed by any accepted since.
    fn shown_edits(
        &self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
    ) -> Vec<StateEdit> {
        let mut after_let_go = false;
        self.edits(account, key, kind, |op| {
            after_let_go |= op.was_let_go();
            !op.state.is_terminal()
                || op.was_let_go()
                || (after_let_go && op.state == PendingOpState::Succeeded)
        })
    }

    /// `account`'s changes to `key`'s `kind` whose op passes `keep`, in the order queued.
    fn edits(
        &self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
        mut keep: impl FnMut(&super::OpCell) -> bool,
    ) -> Vec<StateEdit> {
        self.ops
            .values()
            .filter(|op| op.account == *account)
            .filter_map(|op| Some((op, op.op.state_edit.as_ref()?)))
            .filter(|(op, edit)| edit.key == *key && edit.kind == kind && keep(op))
            .map(|(_, edit)| edit.clone())
            .collect()
    }

    fn held_values(
        &self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
    ) -> Option<BTreeSet<String>> {
        self.scopes
            .iter()
            .find(|(scope, cell)| scope.account() == account && cell.messages.contains_key(key))
            .map(|(_, cell)| row_values(cell, key, kind))
    }

    /// Writes `values` as what every one of `account`'s rows for `key` shows on `kind`, and for
    /// the keyword axis the `flags` bitfield beside it. A message is always filed somewhere, so a
    /// change that would leave it in no mailbox is not shown: where it lands (a Gmail message
    /// with no label left is in the archive) is the next sync's to say.
    fn show(
        &mut self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
        values: &BTreeSet<String>,
    ) {
        if kind == MembershipKind::Mailbox && values.is_empty() {
            return;
        }
        let flags = (kind == MembershipKind::Keyword).then(|| {
            let keywords: BTreeSet<Keyword> = values
                .iter()
                .filter_map(|value| Keyword::new(value.as_str()).ok())
                .collect();
            MailFlags::from_keywords(&keywords)
        });
        for (scope, cell) in &mut self.scopes {
            if scope.account() != account {
                continue;
            }
            let Some(row) = cell.messages.get_mut(key) else {
                continue;
            };
            if let Some(flags) = flags {
                row.flags = flags;
            }
            let memberships = cell.memberships.entry(key.clone()).or_default();
            memberships.retain(|m| m.kind != kind);
            memberships.extend(values.iter().map(|value| MembershipRow {
                key: key.clone(),
                kind,
                value: value.clone(),
            }));
        }
    }
}

fn row_values(cell: &ScopeCell, key: &ProviderKey, kind: MembershipKind) -> BTreeSet<String> {
    cell.memberships
        .get(key)
        .into_iter()
        .flatten()
        .filter(|m| m.kind == kind)
        .map(|m| m.value.clone())
        .collect()
}
