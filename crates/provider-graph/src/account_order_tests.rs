//! Several entries for one message in one pass: the feed reports the message as it last was.
//!
//! Microsoft documents that one item may be contained several times in an answer, so each order is
//! read within a page and across two, and in items of every size.

use super::{unreadable::unreadable, *};

/// The ids a pass comes to: changed, patched, removed and unreadable.
type Net = [Vec<String>; 4];

fn owned(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|&id| id.to_owned()).collect()
}

fn ids(changes: &FeedChanges) -> Net {
    let patched: Vec<_> = changes.patched.iter().map(|p| p.key.as_str()).collect();
    [
        owned(&changed(changes)),
        owned(&patched),
        owned(&names(&changes.removed)),
        owned(&names(&changes.unreadable)),
    ]
}

/// A change of state alone, which is read by the message's id.
fn state_change(id: &str) -> Value {
    json!({ "id": id, "isRead": true })
}

/// The items of a delta over `pages`, in items of `size` messages.
async fn delta(pages: [&[Value]; 2], size: usize) -> Vec<FeedItem> {
    let first = if pages[1].is_empty() {
        ending(pages[0])
    } else {
        continued(pages[0])
    };
    let account = answering(vec![
        ("skiptoken=2", Ok(ending(pages[1]))),
        ("deltatoken=A", Ok(first)),
        (
            "$select=id,isRead",
            Ok(json!({ "id": "m1", "isRead": true })),
        ),
    ]);
    let (from, all) = (at(&account, STORED), SyncWindow::full().into());
    let tuning = FeedTuning {
        fetch_batch: 0,
        chunk_size: size,
    };
    let (items, failure) = items(&account, Some(&from), all, tuning).await;
    assert!(failure.is_none(), "{failure:?}");
    items
}

/// `m2` is listed first, so that an item of one message does not hold what follows it.
#[tokio::test]
async fn a_message_named_twice_is_reported_as_it_last_was() {
    let cases: [(&str, Value, Value, [&[&str]; 4]); 7] = [
        (
            "back",
            removed("m1"),
            message("m1"),
            [&["m2", "m1"], &[], &[], &[]],
        ),
        (
            "gone",
            message("m1"),
            removed("m1"),
            [&["m2"], &[], &["m1"], &[]],
        ),
        (
            "read",
            unreadable("m1"),
            message("m1"),
            [&["m2", "m1"], &[], &[], &[]],
        ),
        (
            "back, unread",
            removed("m1"),
            unreadable("m1"),
            [&["m2"], &[], &[], &["m1"]],
        ),
        (
            "unread, gone",
            unreadable("m1"),
            removed("m1"),
            [&["m2"], &[], &["m1"], &[]],
        ),
        (
            "state, gone",
            state_change("m1"),
            removed("m1"),
            [&["m2"], &[], &["m1"], &[]],
        ),
        (
            "back, state",
            removed("m1"),
            state_change("m1"),
            [&["m2"], &["m1"], &[], &[]],
        ),
    ];
    for (case, earlier, later, expected) in cases {
        let expected = expected.map(owned);
        for size in [0, 1] {
            // Within a page no order is left to tell, so no item may contradict another.
            let page = [message("m2"), earlier.clone(), later.clone()];
            let mut said = Net::default();
            let items = delta([&page, &[]], size).await;
            for item in &items {
                if let FeedItem::Changes(_, changes) = item {
                    for (all, more) in said.iter_mut().zip(ids(changes)) {
                        all.extend(more);
                    }
                }
            }
            assert_eq!(said, expected, "{case}, in one page, by {size}");
            assert_eq!(ids(&netted(items).0), expected, "{case}, netted, by {size}");
        }
    }
}

/// Across pages the items keep the order, and a reader that follows it arrives at the same.
#[tokio::test]
async fn a_message_named_on_two_pages_is_reported_in_their_order() {
    for (earlier, later, expected) in [
        (
            removed("m1"),
            message("m1"),
            [&["m2", "m1"][..], &[], &[], &[]],
        ),
        (message("m1"), removed("m1"), [&["m2"], &[], &["m1"], &[]]),
        (
            unreadable("m1"),
            message("m1"),
            [&["m2", "m1"], &[], &[], &[]],
        ),
        (
            unreadable("m1"),
            removed("m1"),
            [&["m2"], &[], &["m1"], &[]],
        ),
    ] {
        for size in [0, 1] {
            let first = [message("m2"), earlier.clone()];
            let items = delta([&first, core::slice::from_ref(&later)], size).await;
            assert_eq!(
                ids(&netted(items).0),
                expected.map(owned),
                "{later}, by {size}"
            );
        }
    }
}

/// A message read and then not: the older reading would hide, in a later item, that it is out of
/// date.
#[tokio::test]
async fn a_message_read_and_then_unreadable_on_one_page_is_named_unreadable() {
    let page = [message("m2"), message("m1"), unreadable("m1")];
    for size in [0, 1] {
        let (changes, _) = netted(delta([&page, &[]], size).await);
        assert_eq!(ids(&changes), [&["m2"][..], &[], &[], &["m1"]].map(owned));
    }
}

/// A listing's present keys follow the same rule.
#[tokio::test]
async fn a_listing_that_takes_a_message_back_does_not_name_it_present() {
    let entries = [message("m1"), removed("m1"), removed("m2"), message("m2")];
    let account = answering(vec![("messages/delta", Ok(ending(&entries)))]);
    let (changes, _) = pass(&account, None).await;
    assert_eq!(names(&changes.present), ["m2"]);
    assert_eq!(changed(&changes), ["m2"]);
    assert_eq!(names(&changes.removed), ["m1"]);
}
