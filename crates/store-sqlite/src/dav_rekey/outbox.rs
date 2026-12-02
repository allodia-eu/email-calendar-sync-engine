//! The queued writes of a DAV account: what each names, and the resource it serializes on.
//!
//! `idempotency_key` and `depends_on` stay as they are: the first is a token the caller minted
//! (a host must not derive one from an href), the second names other ops by id.

use engine_core::{
    contact::{ContactDraft, ContactPatch},
    ids::ContactId,
    write::PendingOpKind,
};
use engine_provider::{EventDeletion, EventDraft, EventEdit, EventRsvp, EventWrite};
use engine_store::Result;
use rusqlite::Transaction;

use super::{plan::Plan, respell, respelled};
use crate::{convert, sql};

/// The payload of `kind` with its ids respelled, `None` where it holds none or is not a DAV
/// write. Every kind is named, so a new one fails to compile until it is classified.
fn payload(kind: PendingOpKind, text: &str) -> Option<String> {
    match kind {
        PendingOpKind::CalendarCreate => respelled::<EventDraft>(text),
        PendingOpKind::CalendarPatch => respelled::<EventEdit>(text),
        PendingOpKind::CalendarDocument => respelled::<EventWrite>(text),
        PendingOpKind::CalendarRsvp => respelled::<EventRsvp>(text),
        PendingOpKind::CalendarDelete => respelled::<EventDeletion>(text),
        PendingOpKind::ContactCreate => respelled::<ContactDraft>(text),
        PendingOpKind::ContactPatch => respelled::<ContactPatch>(text),
        PendingOpKind::ContactDelete => respelled::<ContactId>(text),
        PendingOpKind::MailSubmit
        | PendingOpKind::MailEdit
        | PendingOpKind::MailReport
        | PendingOpKind::MailDraftPut
        | PendingOpKind::MailDraftDelete
        | PendingOpKind::MailboxEdit => None,
    }
}

/// The prefix of `kind`'s resource key where an id follows it. `event:<uid>` names a `UID`, and
/// the mail kinds name no href.
fn resource_prefix(kind: PendingOpKind) -> Option<&'static str> {
    match kind {
        PendingOpKind::ContactPatch | PendingOpKind::ContactDelete => Some("contact:"),
        PendingOpKind::ContactCreate => Some("contact-create:"),
        PendingOpKind::CalendarCreate
        | PendingOpKind::CalendarPatch
        | PendingOpKind::CalendarDocument
        | PendingOpKind::CalendarRsvp
        | PendingOpKind::CalendarDelete
        | PendingOpKind::MailSubmit
        | PendingOpKind::MailEdit
        | PendingOpKind::MailReport
        | PendingOpKind::MailDraftPut
        | PendingOpKind::MailDraftDelete
        | PendingOpKind::MailboxEdit => None,
    }
}

pub(super) fn rekey(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    for account in &plan.accounts {
        let ops: Vec<(i64, Option<String>, String)> = sql::query_all(
            tx,
            "SELECT id, kind, resource_key FROM pending_op WHERE account = ?1",
            [account],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        for (id, kind, resource) in ops {
            // A row with no kind was never attempted and cannot be: it is left alone, as is a
            // kind this build does not know.
            let Ok(Some(kind)) = convert::parse_kind(kind.as_deref()) else {
                continue;
            };
            if let Some(prefix) = resource_prefix(kind)
                && let Some(held) = resource.strip_prefix(prefix)
            {
                let rekeyed = format!("{prefix}{}", respell(held));
                if rekeyed != resource {
                    sql::execute(
                        tx,
                        "UPDATE pending_op SET resource_key = ?2 WHERE id = ?1",
                        (id, rekeyed),
                    )?;
                }
            }
            let text = sql::query_opt(
                tx,
                "SELECT payload FROM pending_op_payload WHERE op_id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )?;
            if let Some(rekeyed) = text.and_then(|text| payload(kind, &text)) {
                sql::execute(
                    tx,
                    "UPDATE pending_op_payload SET payload = ?2 WHERE op_id = ?1",
                    (id, rekeyed),
                )?;
            }
        }
    }
    Ok(())
}
