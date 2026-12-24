//! What a page is, for answers the shared suite cannot make every answerer give.

use core::num::NonZeroU32;

use engine_core::{error::FailureClass, mail::Message, membership::Memberships};

use super::*;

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
    assert!(!page.more(), "this answerer has nothing more now");
    assert!(page.next.is_some(), "and the list is not at its end");
    assert_eq!(page.total, None);
}

#[test]
fn a_stop_above_a_crowded_second_is_said_on_the_page_that_gets_there() {
    let a = source("a", "inbox");
    let at = "2026-03-07T09:00:00Z".parse().unwrap();
    let mut answer = rows(vec![row("a", 9, "a9"), row("a", 8, "a8")], false);
    answer.reach = Reach::Above { at, bound: 3 };
    let first = page(1, [(a.clone(), SourceAnswer::Rows(answer.clone()))]);
    assert_eq!(first.coverage[&a], SourceCoverage::Whole);
    assert!(first.more());
    let both = page(2, [(a.clone(), SourceAnswer::Rows(answer))]);
    assert_eq!(both.coverage[&a], SourceCoverage::StopsAt { at, bound: 3 });
    assert!(!both.more());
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
            entries.retain(|entry| {
                walk.after(source)
                    .is_none_or(|place| entry.position() < *place)
            });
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
    assert_eq!(walk.after(&archive), None);
    assert_eq!(walk.after(&inbox), None);
    assert!(walk.after(&other).is_some());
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
    copy.reach = Reach::Since("2026-03-05T00:00:00Z".parse().unwrap());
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
