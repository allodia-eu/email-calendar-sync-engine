//! A server that holds requests to less than its session's `maxSizeRequest` (Stalwart v1.0.2 did,
//! at about its `maxUploadSize`, STALWART-13 in `spec-deviations.md`): the batch is split until its
//! requests are taken, and nothing fails `Permanent` for it.

use std::sync::Arc;

use engine_core::error::FailureClass;

use super::{scripted::*, *};

fn capped(cap: usize, uploads: Vec<Result<String, JmapError>>) -> (JmapProvider, Arc<Scripted>) {
    let (provider, scripted) = target(session(|_| {}), vec![], uploads);
    *scripted.cap.lock().unwrap() = Some(cap);
    (provider, scripted)
}

fn uploads(n: usize) -> Vec<Result<String, JmapError>> {
    (0..n).map(|n| Ok(format!("U{n}"))).collect()
}

fn refused(scripted: &Scripted) -> usize {
    scripted.refused.lock().unwrap().len()
}

/// Every request the server took was within `cap`, and every one it refused was over it.
fn assert_sizes_against(scripted: &Scripted, cap: usize) {
    let size = |r: &serde_json::Value| serde_json::to_vec(r).unwrap().len();
    assert!(scripted.sent.lock().unwrap().iter().all(|r| size(r) <= cap));
    assert!(
        scripted
            .refused
            .lock()
            .unwrap()
            .iter()
            .all(|r| size(r) > cap)
    );
}

#[tokio::test]
async fn a_batch_the_server_refuses_for_its_size_is_split_until_it_is_taken() {
    let (provider, scripted) = capped(100_000, vec![]);
    let batch: Vec<_> = (0..3).map(|_| message(40_000, 1)).collect();
    let answers = provider.import_messages(&account(), &batch).await;

    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(key(answer), format!("M{n}"));
    }
    // One refusal teaches the size: the rest are not sent at the size that failed.
    assert_eq!(refused(&scripted), 1);
    assert_sizes_against(&scripted, 100_000);
    let stored: usize = scripted
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|r| r["methodCalls"][1][1]["emails"].as_object().unwrap().len())
        .sum();
    assert_eq!(stored, 3);
}

#[tokio::test]
async fn the_size_a_refusal_teaches_holds_for_the_groups_after_it() {
    let (provider, scripted) = capped(100_000, vec![]);
    let batch: Vec<_> = (0..8).map(|_| message(40_000, 1)).collect();
    let answers = provider.import_messages(&account(), &batch).await;
    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(key(answer), format!("M{n}"));
    }
    // 8, then 4, then 2 messages were refused; the groups after them were sized by what failed.
    assert_eq!(refused(&scripted), 3);
    assert_sizes_against(&scripted, 100_000);
}

#[tokio::test]
async fn a_message_too_big_to_go_inline_goes_by_the_upload_url() {
    let (provider, scripted) = capped(20_000, uploads(1));
    let answers = provider
        .import_messages(&account(), &[message(15_000, 1)])
        .await;
    assert_eq!(key(&answers[0]), "M0");
    assert_eq!(scripted.uploaded.lock().unwrap().len(), 1);
    assert_eq!(refused(&scripted), 1);
}

#[tokio::test]
async fn many_messages_over_the_cap_do_not_each_cost_a_refused_request() {
    let (provider, scripted) = capped(20_000, uploads(10));
    let batch: Vec<_> = (0..10).map(|_| message(15_000, 1)).collect();
    let answers = provider.import_messages(&account(), &batch).await;
    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(key(answer), format!("M{n}"));
    }
    assert_eq!(scripted.uploaded.lock().unwrap().len(), 10);
    // Once a single message is refused, the others over that size go by URL without trying.
    assert!(refused(&scripted) <= 5, "{} refused", refused(&scripted));
    assert_sizes_against(&scripted, 20_000);
}

#[tokio::test]
async fn a_refusal_beside_messages_already_going_by_url_keeps_the_order() {
    let (provider, scripted) = capped(100_000, uploads(1));
    let batch = [
        message(8_000_000, 1),
        message(40_000, 1),
        message(40_000, 1),
        message(40_000, 1),
    ];
    let answers = provider.import_messages(&account(), &batch).await;
    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(key(answer), format!("M{n}"));
    }
    assert_eq!(scripted.uploaded.lock().unwrap().len(), 1);
    assert_sizes_against(&scripted, 100_000);
}

#[tokio::test]
async fn a_message_no_request_can_carry_is_unavailable_not_permanent() {
    let (provider, _) = capped(5_000, uploads(1));
    let answers = provider
        .import_messages(&account(), &[message(15_000, 1), message(100, 1)])
        .await;
    // By URL its request is small enough; the control is a cap below even that.
    assert_eq!(key(&answers[0]), "M0");
    assert_eq!(key(&answers[1]), "M1");

    let (provider, _) = capped(100, uploads(1));
    let answers = provider
        .import_messages(&account(), &[message(100, 1)])
        .await;
    let refused = answers[0].as_ref().unwrap_err();
    assert!(refused.is_item_unavailable(), "{refused}");
    assert!(!refused.requires_confirmation(), "{refused}");
}

#[tokio::test]
async fn without_an_upload_url_a_message_too_big_for_a_request_is_unavailable() {
    let no_url = |doc: &mut serde_json::Value| {
        doc.as_object_mut().unwrap().remove("uploadUrl");
    };
    let (provider, scripted) = target(session(no_url), vec![], vec![]);
    *scripted.cap.lock().unwrap() = Some(20_000);
    let answers = provider
        .import_messages(&account(), &[message(15_000, 1), message(100, 1)])
        .await;
    assert!(answers[0].as_ref().unwrap_err().is_item_unavailable());
    assert_eq!(key(&answers[1]), "M1");
}

#[tokio::test]
async fn a_throttle_or_refused_credential_in_the_upload_ends_the_batch() {
    for (status, class) in [
        (429, FailureClass::RateLimited),
        (401, FailureClass::Authentication),
    ] {
        let (provider, scripted) = capped(20_000, vec![Err(JmapError::status(status, ""))]);
        let batch = [message(15_000, 1), message(100, 1), message(100, 1)];
        let answers = provider.import_messages(&account(), &batch).await;
        let first = answers[0].as_ref().unwrap_err();
        assert_eq!(first.class(), class, "{status}");
        for later in &answers[1..] {
            let unsent = later.as_ref().unwrap_err();
            assert!(!unsent.requires_confirmation(), "{status}: {unsent}");
        }
        assert!(scripted.sent.lock().unwrap().is_empty(), "{status}");
    }
}

#[tokio::test]
async fn only_the_size_refusal_is_split_on() {
    // Another limit, and the right limit under another type, are not about the batch's size.
    for body in [
        r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxCallsInRequest"}"#,
        r#"{"type":"urn:ietf:params:jmap:error:notRequest","limit":"maxSizeRequest"}"#,
    ] {
        let (provider, scripted) = target(
            session(|_| {}),
            vec![Err(JmapError::status(400, body))],
            vec![],
        );
        let batch = [message(10, 1), message(10, 1)];
        let answers = provider.import_messages(&account(), &batch).await;
        assert!(answers.iter().all(Result::is_err), "{body}");
        assert_eq!(scripted.sent.lock().unwrap().len(), 1, "{body}");
    }
}
