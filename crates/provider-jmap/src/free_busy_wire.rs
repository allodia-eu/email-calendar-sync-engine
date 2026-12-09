//! The pure half of free/busy on JMAP: cutting a range under the server's limit, reading a
//! `BusyPeriod[]`, and naming why a call failed (`crate::free_busy`).

use engine_core::{
    calendar::{BusyKind, BusyPeriod, UtcRange},
    time::UtcDateTime,
};
use engine_provider::BusyUnknown;
use serde_json::Value;

use crate::error::JmapError;

/// The most pieces one range is cut into. A range this long is not a scheduling question, and
/// every piece costs the server one call per person against its rate limit.
pub(crate) const MAX_PIECES: usize = 8;

/// `range` cut into consecutive pieces of at most `longest` each, or `None` where that would
/// take more than [`MAX_PIECES`]. Without a limit, the range is one piece.
pub(crate) fn pieces(
    range: &UtcRange,
    longest: Option<core::time::Duration>,
) -> Option<Vec<UtcRange>> {
    let Some(longest) = longest else {
        return Some(vec![*range]);
    };
    let mut pieces = Vec::new();
    let mut start = range.start();
    while start < range.end() {
        if pieces.len() == MAX_PIECES {
            return None;
        }
        let end = start
            .checked_add(longest)
            .map_or(range.end(), |end| end.min(range.end()));
        pieces.push(UtcRange::new(start, end).ok()?);
        start = end;
    }
    Some(pieces)
}

/// The busy periods of one `Principal/getAvailability` answer (`BusyPeriod[]`) for `piece`, each
/// clipped to it, or `None` where any of them cannot be read: a period that is not read must not
/// make a person look free. A period wholly outside `piece` is dropped.
///
/// `busyStatus` `confirmed` is `Busy`, `tentative` is `Tentative`, `unavailable` is
/// `Unavailable`; a status this adapter does not know, or none, is `Busy`. A period of no length
/// is dropped.
pub(crate) fn periods(result: &Value, piece: &UtcRange) -> Option<Vec<BusyPeriod>> {
    let mut out = Vec::new();
    for period in result.get("list")?.as_array()? {
        let instant = |key: &str| {
            period
                .get(key)
                .and_then(Value::as_str)
                .and_then(|text| UtcDateTime::parse_rfc3339(text).ok())
        };
        let (start, end) = (instant("utcStart")?, instant("utcEnd")?);
        if start == end {
            continue;
        }
        let kind = match period.get("busyStatus").and_then(Value::as_str) {
            Some("tentative") => BusyKind::Tentative,
            Some("unavailable") => BusyKind::Unavailable,
            _ => BusyKind::Busy,
        };
        if let Some(span) = UtcRange::new(start, end).ok()?.intersection(piece) {
            out.push(BusyPeriod::new(span, kind));
        }
    }
    Some(out)
}

/// What a failed availability call says about the person, and the method error's `type` as the
/// status kept for the log. `tooLarge`, `notFound` and `forbidden` are `getAvailability`'s own
/// (draft-ietf-jmap-calendars);
/// anything else, including a call the server left unanswered, is `NotAnswered`.
pub(crate) fn why(error: &JmapError) -> (BusyUnknown, Option<String>) {
    match error {
        JmapError::Method { error_type, .. } => {
            let reason = match error_type.as_str() {
                "tooLarge" => BusyUnknown::RangeTooLarge,
                "notFound" => BusyUnknown::NotFound,
                "forbidden" => BusyUnknown::NotPermitted,
                _ => BusyUnknown::NotAnswered,
            };
            // The error already keeps only a code-shaped type (`JmapError::method`).
            (reason, Some(error_type.clone()))
        }
        _ => (BusyUnknown::NotAnswered, None),
    }
}

#[cfg(test)]
#[path = "free_busy_wire_tests.rs"]
mod tests;
