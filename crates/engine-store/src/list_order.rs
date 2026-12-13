//! What a mail list read keeps and in which order: the vocabulary of
//! [`StoreRead::list_mail_ordered`](crate::StoreRead::list_mail_ordered) and
//! [`StoreRead::count_mail`](crate::StoreRead::count_mail).
//!
//! The answer is pinned here, in one place, so every backend agrees on it: which rows a
//! [`MailFilter`] keeps ([`MailFilter::keeps`]) and how a [`MailOrder`] ranks two rows
//! ([`MailOrder::compare`]). A backend that answers in its own query language (SQLite) calls the
//! same sort-key functions ([`sender_sort_key`], [`subject_sort_key`]) from inside it, so a name
//! sorts the same in SQL and in memory.

use core::cmp::Ordering;

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::Importance,
    search_index::MailRow,
};

/// Which messages a listing reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailListScope<'a> {
    /// Every message of these accounts.
    Accounts(&'a [AccountId]),
    /// The messages filed in any of these `(account, mailbox)` pairs, each mailbox matched within
    /// its own account only, a message filed in several of them once: a folder, or several (a
    /// unified inbox).
    FiledIn(&'a [(AccountId, MailboxId)]),
}

impl MailListScope<'_> {
    /// Whether the scope names nothing, so a read of it returns nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Accounts(accounts) => accounts.is_empty(),
            Self::FiledIn(pairs) => pairs.is_empty(),
        }
    }
}

/// One condition every listed message meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailFilter<'a> {
    /// Unread: neither `$seen` nor `$draft`
    /// ([`MailFlags::is_unread`](engine_core::mail::MailFlags::is_unread)).
    Unread,
    /// Carries `$flagged`.
    Flagged,
    /// Has a non-inline attachment ([`MailRow::has_attachment`]).
    HasAttachment,
    /// One of these addresses is a `To` or `Cc` recipient. Compared as the address index stores
    /// them ([`normalize_addr`](engine_core::search_index::normalize_addr): trimmed, lowercased),
    /// so the caller may pass them as spelled. An empty slice keeps nothing.
    AddressedTo(&'a [String]),
}

impl MailFilter<'_> {
    /// Whether `row` meets the condition; `recipients` are its `To` and `Cc` addresses as the
    /// address index stores them (only [`AddressedTo`](Self::AddressedTo) reads them).
    #[must_use]
    pub fn keeps<'r>(&self, row: &MailRow, mut recipients: impl Iterator<Item = &'r str>) -> bool {
        match self {
            Self::Unread => row.flags.is_unread(),
            Self::Flagged => row.flags.flagged(),
            Self::HasAttachment => row.has_attachment,
            Self::AddressedTo(wanted) => {
                let wanted = normalized_addresses(wanted);
                recipients.any(|addr| wanted.iter().any(|w| w == addr))
            }
        }
    }
}

/// The addresses of an [`MailFilter::AddressedTo`] as the address index stores them, with the
/// blank ones dropped (a blank address names no recipient).
#[must_use]
pub fn normalized_addresses(addresses: &[String]) -> Vec<String> {
    addresses
        .iter()
        .map(|addr| engine_core::search_index::normalize_addr(addr))
        .filter(|addr| !addr.is_empty())
        .collect()
}

/// What a listing is ordered by first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MailSortKey {
    /// The message's date ([`MailRow::date_utc`]).
    #[default]
    Date,
    /// The sender as a list shows it: the display name, else the address ([`sender_sort_key`]).
    Sender,
    /// The subject without its reply and forward prefixes ([`subject_sort_key`]).
    Subject,
    /// The size the provider reported ([`MailRow::size_octets`]).
    Size,
    /// The importance the sender stated, low below normal below high.
    Importance,
    /// Whether the message carries `$flagged`, unflagged below flagged.
    Flagged,
}

/// Which way a [`MailSortKey`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortDirection {
    /// Smallest, earliest, A first.
    Ascending,
    /// Largest, latest, Z first.
    #[default]
    Descending,
}

/// How a listing is ordered: by `key` in `direction`, a message with no value for the key (no
/// date, no sender, no subject, no reported size) **last in either direction**, then newest first,
/// then on the row's own identity, so the order is total and a window cut from it does not depend
/// on which rows a backend visited first.
///
/// The default, newest first, is the order of
/// [`StoreRead::list_mail`](crate::StoreRead::list_mail).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MailOrder {
    /// The first key.
    pub key: MailSortKey,
    /// Which way it runs.
    pub direction: SortDirection,
}

impl MailOrder {
    /// Newest first: the order of every other list read.
    #[must_use]
    pub fn newest_first() -> Self {
        Self::default()
    }

