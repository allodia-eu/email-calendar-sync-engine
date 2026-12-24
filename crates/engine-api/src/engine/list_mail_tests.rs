//! What [`QueryPage`] promises of the pages of a list together, over many small lists read from a
//! store and servers, while all that may happen to them does. The shared suite runs over this read
//! where there is a server to script (`provider-jmap`).

use engine_core::{
    error::FailureClass,
    ids::{AccountId, ProviderKey},
    mail::MailPosition,
};
use engine_provider::{NotConnected, query_page};
use engine_search::{Onward, SourceCoverage};

use super::*;
use crate::engine::query_reads;

#[path = "list_mail_checks.rs"]
mod checks;
#[path = "list_mail_fakes.rs"]
mod fakes;
use checks::{Given, Kept, Read};
use fakes::{Copy, Filed, Server};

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

/// What may happen while a list is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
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
}
use Event::{Alone, Arrival, Crowd, Lag, Move, Outage, Refused, Unserved};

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
    fn pass_time(&mut self, dice: &mut Dice, turn: usize, events: &[Event]) {
        if turn < QUIET {
            if events.contains(&Move) && !self.server.is_empty() {
                let one = dice.roll(self.server.len());
                self.server[one].mailboxes = BTreeSet::from([dice.mailbox(), dice.mailbox()]);
                self.server[one].is_settled = false;
            }
            if events.contains(&Arrival) && dice.roll(3) == 0 {
                self.server.push(Filed {
                    account: ACCOUNTS[dice.roll(2)],
                    key: format!("n{turn}"),
                    second: dice.roll(5),
                    mailboxes: BTreeSet::from([dice.mailbox()]),
                    is_settled: false,
                });
            }
        }
        if !events.contains(&Lag) || turn >= QUIET || dice.roll(4) == 0 {
            self.store.clone_from(&self.server);
        }
    }
}

/// Who is read for a page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Both,
    Store,
    Servers,
}

/// A list being read, and all it is read from.
struct Reading {
    dice: Dice,
    mail: Mail,
    query: MailListQuery,
    depths: BTreeMap<MailSource, Option<usize>>,
    most: Option<usize>,
    kept: Kept,
}

impl Reading {
    fn begun(seed: u64, events: &[Event]) -> Self {
        let mut dice = Dice(seed * 0x9E37_79B9 + 1);
        let mail = Mail::some(&mut dice);
        let sources = ACCOUNTS.into_iter().flat_map(|account| {
            let source = move |id: &str| {
                MailSource::new(account.try_into().unwrap(), id.try_into().unwrap())
            };
            MAILBOXES.map(source)
        });
        let query = MailListQuery::newest(sources);
        // Whole, or back to one of the four seconds a list has mail of to begin with.
        let depths = query.sources.iter().map(|source| {
            let depth = dice.roll(5).checked_sub(1);
            (source.clone(), depth)
        });
        let depths = depths.collect();
        let most = events.contains(&Crowd).then(|| 1 + dice.roll(2));
        Self {
            dice,
            mail,
            query,
            depths,
            most,
            kept: Kept::default(),
        }
    }

    /// The sources that cannot be read for this page.
    fn some_away(&mut self, turn: usize, events: &[Event]) -> BTreeSet<MailSource> {
        let mut away = self.query.sources.clone();
        away.retain(|_| events.contains(&Outage) && turn < 6 && self.dice.roll(3) == 0);
        away
    }

