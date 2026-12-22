//! Calendar writes: `create_event` (`events.insert`), `patch_event` (`events.patch`),
//! `delete_event` (`events.delete`), all guarded by the `If-Match` ETag — so Google
//! advertises [`WriteGuard::Enforced`](engine_provider::WriteGuard::Enforced), unlike
//! JMAP.
//!
//! Like JMAP/Graph (and unlike CalDAV), **the server does the surgery**: `events.patch`
//! merges a partial event, so [`patch_event`] translates the neutral [`EventEdit`]
//! *intent* into a partial event JSON and never re-serializes the lossy projection
//! (`calendar-semantics.md`). A create is the one write built from scratch.

use engine_core::{
    calendar::{Event, RecurrenceBound, UntilForm, format_rrule},
    time::CalendarDateTime,
    version::{ETag, RevisionTokens},
};
use engine_provider::{
    DraftRecurrence, EventDeletion, EventDraft, EventEdit, EventPatch, EventRsvp,
    EventWriteReceipt, Occurrence, PatchTarget, ProviderError, ProviderResult, RecurrenceEdit,
    RsvpResponse, TextEdit,
};
use serde_json::{Map, Value, json};

use crate::{
    cal_conference_write, cal_id,
    cal_invite::{draft_attendees, merge_attendees},
    error::GoogleError,
    json::opt_str,
    transport::{GoogleClient, encode_query_value},
    write_outcome::unread_answer,
};

/// The Google Calendar v3 events collection for a calendar.
/// The id is encoded as a path segment, since a subscribed calendar's carries a `#`.
fn events_path(calendar: &str) -> String {
    format!(
        "/calendar/v3/calendars/{}/events",
        encode_query_value(calendar)
    )
}

/// Creates `draft` in `calendar` (the bound calendar id) via `POST …/events`.
///
/// Google assigns the event id and (on insert) the `iCalUID`, echoed in the created
/// event; the receipt carries them (falling back to the draft's uid).
pub(crate) async fn create_event(
    client: &GoogleClient,
    calendar: &str,
    draft: &EventDraft,
) -> ProviderResult<EventWriteReceipt> {
    let body = build_create(draft)?;
    let version = cal_conference_write::version_query(draft.conference.is_some());
    let created = client
        .post(
            &client.url(&format!(
                "{}?sendUpdates=all{version}",
                events_path(calendar)
            )),
            "application/json",
            serde_json::to_vec(&body).map_err(GoogleError::from)?,
        )
        .await
        .map_err(GoogleError::into_write_error)?
        .ok_or_else(|| unread_answer("create event returned no body"))?;
    receipt(&created, calendar, draft.uid.clone())
}

/// Applies `edit` to `base` via `PATCH …/events/{id}`, guarded by the ETag `base` was read at.
///
/// An [`Instance`](PatchTarget::Instance) target patches the occurrence at the id Google
/// derives for it ([`occurrence_id`]) — the same id a per-occurrence delete addresses, and the
/// reason the ETag cannot travel with it: that occurrence is a resource of its own with a
/// revision this base does not carry, so an instance edit is **unguarded**.
///
/// The `base` still decides the event's time *form*, which a move must not change, whichever
/// occurrence it lands on.
pub(crate) async fn patch_event(
    client: &GoogleClient,
    base: &Event,
    edit: &EventEdit,
) -> ProviderResult<EventWriteReceipt> {
    if let PatchTarget::Instance(_) = &edit.target
        && edit.patch.recurrence_edit().is_some()
    {
        return Err(ProviderError::invalid_state(
            "a recurrence edit targets the series, never one occurrence; an occurrence has no \
             rule of its own",
        ));
    }
    edit.refuse_conference_on_occurrence()?;
    // An empty patch changes nothing; skip the round trip and report the current revision.
    if edit.patch.is_empty() {
        return Ok(EventWriteReceipt::new(
            base.id.clone(),
            base.uid.clone(),
            base.revisions.clone(),
        ));
    }
    let (calendar, master) = cal_id::split(&base.id)?;
    let (id, guard) = match &edit.target {
        PatchTarget::Series => (master.to_owned(), if_match(base)),
        PatchTarget::Instance(occurrence) => (occurrence_id(master, occurrence)?, None),
    };
    let body = build_patch(base, &edit.patch)?;
    let version = cal_conference_write::version_query(edit.patch.conference_edit().is_some());
    let answer = client
        .patch(
            &client.url(&format!(
                "{}/{id}?sendUpdates=all{version}",
                events_path(calendar)
            )),
            "application/json",
            guard,
            serde_json::to_vec(&body).map_err(GoogleError::from)?,
        )
        .await;
    // An instance patch answers with the *occurrence*, whose id is not the series'. The
    // receipt names what the caller asked about — the event they hold — so the echo is read
    // only for a series edit, where it carries the new revision.
    let updated = match &edit.target {
        PatchTarget::Series => answer.map_err(GoogleError::into_write_error)?,
        PatchTarget::Instance(_) => GoogleError::optional_answer(answer).map(|_| None)?,
    };
    match updated {
        Some(event) => receipt(&event, calendar, base.uid.clone()),
        None => Ok(EventWriteReceipt::new(
            base.id.clone(),
            base.uid.clone(),
            RevisionTokens::none(),
        )),
    }
}

