//! What [`QueryPage`] promises of the pages of a list together, over many small lists read from a
//! store and servers, while all that may happen to them does.
//!
//! Most of the lists are read by the function behind [`Engine::list_mail`], from a store and
//! servers that are lists in memory, which is quick enough for many. That leaves out what the
//! engine's own store makes of its scopes, cursors and indexes, so some of each kind are read by
//! [`Engine::list_mail`] and [`Engine::query_mail`] themselves, from that store. The servers are
//! made up in both: what an adapter makes of a real one's answers is not tested here. Nor is
//! undated mail, or that a list does not wait where it need not, and every message of a day arrives
//! at one instant. The shared suite has cases for the waiting, and runs over this read where there
//! is a server to script (`provider-jmap`).

use engine_core::{error::FailureClass, ids::AccountId, mail::ListStart, time::UtcDateTime};
use engine_provider::{NotConnected, query_page};
use engine_search::{MailSource, Onward, SourceCoverage};

use super::*;
use crate::engine::query_reads;

#[path = "list_mail_checks.rs"]
mod checks;
#[path = "list_mail_events.rs"]
mod events;
#[path = "list_mail_fakes.rs"]
mod fakes;
use checks::{Given, Kept, Read};
use events::{
    ACCOUNTS, Dice,
    Event::{self, Alone, Arrival, Connecting, Crowd, Depth, Lag, Move, Outage, Refused, Unserved},
    MAILBOXES, Mail, QUIET,
};
use fakes::{Copy, Filed, Server, arrival, start_of};

/// Who reads a list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// The function behind the engine's read, from lists in memory.
    Function,
    /// The engine, from its own store.
    Engine,
}

/// What a server is to one page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reached {
    NotGiven,
    Refuses(FailureClass),
    Answers,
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
    /// The accounts' servers for the page.
    reached: BTreeMap<&'static str, Reached>,
    engine: Option<Engine>,
    kept: Kept,
}

impl Reading {
    fn begun(seed: u64, events: &[Event], reader: Reader) -> Self {
        let mut dice = Dice(seed * 0x9E37_79B9 + 1);
        let mail = Mail::some(&mut dice);
        let sources = ACCOUNTS.into_iter().flat_map(|account| {
            let source = move |id: &str| {
                MailSource::new(account.try_into().unwrap(), id.try_into().unwrap())
            };
            MAILBOXES.map(source)
        });
        let query = MailListQuery::newest(sources);
        let depths = query.sources.iter();
        let depths = depths.map(|source| (source.clone(), some_depth(&mut dice)));
        let depths = depths.collect();
        let most = events.contains(&Crowd).then(|| 1 + dice.roll(2));
        Self {
            dice,
            mail,
            query,
            depths,
            most,
            reached: BTreeMap::new(),
            engine: (reader == Reader::Engine).then(|| Engine::open_in_memory().unwrap()),
            kept: Kept::default(),
        }
    }

    /// What happens between two pages.
    fn pass_time(&mut self, turn: usize, events: &[Event]) {
        self.mail.pass_time(&mut self.dice, turn, events);
        if events.contains(&Depth) && turn < QUIET && self.dice.roll(3) == 0 {
            let one = self.dice.roll(self.depths.len());
            let depth = self.depths.values_mut().nth(one).unwrap();
            *depth = some_depth(&mut self.dice);
        }
    }

