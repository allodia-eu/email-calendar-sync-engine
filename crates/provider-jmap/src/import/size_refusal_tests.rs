//! A server that holds requests to less than its session's `maxSizeRequest` (Stalwart refuses
//! above about its `maxUploadSize`, `spec-deviations.md`): the batch is split until its
//! requests are taken, and nothing fails `Permanent` for it.

use std::sync::{Arc, atomic::Ordering};

use super::{scripted::*, *};

fn capped(cap: usize, uploads: Vec<Result<String, JmapError>>) -> (JmapProvider, Arc<Scripted>) {
    let (provider, scripted) = target(session(|_| {}), vec![], uploads);
    *scripted.cap.lock().unwrap() = Some(cap);
    (provider, scripted)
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
    assert_eq!(scripted.too_big.load(Ordering::SeqCst), 1);
    let sent = scripted.sent.lock().unwrap();
    assert!(
        sent.iter()
            .all(|r| serde_json::to_vec(r).unwrap().len() <= 100_000)
    );
    // Each message is stored once.
    let stored: usize = sent
        .iter()
        .map(|r| r["methodCalls"][1][1]["emails"].as_object().unwrap().len())
        .sum();
    assert_eq!(stored, 3);
}

#[tokio::test]
async fn a_message_too_big_to_go_inline_goes_by_the_upload_url() {
    let (provider, scripted) = capped(20_000, vec![Ok("U0".into())]);
    let answers = provider
        .import_messages(&account(), &[message(15_000, 1)])
        .await;
    assert_eq!(key(&answers[0]), "M0");
    assert_eq!(scripted.uploaded.lock().unwrap().len(), 1);
    assert_eq!(scripted.too_big.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_message_no_request_can_carry_is_unavailable_not_permanent() {
    let (provider, _) = capped(5_000, vec![Ok("U0".into())]);
    let answers = provider
        .import_messages(&account(), &[message(15_000, 1), message(100, 1)])
        .await;
    // By URL its request is small enough; the control is a cap below even that.
    assert_eq!(key(&answers[0]), "M0");
    assert_eq!(key(&answers[1]), "M1");

    let (provider, _) = capped(100, vec![Ok("U0".into())]);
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
async fn only_the_size_refusal_is_split_on() {
    let (provider, scripted) = target(
        session(|_| {}),
        vec![Err(JmapError::status(
            400,
            r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxCallsInRequest"}"#,
        ))],
        vec![],
    );
    let batch = [message(10, 1), message(10, 1)];
    let answers = provider.import_messages(&account(), &batch).await;
    assert!(answers.iter().all(Result::is_err));
    assert_eq!(scripted.sent.lock().unwrap().len(), 1);
}
