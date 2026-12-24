//! What happens to the mail of a list while it is read, by numbers that are the same on every run.

use std::collections::BTreeSet;

use super::fakes::Filed;

/// Numbers that look random and are the same on every run (an xorshift).
pub(super) struct Dice(pub(super) u64);

impl Dice {
    /// One of `0..sides`.
    pub(super) fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn mailbox(&mut self) -> &'static str {
        MAILBOXES[self.roll(3)]
    }
}

pub(super) const ACCOUNTS: [&str; 2] = ["a", "b"];
pub(super) const MAILBOXES: [&str; 3] = ["archive", "inbox", "project"];
/// Nothing happens to a list from this page on, so it comes to an end.
pub(super) const QUIET: usize = 16;

/// What may happen while a list is read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// A mailbox cannot be read for a page: its server fails, or no sync of it has finished.
    Outage,
    /// A message is filed elsewhere between two pages.
    Move,
    /// A message arrives between two pages, or is filed from outside the list, at any date.
    Arrival,
    /// The store learns of what happened some pages later.
    Lag,
    /// No server lists the second account.
    Unserved,
    /// The second account's server refuses for good.
    Refused,
    /// The servers read no more than a few messages of one second.
    Crowd,
    /// Some pages are read from the store or from the servers alone.
    Alone,
    /// The store holds a mailbox further back between two pages, or drops some of its older mail.
    Depth,
    /// An account's server is not given for a page, or has nobody signed in to it.
    Connecting,
}

/// The mail there is, and what the store has of it.
pub(super) struct Mail {
    pub(super) server: Vec<Filed>,
    pub(super) store: Vec<Filed>,
}

impl Mail {
    pub(super) fn some(dice: &mut Dice) -> Self {
        let filed = |n: usize| Filed {
            account: ACCOUNTS[dice.roll(2)],
            // The same keys in both accounts.
            key: format!("k{}", n / 2),
            day: n / 2 % 4,
            mailboxes: BTreeSet::from([dice.mailbox(), dice.mailbox()]),
            is_settled: true,
        };
        let mut server: Vec<Filed> = (0..14).map(filed).collect();
        server.truncate(dice.roll(15));
        let mut keys = BTreeSet::new();
        server.retain(|m| keys.insert((m.account, m.key.clone())));
        Self {
            store: server.clone(),
            server,
        }
    }

    /// What happens between two pages.
    pub(super) fn pass_time(&mut self, dice: &mut Dice, turn: usize, events: &[Event]) {
        if turn < QUIET {
            if events.contains(&Event::Move) && !self.server.is_empty() {
                let one = dice.roll(self.server.len());
                self.server[one].mailboxes = BTreeSet::from([dice.mailbox(), dice.mailbox()]);
                self.server[one].is_settled = false;
            }
            if events.contains(&Event::Arrival) && dice.roll(3) == 0 {
                self.server.push(Filed {
                    account: ACCOUNTS[dice.roll(2)],
                    key: format!("n{turn}"),
                    day: dice.roll(5),
                    mailboxes: BTreeSet::from([dice.mailbox()]),
                    is_settled: false,
                });
            }
        }
        if !events.contains(&Event::Lag) || turn >= QUIET || dice.roll(4) == 0 {
            self.store.clone_from(&self.server);
        }
    }
}