/// Answers an invitation via `events.patch` on the answering attendee's `responseStatus`,
/// with `sendUpdates` deciding whether the organizer hears about it.
///
/// Google has no RSVP endpoint — answering *is* a patch of the attendee array — but it is
/// still a distinct request, because `sendUpdates` is what turns a stored status into an
/// email to the organizer. Omitting it (the API default is `none` for `patch`) would change
/// the status and tell nobody, which is the exact failure the neutral verb exists to prevent.
///
/// **Only the answering attendee is sent.** Google applies just the caller's own
/// `responseStatus` and `comment` when the caller is not the organizer, and ignores every
/// other attendee change — so a one-element array cannot truncate the invitee list. Both
/// halves of that are live-proven (`tests/live_calendar_rsvp.rs`), including the one place it
/// is imprecise: the leniency is keyed on the **caller's role**, so an *organizer answering
/// their own invitation* really does replace the array, and the other guests are dropped.
/// That is a known gap — a host should answer as an attendee — rather than something worked
/// around by rebuilding the array from the lossy projection, which would drop the
/// per-attendee fields the engine does not model (`additionalGuests`) for *everybody*
/// rather than nobody.
///
/// The write keeps the enforced `If-Match` guard the rest of this adapter promises — unlike
/// Graph, whose RSVP action endpoint takes no precondition. The precondition is
/// [`rsvp.guard`](EventRsvp::guard), the revision the *caller* read, not whatever `base`
/// carries at drain time: the outbox recorded the intent when the user answered, and a
/// `guard` of `None` has to mean "answer unconditionally" for the field to mean anything.
pub(crate) async fn rsvp_event(
    client: &GoogleClient,
    base: &Event,
    rsvp: &EventRsvp,
) -> ProviderResult<EventWriteReceipt> {
    // `sendUpdates` is a *query* parameter, not a body field (Calendar API v3). `all` also
    // reaches guests outside the domain, which is what an external organizer is.
    let notify = if rsvp.notify_organizer { "all" } else { "none" };
    let (calendar, event) = cal_id::split(&base.id)?;
    let updated = client
        .patch(
            &client.url(&format!(
                "{}/{event}?sendUpdates={notify}",
                events_path(calendar),
            )),
            "application/json",
            rsvp.guard
                .as_ref()
                .and_then(|tokens| tokens.etag.as_ref())
                .map(ETag::as_str),
            serde_json::to_vec(&build_rsvp(rsvp)).map_err(GoogleError::from)?,
        )
        .await;
    match GoogleError::optional_answer(updated)? {
        Some(event) => receipt(&event, calendar, base.uid.clone()),
        None => Ok(EventWriteReceipt::new(
            base.id.clone(),
            base.uid.clone(),
            RevisionTokens::none(),
        )),
    }
}

