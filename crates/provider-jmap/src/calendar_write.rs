//! Calendar writes via `CalendarEvent/set` (RFC 8620 §5.3, JSCalendar RFC 8984): create,
//! patch, destroy. The fourth verb, the RSVP, is [`calendar_rsvp`](crate::calendar_rsvp) —
//! it alone has to resolve a participant id out of the preserved JSCalendar.
//!
//! This is how JMAP renders the neutral write verbs (`engine-provider`), and it is the
//! mirror image of CalDAV's. CalDAV's write verb is `PUT` — replace the whole resource — so
//! the *client* has to do the surgery (`provider_caldav`'s structural iCalendar patcher).
//! JMAP's `update` **is already a patch**: a PatchObject keyed by JSON pointer, which the
//! **server** merges into the stored object. We probed this against the harness rather than
//! assuming it: an `update` of `title` alone left `timeZone`, `duration`, `uid` and `start`
//! untouched. So this module never rewrites a document — it translates intent into pointers,
//! and there is no JSCalendar serializer to keep in step with the parser.
//!
//! The `raw_jscalendar` preserved on read ([`calendar`](crate::calendar)) is therefore not
//! the *target* of the surgery here, as `raw_ical` is on CalDAV, but it is still consulted:
//! a location edit needs the id of the location already on the event, and that id lives
//! only in the provider-native payload.
//!
//! # There is no lost-update guard on this transport
//!
//! [`WriteGuard::Absent`](engine_provider::WriteGuard::Absent), and deliberately so. Two
//! independent reasons, both established rather than assumed:
//!
//! 1. **A `CalendarEvent` carries no per-object revision.** No `ETag`, no `changeKey` —
//!    `RevisionTokens` is empty for every JMAP object by construction. There is simply nothing to
//!    guard *this event* with.
//! 2. **`ifInState` is the wrong instrument, not merely a broken one.** RFC 8620 §5.3 scopes it to
//!    the account's whole `CalendarEvent` **type state**, not to the object: on a spec-compliant
//!    server, guarding an edit of *my* event with it means the write is rejected because somebody
//!    added an *unrelated* meeting since my last sync. That is not lost-update protection, it is a
//!    spurious failure — and the value would have to be the sync cursor, which is a property of the
//!    sync, not of the event being written.
//!
//! Stalwart's own handling of it changed under us, and neither state changes the above.
//! v0.16.11 through v0.16.13 parsed `ifInState` and never compared it (a stale-state `/set`
//! was applied and returned a fresh `newState`, where RFC 8620 §5.3 requires a
//! `stateMismatch`); v0.16.14 fixed that, and the harness pins v1.2.1 — so a
//! stale-but-well-formed token is refused with `stateMismatch` and the write does not land on
//! the server our live tests meet. Which only sharpens reason 2: the probe's state had moved
//! because of an edit to a *different* property of a *different* event, exactly the spurious
//! rejection a per-event guard must not have.
//!
//! So sending `ifInState` would buy nothing on the server we run against and would cause
//! spurious rejections on one that behaved. We send none, and say so through the capability
//! — the one thing that must not happen is a write API that *looks* like it gives optimistic
//! concurrency everywhere when here it gives none (`jmap.md`).

use engine_core::{calendar::Event, ids::EventId, time::CalendarDateTime, version::RevisionTokens};
use engine_provider::{EventDeletion, EventDraft, EventEdit, EventWriteReceipt, InviteeRole};
use serde_json::{Map, Value, json};

use crate::{
    calendar_patch::{exclusion, patch_to_json},
    calendar_rule::render_rule,
    error::{JmapError, set_error_type, set_refusal},
    executor::{Executor, write},
    participant_identity::organiser_participant_id,
    request::{Request, capability},
    uid_lookup,
};

/// The creation id for the single object a create posts. RFC 8620 §5.3 scopes it to the
/// call, so a fixed one is unambiguous — the server echoes it back in `created`.
const CREATION_ID: &str = "new";

/// The JSCalendar id given to a location an event does not have yet. Only ever used when
/// the event's `locations` map is empty, so it cannot collide with one the server assigned.
pub(crate) const NEW_LOCATION_ID: &str = "1";

