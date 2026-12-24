//! Offline tests for the JMAP send request: the draft create, the submission, and the
//! receipt parse.

use engine_core::{error::FailureClass, mail::Importance};

use super::*;

fn send_response() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/submit_send_response.json")).unwrap()
}

/// The proof a submission recorded its hand-over, as the request that sent it leaves one.
async fn proof() -> engine_provider::HandedOver {
    engine_provider::HandOver::new(&engine_provider::Unrecorded)
        .commit()
        .await
        .unwrap()
}

/// The receipt read from the two answers, as calls `0` and `1` of the request.
fn receipt(
    email: &Value,
    submission: &Value,
    proof: &engine_provider::HandedOver,
) -> Result<SubmissionReceipt, JmapError> {
    read(
        &json!({ "methodResponses": [
            ["Email/set", email, "0"],
            ["EmailSubmission/set", submission, "1"]
        ] }),
        proof,
    )
}

fn read(doc: &Value, proof: &engine_provider::HandedOver) -> Result<SubmissionReceipt, JmapError> {
    let (email_set, submission_set) = (CallId::from_wire("0"), CallId::from_wire("1"));
    let response = Response::parse(doc).unwrap();
    answer(&response, &email_set, &submission_set, &message_id(), proof)
}

fn message_id() -> MessageIdHeader {
    MessageIdHeader::new("step4-send-probe-0002@test.local").unwrap()
}

#[tokio::test]
async fn parses_the_sent_email_key_and_echoes_message_id() {
    let proof = proof().await;
    let receipt = read(&send_response(), &proof).unwrap();
    // The created email id (kept across the Drafts→Sent move) is the resolved key.
    assert_eq!(receipt.email_key.as_str(), "bmaaaaal");
    assert_eq!(receipt.message_id, message_id());
}

#[tokio::test]
async fn email_set_error_classifies_and_aborts() {
    let proof = proof().await;
    let email = json!({
        "notCreated": { "draft": { "type": "invalidProperties", "properties": ["from"] } }
    });
    let submission = json!({ "notCreated": { "sub": { "type": "invalidProperties" } } });
    let err = receipt(&email, &submission, &proof).unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Permanent);
}

#[tokio::test]
async fn submission_error_classifies_after_email_created() {
    let proof = proof().await;
    // The observed Stalwart failure when identityId is missing.
    let email = json!({ "created": { "draft": { "id": "e1" } } });
    let submission = json!({
        "notCreated": { "sub": { "type": "invalidProperties", "properties": ["identityId"] } }
    });
    let err = receipt(&email, &submission, &proof).unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Permanent);
}

#[tokio::test]
async fn rate_limited_submission_is_retryable() {
    let proof = proof().await;
    let email = json!({ "created": { "draft": { "id": "e1" } } });
    let submission = json!({ "notCreated": { "sub": { "type": "rateLimit" } } });
    let err = receipt(&email, &submission, &proof).unwrap_err();
    assert!(err.failure_class().is_retryable());
}

/// There is no target that could have moved on: what is not found is something the request names,
/// an identity or a blob, and the same request fails again.
#[tokio::test]
async fn something_a_send_names_and_the_server_lacks_is_permanent() {
    let proof = proof().await;
    let made = json!({ "created": { "draft": { "id": "e1" } } });
    let lacking = |creation: &str| json!({ "notCreated": { creation: { "type": "notFound" } } });
    for (email, submission) in [(made, lacking("sub")), (lacking("draft"), lacking("sub"))] {
        let err = receipt(&email, &submission, &proof).unwrap_err();
        assert_eq!(err.failure_class(), FailureClass::Permanent, "{err}");
        assert!(err.into_submission_error().refused_the_message());
    }
}