/// The Google `responseStatus` for an answer (Calendar API v3 `Event.attendees[]`).
const fn google_response_status(response: RsvpResponse) -> &'static str {
    match response {
        RsvpResponse::Accepted => "accepted",
        RsvpResponse::Tentative => "tentative",
        RsvpResponse::Declined => "declined",
    }
}

/// Builds the RSVP patch body: a one-element `attendees` array naming the **matched**
/// address, its new `responseStatus`, and the note if there is one.
///
/// The address is the one that travelled with the intent, never the account's primary
/// identity — an alias invitation must answer as the alias or Google matches no attendee
/// and the answer goes nowhere.
fn build_rsvp(rsvp: &EventRsvp) -> Value {
    let mut attendee = Map::new();
    attendee.insert("email".to_owned(), json!(rsvp.attendee));
    attendee.insert(
        "responseStatus".to_owned(),
        json!(google_response_status(rsvp.response)),
    );
    if let Some(comment) = &rsvp.comment {
        attendee.insert("comment".to_owned(), json!(comment));
    }
    json!({ "attendees": [Value::Object(attendee)] })
}

/// Deletes `deletion.event` via `DELETE …/events/{id}`, guarded by the ETag it was read
/// at. An event that is **already gone** is success (the delete is idempotent), and
/// Google signals gone as a `404` naming `notFound` or a `410` naming `deleted` (a re-delete of an
/// already-deleted event), and no other answer counts ([`GoogleError::says_gone`]). A stale
/// `If-Match` on an event that still exists (modified out from under the caller) is a `412`
/// [`Conflict`](engine_core::error::FailureClass::Conflict), surfaced so the caller refetches and
/// not swallowed as idempotent.
///
/// One **occurrence** is deleted the same way, at a *derived* id ([`occurrence_id`]), so finding it
/// costs no round trip. The guard cannot travel with it: `deletion.guard` is the *series'* ETag,
/// and the occurrence is a separate resource with a revision of its own, so sending it would fail
/// the precondition on an occurrence nobody had touched. An occurrence delete is therefore
/// unconditional.
pub(crate) async fn delete_event(
    client: &GoogleClient,
    deletion: &EventDeletion,
) -> ProviderResult<()> {
    let (calendar, master) = cal_id::split(&deletion.event)?;
    let (id, guard) = match deletion.occurrence_target() {
        None => (
            master.to_owned(),
            deletion
                .guard
                .as_ref()
                .and_then(|r| r.etag.as_ref())
                .map(ETag::as_str),
        ),
        Some(occurrence) => (occurrence_id(master, occurrence)?, None),
    };
    match client
        .delete(
            &client.url(&format!("{}/{id}?sendUpdates=all", events_path(calendar))),
            guard,
        )
        .await
    {
        Ok(()) => Ok(()),
        Err(gone) if gone.says_gone() => Ok(()),
        Err(other) => Err(other.into_write_error()),
    }
}

