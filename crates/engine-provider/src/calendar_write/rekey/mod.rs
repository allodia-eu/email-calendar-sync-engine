//! [`RekeyIds`] for the calendar write requests the outbox persists, so a host that re-keys the
//! DAV ids it stores can reach the one inside a queued write.

use engine_core::dav_href::RekeyIds;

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

#[cfg(test)]
mod tests;
