//! What [`QueryPage`] promises of the pages of a list together, over many small lists read as a
//! host reads one (the [`page`](crate::page) module), while all that may happen to them does.

use core::num::NonZeroU32;
use std::collections::BTreeSet;

use engine_core::{mail::Message, membership::Memberships};

use super::*;

#[path = "merge_promise_checks.rs"]
mod checks;
use checks::{Given, Kept, Read};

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

    fn mailbox(&mut self) -> &'static str {
        MAILBOXES[self.roll(3)]
    }
}

const ACCOUNTS: [&str; 2] = ["a", "b"];
const MAILBOXES: [&str; 3] = ["archive", "inbox", "project"];
/// Nothing happens to a list from this page on, so it comes to an end.
const QUIET: usize = 16;

#[derive(Clone)]
struct Filed {
    account: &'static str,
    key: String,
    /// Few enough that many messages share one.
    second: usize,
    mailboxes: BTreeSet<&'static str>,
}

fn second(second: usize) -> UtcDateTime {
    format!("2026-03-10T09:00:0{second}Z").parse().unwrap()
}

impl Filed {
    fn row(&self) -> MailListRow {
        let mailboxes = self.mailboxes.iter().map(|id| (*id).try_into().unwrap());
        let filed = Memberships::new(mailboxes).unwrap();
        let mut message = Message::new(self.key.as_str().try_into().unwrap(), filed);
        message.received_at = Some(second(self.second));
        MailListRow::project(&self.account.try_into().unwrap(), &message)
    }

    fn is_in(&self, source: &MailSource) -> bool {
        let mailbox = source.mailbox.key().as_str();
        self.account == source.account.as_str() && self.mailboxes.contains(mailbox)
    }
}

/// What may happen while a list is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    /// A mailbox cannot be read for a page.
    Outage,
    /// A message is filed elsewhere between two pages.
    Move,
    /// A message arrives between two pages, or is filed from outside the list, at any date.
    Arrival,
    /// The host has a store, which holds each mailbox back to a depth of its own.
    Held,
    /// The store learns of what happened some pages later.
    Lag,
    /// No server lists the second account.
    Unserved,
    /// The servers read no more than a few messages of one second.
    Crowd,
}
use Event::{Arrival, Crowd, Held, Lag, Move, Outage, Unserved};

/// Up to `limit` rows of `source` after its place, as an answerer that has `mail` gives them: a
/// copy down to the second `since`, a server `bound` messages of one second.
fn answer(
    mail: &[Filed],
    source: &MailSource,
    place: Option<&MailPosition>,
    limit: usize,
    since: Option<usize>,
    bound: Option<usize>,
) -> SourceAnswer {
    let held = mail
        .iter()
        .filter(|m| m.is_in(source) && since.is_none_or(|since| m.second >= since));
    let is_crowded = |at: &UtcDateTime| {
        let of_it = held.clone().filter(|m| second(m.second) == *at).count();
        bound.is_some_and(|bound| of_it > bound)
    };
    let mut rows: Vec<MailListRow> = held.clone().map(Filed::row).collect();
    rows.retain(|row| place.is_none_or(|place| row.position() < *place));
    rows.sort_by_key(|row| core::cmp::Reverse(row.position()));
    let mut more = rows.len() > limit;
    rows.truncate(limit);
    let mut reach = since.map_or(Reach::Whole, |since| Reach::Since(second(since)));
    // The second of the place is read again, to order what is left of it.
    let here = place.and_then(|place| place.date).into_iter();
    let mut seconds = here.chain(rows.iter().filter_map(|row| row.mail.date_utc));
    if let Some(at) = seconds.find(is_crowded) {
        rows.retain(|row| row.mail.date_utc > Some(at));
        more = false;
        let bound = u32::try_from(bound.unwrap()).unwrap();
        reach = Reach::Above { at, bound };
    }
    let entries = rows.into_iter().map(|row| SourceEntry::Row(Box::new(row)));
    SourceAnswer::Rows(SourceRows {
        entries: entries.collect(),
        more,
        reach,
        total: None,
        unplaced: Vec::new(),
    })
}

