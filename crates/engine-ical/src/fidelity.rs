//! Comparing an event with what a written-out copy of it reads back as, field by field, for the
//! tests that prove [`serialize_event`](crate::serialize_event) and an import keep it.
//!
//! Only fields both sides carry are compared, and two spellings of one fact count as equal:
//!
//! - An `ORGANIZER` has no `PARTSTAT` or `RSVP` (RFC 5545 §3.8.4.3), so an organizer who does not
//!   also attend is compared by address, name and roles alone.
//! - Several locations are one `LOCATION`, so locations are compared by their joined names.
//! - A timestamp is whole seconds, and a line break `LF`, as iCalendar writes them.
//! - Participants and reminders are compared in order: a list that comes back reordered differs.
//! - An override is compared as the occurrence it makes, not as the patch that says so: an override
//!   `VEVENT` restates what its occurrence shares with the series.
//!
//! The answer names fields, never their values, so a live test over real data prints no
//! content.

use engine_core::{
    calendar::{Event, Participant, ParticipantRole, RecurrenceOverride},
    time::UtcDateTime,
};

use crate::format::format_utc;

/// The fields of `expected` that `actual` does not hold the same, as paths (`title`,
/// `participants/2/participationStatus`, the participant counted in list order,
/// `recurrenceOverrides/2026-01-05T09:00:00/start`).
#[must_use]
pub fn differences(expected: &Event, actual: &Event) -> Vec<String> {
    let mut out = Vec::new();
    compare(expected, actual, "", &mut out);
    out
}

fn compare(expected: &Event, actual: &Event, prefix: &str, out: &mut Vec<String>) {
    let mut check = |name: &str, same: bool| {
        if !same {
            out.push(format!("{prefix}{name}"));
        }
    };
    check("uid", expected.uid == actual.uid);
    check("title", expected.title == actual.title);
    check(
        "description",
        expected.description.as_deref().map(lines) == actual.description.as_deref().map(lines),
    );
    check("start", expected.start == actual.start);
    check("duration", expected.duration == actual.duration);
    check("status", expected.status == actual.status);
    check(
        "freeBusyStatus",
        expected.free_busy_status == actual.free_busy_status,
    );
    check("privacy", expected.privacy == actual.privacy);
    check("priority", expected.priority == actual.priority);
    check("sequence", expected.sequence == actual.sequence);
    check("categories", expected.categories == actual.categories);
    check("color", expected.color == actual.color);
    check(
        "created",
        expected.created.map(seconds) == actual.created.map(seconds),
    );
    check(
        "updated",
        expected.updated.map(seconds) == actual.updated.map(seconds),
    );
    check(
        "recurrenceId",
        expected.recurrence_id == actual.recurrence_id,
    );
    check(
        "locations",
        location_names(expected) == location_names(actual),
    );
    check("alerts", expected.alerts == actual.alerts);
    check("conferences", joins(expected) == joins(actual));
    participants(expected, actual, prefix, out);
    recurrence(expected, actual, prefix, out);
}

/// Text with its line breaks as iCalendar writes them: TEXT has one newline (`\n`, RFC 5545
/// §3.3.11), so a `CRLF` reads back as `LF`.
fn lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// An instant to the whole second, as an iCalendar `DATE-TIME` states it.
fn seconds(at: UtcDateTime) -> String {
    format_utc(at)
}

fn location_names(event: &Event) -> String {
    let names: Vec<&str> = event
        .locations
        .iter()
        .filter_map(|location| location.name.as_deref())
        .collect();
    names.join("; ")
}

/// Each conference as its service and the ways in to it.
fn joins(event: &Event) -> Vec<(Option<String>, Vec<String>)> {
    let mut joins: Vec<_> = event
        .conferences
        .iter()
        .map(|conference| {
            let mut ways: Vec<String> = conference
                .entry_points
                .iter()
                .map(|point| point.uri.as_str().to_owned())
                .collect();
            ways.sort();
            (
                conference.service.as_ref().map(|s| s.as_str().to_owned()),
                ways,
            )
        })
        .collect();
    joins.sort();
    joins
}

fn participants(expected: &Event, actual: &Event, prefix: &str, out: &mut Vec<String>) {
    let key = |p: &Participant| p.email.as_deref().unwrap_or_default().to_ascii_lowercase();
    let want: Vec<&Participant> = expected.participants.iter().collect();
    let have: Vec<&Participant> = actual.participants.iter().collect();
    if want.iter().map(|p| key(p)).ne(have.iter().map(|p| key(p))) {
        out.push(format!("{prefix}participants"));
        return;
    }
    for (index, (want, have)) in want.into_iter().zip(have).enumerate() {
        let path = format!("{prefix}participants/{index}/");
        let mut check = |name: &str, same: bool| {
            if !same {
                out.push(format!("{path}{name}"));
            }
        };
        check("name", want.name == have.name);
        check("roles", want.roles == have.roles);
        check("kind", want.kind == have.kind);
        let organizes_only = want
            .roles
            .iter()
            .all(|role| *role == ParticipantRole::Owner)
            && !want.roles.is_empty();
        if !organizes_only {
            check(
                "participationStatus",
                want.participation_status == have.participation_status,
            );
            check("expectReply", want.expect_reply == have.expect_reply);
        }
    }
}

fn recurrence(expected: &Event, actual: &Event, prefix: &str, out: &mut Vec<String>) {
    let (want, have) = match (&expected.recurrence, &actual.recurrence) {
        (None, None) => return,
        (Some(want), Some(have)) => (want, have),
        _ => {
            out.push(format!("{prefix}recurrence"));
            return;
        }
    };
    if want.rules != have.rules {
        out.push(format!("{prefix}recurrenceRules"));
    }
    if !want.overrides.keys().eq(have.overrides.keys()) {
        out.push(format!("{prefix}recurrenceOverrides"));
        return;
    }
    for (rid, what) in &want.overrides {
        let path = format!("{prefix}recurrenceOverrides/{rid}/");
        match (what, &have.overrides[rid]) {
            (RecurrenceOverride::Excluded, RecurrenceOverride::Excluded) => {}
            (RecurrenceOverride::Patch(_), RecurrenceOverride::Patch(_)) => {
                match (expected.overridden(rid), actual.overridden(rid)) {
                    (Some(want), Some(have)) => compare(&want.event, &have.event, &path, out),
                    _ => out.push(path),
                }
            }
            _ => out.push(path),
        }
    }
}
