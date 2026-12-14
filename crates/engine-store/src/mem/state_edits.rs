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
    write::StateEdit,
};

use super::{Inner, ScopeCell};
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
        let unsettled = self.unsettled_edits(account, &edit.key, edit.kind);
        self.show(
            account,
            &edit.key,
            edit.kind,
            &StateEdit::shown(&server, &unsettled),
        );
    }

    /// Re-applies the queued changes to the messages a sync of `scope`'s rows just wrote, on the
    /// axes it wrote for each
    /// ([`DerivedWrite::state_written`](crate::apply::DerivedWrite::state_written)).
    pub(super) fn state_edits_synced(
        &mut self,
        account: &AccountId,
        scope: &engine_core::sync::SyncScope,
        written: &[(ProviderKey, Vec<MembershipKind>)],
        observed_from: Option<UtcDateTime>,
    ) {
        for (key, axes) in written {
            for &kind in axes {
                let Some(cell) = self.scopes.get(scope) else {
                    return;
                };
                if !cell.messages.contains_key(key) {
                    break;
                }
                let server = row_values(cell, key, kind);
                let accepted = observed_from.map_or_default(|since| {
                    self.edits(account, key, kind, |op| {
                        op.state == PendingOpState::Succeeded
                            && op.settled_at.is_some_and(|at| at > since)
                    })
                });
                let unsettled = self.unsettled_edits(account, key, kind);
                if unsettled.is_empty() && accepted.is_empty() {
                    continue;
                }
                let server = StateEdit::shown(&server, &accepted);
                if !unsettled.is_empty() {
                    self.server_sets
                        .insert((account.clone(), key.clone(), kind), server.clone());
                }
                self.show(account, key, kind, &StateEdit::shown(&server, &unsettled));
            }
        }
    }

    /// Applies every change-carrying op that reached a terminal state since the last call:
    /// an accepted change joins the server set, any other drops out of what is shown.
    ///
    /// One sweep after every outbox transition, rather than a call at each of the paths that
    /// can settle an op (an outcome, a cancellation, a recovered attempt whose retries ran out).
    pub(super) fn settle_state_edits(&mut self, now: UtcDateTime) {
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
            let entry = (account.clone(), edit.key.clone(), edit.kind);
            let Some(mut server) = self.server_sets.get(&entry).cloned() else {
                continue;
            };
            if state == PendingOpState::Succeeded {
                edit.apply_to(&mut server);
            }
            let unsettled = self.unsettled_edits(&account, &edit.key, edit.kind);
            if unsettled.is_empty() {
                self.server_sets.remove(&entry);
            } else {
                self.server_sets.insert(entry, server.clone());
            }
            self.show(
                &account,
                &edit.key,
                edit.kind,
                &StateEdit::shown(&server, &unsettled),
            );
        }
    }

    fn unsettled_edits(
        &self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
    ) -> Vec<StateEdit> {
        self.edits(account, key, kind, |op| !op.state.is_terminal())
    }

    /// `account`'s changes to `key`'s `kind` whose op passes `keep`, in the order queued.
    fn edits(
        &self,
        account: &AccountId,
        key: &ProviderKey,
        kind: MembershipKind,
        keep: impl Fn(&super::OpCell) -> bool,
    ) -> Vec<StateEdit> {
        self.ops
            .values()
            .filter(|op| op.account == *account && keep(op))
            .filter_map(|op| op.op.state_edit.clone())
            .filter(|edit| edit.key == *key && edit.kind == kind)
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
