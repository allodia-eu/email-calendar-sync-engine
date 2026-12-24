//! What a page is, for answers the shared suite cannot make every answerer give.

use core::num::NonZeroU32;

use engine_core::{error::FailureClass, mail::Message, membership::Memberships};

use super::*;
use crate::Continuation;

fn source(account: &str, mailbox: &str) -> MailSource {
    MailSource::new(account.try_into().unwrap(), mailbox.try_into().unwrap())
}

/// The row `key` of `account`, which arrived on `day` of the month.
fn row(account: &str, day: u8, key: &str) -> SourceEntry {
    let mut message = Message::new(
        key.try_into().unwrap(),
        Memberships::of_one("inbox".try_into().unwrap()),
    );
    message.received_at = Some(format!("2026-03-{day:02}T09:00:00Z").parse().unwrap());
    let account = account.try_into().unwrap();
    SourceEntry::Row(Box::new(MailListRow::project(&account, &message)))
}

fn rows(entries: Vec<SourceEntry>, more: bool) -> SourceRows {
    SourceRows {
        entries,
        more,
        reach: Reach::Whole,
        by: AnsweredBy::Server,
        total: None,
        unplaced: Vec::new(),
    }
}

fn request(limit: u32) -> PageRequest {
    let now = "2026-04-01T12:00:00Z".parse().unwrap();
    PageRequest::first(NonZeroU32::new(limit).unwrap(), now)
}

fn page<const N: usize>(limit: u32, answers: [(MailSource, SourceAnswer); N]) -> QueryPage {
    let query = MailListQuery::newest(answers.iter().map(|(source, _)| source.clone()));
    let walk = Walk::resume(&query, &request(limit)).unwrap();
    merge(&query, &request(limit), walk, answers.into())
}

fn keys(page: &QueryPage) -> Vec<&str> {
    page.rows.iter().map(|row| row.mail.key.as_str()).collect()
}

#[test]
fn a_page_stops_where_a_source_with_more_has_nothing_left_to_compare() {
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let page = page(
        5,
        [
            (
                a.clone(),
                SourceAnswer::Rows(rows(vec![row("a", 9, "a9")], true)),
            ),
            (
                b,
                SourceAnswer::Rows(rows(vec![row("b", 8, "b8"), row("b", 7, "b7")], false)),
            ),
        ],
    );
    // `a` may have a row of day 8 too, so nothing after its last one is certain.
    assert_eq!(keys(&page), ["a9"]);
    assert!(page.more());
    assert!(page.next.is_some());
}

#[test]
fn an_unreadable_message_is_passed_by_and_named_where_it_stands() {
    let a = source("a", "inbox");
    let unreadable = |day: u8, key: &str| SourceEntry::Unreadable(row("a", day, key).position());
    let mut answer = rows(
        vec![
            row("a", 9, "a9"),
            unreadable(8, "a8"),
            row("a", 7, "a7"),
            unreadable(6, "a6"),
        ],
        false,
    );
    answer.unplaced = vec![ProviderKey::new("nowhere").unwrap()];
    let page = page(2, [(a.clone(), SourceAnswer::Rows(answer))]);
    assert_eq!(keys(&page), ["a9", "a7"]);
    let named: Vec<&str> = page
        .unreadable
        .iter()
        .map(|(_, key)| key.as_str())
        .collect();
    // `a6` stands after the page's last row, so it is the next page's to name.
    assert_eq!(named, ["nowhere", "a8"]);
    assert!(page.more());
}

#[test]
fn one_message_in_two_mailboxes_of_an_account_is_one_row_and_no_total_is_claimed() {
    let mut inbox = rows(vec![row("a", 9, "x"), row("a", 8, "y")], false);
    let mut starred = rows(vec![row("a", 9, "x")], false);
    (inbox.total, starred.total) = (Some(2), Some(1));
    let page = page(
        5,
        [
            (source("a", "inbox"), SourceAnswer::Rows(inbox)),
            (source("a", "starred"), SourceAnswer::Rows(starred)),
        ],
    );
    assert_eq!(keys(&page), ["x", "y"]);
    assert_eq!(page.total, None);
    assert!(page.next.is_none());
}

