//! When a pass may say that it knows every message a folder holds: the one place that decides it.
//!
//! A host removes what such a pass leaves out, and no later pass tells of it again. A server that
//! leaves a message out of an answer says `OK` like any other, so no answer is taken for whole by
//! its own shape. **The messages listed are counted against the folder itself**
//! ([`Connection::count`]): it is opened again after the listing, under the same `UIDVALIDITY`, and
//! what was listed must number its `EXISTS`, with nothing expunged in between.
//!
//! - **The whole folder**: the UIDs listed below that open's `UIDNEXT`.
//! - **A part of it**, a sync-depth window's or a band's: the UIDs in it, and those outside it by
//!   UID or by date, which a second search names or counts ([`DatedSearch::outside`]). A message
//!   without a date the server can read is in neither, so where there is one the dates decide.
//! - **An empty folder** states `EXISTS` as 0.
//!
//! What was counted short is counted once more, by each message's own date where a search was short
//! ([`crate::transport_dates`]), and once more again where the folder moved meanwhile. A listing
//! that is still short has no [`Proof`], and without one a pass ends additively: nothing is
//! removed, and its cursor has the next pass list the folder.
//!
//! [`Proof`] has no other constructor than the two here, and each way to end a pass conclusively
//! takes one: [`Proof::last_chunk`] and [`Proof::settled`].

use std::collections::BTreeSet;

use engine_core::{ids::ProviderKey, mail::Message, sync::SyncState};
use engine_provider::EmailChunk;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension,
    cursor::MailboxCursor,
    error::{ImapError, ImapResult},
    transport::Connection,
    transport_search::DatedSearch,
};

/// The most messages whose dates a [`Effort::Light`] listing reads: ten commands under a
/// `MESSAGELIMIT` of 1000.
const LIGHT_DATES: u32 = 10_000;

/// That a pass knows every message its folder holds, or everything that changed since one that did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Proof(());

impl Proof {
    /// The one proof without a count: a QRESYNC delta from a cursor whose own pass had a proof,
    /// that listed nothing. The server said what changed and what vanished since, every line of it
    /// was read, and every UID given out since gave its message.
    pub(crate) fn of_changes(
        reconciled: bool,
        vanished_whole: bool,
        every_arrival_read: bool,
    ) -> Option<Self> {
        (reconciled && vanished_whole && every_arrival_read).then_some(Self(()))
    }

    /// `cursor` as this pass leaves it: later passes build on it without listing the folder.
    pub(crate) fn settled(self, cursor: MailboxCursor) -> MailboxCursor {
        let Self(()) = self;
        MailboxCursor {
            reconciled: true,
            lost: false,
            ..cursor
        }
    }

    /// The last chunk of a pass that removes what it did not find `present`.
    pub(crate) fn last_chunk(
        self,
        changed: Vec<Message>,
        present: Vec<ProviderKey>,
        total: Option<usize>,
        cursor: SyncState,
    ) -> EmailChunk {
        let Self(()) = self;
        EmailChunk::reconcile_last(changed, present, total, cursor)
    }
}

/// The messages a search named.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) uids: BTreeSet<u32>,
    /// That these are all of them. Without it the server may hold others, and what `uids` leaves
    /// out may be one.
    pub(crate) proof: Option<Proof>,
}

/// What an open said of how many messages there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    exists: Option<u32>,
    /// `UIDNEXT`, or one past the highest UID where the server does not state it.
    uid_next: Option<u32>,
}

impl Extent {
    /// Whether nothing of `self` was expunged by `later`. Each arrival takes a UID and adds one to
    /// `EXISTS`, and each expunge takes one off, so the two grew by the same number only where
    /// nothing went. UIDs passed over look like an expunge, which has it counted again.
    fn only_grew_into(self, later: Self) -> bool {
        let (Some(before), Some(first), Some(now), Some(next)) =
            (self.exists, self.uid_next, later.exists, later.uid_next)
        else {
            return false;
        };
        next >= first && now.checked_sub(before) == Some(next - first)
    }
}

/// What a count showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Counted {
    Whole(Proof),
    /// Fewer than the folder holds, or it does not say how many. Something was expunged or arrived
    /// meanwhile, which may be why.
    Moved,
    /// The same, with nothing to explain it.
    Short,
}

