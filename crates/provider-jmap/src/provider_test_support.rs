//! Shared offline harness for the provider sync/submission tests.
//!
//! A [`FakeExecutor`] replays canned JMAP response documents (real captured
//! server responses) with no socket, so the orchestration is exercised offline;
//! the free functions build providers and load fixtures for the sibling test
//! modules.
//!
//! It replies the same canned bytes **whatever it is sent**, so on its own it cannot catch
//! a malformed request — a `CalendarEvent/set` with the wrong method name or a bad patch
//! pointer would sail through (`AGENTS.md`). So it also **records every request** it was
//! given ([`FakeExecutor::requests`]), letting a test assert the exact wire envelope it
//! produced. That closes the gap for request *shape*; whether the server accepts it is what
//! the live Stalwart suite proves.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use engine_core::ids::BlobId;
use reqwest::Url;
use serde_json::{Value, json};

use super::*;
// What the sibling test modules named through `provider`'s imports before the adapter handle
// moved to `crate::adapter`; they reach them through this module's glob.
pub(crate) use crate::{error::JmapError, executor::Executor, request::Request};
use crate::{
    response::Response,
    session::{Session, SessionUrlPolicy},
    walk::STATE_CALL,
};

/// The `(method, arguments)` calls one expected request holds.
type ExpectedCalls = Vec<(String, Value)>;

/// An executor that replays canned response documents, FIFO — driving the
/// orchestration with real captured Stalwart responses, offline. It also serves a
/// canned blob-download body and records the download URLs it was asked for, so the
/// `fetch_message_source` template substitution can be asserted without a server.
pub(crate) struct FakeExecutor {
    session: Session,
    responses: Mutex<VecDeque<Value>>,
    /// Every request the fake was handed, as the exact `{using, methodCalls}` JSON that
    /// would have gone on the wire — the only way an offline test can check a request
    /// *shape*, since the canned response is served regardless.
    pub(crate) requests: Mutex<Vec<Value>>,
    download_body: Option<Vec<u8>>,
    /// Bodies served for one blob each, before `download_body`: `(blob id, body)`.
    blob_bodies: Vec<(String, Vec<u8>)>,
    pub(crate) download_urls: Mutex<Vec<String>>,
    /// Canned `blobId`s returned by successive `upload` calls (FIFO); records the
    /// (url, media_type, bytes) it was asked to upload for assertions.
    upload_blob_ids: Mutex<VecDeque<String>>,
    pub(crate) uploads: Mutex<Vec<(String, String, Vec<u8>)>>,
    /// The requests a test says the adapter must send, FIFO, each as its `(method, arguments)`
    /// calls. Unset, the test checks nothing in advance; set, a request that differs in any
    /// method or argument fails the test where it is sent, and so does one beyond them.
    expected: Mutex<Option<VecDeque<ExpectedCalls>>>,
}