#[test]
fn the_same_key_and_date_on_two_accounts_are_two_rows_in_source_order() {
    let mut a = rows(vec![row("a", 9, "x")], false);
    let mut b = rows(vec![row("b", 9, "x")], false);
    (a.total, b.total) = (Some(1), Some(1));
    let page = page(
        5,
        [
            (source("a", "inbox"), SourceAnswer::Rows(a)),
            (source("b", "inbox"), SourceAnswer::Rows(b)),
        ],
    );
    let accounts: Vec<&str> = page.rows.iter().map(|row| row.account.as_str()).collect();
    assert_eq!(accounts, ["b", "a"]);
    assert_eq!(page.total, Some(2));
}

#[test]
fn a_source_that_did_not_answer_keeps_the_list_open_and_says_why() {
    let (a, b, c) = (
        source("a", "inbox"),
        source("b", "inbox"),
        source("c", "inbox"),
    );
    let failed = Unavailable::Failed {
        class: FailureClass::Retryable,
        retry_after: None,
    };
    let query = MailListQuery::newest([a.clone(), b.clone(), c.clone()]);
    let walk = Walk::resume(&query, &request(5)).unwrap();
    let mut whole = rows(vec![row("a", 9, "a9")], false);
    whole.total = Some(1);
    let answers = [
        (a.clone(), SourceAnswer::Rows(whole)),
        (b.clone(), SourceAnswer::Unavailable(failed)),
    ];
    let page = merge(&query, &request(5), walk, answers.into());
    assert_eq!(keys(&page), ["a9"]);
    assert_eq!(page.coverage[&a], SourceCoverage::Whole);
    assert_eq!(page.coverage[&b], SourceCoverage::Unavailable(failed));
    assert_eq!(
        page.coverage[&c],
        SourceCoverage::Unavailable(Unavailable::NotServed)
    );
    assert_eq!(page.onward, Onward::Later);
    assert!(page.next.is_some(), "and the list is not at its end");
    assert_eq!(page.total, None);
    let who: Vec<(&MailSource, &AnsweredBy)> = page.answered_by.iter().collect();
    assert_eq!(who, [(&a, &AnsweredBy::Server)]);
}

/// A copy held from `day` of the month on.
fn since(day: u8, rest: Rest) -> Reach {
    let since = format!("2026-03-{day:02}T00:00:00Z").parse().unwrap();
    Reach::Since { since, rest }
}

fn failed(class: FailureClass) -> Rest {
    Rest::Failed {
        class,
        retry_after: None,
    }
}

/// What the page is where one source is read to its end of day 5 and another has older rows, and
/// where the first stands after it.
fn past_day_five(rest: Rest) -> (Vec<String>, Onward, bool, Option<UtcDateTime>) {
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let mut copy = rows(vec![row("a", 8, "a8")], false);
    copy.reach = since(5, rest);
    let other = rows(vec![row("b", 6, "b6"), row("b", 2, "b2")], true);
    let query = MailListQuery::newest([a.clone(), b.clone()]);
    let two = request(3);
    let walk = Walk::resume(&query, &two).unwrap();
    let answers = [
        (a.clone(), SourceAnswer::Rows(copy)),
        (b, SourceAnswer::Rows(other)),
    ];
    let page = merge(&query, &two, walk, answers.into());
    let place = page.next.clone().and_then(|next| {
        let walk = Walk::resume(&query, &two.after(next)).unwrap();
        match walk.start(&a) {
            ListStart::Top => None,
            ListStart::After(place) => place.date,
            ListStart::Before(end) => Some(*end),
        }
    });
    let keys = keys(&page).into_iter().map(str::to_owned).collect();
    (keys, page.onward, page.reaches_above, place)
}

#[test]
fn a_list_waits_at_an_end_for_whoever_goes_on_from_there() {
    let place = Some("2026-03-06T09:00:00Z".parse().unwrap());
    for (rest, onward) in [
        (Rest::Here, Onward::Here),
        (Rest::Elsewhere, Onward::Elsewhere),
        (failed(FailureClass::Retryable), Onward::Later),
        (failed(FailureClass::RateLimited), Onward::Later),
    ] {
        let expected = (vec!["a8".to_owned(), "b6".to_owned()], onward, false, place);
        assert_eq!(past_day_five(rest), expected, "{rest:?}");
    }
}

