//! A paged list of mail, answered from the store and the accounts' servers together.

use core::num::NonZeroU32;
use std::collections::{BTreeMap, BTreeSet};

use engine_core::time::UtcDateTime;
use engine_provider::{Account, ListStart, TieBound, ask_servers, mail_queries_of};
use engine_search::{
    AnsweredBy, MailListQuery, MailSource, PageRequest, QueryPage, Reach, Rest, SourceAnswer,
    SourceRows, Unavailable, Walk, merge,
};
use engine_store::{HeldMail, MailAfter};

use super::query_reads::{answer, held};
use crate::{ApiError, Engine};

/// The most messages of one second that are asked for, to put them in order. The list goes on
/// without the mail of a mailbox from a fuller second down, so this is above what a server gives at
/// once, as a rule.
const TIES: TieBound = TieBound(NonZeroU32::new(1_000).unwrap());

impl Engine {
    /// The page of `query` that `request` asks for, from this device and from the servers of
    /// `accounts`, the ones the host is connected to: how a host with a store reads a list from
    /// its first page to its last. The next page is asked for by [`QueryPage::next`], as
    /// [`QueryPage::onward`] says: now, later or not at all.
    ///
    /// Each mailbox is read from the store down to where its copy ends, and from there on from the
    /// account's server, if that answers lists. Every page is one merge of all of them, so a row
    /// has its place whoever gives it. **Only JMAP answers lists from a server today**: of any
    /// other account the list shows what is on this device, in its place between the others' mail.
    ///
    /// [`QueryPage::coverage`] says for each mailbox how far this reaches, and
    /// [`QueryPage::answered_by`] who was read:
    ///
    /// - The mail the store holds to a date and no server lists ends at that date
    ///   ([`EndsAt`](crate::SourceCoverage::EndsAt) with [`Rest::Nowhere`]). The others go on.
    /// - **A server that cannot be reached is waited for.** The page ends where the store's copy of
    ///   that account does, for every mailbox, and the next one is for later. What the device can
    ///   list without it is given. Only one that refuses for good
    ///   ([`Permanent`](engine_core::error::FailureClass::Permanent)) is not waited for: the others
    ///   go on, and the page is flagged ([`QueryPage::reaches_above`]).
    /// - A second with more messages than the server gives at once ends that mailbox above it
    ///   ([`StopsAt`](crate::SourceCoverage::StopsAt)). The others go on, flagged.
    /// - A mailbox no sync has finished is read from the server alone, and is
    ///   [`Unavailable`](crate::SourceCoverage::Unavailable) where there is none. The others do not
    ///   wait for it.
    ///
    /// `accounts` is every account of the host's that has a server which answers lists, reachable
    /// or not. One that is left out counts as having none, and the list then has no more of its
    /// mail than this device. For one that could not be connected, give a
    /// [`NotConnected`](crate::NotConnected).
    ///
    /// A page the store can answer whole asks no server. Any other takes one request of each
    /// account whose copy has no more for it, whatever number of its mailboxes that is, and one
    /// more where the page ends inside a second. Only an account with more such mailboxes than its
    /// server takes calls for in one request is asked in several.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Continuation`] when the request's continuation belongs to another list,
    /// before anything is read, and [`ApiError::Store`] on a backend failure. A server's failure is
    /// in the coverage.
    pub async fn list_mail(
        &self,
        accounts: &[&dyn Account],
        query: &MailListQuery,
        request: &PageRequest,
    ) -> Result<QueryPage, ApiError> {
        list(&self.store, accounts, query, request, TIES).await
    }
}