    /// Ranks two rows as the listing orders them, `Less` first. A row's `scope` (the backend's
    /// storage partition) is compared only between two rows the key, the date, the account and the
    /// provider key leave tied.
    #[must_use]
    pub fn compare<S: Ord + ?Sized>(&self, a: Ranked<'_, S>, b: Ranked<'_, S>) -> Ordering {
        let primary = match self.key {
            MailSortKey::Date => last_when_absent(a.row.date_utc, b.row.date_utc, self.direction),
            MailSortKey::Sender => last_when_absent(
                sender_sort_key(a.row.from_name.as_deref(), a.row.from_addr.as_deref()),
                sender_sort_key(b.row.from_name.as_deref(), b.row.from_addr.as_deref()),
                self.direction,
            ),
            MailSortKey::Subject => last_when_absent(
                subject_sort_key(a.row.subject.as_deref()),
                subject_sort_key(b.row.subject.as_deref()),
                self.direction,
            ),
            MailSortKey::Size => {
                last_when_absent(a.row.size_octets, b.row.size_octets, self.direction)
            }
            MailSortKey::Importance => directed(
                importance_rank(a.row.importance).cmp(&importance_rank(b.row.importance)),
                self.direction,
            ),
            MailSortKey::Flagged => directed(
                a.row.flags.flagged().cmp(&b.row.flags.flagged()),
                self.direction,
            ),
        };
        primary.then_with(|| {
            // Newest first, undated last, then identity descending: `list_mail`'s own order.
            (b.row.date_utc, b.account, b.scope, &b.row.key).cmp(&(
                a.row.date_utc,
                a.account,
                a.scope,
                &a.row.key,
            ))
        })
    }
}

/// One row as [`MailOrder::compare`] ranks it.
#[derive(Debug)]
pub struct Ranked<'a, S: ?Sized> {
    /// The stored row.
    pub row: &'a MailRow,
    /// The account it belongs to.
    pub account: &'a AccountId,
    /// The backend's storage partition the row lives in.
    pub scope: &'a S,
}

impl<S: ?Sized> Clone for Ranked<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: ?Sized> Copy for Ranked<'_, S> {}

/// The rank [`MailSortKey::Importance`] orders by: low `0`, normal `1`, high `2`.
#[must_use]
pub fn importance_rank(importance: Importance) -> u8 {
    match importance {
        Importance::Low => 0,
        Importance::Normal => 1,
        Importance::High => 2,
    }
}

fn directed(ordering: Ordering, direction: SortDirection) -> Ordering {
    match direction {
        SortDirection::Ascending => ordering,
        SortDirection::Descending => ordering.reverse(),
    }
}

/// `direction` over present values, an absent one after every present one.
fn last_when_absent<T: Ord>(a: Option<T>, b: Option<T>, direction: SortDirection) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => directed(a.cmp(&b), direction),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The text [`MailSortKey::Sender`] orders by: the display name when it has one that is not
/// blank, else the address, folded by [`sort_text`]. `None` for a message with neither.
#[must_use]
pub fn sender_sort_key(name: Option<&str>, addr: Option<&str>) -> Option<String> {
    [name, addr]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(sort_text)
}

/// The text [`MailSortKey::Subject`] orders by: the subject without the leading `Re:`, `Fw:` and
/// `Fwd:` a reply or forward adds (any case, repeated), folded by [`sort_text`], so a
/// conversation's replies sort beside its first message. `None` for a subject that is absent or
/// nothing but prefixes.
///
/// The prefixes are RFC 5256's base-subject set (§2.1); a translated prefix some clients write
/// (`AW:`, `SV:`) is part of the subject.
#[must_use]
pub fn subject_sort_key(subject: Option<&str>) -> Option<String> {
    let mut rest = subject?.trim();
    while let Some((head, tail)) = rest.split_once(':')
        && ["re", "fw", "fwd"]
            .iter()
            .any(|prefix| head.trim_end().eq_ignore_ascii_case(prefix))
    {
        rest = tail.trim_start();
    }
    (!rest.is_empty()).then(|| sort_text(rest))
}

/// Folds `text` for ordering: compatibility-decomposed (NFKD), combining marks dropped and
/// lowercased, so `Émile` sorts beside `emma` and not after `Zoë`.
#[must_use]
pub fn sort_text(text: &str) -> String {
    const NFKD: icu_normalizer::DecomposingNormalizerBorrowed<'static> =
        icu_normalizer::DecomposingNormalizerBorrowed::new_nfkd();
    NFKD.normalize(text)
        .chars()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The combining-mark blocks an NFKD decomposition of Latin, Greek and Cyrillic text leaves its
/// diacritics in.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

#[cfg(test)]
#[path = "list_order_tests.rs"]
mod tests;
