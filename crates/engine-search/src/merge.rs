//! One page out of what each source answered.

use core::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    vec::IntoIter,
};

use engine_core::{
    ids::ProviderKey,
    mail::{ListStart, MailListRow, MailPosition},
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
/// - where a source ran out of entries but has more,
/// - at the end of a source ([`Reach`]) whose [`Rest`] the list waits for, and
/// - at the place of a source that has been read and now gives nothing, because of a failure that
///   passes by itself, unless the list is past that place already,
///
/// since what that source has next may belong before the rows the others still have. After the page
/// every source that answered stands at the last row of it, whichever source gave that: the merge
/// has seen that none of them has anything unread above it. One whose end the page went past, for
/// want of anybody to give the rest, stays at that end: should somebody have the rest on a later
/// page, it is read from there.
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
    let (mut open, silent) = opened(query, &walk, answers, &mut coverage, &mut unreadable);
    let total = total(&open, query);

    let before = walk.lowest.clone().map(|(lowest, _)| lowest);
    let next = |open: &[Open]| next(open, &silent, before.as_ref());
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
    let onward = [Onward::Later, Onward::Elsewhere, Onward::Blocked]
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

/// The sources that answered, each at its first entry, and the ends, at their places, of those the
/// list has read and whose server failed now. Why one did not answer goes to `coverage`.
fn opened(
    query: &MailListQuery,
    walk: &Walk,
    mut answers: BTreeMap<MailSource, SourceAnswer>,
    coverage: &mut BTreeMap<MailSource, SourceCoverage>,
    unreadable: &mut Vec<(MailSource, ProviderKey)>,
) -> (Vec<Open>, Vec<End>) {
    let (mut open, mut silent) = (Vec::new(), Vec::new());
    for source in &query.sources {
        let answer = answers.remove(source);
        match answer.unwrap_or(SourceAnswer::Unavailable(Unavailable::NotServed)) {
            SourceAnswer::Rows(rows) => {
                let unplaced = rows.unplaced.into_iter();
                unreadable.extend(unplaced.map(|key| (source.clone(), key)));
                let mut source = Open {
                    source: source.clone(),
                    start: walk.start(source).clone(),
                    is_empty: rows.entries.is_empty(),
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
                let start = walk.start(source);
                if let Unavailable::Failed { class, retry_after } = why
                    && *start != ListStart::Top
                {
                    silent.push(End {
                        below: start.clone(),
                        rest: Rest::Failed { class, retry_after },
                        is_a_copys: false,
                    });
                }
                coverage.insert(source.clone(), SourceCoverage::Unavailable(why));
            }
        }
    }
    (open, silent)
}

/// The list's next entry.
struct Next {
    /// Which source has it.
    at: usize,
    /// Whether it is older than the end of a source with more that nobody gives.
    is_past_an_end: bool,
}

/// `None` when no source has an entry, or when the next is past an end the list waits at, of one of
/// `open` or of the `silent`. Earlier pages gave rows down to `lowest`.
fn next(open: &[Open], silent: &[End], lowest: Option<&MailPosition>) -> Option<Next> {
    let at = (0..open.len())
        .filter(|&at| open[at].head.is_some())
        .max_by(|&a, &b| open[a].standing().cmp(&open[b].standing()))?;
    let (position, _) = open[at].standing()?;
    let is_passed = |end: &End| end.below.admits(position);
    let ends = open.iter().filter_map(Open::end);
    let ends = ends.filter(is_passed).map(|end| end.beyond(lowest));
    let silent = silent.iter().filter(|end| is_passed(end));
    let mut is_past_an_end = false;
    for beyond in ends.chain(silent.map(|end| end.beyond(lowest))) {
        match beyond {
            Beyond::Awaited => return None,
            Beyond::Withheld => is_past_an_end = true,
            Beyond::Nothing => {}
        }
    }
    Some(Next { at, is_past_an_end })
}

impl Walk {
    /// Whether one of `open` is to be read from above where the list has read another mailbox of
    /// its account to. A message may have been moved between the two since, and then the page can
    /// give it again or not at all, whatever rows it has. One that has nothing more than when the
    /// list went on without it is not read at all.
    fn is_behind(&self, open: &[Open]) -> bool {
        open.iter().filter(|open| !open.is_still_at_its_end()).any(
            |Open { source, start, .. }| {
                let mut others = self.starts.iter();
                others
                    .any(|(other, place)| other.account == source.account && start.is_above(place))
            },
        )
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
            .any(|other| !self.start(&other).admits(&position))
    }

    /// Moves each source of `open` on to the last place in `passed`, never back, and to its own
    /// [`end`](Open::end) where that is above the place.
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
            let mut passed = passed.iter().rev();
            let Some(place) = passed.find(|place| Some(*place) > unread) else {
                continue;
            };
            let start = match source.end() {
                Some(end) if end.below.admits(place) => end.below,
                _ => ListStart::After(place.clone()),
            };
            if self.start(&source.source).is_above(&start) {
                self.starts.insert(source.source.clone(), start);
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
    /// Where the list left it.
    start: ListStart,
    /// Whether it has nothing from there on.
    is_empty: bool,
    head: Option<(MailPosition, SourceEntry)>,
    rest: IntoIter<SourceEntry>,
    more: bool,
    reach: Reach,
    by: AnsweredBy,
    total: Option<u64>,
}

/// Where a source ends that may have more than can be given of it now.
struct End {
    /// Where that begins.
    below: ListStart,
    /// Who has it.
    rest: Rest,
    /// Whether it is the end of a copy.
    is_a_copys: bool,
}

/// What a list does at the end of a source.
#[derive(Clone, Copy)]
enum Beyond {
    /// It waits for whoever has the rest.
    Awaited,
    /// It goes on, flagged: a server has the rest and does not give it.
    Withheld,
    /// It goes on: nobody has the rest.
    Nothing,
}

impl End {
    /// What a list does here whose earlier pages gave rows down to `lowest`. Where that is past
    /// this end already, the rest is out of its place whenever it comes, so a failure is not waited
    /// for.
    fn beyond(&self, lowest: Option<&MailPosition>) -> Beyond {
        let is_passed = lowest.is_some_and(|lowest| self.below.admits(lowest));
        match self.rest {
            Rest::Nowhere if self.is_a_copys => Beyond::Nothing,
            Rest::Failed { .. } if is_passed => Beyond::Withheld,
            rest if rest.is_awaited() => Beyond::Awaited,
            _ => Beyond::Withheld,
        }
    }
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

    /// Its end, once everything there is to give of it has been read. Never above where the list
    /// has read it to: a server may have been read below the copy, or the copy cut back since.
    fn end(&self) -> Option<End> {
        let (below, rest) = match self.reach {
            _ if self.has_more() => return None,
            Reach::Whole => return None,
            Reach::Since { since, rest } => (since, rest),
            Reach::Above { at, rest, .. } => (at.checked_add(SECOND).unwrap_or(at), rest),
        };
        let below = ListStart::Before(below);
        let is_read_further = below.is_above(&self.start);
        Some(End {
            below: if is_read_further {
                self.start.clone()
            } else {
                below
            },
            rest,
            is_a_copys: matches!(self.reach, Reach::Since { .. }),
        })
    }

    /// Whether the list went on without the rest of this source, and nobody has any of that yet.
    fn is_still_at_its_end(&self) -> bool {
        let nobody = |end: End| {
            matches!(end.beyond(None), Beyond::Nothing) && !self.start.is_above(&end.below)
        };
        self.is_empty && self.end().is_some_and(nobody)
    }

    /// The oldest instant earlier pages have read everything from. None where the list is among
    /// undated mail, which no instant is older than. At the instant of a place itself there may be
    /// more messages, by lower keys.
    fn read_from(&self) -> Option<UtcDateTime> {
        match &self.start {
            ListStart::Top => None,
            ListStart::Before(end) => Some(*end),
            ListStart::After(place) => place.date?.checked_add(Duration::from_nanos(1)),
        }
    }

    fn has_more(&self) -> bool {
        self.head.is_some() || self.more
    }

    fn coverage(&self) -> SourceCoverage {
        match self.reach {
            Reach::Whole => SourceCoverage::Whole,
            Reach::Since { since, rest } => SourceCoverage::EndsAt {
                // The list keeps what it has read of a copy that has been cut back since.
                since: since.min(self.read_from().unwrap_or(since)),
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