/// Whom the host asks for a page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Store { past_ends: bool },
    Servers,
}

/// The mail there is, and what the store has of it.
struct Mail {
    server: Vec<Filed>,
    store: Vec<Filed>,
}

impl Mail {
    fn some(dice: &mut Dice) -> Self {
        let filed = |n: usize| Filed {
            account: ACCOUNTS[dice.roll(2)],
            // The same keys in both accounts.
            key: format!("k{}", n / 2),
            second: n / 2 % 4,
            mailboxes: BTreeSet::from([dice.mailbox(), dice.mailbox()]),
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
    fn pass_time(&mut self, dice: &mut Dice, turn: usize, events: &[Event]) {
        if turn < QUIET {
            if events.contains(&Move) && !self.server.is_empty() {
                let one = dice.roll(self.server.len());
                self.server[one].mailboxes = BTreeSet::from([dice.mailbox(), dice.mailbox()]);
            }
            if events.contains(&Arrival) && dice.roll(3) == 0 {
                self.server.push(Filed {
                    account: ACCOUNTS[dice.roll(2)],
                    key: format!("n{turn}"),
                    second: dice.roll(5),
                    mailboxes: BTreeSet::from([dice.mailbox()]),
                });
            }
        }
        if !events.contains(&Lag) || turn >= QUIET || dice.roll(4) == 0 {
            self.store.clone_from(&self.server);
        }
    }
}

/// Reads one list as far as it goes.
fn read_a_list(seed: u64, events: &[Event]) {
    let happens = |event| events.contains(&event);
    let mut dice = Dice(seed * 0x9E37_79B9 + 1);
    let mut mail = Mail::some(&mut dice);
    let sources = ACCOUNTS.into_iter().flat_map(|account| {
        let source =
            move |id: &str| MailSource::new(account.try_into().unwrap(), id.try_into().unwrap());
        MAILBOXES.map(source)
    });
    let query = MailListQuery::newest(sources);
    let depths: BTreeMap<MailSource, usize> = query
        .sources
        .iter()
        .map(|source| (source.clone(), dice.roll(4)))
        .collect();
    let limit = 1 + dice.roll(4);
    let bound = happens(Crowd).then(|| 1 + dice.roll(2));
    let now = "2026-04-01T12:00:00Z".parse().unwrap();
    let mut request =
        PageRequest::first(NonZeroU32::new(u32::try_from(limit).unwrap()).unwrap(), now);

    let mut asked = if happens(Held) {
        Asked::Store { past_ends: false }
    } else {
        Asked::Servers
    };
    let mut kept = Kept::default();
    let mut stuck = 0;
    for turn in 0..300 {
        let walk = Walk::resume(&query, &request).unwrap();
        request.past_ends = asked == Asked::Store { past_ends: true };
        let view = match asked {
            Asked::Store { .. } => &mail.store,
            Asked::Servers => &mail.server,
        };
        let mut answers = BTreeMap::new();
        for source in &query.sources {
            let served =
                asked != Asked::Servers || !happens(Unserved) || source.account.as_str() == "a";
            let away = happens(Outage) && turn < 6 && dice.roll(3) == 0;
            let (since, bound) = match asked {
                Asked::Store { .. } => (Some(depths[source]), None),
                Asked::Servers => (None, bound),
            };
            let rows = || answer(view, source, walk.after(source), limit, since, bound);
            let answer = if served && !away {
                rows()
            } else {
                SourceAnswer::Unavailable(Unavailable::NotServed)
            };
            answers.insert(source.clone(), answer);
        }
        let reading: Vec<MailSource> = answers
            .iter()
            .filter(|(_, answer)| matches!(answer, SourceAnswer::Rows(_)))
            .map(|(source, _)| source.clone())
            .collect();
        let page = merge(&query, &request, walk.clone(), answers);
        request.continuation = page.next.clone();
        let after = page
            .next
            .is_some()
            .then(|| Walk::resume(&query, &request).unwrap());
        kept.reads.extend(reading.into_iter().map(|source| {
            Read {
                turn,
                from: walk.after(&source).cloned(),
                to: after.as_ref().and_then(|walk| walk.after(&source).cloned()),
                is_last: after.is_none(),
                view: view
                    .iter()
                    .filter(|m| m.account == source.account.as_str())
                    .cloned()
                    .collect(),
                source,
            }
        }));
        kept.given.extend(page.rows.iter().map(|row| Given {
            turn,
            position: row.position(),
            account: row.account.clone(),
            mailboxes: row.mailboxes.iter().cloned().collect(),
        }));
        if page.reaches_above {
            kept.flagged.insert(turn);
        }
        assert_eq!(page.next.is_none(), page.onward == Onward::Ended);
        stuck = if page.onward == Onward::Stuck && turn > QUIET {
            stuck + 1
        } else {
            0
        };
        if page.onward == Onward::Ended || stuck > 1 {
            break;
        }
        // The rule the module gives a host.
        if page.onward != Onward::Here {
            asked = match asked {
                Asked::Servers if happens(Held) => Asked::Store { past_ends: true },
                _ => Asked::Servers,
            };
        }
        mail.pass_time(&mut dice, turn, events);
        assert!(turn < 299, "seed {seed}: it comes to an end");
    }

    kept.check_order(seed);
    kept.check_repeats(seed);
    kept.check_omissions(seed);
    if !happens(Outage) && !happens(Held) && !happens(Arrival) && !happens(Crowd) {
        assert_eq!(kept.flagged, BTreeSet::new(), "seed {seed}");
    }
    // What nobody read at the end is what nobody could.
    let ended = request.continuation.is_none();
    let walk = Walk::resume(&query, &request).unwrap();
    for (message, source) in mail.server.iter().flat_map(|message| {
        let filed = query.sources.iter().filter(|source| message.is_in(source));
        filed.map(move |source| (message, source))
    }) {
        let position = message.row().position();
        let is_unread = walk.after(source).is_none_or(|place| position < *place);
        if ended || !is_unread || kept.has_given(&source.account, &position) {
            continue;
        }
        let what = format!("seed {seed}: {position:?} of {source:?}");
        assert!(
            happens(Crowd) || (happens(Unserved) && message.account == "b"),
            "{what}"
        );
        assert!(
            !happens(Held) || message.second < depths[source],
            "{what} is on the device"
        );
    }
}

/// Every one of the lists, with `events` happening to it.
fn read_lists(events: &[Event]) {
    for seed in 1..80 {
        read_a_list(seed, events);
    }
}

#[test]
fn a_list_is_in_order_with_every_message_once_whatever_is_moved_meanwhile() {
    read_lists(&[]);
    read_lists(&[Move]);
    read_lists(&[Move, Arrival]);
}

#[test]
fn a_list_goes_on_from_copies_that_end_at_different_depths() {
    read_lists(&[Held]);
    read_lists(&[Held, Move, Arrival]);
    read_lists(&[Held, Move, Arrival, Lag]);
}

#[test]
fn a_mailbox_that_was_away_comes_back() {
    read_lists(&[Outage]);
    read_lists(&[Outage, Move, Arrival]);
    read_lists(&[Outage, Move, Arrival, Held, Lag]);
}

#[test]
fn a_list_no_server_goes_on_with_is_read_as_far_as_anyone_can() {
    read_lists(&[Held, Unserved]);
    read_lists(&[Held, Crowd]);
    read_lists(&[Crowd]);
    read_lists(&[Held, Unserved, Crowd, Move, Arrival, Lag, Outage]);
}
