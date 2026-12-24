//! One page out of what each source answered.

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
    page::{MailListQuery, MailSource, PageRequest, QueryPage, SourceCoverage, Unavailable},
};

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
    /// To the end of a copy that holds everything from this instant on.
    Since(UtcDateTime),
    /// To just above a second in which more messages arrived than it reads
    /// ([`SourceCoverage::StopsAt`]).
    Above {
        /// The second, by its first instant.
        at: UtcDateTime,
        /// How many messages of one second it could read.
        bound: u32,
    },
}

/// Puts the page `request` asks for together, from what each source of `query` answered after its
/// place in `walk`.
///
/// Pure, and the only place a page is made, so every answerer orders, cuts and continues a list
/// alike. The page stops short of the limit where a source ran out of entries but has more: what
/// it has next may belong before the rows the others still have.
///
/// A source with no answer counts as [`Unavailable::NotServed`].
#[must_use]
pub fn merge(
    query: &MailListQuery,
    request: &PageRequest,
    mut walk: Walk,
    mut answers: BTreeMap<MailSource, SourceAnswer>,
) -> QueryPage {
    let limit = usize::try_from(request.limit.get()).unwrap_or(usize::MAX);
    let mut unreadable = Vec::new();
    let mut coverage = BTreeMap::new();
    let mut open: Vec<Open> = Vec::new();
    for source in &query.sources {
        match answers.remove(source) {
            Some(SourceAnswer::Rows(rows)) => {
                let unplaced = rows.unplaced.into_iter();
                unreadable.extend(unplaced.map(|key| (source.clone(), key)));
                open.push(Open {
                    source: source.clone(),
                    head: None,
                    rest: rows.entries.into_iter(),
                    more: rows.more,
                    reach: rows.reach,
                    total: rows.total,
                });
            }
            Some(SourceAnswer::Unavailable(why)) => {
                coverage.insert(source.clone(), SourceCoverage::Unavailable(why));
            }
            None => {
                let why = SourceCoverage::Unavailable(Unavailable::NotServed);
                coverage.insert(source.clone(), why);
            }
        }
    }
    let total = total(&open, query);
    for source in &mut open {
        source.advance();
    }

    let mut rows = Vec::new();
    let mut given: Vec<(MailPosition, MailSource)> = Vec::new();
    while rows.len() < limit && !open.iter().any(Open::ran_out) {
        let Some(at) = (0..open.len())
            .filter(|&at| open[at].head.is_some())
            .max_by(|&a, &b| open[a].standing().cmp(&open[b].standing()))
        else {
            break;
        };
        let source = open[at].source.clone();
        let (position, entry) = open[at].take();
        // The same message in another mailbox of the account stands right here too: it is the row
        // being given, not one more.
        for other in &mut open {
            let same = matches!(&other.head, Some((head, _)) if *head == position);
            if same && other.source.account == source.account {
                walk.after
                    .insert(other.source.clone(), Some(position.clone()));
                other.take();
            }
        }
        walk.after.insert(source.clone(), Some(position.clone()));
        match entry {
            SourceEntry::Row(row) => {
                rows.push(*row);
                given.push((position, source));
            }
            SourceEntry::Unreadable(_) => unreadable.push((source, position.key)),
        }
    }

    let reaches_above = match (&walk.lowest, given.iter().max()) {
        (Some(lowest), Some(highest)) => highest > lowest,
        _ => false,
    };
    walk.lowest = walk.lowest.into_iter().chain(given).min();
    let more = open.iter().any(Open::has_more);
    for source in open {
        coverage.insert(source.source.clone(), source.coverage());
    }
    let ended = !more
        && coverage
            .values()
            .all(|coverage| matches!(coverage, SourceCoverage::Whole));
    QueryPage {
        rows,
        next: (!ended).then(|| walk.continuation(query.order, request)),
        more,
        reaches_above,
        coverage,
        total,
        unreadable,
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
    total: Option<u64>,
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

    fn has_more(&self) -> bool {
        self.head.is_some() || self.more
    }

    fn coverage(&self) -> SourceCoverage {
        match self.reach {
            Reach::Whole => SourceCoverage::Whole,
            Reach::Since(since) => SourceCoverage::EndsAt {
                since,
                reached: !self.has_more(),
            },
            // What lies above the second is still to be given, and that much is there.
            Reach::Above { .. } if self.has_more() => SourceCoverage::Whole,
            Reach::Above { at, bound } => SourceCoverage::StopsAt { at, bound },
        }
    }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