/// Whether a `CalendarEvent/set` asks the server to send the iTIP messages the change
/// implies (`sendSchedulingMessages`). Always `true` on these three verbs, and the constant
/// exists so that is one decision rather than three.
///
/// **The argument defaults to `false`**, so omitting it is not "leave it to the server" — it
/// is "tell nobody". Cancelling a meeting you organize would store the deletion and leave
/// every attendee holding a meeting that is not happening; moving one would leave them at
/// the old time. The neutral write verbs carry no notify control for a caller to state
/// instead, and the transports that do schedule, CalDAV's RFC 6638 auto-schedule and Graph,
/// do it unconditionally. So the
/// engine's answer to "does a calendar write reach its participants?" stays the same
/// whichever transport is under it.
///
/// The RSVP is the exception and takes the caller's choice
/// ([`calendar_rsvp`](crate::calendar_rsvp)), because there the neutral verb *does* carry
/// one.
const SCHEDULE: bool = true;

/// Creates an event: one `CalendarEvent/set` `create` of a JSCalendar object.
///
/// The **server** assigns the id, so the receipt is the only place the caller learns it. The
/// caller-minted `UID` travels with the object, which is what lets a retried create be
/// recognized as the same event.
///
/// # Errors
///
/// Returns [`JmapError`] on a transport/method failure, or [`JmapError::Set`] when the
/// server rejects the object with a `SetError`. An answer that does not say what became of
/// the object is [`JmapError::Unconfirmed`], never a false success.
pub(crate) async fn create_event(
    executor: &dyn Executor,
    calendar_account: &str,
    draft: &EventDraft,
) -> Result<EventWriteReceipt, JmapError> {
    if let Some(meeting) = &draft.meeting {
        let max_invitees = executor
            .session()
            .max_participants_per_event()
            .map(|participants| participants.saturating_sub(1));
        meeting
            .validate(max_invitees)
            .map_err(|error| JmapError::protocol(error.to_string()))?;
    }
    let organiser_id = if let Some(meeting) = &draft.meeting {
        Some(
            organiser_participant_id(
                executor,
                calendar_account,
                meeting.organiser().address().as_str(),
            )
            .await?,
        )
    } else {
        None
    };
    let object = draft_to_json(draft, organiser_id.as_deref())?;
    let args = json!({
        "accountId": calendar_account,
        "create": { CREATION_ID: object },
        "sendSchedulingMessages": SCHEDULE,
    });

    let mut req = Request::new([capability::CORE, capability::CALENDARS]);
    let call = req.invoke("CalendarEvent/set", args);
    let result = write(executor, &req, &call).await?;

    if let Some(refusal) = set_refusal(&result, "notCreated", CREATION_ID) {
        let filter = json!({
            "uid": draft.uid.as_str(),
            "inCalendar": draft.calendar.as_str(),
        });
        let refusal = uid_lookup::create_refusal(
            executor,
            &[capability::CORE, capability::CALENDARS],
            "CalendarEvent",
            calendar_account,
            filter,
            CREATION_ID,
            refusal,
        )
        .await;
        return Err(refusal.after_write());
    }
    // The server-assigned id is the whole point of the `created` map; a create the server
    // neither confirmed nor rejected may or may not exist, never a silent success.
    let id = result
        .get("created")
        .and_then(|c| c.get(CREATION_ID))
        .and_then(|o| o.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| JmapError::unanswered(CREATION_ID, "created", "notCreated"))?;
    let event = EventId::try_from(id)
        .map_err(|e| JmapError::protocol(format!("bad created event id: {e}")).after_write())?;

    // A JMAP object has no revision token, so the receipt carries none — the caller learns
    // nothing about "the version I just wrote" here, because there is no such thing.
    Ok(EventWriteReceipt::new(
        event,
        draft.uid.clone(),
        RevisionTokens::none(),
    ))
}

