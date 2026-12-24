//! One page out of what each source answered.

use core::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    vec::IntoIter,
};

use engine_core::{
    ids::ProviderKey,
    mail::{MailListRow, MailPosition},
    time::UtcDateTime,
};

use crate::{
    continuation::Walk,
    page::{
        AnsweredBy, MailListQuery, MailSource, Onward, PageRequest, QueryPage, Rest,
        SourceCoverage, Unavailable,
    },
};

const SECOND: Duration = Duration::from_secs(1);

/// What one source answered for a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceAnswer {
    /// Its next rows.
    Rows(SourceRows),
    /// Nothing, and why.
    Unavailable(Unavailable),
}

/// The next rows of one source, from the place the list left it at.
///
/// Newest first, every one of them after that place, and with **none left out** down to the last
/// one given: a row held back is a row the list never shows. To fill a page of `limit` rows an
/// answerer gives at least that many entries, or all it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRows {
    /// The rows.
    pub entries: Vec<SourceEntry>,
    /// Whether the answerer has further rows after the last entry.
    pub more: bool,
    /// How far the answerer can go in this source.
    pub reach: Reach,
    /// Who was read for them.
    pub by: AnsweredBy,
    /// How many messages the source holds, where the answerer knows without counting.
    pub total: Option<u64>,
    /// Messages with no arrival where every message has to have one, so that they stand nowhere
    /// in the list.
    pub unplaced: Vec<ProviderKey>,
}

/// One message of a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEntry {
    /// Its row.
    Row(Box<MailListRow>),
    /// One that could not be read, by where it stands: the list passes it, and names it.
    Unreadable(MailPosition),
}

impl SourceEntry {
    /// Where the message stands in the source.
    #[must_use]
    pub fn position(&self) -> MailPosition {
        match self {
            Self::Row(row) => row.position(),
            Self::Unreadable(position) => position.clone(),
        }
    }
}

/// How far an answerer can go in a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// To the end of the mailbox.
    Whole,
    /// To the end of a copy that holds everything from an instant on
    /// ([`SourceCoverage::EndsAt`]).
    Since {
        /// The instant.
        since: UtcDateTime,
        /// Who gives what is older.
        rest: Rest,
    },
    /// To just above a second in which more messages arrived than it reads
    /// ([`SourceCoverage::StopsAt`]).
    Above {
        /// The second, by its first instant.
        at: UtcDateTime,
        /// How many messages of one second it could read.
        bound: u32,
        /// Who gives that second and what is older: [`Rest::Elsewhere`] for a bound that was asked
        /// for, which a larger one replaces, and [`Rest::Nowhere`] for the server's own.
        rest: Rest,
    },
}

