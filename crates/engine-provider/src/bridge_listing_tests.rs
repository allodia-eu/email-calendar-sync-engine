//! How the bridge ends a listing its adapter cannot prove whole.

use super::*;
use crate::{ListedAfter, NotGiven, NotGivenReason};

/// A pass that lists keys and drains no change: `m2` may have arrived, and `m1` changed, before it
/// began, and it says so of neither. Nor does it say that a message it leaves out is gone.
fn listing() -> Vec<EmailChunk> {
    vec![
        EmailChunk::reconcile_page(Vec::new(), vec![key("m1")], None),
        EmailChunk::reconcile_last(Vec::new(), vec![key("m2")], None, SyncState::new("s1"))
            .with_unproven(ListedAfter::NoCheckpoint),
    ]
}

#[tokio::test]
async fn a_listing_that_may_lack_earlier_changes_is_only_progress() {
    assert_eq!(
        raw_end(listing()).await,
        PassOutcome::Listed {
            at: at("s1"),
            after: ListedAfter::NoCheckpoint,
        }
    );
    let Collected::Unfinished(partial) = outcome(listing()).await.unwrap() else {
        panic!("a listing alone finishes nothing");
    };
    assert_eq!(
        (partial.resume(), partial.why()),
        (&at("s1"), Stopped::Listed(ListedAfter::NoCheckpoint))
    );
}

/// The server no longer knew the baseline and listed the folder instead: what it destroyed between
/// the baseline and the listing is in no pass, so a host has to be able to tell this end from a
/// delta's, even where both deliver the same messages from the same checkpoint. A host that stores
/// checkpoints as they come must not find one here before it is told.
#[tokio::test]
async fn a_listing_in_place_of_a_delta_is_told_apart_from_one() {
    let arrival = || vec![message("m1")];
    let to = || SyncState::new("s2");
    let delta = vec![EmailChunk::additive(arrival(), Vec::new(), None, to())];
    let listing = |changed, present| {
        vec![
            EmailChunk::reconcile_last(changed, present, None, to())
                .with_unproven(ListedAfter::LostCheckpoint),
        ]
    };
    let mut ends = Vec::new();
    for chunks in [
        delta,
        listing(arrival(), vec![key("m1")]),
        // The folder is empty by now, so the listing delivers nothing but its end.
        listing(Vec::new(), Vec::new()),
    ] {
        let Collected::Unfinished(partial) = outcome(chunks).await.unwrap() else {
            panic!("the bridge can finish neither");
        };
        assert_eq!(partial.resume(), &at("s2"));
        assert_eq!(partial.seen().destroyed(), []);
        ends.push((partial.seen().messages().len(), partial.why()));
    }
    assert_eq!(
        ends,
        [
            (1, Stopped::Unproven),
            (1, Stopped::Listed(ListedAfter::LostCheckpoint)),
            (0, Stopped::Listed(ListedAfter::LostCheckpoint))
        ]
    );

    let bridged = Bridged::new(
        Scripted::streaming(listing(arrival(), vec![key("m1")])),
        account(),
    );
    let (scope, from) = (scope(), at("s1"));
    let window = MailboxWindows::new(SyncWindow::full());
    let feed = bridged.mail_feed().unwrap();
    let mut pass = feed.pass(&scope, Some(&from), window, FeedTuning::default());
    while !matches!(pass.next().await, Ok(FeedItem::End(_))) {}
    assert_eq!(pass.last(), None, "the end alone carries the checkpoint");
}

/// The rest of a listing an earlier pass began is additive, since it saw only part of the keys. It
/// ends as a listing all the same, by its last chunk and not by one before it.
#[tokio::test]
async fn the_rest_of_a_listing_ends_as_one() {
    let step = |id, state| {
        let to = SyncState::new(state);
        EmailChunk::additive(vec![message(id)], Vec::new(), None, to)
    };
    let last = step("m2", "s2").with_unproven(ListedAfter::NoCheckpoint);
    let Collected::Unfinished(partial) = outcome(vec![step("m1", "s1"), last]).await.unwrap()
    else {
        panic!("the rest of a listing finishes nothing");
    };
    assert_eq!(partial.seen().messages().len(), 2);
    assert_eq!(
        (partial.resume(), partial.why()),
        (&at("s2"), Stopped::Listed(ListedAfter::NoCheckpoint))
    );
}

/// Mail the stream went on without is named to a feed's reader too, on a chunk that holds nothing
/// else as on any other.
#[tokio::test]
async fn a_message_the_server_did_not_give_is_named() {
    let missing = NotGiven::new(key("m2"), NotGivenReason::Refused);
    let chunk = EmailChunk::additive(Vec::new(), Vec::new(), None, SyncState::new("s1"));
    let chunks = vec![chunk.with_not_given(vec![missing])];
    let Collected::Unfinished(partial) = outcome(chunks).await.unwrap() else {
        panic!("a bridged delta finishes nothing");
    };
    assert_eq!(partial.seen().unreadable(), [key("m2")]);
}
