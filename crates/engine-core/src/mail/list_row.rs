//! One row of a mail list, and where it stands in a list read newest first.

use crate::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Category, Keyword, LabelId, LabelMailboxes, Message},
    search_index::{MailRow, project_message},
    time::UtcDateTime,
};

/// One row of a mail list read: the stored [`MailRow`], the account it belongs to, and the
/// collections it is filed in.
///
/// The account is carried per row because one read spans several of them: an "all inboxes" view
/// is one query, not a loop with a merge in the caller. The mailboxes are carried because a host
/// decides what is in the *viewed* folder, and a message's placement is a separate axis from its
/// identity (JMAP objects hold several memberships; two IMAP copies are distinct objects with one
/// each).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailListRow {
    /// The account the message belongs to.
    pub account: AccountId,
    /// The mailboxes/labels the message is filed in.
    pub mailboxes: Vec<MailboxId>,
    /// Every keyword on the message: the system ones the row's `flags` also carries as a
    /// bitfield, and any user keyword or provider label.
    ///
    /// Carried because this read is the message's **whole mutable state**, not only the part a
    /// list paints: the stored payload deliberately holds none of it, so anything rebuilding a
    /// `Message` from storage gets the complete set here rather than from a second read that
    /// could be forgotten.
    pub keywords: Vec<Keyword>,
    /// Every category on the message; empty where the provider keeps none.
    pub categories: Vec<Category>,
    /// The stored row.
    pub mail: MailRow,
}

impl MailListRow {
    /// Projects a normalized message into the list row the store would have written for it.
    ///
    /// A host that watches a sync stream sees whole [`Message`]s go by
    /// and has to place them in a list it is already holding. Doing that means projecting them the
    /// way the store does, so it happens here, through the same [`project_message`], and not a
    /// second time in each host with its own idea of what a row's sender or preview is.
    ///
    /// The columns only a store knows are left empty: a derived thread, a computed preview, and
    /// the date of a message that has no `received_at`. A message a sync has committed carries
    /// the last one.
    #[must_use]
    pub fn project(account: &AccountId, message: &Message) -> Self {
        Self {
            account: account.clone(),
            mailboxes: message.mailboxes.iter().cloned().collect(),
            keywords: message.keywords.iter().cloned().collect(),
            categories: message.categories.iter().cloned().collect(),
            mail: project_message(message).row,
        }
    }

    /// The message's labels, on whichever axis its provider keeps them ([`LabelId`]).
    /// `label_mailboxes` is its account's, from the account's mailbox list.
    #[must_use]
    pub fn labels(&self, label_mailboxes: &LabelMailboxes) -> Vec<LabelId> {
        label_mailboxes.labels_of(&self.keywords, &self.mailboxes, &self.categories)
    }

    /// Where the row stands in a list of its mailbox.
    #[must_use]
    pub fn position(&self) -> MailPosition {
        MailPosition {
            date: self.mail.date_utc,
            key: self.mail.key.clone(),
        }
    }
}

/// Where a message stands in one mailbox's list: when it arrived, then its provider key.
///
/// The derived `Ord` is **oldest first**, and a list read newest first is its exact reverse: the
/// newest arrival first, two of the same instant by their keys' bytes descending, and a message
/// with no date after every dated one. The key makes the order total, so a position still names a
/// place in the list after its own message has gone.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MailPosition {
    /// When the message arrived ([`MailRow::date_utc`]).
    pub date: Option<UtcDateTime>,
    /// Its provider key.
    pub key: ProviderKey,
}

/// Where the rows of a list read newest first start. No message has to be there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ListStart {
    /// At the newest.
    Top,
    /// After this position: where a page left off.
    After(MailPosition),
    /// With the newest that arrived before this instant: below a copy that holds everything from
    /// it on.
    Before(UtcDateTime),
}

impl ListStart {
    /// Whether a message at `position` is among the rows that start here.
    #[must_use]
    pub fn admits(&self, position: &MailPosition) -> bool {
        match self {
            Self::Top => true,
            Self::After(after) => position < after,
            // Undated mail is older than any instant.
            Self::Before(instant) => position.date < Some(*instant),
        }
    }