#[test]
fn a_list_goes_on_without_what_nobody_gives() {
    let all: Vec<String> = ["a8", "b6", "b2"].map(str::to_owned).into();
    // The copy stays at its end, in case somebody has the rest after all. Nothing is out of order
    // where nobody does, and a server that does not give what it has is another matter.
    let end = Some("2026-03-05T00:00:00Z".parse().unwrap());
    let expected = (all.clone(), Onward::Here, false, end);
    assert_eq!(past_day_five(Rest::Nowhere), expected);
    for class in [
        FailureClass::Authentication,
        FailureClass::Permanent,
        FailureClass::InvalidState,
    ] {
        let expected = (all.clone(), Onward::Here, true, end);
        assert_eq!(past_day_five(failed(class)), expected, "{class:?}");
    }
}

/// Read as far as anyone goes, a list ends, whatever is missing; what may still come keeps it open.
#[test]
fn a_list_ends_where_nobody_has_more() {
    let onward = |rest: Rest| {
        let mut copy = rows(vec![row("a", 8, "a8")], false);
        copy.reach = since(5, rest);
        page(5, [(source("a", "inbox"), SourceAnswer::Rows(copy))]).onward
    };
    assert_eq!(onward(Rest::Nowhere), Onward::Ended);
    assert_eq!(onward(failed(FailureClass::Retryable)), Onward::Later);
    assert_eq!(onward(failed(FailureClass::Permanent)), Onward::Blocked);
    assert_eq!(
        onward(failed(FailureClass::Authentication)),
        Onward::Blocked
    );
    let onward = |why: Unavailable| {
        let nothing = (source("a", "inbox"), SourceAnswer::Unavailable(why));
        page(5, [nothing]).onward
    };
    assert_eq!(onward(Unavailable::NoSuchMailbox), Onward::Ended);
    assert_eq!(onward(Unavailable::NotHeld), Onward::Later);
    assert_eq!(onward(Unavailable::NotServed), Onward::Elsewhere);
    let failed = |class| Unavailable::Failed {
        class,
        retry_after: None,
    };
    assert_eq!(onward(failed(FailureClass::RateLimited)), Onward::Later);
    assert_eq!(
        onward(failed(FailureClass::Authentication)),
        Onward::Blocked
    );
}

/// The least that has to be done comes first: what can be read now, then what comes by itself, then
/// what another has, and only then what somebody has to see to.
#[test]
fn a_list_is_blocked_only_where_nothing_else_brings_more() {
    let end = |account: &str, rest: Rest| {
        let mut copy = rows(vec![], false);
        copy.reach = since(5, rest);
        (source(account, "inbox"), SourceAnswer::Rows(copy))
    };
    let order = [
        (Rest::Here, Onward::Here),
        (failed(FailureClass::Retryable), Onward::Later),
        (Rest::Elsewhere, Onward::Elsewhere),
        (failed(FailureClass::Authentication), Onward::Blocked),
        (Rest::Nowhere, Onward::Ended),
    ];
    for (n, (first, onward)) in order.into_iter().enumerate() {
        for (second, _) in &order[n..] {
            let page = page(5, [end("a", first), end("b", *second)]);
            assert_eq!(page.onward, onward, "{first:?} {second:?}");
            assert_eq!(page.next.is_none(), onward == Onward::Ended);
        }
    }
}

