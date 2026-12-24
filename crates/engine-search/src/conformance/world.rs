//! The mail a case is about, as an answerer under test has to set it up.

use core::num::NonZeroU32;
use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    mail::Message,
    membership::Memberships,
    sync::{MailboxWindows, SyncWindow},
};

use crate::{MailListQuery, MailSource, PageRequest};

/// Everything there is, at the moment one page is asked for.
///
/// An answerer under test is built anew from it for **every** page, so nothing but the
/// continuation carries over from the page before: what another process would have.
#[derive(Debug, Clone, Default)]
pub struct World {
    mail: Vec<Mail>,
    away: BTreeSet<MailSource>,
    held: BTreeMap<AccountId, MailboxWindows>,
    unserved: BTreeSet<AccountId>,
    failing: BTreeMap<AccountId, FailureClass>,
}

/// The mailboxes every account has. A list may name another, which no account has.
pub const MAILBOXES: [&str; 5] = ["inbox", "project", "archive", "sent", "elsewhere"];

/// One message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    /// The account it is in.
    pub account: &'static str,
    /// The mailboxes it is filed in.
    pub mailboxes: Vec<&'static str>,
    /// Its provider key.
    pub key: String,
    /// When it arrived, where the server says.
    pub received_at: Option<String>,
}

impl Mail {
    /// The message as an adapter would have normalized it.
    ///
    /// # Panics
    ///
    /// On an id or date no adapter would give.
    #[must_use]
    pub fn message(&self) -> Message {
        let mailboxes = self.mailboxes.iter().map(|id| mailbox(id));
        let mut message = Message::new(
            self.key.as_str().try_into().expect("a message id"),
            Memberships::new(mailboxes).expect("a message is filed somewhere"),
        );
        let received_at = self.received_at.as_ref();
        message.received_at = received_at.map(|at| at.parse().expect("an arrival"));
        message
    }
}

impl World {
    /// The messages of `account`, in the order an answerer under test is to be given them. It is
    /// not the list's order, and messages of one instant stand in it otherwise than their keys
    /// sort: a scripted server answers equal dates as it holds them.
    #[must_use]
    pub fn mail(&self, account: &AccountId) -> Vec<Mail> {
        let of = |mail: &&Mail| mail.account == account.as_str();
        self.mail.iter().filter(of).cloned().collect()
    }

    /// Whether `source` can be read. One that cannot is a server that fails for it, or a mailbox
    /// no pass has filled in a store.
    #[must_use]
    pub fn answers(&self, source: &MailSource) -> bool {
        !self.away.contains(source)
    }

    /// How far back a **copy** of `account`'s mail goes, which says nothing about the mail itself:
    /// a store under test holds what these windows admit and has recorded that depth. Whoever
    /// answers from the server's own mail passes this by.
    #[must_use]
    pub fn held(&self, account: &AccountId) -> MailboxWindows {
        self.held.get(account).cloned().unwrap_or_default()
    }

    /// Whether a server answers lists for `account`. A copy of its mail says nothing of that, and
    /// answers all the same.
    #[must_use]
    pub fn serves(&self, account: &AccountId) -> bool {
        !self.unserved.contains(account)
    }

    /// How every request to `account`'s server fails, where it does. A copy of its mail answers all
    /// the same.
    #[must_use]
    pub fn failure(&self, account: &AccountId) -> Option<FailureClass> {
        self.failing.get(account).copied()
    }

