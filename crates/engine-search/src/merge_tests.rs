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
    assert!(page.more);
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
    assert!(page.more);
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
    assert!(!page.more, "this answerer has nothing more now");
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
    assert!(first.more);
    let both = page(2, [(a.clone(), SourceAnswer::Rows(answer))]);
    assert_eq!(both.coverage[&a], SourceCoverage::StopsAt { at, bound: 3 });
    assert!(!both.more);
    assert!(both.next.is_some());
}

#[test]
fn a_list_of_no_mailboxes_is_empty_and_ended() {
    let page = page(5, []);
    assert!(page.rows.is_empty() && page.next.is_none() && !page.more);
}