impl FakeExecutor {
    pub(crate) fn new(responses: Vec<Value>) -> Self {
        let session_doc = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": { "maxObjectsInGet": 500 },
                "urn:ietf:params:jmap:mail": {},
                "urn:ietf:params:jmap:submission": {},
                "urn:ietf:params:jmap:calendars": {},
                "urn:ietf:params:jmap:contacts": {}
            },
            "primaryAccounts": {
                "urn:ietf:params:jmap:mail": "c",
                "urn:ietf:params:jmap:submission": "c",
                "urn:ietf:params:jmap:calendars": "c",
                "urn:ietf:params:jmap:contacts": "c"
            },
            "accounts": {
                "c": {
                    "accountCapabilities": {
                        "urn:ietf:params:jmap:mail": {},
                        "urn:ietf:params:jmap:submission": {},
                        "urn:ietf:params:jmap:calendars": { "maxParticipantsPerEvent": 20 },
                        "urn:ietf:params:jmap:contacts": {}
                    }
                }
            },
            "apiUrl": "https://mail.test.local/jmap/",
            "downloadUrl": "https://mail.test.local/download/{accountId}/{blobId}/{name}?accept={type}",
            "uploadUrl": "https://mail.test.local/upload/{accountId}/"
        });
        Self::from_session(&session_doc, responses)
    }

    pub(crate) fn from_session(session_doc: &Value, responses: Vec<Value>) -> Self {
        Self::bound_to(session_doc, None, responses)
    }

    /// Like [`from_session`](Self::from_session), with the session bound to the shared
    /// account `handle` names — every call then addresses that account.
    pub(crate) fn bound_to(
        session_doc: &Value,
        handle: Option<&str>,
        responses: Vec<Value>,
    ) -> Self {
        let base = Url::parse("http://127.0.0.1:18080").unwrap();
        let handle = handle.map(|h| engine_core::ids::SharedAccountId::try_from(h).unwrap());
        let session = Session::parse(
            session_doc,
            &base,
            SessionUrlPolicy::RebaseToConnection,
            handle.as_ref(),
        )
        .unwrap();
        Self {
            session,
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            download_body: None,
            blob_bodies: Vec::new(),
            download_urls: Mutex::new(Vec::new()),
            upload_blob_ids: Mutex::new(VecDeque::new()),
            uploads: Mutex::new(Vec::new()),
            expected: Mutex::new(None),
        }
    }

    /// Requires the adapter to send exactly `requests`, in order, each as the `(method, arguments)`
    /// calls it holds: the canned replies are served whatever is sent, so this is what makes a
    /// wrong method name or argument fail.
    pub(crate) fn expecting(self, requests: Vec<Vec<(&str, Value)>>) -> Self {
        *self.expected.lock().unwrap() = Some(
            requests
                .into_iter()
                .map(|calls| {
                    calls
                        .into_iter()
                        .map(|(method, arguments)| (method.to_owned(), arguments))
                        .collect()
                })
                .collect(),
        );
        self
    }

    /// Fails unless every request that was expected was sent.
    pub(crate) fn all_expected_were_sent(&self) {
        if let Some(left) = self.expected.lock().unwrap().as_ref() {
            assert!(
                left.is_empty(),
                "{} expected request(s) never sent",
                left.len()
            );
        }
    }

    /// Fails unless `request` declares the capability of every method it calls, as a server does
    /// (`unknownMethod` otherwise): only the principals' methods are checked.
    fn check_declared(request: &Value) {
        let using: Vec<&str> = request["using"]
            .as_array()
            .expect("using")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for call in request["methodCalls"].as_array().expect("methodCalls") {
            let method = call[0].as_str().expect("method");
            let needed = match method {
                "Principal/getAvailability" => Some("urn:ietf:params:jmap:principals:availability"),
                _ if method.starts_with("Principal/") => Some("urn:ietf:params:jmap:principals"),
                _ => None,
            };
            if let Some(urn) = needed {
                assert!(
                    using.contains(&urn),
                    "{method} sent without declaring {urn}"
                );
            }
        }
    }

    /// The single method call the fake was sent: `(using, method, arguments)`.
    ///
    /// Panics unless exactly one request carrying exactly one call was made — which is the
    /// contract every `*/set` write in this crate holds to.
    pub(crate) fn sole_call(&self) -> (Vec<String>, String, Value) {
        let requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "expected exactly one request");
        let using = requests[0]["using"]
            .as_array()
            .expect("using")
            .iter()
            .map(|u| u.as_str().expect("urn").to_owned())
            .collect();
        let calls = requests[0]["methodCalls"].as_array().expect("methodCalls");
        assert_eq!(calls.len(), 1, "expected exactly one method call");
        (
            using,
            calls[0][0].as_str().expect("method").to_owned(),
            calls[0][1].clone(),
        )
    }

    /// How many requests the fake was handed.
    ///
    /// `sole_call` asserts exactly one; this is for the opposite claim — that a refusal
    /// happened *before* the network, so nothing was half-applied.
    pub(crate) fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Serves `body` as the blob-download response for `fetch_message_source`.
    pub(crate) fn with_download_body(mut self, body: &[u8]) -> Self {
        self.download_body = Some(body.to_vec());
        self
    }

    /// Serves `body` for the blob `blob` alone, every other blob getting `with_download_body`'s.
    pub(crate) fn with_blob_body(mut self, blob: &str, body: &[u8]) -> Self {
        self.blob_bodies.push((blob.to_owned(), body.to_vec()));
        self
    }

    /// Serves `blob_ids` (FIFO) as the results of successive `upload` calls.
    pub(crate) fn with_upload_blob_ids(
        self,
        blob_ids: impl IntoIterator<Item = &'static str>,
    ) -> Self {
        *self.upload_blob_ids.lock().unwrap() = blob_ids.into_iter().map(str::to_owned).collect();
        self
    }
}

#[async_trait]
impl Executor for FakeExecutor {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        // Record the exact envelope before serving the canned reply: the reply does not
        // depend on it, so this is the only offline evidence of what we actually sent.
        let sent = request.to_json();
        Self::check_declared(&sent);
        if let Some(expected) = self.expected.lock().unwrap().as_mut() {
            let want = expected
                .pop_front()
                .expect("a request beyond those expected");
            let calls: Vec<(String, Value)> = sent["methodCalls"]
                .as_array()
                .expect("methodCalls")
                .iter()
                .map(|call| {
                    (
                        call[0].as_str().expect("method").to_owned(),
                        call[1].clone(),
                    )
                })
                .collect();
            assert_eq!(calls, want, "the request sent is not the one expected");
        }
        let canned = self.responses.lock().unwrap().pop_front();
        let answer = canned.map(|canned| with_walk_state(&sent, canned));
        self.requests.lock().unwrap().push(sent);
        let answer = answer.ok_or_else(|| JmapError::protocol("fake executor exhausted"))?;
        Ok(Response::parse(&answer).unwrap())
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, JmapError> {
        self.download_urls.lock().unwrap().push(url.to_owned());
        let blob = |id: &str| url.contains(&format!("/{id}/"));
        self.blob_bodies
            .iter()
            .find(|(id, _)| blob(id))
            .map(|(_, body)| body.clone())
            .or_else(|| self.download_body.clone())
            .ok_or_else(|| JmapError::status(404, "no blob"))
    }

