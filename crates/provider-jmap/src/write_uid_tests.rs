//! A create refused `invalidProperties` naming only `uid`: a conflict once a lookup finds a copy,
//! and what a failed lookup says.

use super::*;

/// A create refused `invalidProperties` naming only `uid`, as Stalwart refuses a held one.
fn uid_refused(verb: &str) -> serde_json::Value {
    answer(
        verb,
        &json!({ "notCreated": { "new": {
            "type": "invalidProperties", "properties": ["uid"]
        } } }),
    )
}

/// What the lookup of the uid answers: the ids of what holds it.
fn query_answer(verb: &str, ids: &[&str]) -> serde_json::Value {
    answer(verb, &json!({ "ids": ids, "total": ids.len() }))
}

/// The calls a fake received, as (method, arguments).
fn sent(exec: &FakeExecutor) -> Vec<(String, serde_json::Value)> {
    exec.requests
        .lock()
        .unwrap()
        .iter()
        .flat_map(|r| r["methodCalls"].as_array().unwrap().clone())
        .map(|c| (c[0].as_str().unwrap().to_owned(), c[1].clone()))
        .collect()
}

#[tokio::test]
async fn a_create_refused_for_a_uid_the_account_holds_is_a_conflict_once_a_copy_is_found() {
    let (p, exec) = recording(vec![
        uid_refused("ContactCard/set"),
        query_answer("ContactCard/query", &["held"]),
    ]);
    let err = p
        .create_contact(&account(), &card_draft())
        .await
        .expect_err("refused");
    assert_eq!(err.class(), FailureClass::Conflict, "{err}");
    assert!(!err.requires_confirmation(), "{err}");
    let calls = sent(&exec);
    let uid = calls[0].1["create"]["new"]["uid"].clone();
    assert_eq!(calls[1].0, "ContactCard/query");
    assert_eq!(calls[1].1["filter"], json!({ "uid": uid }));
    assert_eq!(calls[1].1["accountId"], calls[0].1["accountId"]);

    let (p, exec) = recording(vec![
        uid_refused("CalendarEvent/set"),
        query_answer("CalendarEvent/query", &["held"]),
    ]);
    let err = p
        .create_event(&account(), &draft())
        .await
        .expect_err("refused");
    assert_eq!(err.class(), FailureClass::Conflict, "{err}");
    let calls = sent(&exec);
    assert_eq!(calls[1].0, "CalendarEvent/query");
    assert_eq!(
        calls[1].1["filter"],
        json!({ "uid": "evt-1@test.local", "inCalendar": "b" })
    );
}

#[tokio::test]
async fn a_uid_refusal_with_no_copy_to_find_is_not_a_conflict() {
    // A malformed or over-long uid is refused the same way, and there is nothing to read back.
    let (p, _) = recording(vec![
        uid_refused("ContactCard/set"),
        query_answer("ContactCard/query", &[]),
    ]);
    let err = p
        .create_contact(&account(), &card_draft())
        .await
        .expect_err("refused");
    assert_eq!(err.class(), FailureClass::Permanent, "{err}");
    let (p, _) = recording(vec![
        uid_refused("CalendarEvent/set"),
        query_answer("CalendarEvent/query", &[]),
    ]);
    let err = p
        .create_event(&account(), &draft())
        .await
        .expect_err("refused");
    assert_eq!(err.class(), FailureClass::Permanent, "{err}");
}

/// Answers the create with a refusal naming `uid`, then fails the lookup with `lookup()`.
struct LookupFails {
    inner: FakeExecutor,
    lookup: fn() -> JmapError,
}

#[async_trait]
impl Executor for LookupFails {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        if request.to_json()["methodCalls"][0][0] == "ContactCard/set" {
            self.inner.execute(request).await
        } else {
            Err((self.lookup)())
        }
    }

    async fn download(&self, _url: &str) -> Result<Vec<u8>, JmapError> {
        unreachable!("a create downloads nothing")
    }

    async fn upload(
        &self,
        _url: &str,
        _type: &str,
        _bytes: &[u8],
    ) -> Result<engine_core::ids::BlobId, JmapError> {
        unreachable!("a create uploads nothing")
    }

    fn session(&self) -> &Session {
        self.inner.session()
    }
}

async fn create_with_failing_lookup(lookup: fn() -> JmapError) -> ProviderError {
    let provider = JmapProvider::with_executor(Box::new(LookupFails {
        inner: FakeExecutor::new(vec![uid_refused("ContactCard/set")]),
        lookup,
    }));
    provider
        .create_contact(&account(), &card_draft())
        .await
        .expect_err("refused")
}

#[tokio::test]
async fn a_lookup_that_fails_keeps_its_own_class() {
    let throttled = create_with_failing_lookup(|| JmapError::status(429, "")).await;
    assert_eq!(throttled.class(), FailureClass::RateLimited, "{throttled}");

    let refused_credential = create_with_failing_lookup(|| JmapError::status(401, "")).await;
    assert_eq!(
        refused_credential.class(),
        FailureClass::Authentication,
        "{refused_credential}"
    );

    let cut = create_with_failing_lookup(|| JmapError::status(502, "")).await;
    assert!(cut.requires_confirmation(), "{cut}");
}

#[tokio::test]
async fn a_lookup_the_server_refuses_for_its_filter_leaves_the_refusal_permanent() {
    for error_type in ["unsupportedFilter", "invalidArguments"] {
        let failed = json!({ "methodResponses": [["error", { "type": error_type }, "0"]] });
        let (p, _) = recording(vec![uid_refused("ContactCard/set"), failed]);
        let err = p
            .create_contact(&account(), &card_draft())
            .await
            .expect_err("refused");
        assert_eq!(err.class(), FailureClass::Permanent, "{error_type}: {err}");
    }
}

#[tokio::test]
async fn a_create_refused_for_more_than_its_uid_stays_permanent() {
    for properties in [json!(["uid", "name"]), json!([]), json!(["name"])] {
        let refused = answer(
            "ContactCard/set",
            &json!({ "notCreated": { "new": {
                "type": "invalidProperties", "properties": properties
            } } }),
        );
        let err = provider(vec![refused])
            .create_contact(&account(), &card_draft())
            .await
            .expect_err("refused");
        assert_eq!(err.class(), FailureClass::Permanent, "{properties}: {err}");
    }
}
