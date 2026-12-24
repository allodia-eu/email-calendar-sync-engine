//! What a continuation holds, and each way one is refused.

use core::{num::NonZeroU32, time::Duration};

use engine_core::mail::MailPosition;

use super::*;
use crate::page::Authority;

const NOW: &str = "2026-04-01T12:00:00Z";

fn source(account: &str, mailbox: &str) -> MailSource {
    MailSource::new(account.try_into().unwrap(), mailbox.try_into().unwrap())
}

fn at(date: Option<&str>, key: &str) -> MailPosition {
    MailPosition {
        date: date.map(|date| date.parse().unwrap()),
        key: ProviderKey::new(key).unwrap(),
    }
}

fn query() -> MailListQuery {
    MailListQuery::newest([source("a", "inbox"), source("b", "inbox")])
}

fn request() -> PageRequest {
    PageRequest::first(NonZeroU32::MIN, NOW.parse().unwrap()).under(Authority::new("g1"))
}

fn walk() -> Walk {
    let read = at(Some("2026-03-18T09:00:00.25Z"), "m04");
    Walk {
        starts: BTreeMap::from([
            (source("a", "inbox"), ListStart::After(read.clone())),
            (source("b", "inbox"), ListStart::Top),
        ]),
        lowest: Some((read, source("a", "inbox"))),
    }
}

fn continued() -> PageRequest {
    let continuation = walk().continuation(ListOrder::NewestFirst, &request());
    request().after(continuation)
}

/// The continuation whose JSON is `json`.
fn written(json: &str) -> PageRequest {
    request().after(Continuation::new(base64url::encode(json.as_bytes())))
}

#[test]
fn a_first_page_starts_every_source_at_its_top() {
    let walk = Walk::resume(&query(), &request()).unwrap();
    assert_eq!(walk.start(&source("a", "inbox")), &ListStart::Top);
    assert_eq!(walk.start(&source("b", "inbox")), &ListStart::Top);
    assert_eq!(walk.lowest, None);
}

#[test]
fn a_continuation_resumes_where_it_was_made_from_its_string_alone() {
    let sent = continued().continuation.unwrap().as_str().to_owned();
    assert!(
        sent.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "{sent}"
    );
    let request = request().after(Continuation::new(sent));
    assert_eq!(Walk::resume(&query(), &request), Ok(walk()));
}

#[test]
fn the_following_page_is_asked_for_as_the_one_before_was() {
    let asked = request().valid_for(Duration::from_secs(60));
    let next = continued().continuation.unwrap();
    let later = "2026-04-01T12:30:00Z".parse().unwrap();
    let following = asked.following(next.clone(), later);
    assert_eq!(
        (&following.continuation, following.now),
        (&Some(next), later)
    );
    let same = |request: &PageRequest| {
        let authority = request.authority.clone();
        (request.limit, authority, request.valid_for)
    };
    assert_eq!(same(&following), same(&asked));
}

#[test]
fn a_place_among_undated_mail_and_the_end_of_a_copy_survive() {
    let end = "2026-03-15T00:00:00.5Z".parse().unwrap();
    for start in [ListStart::After(at(None, "\u{e9}")), ListStart::Before(end)] {
        let mut walk = walk();
        walk.starts.insert(source("b", "inbox"), start);
        let request = request().after(walk.continuation(ListOrder::NewestFirst, &request()));
        assert_eq!(Walk::resume(&query(), &request), Ok(walk));
    }
}

#[test]
fn a_continuation_is_refused_for_other_sources_and_another_authority() {
    let refused = |query: &MailListQuery, request: &PageRequest| Walk::resume(query, request);
    for sources in [
        vec![source("a", "inbox")],
        vec![source("a", "inbox"), source("b", "archive")],
        vec![
            source("a", "inbox"),
            source("b", "inbox"),
            source("c", "inbox"),
        ],
    ] {
        assert_eq!(
            refused(&MailListQuery::newest(sources), &continued()),
            Err(ContinuationError::OtherQuery)
        );
    }
    let other = continued().under(Authority::new("g2"));
    assert_eq!(
        refused(&query(), &other),
        Err(ContinuationError::OtherAuthority)
    );
}

#[test]
fn a_continuation_is_accepted_until_its_time_and_not_at_it() {
    let made = request()
        .valid_for(Duration::from_secs(60))
        .now_continuation();
    let asked_at = |now: &str| {
        let mut request = request().after(made.clone());
        request.now = now.parse().unwrap();
        Walk::resume(&query(), &request).map(|_| ())
    };
    assert_eq!(asked_at("2026-04-01T12:00:59Z"), Ok(()));
    assert_eq!(
        asked_at("2026-04-01T12:01:00Z"),
        Err(ContinuationError::Expired)
    );
}

