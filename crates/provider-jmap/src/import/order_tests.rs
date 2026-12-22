//! The order a batch's messages stand in on the wire: a server that carries out a request in the
//! order it is written stores the batch in order, so what a request left half done stored is the
//! batch's first messages.

use engine_core::{ids::MailboxId, membership::Memberships, raw::RawMime};
use engine_provider::import::MessageImport;
use serde_json::json;

use super::{scripted::*, *};

/// The `n`th message, told from the others by its mailbox and its bytes.
fn numbered(n: usize) -> MessageImport {
    MessageImport::new(
        RawMime::new(format!("message {n}").into_bytes()),
        Memberships::of_one(MailboxId::try_from(format!("mb{n}").as_str()).unwrap()),
    )
}

/// Where each of `needles` stands in `text`, each there once.
fn positions(text: &str, needles: impl Iterator<Item = String>) -> Vec<usize> {
    needles
        .map(|needle| {
            let found: Vec<usize> = text.match_indices(&needle).map(|(at, _)| at).collect();
            assert_eq!(found.len(), 1, "{needle}");
            found[0]
        })
        .collect()
}

/// 120 messages: past the counts at which a position gains a digit, where ids that are bare
/// numbers sort `10` before `2`.
#[tokio::test]
async fn a_batch_stands_in_order_on_the_wire_and_each_answer_reaches_its_message() {
    const MESSAGES: usize = 120;
    let (provider, scripted) = target(session(|_| {}), vec![], vec![]);
    let batch: Vec<MessageImport> = (0..MESSAGES).map(numbered).collect();
    let answers = provider.import_messages(&account(), &batch).await;

    let sent = scripted.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "one request carries them all");
    let calls = &sent[0]["methodCalls"];
    // Read as text: a parsed map would be sorted again, whatever was sent.
    let blobs = calls[0][1]["create"].to_string();
    let bytes = |n| engine_rfc5322::base64_encode(format!("message {n}").as_bytes());
    let blobs = positions(&blobs, (0..MESSAGES).map(|n| format!("\"{}\"", bytes(n))));
    assert!(blobs.is_sorted(), "the blobs: {blobs:?}");
    let emails = calls[1][1]["emails"].to_string();
    let emails = positions(&emails, (0..MESSAGES).map(|n| format!("\"mb{n}\"")));
    assert!(emails.is_sorted(), "the emails: {emails:?}");

    // The scripted server names the email at position `n` `M<n>`.
    assert_eq!(answers.len(), MESSAGES);
    for (n, answer) in answers.iter().enumerate() {
        let email = &calls[1][1]["emails"][wire::email_creation(n)];
        assert_eq!(email["mailboxIds"], json!({ format!("mb{n}"): true }));
        assert_eq!(key(answer), format!("M{n}"));
    }
}

/// Every position a batch can have within what the plan reserves for a creation id.
#[test]
fn creation_ids_sort_as_text_in_batch_order() {
    let positions = [0, 9, 10, 99, 100, 999_999_999, 1_000_000_000, 4_294_967_295];
    for ids in [
        positions.map(wire::email_creation),
        positions.map(wire::blob_creation),
    ] {
        assert!(ids.is_sorted(), "{ids:?}");
        assert!(ids.iter().all(|id| id.len() == ids[0].len()), "{ids:?}");
    }
}