/// Applies an edit: one `CalendarEvent/set` `update` whose PatchObject the server merges.
///
/// `base` is the event as the caller read it. Unlike CalDAV, it is **not** the document the
/// surgery runs over — the server holds that — but it still decides two things: the event's
/// time *form*, which a move must not change, and the id of an existing location an edit
/// would rename.
///
/// # Errors
///
/// Returns [`JmapError::Protocol`] if the patch would change the event's time form (a zoned
/// event silently resolved to a UTC instant, an all-day event to a timed one) or if a new
/// end precedes the start. Returns [`JmapError::Set`] when the server rejects the object.
pub(crate) async fn patch_event(
    executor: &dyn Executor,
    calendar_account: &str,
    base: &Event,
    edit: &EventEdit,
) -> Result<EventWriteReceipt, JmapError> {
    let target = edit.event.as_str();
    let patch = patch_to_json(base, edit, executor.session().max_participants_per_event())?;

    // An empty patch would be a no-op `update` the server may still bump state for. The
    // caller asked for nothing; give the network nothing.
    if patch.is_empty() {
        return Ok(EventWriteReceipt::new(
            edit.event.clone(),
            edit.uid.clone(),
            RevisionTokens::none(),
        ));
    }

    apply_update(executor, calendar_account, target, patch).await?;
    Ok(EventWriteReceipt::new(
        edit.event.clone(),
        edit.uid.clone(),
        RevisionTokens::none(),
    ))
}

/// One `CalendarEvent/set` `update` of `target`, and the acknowledgement rules that decide
/// whether it landed.
///
/// Shared by the two writes that patch a stored event: an edit, and the removal of one
/// occurrence — which on this transport *is* an edit of the series.
async fn apply_update(
    executor: &dyn Executor,
    calendar_account: &str,
    target: &str,
    patch: Map<String, Value>,
) -> Result<(), JmapError> {
    let mut update = Map::new();
    update.insert(target.to_owned(), Value::Object(patch));
    let args = json!({
        "accountId": calendar_account,
        "update": update,
        "sendSchedulingMessages": SCHEDULE,
    });

    let mut req = Request::new([capability::CORE, capability::CALENDARS]);
    let call = req.invoke("CalendarEvent/set", args);
    let result = write(executor, &req, &call).await?;

    if let Some(refusal) = set_refusal(&result, "notUpdated", target) {
        return Err(JmapError::refused(target, refusal).after_write());
    }
    // `updated` is an object keyed by id; its value may be `null` (the server made no extra
    // server-set changes) — still an acknowledgement. A target mentioned in neither map is an
    // answer that does not say, never a false success.
    if result.get("updated").and_then(|u| u.get(target)).is_none() {
        return Err(JmapError::unanswered(target, "updated", "notUpdated"));
    }
    Ok(())
}

/// Deletes an event: one `CalendarEvent/set` `destroy`.
///
/// Removing **one occurrence** is not a destroy at all — an occurrence is not an object
/// here, the series is — so it is an `update` marking that occurrence `excluded`
/// ([`exclusion`]), which is what JSCalendar's `recurrenceOverrides` means by removing one
/// (RFC 8984 §4.3.3).
///
/// An event that is **already gone** is a success, not an error. A `notFound` on a destroy
/// means the desired end state already holds, so a retry of a delete whose response was lost
/// resolves cleanly — the same idempotent-delete contract CalDAV gets from treating
/// `404`/`410` as success, and what makes the outbox's "a recovery retry is safe" promise
/// true here.
///
/// # Errors
///
/// Returns [`JmapError`] on a transport/method failure, or [`JmapError::Set`] for any other
/// `SetError` (a `forbidden` is `Permanent`, not something to retry). Removing an occurrence
/// with no `base` is [`JmapError::Protocol`]: which of the two override shapes the write
/// takes is read off the event the caller had.
pub(crate) async fn delete_event(
    executor: &dyn Executor,
    calendar_account: &str,
    base: Option<&Event>,
    deletion: &EventDeletion,
) -> Result<(), JmapError> {
    let target = deletion.event.as_str();
    let args = match deletion.occurrence_target() {
        None => json!({
            "accountId": calendar_account,
            "destroy": [target],
            "sendSchedulingMessages": SCHEDULE,
        }),
        Some(occurrence) => {
            let base = base.ok_or_else(|| {
                JmapError::protocol(
                    "removing one occurrence needs the event the caller read: whether the \
                     series is already overridden decides whether a pointer into \
                     recurrenceOverrides addresses anything",
                )
            })?;
            let update = exclusion(base, &occurrence.start)?;
            return apply_update(executor, calendar_account, target, update).await;
        }
    };

    let mut req = Request::new([capability::CORE, capability::CALENDARS]);
    let call = req.invoke("CalendarEvent/set", args);
    let result = write(executor, &req, &call).await?;

    if let Some(refusal) = set_refusal(&result, "notDestroyed", target) {
        // Already gone is the end state we asked for.
        if set_error_type(refusal) == "notFound" {
            return Ok(());
        }
        return Err(JmapError::refused(target, refusal).after_write());
    }
    // `destroyed` is an array of ids.
    let destroyed = result
        .get("destroyed")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(target)));
    if destroyed {
        Ok(())
    } else {
        Err(JmapError::unanswered(target, "destroyed", "notDestroyed"))
    }
}

