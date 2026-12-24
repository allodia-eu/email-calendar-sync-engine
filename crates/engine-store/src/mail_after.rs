//! One mailbox's messages from a place in its list on: what a paged list is read from.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{MailListRow, MailPosition},
    search_index::MailRow,
    sync::{StampedCursor, SyncScope, SyncState},
    time::UtcDateTime,
};

use crate::error::Result;

/// The read a paged list of mail is answered from.
///
/// Apart from [`StoreRead`](crate::StoreRead), whose lists are windows cut from the top: this one
/// starts anywhere, and says how much of a mailbox the store can speak for.
#[async_trait]
pub trait MailAfter: Send + Sync {
    /// What the store holds from each of `places` on, in their order: up to `limit` rows each.
    ///
    /// **All of it is one view of the store.** A message a sync moves from one of the mailboxes to
    /// another is in the answer for the one or the other, and never in neither.
    ///
    /// The order is [`MailPosition`]'s reversed: newest arrival first, equal dates by provider key
    /// descending, undated mail last. A place costs the rows given for it, however far down the
    /// list it is.
    ///
    /// Only what a finished pass vouches for is given ([`HeldMail`]): in a copy that holds the
    /// mailbox back to a date, a row older than that is left out, although the store may have one.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`](crate::StoreError::Backend) on a backend failure or a
    /// corrupt stored value.
    async fn mail_after(&self, places: &[MailPlace], limit: usize) -> Result<Vec<HeldMail>>;
}

/// Where to read one mailbox from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailPlace {
    /// The account.
    pub account: AccountId,
    /// Its mailbox.
    pub mailbox: MailboxId,
    /// The place the rows come after, or `None` for the top of the list. It is a place and not a
    /// message: no row has to be at it.
    pub after: Option<MailPosition>,
}

/// What a store holds of a mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldMail {
    /// The account had no such mailbox as of its last sync: a finished pass over its mailboxes does
    /// not name it, and no stored message is filed in it.
    NoSuchMailbox,
    /// No pass over the mail the mailbox is in has finished here. Some of it may be stored, and
    /// nothing says what is missing.
    NotHeld,
    /// The rows asked for.
    Held {
        /// The rows, in the list's order.
        rows: Vec<MailListRow>,
        /// Whether the store holds further rows after them, within what it speaks for.
        more: bool,
        /// The instant the store holds everything from, or `None` when it holds the whole mailbox.
        since: Option<UtcDateTime>,
    },
}

/// How much of a mailbox's mail one scope holds, by the depth recorded with its cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldDepth {
    /// The instant everything is held from, or `None` for the whole history.
    pub since: Option<UtcDateTime>,
}

impl HeldDepth {
    /// How much of `mailbox` is held by `scope`, a scope of its account whose stored cursor is
    /// `cursor`. `None` where the scope holds no mail of it, or no pass over the scope has
    /// recorded a cursor.
    ///
    /// The depth is a date, and everything is held from the instant that day begins in UTC: that is
    /// what every adapter fetches. One whose server compares days of its own (IMAP `SINCE`, RFC
    /// 9051 §6.4.4) searches a day further, so that no zone leaves out mail of the first.
    #[must_use]
    pub fn of(scope: &SyncScope, cursor: Option<&SyncState>, mailbox: &MailboxId) -> Option<Self> {
        let holds_mail = scope.object_kind() == Some(engine_core::sync::ObjectKind::Message);
        if !holds_mail || scope.folder().is_some_and(|folder| folder != mailbox) {
            return None;
        }
        let covered = StampedCursor::parse(cursor?.clone());
        let Some(floor) = covered.covered().window_for(mailbox).floor() else {
            return Some(Self { since: None });
        };
        let since = UtcDateTime::new(floor.year(), floor.month(), floor.day(), 0, 0, 0).ok()?;
        Some(Self { since: Some(since) })
    }

    /// Whether a stored row is within what is held. An undated one is at the end of the list, so
    /// only the whole history reaches it.
    #[must_use]
    pub fn reaches(self, row: &MailRow) -> bool {
        self.since
            .is_none_or(|since| row.date_utc.is_some_and(|date| date >= since))
    }

    /// The depth of a mailbox that two scopes hold: what both do.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        Self {
            since: self.since.max(other.since),
        }
    }
}

#[cfg(test)]
mod tests {
    use engine_core::{
        ids::ProviderKey,
        sync::{MailboxWindows, SyncWindow},
    };

    use super::*;

    fn account() -> AccountId {
        "a".try_into().unwrap()
    }

    fn mailbox(id: &str) -> MailboxId {
        MailboxId::new(ProviderKey::new(id).unwrap())
    }

    fn imap(folder: &str) -> SyncScope {
        SyncScope::ImapMailbox {
            account: account(),
            mailbox: mailbox(folder),
        }
    }

    fn since(date: &str) -> SyncWindow {
        SyncWindow::since(date.parse().unwrap())
    }

    fn stamped(windows: MailboxWindows) -> SyncState {
        StampedCursor::new(SyncState::new("c"), windows).to_state()
    }

    fn held_from(instant: &str) -> HeldDepth {
        let since = Some(instant.parse().unwrap());
        HeldDepth { since }
    }

    #[test]
    fn a_scope_speaks_for_its_own_mail_once_a_pass_has_finished() {
        let whole = SyncState::new("c");
        let gmail = SyncScope::GmailMessages { account: account() };
        let list = SyncScope::ImapMailboxList { account: account() };
        let of = |scope: &SyncScope, cursor: Option<&SyncState>| {
            HeldDepth::of(scope, cursor, &mailbox("INBOX"))
        };
        assert_eq!(
            of(&imap("INBOX"), Some(&whole)),
            Some(HeldDepth { since: None })
        );
        assert_eq!(of(&gmail, Some(&whole)), Some(HeldDepth { since: None }));
        assert_eq!(of(&imap("Sent"), Some(&whole)), None);
        assert_eq!(of(&list, Some(&whole)), None);
        assert_eq!(of(&imap("INBOX"), None), None);
    }

    #[test]
    fn a_windowed_scope_is_whole_from_the_day_its_depth_names() {
        let jmap = SyncScope::JmapType {
            account: account(),
            data_type: engine_core::sync::JmapDataType::Email,
        };
        let windows = MailboxWindows::new(since("2026-03-15"));
        let cursor = stamped(windows.clone().deepen(mailbox("sent"), since("2025-03-15")));
        let of =
            |scope: &SyncScope, folder: &str| HeldDepth::of(scope, Some(&cursor), &mailbox(folder));
        assert_eq!(of(&jmap, "inbox"), Some(held_from("2026-03-15T00:00:00Z")));
        assert_eq!(of(&jmap, "sent"), Some(held_from("2025-03-15T00:00:00Z")));
        assert_eq!(
            of(&imap("inbox"), "inbox"),
            Some(held_from("2026-03-15T00:00:00Z"))
        );
        // While it widens, what it held before is what it can speak for.
        let widening = StampedCursor::new(SyncState::new("c"), windows)
            .widening_to(MailboxWindows::default())
            .to_state();
        assert_eq!(
            HeldDepth::of(&jmap, Some(&widening), &mailbox("inbox")),
            Some(held_from("2026-03-15T00:00:00Z"))
        );
    }

    #[test]
    fn two_scopes_hold_together_what_both_do() {
        let whole = HeldDepth { since: None };
        let march = held_from("2026-03-15T00:00:00Z");
        let april = held_from("2026-04-15T00:00:00Z");
        assert_eq!(whole.and(march), march);
        assert_eq!(april.and(march), april);
    }
}