    /// The same mail with every copy of it whole, for a store that stands in for the servers.
    #[must_use]
    pub fn whole(&self) -> Self {
        Self {
            held: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// The same mail with the copy of every account held back to `day`, for a case that says
    /// nothing of copies.
    ///
    /// # Panics
    ///
    /// When `day` is no date.
    #[must_use]
    pub fn held_everywhere_since(mut self, day: &str) -> Self {
        let accounts: BTreeSet<&str> = self.mail.iter().map(|mail| mail.account).collect();
        for account in accounts {
            self = self.held_since(account, day, &[]);
        }
        self
    }

    pub(super) fn with(mut self, account: &'static str, mail: &[(&str, &str)]) -> Self {
        let mail = mail.iter().map(|(key, received_at)| Mail {
            account,
            mailboxes: vec!["inbox"],
            key: (*key).to_owned(),
            received_at: Some((*received_at).to_owned()),
        });
        self.mail.extend(mail);
        self
    }

    /// Takes away what the server says of when `key` arrived.
    pub(super) fn undated(mut self, key: &str) -> Self {
        let mail = self.mail.iter_mut().find(|mail| mail.key == key);
        mail.expect("the message is there").received_at = None;
        self
    }

    pub(super) fn filed(mut self, key: &str, mailboxes: &[&'static str]) -> Self {
        let mail = self.mail.iter_mut().find(|mail| mail.key == key);
        mailboxes.clone_into(&mut mail.expect("the message is there").mailboxes);
        self
    }

    pub(super) fn without(mut self, key: &str) -> Self {
        let before = self.mail.len();
        self.mail.retain(|mail| mail.key != key);
        assert_eq!(self.mail.len() + 1, before, "{key} was there to remove");
        self
    }

    pub(super) fn with_away(mut self, account: &str, mailbox: &str) -> Self {
        self.away.insert(source(account, mailbox));
        self
    }

    pub(super) fn with_unserved(mut self, account: &str) -> Self {
        self.unserved.insert(self::account(account));
        self
    }

    pub(super) fn with_failing(mut self, account: &str, class: FailureClass) -> Self {
        self.failing.insert(self::account(account), class);
        self
    }

    /// Holds a copy of `account` back to `since`, and `deeper` mailboxes over their whole history.
    pub(super) fn held_since(mut self, account: &str, since: &str, deeper: &[&str]) -> Self {
        let account_window = SyncWindow::since(since.parse().expect("a date"));
        let windows = deeper
            .iter()
            .fold(MailboxWindows::new(account_window), |windows, id| {
                windows.deepen(mailbox(id), SyncWindow::full())
            });
        self.held.insert(self::account(account), windows);
        self
    }
}

pub(super) fn account(id: &str) -> AccountId {
    id.try_into().expect("an account id")
}

fn mailbox(id: &str) -> MailboxId {
    id.try_into().expect("a mailbox id")
}

/// `mailbox` of `account`.
pub(super) fn source(account: &str, mailbox: &str) -> MailSource {
    MailSource::new(self::account(account), self::mailbox(mailbox))
}

/// `mailboxes` of account `a`.
pub(super) fn mailboxes_of_a(mailboxes: &[&str]) -> MailListQuery {
    MailListQuery::newest(mailboxes.iter().map(|mailbox| source("a", mailbox)))
}

/// The inboxes of `accounts`.
pub(super) fn inboxes(accounts: &[&str]) -> MailListQuery {
    MailListQuery::newest(accounts.iter().map(|account| source(account, "inbox")))
}

/// The first page of `limit` rows, asked for at the suite's own time.
pub(super) fn first(limit: u32) -> PageRequest {
    let now = "2026-04-01T12:00:00Z".parse().expect("an instant");
    PageRequest::first(NonZeroU32::new(limit).expect("a limit"), now)
}

/// The fourteen days most cases read: one account's inbox, three messages of one second in it.
pub(super) fn fortnight() -> World {
    World::default().with(
        "a",
        &[
            ("m07", "2026-03-16T09:00:00Z"),
            ("m03", "2026-03-18T09:00:00Z"),
            ("m01", "2026-03-20T09:00:00Z"),
            ("m05", "2026-03-18T09:00:00Z"),
            ("m04", "2026-03-18T09:00:00Z"),
            ("m02", "2026-03-19T09:00:00Z"),
            ("m06", "2026-03-17T09:00:00Z"),
            ("m14", "2026-03-09T09:00:00Z"),
            ("m08", "2026-03-15T09:00:00Z"),
            ("m10", "2026-03-13T09:00:00Z"),
            ("m09", "2026-03-14T09:00:00Z"),
            ("m12", "2026-03-11T09:00:00Z"),
            ("m11", "2026-03-12T09:00:00Z"),
        ],
    )
}

/// Which account each message is in, checked beside the keys where a case spans several.
pub(super) fn owners(world: &World) -> BTreeMap<String, &'static str> {
    let owner = |mail: &Mail| (mail.key.clone(), mail.account);
    world.mail.iter().map(owner).collect()
}
