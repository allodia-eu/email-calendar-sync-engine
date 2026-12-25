//! A group of messages the server refuses for one of them.
//!
//! Some servers answer the whole `UID FETCH` with a `NO` when one message of it cannot be read, or
//! close the session with a `BYE`. Asked for again as it was, that group would fail at every pass
//! and stop its folder. So it is asked for in halves, down to the one message
//! ([`Apart`]), on a new session where the server closed the old one.
//!
//! **A message is refused, and not its server, only while others are answered.** A server that
//! gives nothing for now refuses each message too, and to pass over those would lose them. So every
//! few refusals in a row, and at the end, one more message is asked for, a witness: where that is
//! refused as well the call fails with the server's own words, for the next pass to ask again. A
//! folder whose only message is refused has no witness and fails at each pass, until it has
//! another.
//!
//! **Nor is it refused where the `NO` says that asking again may help**: something is in use or
//! down, or there were too many requests. A group that is answered so is asked for in halves like
//! any other, and the call fails at the one message, whoever else is answered. What was settled
//! before it is kept, so a server that says so of one message for good holds back what is asked for
//! after it and no more. What a message can be stored without ([`Connection::uid_fetch_apart`]) is
//! left as it is instead.
//!
//! The cost is bounded: a group of `n` messages takes at most `2n` commands, one refused message
//! about `2 log2(n)`, and a borrow of a connection dials at most [`MAX_REDIALS`] times. **A folder
//! with more such messages than that is got through pass by pass**: content is asked for in an
//! order its reader can keep a position in ([`Apart`]), so what one pass settled the next does not
//! ask for. An attachment flag or a message's state is no part of a position, so a pass that has
//! used about half its sessions leaves the rest of those as they are.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult, ServerReply},
    parse::FetchRow,
    pool::Dial,
    sync::uid_set_spec,
    transport::Connection,
};

/// The most sessions one borrow opens in place of ones the server closed: enough to find six
/// messages among five hundred.
const MAX_REDIALS: u32 = 64;