/// A `SetError` answers for the message; a method error of the same type answers for the call. All
/// else the two say can be the same, so the difference is a fact of its own.
#[tokio::test]
async fn only_a_refused_object_is_the_servers_answer_about_the_message() {
    let created = json!(["Email/set", { "created": { "draft": { "id": "e1" } } }, "0"]);
    let of = |calls: Value, proof: &engine_provider::HandedOver| {
        read(&json!({ "methodResponses": calls }), proof)
            .unwrap_err()
            .into_submission_error()
    };
    let proof = proof().await;
    for kind in ["forbidden", "serverFail"] {
        let set = |method: &str, creation: &str, call: &str| json!([method, { "notCreated": { creation: { "type": kind } } }, call]);
        let submission = set("EmailSubmission/set", "sub", "1");
        let draft = set("Email/set", "draft", "0");
        let method = |call: &str| json!(["error", { "type": kind }, call]);
        let refused = of(json!([created, submission]), &proof);
        let undrafted = of(json!([draft, submission]), &proof);
        let failed = of(json!([created, method("1")]), &proof);
        let unread = of(json!([method("0"), method("1")]), &proof);
        assert!(refused.refused_the_message(), "{kind}: {refused:?}");
        assert!(undrafted.refused_the_message(), "{kind}: {undrafted:?}");
        assert!(!failed.refused_the_message(), "{kind}: {failed:?}");
        assert!(!unread.refused_the_message(), "{kind}: {unread:?}");
        assert_eq!(refused.class(), failed.class(), "{kind}");
        assert_eq!(refused.cause(), failed.cause(), "{kind}");
        let reworded = refused.reworded("in our words");
        assert!(reworded.refused_the_message(), "{kind}");
    }
}

/// No answer at all, and one that says some of it was done, are not about the message.
#[tokio::test]
async fn an_open_answer_never_reads_as_a_refused_message() {
    let proof = proof().await;
    let email = json!({ "created": { "draft": { "id": "e1" } } });
    let unnamed = receipt(&email, &json!({ "created": {} }), &proof).unwrap_err();
    let partial = json!({ "methodResponses": [
        ["Email/set", email, "0"],
        ["error", { "type": "serverPartialFail" }, "1"]
    ]});
    for error in [
        unnamed,
        read(&partial, &proof).unwrap_err(),
        JmapError::status(500, ""),
        JmapError::status(502, ""),
    ] {
        let error = error.into_submission_error();
        assert!(error.requires_confirmation(), "{error:?}");
        assert!(!error.refused_the_message(), "{error:?}");
    }
    let refused = JmapError::status(403, "").into_submission_error();
    assert!(!refused.refused_the_message() && !refused.requires_confirmation());
}

