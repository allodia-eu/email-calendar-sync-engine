//! Asking a server when other people are busy: [`FreeBusy`], reached through
//! [`Provider::free_busy`](crate::Provider::free_busy), and the query and report it trades in.
//!
//! A server answers with busy periods and never says "free": free is only the absence of a
//! period inside a range the server did answer for. So the report states, for every address
//! asked, either what the server answered or why it did not, and **an address the server did not
//! answer for is unknown, never free** ([`FreeBusyReport`]). Nothing here is stored: an answer is
//! true at the moment of asking.

use core::fmt;

use async_trait::async_trait;
use engine_core::{
    calendar::{BusyPeriod, UtcRange, normalise_periods},
    ids::AccountId,
};

use crate::{CalendarAddress, ProviderResult};

/// Why a [`FreeBusyQuery`] was refused. Never echoes an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FreeBusyQueryError {
    /// No address was named.
    NoAddresses,
    /// More distinct addresses than [`FreeBusyQuery::MAX_ADDRESSES`].
    TooManyAddresses {
        /// The cap.
        limit: usize,
        /// The number of distinct addresses supplied.
        actual: usize,
    },
}

impl fmt::Display for FreeBusyQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAddresses => f.write_str("a free/busy query needs at least one address"),
            Self::TooManyAddresses { limit, actual } => {
                write!(
                    f,
                    "a free/busy query names at most {limit} addresses, got {actual}"
                )
            }
        }
    }
}

impl std::error::Error for FreeBusyQueryError {}

/// A range and the people whose busy times are wanted in it.
///
/// The range is a [`UtcRange`], so it cannot be empty or inverted. Addresses are de-duplicated,
/// keeping the first occurrence's place: that order is the order of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBusyQuery {
    range: UtcRange,
    addresses: Vec<CalendarAddress>,
}

impl FreeBusyQuery {
    /// The most distinct addresses one query names: a sanity bound, not a server's limit. An
    /// adapter splits a query under its server's own limit (Google's 50 calendars per call, for
    /// one) and the host never sees the batches.
    pub const MAX_ADDRESSES: usize = 100;

    /// Asks about `addresses` over `range`.
    ///
    /// # Errors
    ///
    /// [`FreeBusyQueryError::NoAddresses`] for an empty list, and
    /// [`FreeBusyQueryError::TooManyAddresses`] above [`MAX_ADDRESSES`](Self::MAX_ADDRESSES)
    /// distinct addresses.
    pub fn new(
        range: UtcRange,
        addresses: impl IntoIterator<Item = CalendarAddress>,
    ) -> Result<Self, FreeBusyQueryError> {
        let mut distinct: Vec<CalendarAddress> = Vec::new();
        for address in addresses {
            if !distinct.iter().any(|known| known.matches(&address)) {
                distinct.push(address);
            }
        }
        if distinct.is_empty() {
            return Err(FreeBusyQueryError::NoAddresses);
        }
        if distinct.len() > Self::MAX_ADDRESSES {
            return Err(FreeBusyQueryError::TooManyAddresses {
                limit: Self::MAX_ADDRESSES,
                actual: distinct.len(),
            });
        }
        Ok(Self {
            range,
            addresses: distinct,
        })
    }

    /// The range asked about.
    #[must_use]
    pub fn range(&self) -> &UtcRange {
        &self.range
    }

    /// The distinct addresses asked about, in asking order.
    #[must_use]
    pub fn addresses(&self) -> &[CalendarAddress] {
        &self.addresses
    }
}

/// Why a server gave no busy times for an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BusyUnknown {
    /// Not a person this server knows.
    NotFound,
    /// The server knows them and will not say, to this account.
    NotPermitted,
    /// The range is wider than the server answers for.
    RangeTooLarge,
    /// The server skipped this address, failed for it, or left it out of its answer.
    NotAnswered,
}

/// What a report says about one address.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PersonBusy {
    /// The server answered for `window`; `periods` are the busy times inside it, normalised
    /// ([`normalise_periods`]). **Free means only that no period lies inside `window`**: the
    /// server may have covered less than the range asked.
    Answered {
        /// What the server actually covered.
        window: UtcRange,
        /// The busy periods inside `window`.
        periods: Vec<BusyPeriod>,
    },
    /// The server gave no busy times. This is never "free".
    Unknown {
        /// Why.
        reason: BusyUnknown,
        /// The server's own status **code** for this address (`3.7`, `notFound`, `5006`), kept
        /// for a host's log and never shown. Only the code token: a status line's free text can
        /// carry an address or a name, so an adapter drops it before it gets here.
        server_status: Option<String>,
    },
}

/// One address and what is known about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBusyEntry {
    /// The address asked about.
    pub address: CalendarAddress,
    /// What the server said.
    pub busy: PersonBusy,
}

