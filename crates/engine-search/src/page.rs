//! A list of mail asked for a page at a time, and the page that answers it.
//!
//! A list is read from what a device holds, from the servers, or from both. Each mailbox is read
//! from where the last page left it ([`Walk`](crate::Walk)) and every page is put together by
//! [`merge`](crate::merge), so a list begun one way can be continued another.
//!
//! - **A host with a store** calls the engine's `list_mail` for every page. It reads the store for
//!   as far as that goes and the servers from there on, mailbox by mailbox, and there is nothing to
//!   decide between two pages: [`QueryPage::onward`] says whether to ask for the next one now or
//!   later.
//! - **A host without one** calls `query_page`, which reads the servers alone.
//!
//! The engine's `query_mail` reads the store alone. A page of it is what the device can give
//! without a server, and the list ends there for every mailbox where the first of them does.
//!
//! **Only JMAP answers lists from a server today.** What the store can vouch for of a mailbox of
//! any other account is all there is to list, and its coverage says so ([`Rest::Nowhere`]).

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

    /// The page after the one this request was answered with, asked for at `now` by its
    /// [`QueryPage::next`]: the same limit, authority and validity.
    #[must_use]
    pub fn following(&self, next: Continuation, now: UtcDateTime) -> Self {
        Self {
            continuation: Some(next),
            now,
            ..self.clone()
        }
    }

    /// The page after the one that gave `continuation` (builder-style), for a host that kept the
    /// continuation and not the request ([`following`](Self::following) keeps what that asked
    /// for).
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

/// Who has the page after this one.
///
/// Exhaustive on purpose: a host does something else for each, and one it did not know of would
/// leave a list standing still.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Onward {
    /// Whoever gave this one, now. This page may hold fewer rows than asked for, or none.
    Here,
    /// Whoever gave this one, later: what it has now is given, and what a source lacks comes
    /// without anybody seeing to it. The next page is asked for the same way, and says the same
    /// until then:
    ///
    /// - where a server failed ([`Rest::Failed`], [`Unavailable::Failed`]), once the longest
    ///   `retry_after` among the failures in [`coverage`](QueryPage::coverage) is over, and where
    ///   none names a time, when the connection is back or by the host's own backoff;
    /// - where a mailbox has not been synced yet ([`Unavailable::NotHeld`]), after its sync.
    Later,
    /// Somebody else. The store alone cannot go on past the date it holds a mailbox to, nor the
    /// servers alone with an account they do not serve, or with a second fuller than the bound they
    /// were asked with. Never said where a list is read from both.
    Elsewhere,
    /// Whoever gave this one, but only once the person or the host has acted: a server refused, and
    /// asking again changes nothing. The [`class`](Rest::Failed::class) in
    /// [`coverage`](QueryPage::coverage) says what it takes:
    /// [`Authentication`](FailureClass::Authentication) is a sign-in, and
    /// [`Permanent`](FailureClass::Permanent) is any answer that will not change for the same
    /// question. An account that is gone gives it, and so does an adapter or a server at fault, so
    /// it is no ground to tell anybody that the account is gone.
    /// The rows the others have are all given. The continuation is kept for a page after that.
    Blocked,
    /// Nobody: every source has been read as far as anyone goes.
    /// [`coverage`](QueryPage::coverage) says which of them has more mail all the same
    /// ([`Rest::Nowhere`]).
    Ended,
}

/// Who gives what a source has beyond what was given of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rest {
    /// Whoever gave this page, with a later one.
    Here,
    /// A server that could not be read. Where the failure passes by itself
    /// ([`FailureClass::is_retryable`]) the list waits at this source's end until it has, so that
    /// every row comes in its place. A list that is past that end already does not: the rest comes
    /// out of its place all the same. After any other failure the other sources go on without it,
    /// or their older mail would be hidden until somebody has seen to this one.
    Failed {
        /// What kind of failure, which says whether asking again may help.
        class: FailureClass,
        /// How long the server asked to be left alone, where it said.
        retry_after: Option<engine_core::time::Duration>,
    },
    /// Somebody else ([`Onward::Elsewhere`]). The list waits for it.
    Elsewhere,
    /// Nobody. The list goes on without it.
    Nowhere,
}

/// Who was read for a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsweredBy {
    /// The local copy.
    Store,
    /// The account's server.
    Server,
    /// The local copy down to its end, and the server from there on.
    Both,
}

