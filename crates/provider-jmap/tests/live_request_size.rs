//! Gated live test: a server that refuses a request over a size the client's session does not
//! state, and an import that meets it.
//!
//! The provider connects while `x:Jmap.maxRequestSize` (Stalwart's `maxSizeRequest`) is as
//! shipped, 10,000,000; the setting is then lowered, which is what a server does that holds
//! requests to less than its session says, or whose limit changed since the session was read.
//! The setting is server-wide and put back to what Stalwart ships whether the run passes or
//! not. Hold the harness lock meanwhile.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_request_size -- --nocapture
//! ```

#![cfg(feature = "import")]

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId},
    membership::Memberships,
    raw::RawMime,
};
use engine_provider::{MailboxEdit, MailboxWrites, Provider, import::MessageImport};
use futures_util::FutureExt;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use serde_json::{Value, json};
use stalwart_harness::Harness;

/// What Stalwart ships (`x:Jmap.maxRequestSize`, which the harness leaves as it is).
const SHIPPED: u64 = 10_000_000;
const LOWERED: u64 = 100_000;

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn mail(subject: &str, run: u128, body: usize) -> RawMime {
    let mut text = format!(
        "From: Sender <sender@example.com>\r\nTo: Receiver <receiver@example.com>\r\n\
         Subject: {subject}\r\nMessage-ID: <size-{subject}-{run}@example.com>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
    );
    while text.len() < body {
        text.push_str("Padding to the width of a mail line, so the body is mostly text.\r\n");
    }
    RawMime::new(text)
}

/// A `Blob/upload` request carrying about `bytes` of message, and what the server answers it.
fn post_blob(harness: &Harness, account_id: &str, bytes: usize) -> (u16, Value) {
    let data = engine_rfc5322::base64_encode(&vec![b'x'; bytes]);
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:blob"],
        "methodCalls": [["Blob/upload", {
            "accountId": account_id,
            "create": { "b0": { "data": [{ "data:asBase64": data }], "type": "message/rfc822" } }
        }, "0"]]
    });
    let answer = harness
        .jmap_post(&serde_json::to_vec(&body).unwrap())
        .expect("post");
    let parsed = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
    (answer.status, parsed)
}

#[tokio::test]
async fn live_a_request_over_a_limit_lowered_after_the_session_is_split_not_failed() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_request_size: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let (user, password) = harness.scratch[1].auth();
    let provider = JmapProvider::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(user, password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect");
    // The control: at the shipped size, the request the lowered server refuses is taken.
    let session = harness.jmap_session().unwrap();
    let account_id = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .unwrap();
    let (control, _) = post_blob(&harness, account_id, 90_000);
    eprintln!("90,000 bytes (120,000 on the wire) at maxRequestSize {SHIPPED}: {control}");
    assert_eq!(control, 200);
    harness
        .update_settings("Jmap", &json!({ "maxRequestSize": LOWERED }))
        .expect("lower maxRequestSize");
    let run = AssertUnwindSafe(lowered(&harness, &provider))
        .catch_unwind()
        .await;
    harness
        .update_settings("Jmap", &json!({ "maxRequestSize": SHIPPED }))
        .expect("restore maxRequestSize");
    if let Err(failed) = run {
        resume_unwind(failed);
    }
}

async fn lowered(harness: &Harness, provider: &JmapProvider) {
    // The evidence: a new session now states the lowered size (the provider's, read before,
    // still says 10,000,000), a request a little over it is refused whole as `maxSizeRequest`,
    // and one a little under is taken.
    let session = harness.jmap_session().unwrap();
    let core = &session["capabilities"]["urn:ietf:params:jmap:core"];
    eprintln!("a new session's maxSizeRequest {}", core["maxSizeRequest"]);
    assert_eq!(core["maxSizeRequest"], LOWERED);
    let account_id = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .unwrap();
    let (under, _) = post_blob(harness, account_id, 60_000);
    let (over, problem) = post_blob(harness, account_id, 90_000);
    eprintln!(
        "60,000 bytes (80,000 on the wire): {under}; 90,000 bytes (120,000 on the wire): {over} {problem}"
    );
    assert_eq!(under, 200);
    assert_eq!(over, 400);
    assert_eq!(problem["limit"], "maxSizeRequest");

    let run = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder: MailboxId = provider
        .edit_mailbox(
            &account(),
            &MailboxEdit::create(format!("Size {run}"), None),
        )
        .await
        .expect("create a scratch folder")
        .mailbox
        .expect("its id");
    let checked = AssertUnwindSafe(async {
        let importer = provider.mail_importer().expect("an importer");
        let batch: Vec<_> = (0..3)
            .map(|n| {
                MessageImport::new(
                    mail(&format!("m{n}"), run, 40_000),
                    Memberships::new([folder.clone()]).unwrap(),
                )
            })
            .collect();
        let answers = importer.import_messages(&account(), &batch).await;
        for (n, answer) in answers.iter().enumerate() {
            let stored = answer.as_ref().unwrap_or_else(|err| {
                assert_ne!(err.class(), FailureClass::Permanent, "message {n}: {err}");
                panic!("message {n}: {err}")
            });
            assert!(!stored.already_there, "message {n}");
        }
        // A message over the lowered size on its own goes by the upload URL.
        let alone = MessageImport::new(
            mail("alone", run, 80_000),
            Memberships::new([folder.clone()]).unwrap(),
        );
        let landed = importer.import_messages(&account(), &[alone]).await;
        let landed = landed[0]
            .as_ref()
            .unwrap_or_else(|err| panic!("by URL: {err}"));
        assert!(!landed.already_there);
        // Each landed once: the folder holds exactly four messages.
        let query = json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [["Email/query", {
                "accountId": account_id_of(harness),
                "filter": { "inMailbox": folder.as_str() }
            }, "0"]]
        });
        let answer = harness
            .jmap_post_as(
                harness.scratch[1].auth(),
                &serde_json::to_vec(&query).unwrap(),
            )
            .expect("query");
        let read: Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(
            read["methodResponses"][0][1]["ids"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    })
    .catch_unwind()
    .await;
    provider
        .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
        .await
        .expect("delete the scratch folder");
    if let Err(failed) = checked {
        resume_unwind(failed);
    }
}

/// The mail account id of the second scratch account.
fn account_id_of(harness: &Harness) -> String {
    harness
        .jmap_session_as(harness.scratch[1].auth())
        .unwrap()["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .unwrap()
        .to_owned()
}
