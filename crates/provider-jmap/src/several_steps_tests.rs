//! A write of several objects or requests of which one was made: the parts of one answer that say
//! different things, and the requests that follow a first one.

use super::*;

fn named(name: &str) -> Verb {
    let found = verbs().into_iter().find(|verb| verb.name == name);
    found.expect("a verb of that name")
}

fn refused(kind: &str) -> Value {
    json!({ "type": kind })
}

/// A folder beneath went and the folder itself did not, or the answer does not say: starting again
/// would take what another client has made or filed there since.
#[tokio::test]
async fn a_folder_delete_that_stopped_halfway_is_never_made_again() {
    let delete = named("folder delete");
    let mut wrong = Vec::new();
    for answer in [
        json!({ "destroyed": ["f3"], "notDestroyed": { "f1": refused("forbidden") } }),
        json!({ "destroyed": ["f3"], "notDestroyed": { "f1": refused("rateLimit") } }),
        json!({ "destroyed": ["f3"], "notDestroyed": {} }),
        json!({ "destroyed": null, "notDestroyed": { "f3": refused("rateLimit") } }),
    ] {
        let got = became(&delete, answers("Mailbox/set", &answer)).await;
        if got != unknown(delete.kind) {
            wrong.push(format!("{answer}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let both = json!({ "f3": refused("forbidden"), "f1": refused("forbidden") });
    let nothing = answers("Mailbox/set", &json!({ "notDestroyed": both }));
    assert_eq!(became(&delete, nothing).await.outcome, "refused");
}

/// The label came off one message and not off the next.
#[tokio::test]
async fn a_label_delete_that_stopped_halfway_is_never_made_again() {
    let delete = named("label delete");
    let made = || answers("Email/set", &json!({ "updated": { "e1": null } }));
    let not = |kind: &str| json!({ "notUpdated": { "e2": refused(kind) } });
    let failed = |kind: &str| {
        let error = json!([["error", refused(kind), "0"]]);
        json("200 OK", &json!({ "methodResponses": error }))
    };
    let mut wrong = Vec::new();
    for second in [
        String::new(),
        json("500 Internal Server Error", &""),
        json("429 Too Many Requests\r\nRetry-After: 3600", &""),
        failed("serverFail"),
        failed("forbidden"),
        answers("Email/set", &not("rateLimit")),
        answers("Email/set", &not("invalidPatch")),
        answers("Email/set", &json!({ "updated": {} })),
    ] {
        let got = became_in(&["e1", "e2"], &delete, vec![made(), second.clone()]).await;
        if got != unknown_after(delete.kind, 2) {
            wrong.push(format!("{second:.90}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The first message refused the change, and what became of the second is unknown: the second is
/// what decides, whatever was refused before it. A batch refused as a whole does not stop the next.
#[tokio::test]
async fn what_may_have_been_made_is_not_hidden_by_an_earlier_refusal() {
    let delete = named("label delete");
    let refusals = [
        answers(
            "Email/set",
            &json!({ "notUpdated": { "e1": refused("rateLimit") } }),
        ),
        json(
            "200 OK",
            &json!({ "methodResponses": [["error", refused("serverFail"), "0"]] }),
        ),
    ];
    for refusal in refusals {
        for second in [
            String::new(),
            answers("Email/set", &json!({ "updated": {} })),
        ] {
            let got = became_in(&["e1", "e2"], &delete, vec![refusal.clone(), second]).await;
            assert_eq!(got, unknown_after(delete.kind, 2));
        }
    }
}

/// A server judges the create and the destroy of one request apart, so a refused save must not
/// have asked for the stored draft to go.
#[tokio::test]
async fn a_save_that_was_not_made_leaves_the_stored_draft() {
    let save = named("draft save");
    let kinds = ["overQuota", "tooLarge", "invalidProperties"];
    for kind in kinds {
        let answer = json!({ "notCreated": { "draft": refused(kind) }, "destroyed": ["e1"] });
        let asked = asked_by(&save, vec![answers("Email/set", &answer)]).await;
        assert_eq!(asked.len(), 1, "{kind}: {asked:?}");
        assert!(!asked[0].contains("destroy"), "{kind}: {asked:?}");
    }
    let lost = asked_by(&save, vec![String::new()]).await;
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(!lost[0].contains("destroy"), "{lost:?}");
}

/// The words are stored, so a superseded copy that stayed does not fail the save.
#[tokio::test]
async fn a_draft_whose_older_copy_stayed_is_saved() {
    let save = named("draft save");
    let stored = || {
        answers(
            "Email/set",
            &json!({ "created": { "draft": { "id": "e2" } } }),
        )
    };
    let kept = json!({ "notDestroyed": { "e1": refused("forbidden") } });
    for second in [
        String::new(),
        json("500 Internal Server Error", &""),
        answers("Email/set", &kept),
    ] {
        let got = became_in(&["e1"], &save, vec![stored(), second]).await;
        assert_eq!((got.outcome, got.writes), ("made", 2));
    }
}

/// The writes one attempt of `verb` sends to a server that gives `answers` in turn.
async fn asked_by(verb: &Verb, answers_in_turn: Vec<String>) -> Vec<String> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let (base, _requests) = answering(move |request| {
        let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        if body.contains("/set\"") {
            let mut log = log.lock().unwrap();
            log.push(body.to_owned());
            return answers_in_turn[log.len() - 1].clone();
        }
        if body.contains("Mailbox/get") {
            let drafts = json!([{ "id": "d", "name": "Drafts", "role": "drafts" }]);
            return answers("Mailbox/get", &json!({ "state": "s1", "list": drafts }));
        }
        json("200 OK", &SESSION)
    });
    let config = JmapConfig::new(base, Credentials::basic("alice", "pw"), user_agent())
        .with_session_path("/jmap/session");
    let client = JmapClient::connect(config).await.expect("session");
    let provider = JmapProvider::with_executor(Box::new(client));
    let put: DraftPut = serde_json::from_value(verb.payload.clone()).unwrap();
    let account = AccountId::try_from("acct").unwrap();
    engine_provider::Provider::put_draft(
        &provider,
        &account,
        &put.draft,
        put.replacing.as_ref(),
        &put.metadata,
    )
    .await
    .unwrap_err();
    seen.lock().unwrap().clone()
}
