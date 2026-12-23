//! A guarded import: the bytes first, then `Email/import` with `ifInState`, each request guarded
//! by the state the one before it left, and nothing stored late or twice.

use engine_core::error::FailureClass;
use engine_provider::{FeedScope, Provider, RAW_STATE_FEED};
use serde_json::Value;

use super::{
    scripted::{self, account, key, message, session, target},
    wire::{blob_creation, email_creation},
    *,
};
use crate::{request::Request, response::Response};

fn state(state: &str) -> SyncState {
    SyncState::new(state)
}

/// The checkpoint a host holds of `provider`'s account at `at`.
fn from(provider: &JmapProvider, at: &str) -> Checkpoint {
    let scope = FeedScope::new(provider.email_scope(&account()), RAW_STATE_FEED);
    Checkpoint::new(scope, state(at))
}

fn next(done: &GuardedImport) -> Option<&str> {
    done.next.as_ref().map(|next| next.state().as_str())
}

fn uploaded(indexes: &[usize]) -> Value {
    let created: serde_json::Map<String, Value> = indexes
        .iter()
        .map(|n| (blob_creation(*n), json!({ "id": format!("B{n}") })))
        .collect();
    json!({ "methodResponses": [["Blob/upload", { "created": created }, "0"]] })
}

fn imported(indexes: &[usize], new_state: &str) -> Value {
    let mut answer = scripted::stored(indexes, &[]);
    answer["methodResponses"][0][1]["newState"] = json!(new_state);
    answer
}

fn method_error(error_type: &str) -> Value {
    json!({ "methodResponses": [["error", { "type": error_type }, "0"]] })
}

/// A session that takes one message in a request.
fn one_at_a_time() -> Session {
    session(|doc| {
        doc["capabilities"]["urn:ietf:params:jmap:core"]["maxObjectsInSet"] = json!(1);
    })
}

/// The method and the guard of each request sent, each of which holds one call.
fn sent(scripted: &scripted::Scripted) -> Vec<(String, Value)> {
    let sent = scripted.sent.lock().unwrap();
    sent.iter()
        .map(|request| {
            let calls = request["methodCalls"].as_array().unwrap();
            assert_eq!(calls.len(), 1, "{request}");
            let method = calls[0][0].as_str().unwrap().to_owned();
            (method, calls[0][1]["ifInState"].clone())
        })
        .collect()
}

fn failed(answer: &ProviderResult<ImportedMessage>) -> &ProviderError {
    answer.as_ref().expect_err("not stored")
}

const UPLOAD: &str = "Blob/upload";
const IMPORT: &str = "Email/import";

fn call(method: &str, guard: &str) -> (String, Value) {
    let guard = if guard.is_empty() {
        Value::Null
    } else {
        json!(guard)
    };
    (method.to_owned(), guard)
}

#[tokio::test]
async fn the_guarded_call_carries_no_bytes_and_each_leaves_the_guard_of_the_next() {
    let replies = vec![
        Ok(uploaded(&[0])),
        Ok(imported(&[0], "s2")),
        Ok(uploaded(&[1])),
        Ok(imported(&[1], "s3")),
    ];
    let (provider, scripted) = target(one_at_a_time(), replies, vec![]);
    let batch = [message(100, 1), message(100, 1)];
    // The state may carry a widening's place, which the server does not know.
    let guard = from(&provider, "band:e9\ns1");
    let done = provider.import_guarded(&account(), &batch, &guard).await;

    assert_eq!((key(&done.answers[0]), key(&done.answers[1])), ("M0", "M1"));
    assert_eq!(next(&done), Some("s3"));
    assert_eq!(
        sent(&scripted),
        [
            call(UPLOAD, ""),
            call(IMPORT, "s1"),
            call(UPLOAD, ""),
            call(IMPORT, "s2")
        ]
    );
    let import = scripted.sent.lock().unwrap()[1]["methodCalls"][0][1].clone();
    assert_eq!(import["emails"][email_creation(0)]["blobId"], "B0");
}

