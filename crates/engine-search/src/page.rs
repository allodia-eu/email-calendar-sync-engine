//! A list of mail asked for a page at a time, and the page that answers it.
//!
//! One query, two answerers: the store, from what it holds, and a server. Both read each mailbox
//! from where the last page left it ([`Walk`](crate::Walk)) and both put their page together with
//! [`merge`](crate::merge), so a list begun with one can be continued with the other.
//!
//! **Only JMAP answers from a server today.** A mailbox of any other account is
//! [`Unavailable::NotServed`] there, and what the store holds of it is all there is to list.
//!
//! # Reading a list to its end
//!
//! [`QueryPage::onward`] says who has the next page, always asked for with
//! [`QueryPage::next`]:
//!
//! 1. [`Onward::Here`]: ask the same answerer again.
//! 2. [`Onward::Elsewhere`] or [`Onward::Stuck`] from the store: ask the servers.
//! 3. The same from the servers: ask the store, now [past ends](PageRequest::past_ends). The
//!    servers could not extend a mailbox the store holds in part, because it is
//!    [`Unavailable`](SourceCoverage::Unavailable) there or [stops](SourceCoverage::StopsAt) at a
//!    second too full for the server's own limit, and the store may hold mail of the others that is
//!    older.
//! 4. [`Onward::Stuck`] from the store past ends, straight after the servers were stuck: nobody has
//!    more now. The list is shown as it is, and [`QueryPage::coverage`] says what is missing.
//! 5. [`Onward::Ended`]: it is complete.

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
    /// [`QueryPage::onward`].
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
    /// Whether the page goes on past the end of a source that has more the answerer cannot give
    /// ([`SourceCoverage::EndsAt`], [`SourceCoverage::StopsAt`]), with what the others have below
    /// it. `false` unless set: the others wait, so that their rows come in their place.
    ///
    /// For an end nobody can extend. Such a page [reaches above](QueryPage::reaches_above), since
    /// the rest of that source belongs above it should it ever come, and the source stays at its
    /// end, which its coverage still names.
    pub past_ends: bool,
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
            past_ends: false,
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

    /// Goes on past the end of a source that has more the answerer cannot give (builder-style). See
    /// [`past_ends`](Self::past_ends).
    #[must_use]
    pub fn past_ends(mut self) -> Self {
        self.past_ends = true;
        self
    }

    /// Accepts the page's own continuation for `valid_for` (builder-style).
    #[must_use]
    pub fn valid_for(mut self, valid_for: Duration) -> Self {
        self.valid_for = valid_for;
        self
    }
}

/// Who has the page after this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Onward {
    /// The answerer that gave this one. This page may hold fewer rows than asked for, or none.
    Here,
    /// Not this answerer, asked as it was: a source could not be read, or it ends or stops
    /// ([`SourceCoverage`]) and the others wait for the rest of it. Another answerer goes on from
    /// here, or this one [past ends](PageRequest::past_ends).
    Elsewhere,
    /// As [`Elsewhere`](Self::Elsewhere), and this page got nowhere: it has no rows, and every
    /// source is where it was. Asked the same again, this answerer says the same until its mail or
    /// its reach changes. When every answerer is stuck, the list goes no further for now, although
    /// it has not ended.
    Stuck,
    /// Nobody: every source has been read to its end.
    Ended,
}

/// One page of a list.
///
/// For as long as no page has [`reaches_above`](Self::reaches_above) set, the pages of a list are
/// one sorted list with no message in it twice, and with every message in it that its mailbox had,
/// as the answerer of the page held it, when that part of the list was read. So a message that
/// arrives or is filed above the place reached is not in it, nor is one a copy had not synced yet
/// when the copy gave that part. A list begun anew has them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryPage {
    /// The rows, in the list's order.
    pub rows: Vec<MailListRow>,
    /// What asks for the page after this one, whoever is asked for it. `None` exactly where
    /// [`onward`](Self::onward) is [`Onward::Ended`].
    pub next: Option<Continuation>,
    /// Who has the page after this one.
    pub onward: Onward,
    /// Whether this page and those before it may not be one sorted list. Its own rows are in order
    /// among themselves. It is set where the page
    ///
    /// - read a mailbox from above where the list had read another of its account to: one that
    ///   could not be read for a page, or whose end a page went past;
    /// - gave a row that belongs above one given before. Beside those mailboxes, that is one of
    ///   another account that could not be read for a page, or mail that arrived since just above
    ///   the last place, where two accounts have a message of one instant and key and a page ended
    ///   between the two;
    /// - went [past the end](PageRequest::past_ends) of a mailbox, whose rest belongs above it.
    ///
    /// A continuation holds places and no messages. So a page that reads such a mailbox goes by
    /// where the answerer has a message filed **now**: one that is also in a mailbox of the
    /// account read past it counts as given there. On such a page, and only there, a message
    ///
    /// - is given **again**, where the answerer no longer has it in the mailbox it was given from:
    ///   it was moved, or another answerer gave it and the two differ;
    /// - is **left out**, where the mailbox read past it did not have it then: it was filed there
    ///   since, the answerer that read it was a copy that had not synced it, or this answerer is a
    ///   copy that still has it in a mailbox it has left. It then stays out of the list, wherever
    ///   it is moved.
    ///
    /// A reader knows a repeat by its account and key. One that cannot do without the others
    /// begins the list anew.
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

impl QueryPage {
    /// Whether to ask the same answerer for the next page ([`Onward::Here`]).
    #[must_use]
    pub fn more(&self) -> bool {
        self.onward == Onward::Here
    }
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
        /// give, and the whole list waits for them there, unless the request goes
        /// [past ends](PageRequest::past_ends).
        reached: bool,
    },
    /// More messages arrived in one second than the answerer reads to put them in order, so it
    /// stopped above them. The rows given are complete down to there. An answerer that holds the
    /// mail in order goes on from there, and so does this one with a larger bound, unless the bound
    /// it names is smaller than the one it was given: that is the server's own limit, which no
    /// larger one changes.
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
    /// The account has no such mailbox. A store says so as of its last sync of the account's list
    /// of them.
    NoSuchMailbox,
    /// The local copy has no finished pass over the mailbox, so nothing says what it lacks.
    NotHeld,
    /// The answerer was given no account that could answer for it: none, or one whose protocol
    /// answers no lists.
    NotServed,
}