/// After how many of them nothing but content is asked for apart. A set that is being halved then
/// is halved to its end, some ten sessions more. The rest are enough to settle the first messages
/// of the content.
const SPARED_REDIALS: u32 = MAX_REDIALS / 2;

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

    fn has_spared(&self) -> bool {
        self.redials >= SPARED_REDIALS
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

    /// [`uid_fetch_unless_refused`](Self::uid_fetch_unless_refused), for one of many sets: not
    /// asked at all once refusals have taken [`SPARED_REDIALS`] sessions, so that the rest are left
    /// for asking apart.
    pub(crate) async fn uid_fetch_set(
        &mut self,
        set: &str,
        items: &str,
    ) -> ImapResult<Vec<FetchRow>> {
        if self.lent.has_spared() {
            return Ok(Vec::new());
        }
        self.uid_fetch_unless_refused(set, items).await
    }

    /// The rows of `uids`, at most `per_set` a command, a refused set asked for in halves. This is
    /// for what a message can be stored without, so one refused on its own has no row, for now or
    /// not, and neither has any that is left once refusals have taken about [`SPARED_REDIALS`]
    /// sessions.
    ///
    /// # Errors
    ///
    /// Those of [`Apart::next`].
    pub(crate) async fn uid_fetch_apart(
        &mut self,
        uids: &BTreeSet<u32>,
        items: &str,
        per_set: usize,
    ) -> ImapResult<Given> {
        let mut apart = Apart {
            put_off: Some(PutOff::default()),
            ..Apart::new(uids.clone(), per_set, Order::OldestFirst)
        };
        let mut rows = Vec::new();
        let mut refused = BTreeSet::new();
        while !self.lent.has_spared()
            && let Some(settled) = apart.next(self, items).await?
        {
            rows.extend(settled.rows);
            refused.extend(settled.refused);
        }
        // What is left was in a set the server ended a session over.
        refused.extend(apart.left);
        let put_off = apart.put_off.unwrap_or_default();
        Ok(Given {
            rows,
            refused,
            put_off,
        })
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

/// Whether a `NO` says that the command may pass if asked again: another session holds what it
/// needs, or a part of the server is down (RFC 5530 §3).
///
/// `[SERVERBUG]` is not among them, though it is temporary elsewhere
/// ([`opens_with_temporary_code`](crate::error::opens_with_temporary_code)): Dovecot sends it for a
/// message it cannot read, each time. The witness tells that from a server that fails for all.
fn holds_for_now(reply: &ServerReply) -> bool {
    ["INUSE", "UNAVAILABLE"]
        .iter()
        .any(|code| reply.opens_with(code))
}

/// What [`uid_fetch_apart`](Connection::uid_fetch_apart) was given.
#[derive(Debug)]
pub(crate) struct Given {
    pub(crate) rows: Vec<FetchRow>,
    /// Those the server refused, for now or not.
    pub(crate) refused: BTreeSet<u32>,
    pub(crate) put_off: PutOff,
}

/// Messages refused on their own, but only for now, while others were answered.
#[derive(Debug, Default)]
pub(crate) struct PutOff {
    pub(crate) uids: BTreeSet<u32>,
    /// What the server said of the last of them.
    pub(crate) refusal: Option<ServerReply>,
}

/// Which end of the messages is asked for first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    OldestFirst,
    NewestFirst,
}

/// Messages settled together: each was answered for, or is not given while others are.
#[derive(Debug)]
pub(crate) struct Settled {
    pub(crate) uids: BTreeSet<u32>,
    /// Those of them refused on their own.
    pub(crate) refused: BTreeSet<u32>,
    pub(crate) rows: Vec<FetchRow>,
}

/// Messages asked for apart, in order: what is settled lies on one side of all that is not, so a
/// reader can end there.
#[derive(Debug)]
pub(crate) struct Apart {
    order: Order,
    /// Every message asked for.
    asked: BTreeSet<u32>,
    /// The ones not settled yet.
    left: BTreeSet<u32>,
    /// The sets still to be asked for, the next one last.
    sets: Vec<Vec<u32>>,
    /// Since the last settled ones: what came, what was refused on its own, and the last refusal
    /// with how many there were.
    rows: Vec<FetchRow>,
    alone: BTreeSet<u32>,
    refused: Option<ImapError>,
    in_a_row: usize,
    /// Where a message refused for now is noted, for a reader that goes on without it. `None` for
    /// one that does not.
    put_off: Option<PutOff>,
}

impl Apart {
    /// Asks for `uids`, at most `per_set` of them a command.
    pub(crate) fn new(uids: BTreeSet<u32>, per_set: usize, order: Order) -> Self {
        let all: Vec<u32> = uids.iter().copied().collect();
        let mut sets: Vec<Vec<u32>> = match order {
            Order::OldestFirst => all.chunks(per_set.max(1)).map(<[u32]>::to_vec).collect(),
            Order::NewestFirst => all.rchunks(per_set.max(1)).map(<[u32]>::to_vec).collect(),
        };
        sets.reverse();
        Self {
            order,
            left: uids.clone(),
            asked: uids,
            sets,
            rows: Vec::new(),
            alone: BTreeSet::new(),
            refused: None,
            in_a_row: 0,
            put_off: None,
        }
    }

    /// Whether every message is settled.
    pub(crate) fn is_done(&self) -> bool {
        self.left.is_empty()
    }

    /// The next messages to be settled, `None` after the last. A message refused on its own is
    /// settled once another is answered (module docs).
    ///
    /// # Errors
    ///
    /// Those of the commands, and the refusal where it holds for now, no session can be had or no
    /// witness answers. What was settled before stays so.
    pub(crate) async fn next<S>(
        &mut self,
        conn: &mut Connection<S>,
        items: &str,
    ) -> ImapResult<Option<Settled>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        while let Some(mut set) = self.sets.pop() {
            let refusal = match conn.uid_fetch(&uid_set_spec(&set), items).await {
                Ok(answer) => {
                    if let Some(row) = answer.iter().find(|row| self.asked.contains(&row.uid)) {
                        conn.lent.answered(row.uid);
                        self.refused = None;
                    }
                    self.rows.extend(answer);
                    if self.refused.is_none() {
                        return Ok(Some(self.settle()));
                    }
                    continue;
                }
                Err(refusal) => refusal,
            };
            if !conn.goes_on_after(&refusal).await? {
                return Err(refusal);
            }
            if set.len() > 1 {
                let high = set.split_off(set.len() / 2);
                self.sets.extend(match self.order {
                    Order::OldestFirst => [high, set],
                    Order::NewestFirst => [set, high],
                });
                continue;
            }
            self.alone.extend(&set);
            if let ImapError::No(reply) = &refusal {
                // Of one message it is no word on the size of the set.
                if reply.opens_with("LIMIT") {
                    return Err(ImapError::RateLimited(reply.clone()));
                }
                if holds_for_now(reply) {
                    let Some(put_off) = &mut self.put_off else {
                        return Err(refusal);
                    };
                    put_off.uids.extend(set);
                    put_off.refusal = Some(reply.clone());
                }
            }
            self.in_a_row = if self.refused.is_some() {
                self.in_a_row + 1
            } else {
                1
            };
            self.refused = Some(refusal);
            if self.in_a_row >= REFUSED_IN_A_ROW {
                break;
            }
        }
        let Some(refusal) = self.refused.take() else {
            return Ok(None);
        };
        if conn.answers(&self.asked, items).await? {
            Ok(Some(self.settle()))
        } else {
            Err(refusal)
        }
    }

    /// Everything on the near side of the sets still to be asked for.
    fn settle(&mut self) -> Settled {
        let next = self.sets.last();
        let uids = match (
            self.order,
            next.and_then(|set| Some((*set.first()?, *set.last()?))),
        ) {
            (_, None) => core::mem::take(&mut self.left),
            (Order::OldestFirst, Some((lowest, _))) => {
                let left = self.left.split_off(&lowest);
                core::mem::replace(&mut self.left, left)
            }
            (Order::NewestFirst, Some((_, highest))) => {
                self.left.split_off(&highest.saturating_add(1))
            }
        };
        Settled {
            uids,
            refused: core::mem::take(&mut self.alone),
            rows: core::mem::take(&mut self.rows),
        }
    }
}
