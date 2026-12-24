//! Finding a sync-depth window's messages when a server's search may not name them all.
//!
//! What a window's pass leaves out is removed, so the search is taken for the answer only where it
//! can be shown whole, and the window is otherwise decided from each message's own `INTERNALDATE`
//! ([`crate::transport_dates`]). It is not when:
//!
//! - **The server may have cut it.** One advertising RFC 9738 `MESSAGELIMIT` may answer a search of
//!   more messages than its limit with only some of them. Yahoo answers `UID SEARCH SINCE` with the
//!   newest `MESSAGELIMIT` matches by date and a plain `OK`, in either mode
//!   (`docs/spec-deviations.md`, YAHOO-12 and YAHOO-13). So a result with as many matches as the
//!   limit is cut, as is one refused with `NO [LIMIT]` or answered with the `MESSAGELIMIT` code of
//!   RFC 9738 §3.1, which counts the messages searched and can come with any number of matches.
//!   Yahoo applies the cut before any other criterion, so in a mailbox above the limit a search
//!   that also names UIDs or a `BEFORE` may lack matches and still answer few: it is not asked.
//! - **It has a part that is no UID, or more UIDs than the client expands**
//!   ([`crate::parse_search`]).
//! - **It has no result line at all**, unless the opposite search shows that nothing matches
//!   ([`none_meets`](Connection::none_meets)).

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    message_limit::{cut_off, refused_for_size},
    transport::Connection,
    transport_command::imap_day,
};

/// The messages a search named.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) uids: BTreeSet<u32>,
    /// Whether these are all of them. Otherwise the server holds messages it told nothing of, and
    /// what `uids` leaves out may be one.
    pub(crate) whole: bool,
}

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
    /// are exact complements however the server's zone falls.
    fn criteria(&self) -> String {
        let mut criteria = Vec::new();
        if self.lowest.is_some() || self.highest.is_some() {
            let highest = self.highest.unwrap_or(u32::MAX);
            criteria.push(format!("UID {}:{highest}", self.lowest.unwrap_or(1)));
        }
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

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// `UID SEARCH SINCE <date>` in the open mailbox: the UIDs of messages whose
    /// `INTERNALDATE` is on or after `date` (an IMAP `dd-Mon-yyyy` date, RFC 9051 §6.4.4).
    pub(crate) async fn uid_search_since(&mut self, date: &str) -> ImapResult<Listing> {
        self.uid_search_dated(DatedSearch {
            since: Some(date),
            ..DatedSearch::default()
        })
        .await
    }

    /// `UID SEARCH [UID <lowest>:<highest>] [SINCE <since>] [BEFORE <before>]` in the open
    /// mailbox, decided from each message's own `INTERNALDATE` where the answer may
    /// leave a match out (module docs). Every bound goes through both, so a band is the same band
    /// whichever way it was found.
    ///
    /// # Errors
    ///
    /// Those of the commands, and of [`uid_search_by_date`](Self::uid_search_by_date).
    pub(crate) async fn uid_search_dated(
        &mut self,
        search: DatedSearch<'_>,
    ) -> ImapResult<Listing> {
        let narrowed =
            search.lowest.is_some() || search.highest.is_some() || search.before.is_some();
        if narrowed && self.exceeds_message_limit() {
            return self.uid_search_by_date(search).await;
        }
        let limit = self.negotiated.message_limit();
        let criteria = search.criteria();
        match self.ask_search(&criteria).await {
            Ok(answer) if answer.cut && limit.is_none() => return Err(cut_off()),
            Ok(answer) => {
                let uids = answer.found.uids;
                let whole = answer.found.whole
                    && !answer.cut
                    && limit.is_none_or(|limit| uids.len() < limit);
                if whole && (answer.found.answered || self.none_meets(&criteria).await?) {
                    return Ok(Listing {
                        uids: uids.into_iter().collect(),
                        whole: true,
                    });
                }
            }
            Err(ImapError::No(reply)) if limit.is_some() && refused_for_size(&reply) => {}
            Err(err) => return Err(err),
        }
        self.uid_search_by_date(search).await
    }
}

#[cfg(test)]
#[path = "transport_search_tests.rs"]
mod tests;
