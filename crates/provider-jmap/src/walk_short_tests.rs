//! A server that counts more than it lists.

use super::*;

/// A server that counts one more than it lists, for ever: the walk ends at a page with no ids, and
/// the closing listing at another. Two listings that give the same ids are what there is, whether
/// the scope took one page or several.
#[tokio::test]
async fn a_count_steadily_one_too_high_does_not_fail_a_snapshot() {
    for (held, requests) in [(10, 4), (1203, 6)] {
        let server = Arc::new(BoundedServer::new(LIMIT).with_overcount());
        server.seed("Email", (0..held).map(email));
        let sync = provider_over(&server).sync_email(&account(), None).await;
        let SyncUpdate::Snapshot { objects, present } = sync.expect("it lists the same").update
        else {
            panic!("a first sync is a snapshot");
        };
        assert_eq!((objects.len(), present.len()), (held, held));
        assert_eq!(server.request_count(), requests);
    }
}

/// The closing listing stops short of messages the walk saw: it does not give the same ids, so the
/// next one is asked for, and what that one gives stands.
#[tokio::test]
async fn a_closing_listing_that_stops_short_is_taken_again() {
    let server = Arc::new(BoundedServer::new(LIMIT).with_query_cap(LIMIT));
    server.seed("Email", (0..1203).map(email));
    // The walk's three pages, then the first listing's second.
    server.answer_no_ids(4);
    let sync = provider_over(&server).sync_email(&account(), None).await;
    let SyncUpdate::Snapshot { present, .. } = sync.expect("the second listing is whole").update
    else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!(present.len(), 1203);
    assert_eq!(server.request_count(), 3 + 2 + 3);
}

/// A later page that lists nothing while the server counts more may have left messages out: the
/// listing after it finds them.
#[tokio::test]
async fn a_walk_that_stops_short_is_completed_by_the_closing_listing() {
    let server = mailbox_of(1203);
    server.answer_no_ids(1);
    let sync = provider_over(&server).sync_email(&account(), None).await;
    let SyncUpdate::Snapshot { objects, present } = sync.expect("the listing is whole").update
    else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!((objects.len(), present.len()), (1203, 1203));
}

/// Listings that each stop short at another place never agree, and the error says that, not that
/// the query changed. An empty first page of a listing is no listing at all.
#[tokio::test]
async fn listings_that_never_agree_fail_the_pass_and_say_so() {
    let short_at = async |empty: &[usize]| {
        let server = Arc::new(BoundedServer::new(LIMIT).with_query_cap(100));
        server.seed("Email", (0..1203).map(email));
        for request in empty {
            server.answer_no_ids(*request);
        }
        let sync = provider_over(&server).sync_email(&account(), None).await;
        let error = sync.expect_err("nothing says what the mailbox holds");
        assert_eq!(error.class(), FailureClass::Retryable, "{error}");
        error.to_string()
    };
    // The walk takes thirteen pages; the listings end at their second, third and fourth.
    let differing = short_at(&[14, 17, 21]).await;
    assert!(
        differing.contains("counted more than it listed"),
        "{differing}"
    );
    let nothing = short_at(&[13]).await;
    assert!(
        nothing.contains("counted 1203 and listed none"),
        "{nothing}"
    );
}