/// One page of a list.
///
/// For as long as no page has [`reaches_above`](Self::reaches_above) set, the pages of a list are
/// one sorted list with no message in it twice, and with every message in it that its mailbox had,
/// as the answerer of the page held it, when that part of the list was read. So a message that
/// arrives or is filed above the place reached is not in it, nor is one a copy had not synced
/// yet, or did not go back to, when it gave that part. A list begun anew has what has come since.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryPage {
    /// The rows, in the list's order.
    pub rows: Vec<MailListRow>,
    /// What asks for the page after this one, whoever is asked and whenever. `None` exactly where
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
    ///   another account that could not be read for a page or whose end a page went past and which
    ///   goes on after all, or mail that arrived since just above the last place, where two
    ///   accounts have a message of one instant and key and a page ended between the two;
    /// - went past the end of a mailbox whose server has more and does not give it: a second too
    ///   full to be read ([`SourceCoverage::StopsAt`]), or a refusal that does not pass by itself
    ///   ([`Onward::Blocked`]).
    ///
    /// Going past the date the device holds a mailbox to sets nothing where nobody has the rest.
    /// Either way the mailbox stays at its end. Should somebody have the rest on a later page (a
    /// sync has gone deeper, the host gives the account), it is read from there, and that page is
    /// flagged.
    ///
    /// A continuation holds places and no messages. So a page that reads such a mailbox goes by
    /// where the answerer has a message filed **now**: one that is also in a mailbox of the
    /// account read past it counts as given there. On such a page, and only there, a message
    ///
    /// - is given **again**, where the answerer no longer has it in the mailbox it was given from:
    ///   it was moved, or another answerer gave it and the two differ;
    /// - is **left out**, where the mailbox read past it did not give it then: it was filed there
    ///   since, the answerer that read it was a copy that had not synced it or does not go back
    ///   that far, or this answerer is a copy that still has it in a mailbox it has left. It then
    ///   stays out of the list, wherever it is moved.
    ///
    /// A reader knows a repeat by its account and key, where the key stays with the message: on
    /// IMAP a message that is moved gets another, and comes as another message. One that cannot do
    /// without the others begins the list anew.
    pub reaches_above: bool,
    /// What each source of the query answered.
    pub coverage: BTreeMap<MailSource, SourceCoverage>,
    /// Who was read for each source. One that gave nothing
    /// ([`Unavailable`](SourceCoverage::Unavailable)) is not in it.
    pub answered_by: BTreeMap<MailSource, AnsweredBy>,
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
    /// Whether to ask for the next page the same way, now ([`Onward::Here`]).
    #[must_use]
    pub fn more(&self) -> bool {
        self.onward == Onward::Here
    }
}

impl Rest {
    /// Whether the list waits at the source's end for what is beyond it, rather than going on with
    /// the others.
    pub(crate) fn is_awaited(self) -> bool {
        match self {
            Self::Here | Self::Elsewhere => true,
            Self::Failed { class, .. } => class.is_retryable(),
            Self::Nowhere => false,
        }
    }
}

/// How far one source's answer reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceCoverage {
    /// To the end of the mailbox.
    Whole,
    /// To the date a local copy holds the mailbox back to. Of a source that goes on at its server
    /// this is said on the pages before that.
    EndsAt {
        /// The oldest instant it holds everything from, or that the list has read everything from,
        /// where that is older: a copy can be cut back once it has been read.
        since: UtcDateTime,
        /// Whether the copy has been read to that end.
        reached: bool,
        /// Who gives the older mail. [`Rest::Nowhere`] says that nobody can vouch for a list of
        /// it, which is not that the device has none: some may be stored without anything saying
        /// what is missing between it (a sync that is fetching older mail, a message also filed in
        /// a mailbox held further back). "Older mail may be missing here" is what a list can say.
        rest: Rest,
    },
    /// To just above a second in which more messages arrived than are read to put them in order.
    /// The rows given are complete down to there. A copy that holds the mail has them in order.
    StopsAt {
        /// The second, by its first instant.
        at: UtcDateTime,
        /// How many messages of one second could be read.
        bound: u32,
        /// Who gives the mail of that second and below. [`Rest::Elsewhere`] includes the same
        /// servers asked with a larger bound, and [`Rest::Nowhere`] is a bound that is the
        /// server's own, or the largest the engine asks with.
        rest: Rest,
    },
    /// The source gave nothing, and keeps the place it had.
    Unavailable(Unavailable),
}

impl SourceCoverage {
    /// Who has the next page as far as this source goes, once it has no row to give.
    pub(crate) fn onward(self) -> Onward {
        match self {
            // What a copy still has waits for another source.
            Self::Whole | Self::EndsAt { reached: false, .. } => Onward::Ended,
            Self::EndsAt { rest, .. } | Self::StopsAt { rest, .. } => match rest {
                Rest::Here => Onward::Here,
                Rest::Failed { class, .. } => after_failure(class),
                Rest::Elsewhere => Onward::Elsewhere,
                Rest::Nowhere => Onward::Ended,
            },
            Self::Unavailable(why) => match why {
                Unavailable::Failed { class, .. } => after_failure(class),
                Unavailable::NotHeld => Onward::Later,
                Unavailable::NotServed => Onward::Elsewhere,
                Unavailable::NoSuchMailbox => Onward::Ended,
            },
        }
    }
}

fn after_failure(class: FailureClass) -> Onward {
    if class.is_retryable() {
        Onward::Later
    } else {
        Onward::Blocked
    }
}

/// Why a source gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unavailable {
    /// The provider was asked and failed. A list that has read this source before waits at its
    /// place where the failure passes by itself, as it does at the end of a copy
    /// ([`Rest::Failed`]), unless it is past that place already. One it has not read yet is not
    /// waited for.
    Failed {
        /// What kind of failure, which says whether asking again may help.
        class: FailureClass,
        /// How long the server asked to be left alone, where it said.
        retry_after: Option<engine_core::time::Duration>,
    },
    /// The account has no such mailbox. A store says so as of its last sync of the account's list
    /// of them.
    NoSuchMailbox,
    /// The local copy has no finished pass over the mailbox, so nothing says what it lacks. Where
    /// the servers were to be read too, none lists it.
    NotHeld,
    /// The servers were read alone, and no account was given that could answer for it: none, or one
    /// whose protocol answers no lists.
    NotServed,
}
