//! A JMAP server that evaluates what a list is read with, offline: `Email/query` by mailbox and
//! dates, `Email/get` and `Mailbox/get`.
//!
//! It does what RFC 8620 and 8621 leave to a server in the way that asks most of a client: equal
//! dates come in the order the mail was filed, and a `/get` answers in an order of its own.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::{ids::BlobId, time::UtcDateTime};
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::{
    error::JmapError,
    executor::Executor,
    request::Request,
    response::Response,
    session::{Session, SessionUrlPolicy},
};

/// The most calls the scripted server takes in one request, as a real one does.
const MAX_CALLS: usize = 16;

pub(super) struct ListServer {
    session: Session,
    /// The account's `Email` objects, in the order they were filed.
    pub(super) mail: Vec<Value>,
    /// Its mailboxes, by id.
    pub(super) mailboxes: Vec<&'static str>,
    /// The most ids a query names, whatever was asked for.
    pub(super) query_cap: Option<usize>,
    max_objects_in_get: usize,
    /// The mailboxes whose list it cannot give for now, as an overloaded server answers.
    pub(super) fails: Vec<&'static str>,
    /// The HTTP status it answers everything with, if it answers nothing.
    pub(super) refuses: Option<u16>,
    /// How many requests it answers before it is overloaded, if it gets to be.
    pub(super) answers: Option<usize>,
    pub(super) requests: Mutex<Vec<Value>>,
}

impl ListServer {
    pub(super) fn new(mail: Vec<Value>, max_objects_in_get: usize) -> Self {
        let mail_urn = "urn:ietf:params:jmap:mail";
        let document = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxObjectsInGet": max_objects_in_get,
                    "maxCallsInRequest": MAX_CALLS,
                },
                (mail_urn): {},
            },
            "primaryAccounts": { (mail_urn): "c" },
            "accounts": { "c": { "accountCapabilities": { (mail_urn): {} } } },
            "apiUrl": "https://jmap.test.local/jmap/",
            "downloadUrl": "https://jmap.test.local/{accountId}/{blobId}/{name}?accept={type}",
            "uploadUrl": "https://jmap.test.local/upload/{accountId}/",
        });
        let base = Url::parse("https://jmap.test.local").unwrap();
        let trust = SessionUrlPolicy::TrustAdvertised;
        Self {
            session: Session::parse(&document, &base, trust, None).unwrap(),
            mail,
            mailboxes: engine_search::conformance::MAILBOXES.to_vec(),
            query_cap: None,
            max_objects_in_get,
            fails: Vec::new(),
            refuses: None,
            answers: None,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn call(&self, method: &str, args: &Value) -> Result<Value, &'static str> {
        assert_eq!(args["accountId"], "c");
        match method {
            "Mailbox/get" => Ok(self.mailbox_get(args)),
            "Email/query" => self.query(args),
            "Email/get" => self.get(args),
            other => panic!("{other} is not how a list is read"),
        }
    }

    fn mailbox_get(&self, args: &Value) -> Value {
        assert_eq!(args["properties"], json!(["id", "totalEmails"]));
        let (found, missing): (Vec<_>, Vec<_>) = args["ids"]
            .as_array()
            .unwrap()
            .iter()
            .partition(|id| self.mailboxes.iter().any(|mailbox| *id == mailbox));
        let list: Vec<Value> = found
            .into_iter()
            .map(|id| {
                let held = self.mail.iter().filter(|mail| in_mailbox(mail, id));
                json!({ "id": id, "totalEmails": held.count() })
            })
            .collect();
        json!({ "accountId": "c", "state": "s", "list": list, "notFound": missing })
    }

    fn query(&self, args: &Value) -> Result<Value, &'static str> {
        let sort = json!([{ "property": "receivedAt", "isAscending": false }]);
        assert_eq!(args["sort"], sort);
        let filter = args["filter"].as_object().unwrap();
        if !self.mailboxes.iter().any(|id| filter["inMailbox"] == *id) {
            return Err("invalidArguments");
        }
        if self.fails.iter().any(|id| filter["inMailbox"] == **id) {
            return Err("serverUnavailable");
        }
        let instant = |name: &str| -> Option<UtcDateTime> {
            Some(filter.get(name)?.as_str().unwrap().parse().unwrap())
        };
        let mut matched: Vec<&Value> = self
            .mail
            .iter()
            .filter(|mail| in_mailbox(mail, &filter["inMailbox"]))
            // RFC 8621 §4.4.1: `before` excludes its instant and `after` includes it.
            .filter(|mail| instant("before").is_none_or(|before| arrival(mail) < Some(before)))
            .filter(|mail| instant("after").is_none_or(|after| arrival(mail) >= Some(after)))
            .collect();
        matched.sort_by_key(|mail| core::cmp::Reverse(arrival(mail)));
        let asked = usize::try_from(args["limit"].as_u64().unwrap()).unwrap();
        let limit = self.query_cap.map_or(asked, |cap| cap.min(asked));
        let ids: Vec<&Value> = matched.iter().take(limit).map(|mail| &mail["id"]).collect();
        let mut answer = json!({
            "accountId": "c",
            "queryState": "q",
            "canCalculateChanges": false,
            "position": 0,
            "ids": ids,
        });
        if limit < asked {
            answer["limit"] = json!(limit);
        }
        Ok(answer)
    }

    fn get(&self, args: &Value) -> Result<Value, &'static str> {
        let ids = args["ids"].as_array().unwrap();
        if ids.len() > self.max_objects_in_get {
            return Err("requestTooLarge");
        }
        let wanted: Vec<&str> = args["properties"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let only = |mail: &Value| -> Value {
            let object = mail.as_object().unwrap().iter();
            let kept = object.filter(|(name, _)| wanted.contains(&name.as_str()));
            Value::Object(kept.map(|(name, v)| (name.clone(), v.clone())).collect())
        };
        let named = self.mail.iter().filter(|mail| ids.contains(&mail["id"]));
        let list: Vec<Value> = named.map(only).collect();
        Ok(json!({ "accountId": "c", "state": "s", "list": list, "notFound": [] }))
    }
}

