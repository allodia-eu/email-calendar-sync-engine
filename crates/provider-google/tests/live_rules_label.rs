//! Gated live write of one filter that applies a label. Gate and cleanup as `live_rules_writes.rs`:
//! `GMAIL_RULES_WRITES=1` beside a `GOOGLE_ACCESS_TOKEN` holding `gmail.settings.basic` and
//! `gmail.labels`. It makes a label and a filter holding a marker, reads the filter back as
//! `AddLabels` of that label, then deletes both. Nothing of the account is printed.

mod gmail_settings_support;

use std::time::{SystemTime, UNIX_EPOCH};

use engine_core::{
    ids::MailboxId,
    mail::LabelId,
    rules::{Action, Condition, HeaderField, MailRule, Match, RuleBody, TextOp, TextTest},
};
use engine_provider::Provider;
use gmail_settings_support::{account, failed, gated, provider, send};
use reqwest::Method;
use serde_json::{Value, json};

const GATE: &str = "GMAIL_RULES_WRITES";

#[tokio::test]
async fn live_a_filter_applying_a_label_reads_back_as_that_label() {
    let Some(token) = gated(GATE) else {
        eprintln!("skipping: {GATE}=1 and GOOGLE_ACCESS_TOKEN not both set");
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = format!("engine-live-label-{nanos}-end");
    let (status, label) = send(
        &token,
        Method::POST,
        "/labels",
        Some(&json!({"name": marker, "labelListVisibility": "labelHide"})),
    )
    .await;
    assert_eq!(status, 200, "the label is made");
    let label_id = label["id"].as_str().unwrap().to_owned();
    let outcome = tokio::spawn(round_trip(token.clone(), marker.clone(), label_id.clone())).await;
    clean_up(&token, &marker, &label_id).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic.into_panic());
    }
}

async fn round_trip(token: String, marker: String, label_id: String) {
    let gmail = provider(&token);
    let mail_rules = gmail.mail_rules().unwrap();
    let base = mail_rules
        .read_rules(&account())
        .await
        .unwrap_or_else(|err| failed("read", &err));
    let label = LabelId::Mailbox(MailboxId::try_from(label_id.as_str()).unwrap());
    let rule = MailRule::typed(
        Match::all(vec![Condition::Header {
            field: HeaderField::Subject,
            test: TextTest::new(TextOp::Words, vec![marker.clone()]).unwrap(),
        }]),
        vec![Action::AddLabels([label].into())],
    );
    let mut written = base.rules.clone();
    written.push(rule.clone());
    let receipt = mail_rules
        .replace_rules(&account(), &base, &written)
        .await
        .unwrap_or_else(|err| failed("create", &err));
    assert_eq!(receipt.failures, Vec::new(), "create");
    let read = mail_rules
        .read_rules(&account())
        .await
        .unwrap_or_else(|err| failed("read back", &err));
    let raw: Vec<Value> = serde_json::from_str(read.raw.as_ref().unwrap().as_str()).unwrap();
    let mut found = raw
        .iter()
        .zip(&read.rules)
        .filter(|(filter, _)| filter["criteria"].to_string().contains(&marker))
        .map(|(_, rule)| rule.clone());
    let mut back = found.next().expect("the filter is listed");
    assert!(found.next().is_none(), "one filter");
    back.origin = None;
    assert_eq!(back, rule, "read back as the label applied");
    assert!(matches!(back.body, RuleBody::Typed(_)));
}

async fn clean_up(token: &str, marker: &str, label_id: &str) {
    let (_, page) = send(token, Method::GET, "/settings/filters", None).await;
    for filter in page["filter"].as_array().cloned().unwrap_or_default() {
        if filter["criteria"].to_string().contains(marker) {
            let id = filter["id"].as_str().unwrap();
            send(
                token,
                Method::DELETE,
                &format!("/settings/filters/{id}"),
                None,
            )
            .await;
        }
    }
    send(token, Method::DELETE, &format!("/labels/{label_id}"), None).await;
}