#[tokio::test]
async fn an_import_of_an_account_that_moved_on_stores_nothing_and_ends_the_batch() {
    let replies = vec![
        Ok(uploaded(&[0])),
        Ok(imported(&[0], "s2")),
        Ok(uploaded(&[1])),
        Ok(method_error("stateMismatch")),
    ];
    let (provider, scripted) = target(one_at_a_time(), replies, vec![]);
    let batch = [message(100, 1), message(100, 1), message(100, 1)];
    let done = provider
        .import_guarded(&account(), &batch, &from(&provider, "s1"))
        .await;
    assert_eq!(key(&done.answers[0]), "M0");
    for answer in &done.answers[1..] {
        let failed = failed(answer);
        assert_eq!(failed.class(), FailureClass::Conflict, "{failed}");
        assert!(!failed.requires_confirmation(), "{failed}");
    }
    assert_eq!(done.next, None);
    assert_eq!(scripted.sent.lock().unwrap().len(), 4);
}

/// After an answer that leaves the import's outcome or the state open, nothing guards the next
/// request, so none is sent.
#[tokio::test]
async fn a_lost_answer_leaves_nothing_to_guard_with() {
    let unnamed = json!({ "methodResponses": [["Email/import", { "newState": "s2" }, "0"]] });
    for (name, reply, stored) in [
        ("500", Err(JmapError::status(500, "")), false),
        ("partial", Ok(method_error("serverPartialFail")), false),
        ("left out", Ok(json!({ "methodResponses": [] })), false),
        ("message left out", Ok(unnamed), false),
        ("no state", Ok(scripted::stored(&[0], &[])), true),
    ] {
        let replies = vec![Ok(uploaded(&[0])), reply];
        let (provider, scripted) = target(one_at_a_time(), replies, vec![]);
        let batch = [message(100, 1), message(100, 1)];
        let done = provider
            .import_guarded(&account(), &batch, &from(&provider, "s1"))
            .await;
        assert_eq!(done.next, None, "{name}");
        match &done.answers[0] {
            Ok(_) => assert!(stored, "{name}"),
            Err(error) => assert!(!stored && error.requires_confirmation(), "{name}: {error}"),
        }
        let second = failed(&done.answers[1]);
        assert!(second.class().is_retryable(), "{name}: {second}");
        assert!(!second.requires_confirmation(), "{name}: {second}");
        assert_eq!(scripted.sent.lock().unwrap().len(), 2, "{name}");
    }
}

/// A failure that stored nothing leaves the account where it was, and the guard good.
#[tokio::test]
async fn a_failure_that_stored_nothing_keeps_the_guard() {
    for (name, replies) in [
        ("lost upload", vec![Err(JmapError::status(500, ""))]),
        (
            "refused exchange",
            vec![Ok(uploaded(&[0])), Err(JmapError::status(403, ""))],
        ),
        (
            "refused call",
            vec![Ok(uploaded(&[0])), Ok(method_error("overQuota"))],
        ),
        ("upload named nothing", vec![Ok(uploaded(&[]))]),
    ] {
        let requests = replies.len();
        let (provider, scripted) = target(session(|_| {}), replies, vec![]);
        let done = provider
            .import_guarded(&account(), &[message(100, 1)], &from(&provider, "s1"))
            .await;
        let failed = failed(&done.answers[0]);
        assert!(!failed.requires_confirmation(), "{name}: {failed}");
        assert_eq!(next(&done), Some("s1"), "{name}");
        assert_eq!(scripted.sent.lock().unwrap().len(), requests, "{name}");
    }
}

/// The bytes went ahead of the import, so one message's refused bytes are its own matter.
#[tokio::test]
async fn a_message_whose_bytes_are_refused_does_not_hold_back_the_others() {
    let mut blobs = uploaded(&[0, 2]);
    blobs["methodResponses"][0][1]["notCreated"] =
        json!({ (blob_creation(1)): { "type": "tooLarge" } });
    let replies = vec![Ok(blobs), Ok(imported(&[0, 2], "s2"))];
    let (provider, _) = target(session(|_| {}), replies, vec![]);
    let batch = [message(100, 1), message(100, 1), message(100, 1)];
    let done = provider
        .import_guarded(&account(), &batch, &from(&provider, "s1"))
        .await;
    assert_eq!((key(&done.answers[0]), key(&done.answers[2])), ("M0", "M2"));
    assert!(failed(&done.answers[1]).is_item_unavailable());
    assert_eq!(next(&done), Some("s2"));
}

