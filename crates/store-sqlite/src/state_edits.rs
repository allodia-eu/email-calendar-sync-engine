//! Showing a queued state change before the server confirms it ([`StateEdit`]).
//!
//! Three moments write a message's state on an op's behalf, each inside the transaction that
//! causes it:
//!
//! - **Queued** ([`queued`]): the change is shown at once. What the message held on the axis
//!   becomes its server set, unless an earlier change already recorded one.
//! - **A sync wrote the message** ([`synced`]): what the sync wrote is the server's word, so it
//!   becomes the server set, and every change still unsettled is applied on top again. A change the
//!   server accepted after the pass began is applied as well: the pass may have read the message
//!   before the change landed.
//! - **Settled** ([`settled`]): an accepted change joins the server set; one refused for good, or
//!   withdrawn, is simply no longer applied. Either way the message shows the server set with the
//!   changes still unsettled, and the server set is dropped once none are.
//!
//! A change whose op was let go (`engine_store::was_let_go`: nobody knows whether the server made
//! it) stays shown until the server says, so it neither flickers back nor outlives what the server
//! holds. The first pass that began after it was let go is that word, whether it writes the message
//! or, finishing, has nothing to report for it: the message then shows the server set, and the
//! change is shown no more ([`forget`]).
//!
//! Each axis ([`MembershipKind`]: keywords, the mailboxes a message is filed in, categories) has a
//! server set of its own, and a change to one never rewrites another.
//!
//! A message the store does not hold is left alone at every step: the pass that admits it brings
//! its state, and that already includes whatever the server accepted.

use std::collections::BTreeSet;

use engine_core::{search_index::MembershipKind, time::UtcDateTime, write::StateEdit};
use engine_store::{PendingOpState, Result, was_let_go};
use rusqlite::{OptionalExtension, Transaction};

use self::rows::{
    drop_server_set, held_values, row_values, scope_row_account, server_set, show, store_server_set,
};
use crate::{convert, sql};

mod rows;

/// What an apply knows of the pass it belongs to.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PassRead {
    /// When the pass began reading the server. A change accepted after it may be missing from what
    /// the pass read; `None` reads as "now", so no accepted change is re-applied.
    pub(crate) observed_from: Option<UtcDateTime>,
    /// Whether this commit ends it, so a message no commit of it wrote has not changed.
    pub(crate) ends: bool,
}

/// Shows `edit`, just queued by one of `account`'s ops.
pub(crate) fn queued(tx: &Transaction<'_>, account: &str, edit: &StateEdit) -> Result<()> {
    let key = edit.key.as_str();
    let kind = edit.kind;
    let Some(held) = held_values(tx, account, key, kind)? else {
        return Ok(());
    };
    // The change just queued is the newest, and not shown yet.
    let earlier = shown_ops(tx, account, key, kind)?;
    let earlier = earlier.split_last().map_or(&[][..], |(_, earlier)| earlier);
    trust_what_was_read(tx, account, edit, &held, earlier)?;
    let server = if let Some(server) = server_set(tx, account, key, kind)? {
        server
    } else {
        store_server_set(tx, account, key, kind, &held)?;
        held
    };
    let unsettled = shown_edits(tx, account, key, kind)?;
    show(
        tx,
        account,
        key,
        kind,
        &StateEdit::shown(&server, &unsettled),
    )
}

