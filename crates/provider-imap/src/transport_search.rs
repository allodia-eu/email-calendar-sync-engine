//! The messages a pass asks for by date and UID, as search criteria and as a rule over one
//! message's own date. [`Connection::list_counted`](crate::transport::Connection::list_counted)
//! finds them, and says whether it found them all.

use crate::transport_command::imap_day;

/// The messages a search names by date: on or after `since`, before `before`, and from `lowest`
/// to `highest` UID, each bound optional. Dates are IMAP `dd-Mon-yyyy` days, formatted by the
/// caller from a calendar date (digits and a fixed month abbreviation), so they carry no quoting or
/// injection risk.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DatedSearch<'a> {
    /// `SINCE`: on or after this day.
    pub(crate) since: Option<&'a str>,
    /// `BEFORE`: strictly before this day.
    pub(crate) before: Option<&'a str>,
    /// No message below this UID.
    pub(crate) lowest: Option<u32>,
    /// No message above this UID.
    pub(crate) highest: Option<u32>,
}

impl DatedSearch<'_> {
    /// The `UID SEARCH` criteria. `SINCE` and `BEFORE` compare the server's own `INTERNALDATE`
    /// days (RFC 9051 §6.4.4), so a band ending `BEFORE` a day and a window starting `SINCE` it
    /// are exact complements for every message with a date, however the server's zone falls.
    pub(crate) fn criteria(&self) -> String {
        let mut criteria = Vec::new();
        criteria.extend(self.uids());
        if let Some(since) = self.since {
            criteria.push(format!("SINCE {since}"));
        }
        if let Some(before) = self.before {
            criteria.push(format!("BEFORE {before}"));
        }
        if criteria.is_empty() {
            criteria.push("ALL".to_owned());
        }
        criteria.join(" ")
    }

    /// The criteria of the messages it leaves out **by their UID or by their date**, each bound
    /// turned round.
    ///
    /// `NOT (…)` would name a message without a usable date as well, and count one that a window
    /// lacks among the mail before it. Here such a message is on neither side, so the two are short
    /// of the folder and the dates decide.
    pub(crate) fn outside(&self) -> String {
        let bounds = [
            self.uids().map(|uids| format!("NOT {uids}")),
            self.since.map(|since| format!("BEFORE {since}")),
            self.before.map(|before| format!("SINCE {before}")),
        ];
        let any = bounds.into_iter().flatten().rev();
        any.reduce(|others, bound| format!("OR {bound} {others}"))
            .unwrap_or_else(|| "NOT ALL".to_owned())
    }

    fn uids(&self) -> Option<String> {
        self.has_uids().then(|| {
            let highest = self.highest.unwrap_or(u32::MAX);
            format!("UID {}:{highest}", self.lowest.unwrap_or(1))
        })
    }

    fn has_uids(&self) -> bool {
        self.lowest.is_some() || self.highest.is_some()
    }

    /// Whether every message meets it.
    pub(crate) fn is_everything(&self) -> bool {
        self.since.is_none() && !self.is_narrow()
    }

    /// Whether it asks for more than a window's `SINCE`. Yahoo applies its limit before any other
    /// criterion, so in a mailbox above the limit such a search may lack matches and still answer
    /// few (`docs/spec-deviations.md`, YAHOO-12 and YAHOO-13): it is not asked there.
    pub(crate) fn is_narrow(&self) -> bool {
        self.has_uids() || self.before.is_some()
    }

    /// Whether a message of this UID and date is named: the UID within its two bounds, the date's
    /// day within the others. A bound this search cannot read the day of names nothing.
    ///
    /// A message whose own day cannot be read is in a window, which has no `before`: the engine
    /// admits one whose arrival is unknown
    /// ([`SyncWindow::admits`](engine_core::sync::SyncWindow::admits)), so a delta may have stored
    /// it, and a pass that did not list it would remove it. It is in no band: the window the band
    /// widens has it already.
    pub(crate) fn names(&self, uid: u32, internal_date: Option<&str>) -> bool {
        let within = self.lowest.is_none_or(|lowest| uid >= lowest)
            && self.highest.is_none_or(|highest| uid <= highest);
        let Some(day) = internal_date.and_then(imap_day) else {
            return within && self.before.is_none();
        };
        let on_or_after = |bound: &str| imap_day(bound).is_some_and(|bound| day >= bound);
        let before = |bound: &str| imap_day(bound).is_some_and(|bound| day < bound);
        within && self.since.is_none_or(on_or_after) && self.before.is_none_or(before)
    }
}

#[cfg(test)]
#[path = "transport_search_tests.rs"]
mod tests;
