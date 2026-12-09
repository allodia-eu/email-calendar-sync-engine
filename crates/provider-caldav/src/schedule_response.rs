//! The `schedule-response` document a scheduling outbox answers a `POST` with (RFC 6638 §10.1):
//! one `response` per recipient, each with the recipient's `href`, a `request-status` (RFC 5546
//! §3.6, `2.0;Success`) and, on success, the `calendar-data` the recipient's free/busy reply.
//!
//! A server need not answer in the order it was asked and may leave a recipient out, so a reader
//! matches each response by its recipient and never by position.

use quick_xml::{Reader, events::Event};

use crate::{
    dav::{escape_stray_ampersands, push_reference},
    error::CalDavError,
};

/// One recipient's answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ScheduleReply {
    /// The recipient's `href`, as written (`mailto:bob@test.local`).
    pub(crate) recipient: String,
    /// The `request-status` text, free text included.
    pub(crate) status: String,
    /// The iCalendar the server answered with, when it did.
    pub(crate) calendar_data: Option<String>,
}

impl ScheduleReply {
    /// The status code token (`3.7` of `3.7;Invalid calendar user`), or `None` when the status
    /// does not open with a code. The text after it can carry an address or a name, so only the
    /// code is kept for a log.
    pub(crate) fn code(&self) -> Option<&str> {
        let code = self.status.split(';').next()?.trim();
        let digits = !code.is_empty()
            && code.split('.').all(|part| {
                !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit())
            });
        digits.then_some(code)
    }
}

/// Reads the responses of a `schedule-response`, in document order.
///
/// # Errors
///
/// [`CalDavError`] for a document that is not well-formed or ends with an element open: a short
/// answer would read the people it never reached as unanswered, which is right, but a document
/// cut inside an answer could read one person's reply wrongly.
pub(crate) fn parse_schedule_response(xml: &str) -> Result<Vec<ScheduleReply>, CalDavError> {
    let xml = escape_stray_ampersands(xml);
    let mut reader = Reader::from_str(&xml);
    let mut path: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut current: Option<ScheduleReply> = None;
    let mut replies = Vec::new();
    let mut named = false;
    loop {
        match reader
            .read_event()
            .map_err(|e| CalDavError::xml(e.to_string()))?
        {
            Event::Eof => {
                if !path.is_empty() {
                    return Err(CalDavError::xml("unexpected end of schedule-response"));
                }
                // A body with no such element is some other answer, which reads as nobody
                // being asked.
                if !named {
                    return Err(CalDavError::xml("not a schedule-response"));
                }
                return Ok(replies);
            }
            Event::Start(start) => {
                let name = start.local_name().as_ref().to_ascii_lowercase();
                named |= name == "schedule-response";
                if name == "response" {
                    current = Some(ScheduleReply::default());
                }
                path.push(name);
                text.clear();
            }
            Event::Text(chunk) => text.push_str(&chunk),
            Event::CData(chunk) => text.push_str(&chunk),
            Event::GeneralRef(reference) => push_reference(&mut text, &reference)?,
            Event::End(_) => {
                let closed = path.pop().unwrap_or_default();
                let value = text.trim();
                if let Some(reply) = current.as_mut() {
                    let parent = path.last().map(String::as_str);
                    match (closed.as_str(), parent) {
                        ("href", Some("recipient")) => value.clone_into(&mut reply.recipient),
                        ("request-status", _) => value.clone_into(&mut reply.status),
                        // Not trimmed: the document's line endings are its own.
                        ("calendar-data", _) => reply.calendar_data = Some(text.clone()),
                        _ => {}
                    }
                }
                if closed == "response"
                    && let Some(done) = current.take()
                {
                    replies.push(done);
                }
                text.clear();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "schedule_response_tests.rs"]
mod tests;