    /// Whether this is nearer the top of the list than `other`: there can be a message that is
    /// among the rows that start here and not among those that start there.
    #[must_use]
    pub fn is_above(&self, other: &Self) -> bool {
        // An instant without a key stands below every message that arrived at it.
        fn standing(start: &ListStart) -> Option<(Option<UtcDateTime>, Option<&ProviderKey>)> {
            match start {
                ListStart::Top => None,
                ListStart::After(after) => Some((after.date, Some(&after.key))),
                ListStart::Before(instant) => Some((Some(*instant), None)),
            }
        }
        match (standing(self), standing(other)) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(this), Some(other)) => this > other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(date: Option<&str>, key: &str) -> MailPosition {
        MailPosition {
            date: date.map(|date| date.parse().unwrap()),
            key: ProviderKey::new(key).unwrap(),
        }
    }

    #[test]
    fn a_list_is_newest_first_then_by_key_bytes_with_undated_mail_last() {
        let mut list = vec![
            at(None, "z"),
            at(Some("2026-03-01T00:00:00Z"), "a"),
            at(Some("2026-03-02T00:00:00Z"), "B"),
            at(Some("2026-03-02T00:00:00Z"), "a"),
            at(Some("2026-03-02T00:00:00.5Z"), "a"),
            at(None, "a"),
            at(Some("2026-03-02T00:00:00Z"), "\u{e9}"),
        ];
        list.sort_by(|a, b| b.cmp(a));
        assert_eq!(
            list,
            [
                at(Some("2026-03-02T00:00:00.5Z"), "a"),
                at(Some("2026-03-02T00:00:00Z"), "\u{e9}"),
                at(Some("2026-03-02T00:00:00Z"), "a"),
                at(Some("2026-03-02T00:00:00Z"), "B"),
                at(Some("2026-03-01T00:00:00Z"), "a"),
                at(None, "z"),
                at(None, "a"),
            ]
        );
    }

    #[test]
    fn a_start_admits_what_is_below_it_and_starts_are_told_apart_by_that() {
        let list = [
            at(Some("2026-03-02T00:00:00.5Z"), "a"),
            at(Some("2026-03-02T00:00:00Z"), "b"),
            at(Some("2026-03-02T00:00:00Z"), "a"),
            at(Some("2026-03-01T00:00:00Z"), "z"),
            at(None, "b"),
            at(None, "a"),
        ];
        let after = |n: usize| ListStart::After(list[n].clone());
        // From the top of the list down, with how many of its messages are above each.
        let starts = [
            (ListStart::Top, 0),
            (after(0), 1),
            (after(1), 2),
            (after(2), 3),
            (
                ListStart::Before("2026-03-02T00:00:00Z".parse().unwrap()),
                3,
            ),
            (after(3), 4),
            (
                ListStart::Before("2026-03-01T00:00:00Z".parse().unwrap()),
                4,
            ),
            (after(4), 5),
            (after(5), 6),
        ];
        for (n, (start, above)) in starts.iter().enumerate() {
            let admitted = list.iter().filter(|position| start.admits(position));
            assert_eq!(admitted.count(), list.len() - above, "{start:?}");
            for (m, (other, _)) in starts.iter().enumerate() {
                assert_eq!(start.is_above(other), n < m, "{start:?} {other:?}");
            }
        }
    }

    #[test]
    fn a_row_stands_where_its_date_and_key_say() {
        let account = AccountId::try_from("a").unwrap();
        let mut message = Message::new(
            "m1".try_into().unwrap(),
            crate::membership::Memberships::of_one("inbox".try_into().unwrap()),
        );
        message.received_at = Some("2026-03-02T00:00:00Z".parse().unwrap());
        assert_eq!(
            MailListRow::project(&account, &message).position(),
            at(Some("2026-03-02T00:00:00Z"), "m1")
        );
    }
}