/// A throttle of the import reaches every message after it: no more bytes go up to be refused.
#[tokio::test]
async fn a_throttled_import_ends_the_batch_and_keeps_the_guard() {
    let replies = vec![Ok(uploaded(&[0])), Ok(method_error("rateLimit"))];
    let (provider, scripted) = target(one_at_a_time(), replies, vec![]);
    let batch = [message(100, 1), message(100, 1), message(100, 1)];
    let guard = from(&provider, "s1");
    let done = provider.import_guarded(&account(), &batch, &guard).await;
    for answer in &done.answers {
        assert_eq!(failed(answer).class(), FailureClass::RateLimited);
    }
    assert_eq!(next(&done), Some("s1"));
    assert_eq!(scripted.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_guard_of_another_account_is_refused_before_anything_is_sent() {
    let (provider, scripted) = target(session(|_| {}), vec![], vec![]);
    let guard = from(&provider, "s1");
    let other = AccountId::try_from("other").unwrap();
    let done = provider
        .import_guarded(&other, &[message(100, 1)], &guard)
        .await;
    let refused = failed(&done.answers[0]);
    assert_eq!(refused.class(), FailureClass::Permanent, "{refused}");
    assert!(!refused.requires_confirmation(), "{refused}");
    assert_eq!(done.next, None);
    assert!(scripted.sent.lock().unwrap().is_empty());
}

/// A guard that is spent sends nothing, guarded or not: the message may be stored already.
#[tokio::test]
async fn a_spent_guard_never_sends_an_import_unguarded() {
    for (mut guard, class) in [
        (Guard::Moved, FailureClass::Conflict),
        (Guard::Lost, FailureClass::Retryable),
    ] {
        let (_, scripted) = target(session(|_| {}), vec![], vec![]);
        let message = message(100, 1);
        let entry = Entry {
            index: 0,
            message: &message,
            blob: Blob::Inline,
        };
        let session = session(|_| {});
        let to = session.mail_account_id().unwrap();
        let read = guarded::send(&scripted, to, &[entry], &mut guard)
            .await
            .unwrap();
        let refused = failed(&read.answers[0]);
        assert_eq!(refused.class(), class, "{guard:?}: {refused}");
        assert!(!refused.requires_confirmation(), "{guard:?}: {refused}");
        assert!(read.ending.is_some(), "{guard:?}");
        assert!(scripted.sent.lock().unwrap().is_empty(), "{guard:?}");
    }
}

/// What a [`Late`] server does with the next import it receives.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    /// Answers it.
    Answer,
    /// Keeps it without running it, and the connection is lost.
    HoldBack,
    /// Runs it, and answers `502`.
    LoseAnswer,
}

/// A server that compares `ifInState` with its state when it runs an import, counts what it
/// stored, and can run one long after its client gave up on it.
struct Late {
    session: Session,
    changes: std::sync::Mutex<(usize, usize)>,
    next: std::sync::Mutex<Next>,
    held: std::sync::Mutex<Option<Value>>,
}

impl Late {
    /// The adapter over a server in state `0`, holding nothing.
    fn new(next: Next) -> (JmapProvider, std::sync::Arc<Self>) {
        let late = std::sync::Arc::new(Self {
            session: session(|_| {}),
            changes: std::sync::Mutex::new((0, 0)),
            next: std::sync::Mutex::new(next),
            held: std::sync::Mutex::new(None),
        });
        let provider = JmapProvider::with_executor(Box::new(LateHandle(late.clone())));
        (provider, late)
    }

    fn at(&self, provider: &JmapProvider) -> Checkpoint {
        from(provider, &self.changes.lock().unwrap().0.to_string())
    }

    fn stored(&self) -> usize {
        self.changes.lock().unwrap().1
    }

    /// Another client changes something in the account.
    fn change(&self) {
        self.changes.lock().unwrap().0 += 1;
    }

    fn run(&self, request: &Value) -> Value {
        let call = &request["methodCalls"][0];
        if call[0] == UPLOAD {
            return scripted::mirrored(request);
        }
        let mut changes = self.changes.lock().unwrap();
        let guard = call[1]["ifInState"].as_str();
        if guard.is_some_and(|guard| guard != changes.0.to_string()) {
            return method_error("stateMismatch");
        }
        *changes = (changes.0 + 1, changes.1 + 1);
        let mut answer = scripted::mirrored(request);
        answer["methodResponses"][0][1]["newState"] = json!(changes.0.to_string());
        answer
    }

    /// Runs the import held back.
    fn release(&self) -> Value {
        let request = self.held.lock().unwrap().take().expect("one held back");
        self.run(&request)
    }
}

struct LateHandle(std::sync::Arc<Late>);

#[async_trait]
impl Executor for LateHandle {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        let request = request.to_json();
        let is_import = request["methodCalls"][0][0] == IMPORT;
        let next = *self.0.next.lock().unwrap();
        if !is_import || next == Next::Answer {
            return Response::parse(&self.0.run(&request));
        }
        *self.0.next.lock().unwrap() = Next::Answer;
        if next == Next::HoldBack {
            *self.0.held.lock().unwrap() = Some(request);
        } else {
            self.0.run(&request);
        }
        Err(JmapError::status(502, ""))
    }

    async fn download(&self, _: &str) -> Result<Vec<u8>, JmapError> {
        unreachable!("an import downloads nothing")
    }

    async fn upload(&self, _: &str, _: &str, _: &[u8]) -> Result<BlobId, JmapError> {
        unreachable!("every message here goes inline")
    }

    fn session(&self) -> &Session {
        &self.0.session
    }
}