/// Renders an [`EventDraft`] as a JSCalendar `Event` object (RFC 8984 §5).
fn draft_to_json(draft: &EventDraft, organiser_id: Option<&str>) -> Result<Value, JmapError> {
    let mut object = Map::new();
    object.insert("@type".to_owned(), json!("Event"));
    // JSCalendar 2.0 (draft-ietf-calext-jscalendarbis) makes `version` required, and Fastmail
    // refuses a create without it as `invalidProperties`; Stalwart accepts it and stores the same
    // object (v1 keeps and returns it). Everything else this sends is already 2.0-shaped (the
    // singular `recurrenceRule`).
    object.insert("version".to_owned(), json!("2.0"));
    object.insert("uid".to_owned(), json!(draft.uid.as_str()));
    object.insert(
        "calendarIds".to_owned(),
        json!({ draft.calendar.as_str(): true }),
    );
    object.insert("title".to_owned(), json!(draft.summary));
    if let Some(description) = &draft.description {
        object.insert("description".to_owned(), json!(description));
    }
    if let Some(location) = &draft.location {
        // JSCalendar has no scalar location: it is a map of id -> Location (RFC 8984
        // §4.2.5). A create mints the sole entry at a fixed id, the same one a later
        // location edit reuses when it finds the event has one.
        object.insert(
            "locations".to_owned(),
            json!({ NEW_LOCATION_ID: { "@type": "Location", "name": location } }),
        );
    }
    crate::calendar_conference_write::apply_to_create(draft, &mut object)?;
    for (key, value) in start_fields(&draft.start)? {
        object.insert(key, value);
    }
    object.insert("duration".to_owned(), duration(&draft.start, &draft.end)?);
    if let Some(recurrence) = &draft.recurrence {
        // JSCalendar's `until` is a wall clock in the event's own zone, the same reading
        // the engine model takes — so `DraftRecurrence::until` (which exists for
        // iCalendar's UTC rule) is deliberately unused here.
        //
        // The property is the **singular** `recurrenceRule`, not RFC 8984 §4.3.3's
        // `recurrenceRules` array. That is what Stalwart accepts, and measurably the only
        // thing it accepts: a create carrying the array is `invalidProperties` whether or
        // not the entries are `@type`-tagged, while the object form is stored and read back
        // (`jmap.md` → "Recurrence property naming"). `parse_recurrence` already reads
        // either spelling, so this only makes the write side agree with the read side.
        object.insert("recurrenceRule".to_owned(), render_rule(&recurrence.rule)?);
    }
    if let Some(meeting) = &draft.meeting {
        let organiser_id = organiser_id.ok_or_else(|| {
            JmapError::protocol("a meeting create needs a resolved participant identity")
        })?;
        object.insert(
            "organizerCalendarAddress".to_owned(),
            json!(format!("mailto:{}", meeting.organiser().address().as_str())),
        );
        let mut participants = Map::new();
        participants.insert(
            organiser_id.to_owned(),
            participant_json(
                meeting.organiser(),
                json!({ "owner": true, "chair": true }),
                "accepted",
                false,
                None,
            ),
        );
        for (index, invitee) in meeting.invitees().iter().enumerate() {
            let roles = match invitee.role() {
                InviteeRole::Required => json!({ "required": true }),
                InviteeRole::Optional => json!({ "optional": true }),
            };
            participants.insert(
                format!("invitee-{}", index + 1),
                participant_json(
                    invitee.identity(),
                    roles,
                    "needs-action",
                    true,
                    invitee.kind(),
                ),
            );
        }
        object.insert("participants".to_owned(), Value::Object(participants));
    }
    Ok(Value::Object(object))
}