    /// The page `request` asks for of `asked`.
    fn page(
        &mut self,
        asked: Asked,
        request: &PageRequest,
        turn: usize,
        events: &[Event],
    ) -> QueryPage {
        let copy = Copy {
            mail: self.mail.store.clone(),
            depths: self.depths.clone(),
            unsynced: self.some_away(turn, events),
        };
        let fails = self.some_away(turn, events);
        let server = |account: &str| -> Option<Box<dyn Account>> {
            let id: AccountId = account.try_into().unwrap();
            if account == "b" && events.contains(&Unserved) {
                return None;
            }
            if account == "b" && events.contains(&Refused) {
                return Some(Box::new(NotConnected::new(id, FailureClass::Permanent)));
            }
            Some(Box::new(Server {
                account: id,
                mail: self.mail.server.clone(),
                most: self.most,
                fails: fails.clone(),
            }))
        };
        let accounts: Vec<Box<dyn Account>> = ACCOUNTS.into_iter().filter_map(server).collect();
        let accounts: Vec<&dyn Account> = accounts.iter().map(|account| &**account).collect();
        let page = async {
            match asked {
                Asked::Both => list(&copy, &accounts, &self.query, request, TIES).await,
                Asked::Store => query_reads::page(&copy, &self.query, request).await,
                Asked::Servers => {
                    let page = query_page(&accounts, &self.query, request, TIES).await;
                    page.map_err(ApiError::from)
                }
            }
        };
        futures_util::FutureExt::now_or_never(page)
            .expect("nothing here waits")
            .unwrap()
    }

    /// The mail `source` was read from: the store's down to its end, and the server's from there.
    fn view(&self, source: &MailSource, by: AnsweredBy) -> Vec<Filed> {
        let is_held = |m: &&Filed| self.depths[source].is_none_or(|depth| m.second >= depth);
        let store = self.mail.store.iter();
        let server = self.mail.server.iter();
        let mail: Vec<&Filed> = match by {
            AnsweredBy::Store => store.filter(is_held).collect(),
            AnsweredBy::Server => server.collect(),
            AnsweredBy::Both => {
                let below = server.filter(|m| !is_held(m));
                store.filter(is_held).chain(below).collect()
            }
        };
        let of_account = |m: &&Filed| m.account == source.account.as_str();
        mail.into_iter().filter(of_account).cloned().collect()
    }

    /// Keeps what `page` gave and read, which began at `from`.
    fn keep(&mut self, turn: usize, page: &QueryPage, from: &Walk, to: Option<&Walk>) {
        for (source, by) in &page.answered_by {
            let end = match page.coverage[source] {
                // Read down to there and no further, on the last page as well.
                SourceCoverage::StopsAt { at, .. } => Some(MailPosition {
                    date: at.checked_add(core::time::Duration::from_secs(1)),
                    key: ProviderKey::new("!").unwrap(),
                }),
                _ => None,
            };
            let place = to.and_then(|walk| walk.after(source)).cloned();
            self.kept.reads.push(Read {
                turn,
                source: source.clone(),
                from: from.after(source).cloned(),
                is_last: to.is_none() && end.is_none(),
                to: if to.is_some() { place } else { end },
                view: self.view(source, *by),
            });
        }
        self.kept.given.extend(page.rows.iter().map(|row| Given {
            turn,
            position: row.position(),
            account: row.account.clone(),
            mailboxes: row.mailboxes.iter().cloned().collect(),
        }));
        if page.reaches_above {
            self.kept.flagged.insert(turn);
        }
    }

    /// Whether `source` has `message` for the list from anyone, by the end of it.
    fn could_give(&self, source: &MailSource, message: &Filed, events: &[Event]) -> bool {
        let is_held = self.depths[source].is_none_or(|depth| message.second >= depth);
        let is_served = source.account.as_str() == "a"
            || !(events.contains(&Unserved) || events.contains(&Refused));
        let is_crowded = |at: &usize| {
            let of_it = self.mail.server.iter();
            let count = of_it.filter(|m| m.is_in(source) && m.second == *at).count();
            self.most.is_some_and(|most| count > most)
        };
        is_held || (is_served && !(message.second..5).any(|at| is_crowded(&at)))
    }
}