#[test]
fn build_draft_targets_drafts_and_carries_message_id() {
    let context = SubmitContext {
        drafts: "d".to_owned(),
        sent: "e".to_owned(),
        identity: "b".to_owned(),
    };
    let draft = Draft::new(
        message_id(),
        EmailAddress::named("Alice", "alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Body",
    );
    let create = build_draft(&context.drafts, &draft, &[]);
    assert_eq!(create["mailboxIds"]["d"], json!(true));
    assert_eq!(create["keywords"]["$draft"], json!(true));
    assert_eq!(create["messageId"][0], "step4-send-probe-0002@test.local");
    assert_eq!(create["from"][0]["email"], "alice@test.local");

    let (submission, on_success) = build_submission(&context, &draft);
    assert_eq!(submission["emailId"], "#draft");
    assert_eq!(submission["identityId"], "b");
    // onSuccessUpdateEmail moves Drafts→Sent and clears $draft.
    assert_eq!(on_success["#sub"]["mailboxIds/d"], Value::Null);
    assert_eq!(on_success["#sub"]["mailboxIds/e"], json!(true));
    assert_eq!(on_success["#sub"]["keywords/$draft"], Value::Null);
}

fn mid(value: &str) -> MessageIdHeader {
    MessageIdHeader::new(value).unwrap()
}

fn addressed_draft() -> Draft {
    Draft::new(
        message_id(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Re: Subject",
        "Body",
    )
    .with_cc(vec![
        EmailAddress::named("Carol", "carol@test.local"),
        EmailAddress::new("BOB@test.local"),
    ])
    .with_bcc(vec![
        EmailAddress::new("dave@test.local"),
        EmailAddress::new("carol@TEST.local"),
    ])
    .in_reply_to(
        mid("parent@test.local"),
        vec![mid("root@test.local"), mid("parent@test.local")],
    )
}

/// The created Email is the sender's copy: it carries every recipient header, Bcc
/// included, as the filed copy on every other transport does. RFC 8621 §7.5 has the
/// server remove the Bcc header during delivery, so no recipient sees it.
#[test]
fn build_draft_carries_cc_bcc_and_the_threading_headers() {
    let create = build_draft("d", &addressed_draft(), &[]);
    assert_eq!(
        create["cc"],
        json!([
            { "name": "Carol", "email": "carol@test.local" },
            { "email": "BOB@test.local" },
        ])
    );
    assert_eq!(
        create["bcc"],
        json!([{ "email": "dave@test.local" }, { "email": "carol@TEST.local" }])
    );
    // `header:In-Reply-To:asMessageIds` form: msg-ids without angle brackets.
    assert_eq!(create["inReplyTo"], json!(["parent@test.local"]));
    assert_eq!(
        create["references"],
        json!(["root@test.local", "parent@test.local"])
    );
}

/// Absent headers are left out rather than written as empty lists, so an original
/// message is created exactly as before.
#[test]
fn build_draft_omits_the_headers_a_draft_does_not_have() {
    let draft = Draft::new(
        message_id(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Body",
    );
    let create = build_draft("d", &draft, &[]);
    for absent in [
        "cc",
        "bcc",
        "inReplyTo",
        "references",
        IMPORTANCE_HEADER,
        X_PRIORITY_HEADER,
    ] {
        assert!(create.get(absent).is_none(), "{absent}: {create}");
    }
}

/// JMAP has no importance property, so the created Email names the headers themselves.
#[test]
fn build_draft_writes_an_importance_other_than_normal_as_headers() {
    let draft = addressed_draft().with_importance(Importance::High);
    let create = build_draft("d", &draft, &[]);
    assert_eq!(create[IMPORTANCE_HEADER], json!("high"));
    assert_eq!(create[X_PRIORITY_HEADER], json!("1 (Highest)"));
}

/// Every recipient is in the envelope, To + Cc + Bcc, deduplicated case-insensitively
/// and in that order, as the SMTP path builds `RCPT TO`.
#[test]
fn the_envelope_reaches_every_recipient_once() {
    let context = SubmitContext {
        drafts: "d".to_owned(),
        sent: "e".to_owned(),
        identity: "b".to_owned(),
    };
    let (submission, _) = build_submission(&context, &addressed_draft());
    assert_eq!(
        submission["envelope"]["rcptTo"],
        json!([
            { "email": "bob@test.local" },
            { "email": "carol@test.local" },
            { "email": "dave@test.local" },
        ])
    );
}

#[test]
fn build_draft_carries_html_as_alternative_body() {
    let context = SubmitContext {
        drafts: "d".to_owned(),
        sent: "e".to_owned(),
        identity: "b".to_owned(),
    };
    let draft = Draft::new(
        message_id(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Subject",
        "Plain",
    )
    .with_html_body("<p>Plain</p>");

    let create = build_draft(&context.drafts, &draft, &[]);

    assert_eq!(create["bodyStructure"]["type"], "multipart/alternative");
    assert_eq!(create["bodyStructure"]["subParts"][0]["partId"], "text");
    assert_eq!(create["bodyStructure"]["subParts"][1]["partId"], "html");
    assert_eq!(create["bodyValues"]["text"]["value"], "Plain");
    assert_eq!(create["bodyValues"]["html"]["value"], "<p>Plain</p>");
}

fn keyword(value: &str) -> Keyword {
    Keyword::new(value).unwrap()
}

fn tagged_draft() -> Draft {
    addressed_draft()
        .with_sent_copy_keyword(keyword("project-x"))
        .with_sent_copy_keyword(keyword("a/b~c"))
}

#[test]
fn a_draft_without_sent_copy_keywords_asks_nothing() {
    assert!(keyword_update("c", "e1", &addressed_draft()).is_none());
}

#[test]
fn sent_copy_keywords_are_an_update_of_the_filed_copy() {
    let update = keyword_update("c", "e1", &tagged_draft()).unwrap();
    assert_eq!(update["accountId"], "c");
    assert_eq!(
        update["update"]["e1"],
        json!({ "keywords/project-x": true, "keywords/a~1b~0c": true })
    );
}

#[test]
fn the_created_email_carries_no_sent_copy_keyword() {
    // `build_draft` also saves drafts, which must not carry the sent copy's keywords; the
    // send sets them in a call of its own once the copy is filed.
    let create = build_draft("d", &tagged_draft(), &[]);
    assert_eq!(create["keywords"], json!({ "$draft": true, "$seen": true }));
}

#[test]
fn an_applied_keyword_update_keeps_every_keyword() {
    let result = json!({ "updated": { "bmaaaaal": null } });
    assert_eq!(
        kept_keywords(Ok(&result), &tagged_draft()),
        BTreeSet::from([keyword("project-x"), keyword("a/b~c")])
    );
}

#[test]
fn a_refused_keyword_update_keeps_none() {
    let refused = json!({ "notUpdated": { "e1": { "type": "forbidden" } } });
    assert!(kept_keywords(Ok(&refused), &tagged_draft()).is_empty());
    let silent = json!({});
    assert!(kept_keywords(Ok(&silent), &tagged_draft()).is_empty());
    let failed = JmapError::protocol("method error");
    assert!(kept_keywords(Err(failed), &tagged_draft()).is_empty());
}