/// Google's id for one occurrence of a series: the series id, an underscore, and the
/// occurrence's **original** start in a compact form — `YYYYMMDD` for an all-day series,
/// `YYYYMMDDTHHMMSSZ` in **UTC** for a timed one.
///
/// The UTC half is why [`Occurrence`] carries a resolved instant beside the wall clock: no
/// other transport needs one (iCalendar, JSCalendar and Graph all name an occurrence by its
/// local value), and resolving a wall clock through a zone needs tzdata no adapter carries —
/// the same reason a recurrence ending at a wall clock carries its own resolved bound.
/// Refusing here is the point: an id built from the wall clock as if it were UTC would name
/// a different occurrence, or none, and Google would answer `404` — which this verb reads as
/// "already gone", reporting a delete that never happened.
///
/// # Errors
///
/// Returns [`ProviderError`] when a timed occurrence carries no resolved instant.
fn occurrence_id(master: &str, occurrence: &Occurrence) -> ProviderResult<String> {
    if let CalendarDateTime::Date(date) = occurrence.start {
        return Ok(format!(
            "{master}_{:04}{:02}{:02}",
            date.year(),
            date.month(),
            date.day()
        ));
    }
    let at = occurrence.instant.ok_or_else(|| {
        ProviderError::invalid_state(
            "removing one occurrence of a timed series needs its original start resolved to an \
             instant: Google names an occurrence by that start in UTC, and resolving a wall \
             clock needs tzdata this adapter does not carry. Build the target with \
             Occurrence::at",
        )
    })?;
    Ok(format!(
        "{master}_{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        at.year(),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

/// Builds the `events.insert` body from a draft.
fn build_create(draft: &EventDraft) -> ProviderResult<Value> {
    let mut body = Map::new();
    body.insert("summary".to_owned(), json!(draft.summary));
    body.insert("start".to_owned(), google_datetime(&draft.start)?);
    body.insert("end".to_owned(), google_datetime(&draft.end)?);
    if let Some(description) = &draft.description {
        body.insert("description".to_owned(), json!(description));
    }
    if let Some(location) = &draft.location {
        body.insert("location".to_owned(), json!(location));
    }
    if let Some(recurrence) = &draft.recurrence {
        // Google's `recurrence` is an array of raw iCalendar lines, so the rule goes
        // through the shared `format_rrule` — the same bytes CalDAV writes.
        body.insert(
            "recurrence".to_owned(),
            json!([format!("RRULE:{}", rrule_value(recurrence, &draft.start)?)]),
        );
    }
    if let Some(attendees) = draft_attendees(draft)? {
        body.insert("attendees".to_owned(), attendees);
    }
    if let Some(conference) = cal_conference_write::for_create(draft)? {
        body.insert("conferenceData".to_owned(), conference);
    }
    Ok(Value::Object(body))
}

/// The `RRULE` value for a draft's recurrence, in the `UNTIL` form its own start requires.
///
/// Google stores iCalendar lines verbatim, so RFC 5545 §3.3.10 binds here exactly as it
/// does on CalDAV: a zoned start obliges `UNTIL` in UTC, and the instant that takes is the
/// caller's to resolve because no adapter carries tzdata (`DraftRecurrence`).
fn rrule_value(recurrence: &DraftRecurrence, start: &CalendarDateTime) -> ProviderResult<String> {
    let until = match (start, &recurrence.rule.bound) {
        // No UNTIL to render at all; the form is irrelevant.
        (_, RecurrenceBound::Unbounded | RecurrenceBound::Count(_))
        | (CalendarDateTime::Floating(_), RecurrenceBound::Until(_)) => UntilForm::Floating,
        (CalendarDateTime::Date(_), RecurrenceBound::Until(_)) => UntilForm::Date,
        (CalendarDateTime::Zoned { .. }, RecurrenceBound::Until(_)) => {
            UntilForm::Utc(recurrence.until.ok_or_else(|| {
                ProviderError::invalid_state(
                    "a recurrence ending at a wall clock on a zoned event needs that clock \
                     resolved to an instant: RFC 5545 requires UNTIL in UTC when the start \
                     carries a zone. Build the draft with DraftRecurrence::ending_at",
                )
            })?)
        }
    };
    format_rrule(&recurrence.rule, until).map_err(|e| ProviderError::invalid_state(e.to_string()))
}

/// Builds the `events.patch` partial body from the neutral patch intent, checking that a
/// moved `start`/`end` keeps the event's existing time **form** (never a silent
/// zoned→UTC or all-day→timed conversion — `calendar-semantics.md`).
fn build_patch(base: &Event, patch: &EventPatch) -> ProviderResult<Value> {
    let mut body = Map::new();
    if let Some(summary) = patch.summary_edit() {
        body.insert("summary".to_owned(), json!(summary));
    }
    if let Some(edit) = patch.description_edit() {
        body.insert("description".to_owned(), json!(text_value(edit)));
    }
    if let Some(edit) = patch.location_edit() {
        body.insert("location".to_owned(), json!(text_value(edit)));
    }
    if let Some(start) = patch.start_edit() {
        guard_form(&base.start, start)?;
        body.insert("start".to_owned(), google_datetime(start)?);
    }
    if let Some(end) = patch.end_edit() {
        guard_form(&base.start, end)?;
        body.insert("end".to_owned(), google_datetime(end)?);
    }
    if let Some(edit) = patch.recurrence_edit() {
        // An empty array clears the rule. Measured: Google also accepts `null` here and
        // clears it just the same — the array is chosen because it says "this event has
        // no recurrence rules" rather than relying on how a patch reads a null.
        let value = match edit {
            RecurrenceEdit::Set(recurrence) => {
                json!([format!("RRULE:{}", rrule_value(recurrence, &base.start)?)])
            }
            RecurrenceEdit::Clear => json!([]),
        };
        body.insert("recurrence".to_owned(), value);
    }
    if let Some(edit) = patch.invitee_edit() {
        body.insert("attendees".to_owned(), merge_attendees(base, edit)?);
    }
    cal_conference_write::apply_to_patch(base, patch, &mut body)?;
    Ok(Value::Object(body))
}

/// The string a text edit writes (`Clear` writes an empty string).
fn text_value(edit: &TextEdit) -> &str {
    match edit {
        TextEdit::Set(text) => text.as_str(),
        TextEdit::Clear => "",
    }
}

/// Rejects a new value whose time **form** differs from the event's current one (a
/// zoned→UTC or all-day→timed conversion is silent corruption — `calendar-semantics.md`).
fn guard_form(current: &CalendarDateTime, new: &CalendarDateTime) -> ProviderResult<()> {
    if current.has_same_form(new) {
        Ok(())
    } else {
        Err(ProviderError::invalid_state(format!(
            "a move must keep the event's form ({}), got {}",
            current.form_name(),
            new.form_name()
        )))
    }
}

/// A [`CalendarDateTime`] as a Google `start`/`end` object: a zoned value carries its
/// IANA zone in `timeZone` (Google accepts a zoneless `dateTime` alongside it); an all-day
/// date is `{ date }`. A floating value has no Google form (give it a zone or make it
/// all-day).
fn google_datetime(value: &CalendarDateTime) -> ProviderResult<Value> {
    match value {
        CalendarDateTime::Zoned { local, zone } => {
            Ok(json!({ "dateTime": fmt_local(local), "timeZone": zone.as_str() }))
        }
        CalendarDateTime::Date(date) => Ok(json!({ "date": date.to_string() })),
        CalendarDateTime::Floating(_) => Err(ProviderError::invalid_state(
            "Google events need a zone or all-day date; a floating time has no form",
        )),
    }
}

/// Formats a wall clock as `YYYY-MM-DDThh:mm:ss` (no zone/offset — the `timeZone` field
/// carries the zone).
fn fmt_local(local: &engine_core::time::LocalDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second()
    )
}

/// The `If-Match` ETag the write is guarded by (the one `base` was read at), if any.
fn if_match(base: &Event) -> Option<&str> {
    base.revisions.etag.as_ref().map(ETag::as_str)
}

/// Builds a receipt from a write response in `calendar`: the event id it resolved to, the
/// server's `iCalUID` (falling back to `fallback_uid`), and the new ETag.
fn receipt(
    event: &Value,
    calendar: &str,
    fallback_uid: engine_core::ids::Uid,
) -> ProviderResult<EventWriteReceipt> {
    let id = opt_str(event, "id").ok_or_else(|| unread_answer("write response had no event id"))?;
    let event_id = cal_id::event_id(calendar, id)
        .map_err(|e| unread_answer(&format!("bad created event id: {e}")))?;
    let uid = opt_str(event, "iCalUID")
        .and_then(|u| engine_core::ids::Uid::new(u).ok())
        .unwrap_or(fallback_uid);
    let revisions = RevisionTokens {
        etag: opt_str(event, "etag").map(ETag::new),
        ..RevisionTokens::none()
    };
    Ok(EventWriteReceipt::new(event_id, uid, revisions))
}

#[cfg(test)]
#[path = "cal_write_tests.rs"]
mod cal_write_tests;

#[cfg(test)]
#[path = "cal_invite_tests.rs"]
mod cal_invite_tests;

#[cfg(test)]
#[path = "cal_recurrence_tests.rs"]
mod cal_recurrence_tests;

#[cfg(test)]
#[path = "cal_conference_write_tests.rs"]
mod cal_conference_write_tests;