/// Puts the page `request` asks for together, from what each source of `query` answered after its
/// place in `walk`.
///
/// Pure, and the only place a page is made, so every answerer orders, cuts and continues a list
/// alike. The page stops short of the limit
///
/// - where a source ran out of entries but has more, and
/// - at the end of a source ([`Reach`]) whose [`Rest`] the list waits for,
///
/// since what that source has next may belong before the rows the others still have. After the page
/// every source that answered stands at the last row of it, whichever source gave that: the merge
/// has seen that none of them has anything unread above it. Of one that has more, and whose end the
/// page went past for want of anybody to give it, it has not, and that one stays at its end. A copy
/// whose rest is nowhere to be had has no more: it goes along.
///
/// A source with no answer counts as [`Unavailable::NotServed`].
#[must_use]
pub fn merge(
    query: &MailListQuery,
    request: &PageRequest,
    mut walk: Walk,
    answers: BTreeMap<MailSource, SourceAnswer>,
) -> QueryPage {
    let limit = usize::try_from(request.limit.get()).unwrap_or(usize::MAX);
    let mut unreadable = Vec::new();
    let mut coverage = BTreeMap::new();
    let mut open = opened(query, answers, &mut coverage, &mut unreadable);
    let total = total(&open, query);

    let mut rows = Vec::new();
    let mut given: Vec<(MailPosition, MailSource)> = Vec::new();
    // Every place the page went through, newest first.
    let mut passed: Vec<MailPosition> = Vec::new();
    let mut past_an_end = false;
    while rows.len() < limit && !open.iter().any(Open::ran_out) {
        let Some(Next { at, is_past_an_end }) = next(&open) else {
            break;
        };
        past_an_end |= is_past_an_end;
        let source = open[at].source.clone();
        let (position, entry) = open[at].take();
        // The same message in another mailbox of the account stands right here too: it is the row
        // being given, not one more.
        for other in &mut open {
            let same = matches!(&other.head, Some((head, _)) if *head == position);
            if same && other.source.account == source.account {
                other.take();
            }
        }
        match entry {
            SourceEntry::Row(row) if walk.has_given(&source, &row) => {}
            SourceEntry::Row(row) => {
                rows.push(*row);
                given.push((position.clone(), source));
            }
            SourceEntry::Unreadable(_) => unreadable.push((source, position.key.clone())),
        }
        passed.push(position);
    }

    let above = |lowest| given.iter().any(|row| row > lowest);
    let reaches_above =
        past_an_end || walk.is_behind(&open) || walk.lowest.as_ref().is_some_and(above);
    walk.lowest = walk.lowest.into_iter().chain(given).min();
    walk.pass(&open, &passed);
    let more = open.iter().any(Open::ran_out) || next(&open).is_some();
    let mut answered_by = BTreeMap::new();
    for source in open {
        coverage.insert(source.source.clone(), source.coverage());
        answered_by.insert(source.source, source.by);
    }
    let of_a_source: Vec<Onward> = coverage.values().map(|c| c.onward()).collect();
    let onward = [Onward::Later, Onward::Elsewhere]
        .into_iter()
        .find(|onward| of_a_source.contains(onward));
    let onward = if more || of_a_source.contains(&Onward::Here) {
        Onward::Here
    } else {
        onward.unwrap_or(Onward::Ended)
    };
    QueryPage {
        rows,
        next: (onward != Onward::Ended).then(|| walk.continuation(query.order, request)),
        onward,
        reaches_above,
        coverage,
        answered_by,
        total,
        unreadable,
    }
}

/// The sources that answered, each at its first entry. Why another did not goes to `coverage`.
fn opened(
    query: &MailListQuery,
    mut answers: BTreeMap<MailSource, SourceAnswer>,
    coverage: &mut BTreeMap<MailSource, SourceCoverage>,
    unreadable: &mut Vec<(MailSource, ProviderKey)>,
) -> Vec<Open> {
    let mut open = Vec::new();
    for source in &query.sources {
        let answer = answers.remove(source);
        match answer.unwrap_or(SourceAnswer::Unavailable(Unavailable::NotServed)) {
            SourceAnswer::Rows(rows) => {
                let unplaced = rows.unplaced.into_iter();
                unreadable.extend(unplaced.map(|key| (source.clone(), key)));
                let mut source = Open {
                    source: source.clone(),
                    head: None,
                    rest: rows.entries.into_iter(),
                    more: rows.more,
                    reach: rows.reach,
                    by: rows.by,
                    total: rows.total,
                };
                source.advance();
                open.push(source);
            }
            SourceAnswer::Unavailable(why) => {
                coverage.insert(source.clone(), SourceCoverage::Unavailable(why));
            }
        }
    }
    open
}

/// The list's next entry.
struct Next {
    /// Which source has it.
    at: usize,
    /// Whether it is older than the end of a source with more that nobody gives.
    is_past_an_end: bool,
}

/// `None` when no source has an entry, or when the next is past an end the list waits at.
fn next(open: &[Open]) -> Option<Next> {
    let at = (0..open.len())
        .filter(|&at| open[at].head.is_some())
        .max_by(|&a, &b| open[a].standing().cmp(&open[b].standing()))?;
    let (position, _) = open[at].standing()?;
    let mut is_past_an_end = false;
    // Undated mail is older than any end.
    let passed = open.iter().filter_map(Open::end);
    for end in passed.filter(|end| position.date < Some(end.at)) {
        if end.is_awaited {
            return None;
        }
        is_past_an_end = true;
    }
    Some(Next { at, is_past_an_end })
}

impl Walk {
    /// Whether one of `open` is to be read from above where the list has read another mailbox of
    /// its account to. A message may have been moved between the two since, and then the page can
    /// give it again or not at all, whatever rows it has.
    fn is_behind(&self, open: &[Open]) -> bool {
        open.iter().any(|Open { source, .. }| {
            let place = self.after(source);
            let account = self
                .after
                .iter()
                .filter(|(other, _)| other.account == source.account);
            account
                .filter_map(|(_, other)| other.as_ref())
                .any(|other| place.is_none_or(|place| place > other))
        })
    }

