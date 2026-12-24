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

/// Two listings agree on less than the walk and an earlier listing named: what the server listed
/// at any time is still asked for by id, since a snapshot deletes what it leaves out.
#[tokio::test]
async fn what_an_earlier_listing_named_is_in_the_snapshot() {
    let server = Arc::new(BoundedServer::new(LIMIT).with_query_cap(100));
    server.seed("Email", (0..1203).map(email));
    // The walk stops after two pages, the first listing after four, the other two after two.
    for request in [2, 7, 10, 13] {
        server.answer_no_ids(request);
    }
    // One of the messages only the first listing named is destroyed before it is fetched.
    server.change_after(13, "Email", |store| store.destroy("x00399"));
    let sync = provider_over(&server).sync_email(&account(), None).await;
    let SyncUpdate::Snapshot { objects, present } = sync.expect("two listings agree").update else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!((objects.len(), present.len()), (399, 399));
    assert!(keys(&objects).contains("x00398") && !keys(&objects).contains("x00399"));
}

/// An empty scope of which the server counts one, for ever, in either order a walk takes: the
/// listing says the same, so that is the server's answer.
#[tokio::test]
async fn an_empty_first_answer_repeated_by_a_listing_is_an_empty_scope() {
    let server = Arc::new(BoundedServer::new(LIMIT).with_overcount());
    let mail = provider_over(&server).sync_email(&account(), None).await;
    let events = provider_over(&server)
        .sync_events(&account(), &any_calendar(), None, whole())
        .await;
    let SyncUpdate::Snapshot { present, .. } = mail.expect("empty mail").update else {
        panic!("a first sync is a snapshot");
    };
    assert!(present.is_empty());
    assert!(events.expect("no events").update.is_snapshot());
    assert_eq!(server.request_count(), 2 * 2);
}

/// Nothing listed at first and something after is no answer: the pass is asked for again.
#[tokio::test]
async fn an_empty_first_answer_a_listing_contradicts_fails_the_pass() {
    let server = mailbox_of(1203);
    server.answer_no_ids(0);
    let sync = provider_over(&server).sync_email(&account(), None).await;
    let error = sync.expect_err("1203 are not none");
    assert_eq!(error.class(), FailureClass::Retryable, "{error}");
    assert!(
        error.to_string().contains("counted 1203 and listed none"),
        "{error}"
    );
    assert_eq!(server.request_count(), 2);
}

/// A listing that names nothing contradicts a walk that read messages, however often it comes:
/// the ids are listed again, and only so many times.
#[tokio::test]
async fn an_empty_listing_after_a_walk_that_read_messages_is_taken_again() {
    let once = mailbox_of(1203);
    once.answer_no_ids(3);
    let sync = provider_over(&once).sync_email(&account(), None).await;
    let SyncUpdate::Snapshot { present, .. } = sync.expect("the next listing is whole").update
    else {
        panic!("a first sync is a snapshot");
    };
    assert_eq!((present.len(), once.request_count()), (1203, 5));

    let always = mailbox_of(1203);
    // The walk stops short, so nothing but the listings could say what comes after.
    for request in [1, 2, 3, 4] {
        always.answer_no_ids(request);
    }
    let sync = provider_over(&always).sync_email(&account(), None).await;
    let error = sync.expect_err("no listing named anything");
    assert_eq!(error.class(), FailureClass::Retryable, "{error}");
    assert!(error.to_string().contains("and then none"), "{error}");
    assert_eq!(always.request_count(), 5);
}

/// Listings that each stop short at another place never agree, and the error says that, not that
/// the query changed.
#[tokio::test]
async fn listings_that_never_agree_fail_the_pass_and_say_so() {
    let server = Arc::new(BoundedServer::new(LIMIT).with_query_cap(100));
    server.seed("Email", (0..1203).map(email));
    // The walk takes thirteen pages; the listings end at their second, third and fourth.
    for request in [14, 17, 21] {
        server.answer_no_ids(request);
    }
    let sync = provider_over(&server).sync_email(&account(), None).await;
    let error = sync.expect_err("nothing says what the mailbox holds");
    assert_eq!(error.class(), FailureClass::Retryable, "{error}");
    let said = error.to_string();
    assert!(said.contains("counted more than it listed"), "{said}");
}
