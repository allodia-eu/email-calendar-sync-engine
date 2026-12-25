//! When a pass may say that it knows every message a folder holds: the one place that decides it.
//!
//! A host removes what such a pass leaves out, and no later pass tells of it again. A server that
//! leaves a message out of an answer says `OK` like any other, so no answer is taken for whole by
//! its own shape. **The messages found are counted against the folder itself**
//! ([`Connection::count`]): it is opened again afterwards, and where its `UIDVALIDITY`, `UIDNEXT`
//! and `EXISTS` are what they were, the messages found must number its `EXISTS`.
//!
//! - **The whole folder**: the messages read, or else those a search names.
//! - **A part of it**, a sync-depth window's or a band's: the messages in it and those outside it,
//!   which a second search counts ([`DatedSearch::outside`]). Above a message limit a search may be
//!   cut, so there each message's own date decides ([`crate::transport_dates`]).
//!
//! Where the number is another, or the folder moved, there is no [`Proof`], and without one a pass
//! ends additively: nothing is removed, and the next pass lists the folder. A pass whose first
//! count gave none lists the folder at its end, once ([`Connection::held`]).
//!
//! [`Proof`] has no other constructor than the two here, and each way to end a pass conclusively
//! takes one: [`Proof::last_chunk`] and [`Proof::settled`].

use std::collections::BTreeSet;

use engine_core::{ids::ProviderKey, mail::Message, sync::SyncState};
use engine_provider::EmailChunk;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    capability::Extension, cursor::MailboxCursor, error::ImapResult, transport::Connection,
    transport_search::DatedSearch,
};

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

/// The messages a folder, or a part of it, was found to hold.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) uids: BTreeSet<u32>,
    /// That these are all of them. Without it the server may hold others.
    pub(crate) proof: Option<Proof>,
}

/// What an open said of how many messages there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    exists: Option<u32>,
    /// `UIDNEXT`, or one past the highest UID where the server does not state it.
    uid_next: Option<u32>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// What the open mailbox stated when it was opened last.
    pub(crate) async fn extent(&mut self) -> ImapResult<Extent> {
        let uid_next = self.known_uid_next().await?;
        let exists = self.selected.as_ref().and_then(|open| open.exists);
        Ok(Extent { exists, uid_next })
    }

    /// The proof that `found` messages, read since the mailbox stood at `before`, are all it holds.
    /// See the module docs. An arrival takes a UID, so where `UIDNEXT` and `EXISTS` both stand
    /// nothing went either.
    ///
    /// # Errors
    ///
    /// Those of [`reopen`](Self::reopen).
    pub(crate) async fn count(
        &mut self,
        before: Extent,
        found: usize,
    ) -> ImapResult<Option<Proof>> {
        self.reopen().await?;
        let stands = before.uid_next.is_some() && self.extent().await? == before;
        let exists = before.exists.and_then(|n| usize::try_from(n).ok());
        Ok((stands && exists == Some(found)).then_some(Proof(())))
    }

    /// The messages `search` names, for a pass that has `read` some: `listing`, taken before, where
    /// all of it was read, and `read` itself where that is the whole folder by count since
    /// `before`. The folder is listed otherwise.
    ///
    /// # Errors
    ///
    /// Those of the commands.
    pub(crate) async fn held(
        &mut self,
        search: DatedSearch<'_>,
        listing: Option<Listing>,
        before: Extent,
        read: &BTreeSet<u32>,
    ) -> ImapResult<Listing> {
        if let Some(listing) = listing
            && listing.proof.is_some()
            && listing.uids.is_subset(read)
        {
            return Ok(listing);
        }
        if search.is_everything()
            && let Some(proof) = self.count(before, read.len()).await?
        {
            return Ok(Listing {
                uids: read.clone(),
                proof: Some(proof),
            });
        }
        self.list_counted(search).await
    }

    /// The messages of the open mailbox that `search` names, counted ([`count`](Self::count)).
    ///
    /// # Errors
    ///
    /// Those of the commands.
    pub(crate) async fn list_counted(&mut self, search: DatedSearch<'_>) -> ImapResult<Listing> {
        let before = self.extent().await?;
        let (uids, outside) = if before.exists == Some(0) {
            (BTreeSet::new(), 0)
        } else if self.exceeds_message_limit() {
            let dates = self.uid_search_by_date(search).await?;
            let outside = dates.dated.len() - dates.named.len();
            (dates.named, outside)
        } else {
            let inside = self.uid_search(&search.criteria()).await?;
            (inside.into_iter().collect(), self.outside(search).await?)
        };
        let proof = self.count(before, uids.len() + outside).await?;
        Ok(Listing { uids, proof })
    }

    /// How many messages `search` leaves out.
    async fn outside(&mut self, search: DatedSearch<'_>) -> ImapResult<usize> {
        if search.is_everything() {
            return Ok(0);
        }
        let opposite = search.outside();
        if self.negotiated.has(Extension::Esearch)
            && let Some(outside) = self.count_matches(&opposite).await?
        {
            return Ok(outside);
        }
        let outside: BTreeSet<u32> = self.uid_search(&opposite).await?.into_iter().collect();
        Ok(outside.len())
    }
}

#[cfg(test)]
#[path = "whole_tests.rs"]
mod tests;
