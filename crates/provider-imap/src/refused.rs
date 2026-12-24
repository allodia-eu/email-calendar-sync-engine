//! A group of messages the server refuses for one of them.
//!
//! Some servers answer the whole `UID FETCH` with a `NO` when one message of it cannot be read, or
//! close the session with a `BYE`. Asked for again as it was, that group would fail at every pass
//! and stop its folder. So it is asked for in halves, down to the one message
//! ([`Connection::uid_fetch_apart`]), on a new session where the server closed the old one.
//!
//! **A message is refused, and not its server, only while others are answered.** A server that
//! gives nothing for now refuses each message too, and to pass over those would lose them. So every
//! few refusals in a row, and at the end, one more message is asked for, a witness: where that is
//! refused as well the call fails with the server's own words, for the next pass to ask again. A
//! folder whose only message is refused has no witness and fails at each pass, until it has
//! another.
//!
//! The cost is bounded: a group of `n` messages takes at most `2n` commands, one refused message
//! about `2 log2(n)`, and a borrow of a connection dials at most [`MAX_REDIALS`] times.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    parse::FetchRow,
    pool::Dial,
    sync::uid_set_spec,
    transport::Connection,
};

/// The most sessions one borrow opens in place of ones the server closed: enough to find six
/// messages among five hundred.
const MAX_REDIALS: u32 = 64;

/// How many messages in a row are refused before a witness is asked for.
const REFUSED_IN_A_ROW: usize = 4;

/// What a borrow of a connection from the pool brings along.
pub(crate) struct Lent<S> {
    /// Opens another session in place of one the server closed.
    dial: Option<Dial<S>>,
    redials: u32,
    /// The last message the server answered for in this borrow.
    answered: Option<u32>,
}

impl<S> Default for Lent<S> {
    fn default() -> Self {
        Self {
            dial: None,
            redials: 0,
            answered: None,
        }
    }
}

impl<S> Lent<S> {
    /// A borrow that may dial with `dial`.
    pub(crate) fn dialling(dial: Dial<S>) -> Self {
        Self {
            dial: Some(dial),
            ..Self::default()
        }
    }

    /// Notes a message whose content came.
    pub(crate) fn answered(&mut self, uid: u32) {
        self.answered = Some(uid);
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// Whether the session can go on after `refusal`, the end of a `UID FETCH`: as it is after a
    /// `NO`, and after a `BYE` as a new one with the same mailbox open. `false` for any other
    /// failure, and where no session can be had.
    ///
    /// # Errors
    ///
    /// [`ImapError::Renumbered`] when the mailbox has another `UIDVALIDITY` on the new session.
    pub(crate) async fn goes_on_after(&mut self, refusal: &ImapError) -> ImapResult<bool> {
        match refusal {
            ImapError::No(_) => return Ok(true),
            ImapError::Bye(_) => {}
            _ => return Ok(false),
        }
        let Some(open) = self.selected.clone() else {
            return Ok(false);
        };
        let Some(dial) = self
            .lent
            .dial
            .clone()
            .filter(|_| self.lent.redials < MAX_REDIALS)
        else {
            return Ok(false);
        };
        self.lent.redials += 1;
        // The closed session no longer counts against the server's ceiling.
        self.socket = None;
        let Ok(mut fresh) = dial().await else {
            return Ok(false);
        };
        match fresh.examine(open.mailbox()).await {
            Ok(now) if Some(now.uid_validity) == self.open_validity(open.mailbox()) => {}
            Ok(_) => return Err(ImapError::Renumbered),
            Err(_) => return Ok(false),
        }
        fresh.lent = core::mem::take(&mut self.lent);
        *self = fresh;
        Ok(true)
    }

    /// [`uid_fetch`](Self::uid_fetch), with no row where the server refuses the set. What gave
    /// none is asked for apart afterwards, as any message is that did not answer
    /// ([`crate::unanswered`]).
    pub(crate) async fn uid_fetch_unless_refused(
        &mut self,
        set: &str,
        items: &str,
    ) -> ImapResult<Vec<FetchRow>> {
        match self.uid_fetch(set, items).await {
            Err(refusal) if self.goes_on_after(&refusal).await? => Ok(Vec::new()),
            answer => answer,
        }
    }

    /// The rows of `uids`, at most `per_set` a command, a refused set asked for in halves. A
    /// message refused on its own has no row (module docs).
    ///
    /// # Errors
    ///
    /// Those of the commands, and the refusal where no witness answers.
    pub(crate) async fn uid_fetch_apart(
        &mut self,
        uids: &BTreeSet<u32>,
        items: &str,
        per_set: usize,
    ) -> ImapResult<Vec<FetchRow>> {
        let all: Vec<u32> = uids.iter().copied().collect();
        let mut rows: Vec<FetchRow> = Vec::new();
        let mut sets: Vec<&[u32]> = all.chunks(per_set.max(1)).rev().collect();
        let mut in_a_row = 0;
        while let Some(set) = sets.pop() {
            let refusal = match self.uid_fetch(&uid_set_spec(set), items).await {
                Ok(answer) => {
                    if let Some(row) = answer.iter().find(|row| uids.contains(&row.uid)) {
                        self.lent.answered(row.uid);
                        in_a_row = 0;
                    }
                    rows.extend(answer);
                    continue;
                }
                Err(refusal) => refusal,
            };
            if !self.goes_on_after(&refusal).await? {
                return Err(refusal);
            }
            if set.len() > 1 {
                let (low, high) = set.split_at(set.len() / 2);
                sets.extend([high, low]);
                continue;
            }
            in_a_row += 1;
            if in_a_row >= REFUSED_IN_A_ROW || sets.is_empty() {
                if !self.answers(uids, items).await? {
                    return Err(refusal);
                }
                in_a_row = 0;
            }
        }
        Ok(rows)
    }

    /// Whether the server answers `items` for a message now, one it answered for before or one that
    /// is not among `uids`.
    async fn answers(&mut self, uids: &BTreeSet<u32>, items: &str) -> ImapResult<bool> {
        if let Some(uid) = self.lent.answered
            && self.answers_for(uid, items).await?
        {
            return Ok(true);
        }
        let held = match self.ask_search("ALL").await {
            Ok(held) => held.found.uids,
            Err(refusal) if self.goes_on_after(&refusal).await? => Vec::new(),
            Err(err) => return Err(err),
        };
        let others: BTreeSet<u32> = held.into_iter().filter(|uid| !uids.contains(uid)).collect();
        let ends = [others.last(), others.first()];
        for &uid in ends.into_iter().flatten() {
            if self.answers_for(uid, items).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn answers_for(&mut self, uid: u32, items: &str) -> ImapResult<bool> {
        let set = uid.to_string();
        let answer = self.uid_fetch_unless_refused(&set, items).await?;
        let came = answer.iter().any(|row| row.uid == uid);
        if came {
            self.lent.answered(uid);
        }
        Ok(came)
    }
}