    /// What the server of `account` is to this page.
    fn reach(&mut self, account: &str, turn: usize, events: &[Event]) -> Reached {
        let class = [FailureClass::Authentication, FailureClass::Permanent];
        if account == "b" && events.contains(&Unserved) {
            return Reached::NotGiven;
        }
        if account == "b" && events.contains(&Refused) {
            return Reached::Refuses(FailureClass::Permanent);
        }
        if events.contains(&Connecting) && turn < QUIET {
            return match self.dice.roll(5) {
                0 | 1 => Reached::NotGiven,
                2 => Reached::Refuses(class[self.dice.roll(2)]),
                _ => Reached::Answers,
            };
        }
        Reached::Answers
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
        for account in ACCOUNTS {
            let reached = self.reach(account, turn, events);
            self.reached.insert(account, reached);
        }
        let server = |account: &str| -> Option<Box<dyn Account>> {
            let id: AccountId = account.try_into().unwrap();
            match self.reached[account] {
                Reached::NotGiven => None,
                Reached::Refuses(class) => Some(Box::new(NotConnected::new(id, class))),
                Reached::Answers => Some(Box::new(Server {
                    account: id,
                    mail: self.mail.server.clone(),
                    most: self.most,
                    fails: fails.clone(),
                })),
            }
        };
        let accounts: Vec<Box<dyn Account>> = ACCOUNTS.into_iter().filter_map(server).collect();
        let accounts: Vec<&dyn Account> = accounts.iter().map(|account| &**account).collect();
        let query = &self.query;
        let page = async {
            if asked == Asked::Servers {
                let page = query_page(&accounts, query, request, TIES).await;
                return page.map_err(ApiError::from);
            }
            let Some(engine) = &self.engine else {
                return match asked {
                    Asked::Store => query_reads::page(&copy, query, request).await,
                    _ => list(&copy, &accounts, query, request, TIES).await,
                };
            };
            copy.put_in(engine).await;
            match asked {
                Asked::Store => engine.query_mail(query, request).await,
                _ => engine.list_mail(&accounts, query, request).await,
            }
        };
        block_on(page).unwrap()
    }

    /// The mail `source` was read from: the store's down to its end, and the server's from there.
    fn view(&self, source: &MailSource, by: AnsweredBy) -> Vec<Filed> {
        let is_held = |m: &&Filed| self.depths[source].is_none_or(|depth| m.day >= depth);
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
                SourceCoverage::StopsAt { at, .. } => {
                    let above = at.checked_add(core::time::Duration::from_secs(1));
                    above.map(ListStart::Before)
                }
                _ => None,
            };
            let place = to.map(|walk| walk.start(source).clone());
            self.kept.reads.push(Read {
                turn,
                source: source.clone(),
                from: from.start(source).clone(),
                to: place.or(end),
                view: self.view(source, *by),
            });
        }
        self.check_failures(turn, page, from);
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

    /// A page that goes below where it left a mailbox that fails says so, and does not go there at
    /// all where the failure passes by itself and no page has been there.
    fn check_failures(&self, turn: usize, page: &QueryPage, from: &Walk) {
        for (source, coverage) in &page.coverage {
            let start = from.start(source).clone();
            let (below, class) = match *coverage {
                SourceCoverage::EndsAt {
                    since,
                    rest: Rest::Failed { class, .. },
                    ..
                } => {
                    let end = ListStart::Before(since);
                    (if end.is_above(&start) { start } else { end }, class)
                }
                SourceCoverage::Unavailable(Unavailable::Failed { class, .. })
                    if start != ListStart::Top =>
                {
                    (start, class)
                }
                _ => continue,
            };
            let mut rows = page.rows.iter();
            if !rows.any(|row| below.admits(&row.position())) {
                continue;
            }
            let what = format!("turn {turn}: {coverage:?} of {source:?}");
            let was_there = self
                .kept
                .given
                .iter()
                .any(|row| below.admits(&row.position));
            assert!(page.reaches_above, "{what}");
            assert!(was_there || !class.is_retryable(), "{what}");
        }
    }

    /// The end of a list says of each mailbox what there was of it: `page` is the last, read from
    /// `asked`.
    fn check_coverage(&self, seed: u64, page: &QueryPage, asked: Asked) {
        for (source, coverage) in &page.coverage {
            let what = format!("seed {seed}: {coverage:?} of {source:?}");
            let depth = self.depths[source];
            let end = depth.map(start_of);
            let reached = self.reached[source.account.as_str()];
            match *coverage {
                SourceCoverage::Whole => {
                    let from_a_server = asked != Asked::Store && reached == Reached::Answers;
                    assert!(depth.is_none() || from_a_server, "{what}");
                }
                SourceCoverage::EndsAt {
                    since,
                    reached: is_read,
                    rest,
                } => {
                    // Less than the copy only where the list was past that before it was cut back.
                    assert!(is_read && Some(since) <= end, "{what}");
                    let expected = match (asked, reached) {
                        (Asked::Store, _) => Rest::Elsewhere,
                        (_, Reached::NotGiven) => Rest::Nowhere,
                        (_, Reached::Refuses(class)) => Rest::Failed {
                            class,
                            retry_after: None,
                        },
                        (_, Reached::Answers) => panic!("{what}"),
                    };
                    assert_eq!(rest, expected, "{what}");
                }
                SourceCoverage::StopsAt { at, .. } => {
                    let of_it = self.mail.server.iter().filter(|m| m.is_in(source));
                    let count = of_it.filter(|m| arrival(m.day) == at).count();
                    assert!(
                        Some(count) > self.most && reached == Reached::Answers,
                        "{what}"
                    );
                }
                _ => panic!("{what}"),
            }
        }
    }
}

