//! A list of mail asked for a page at a time, and the page that answers it.
//!
//! One query, two answerers: the store, from what it holds, and a server. Both read each mailbox
//! from where the last page left it ([`Walk`](crate::Walk)) and both put their page together with
//! [`merge`](crate::merge), so a list begun with one can be continued with the other.

use core::{fmt, num::NonZeroU32, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
    mail::MailListRow,
    time::UtcDateTime,
};
use serde::{Deserialize, Serialize};

use crate::continuation::Continuation;

/// One mailbox of one account: what a list reads from, and what it keeps a place in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MailSource {
    /// The account.
    pub account: AccountId,
    /// The mailbox, by the account's own id for it.
    pub mailbox: MailboxId,
}

impl MailSource {
    /// `mailbox` of `account`.
    #[must_use]
    pub fn new(account: AccountId, mailbox: MailboxId) -> Self {
        Self { account, mailbox }
    }
}

/// How a list is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ListOrder {
    /// Newest arrival first. Two messages of the same instant follow their provider keys' bytes,
    /// descending, then their sources, descending. A message with no date comes after every dated
    /// one ([`MailPosition`](engine_core::mail::MailPosition)).
    #[default]
    NewestFirst,
}

/// A list of messages: one row per message filed in any of the sources.
///
/// A message filed in two sources of the same account is one row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct MailListQuery {
    /// The mailboxes listed.
    pub sources: BTreeSet<MailSource>,
    /// The order of the rows.
    pub order: ListOrder,
}

impl MailListQuery {
    /// The messages of `sources`, newest first.
    #[must_use]
    pub fn newest(sources: impl IntoIterator<Item = MailSource>) -> Self {
        Self {
            sources: sources.into_iter().collect(),
            order: ListOrder::NewestFirst,
        }
    }
}

/// What a host allows a list to be read under, as a value of its own choosing.
///
/// The engine only compares it: a [`Continuation`] made under one is refused under another. A
/// host changes it when what the reader may see changes (a sign-in ended, an account removed), and
/// every list begun before that ends.
///
/// It is written readably in the continuation, which the engine does not seal. So it is a
/// generation number or a hash, **never a credential**, and it guards against a stale list, not
/// against somebody who writes a continuation of their own.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Authority(String);

impl Authority {
    /// The value `authority`.
    #[must_use]
    pub fn new(authority: impl Into<String>) -> Self {
        Self(authority.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Authority(<{} bytes>)", self.0.len())
    }
}

/// Which page of a list is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PageRequest {
    /// The most rows the page holds. It may hold fewer and not be the last: see
    /// [`QueryPage::more`].
    pub limit: NonZeroU32,
    /// The page this one follows, by its [`QueryPage::next`]. `None` for the first page.
    pub continuation: Option<Continuation>,
    /// What the list is read under.
    pub authority: Authority,
    /// The time now, which a continuation's end is judged by and set from. The engine reads no
    /// clock for it.
    pub now: UtcDateTime,
    /// How long after [`now`](Self::now) the page's own continuation is accepted.
    pub valid_for: Duration,
}

impl PageRequest {
    /// How long a continuation is accepted unless the request says otherwise: one day.
    pub const VALID_FOR: Duration = Duration::from_hours(24);

    /// The first page, of at most `limit` rows, asked for at `now`.
    #[must_use]
    pub fn first(limit: NonZeroU32, now: UtcDateTime) -> Self {
        Self {
            limit,
            continuation: None,
            authority: Authority::default(),
            now,
            valid_for: Self::VALID_FOR,
        }
    }

    /// The page after the one that gave `continuation` (builder-style).
    #[must_use]
    pub fn after(mut self, continuation: Continuation) -> Self {
        self.continuation = Some(continuation);
        self
    }

    /// Reads the list under `authority` (builder-style).
    #[must_use]
    pub fn under(mut self, authority: Authority) -> Self {
        self.authority = authority;
        self
    }