/// One mailbox was read from its server and now fails, and the other goes on past its place.
#[test]
fn a_list_waits_at_the_place_of_a_source_it_has_read() {
    let (a, b) = (source("a", "inbox"), source("b", "inbox"));
    let query = MailListQuery::newest([a.clone(), b.clone()]);
    let all = |account: &str, days: &[u8]| {
        let row = |day: &u8| row(account, *day, &format!("{account}{day}"));
        SourceAnswer::Rows(rows(days.iter().map(row).collect(), false))
    };
    let ask = |answer: SourceAnswer, days: &[u8], next: Option<&Continuation>| {
        let mut request = request(2);
        request.continuation = next.cloned();
        let walk = Walk::resume(&query, &request).unwrap();
        let answers = [(a.clone(), answer), (b.clone(), all("b", days))];
        merge(&query, &request, walk, answers.into())
    };
    let failed = |class| {
        SourceAnswer::Unavailable(Unavailable::Failed {
            class,
            retry_after: None,
        })
    };
    let first = ask(all("a", &[9, 6, 4]), &[8, 7, 5], None);
    assert_eq!(keys(&first), ["a9", "b8"]);
    let next = first.next.as_ref();
    for class in [FailureClass::Retryable, FailureClass::RateLimited] {
        let page = ask(failed(class), &[7, 5], next);
        assert_eq!((keys(&page).len(), page.onward), (0, Onward::Later));
        let back = ask(all("a", &[6, 4]), &[7, 5], page.next.as_ref());
        assert_eq!((keys(&back), back.reaches_above), (vec!["b7", "a6"], false));
    }
    // One that somebody has to see to is not waited for, and what it has comes above the rest.
    let page = ask(failed(FailureClass::Authentication), &[7, 5], next);
    assert_eq!(
        (keys(&page), page.onward),
        (vec!["b7", "b5"], Onward::Blocked)
    );
    assert!(page.reaches_above);
    // Once the list is past it, a failure that passes by itself holds nothing up either.
    let after = ask(failed(FailureClass::Retryable), &[3, 2], page.next.as_ref());
    assert_eq!(
        (keys(&after), after.onward),
        (vec!["b3", "b2"], Onward::Later)
    );
    assert!(after.reaches_above);
    let back = ask(all("a", &[6, 4]), &[], page.next.as_ref());
    assert_eq!((keys(&back), back.reaches_above), (vec!["a6", "a4"], true));
    // Nor is one the list has never read.
    let page = ask(failed(FailureClass::Retryable), &[8, 7, 5], None);
    assert_eq!((keys(&page), page.onward), (vec!["b8", "b7"], Onward::Here));
    assert!(!page.reaches_above);
}

/// A copy with rows left behind another source's end says nothing of who goes on.
#[test]
fn a_copy_that_waits_for_another_is_not_at_its_end() {
    let mut a = rows(vec![], false);
    a.reach = since(9, failed(FailureClass::Retryable));
    let mut b = rows(vec![row("b", 6, "b6")], false);
    b.reach = since(5, Rest::Here);
    let (first, second) = (source("a", "inbox"), source("b", "inbox"));
    let answers = [
        (first, SourceAnswer::Rows(a)),
        (second.clone(), SourceAnswer::Rows(b)),
    ];
    let page = page(5, answers);
    assert_eq!((page.rows.len(), page.onward), (0, Onward::Later));
    let SourceCoverage::EndsAt { reached, .. } = page.coverage[&second] else {
        panic!("{:?}", page.coverage);
    };
    assert!(!reached);
}

#[test]
fn a_stop_above_a_crowded_second_is_said_on_the_page_that_gets_there() {
    let a = source("a", "inbox");
    let at = "2026-03-07T09:00:00Z".parse().unwrap();
    let mut answer = rows(vec![row("a", 9, "a9"), row("a", 8, "a8")], false);
    let rest = Rest::Elsewhere;
    answer.reach = Reach::Above { at, bound: 3, rest };
    let first = page(1, [(a.clone(), SourceAnswer::Rows(answer.clone()))]);
    assert_eq!(first.coverage[&a], SourceCoverage::Whole);
    assert!(first.more());
    let both = page(2, [(a.clone(), SourceAnswer::Rows(answer))]);
    assert_eq!(
        both.coverage[&a],
        SourceCoverage::StopsAt { at, bound: 3, rest }
    );
    assert_eq!(both.onward, Onward::Elsewhere);
    assert!(both.next.is_some());
}

