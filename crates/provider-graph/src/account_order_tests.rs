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

/// The account of a server whose delta is `pages`, and which answers for `m1` by its id.
fn serving(pages: [&[Value]; 2]) -> GraphAccount {
    let first = if pages[1].is_empty() {
        ending(pages[0])
    } else {
        continued(pages[0])
    };
    answering(vec![
        ("skiptoken=2", Ok(ending(pages[1]))),
        ("deltatoken=A", Ok(first)),
        (
            "$select=id,isRead,isDraft",
            Ok(json!({ "id": "m1", "isRead": true })),
        ),
        ("/me/messages/m1?", Ok(message("m1"))),
    ])
}

/// The items of a delta over `pages`, in items of `size` messages.
async fn delta(pages: [&[Value]; 2], size: usize) -> Vec<FeedItem> {
    let account = serving(pages);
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
    let cases: [(&str, Value, Value, [&[&str]; 4]); 9] = [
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
            [&["m2", "m1"], &[], &[], &[]],
        ),
        (
            "state, unread",
            state_change("m1"),
            unreadable("m1"),
            [&["m2"], &["m1"], &[], &["m1"]],
        ),
        (
            "unread, state",
            unreadable("m1"),
            state_change("m1"),
            [&["m2"], &["m1"], &[], &["m1"]],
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

/// Across pages the items keep the order, and a reader that follows it arrives at the same. Only a
/// message read and then not is told of twice: its page is gone by, so it stays as it was read.
#[tokio::test]
async fn a_message_named_on_two_pages_is_reported_in_their_order() {
    let (whole, gone, unread) = (message("m1"), removed("m1"), unreadable("m1"));
    let state = state_change("m1");
    let cases: [(&Value, &Value, [&[&str]; 4]); 9] = [
        (&gone, &whole, [&["m2", "m1"], &[], &[], &[]]),
        (&whole, &gone, [&["m2"], &[], &["m1"], &[]]),
        (&unread, &whole, [&["m2", "m1"], &[], &[], &[]]),
        (&unread, &gone, [&["m2"], &[], &["m1"], &[]]),
        (&whole, &unread, [&["m2", "m1"], &[], &[], &["m1"]]),
        (&state, &gone, [&["m2"], &[], &["m1"], &[]]),
        (&gone, &state, [&["m2", "m1"], &[], &[], &[]]),
        (&state, &unread, [&["m2"], &["m1"], &[], &["m1"]]),
        (&unread, &state, [&["m2"], &["m1"], &[], &["m1"]]),
    ];
    for (earlier, later, expected) in cases {
        for size in [0, 1] {
            let first = [message("m2"), earlier.clone()];
            let items = delta([&first, core::slice::from_ref(later)], size).await;
            assert_eq!(
                ids(&netted(items).0),
                expected.map(owned),
                "{earlier}, {later}, by {size}"
            );
        }
    }
}

/// A reader that applies page by page has dropped a message by the time its state changes, so the
/// message comes whole. Once it has, a change of state is only that.
#[tokio::test]
async fn a_message_that_came_back_is_sent_whole_once() {
    let (gone, state) = (removed("m1"), state_change("m1"));
    let first = [gone.clone(), state.clone()];
    let items = delta([&first, core::slice::from_ref(&state)], 0).await;
    let said: Vec<Net> = (items.iter())
        .filter_map(|item| match item {
            FeedItem::Changes(_, changes) => Some(ids(changes)),
            _ => None,
        })
        .collect();
    let whole = [&["m1"][..], &[], &[], &[]].map(owned);
    let patch = [&[][..], &["m1"], &[], &[]].map(owned);
    assert_eq!(said, [whole, patch.clone()]);

    // Named whole before it was removed, it was not handed on.
    let first = [message("m1"), gone.clone()];
    let items = delta([&first, core::slice::from_ref(&state)], 0).await;
    let (changes, _) = netted(items);
    assert_eq!(ids(&changes), [&["m1"][..], &[], &[], &[]].map(owned));

    let same = [gone, message("m1"), state];
    let (changes, _) = netted(delta([&same, &[]], 0).await);
    assert_eq!(ids(&changes), [&["m1"][..], &["m1"], &[], &[]].map(owned));
}

/// One that is gone when it is asked for stays removed.
#[tokio::test]
async fn a_removed_message_that_answers_404_stays_removed() {
    let account = answering(vec![
        ("skiptoken=2", Ok(ending(&[state_change("m1")]))),
        ("deltatoken=A", Ok(continued(&[removed("m1")]))),
        ("/me/messages/m1?", Err((404, json!({})))),
    ]);
    let (changes, _) = pass(&account, Some(STORED)).await;
    assert_eq!(ids(&changes), [&[][..], &[], &["m1"], &[]].map(owned));
}

/// The stream hands on both entries as they came.
#[tokio::test]
async fn the_stream_reports_a_state_change_after_a_removal_as_one() {
    let account = serving([&[removed("m1")], &[state_change("m1")]]);
    let (host, from) = (host(), SyncState::new(STORED));
    let all = SyncWindow::full().into();
    let mut stream = (account.provider).stream_email(&host, Some(&from), all, 0, 0);
    let mut said = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        said.push((
            chunk.changed.len(),
            chunk.patched.len(),
            chunk.removed.len(),
        ));
    }
    assert_eq!(said, [(0, 0, 1), (0, 1, 0), (0, 0, 0)]);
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

/// A listing's older reading goes too, and the server still holds the message.
#[tokio::test]
async fn a_listing_whose_last_entry_for_a_message_is_unreadable_names_it_so() {
    let entries = [message("m2"), message("m1"), unreadable("m1")];
    let account = answering(vec![("messages/delta", Ok(ending(&entries)))]);
    let (changes, _) = pass(&account, None).await;
    assert_eq!(ids(&changes), [&["m2"][..], &[], &[], &["m1"]].map(owned));
    assert!(names(&changes.present).contains(&"m1"));
}