    /// Accepts the page's own continuation for `valid_for` (builder-style).
    #[must_use]
    pub fn valid_for(mut self, valid_for: Duration) -> Self {
        self.valid_for = valid_for;
        self
    }
}

/// One page of a list.
///
/// The pages of a list are one sorted list with every message in it once, for as long as none of
/// them has [`reaches_above`](Self::reaches_above) set. Mail that arrives or is filed above the
/// place reached while the list is read is not in it: a list begun anew has it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryPage {
    /// The rows, in the list's order.
    pub rows: Vec<MailListRow>,
    /// What asks for the page after this one. It is there while any source may have rows still to
    /// give, from this answerer or another: also when a source did not answer, or is a copy that
    /// ends at a date. `None` once every source has been read to its end.
    ///
    /// Whether to ask **this** answerer again at once is [`more`](Self::more), not this. With
    /// `more` false, one that reaches further goes on from here: a server after a store, a larger
    /// bound after a smaller.
    pub next: Option<Continuation>,
    /// Whether this answerer can give the next page. A page may hold fewer rows than asked for, or
    /// none, and still have more after it.
    ///
    /// False as well where a source ends or stops ([`SourceCoverage`]) and the others go on below
    /// that: their older rows wait for the rest of it, so that they come in their place.
    pub more: bool,
    /// Whether this page read a part of the list that earlier pages had gone past: a source that
    /// could not be read then has answered now. Its rows are in order among themselves, and may
    /// belong above some given before.
    ///
    /// A message also filed in a mailbox of the account that was read is left out, having been
    /// given there. But the continuation holds places and no messages, so where one was moved or
    /// filed anew since, two things cannot be told, on such a page only:
    ///
    /// - one moved from a mailbox that was read to this one is given **again**. A reader knows it
    ///   by its account and key;
    /// - one filed since in a mailbox that was read past where it stands is **left out**.
    ///
    /// A reader that can have neither begins the list anew.
    pub reaches_above: bool,
    /// What each source of the query answered.
    pub coverage: BTreeMap<MailSource, SourceCoverage>,
    /// How many messages the list holds, where every source gave its number without counting for
    /// it. `None` as well when two sources are of the same account, since a message may be filed
    /// in both.
    pub total: Option<u64>,
    /// Messages the server named and could not give in a form that can be read, by source: each on
    /// the page it stands in, or, where not even its arrival is known, on any. They are in no
    /// page's rows, and still counted in [`total`](Self::total).
    pub unreadable: Vec<(MailSource, ProviderKey)>,
}

/// How far one source's answer reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceCoverage {
    /// The answerer has the whole mailbox.
    Whole,
    /// A copy that holds the mailbox back to a date and no further.
    EndsAt {
        /// The oldest instant it holds everything from.
        since: UtcDateTime,
        /// Whether this page has read the copy to that end. The rows after it are the server's to
        /// give, and the whole list waits for them there: the page's [`next`](QueryPage::next)
        /// asks for them.
        reached: bool,
    },
    /// More messages arrived in one second than the answerer reads to put them in order, so it
    /// stopped above them. The rows given are complete down to there. A larger bound, or an
    /// answerer that holds the mail in order, continues from the page's
    /// [`next`](QueryPage::next).
    StopsAt {
        /// The second, by its first instant.
        at: UtcDateTime,
        /// How many messages of one second the answerer could read.
        bound: u32,
    },
    /// The source gave nothing, and keeps the place it had.
    Unavailable(Unavailable),
}

/// Why a source gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unavailable {
    /// The provider was asked and failed.
    Failed {
        /// What kind of failure, which says whether asking again may help.
        class: FailureClass,
        /// How long the server asked to be left alone, where it said.
        retry_after: Option<engine_core::time::Duration>,
    },
    /// The account has no such mailbox. A store says so once it has a finished list of them.
    NoSuchMailbox,
    /// The local copy has no finished pass over the mailbox, so nothing says what it lacks.
    NotHeld,
    /// The answerer was given no account that could answer for it.
    NotServed,
}
