//! What [`QueryPage`] promises of the pages of a list together, over many small lists: mailboxes
//! that cannot be read for a page, and messages moved and filed between two pages.

use core::num::NonZeroU32;
use std::collections::BTreeSet;

use engine_core::{ids::AccountId, mail::Message, membership::Memberships};

use super::*;

/// Numbers that look random and are the same on every run (an xorshift).
struct Dice(u64);

impl Dice {
    /// One of `0..sides`.
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % sides
    }
}

const MAILBOXES: [&str; 3] = ["archive", "inbox", "project"];

struct Filed {
    account: &'static str,
    key: String,
    /// Few enough that many messages share one.
    second: usize,
    mailboxes: BTreeSet<&'static str>,
}

impl Filed {
    fn row(&self) -> MailListRow {
        let mailboxes = self.mailboxes.iter().map(|id| (*id).try_into().unwrap());
        let filed = Memberships::new(mailboxes).unwrap();
        let mut message = Message::new(self.key.as_str().try_into().unwrap(), filed);
        let at = format!("2026-03-10T09:00:0{}Z", self.second);
        message.received_at = Some(at.parse().unwrap());
        MailListRow::project(&self.account.try_into().unwrap(), &message)
    }
}

/// Up to `limit` rows of `source` after its place, as an answerer gives them. One that has a copy
/// gives them back to the second `held`.
fn answer(
    mail: &[Filed],
    source: &MailSource,
    walk: &Walk,
    limit: usize,
    held: Option<usize>,
) -> SourceAnswer {
    let since: Option<UtcDateTime> =
        held.map(|second| format!("2026-03-10T09:00:0{second}Z").parse().unwrap());
    let mut rows: Vec<MailListRow> = mail.iter().map(Filed::row).collect();
    rows.retain(|row| {
        row.account == source.account
            && row.mailboxes.contains(&source.mailbox)
            && row.mail.date_utc >= since
            && walk
                .after(source)
                .is_none_or(|place| row.position() < *place)
    });
    rows.sort_by_key(|row| core::cmp::Reverse(row.position()));
    let more = rows.len() > limit;
    rows.truncate(limit);
    let entries = rows.into_iter().map(|row| SourceEntry::Row(Box::new(row)));
    SourceAnswer::Rows(SourceRows {
        entries: entries.collect(),
        more,
        reach: since.map_or(Reach::Whole, Reach::Since),
        total: None,
        unplaced: Vec::new(),
    })
}

/// What happens while a list is read.
#[derive(Clone, Copy, Default)]
struct Events {
    /// Mailboxes cannot be read for a page.
    outages: bool,
    /// Messages are filed elsewhere between two pages.
    moves: bool,
    /// It begins in a store that holds each mailbox back to a depth of its own, and goes on at the
    /// server where that has no more.
    copy: bool,
}

/// Reads one list to its end.
fn read_a_list(seed: u64, events: Events) {
    let Events {
        outages,
        moves,
        mut copy,
    } = events;
    let mut dice = Dice(seed * 0x9E37_79B9 + 1);
    let mut mail: Vec<Filed> = (0..dice.roll(14))
        .map(|n| Filed {
            account: ["a", "b"][dice.roll(2)],
            // The same keys in both accounts.
            key: format!("k{}", n / 2),
            second: n / 2 % 4,
            mailboxes: BTreeSet::from([MAILBOXES[dice.roll(3)], MAILBOXES[dice.roll(3)]]),
        })
        .collect();
    let mut keys = BTreeSet::new();
    mail.retain(|m| keys.insert((m.account, m.key.clone())));
    let sources = ["a", "b"].into_iter().flat_map(|account| {
        let source =
            move |id: &str| MailSource::new(account.try_into().unwrap(), id.try_into().unwrap());
        MAILBOXES.map(source)
    });
    let query = MailListQuery::newest(sources);
    let depths = query.sources.iter().map(|_| dice.roll(4));
    let depths: Vec<usize> = depths.collect();
    let limit = 1 + dice.roll(4);
    let now = "2026-04-01T12:00:00Z".parse().unwrap();
    let mut request =
        PageRequest::first(NonZeroU32::new(u32::try_from(limit).unwrap()).unwrap(), now);

    let mut given: Vec<(MailPosition, AccountId)> = Vec::new();
    let mut flagged = false;
    for turn in 0..200 {
        let walk = Walk::resume(&query, &request).unwrap();
        let answers = query.sources.iter().zip(&depths).map(|(source, depth)| {
            let away = outages && turn < 6 && dice.roll(3) == 0;
            let answer = if away {
                SourceAnswer::Unavailable(Unavailable::NotServed)
            } else {
                answer(&mail, source, &walk, limit, copy.then_some(*depth))
            };
            (source.clone(), answer)
        });
        let answers = answers.collect();
        let page = merge(&query, &request, walk, answers);
        flagged |= page.reaches_above;
        copy &= page.more;
        let rows = page.rows.iter();
        given.extend(rows.map(|row| (row.position(), row.account.clone())));
        if !flagged {
            let in_order = given.is_sorted_by(|above, below| above > below);
            assert!(in_order, "seed {seed}: {given:?}");
        }
        if moves && !mail.is_empty() {
            let one = dice.roll(mail.len());
            mail[one].mailboxes = BTreeSet::from([MAILBOXES[dice.roll(3)]]);
        }
        request.continuation = page.next;
        if request.continuation.is_none() {
            break;
        }
    }
    assert_eq!(request.continuation, None, "seed {seed}: it ends");
    if moves && flagged {
        return;
    }
    let once: BTreeSet<_> = given.iter().cloned().collect();
    assert_eq!(once.len(), given.len(), "seed {seed}: none twice");
    let all = mail.iter().map(|m| (m.row().position(), m.row().account));
    assert_eq!(once, all.collect(), "seed {seed}: none left out");
}

fn read_lists(events: Events) {
    for seed in 1..400 {
        read_a_list(seed, events);
    }
}

#[test]
fn a_list_is_in_order_with_every_message_once_whatever_is_moved_meanwhile() {
    read_lists(Events {
        moves: true,
        ..Events::default()
    });
}

#[test]
fn a_list_goes_on_from_copies_that_end_at_different_depths_in_order() {
    read_lists(Events {
        moves: true,
        copy: true,
        ..Events::default()
    });
}

#[test]
fn a_mailbox_that_was_away_repeats_nothing_and_loses_nothing() {
    read_lists(Events {
        outages: true,
        ..Events::default()
    });
}

#[test]
fn out_of_order_twice_or_missing_is_only_ever_with_a_flagged_page() {
    read_lists(Events {
        outages: true,
        moves: true,
        copy: true,
    });
}
