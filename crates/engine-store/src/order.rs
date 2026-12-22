//! Which waiting op goes before a newer one on its resource.
//!
//! Ops on one resource run in the order they were queued, so an older one that waits (offline,
//! throttled, due at the next drain) holds a newer one back: run first, the newer one would be
//! undone by the older. Every backend asks [`will_run`] about the older ones, because an op that
//! nothing but someone's decision could make run would hold its resource for ever.

use engine_core::write::{PendingOpId, PendingOpKind};

use crate::{error::Result, outbox::PendingOpState};

/// What [`will_run`] asks about an op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    /// Which write it is, if the store recorded it.
    pub kind: Option<PendingOpKind>,
    /// Where it is in its lifecycle.
    pub state: PendingOpState,
    /// The ops that must succeed before it.
    pub depends_on: Vec<PendingOpId>,
}

/// Whether a drain sends an op of `kind`. A calendar or contact write needs more than its payload,
/// and an op whose kind was never recorded cannot be sent at all: each waits for the host.
#[must_use]
pub fn is_drained(kind: Option<PendingOpKind>) -> bool {
    use PendingOpKind::{
        CalendarCreate, CalendarDelete, CalendarDocument, CalendarPatch, CalendarRsvp,
        ContactCreate, ContactDelete, ContactPatch, MailDraftDelete, MailDraftPut, MailEdit,
        MailLabelEdit, MailReport, MailSubmit, MailboxEdit,
    };
    match kind {
        Some(
            MailSubmit | MailEdit | MailReport | MailDraftPut | MailDraftDelete | MailboxEdit
            | MailLabelEdit,
        ) => true,
        Some(
            CalendarCreate | CalendarPatch | CalendarDocument | CalendarRsvp | CalendarDelete
            | ContactCreate | ContactPatch | ContactDelete,
        )
        | None => false,
    }
}

/// Whether op `id`, which stands as `op`, waits and will be sent without anyone deciding about it.
///
/// Not one that is held, of a kind no drain sends ([`is_drained`]), or that depends on an op that
/// was refused, is held, is unknown to the account, or itself will not run. `find` looks an op of
/// the account up; an op depends on earlier ones only, so the search ends.
///
/// # Errors
///
/// Whatever `find` returns.
pub fn will_run(
    id: PendingOpId,
    op: &Standing,
    find: &mut dyn FnMut(PendingOpId) -> Result<Option<Standing>>,
) -> Result<bool> {
    if op.state != PendingOpState::Pending || !is_drained(op.kind) {
        return Ok(false);
    }
    for &on in &op.depends_on {
        if on >= id {
            return Ok(false);
        }
        let comes = match find(on)? {
            Some(dependency) => match dependency.state {
                PendingOpState::Succeeded | PendingOpState::InFlight => true,
                PendingOpState::Pending => will_run(on, &dependency, find)?,
                PendingOpState::Failed
                | PendingOpState::Cancelled
                | PendingOpState::NeedsConfirmation => false,
            },
            None => false,
        };
        if !comes {
            return Ok(false);
        }
    }
    Ok(true)
}