/// Whether `coverage` says that the list has every message of a mailbox that arrived at `at`.
fn claims(coverage: SourceCoverage, at: UtcDateTime) -> bool {
    match coverage {
        SourceCoverage::Whole => true,
        SourceCoverage::EndsAt { since, .. } => at >= since,
        SourceCoverage::StopsAt { at: crowded, .. } => at > crowded,
        _ => false,
    }
}

/// Whole, or back to one of the four days a list has mail of to begin with.
fn some_depth(dice: &mut Dice) -> Option<usize> {
    dice.roll(5).checked_sub(1)
}

/// Reads one list to its end.
fn read_a_list(seed: u64, events: &[Event], reader: Reader) {
    let happens = |event| events.contains(&event);
    let mut reading = Reading::begun(seed, events, reader);
    let limit = NonZeroU32::new(u32::try_from(1 + reading.dice.roll(4)).unwrap()).unwrap();
    let mut request = PageRequest::first(limit, "2026-04-01T12:00:00Z".parse().unwrap());
    let mut last = None;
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
        if asked == Asked::Both {
            assert_ne!(page.onward, Onward::Elsewhere, "seed {seed}");
            // Nothing passes any more, and what is away for good is.
            assert!(page.onward != Onward::Later || turn < QUIET, "seed {seed}");
        }
        let is_done = page.onward == Onward::Blocked && turn > QUIET;
        last = Some((page, asked));
        let Some(after) = after.filter(|_| !is_done) else {
            break;
        };
        request = after;
        reading.pass_time(turn, events);
    }

    let (page, asked) = last.expect("at least one page");
    reading.check_coverage(seed, &page, asked);
    let kept = &reading.kept;
    kept.check_order(seed);
    kept.check_repeats(seed);
    let left_out = kept.check_omissions(seed);
    // Two accounts' mail of one instant and key may arrive on both sides of a place.
    let may_be_flagged = [Outage, Crowd, Refused, Arrival, Alone, Depth, Connecting];
    if !may_be_flagged.into_iter().any(happens) {
        assert_eq!(kept.flagged, BTreeSet::new(), "seed {seed}");
    }
    // What was there all along was given, or the list says at its end that it does not reach it.
    for message in reading.mail.server.iter().filter(|m| m.is_settled) {
        let account: AccountId = message.account.try_into().unwrap();
        let position = message.row().position();
        if kept.has_given(&account, &position) || left_out.contains(&(account, position.clone())) {
            continue;
        }
        let sources = reading.query.sources.iter();
        for source in sources.filter(|source| message.is_in(source)) {
            let claimed = claims(page.coverage[source], arrival(message.day));
            assert!(!claimed, "seed {seed}: {position:?} of {source:?}");
        }
    }
}

/// Every one of the lists, with `events` happening to it.
fn read_lists(events: &[Event]) {
    for seed in 1..120 {
        read_a_list(seed, events, Reader::Function);
    }
    for seed in 120..126 {
        read_a_list(seed, events, Reader::Engine);
    }
}

/// An in-memory store answers on a thread of its own.
fn block_on<T>(page: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    runtime.unwrap().block_on(page)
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

#[test]
fn a_list_gives_what_it_passed_by_once_somebody_has_it() {
    read_lists(&[Depth]);
    read_lists(&[Connecting]);
    read_lists(&[Depth, Unserved]);
    read_lists(&[Depth, Connecting, Move, Arrival, Lag]);
    read_lists(&[Depth, Connecting, Crowd, Outage, Alone]);
    read_lists(&[
        Depth, Connecting, Refused, Crowd, Move, Arrival, Lag, Outage, Alone,
    ]);
}
