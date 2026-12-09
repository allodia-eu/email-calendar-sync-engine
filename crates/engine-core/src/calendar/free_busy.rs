//! When somebody is busy: the neutral periods a free/busy answer is made of.
//!
//! A server answers "when is this person busy" with periods, never with "free". Free is only
//! the absence of a period inside a range the server did answer for (`calendar-semantics.md`,
//! "Free/busy"). This module holds the provider-neutral vocabulary: [`UtcRange`], [`BusyKind`],
//! [`BusyPeriod`] and [`normalise_periods`], the one rule every adapter shapes its answer by.

use core::fmt;

use serde::Serialize;

use crate::time::UtcDateTime;

open_enum! {
    /// How strongly a [`BusyPeriod`] blocks the time.
    ///
    /// | Server | `Busy` | `Tentative` | `OutOfOffice` | `WorkingElsewhere` | `Unavailable` |
    /// |---|---|---|---|---|---|
    /// | CalDAV `FBTYPE` | `BUSY` | `BUSY-TENTATIVE` | | | `BUSY-UNAVAILABLE` |
    /// | JMAP `busyStatus` | `confirmed` | `tentative` | | | `unavailable` |
    /// | Graph `status` | `busy` | `tentative` | `oof` | `workingElsewhere` | |
    /// | Google | every period | | | | |
    ///
    /// Graph's `free` items are not periods and are dropped by the adapter.
    BusyKind {
        /// Busy: a confirmed event, or any period a server does not grade.
        Busy => "busy",
        /// Busy, but the event is tentative.
        Tentative => "tentative",
        /// Out of office.
        OutOfOffice => "out-of-office",
        /// Working, but not at the usual place.
        WorkingElsewhere => "working-elsewhere",
        /// Not bookable (outside working hours, or blocked by the server).
        Unavailable => "unavailable",
    }
}

/// Why a [`UtcRange`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UtcRangeError {
    /// The start is not before the end: the range is empty or inverted.
    #[error("a range must start before it ends")]
    NotForward,
}

/// A non-empty half-open span of UTC instants `[start, end)`, with `start < end`.
///
/// Not [`crate::coverage::TimeRange`]: that one is closed and may be empty (an intersection of
/// disjoint ranges), so it describes what a search covered. A busy period abuts the next without
/// overlapping it and never covers nothing, so this one is half-open and non-empty by
/// construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct UtcRange {
    start: UtcDateTime,
    end: UtcDateTime,
}

impl UtcRange {
    /// Creates the range `[start, end)`.
    ///
    /// # Errors
    ///
    /// [`UtcRangeError::NotForward`] unless `start < end`.
    pub fn new(start: UtcDateTime, end: UtcDateTime) -> Result<Self, UtcRangeError> {
        if start < end {
            Ok(Self { start, end })
        } else {
            Err(UtcRangeError::NotForward)
        }
    }

    /// The inclusive start.
    #[must_use]
    pub fn start(&self) -> UtcDateTime {
        self.start
    }

    /// The exclusive end.
    #[must_use]
    pub fn end(&self) -> UtcDateTime {
        self.end
    }

    /// The part both ranges cover, or `None` when they share no instant (ranges that only
    /// touch share none).
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        Self::new(self.start.max(other.start), self.end.min(other.end)).ok()
    }

    /// Whether `other` lies wholly inside this range.
    #[must_use]
    pub fn contains(&self, other: &Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

impl fmt::Display for UtcRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.start, self.end)
    }
}

/// One stretch of time somebody is busy, and how strongly.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct BusyPeriod {
    /// When.
    pub span: UtcRange,
    /// How strongly the time is blocked.
    pub kind: BusyKind,
}

impl BusyPeriod {
    /// A period of `kind` over `span`.
    #[must_use]
    pub fn new(span: UtcRange, kind: BusyKind) -> Self {
        Self { span, kind }
    }
}

/// Shapes `periods` as every adapter answers them: clipped to `window`, and sorted by start
/// (then end, then kind).
///
/// Periods outside `window` are dropped. Periods of the **same kind** that overlap or touch are
/// merged into one. Periods of **different kinds** are all kept, even over the same time: the
/// answer stays lossless, and the host decides which to draw on top.
#[must_use]
pub fn normalise_periods(
    periods: impl IntoIterator<Item = BusyPeriod>,
    window: &UtcRange,
) -> Vec<BusyPeriod> {
    let mut clipped: Vec<BusyPeriod> = periods
        .into_iter()
        .filter_map(|period| {
            let span = period.span.intersection(window)?;
            Some(BusyPeriod::new(span, period.kind))
        })
        .collect();
    clipped.sort_by(|a, b| {
        (&a.kind, a.span.start, a.span.end).cmp(&(&b.kind, b.span.start, b.span.end))
    });
    let mut merged: Vec<BusyPeriod> = Vec::with_capacity(clipped.len());
    for period in clipped {
        match merged.last_mut() {
            Some(last) if last.kind == period.kind && period.span.start <= last.span.end => {
                last.span.end = last.span.end.max(period.span.end);
            }
            _ => merged.push(period),
        }
    }
    merged.sort_by(|a, b| {
        (a.span.start, a.span.end, &a.kind).cmp(&(b.span.start, b.span.end, &b.kind))
    });
    merged
}

#[cfg(test)]
#[path = "free_busy_tests.rs"]
mod tests;