/// The answer to a [`FreeBusyQuery`]: **exactly one entry per address asked, in asking order,
/// never fewer**. Only [`FreeBusyReportBuilder::finish`] makes one, and it turns every address
/// the adapter did not fill into `Unknown(NotAnswered)`, so an adapter that forgets an address
/// cannot make that person look free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBusyReport {
    entries: Vec<FreeBusyEntry>,
}

impl FreeBusyReport {
    /// Starts the report for `query`; nothing is answered yet.
    #[must_use]
    pub fn builder(query: &FreeBusyQuery) -> FreeBusyReportBuilder {
        FreeBusyReportBuilder {
            slots: query
                .addresses()
                .iter()
                .map(|address| (address.clone(), None))
                .collect(),
        }
    }

    /// The entries, one per address asked, in asking order.
    #[must_use]
    pub fn entries(&self) -> &[FreeBusyEntry] {
        &self.entries
    }

    /// What is known about `address`, or `None` if it was not asked.
    #[must_use]
    pub fn get(&self, address: &CalendarAddress) -> Option<&PersonBusy> {
        self.entries
            .iter()
            .find(|entry| entry.address.matches(address))
            .map(|entry| &entry.busy)
    }
}

/// Fills a [`FreeBusyReport`] as an adapter reads the server's answer.
#[derive(Debug, Clone)]
pub struct FreeBusyReportBuilder {
    slots: Vec<(CalendarAddress, Option<PersonBusy>)>,
}

impl FreeBusyReportBuilder {
    /// Records that the server answered for `address` over `window` with `periods`, which are
    /// normalised here. A later call for the same address replaces the earlier one. The address is
    /// matched as [`CalendarAddress`] matches (case-insensitively), and the report keeps the
    /// spelling that was asked. Returns
    /// `false`, recording nothing, for an address that was not asked.
    #[must_use = "false means the address was not asked and nothing was recorded"]
    pub fn answered(
        &mut self,
        address: &CalendarAddress,
        window: UtcRange,
        periods: impl IntoIterator<Item = BusyPeriod>,
    ) -> bool {
        let periods = normalise_periods(periods, &window);
        self.set(address, PersonBusy::Answered { window, periods })
    }

    /// Records that the server gave no busy times for `address`, with its own status for the
    /// log. Returns `false`, recording nothing, for an address that was not asked.
    #[must_use = "false means the address was not asked and nothing was recorded"]
    pub fn unknown(
        &mut self,
        address: &CalendarAddress,
        reason: BusyUnknown,
        server_status: Option<String>,
    ) -> bool {
        self.set(
            address,
            PersonBusy::Unknown {
                reason,
                server_status,
            },
        )
    }

    fn set(&mut self, address: &CalendarAddress, busy: PersonBusy) -> bool {
        match self
            .slots
            .iter_mut()
            .find(|(asked, _)| asked.matches(address))
        {
            Some((_, slot)) => {
                *slot = Some(busy);
                true
            }
            None => false,
        }
    }

    /// The report: every address not filled is `Unknown(NotAnswered)`.
    #[must_use]
    pub fn finish(self) -> FreeBusyReport {
        let entries = self
            .slots
            .into_iter()
            .map(|(address, busy)| FreeBusyEntry {
                address,
                busy: busy.unwrap_or(PersonBusy::Unknown {
                    reason: BusyUnknown::NotAnswered,
                    server_status: None,
                }),
            })
            .collect();
        FreeBusyReport { entries }
    }
}

/// Asking the server when other people are busy.
///
/// An adapter whose transport can ask implements this and answers `Some(self)` from
/// [`Provider::free_busy`](crate::Provider::free_busy): `Some` is the capability check, so there
/// is no flag beside it. Where the adapter knows at connect that its account cannot ask (a CalDAV
/// server without scheduling, a JMAP server without the availability capability, mail only) it
/// answers `None`.
///
/// The adapter hides the server's limits: it splits a range a server answers only in part,
/// batches the addresses, and reports the window it covered. The host sees a [`FreeBusyReport`].
#[async_trait]
pub trait FreeBusy: Send + Sync {
    /// The busy times of everyone `query` names, over its range.
    ///
    /// One call can answer for some addresses and not for others: that is a report with
    /// [`PersonBusy::Unknown`] entries, not an error.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`](crate::ProviderError) when the whole call fails. An account
    /// that is found, only when asked, unable to answer (a personal Microsoft account) fails
    /// with [`invalid_state`](crate::ProviderError::invalid_state)
    /// ([`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState)), the
    /// class this engine uses for "this account cannot do that": stable, never retryable, and a
    /// host shows it as a statement about the account rather than a failure to try again.
    async fn busy_times(
        &self,
        account: &AccountId,
        query: &FreeBusyQuery,
    ) -> ProviderResult<FreeBusyReport>;
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