/// Makes `held`, what the message of `edit` shows, the server's word where it is not what `shown`,
/// the changes shown until now, make of the recorded server set.
///
/// An earlier version of the engine has then used the store in between: its sync wrote what the
/// server reported, passing over the changes let go, which it does not know, and leaving a server
/// set it no longer needed. So nothing is left to show of those changes, and the set is out of
/// date unless the queued changes, which that version does know, explain what is shown.
fn trust_what_was_read(
    tx: &Transaction<'_>,
    account: &str,
    edit: &StateEdit,
    held: &BTreeSet<String>,
    shown: &[ShownOp],
) -> Result<()> {
    let (key, kind) = (edit.key.as_str(), edit.kind);
    let Some(server) = server_set(tx, account, key, kind)? else {
        return Ok(());
    };
    let explains = |edits: &[ShownOp]| {
        let made = StateEdit::shown(&server, edits.iter().map(|op| &op.edit));
        // A message is never shown in no mailbox at all (`show`).
        made == *held || (kind == MembershipKind::Mailbox && made.is_empty())
    };
    if explains(shown) {
        return Ok(());
    }
    for op in shown.iter().filter(|op| op.let_go) {
        forget(tx, op.id)?;
    }
    let queued = shown_ops(tx, account, key, kind)?;
    let queued: Vec<ShownOp> = queued
        .into_iter()
        .filter(|op| shown.iter().any(|earlier| earlier.id == op.id))
        .collect();
    if queued.is_empty() && !explains(&queued) {
        store_server_set(tx, account, key, kind, held)?;
    }
    Ok(())
}

/// Re-applies the queued changes to the messages a sync just wrote in `scope_key`, on the axes it
/// wrote for each ([`DerivedWrite::state_written`](engine_store::DerivedWrite::state_written)): an
/// axis the sync did not speak for still shows the queued change, and its server set stays.
pub(crate) fn synced(
    tx: &Transaction<'_>,
    scope_key: &str,
    written: &[(&engine_core::ids::ProviderKey, Vec<MembershipKind>)],
    pass: PassRead,
) -> Result<()> {
    let observed_from = pass.observed_from;
    if !any_to_show(tx, observed_from)? {
        return Ok(());
    }
    let let_go = let_go_before(tx, scope_key, observed_from)?;
    for (key, axes) in written {
        let key = key.as_str();
        let Some(account) = scope_row_account(tx, scope_key, key)? else {
            continue;
        };
        for &kind in axes {
            let server = row_values(tx, scope_key, key, kind)?;
            for (op, edit) in &let_go {
                if edit.key.as_str() == key && edit.kind == kind {
                    forget(tx, *op)?;
                }
            }
            let accepted = observed_from.map_or(Ok(Vec::new()), |since| {
                accepted_since(tx, &account, key, kind, since)
            })?;
            let unsettled = shown_edits(tx, &account, key, kind)?;
            if unsettled.is_empty() {
                drop_server_set(tx, &account, key, kind)?;
                if accepted.is_empty() {
                    continue;
                }
            }
            let server = StateEdit::shown(&server, &accepted);
            if unsettled.is_empty() {
                show(tx, &account, key, kind, &server)?;
            } else {
                store_server_set(tx, &account, key, kind, &server)?;
                show(
                    tx,
                    &account,
                    key,
                    kind,
                    &StateEdit::shown(&server, &unsettled),
                )?;
            }
        }
    }
    if pass.ends {
        for (op, edit) in let_go {
            unreported(tx, scope_key, op, &edit)?;
        }
    }
    Ok(())
}

/// Shows the server set of a message a finished pass of `scope_key` had nothing to say about,
/// `op` having been let go before the pass began: the server still holds what it held. A change
/// the pass did write is forgotten by now, and a message another scope holds is that scope's.
fn unreported(tx: &Transaction<'_>, scope_key: &str, op: i64, edit: &StateEdit) -> Result<()> {
    let key = edit.key.as_str();
    if is_forgotten(tx, op)? {
        return Ok(());
    }
    let account = if let Some(account) = scope_row_account(tx, scope_key, key)? {
        account
    } else {
        let (account, held_elsewhere): (String, bool) = tx
            .query_row(
                "SELECT account, EXISTS (SELECT 1 FROM message
                                          WHERE account = pending_op.account AND provider_key = ?2)
                   FROM pending_op WHERE id = ?1",
                (op, key),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(convert::backend)?;
        if held_elsewhere {
            return Ok(());
        }
        account
    };
    if let Some(held) = held_values(tx, &account, key, edit.kind)? {
        let shown = shown_ops(tx, &account, key, edit.kind)?;
        trust_what_was_read(tx, &account, edit, &held, &shown)?;
    }
    forget(tx, op)?;
    settled(tx, &account, edit, PendingOpState::Cancelled)
}

