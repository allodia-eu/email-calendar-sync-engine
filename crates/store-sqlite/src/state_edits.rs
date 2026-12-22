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
//! or, finishing, has nothing to report for it: the message then shows the server set, and the op
//! forgets its change (`pending_op.keyword_edit`).
//!
//! Each axis ([`MembershipKind`]: keywords, the mailboxes a message is filed in, categories) has a
//! server set of its own, and a change to one never rewrites another.
//!
//! A message the store does not hold is left alone at every step: the pass that admits it brings
//! its state, and that already includes whatever the server accepted.

use std::collections::BTreeSet;

use engine_core::{
    mail::{Keyword, MailFlags},
    search_index::MembershipKind,
    time::UtcDateTime,
    write::StateEdit,
};
use engine_store::{PendingOpState, Result, was_let_go};
use rusqlite::{OptionalExtension, Transaction};

use crate::{convert, derived_ops::replace_kind, sql};

/// Shows `edit`, just queued by one of `account`'s ops.
pub(crate) fn queued(tx: &Transaction<'_>, account: &str, edit: &StateEdit) -> Result<()> {
    let key = edit.key.as_str();
    let kind = edit.kind;
    let Some(held) = held_values(tx, account, key, kind)? else {
        return Ok(());
    };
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

/// Re-applies the queued changes to the messages a sync just wrote in `scope_key`, on the axes it
/// wrote for each ([`DerivedWrite::state_written`](engine_store::DerivedWrite::state_written)): an
/// axis the sync did not speak for still shows the queued change, and its server set stays.
///
/// `observed_from` is when the pass began reading the server; a change accepted after it may be
/// missing from what the pass read. `None` reads as "now", so no accepted change is re-applied.
/// `finished` is whether this commit ends the pass, so a message it did not write has not changed.
pub(crate) fn synced(
    tx: &Transaction<'_>,
    scope_key: &str,
    written: &[(&engine_core::ids::ProviderKey, Vec<MembershipKind>)],
    observed_from: Option<UtcDateTime>,
    finished: bool,
) -> Result<()> {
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
    if finished {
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
    let forgotten = sql::query_opt(
        tx,
        "SELECT 1 FROM pending_op WHERE id = ?1 AND keyword_edit IS NOT NULL",
        [op],
        |row| row.get::<_, i64>(0),
    )?
    .is_none();
    if forgotten {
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

/// The changes shown on top of `key`'s server set on `kind`, in the order they were queued: those
/// unsettled, and those let go. A change let go is followed by any accepted since: it was made
/// earlier, so it may not cover a later one.
fn shown_edits(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Vec<StateEdit>> {
    let mut stmt = tx
        .prepare(
            "SELECT state, detail, keyword_edit FROM pending_op
              WHERE account = ?1 AND keyword_edit IS NOT NULL
                AND (state IN ('Pending', 'InFlight', 'NeedsConfirmation')
                     OR (state = 'Cancelled' AND detail IS NOT NULL)
                     OR (state = 'Succeeded'
                         AND id > (SELECT min(id) FROM pending_op
                                    WHERE account = ?1 AND keyword_edit IS NOT NULL
                                      AND state = 'Cancelled' AND detail IS NOT NULL)))
              ORDER BY id",
        )
        .map_err(convert::backend)?;
    let rows = stmt
        .query_map([account], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(convert::backend)?;
    let (mut edits, mut after_let_go) = (Vec::new(), false);
    for row in rows {
        let (state, detail, edit) = row.map_err(convert::backend)?;
        let edit: StateEdit = serde_json::from_str(&edit).map_err(convert::backend)?;
        if edit.key.as_str() != key || edit.kind != kind {
            continue;
        }
        let state = convert::parse_state(&state)?;
        after_let_go |= was_let_go(state, detail.as_deref());
        if state != PendingOpState::Succeeded || after_let_go {
            edits.push(edit);
        }
    }
    Ok(edits)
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
fn forget(tx: &Transaction<'_>, op: i64) -> Result<()> {
    sql::execute(
        tx,
        "UPDATE pending_op SET keyword_edit = NULL WHERE id = ?1",
        [op],
    )?;
    Ok(())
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
                     OR (state = 'Cancelled' AND detail IS NOT NULL))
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

fn server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Option<BTreeSet<String>>> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT vals FROM server_state
              WHERE account = ?1 AND provider_key = ?2 AND kind = ?3",
            (account, key, convert::membership_kind_text(kind)),
            |row| row.get(0),
        )
        .optional()
        .map_err(convert::backend)?;
    stored
        .map(|json| serde_json::from_str(&json).map_err(convert::backend))
        .transpose()
}

fn drop_server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<()> {
    sql::execute(
        tx,
        "DELETE FROM server_state WHERE account = ?1 AND provider_key = ?2 AND kind = ?3",
        (account, key, convert::membership_kind_text(kind)),
    )?;
    Ok(())
}

fn store_server_set(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
    values: &BTreeSet<String>,
) -> Result<()> {
    let json = serde_json::to_string(values).map_err(convert::backend)?;
    sql::execute(
        tx,
        "INSERT INTO server_state (account, provider_key, kind, vals) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account, provider_key, kind) DO UPDATE SET vals = excluded.vals",
        (account, key, convert::membership_kind_text(kind), json),
    )?;
    Ok(())
}

/// What one of `account`'s rows for `key` holds on `kind`, or `None` when the store holds none.
fn held_values(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<Option<BTreeSet<String>>> {
    let scope: Option<String> = tx
        .query_row(
            "SELECT scope_key FROM message WHERE account = ?1 AND provider_key = ?2 LIMIT 1",
            (account, key),
            |row| row.get(0),
        )
        .optional()
        .map_err(convert::backend)?;
    scope
        .map(|scope| row_values(tx, &scope, key, kind))
        .transpose()
}

fn scope_row_account(tx: &Transaction<'_>, scope_key: &str, key: &str) -> Result<Option<String>> {
    tx.query_row(
        "SELECT account FROM message WHERE scope_key = ?1 AND provider_key = ?2",
        (scope_key, key),
        |row| row.get(0),
    )
    .optional()
    .map_err(convert::backend)
}

fn row_values(
    tx: &Transaction<'_>,
    scope_key: &str,
    key: &str,
    kind: MembershipKind,
) -> Result<BTreeSet<String>> {
    let mut stmt = tx
        .prepare(
            "SELECT value FROM membership
              WHERE scope_key = ?1 AND provider_key = ?2 AND kind = ?3",
        )
        .map_err(convert::backend)?;
    let values = stmt
        .query_map(
            (scope_key, key, convert::membership_kind_text(kind)),
            |row| row.get::<_, String>(0),
        )
        .map_err(convert::backend)?;
    values
        .collect::<rusqlite::Result<_>>()
        .map_err(convert::backend)
}

/// Writes `values` as what every one of `account`'s rows for `key` shows on `kind`: its
/// memberships of that kind, and for the keyword axis the `flags` bitfield beside them, the two
/// places a message's keywords live. A message is always filed somewhere, so a change that would
/// leave it in no mailbox is not shown: where it lands (a Gmail message with no label left is in
/// the archive) is the next sync's to say.
fn show(
    tx: &Transaction<'_>,
    account: &str,
    key: &str,
    kind: MembershipKind,
    values: &BTreeSet<String>,
) -> Result<()> {
    if kind == MembershipKind::Mailbox && values.is_empty() {
        return Ok(());
    }
    let flags = (kind == MembershipKind::Keyword).then(|| {
        let keywords: BTreeSet<Keyword> = values
            .iter()
            .filter_map(|value| Keyword::new(value.as_str()).ok())
            .collect();
        i64::from(MailFlags::from_keywords(&keywords).bits())
    });
    let values: Vec<String> = values.iter().cloned().collect();
    let scopes: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT scope_key FROM message WHERE account = ?1 AND provider_key = ?2")
            .map_err(convert::backend)?;
        let rows = stmt
            .query_map((account, key), |row| row.get::<_, String>(0))
            .map_err(convert::backend)?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(convert::backend)?
    };
    for scope in scopes {
        if let Some(flags) = flags {
            sql::execute(
                tx,
                "UPDATE message SET flags = ?3 WHERE scope_key = ?1 AND provider_key = ?2",
                (scope.as_str(), key, flags),
            )?;
        }
        replace_kind(tx, &scope, key, kind, &values)?;
    }
    Ok(())
}