/// The pages of `answers`, each asked for with the continuation of the one before. What a source
/// answers is what `answers` has of it after its place.
fn pages(limit: u32, answers: &[(MailSource, Vec<SourceEntry>)]) -> Vec<QueryPage> {
    let query = MailListQuery::newest(answers.iter().map(|(source, _)| source.clone()));
    let mut request = request(limit);
    let mut pages = Vec::new();
    loop {
        let walk = Walk::resume(&query, &request).unwrap();
        let after = answers.iter().map(|(source, entries)| {
            let mut entries = entries.clone();
            entries.retain(|entry| walk.start(source).admits(&entry.position()));
            (source.clone(), SourceAnswer::Rows(rows(entries, false)))
        });
        let page = merge(&query, &request, walk.clone(), after.collect());
        request.continuation.clone_from(&page.next);
        pages.push(page);
        if request.continuation.is_none() {
            return pages;
        }
    }
}

#[test]
fn a_page_that_ends_between_two_accounts_with_one_key_gives_the_second_next() {
    let two = |account: &str| vec![row(account, 9, "x"), row(account, 8, "y")];
    let read = pages(
        1,
        &[
            (source("a", "inbox"), two("a")),
            (source("a", "starred"), two("a")),
            (source("b", "inbox"), two("b")),
        ],
    );
    let read: Vec<(&str, &str)> = read
        .iter()
        .flat_map(|page| &page.rows)
        .map(|row| (row.account.as_str(), row.mail.key.as_str()))
        .collect();
    assert_eq!(read, [("b", "x"), ("a", "x"), ("b", "y"), ("a", "y")]);
}

/// The first page ends at a place where the other account still has a message, which is then moved
/// to that account's other mailbox. Neither mailbox has been read past it.
#[test]
fn a_message_at_the_very_place_a_page_ended_can_still_be_moved() {
    let (archive, inbox) = (source("a", "archive"), source("a", "inbox"));
    let other = source("b", "inbox");
    let query = MailListQuery::newest([archive.clone(), inbox.clone(), other.clone()]);
    let x = |account: &str| SourceAnswer::Rows(rows(vec![row(account, 9, "x")], false));
    let nothing = || SourceAnswer::Rows(rows(vec![], false));
    let answers = [
        (archive.clone(), nothing()),
        (inbox.clone(), x("a")),
        (other.clone(), x("b")),
    ];
    let walk = Walk::resume(&query, &request(1)).unwrap();
    let page = merge(&query, &request(1), walk, answers.into());
    assert_eq!(page.rows[0].account.as_str(), "b");

    let walk = Walk::resume(&query, &request(1).after(page.next.unwrap())).unwrap();
    assert_eq!(walk.start(&archive), &ListStart::Top);
    assert_eq!(walk.start(&inbox), &ListStart::Top);
    assert_ne!(walk.start(&other), &ListStart::Top);
}

/// Undated mail is at the end of the list, below the end of any copy, and goes on by key.
#[test]
fn undated_mail_of_several_mailboxes_comes_last_and_waits_for_a_copy_that_ends() {
    let undated = |account: &str, key: &str| {
        let SourceEntry::Row(mut undated) = row(account, 1, key) else {
            unreachable!("a row");
        };
        undated.mail.date_utc = None;
        SourceEntry::Row(undated)
    };
    let a = vec![row("a", 9, "a9"), undated("a", "u4"), undated("a", "u1")];
    let b = vec![row("b", 8, "b8"), undated("b", "u3"), undated("b", "u2")];
    let sources = (source("a", "inbox"), source("b", "inbox"));
    let read = pages(
        3,
        &[
            (sources.0.clone(), a.clone()),
            (sources.1.clone(), b.clone()),
        ],
    );
    let read: Vec<Vec<&str>> = read.iter().map(keys).collect();
    assert_eq!(read, [["a9", "b8", "u4"], ["u3", "u2", "u1"]]);

    let mut copy = rows(vec![row("b", 8, "b8")], false);
    copy.reach = since(5, Rest::Elsewhere);
    let page = page(
        5,
        [
            (sources.0, SourceAnswer::Rows(rows(a, false))),
            (sources.1, SourceAnswer::Rows(copy)),
        ],
    );
    assert_eq!(keys(&page), ["a9", "b8"]);
    assert!(!page.more() && page.next.is_some());
}

#[test]
fn a_list_of_no_mailboxes_is_empty_and_ended() {
    let page = page(5, []);
    assert!(page.rows.is_empty() && page.next.is_none() && !page.more());
}