/// Settles `edit`'s place in what `account`'s message shows, its op having just reached `state`.
pub(crate) fn settled(
    tx: &Transaction<'_>,
    account: &str,
    edit: &StateEdit,
    state: PendingOpState,
) -> Result<()> {
    let key = edit.key.as_str();
    let kind = edit.kind;
    let Some(mut server) = server_set(tx, account, key, kind)? else {
        return Ok(());
    };
    if state == PendingOpState::Succeeded {
        edit.apply_to(&mut server);
    }
    let unsettled = shown_edits(tx, account, key, kind)?;
    if unsettled.is_empty() {
        drop_server_set(tx, account, key, kind)?;
    } else {
        store_server_set(tx, account, key, kind, &server)?;
    }
    show(
        tx,
        account,
        key,
        kind,
        &StateEdit::shown(&server, &unsettled),
    )
}

/// Shows the message of `edit` again on its axis, one of its waiting ops having lost part of its
/// change. What the server holds is as it was, as when an op is withdrawn.
pub(crate) fn reshow(tx: &Transaction<'_>, account: &str, edit: &StateEdit) -> Result<()> {
    settled(tx, account, edit, PendingOpState::Cancelled)
}

/// The changes of [`shown_ops`].
fn shown_edits(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Vec<StateEdit>> {
    let ops = shown_ops(tx, account, key, kind)?;
    Ok(ops.into_iter().map(|op| op.edit).collect())
}

/// An op whose change is shown.
struct ShownOp {
    id: i64,
    edit: StateEdit,
    /// Whether it was let go, rather than still waiting or since accepted.
    let_go: bool,
}

/// The changes shown on top of `key`'s server set on `kind`, in the order they were queued: those
/// unsettled, and those let go. A change let go is followed by any accepted since: it was made
/// earlier, so it may not cover a later one.
fn shown_ops(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Vec<ShownOp>> {
    let mut stmt = tx
        .prepare(
            "SELECT state, detail, keyword_edit, id FROM pending_op
              WHERE account = ?1 AND keyword_edit IS NOT NULL
                AND (state IN ('Pending', 'InFlight', 'NeedsConfirmation')
                     OR (state = 'Cancelled' AND detail IS NOT NULL AND next_attempt_at IS NULL)
                     OR (state = 'Succeeded'
                         AND id > (SELECT min(id) FROM pending_op
                                    WHERE account = ?1 AND keyword_edit IS NOT NULL
                                      AND state = 'Cancelled' AND detail IS NOT NULL
                                      AND next_attempt_at IS NULL)))
              ORDER BY id",
        )
        .map_err(convert::backend)?;
    let rows = stmt
        .query_map([account], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(convert::backend)?;
    let (mut ops, mut after_let_go) = (Vec::new(), false);
    for row in rows {
        let (state, detail, edit, id) = row.map_err(convert::backend)?;
        let edit: StateEdit = serde_json::from_str(&edit).map_err(convert::backend)?;
        if edit.key.as_str() != key || edit.kind != kind {
            continue;
        }
        let state = convert::parse_state(&state)?;
        let let_go = was_let_go(state, detail.as_deref());
        after_let_go |= let_go;
        if state != PendingOpState::Succeeded || after_let_go {
            ops.push(ShownOp { id, edit, let_go });
        }
    }
    Ok(ops)
}

/// The changes of `scope_key`'s account that were let go before a pass that began at
/// `observed_from`, each with its op.
fn let_go_before(
    tx: &Transaction<'_>,
    scope_key: &str,
    observed_from: Option<UtcDateTime>,
) -> Result<Vec<(i64, StateEdit)>> {
    let mut stmt = tx
        .prepare(
            "SELECT id, keyword_edit FROM pending_op
              WHERE account = (SELECT account FROM sync_scope WHERE scope_key = ?1)
                AND keyword_edit IS NOT NULL AND state = 'Cancelled' AND detail IS NOT NULL
                AND next_attempt_at IS NULL
                AND (?2 IS NULL OR settled_at <= ?2)
              ORDER BY id",
        )
        .map_err(convert::backend)?;
    let rows = stmt
        .query_map(
            (scope_key, observed_from.map(convert::instant_to_text)),
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(convert::backend)?;
    let mut edits = Vec::new();
    for row in rows {
        let (op, edit) = row.map_err(convert::backend)?;
        edits.push((op, serde_json::from_str(&edit).map_err(convert::backend)?));
    }
    Ok(edits)
}

/// Stops showing the change of `op`, which was let go and which the server has since spoken on.
///
/// The op keeps its change, which still says what it replaced of an older op. The mark is
/// `next_attempt_at`, which means nothing else on an op that is settled.
fn forget(tx: &Transaction<'_>, op: i64) -> Result<()> {
    sql::execute(
        tx,
        "UPDATE pending_op SET next_attempt_at = settled_at WHERE id = ?1",
        [op],
    )?;
    Ok(())
}

/// Whether the change of `op`, which was let go, is no longer shown ([`forget`]).
fn is_forgotten(tx: &Transaction<'_>, op: i64) -> Result<bool> {
    let shown = sql::query_opt(
        tx,
        "SELECT 1 FROM pending_op WHERE id = ?1 AND next_attempt_at IS NULL",
        [op],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(shown.is_none())
}

/// The changes to `key`'s `kind` the server accepted after `since`, in the order they were queued.
fn accepted_since(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
    since: UtcDateTime,
) -> Result<Vec<StateEdit>> {
    Ok(accepted_after(tx, Some(account), since)?
        .into_iter()
        .filter(|edit| edit.key.as_str() == key && edit.kind == kind)
        .collect())
}

/// The changes accepted after `since`, `account`'s alone when given, in the order queued. Stored
/// instants sort as text in time order ([`convert::instant_to_text`]), so SQL compares them.
fn accepted_after(
    tx: &Transaction<'_>,
    account: Option<&str>,
    since: UtcDateTime,
) -> Result<Vec<StateEdit>> {
    let mut stmt = tx
        .prepare(
            "SELECT keyword_edit FROM pending_op
              WHERE (?1 IS NULL OR account = ?1) AND keyword_edit IS NOT NULL
                AND state = 'Succeeded' AND settled_at > ?2
              ORDER BY id",
        )
        .map_err(convert::backend)?;
    let rows = stmt
        .query_map((account, convert::instant_to_text(since)), |row| {
            row.get::<_, String>(0)
        })
        .map_err(convert::backend)?;
    let mut edits = Vec::new();
    for row in rows {
        edits
            .push(serde_json::from_str(&row.map_err(convert::backend)?).map_err(convert::backend)?);
    }
    Ok(edits)
}

/// Whether any op could change what a just-synced message shows: one carrying a change that is
/// unsettled or let go, or accepted after `since`. Spares a pass with nothing queued a lookup per
/// message.
fn any_to_show(tx: &Transaction<'_>, since: Option<UtcDateTime>) -> Result<bool> {
    let unsettled: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM pending_op
              WHERE keyword_edit IS NOT NULL
                AND (state IN ('Pending', 'InFlight', 'NeedsConfirmation')
                     OR (state = 'Cancelled' AND detail IS NOT NULL AND next_attempt_at IS NULL))
              LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(convert::backend)?;
    if unsettled.is_some() {
        return Ok(true);
    }
    let Some(since) = since else {
        return Ok(false);
    };
    Ok(!accepted_after(tx, None, since)?.is_empty())
}