fn in_mailbox(mail: &Value, id: &Value) -> bool {
    mail["mailboxIds"][id.as_str().unwrap()] == true
}

fn arrival(mail: &Value) -> Option<UtcDateTime> {
    mail["receivedAt"].as_str()?.parse().ok()
}

#[async_trait]
impl Executor for Arc<ListServer> {
    async fn execute(&self, request: &Request) -> Result<Response, JmapError> {
        let request = request.to_json();
        let asked = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        if self.answers.is_some_and(|answers| asked > answers) {
            return Err(JmapError::status(503, "overloaded"));
        }
        if let Some(status) = self.refuses {
            return Err(JmapError::status(status, "away"));
        }
        let calls = request["methodCalls"].as_array().unwrap().len();
        assert!(calls <= MAX_CALLS, "{calls} calls");
        let mut answers: Vec<Value> = Vec::new();
        for call in request["methodCalls"].as_array().unwrap() {
            let mut args = Map::new();
            for (name, value) in call[1].as_object().unwrap() {
                match name.strip_prefix('#') {
                    None => args.insert(name.clone(), value.clone()),
                    Some(name) => {
                        let earlier = answers.iter().find(|a| a[2] == value["resultOf"]);
                        let path = value["path"].as_str().unwrap();
                        let ids = earlier.unwrap()[1].pointer(path).cloned();
                        args.insert(name.to_owned(), ids.unwrap_or_else(|| json!([])))
                    }
                };
            }
            answers.push(match self.call(call[0].as_str().unwrap(), &args.into()) {
                Ok(answer) => json!([call[0], answer, call[2]]),
                Err(error) => json!(["error", { "type": error }, call[2]]),
            });
        }
        Response::parse(&json!({ "methodResponses": answers, "sessionState": "s" }))
    }

    async fn download(&self, _: &str) -> Result<Vec<u8>, JmapError> {
        unreachable!("a list reads no blob")
    }

    async fn upload(&self, _: &str, _: &str, _: &[u8]) -> Result<BlobId, JmapError> {
        unreachable!("a list writes nothing")
    }

    fn session(&self) -> &Session {
        &self.session
    }
}
