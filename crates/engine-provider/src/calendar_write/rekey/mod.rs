//! [`RekeyIds`] for the calendar write requests the outbox persists, so a host that re-keys the
//! DAV ids it stores can reach the one inside a queued write.

use engine_core::{
    dav_href::{RekeyIds, respell_contact_payload, respell_json},
    write::PendingOpKind,
};

use super::{EventDeletion, EventDraft, EventEdit, EventRsvp, EventWrite};

impl RekeyIds for EventDraft {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            calendar,
            uid: _,
            summary: _,
            start: _,
            end: _,
            description: _,
            location: _,
            stamp: _,
            recurrence: _,
            meeting: _,
            conference: _,
        } = self;
        calendar.rekey_ids(rekey);
    }
}

impl RekeyIds for EventWrite {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            event,
            uid: _,
            ical: _,
            guard: _,
        } = self;
        event.rekey_ids(rekey);
    }
}

impl RekeyIds for EventEdit {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            event,
            uid: _,
            target: _,
            patch: _,
        } = self;
        event.rekey_ids(rekey);
    }
}

impl RekeyIds for EventRsvp {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            event,
            uid: _,
            attendee: _,
            response: _,
            comment: _,
            notify_organizer: _,
            guard: _,
        } = self;
        event.rekey_ids(rekey);
    }
}

impl RekeyIds for EventDeletion {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let Self {
            event,
            uid: _,
            guard: _,
            target: _,
        } = self;
        event.rekey_ids(rekey);
    }
}

/// The payload of a queued write of `kind`, as the outbox persisted it, with every DAV id
/// respelled; `None` where it holds none, names no DAV object (a mail write) or does not decode.
///
/// The one place that knows which request type each kind stores, so a host that re-keys its
/// outbox does not repeat the list. Every kind is named: a new one fails to compile here.
#[must_use]
pub fn respell_pending_payload(kind: PendingOpKind, text: &str) -> Option<String> {
    match kind {
        PendingOpKind::CalendarCreate => respell_json::<EventDraft>(text),
        PendingOpKind::CalendarPatch => respell_json::<EventEdit>(text),
        PendingOpKind::CalendarDocument => respell_json::<EventWrite>(text),
        PendingOpKind::CalendarRsvp => respell_json::<EventRsvp>(text),
        PendingOpKind::CalendarDelete => respell_json::<EventDeletion>(text),
        PendingOpKind::ContactCreate
        | PendingOpKind::ContactPatch
        | PendingOpKind::ContactDelete => respell_contact_payload(kind, text),
        PendingOpKind::MailSubmit
        | PendingOpKind::MailEdit
        | PendingOpKind::MailReport
        | PendingOpKind::MailDraftPut
        | PendingOpKind::MailDraftDelete
        | PendingOpKind::MailboxEdit
        | PendingOpKind::MailLabelEdit => None,
    }
}

#[cfg(test)]
mod tests;