/// Reads one list to its end.
fn read_a_list(seed: u64, events: &[Event]) {
    let happens = |event| events.contains(&event);
    let mut reading = Reading::begun(seed, events);
    let limit = NonZeroU32::new(u32::try_from(1 + reading.dice.roll(4)).unwrap()).unwrap();
    let mut request = PageRequest::first(limit, "2026-04-01T12:00:00Z".parse().unwrap());
    for turn in 0.. {
        assert!(turn < 300, "seed {seed}: it comes to an end");
        let asked = match reading.dice.roll(4) {
            0 if happens(Alone) && turn < QUIET => Asked::Store,
            1 if happens(Alone) && turn < QUIET => Asked::Servers,
            _ => Asked::Both,
        };
        let from = Walk::resume(&reading.query, &request).unwrap();
        let page = reading.page(asked, &request, turn, events);
        assert_eq!(page.next.is_none(), page.onward == Onward::Ended);
        let next = page.next.clone();
        let after = next.map(|next| request.following(next, request.now));
        let to = after
            .as_ref()
            .map(|after| Walk::resume(&reading.query, after).unwrap());
        reading.keep(turn, &page, &from, to.as_ref());
        // Nothing changes any more, and what is away for good is.
        let is_done = page.onward == Onward::Later && turn > QUIET;
        if asked == Asked::Both {
            assert_ne!(page.onward, Onward::Elsewhere, "seed {seed}");
            assert!(!is_done || happens(Refused), "seed {seed}");
        }
        let Some(after) = after.filter(|_| !is_done) else {
            break;
        };
        request = after;
        let Reading { dice, mail, .. } = &mut reading;
        mail.pass_time(dice, turn, events);
    }

    let kept = &reading.kept;
    kept.check_order(seed);
    kept.check_repeats(seed);
    let left_out = kept.check_omissions(seed);
    // Two accounts' mail of one instant and key may arrive on both sides of a place.
    let may_be_flagged = [Outage, Crowd, Refused, Arrival, Alone];
    if !may_be_flagged.into_iter().any(happens) {
        assert_eq!(kept.flagged, BTreeSet::new(), "seed {seed}");
    }
    // What was there all along was given, but for what nobody could give.
    for message in reading.mail.server.iter().filter(|m| m.is_settled) {
        let account: AccountId = message.account.try_into().unwrap();
        let position = message.row().position();
        if kept.has_given(&account, &position) || left_out.contains(&(account, position.clone())) {
            continue;
        }
        let sources = reading.query.sources.iter();
        for source in sources.filter(|source| message.is_in(source)) {
            let could = reading.could_give(source, message, events);
            assert!(!could, "seed {seed}: {position:?} of {source:?}");
        }
    }
}

/// Every one of the lists, with `events` happening to it.
fn read_lists(events: &[Event]) {
    for seed in 1..120 {
        read_a_list(seed, events);
    }
}

#[test]
fn a_list_is_in_order_with_every_message_once_whatever_is_moved_meanwhile() {
    read_lists(&[]);
    read_lists(&[Move]);
    read_lists(&[Move, Arrival]);
    read_lists(&[Move, Arrival, Lag]);
}

#[test]
fn mail_no_server_lists_comes_in_its_place_as_far_as_the_device_has_it() {
    read_lists(&[Unserved]);
    read_lists(&[Unserved, Move, Arrival, Lag]);
}

#[test]
fn a_mailbox_that_was_away_comes_back() {
    read_lists(&[Outage]);
    read_lists(&[Outage, Move, Arrival]);
    read_lists(&[Outage, Move, Arrival, Lag, Unserved]);
}

#[test]
fn a_list_is_read_as_far_as_anyone_can() {
    read_lists(&[Crowd]);
    read_lists(&[Refused]);
    read_lists(&[Crowd, Unserved]);
    read_lists(&[Unserved, Crowd, Move, Arrival, Lag, Outage]);
    read_lists(&[Refused, Crowd, Move, Arrival, Lag, Outage]);
}

#[test]
fn a_list_goes_on_from_pages_of_the_store_or_the_servers_alone() {
    read_lists(&[Alone]);
    read_lists(&[Alone, Unserved, Move, Arrival, Lag, Outage]);
}