/// The page of `query` that `request` asks for, from `store` and the servers of `accounts`.
async fn list<S: MailAfter>(
    store: &S,
    accounts: &[&dyn Account],
    query: &MailListQuery,
    request: &PageRequest,
    ties: TieBound,
) -> Result<QueryPage, ApiError> {
    let walk = Walk::resume(query, request)?;
    let mut answers = BTreeMap::new();
    // Where a server is to go on, and whether a page can do without it.
    let mut starts = BTreeMap::new();
    let mut can_do_without = true;
    let held = held(store, query, &walk, request).await?;
    for (source, held) in query.sources.iter().zip(held) {
        let is_served = mail_queries_of(accounts, &source.account).is_some();
        if is_served {
            match held {
                HeldMail::Held {
                    more: false,
                    since: Some(since),
                    ..
                } => {
                    starts.insert(source.clone(), below(since, &walk, source));
                }
                HeldMail::Held { .. } => {}
                HeldMail::NotHeld | HeldMail::NoSuchMailbox => {
                    starts.insert(source.clone(), ListStart::from(walk.after(source)));
                    can_do_without = false;
                }
            }
        }
        let rest = if is_served { Rest::Here } else { Rest::Nowhere };
        answers.insert(source.clone(), answer(held, rest));
    }
    if starts.is_empty() {
        return Ok(merge(query, request, walk, answers));
    }
    if can_do_without {
        let page = merge(query, request, walk.clone(), answers.clone());
        if u32::try_from(page.rows.len()).is_ok_and(|rows| rows == request.limit.get()) {
            return Ok(page);
        }
    }
    let copies = starts.iter();
    let copies: BTreeSet<MailSource> = copies
        .filter(|(_, start)| matches!(start, ListStart::Before(_)))
        .map(|(source, _)| source.clone())
        .collect();
    for (source, served) in ask_servers(accounts, starts, request, ties).await {
        let held = answers.remove(&source);
        let held = held.expect("only a source of the query is asked for");
        let by = if copies.contains(&source) {
            AnsweredBy::Both
        } else {
            AnsweredBy::Server
        };
        answers.insert(source, joined(held, served, by));
    }
    Ok(merge(query, request, walk, answers))
}

/// Where the server goes on with `source`, of which the store holds everything from `since` on: at
/// the place the list has reached, or below the copy where it has not come to its end. The store
/// has the whole of the instant it ends at, however many messages arrived in that.
fn below(since: UtcDateTime, walk: &Walk, source: &MailSource) -> ListStart {
    match walk.after(source) {
        Some(place) if place.date < Some(since) => ListStart::After(place.clone()),
        _ => ListStart::Before(since),
    }
}

/// What the store and then the server gave of one mailbox, which `by` answered for where the server
/// did.
fn joined(held: SourceAnswer, served: SourceAnswer, by: AnsweredBy) -> SourceAnswer {
    let served = match served {
        SourceAnswer::Rows(rows) => Ok(rows),
        SourceAnswer::Unavailable(why) => Err(why),
    };
    match (held, served) {
        (SourceAnswer::Rows(held), Ok(served)) => SourceAnswer::Rows(SourceRows {
            by,
            entries: held.entries.into_iter().chain(served.entries).collect(),
            reach: as_far_as_it_goes(served.reach),
            ..served
        }),
        (SourceAnswer::Unavailable(_), Ok(served)) => SourceAnswer::Rows(SourceRows {
            reach: as_far_as_it_goes(served.reach),
            ..served
        }),
        (SourceAnswer::Rows(held), Err(why)) => SourceAnswer::Rows(SourceRows {
            reach: match (held.reach, why) {
                (Reach::Since { since, .. }, Unavailable::Failed { class, retry_after }) => {
                    let rest = Rest::Failed { class, retry_after };
                    Reach::Since { since, rest }
                }
                // The server has no such mailbox, which the next sync will say as well.
                (Reach::Since { since, .. }, _) => Reach::Since {
                    since,
                    rest: Rest::Nowhere,
                },
                (reach, _) => reach,
            },
            ..held
        }),
        (SourceAnswer::Unavailable(_), Err(why)) => SourceAnswer::Unavailable(why),
    }
}

/// No larger bound is asked with than this module's own, so what is over it is nobody's to give.
fn as_far_as_it_goes(reach: Reach) -> Reach {
    match reach {
        Reach::Above { at, bound, .. } => Reach::Above {
            at,
            bound,
            rest: Rest::Nowhere,
        },
        reach => reach,
    }
}

#[cfg(test)]
#[path = "list_mail_tests.rs"]
mod tests;