fn participant_json(
    identity: &engine_provider::SchedulingIdentity,
    roles: Value,
    status: &str,
    expect_reply: bool,
    kind: Option<&engine_core::calendar::ParticipantKind>,
) -> Value {
    let mut participant = Map::new();
    participant.insert("@type".to_owned(), json!("Participant"));
    participant.insert(
        "calendarAddress".to_owned(),
        json!(format!("mailto:{}", identity.address().as_str())),
    );
    if let Some(name) = identity.name() {
        participant.insert("name".to_owned(), json!(name));
    }
    // Absent means an individual (RFC 8984 §4.4.6); a room is `location`.
    if let Some(kind) = kind {
        participant.insert("kind".to_owned(), json!(kind.as_str()));
    }
    participant.insert("roles".to_owned(), roles);
    participant.insert("participationStatus".to_owned(), json!(status));
    if expect_reply {
        participant.insert("expectReply".to_owned(), json!(true));
    }
    Value::Object(participant)
}

/// `start` + the fields that state its form: `timeZone` for a zoned value, `showWithoutTime`
/// for an all-day one (RFC 8984 §4.1.2). A floating value carries a null zone and no flag.
fn start_fields(start: &CalendarDateTime) -> Result<Vec<(String, Value)>, JmapError> {
    let mut fields = vec![("start".to_owned(), json!(local_date_time(start)?))];
    match start {
        CalendarDateTime::Zoned { zone, .. } => {
            fields.push(("timeZone".to_owned(), json!(zone.as_str())));
        }
        CalendarDateTime::Date(_) => {
            fields.push(("timeZone".to_owned(), Value::Null));
            fields.push(("showWithoutTime".to_owned(), json!(true)));
        }
        CalendarDateTime::Floating(_) => {
            fields.push(("timeZone".to_owned(), Value::Null));
        }
    }
    Ok(fields)
}

/// A JSCalendar `LocalDateTime` (`YYYY-MM-DDThh:mm:ss`) — the wall clock, with no zone and
/// no offset, whatever form the value has.
pub(crate) fn local_date_time(value: &CalendarDateTime) -> Result<String, JmapError> {
    match value {
        CalendarDateTime::Floating(local) | CalendarDateTime::Zoned { local, .. } => {
            // The same serde rendering the read path parses, so a write round-trips.
            serde_json::to_value(local)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or_else(|| JmapError::protocol("cannot render LocalDateTime"))
        }
        // An all-day value has no wall clock. JSCalendar still states one — midnight — and
        // lets `showWithoutTime` reinterpret it as the whole day (RFC 8984 §4.1.2).
        CalendarDateTime::Date(date) => Ok(format!(
            "{:04}-{:02}-{:02}T00:00:00",
            date.year(),
            date.month(),
            date.day()
        )),
    }
}

/// The JSCalendar `duration` (ISO 8601) from `start` to `end`.
pub(crate) fn duration(
    start: &CalendarDateTime,
    end: &CalendarDateTime,
) -> Result<Value, JmapError> {
    let duration = start.duration_until(end).map_err(|_| {
        JmapError::protocol(
            "the edit would leave the event ending before it begins, or would mix an all-day \
             value with a timed one",
        )
    })?;
    serde_json::to_value(duration)
        .map_err(|e| JmapError::protocol(format!("cannot render duration: {e}")))
}

/// Escapes a JSON Pointer reference token (RFC 6901 §3): `~` → `~0`, `/` → `~1`.
///
/// A JSCalendar id is server-assigned and opaque, so it may contain either; an unescaped
/// pointer would then address the wrong thing.
pub(crate) fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}
