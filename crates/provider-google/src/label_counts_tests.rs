//! Offline tests of the label counts. The fake answers canned bytes whatever it is sent, so
//! each test reads the request log for what was asked. The two `labels.get` bodies are
//! captured from a real account (`tests/fixtures/README.md`).

use engine_core::mail::Mailbox;

use crate::{
    fetch::labels,
    test_support::{FakeRoute, fake_client_fallible, json, probe_client, recording_client},
};

const LABELS: &str = include_str!("../tests/fixtures/mail/labels.json");
const INBOX: &str = include_str!("../tests/fixtures/mail/label_get_inbox.json");
const USER_LABEL: &str = include_str!("../tests/fixtures/mail/label_get_user.json");

fn routes() -> Vec<(&'static str, FakeRoute)> {
    vec![
        ("/labels/INBOX?", Ok(json(INBOX))),
        ("/labels/Label_1?", Ok(json(USER_LABEL))),
        (
            "/labels/Label_2?",
            Err((500, json(r#"{"error":{"code":500}}"#))),
        ),
        ("/labels", Ok(json(LABELS))),
    ]
}

fn find<'a>(mailboxes: &'a [Mailbox], id: &str) -> &'a Mailbox {
    mailboxes.iter().find(|m| m.id.as_str() == id).unwrap()
}

#[tokio::test]
async fn the_listed_labels_carry_the_servers_counts() {
    let (client, _) = recording_client(routes());
    let mailboxes = labels(&client, &[]).await.unwrap().0;
    // The values of the captured `labels.get` bodies: messages, not threads.
    let inbox = find(&mailboxes, "INBOX");
    assert_eq!(
        (inbox.total_count, inbox.unread_count),
        (Some(108), Some(81))
    );
    let user = find(&mailboxes, "Label_1");
    assert_eq!((user.total_count, user.unread_count), (Some(1), Some(0)));
}

#[tokio::test]
async fn one_failed_get_leaves_that_labels_counts_absent_and_the_list_whole() {
    let (client, _) = recording_client(routes());
    let mailboxes = labels(&client, &[]).await.unwrap().0;
    let failed = find(&mailboxes, "Label_2");
    assert_eq!((failed.total_count, failed.unread_count), (None, None));
    // Its neighbours are counted, and the list is the same one.
    assert_eq!(find(&mailboxes, "INBOX").total_count, Some(108));
    assert!(mailboxes.iter().any(|m| m.id.as_str() == "ALL_MAIL"));
}

#[tokio::test]
async fn each_listed_label_is_asked_once_for_its_two_counts_and_all_mail_not_at_all() {
    let (client, log) = recording_client(routes());
    let mailboxes = labels(&client, &[]).await.unwrap().0;
    let log = log.lock().unwrap();
    let gets: Vec<&str> = log
        .iter()
        .filter(|r| r.method == "GET" && r.url.contains("/labels/"))
        .map(|r| r.url.as_str())
        .collect();
    // One request per listed mailbox except the synthetic one; `fields` keeps the answer to
    // the two counts a mailbox carries.
    assert_eq!(gets.len(), mailboxes.len() - 1, "{gets:?}");
    assert!(
        gets.iter()
            .all(|u| u.ends_with("?fields=messagesTotal,messagesUnread"))
    );
    assert!(gets.iter().any(|u| u.contains("/labels/INBOX?")));
    assert!(!gets.iter().any(|u| u.contains("ALL_MAIL")));
    // The keyword-only labels are not mailboxes, so they are not asked about either.
    assert!(
        !gets
            .iter()
            .any(|u| u.contains("/labels/STARRED") || u.contains("/labels/UNREAD"))
    );
    assert_eq!(find(&mailboxes, "ALL_MAIL").total_count, None);
}

#[tokio::test]
async fn the_gets_run_concurrently_but_within_the_fan_out_ceiling() {
    let (client, state) = probe_client(routes());
    labels(&client, &[]).await.unwrap();
    assert!(state.peak() > 1, "peak {}", state.peak());
    assert!(state.peak() <= crate::fetch::MAX_CONCURRENT_GETS + 1);
}

#[tokio::test]
async fn a_label_list_without_any_get_route_still_lists() {
    // Every `labels.get` fails (no route): the list is returned, all counts absent.
    let client = fake_client_fallible(vec![("/labels", Ok(json(LABELS)))]);
    let mailboxes = labels(&client, &[]).await.unwrap().0;
    assert!(mailboxes.iter().all(|m| m.total_count.is_none()));
}

#[tokio::test]
async fn an_authentication_failure_on_one_get_fails_the_list_like_the_list_call_would() {
    let mut routes = routes();
    routes.insert(
        0,
        (
            "/labels/Label_3?",
            Err((401, json(r#"{"error":{"code":401}}"#))),
        ),
    );
    let (client, _) = recording_client(routes);
    let err = labels(&client, &[]).await.unwrap_err();
    assert_eq!(
        err.failure_class(),
        engine_core::error::FailureClass::Authentication
    );
}

#[tokio::test]
async fn a_label_id_is_a_path_segment_not_path_syntax() {
    let list = json(r#"{"labels":[{"id":"a/b?c","name":"Odd","type":"user"}]}"#);
    let (client, log) = recording_client(vec![
        (
            "/labels/a%2Fb%3Fc?",
            Ok(json(r#"{"messagesTotal":4,"messagesUnread":2}"#)),
        ),
        ("/labels", Ok(list)),
    ]);
    let mailboxes = labels(&client, &[]).await.unwrap().0;
    assert_eq!(find(&mailboxes, "a/b?c").total_count, Some(4));
    let log = log.lock().unwrap();
    assert!(
        log.iter()
            .any(|r| r.url.contains("/labels/a%2Fb%3Fc?fields=")),
        "{log:?}"
    );
}