    async fn upload(&self, url: &str, media_type: &str, bytes: &[u8]) -> Result<BlobId, JmapError> {
        self.uploads
            .lock()
            .unwrap()
            .push((url.to_owned(), media_type.to_owned(), bytes.to_vec()));
        self.upload_blob_ids
            .lock()
            .unwrap()
            .pop_front()
            .map(|id| BlobId::try_from(id.as_str()).expect("a canned blob id"))
            .ok_or_else(|| JmapError::status(413, "no upload slot"))
    }

    fn session(&self) -> &Session {
        &self.session
    }
}

/// `canned` with the state a walk asks for ahead of its first page ([`STATE_CALL`]), which a
/// recorded page does not hold: nothing changed in between, so it is that of the page's `/get`.
fn with_walk_state(sent: &Value, mut canned: Value) -> Value {
    let first = &sent["methodCalls"][0];
    let answers = canned["methodResponses"].as_array_mut().unwrap();
    let recorded = answers.iter().any(|answer| answer[2] == STATE_CALL);
    if first[2] == STATE_CALL && !recorded {
        let get = answers.iter().find(|answer| answer[0] == first[0]);
        if let Some(state) = get.map(|get| get[1]["state"].clone()) {
            answers.insert(0, json!([first[0], { "state": state }, STATE_CALL]));
        }
    }
    canned
}

/// A provider over `exec`, whose handle the caller keeps (see [`recording`]).
pub(crate) fn over(exec: FakeExecutor) -> (JmapProvider, Arc<FakeExecutor>) {
    let exec = Arc::new(exec);
    (JmapProvider::with_executor(Box::new(exec.clone())), exec)
}

pub(crate) fn provider(responses: Vec<Value>) -> JmapProvider {
    JmapProvider::with_executor(Box::new(FakeExecutor::new(responses)))
}

/// A provider over a fake the caller **keeps a handle to**, so a test can assert the
/// requests it produced — the only way to check a request shape offline, since the canned
/// response is served regardless of what was sent.
pub(crate) fn recording(responses: Vec<Value>) -> (JmapProvider, Arc<FakeExecutor>) {
    let exec = Arc::new(FakeExecutor::new(responses));
    (JmapProvider::with_executor(Box::new(exec.clone())), exec)
}

/// Lets a test hold the fake (to read its recordings) while the provider owns it too.
#[async_trait]
impl Executor for Arc<FakeExecutor> {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        (**self).execute(request).await
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, JmapError> {
        (**self).download(url).await
    }

    async fn upload(&self, url: &str, media_type: &str, bytes: &[u8]) -> Result<BlobId, JmapError> {
        (**self).upload(url, media_type, bytes).await
    }

    fn session(&self) -> &Session {
        (**self).session()
    }
}

pub(crate) fn fixture(name: &str) -> Value {
    // Read at run time, not with `env!` alone: a cached test binary can come from another
    // checkout (`.cargo/config.toml`).
    let dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
    let path = format!("{dir}/tests/fixtures/{name}");
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .unwrap()
}

pub(crate) fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

/// A minimal synced message carrying `blob` as its raw-source blob handle.
pub(crate) fn message_with_blob(id: &str, blob: &str) -> engine_core::mail::Message {
    use engine_core::{
        ids::{BlobId, MailboxId, MessageId},
        membership::Memberships,
    };
    let mut message = engine_core::mail::Message::new(
        MessageId::try_from(id).unwrap(),
        Memberships::of_one(MailboxId::try_from("inbox").unwrap()),
    );
    message.blob_id = Some(BlobId::try_from(blob).unwrap());
    message
}

/// Carol's scripts with the reply's state beside them, as the adapter lists them for the rules
/// and the reply: the captured `SieveScript/get` (`sieve_get_rules_and_reply_response.json`, the
/// rules running, the reply's script beside them) and the `VacationResponse/get` answer at the
/// same state, as Stalwart answers both in one request
/// (`sieve_listing_with_reply_state_response.json`).
pub(crate) fn sieve_listing() -> Value {
    let mut doc = fixture("sieve_get_rules_and_reply_response.json");
    let state = doc["methodResponses"][0][1]["state"].clone();
    let mut reply =
        fixture("sieve_listing_with_reply_state_response.json")["methodResponses"][1].clone();
    reply[1]["state"] = state;
    doc["methodResponses"].as_array_mut().unwrap().push(reply);
    doc
}