#[test]
fn a_continuation_valid_for_longer_than_there_is_time_does_not_expire() {
    let made = request().valid_for(Duration::MAX).now_continuation();
    for now in [NOW, "9999-01-01T00:00:00Z"] {
        let mut request = request().after(made.clone());
        request.now = now.parse().unwrap();
        assert_eq!(Walk::resume(&query(), &request), Ok(walk()));
    }
}

#[test]
fn a_continuation_longer_than_one_can_be_is_refused_unread() {
    let padded = |spaces: usize| {
        let good = r#"{"v":1,"order":"newest_first","authority":"g1","expires":"2026-04-02T12:00:00Z","sources":[{"account":"a","mailbox":"inbox","start":"top"},{"account":"b","mailbox":"inbox","start":"top"}],"lowest":null}"#;
        written(&format!("{good}{}", " ".repeat(spaces)))
    };
    assert!(Walk::resume(&query(), &padded(10_000)).is_ok());
    assert_eq!(
        Walk::resume(&query(), &padded(20_000)),
        Err(ContinuationError::OtherQuery)
    );
    // A real one of many mailboxes, which belongs to that list and not to this.
    let many = (0..400).map(|n| {
        let mailbox = format!("mailbox-{n}").as_str().try_into().unwrap();
        MailSource::new("a".try_into().unwrap(), mailbox)
    });
    let many = MailListQuery::newest(many);
    let begun = Walk::resume(&many, &request()).unwrap();
    let next = begun.continuation(many.order, &request());
    assert_eq!(
        Walk::resume(&query(), &request().after(next)),
        Err(ContinuationError::OtherQuery)
    );
    // The longest ids a server gives, and a long authority, are within it.
    let long = |byte: &str| byte.repeat(1_000);
    let source = MailSource::new(
        long("a").as_str().try_into().unwrap(),
        long("\"").as_str().try_into().unwrap(),
    );
    let query = MailListQuery::newest([source.clone()]);
    let request = request().under(Authority::new(long("\u{1}")));
    let place = at(Some(NOW), &long("k"));
    let walk = Walk {
        starts: BTreeMap::from([(source.clone(), ListStart::After(place.clone()))]),
        lowest: Some((place, source)),
    };
    let next = walk.continuation(ListOrder::NewestFirst, &request);
    let request = request.after(next);
    assert_eq!(Walk::resume(&query, &request), Ok(walk));
}

impl PageRequest {
    fn now_continuation(&self) -> Continuation {
        walk().continuation(ListOrder::NewestFirst, self)
    }
}

#[test]
fn another_version_or_order_is_told_apart_from_a_broken_continuation() {
    // Another version is recognised whatever else it holds.
    assert_eq!(
        Walk::resume(&query(), &written(r#"{"v":2,"place":"elsewhere"}"#)),
        Err(ContinuationError::OtherVersion)
    );
    let good = r#"{"v":1,"order":"newest_first","authority":"g1","expires":"2026-04-02T12:00:00Z","sources":[{"account":"a","mailbox":"inbox","start":"top"},{"account":"b","mailbox":"inbox","start":"top"}],"lowest":null}"#;
    assert!(Walk::resume(&query(), &written(good)).is_ok());

    let sent = continued().continuation.unwrap().as_str().to_owned();
    let twice = good.replace(r#""account":"b""#, r#""account":"a""#);
    let nowhere = good.replace(
        r#""lowest":null"#,
        r#""lowest":{"source":2,"at":{"date":null,"key":"m"}}"#,
    );
    for broken in [
        request().after(Continuation::new("")),
        request().after(Continuation::new("not base64!")),
        request().after(Continuation::new(&sent[..sent.len() - 4])),
        written("[]"),
        written(r#"{"v":1}"#),
        written(&good.replace("newest_first", "by_size")),
        written(&good.replace(
            r#""start":"top""#,
            r#""start":{"after":{"date":null,"key":""}}"#,
        )),
        written(&good.replace(r#""start":"top""#, r#""start":{"before":null}"#)),
        written(&twice),
        written(&nowhere),
    ] {
        assert_eq!(
            Walk::resume(&query(), &broken),
            Err(ContinuationError::Malformed)
        );
    }
}

#[test]
fn neither_a_continuation_nor_an_authority_prints_what_it_holds() {
    let request = continued().under(Authority::new("generation"));
    let printed = format!("{request:?}");
    assert!(printed.contains("Authority(<10 bytes>)"), "{printed}");
    let held = request.continuation.unwrap();
    assert!(!printed.contains(held.as_str()), "{printed}");
}
