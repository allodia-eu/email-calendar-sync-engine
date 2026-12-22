//! What an import becomes when the answer to its request is lost, cut short, or is not an
//! answer to the import at all: through the real transport, counting the requests that reached
//! the server.

use engine_core::error::FailureClass;
use engine_http::test_server::{reply, scripted, user_agent};
use serde_json::json;

use super::{
    scripted::{account, message},
    *,
};
use crate::{Credentials, JmapConfig, provider::provider_test_support::fixture};

fn json_reply(status: &str, body: &str) -> String {
    reply(status, "application/json", body)
}

/// What each of two messages was answered, one message to a request, and how many imports the
/// server read where it answered the first with `answer`.
async fn two_imports(answer: String) -> ([ProviderResult<ImportedMessage>; 2], usize) {
    let mut session = fixture("session_shared_accounts.json");
    session["capabilities"]["urn:ietf:params:jmap:core"]["maxObjectsInSet"] = json!(1);
    let (base, seen) = scripted(vec![
        json_reply("200 OK", &session.to_string()),
        answer,
        json_reply("200 OK", &scripted::stored(&[1], &[1]).to_string()),
    ]);
    let config = JmapConfig::new(base, Credentials::basic("alice", "pw"), user_agent())
        .with_session_path("/jmap/session");
    let provider = JmapProvider::connect(config).await.expect("session");
    let batch = [message(10, 1), message(10, 1)];
    let answers = provider.import_messages(&account(), &batch).await;
    let imports = seen.lock().unwrap().len() - 1;
    (answers.try_into().expect("one answer each"), imports)
}

/// The message may be stored, so it is asked about and not called "not stored"; the one after
/// it never left, and is.
#[tokio::test]
async fn an_answer_that_does_not_refuse_the_import_leaves_it_unknown() {
    let cut_short = |status: &str| {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 90\r\n\r\n{{\"m\""
        )
    };
    let untyped = r#"{"type":"about:blank","status":500,"title":"Internal Server Error"}"#;
    let mut wrong = Vec::new();
    for (name, answer) in [
        ("dropped", String::new()),
        ("cut short", cut_short("200 OK")),
        ("empty", json_reply("200 OK", "")),
        ("not json", json_reply("200 OK", "<html>")),
        ("500 empty", json_reply("500 Internal Server Error", "")),
        ("500", json_reply("500 Internal Server Error", untyped)),
        ("500 cut short", cut_short("500 Internal Server Error")),
        ("502", json_reply("502 Bad Gateway", "")),
        ("503 empty", json_reply("503 Service Unavailable", "")),
        ("504", json_reply("504 Gateway Timeout", "")),
    ] {
        let ([first, second], imports) = two_imports(answer).await;
        let first = first.expect_err(name);
        if !first.requires_confirmation() || first.detail().contains("not stored") || imports != 1 {
            wrong.push(format!("{name}: {first}, {imports} imports"));
        }
        let second = second.expect_err(name);
        assert!(!second.requires_confirmation(), "{name}: {second}");
        assert!(second.detail().starts_with("not sent"), "{name}: {second}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A request-level problem (RFC 8620 §3.6.1) says the request was not run, whatever status
/// carries it.
#[tokio::test]
async fn a_server_error_that_states_a_refusal_stored_nothing() {
    let limit = r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}"#;
    let ([first, second], imports) =
        two_imports(json_reply("503 Service Unavailable", limit)).await;
    let first = first.unwrap_err();
    assert_eq!(first.class(), FailureClass::Retryable, "{first}");
    assert!(first.detail().starts_with("not stored"), "{first}");
    assert!(second.unwrap_err().detail().starts_with("not sent"));
    assert_eq!(imports, 1);
}

/// One request, two messages, and an answer that names one of them: that one is stored, and
/// nothing is said to have failed.
#[tokio::test]
async fn a_message_a_partial_answer_leaves_out_is_unknown_beside_the_one_it_names() {
    let (provider, scripted) = scripted::target(
        scripted::session(|_| {}),
        vec![Ok(scripted::stored(&[0], &[0, 1]))],
        vec![],
    );
    let answers = provider
        .import_messages(&account(), &[message(10, 1), message(10, 1)])
        .await;
    assert_eq!(scripted::key(&answers[0]), "M0");
    assert!(answers[1].as_ref().unwrap_err().requires_confirmation());
    assert_eq!(scripted.sent.lock().unwrap().len(), 1);
}