/// How much a listing may cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effort {
    Full,
    /// For a folder that has not changed since it could not be counted: the dates are read only of
    /// one of at most [`LIGHT_DATES`] messages.
    Light,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// What the open mailbox stated when it was opened last.
    pub(crate) async fn extent(&mut self) -> ImapResult<Extent> {
        let uid_next = self.known_uid_next().await?;
        let exists = self.selected.as_ref().and_then(|open| open.exists);
        Ok(Extent { exists, uid_next })
    }

    /// Opens the mailbox again and counts `listed`, read since it stood at `before`, against what
    /// it holds now, with the `outside` messages that a listing of a part leaves out. See the
    /// module docs.
    ///
    /// Nothing expunged since `before` means that every message counted is still there, so none
    /// can make up for one that was left out.
    ///
    /// # Errors
    ///
    /// Those of [`reopen`](Self::reopen).
    pub(crate) async fn count(
        &mut self,
        before: Extent,
        listed: &BTreeSet<u32>,
        outside: usize,
    ) -> ImapResult<Counted> {
        self.reopen().await?;
        let now = self.extent().await?;
        let whole = match (now.exists, now.uid_next) {
            (Some(0), _) => true,
            (Some(exists), Some(uid_next)) => {
                let named = listed.range(..uid_next).count() + outside;
                before.only_grew_into(now) && usize::try_from(exists).is_ok_and(|n| n == named)
            }
            _ => false,
        };
        Ok(if whole {
            Counted::Whole(Proof(()))
        } else if before == now {
            Counted::Short
        } else {
            Counted::Moved
        })
    }

    /// The messages of the open mailbox that `search` names, counted ([`count`](Self::count)).
    ///
    /// A search the server refuses, cuts off or answers with a part nobody can read is a short one.
    ///
    /// # Errors
    ///
    /// Those of the commands, but for a refusal.
    pub(crate) async fn list_counted(
        &mut self,
        search: DatedSearch<'_>,
        effort: Effort,
    ) -> ImapResult<Listing> {
        // Every message named in any round: more than there are is no harm, since a listing
        // without a proof removes nothing.
        let mut found = BTreeSet::new();
        let mut by_date = search.is_narrow() && self.exceeds_message_limit();
        let mut moved = false;
        loop {
            let before = self.extent().await?;
            let (uids, counted) = if before.exists == Some(0) {
                let none = BTreeSet::new();
                let counted = self.count(before, &none, 0).await?;
                (none, counted)
            } else if by_date {
                if effort == Effort::Light && before.exists.is_none_or(|n| n > LIGHT_DATES) {
                    break;
                }
                let Some(dates) = self.uid_search_by_date(search).await? else {
                    break;
                };
                let counted = self.count(before, &dates.dated, 0).await?;
                (dates.named, counted)
            } else if let Some((inside, outside)) = self.both_sides(search, before).await? {
                let counted = self.count(before, &inside, outside).await?;
                (inside, counted)
            } else {
                (BTreeSet::new(), Counted::Short)
            };
            match counted {
                Counted::Whole(proof) => {
                    return Ok(Listing {
                        uids,
                        proof: Some(proof),
                    });
                }
                Counted::Moved if !moved => moved = true,
                _ if !by_date => by_date = true,
                _ => {
                    found.extend(uids);
                    break;
                }
            }
            found.extend(uids);
        }
        Ok(Listing {
            uids: found,
            proof: None,
        })
    }

    /// The messages `search` names, and how many there are besides. `None` where the server does
    /// not answer one of the two, or is seen to cut it.
    async fn both_sides(
        &mut self,
        search: DatedSearch<'_>,
        before: Extent,
    ) -> ImapResult<Option<(BTreeSet<u32>, usize)>> {
        let Some(inside) = self.named_by(&search.criteria()).await? else {
            return Ok(None);
        };
        if search.is_everything() {
            return Ok(Some((inside, 0)));
        }
        let opposite = search.outside();
        // A server that does not state `UIDNEXT` leaves it to the UIDs, and a number has none.
        let stated = self.selected.as_ref().is_some_and(|open| open.states_next);
        if stated
            && self.negotiated.has(Extension::Esearch)
            && let Some(outside) = self.count_matches(&opposite).await?
        {
            return Ok(Some((inside, outside)));
        }
        // One that is bound to be cut is not asked for.
        let expected = before
            .exists
            .and_then(|exists| usize::try_from(exists).ok())
            .map_or(0, |exists| exists.saturating_sub(inside.len()));
        if self
            .negotiated
            .message_limit()
            .is_some_and(|limit| expected >= limit)
        {
            return Ok(None);
        }
        let outside = self.named_by(&opposite).await?;
        Ok(outside.map(|outside| {
            let others = outside.difference(&inside).count();
            (inside, others)
        }))
    }

    /// What one search named. `None` for an answer that shows itself not to be all.
    async fn named_by(&mut self, criteria: &str) -> ImapResult<Option<BTreeSet<u32>>> {
        let limit = self.negotiated.message_limit();
        match self.ask_search(criteria).await {
            Ok(answer) => {
                let cut = answer.cut || limit.is_some_and(|limit| answer.found.uids.len() >= limit);
                Ok((answer.found.whole && !cut).then(|| answer.found.uids.into_iter().collect()))
            }
            Err(ImapError::No(_) | ImapError::Bad(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
#[path = "whole_tests.rs"]
mod tests;