/// The import reaches the server after the host, told nothing, has read the account again and
/// sent the message once more: the late one is refused.
#[tokio::test]
async fn an_import_held_back_until_after_its_replay_is_refused() {
    let (provider, server) = Late::new(Next::HoldBack);
    let batch = [message(100, 1)];
    let before = server.at(&provider);
    let lost = provider.import_guarded(&account(), &batch, &before).await;
    assert!(failed(&lost.answers[0]).requires_confirmation());
    assert_eq!((lost.next, server.stored()), (None, 0));

    let replay = provider
        .import_guarded(&account(), &batch, &server.at(&provider))
        .await;
    assert!(replay.answers[0].is_ok(), "{:?}", replay.answers);
    let late = server.release();
    assert_eq!(late["methodResponses"][0][1]["type"], "stateMismatch");
    assert_eq!(server.stored(), 1);
}

#[tokio::test]
async fn an_import_held_back_until_after_an_unrelated_change_is_refused() {
    let (provider, server) = Late::new(Next::HoldBack);
    let before = server.at(&provider);
    let batch = [message(100, 1)];
    let lost = provider.import_guarded(&account(), &batch, &before).await;
    assert!(failed(&lost.answers[0]).requires_confirmation());
    server.change();
    let late = server.release();
    assert_eq!(late["methodResponses"][0][1]["type"], "stateMismatch");
    assert_eq!(server.stored(), 0);
}

/// A server error after the message was stored: repeating the import on the state it was decided
/// on stores nothing again.
#[tokio::test]
async fn an_import_stored_before_a_server_error_is_not_stored_again() {
    let (provider, server) = Late::new(Next::LoseAnswer);
    let before = server.at(&provider);
    let batch = [message(100, 1)];
    let lost = provider.import_guarded(&account(), &batch, &before).await;
    assert!(failed(&lost.answers[0]).requires_confirmation());
    assert_eq!(server.stored(), 1);
    let again = provider.import_guarded(&account(), &batch, &before).await;
    assert_eq!(failed(&again.answers[0]).class(), FailureClass::Conflict);
    assert_eq!((again.next, server.stored()), (None, 1));
}
