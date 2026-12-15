//! What Zoom is sent for a meeting and what its answers say, without any I/O.

use engine_core::{
    calendar::{
        Conference, ConferenceKey, ConferenceOrigin, ConferenceService, ConferenceUri, EntryPoint,
    },
    error::FailureClass,
    time::UtcDateTime,
};
use engine_provider::{MeetingRequest, ProviderError};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// What a Zoom meeting attached to an event is called there.
const LABEL: &str = "Zoom";
/// The longest topic Zoom accepts.
const TOPIC_LIMIT: usize = 200;
/// A meeting at a fixed time, which Zoom lists at that time.
const SCHEDULED: u8 = 2;
/// A meeting with no fixed time, whose link works whenever it is opened.
const NO_FIXED_TIME: u8 = 3;
/// The longest a scheduled meeting is made for, in minutes. A request that ends later is a
/// series, or an event of several days, which a meeting at one fixed time would not cover: Zoom
/// lets a scheduled meeting's ID lapse some weeks after its time.
const LONGEST_SCHEDULED: i64 = 24 * 60;

/// The body that makes the meeting `request` asks for: scheduled at its start for its length in
/// whole minutes, or with no fixed time where it lasts longer than a day.
pub(crate) fn body(request: &MeetingRequest) -> Value {
    let topic: String = request.title.trim().chars().take(TOPIC_LIMIT).collect();
    match minutes(request.start, request.end) {
        Some(minutes) if minutes <= LONGEST_SCHEDULED => json!({
            "topic": topic,
            "type": SCHEDULED,
            "start_time": zoom_time(request.start),
            "duration": minutes.max(1),
        }),
        _ => json!({ "topic": topic, "type": NO_FIXED_TIME }),
    }
}

/// The whole minutes from `start` to `end`, a part of one counted as one; `None` when either
/// cannot be read.
fn minutes(start: UtcDateTime, end: UtcDateTime) -> Option<i64> {
    let read = |at: UtcDateTime| OffsetDateTime::parse(&at.to_string(), &Rfc3339).ok();
    let seconds = (read(end)? - read(start)?).whole_seconds();
    Some((seconds.max(0) + 59) / 60)
}

/// `at` as Zoom reads a time in UTC, `yyyy-MM-ddTHH:mm:ssZ`, without a fraction.
fn zoom_time(at: UtcDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        at.year(),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// The meeting Zoom answered a creation with, as an event holds one made elsewhere: the join
/// link with its passcode, the meeting ID, then each dial-in number, which asks for the meeting
/// ID and the phone passcode. `None` without a join link.
pub(crate) fn conference(meeting: &Value) -> Option<Conference> {
    let join = text(meeting, "join_url").and_then(|url| ConferenceUri::parse(url).ok())?;
    let id = meeting_id(meeting);
    let mut entry = EntryPoint::at(join.clone());
    entry.access.passcode = text(meeting, "password").map(str::to_owned);
    let mut entry_points = vec![entry];
    let phone_passcode = text(meeting, "pstn_password").or_else(|| text(meeting, "h323_password"));
    let numbers = meeting
        .pointer("/settings/global_dial_in_numbers")
        .and_then(Value::as_array);
    for number in numbers.into_iter().flatten() {
        if let Some(mut entry) = phone(number)
            && !entry_points.iter().any(|known| known.uri == entry.uri)
        {
            entry.access.access_code.clone_from(&id);
            entry.access.passcode = phone_passcode.map(str::to_owned);
            entry_points.push(entry);
        }
    }
    Some(Conference {
        key: ConferenceKey::new(join.as_str()),
        service: Some(ConferenceService::Zoom),
        origin: ConferenceOrigin::Attached,
        entry_points,
        label: Some(LABEL.to_owned()),
        meeting_id: id,
        notes: None,
    })
}

/// The meeting's ID, which Zoom writes as a number.
fn meeting_id(meeting: &Value) -> Option<String> {
    match meeting.get("id")? {
        Value::Number(id) => id.as_u64().map(|id| id.to_string()),
        Value::String(id) => is_id(id).then(|| id.clone()),
        _ => None,
    }
}

/// One `global_dial_in_numbers[]` entry as a `tel:` way in, labelled with the number as Zoom
/// wrote it and described by its city and country. `None` without a digit.
fn phone(number: &Value) -> Option<EntryPoint> {
    let written = text(number, "number")?.trim();
    let digits: String = written
        .char_indices()
        .filter(|&(i, c)| c.is_ascii_digit() || (i == 0 && c == '+'))
        .map(|(_, c)| c)
        .collect();
    if !digits.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut entry = EntryPoint::at(ConferenceUri::parse(&format!("tel:{digits}")).ok()?);
    entry.label = Some(written.to_owned());
    let place: Vec<&str> = [text(number, "city"), text(number, "country_name")]
        .into_iter()
        .flatten()
        .collect();
    entry.description = (!place.is_empty()).then(|| place.join(", "));
    Some(entry)
}

/// The ID of the meeting `link` joins, when it is a Zoom link: `https`, at `zoom.us` or one of
/// its hosts, with the ID after `/j/`. A link elsewhere names no meeting of this user's.
pub(crate) fn id_in(link: &str) -> Option<String> {
    let url = reqwest::Url::parse(link).ok()?;
    let host = url.host_str()?;
    let at_zoom = host == "zoom.us" || host.ends_with(".zoom.us");
    if url.scheme() != "https" || !at_zoom {
        return None;
    }
    let mut segments = url.path_segments()?;
    if segments.next()? != "j" {
        return None;
    }
    let id = segments.next()?;
    is_id(id).then(|| id.to_owned())
}

/// Whether `id` has a meeting ID's shape, so it can go in a path as it is.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// The address `/users/me` answered with.
pub(crate) fn address(user: &Value) -> Option<String> {
    text(user, "email").map(str::to_owned)
}

/// Zoom's refusal of a request, classified by its status. Its body's `code` is named, never its
/// message, which can echo what it was sent.
pub(crate) fn refused(
    status: u16,
    body: &str,
    wait: Option<core::time::Duration>,
) -> ProviderError {
    let code = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| body.get("code").and_then(Value::as_i64));
    let detail = match code {
        Some(code) => format!("Zoom HTTP {status} (code {code})"),
        None => format!("Zoom HTTP {status}"),
    };
    match status {
        401 => ProviderError::new(FailureClass::Authentication, detail),
        429 => ProviderError::rate_limited(detail, wait.map(Into::into)),
        500..=599 => ProviderError::retryable(detail),
        _ => ProviderError::permanent(detail),
    }
}

/// The non-empty text at `key`.
fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
#[path = "meeting_tests.rs"]
mod tests;