    /// Whether an earlier page gave `row`, now read from `source`, through another mailbox of the
    /// account it is filed in: one the list has read past where the row stands. That happens only
    /// where `source` is behind ([`is_behind`](Self::is_behind)). It is taken from where the row is
    /// filed now, so it is wrong where that mailbox did not have it when it was read
    /// ([`QueryPage::reaches_above`]).
    fn has_given(&self, source: &MailSource, row: &MailListRow) -> bool {
        let position = row.position();
        let elsewhere = row.mailboxes.iter().filter(|id| **id != source.mailbox);
        elsewhere
            .map(|mailbox| MailSource::new(source.account.clone(), mailbox.clone()))
            .any(|other| self.after(&other).is_some_and(|place| position >= *place))
    }

    /// Moves each source of `open` on to the last place in `passed`, never back and never past its
    /// own [`end`](Open::end).
    ///
    /// Another account may have an entry at that very place, still to be given: an account with
    /// one moves to the place before it. All mailboxes of an account move together, so a message
    /// moved between them is above the place of each or below that of each.
    fn pass(&mut self, open: &[Open], passed: &[MailPosition]) {
        for source in open {
            let of_account = open
                .iter()
                .filter(|other| other.source.account == source.source.account);
            let unread = of_account
                .filter_map(|other| Some(&other.head.as_ref()?.0))
                .max();
            let end = source.end().map(|end| end.at);
            let mut passed = passed.iter().rev();
            let place = passed.find(|place| Some(*place) > unread && place.date >= end);
            let held = self.after.entry(source.source.clone()).or_default();
            if let Some(place) = place
                && held.as_ref().is_none_or(|held| place < held)
            {
                *held = Some(place.clone());
            }
        }
    }
}

/// The sum of the sources' own numbers, where it is the list's.
fn total(open: &[Open], query: &MailListQuery) -> Option<u64> {
    let accounts: BTreeSet<_> = query.sources.iter().map(|s| &s.account).collect();
    if open.len() != query.sources.len() || accounts.len() != open.len() {
        return None;
    }
    open.iter()
        .try_fold(0_u64, |sum, source| sum.checked_add(source.total?))
}

/// A source that answered, being read into the page.
struct Open {
    source: MailSource,
    head: Option<(MailPosition, SourceEntry)>,
    rest: IntoIter<SourceEntry>,
    more: bool,
    reach: Reach,
    by: AnsweredBy,
    total: Option<u64>,
}

/// Where a source ends that has more than can be given of it now.
struct End {
    /// The oldest instant the source is known down to.
    at: UtcDateTime,
    /// Whether the list waits there.
    is_awaited: bool,
}

impl Open {
    fn advance(&mut self) {
        self.head = self.rest.next().map(|entry| (entry.position(), entry));
    }

    fn take(&mut self) -> (MailPosition, SourceEntry) {
        let head = self
            .head
            .take()
            .expect("only a source with a head is taken");
        self.advance();
        head
    }

    fn standing(&self) -> Option<(&MailPosition, &MailSource)> {
        let (position, _) = self.head.as_ref()?;
        Some((position, &self.source))
    }

    /// Whether nothing says what this source has next, although it has something.
    fn ran_out(&self) -> bool {
        self.head.is_none() && self.more
    }

    /// Its end, once everything there is to give of it has been read. A copy has none where nobody
    /// has the older mail: it is all there is.
    fn end(&self) -> Option<End> {
        let (at, rest) = match self.reach {
            _ if self.has_more() => return None,
            Reach::Whole
            | Reach::Since {
                rest: Rest::Nowhere,
                ..
            } => return None,
            Reach::Since { since, rest } => (since, rest),
            Reach::Above { at, rest, .. } => (at.checked_add(SECOND).unwrap_or(at), rest),
        };
        Some(End {
            at,
            is_awaited: rest.is_awaited(),
        })
    }

    fn has_more(&self) -> bool {
        self.head.is_some() || self.more
    }

    fn coverage(&self) -> SourceCoverage {
        match self.reach {
            Reach::Whole => SourceCoverage::Whole,
            Reach::Since { since, rest } => SourceCoverage::EndsAt {
                since,
                reached: !self.has_more(),
                rest,
            },
            // What lies above the second is still to be given, and that much is there.
            Reach::Above { .. } if self.has_more() => SourceCoverage::Whole,
            Reach::Above { at, bound, rest } => SourceCoverage::StopsAt { at, bound, rest },
        }
    }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
