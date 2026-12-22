//! A JMAP server that holds messages, each in its mailboxes and with its keywords, and carries out
//! what `Email/set` asks of them.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use engine_http::test_server::{answering, reply, user_agent};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use serde_json::{Value, json};

const SESSION: &str = r#"{"capabilities":{"urn:ietf:params:jmap:core":{},"urn:ietf:params:jmap:mail":{}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"c"},"apiUrl":"https://mail.test.local/jmap/"}"#;

/// The server: its messages, each with the mailboxes it is in and its keywords.
pub(crate) struct Server {
    pub(crate) mailboxes: Value,
    pub(crate) messages: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)>,
    state: usize,
    /// The arguments of every `Email/set` it was sent.
    pub(crate) writes: Vec<Value>,
    /// What a second client does between a read and the write that follows it, for each write.
    pub(crate) meanwhile: Vec<(&'static str, &'static [&'static str])>,
}

impl Server {
    pub(crate) fn holding(messages: &[(&str, &[&str])]) -> Self {
        Self {
            mailboxes: json!([
                { "id": "in", "name": "Inbox", "role": "inbox" },
                { "id": "bin", "name": "Deleted Items", "role": "trash" },
                { "id": "work", "name": "Projects", "role": null },
            ]),
            messages: messages
                .iter()
                .map(|(id, filed)| ((*id).to_owned(), (names(filed), BTreeSet::new())))
                .collect(),
            state: 1,
            writes: Vec::new(),
            meanwhile: Vec::new(),
        }
    }

    fn call(&mut self, method: &str, arguments: &Value) -> Value {
        match method {
            "Mailbox/get" => json!([method, { "state": "m1", "list": self.mailboxes }, "0"]),
            "Email/get" => {
                let mut list = Vec::new();
                let mut missing = Vec::new();
                for id in arguments["ids"].as_array().expect("ids") {
                    match self.messages.get(id.as_str().expect("id")) {
                        Some((filed, _)) => {
                            let filed: BTreeMap<_, _> = filed.iter().map(|id| (id, true)).collect();
                            list.push(json!({ "id": id, "mailboxIds": filed }));
                        }
                        None => missing.push(id),
                    }
                }
                let state = self.state.to_string();
                json!([method, { "state": state, "list": list, "notFound": missing }, "0"])
            }
            "Email/set" => self.set(arguments),
            other => panic!("not a method these edits call: {other}"),
        }
    }

    fn set(&mut self, arguments: &Value) -> Value {
        self.writes.push(arguments.clone());
        if !self.meanwhile.is_empty() {
            let (message, filed) = self.meanwhile.remove(0);
            self.messages.get_mut(message).expect("held").0 = names(filed);
            self.state += 1;
        }
        let expected = arguments.get("ifInState");
        if expected.is_some_and(|state| *state != json!(self.state.to_string())) {
            return json!(["error", { "type": "stateMismatch" }, "0"]);
        }
        self.state += 1;
        let mut updated = serde_json::Map::new();
        for (id, patch) in arguments["update"].as_object().into_iter().flatten() {
            let (filed, keywords) = self.messages.get_mut(id).expect("held");
            for (pointer, value) in patch.as_object().expect("a patch") {
                match pointer.split_once('/') {
                    Some((set, name)) => {
                        let set = if set == "mailboxIds" {
                            &mut *filed
                        } else {
                            &mut *keywords
                        };
                        if value.is_null() {
                            set.remove(name);
                        } else {
                            set.insert(name.to_owned());
                        }
                    }
                    None => *filed = value.as_object().expect("ids").keys().cloned().collect(),
                }
            }
            assert!(!filed.is_empty(), "a message is always in a mailbox");
            updated.insert(id.clone(), Value::Null);
        }
        let destroyed = arguments["destroy"].as_array().cloned().unwrap_or_default();
        for id in &destroyed {
            self.messages.remove(id.as_str().expect("id"));
        }
        json!(["Email/set", { "updated": updated, "destroyed": destroyed }, "0"])
    }
}

pub(crate) fn names(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// `server` behind HTTP, and a client of it.
pub(crate) async fn serve(server: Server) -> (Arc<Mutex<Server>>, JmapProvider) {
    let held = Arc::new(Mutex::new(server));
    let server = Arc::clone(&held);
    let (base, _) = answering(move |request| {
        let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        let json = |body: &str| reply("200 OK", "application/json", body);
        let Ok(body) = serde_json::from_str::<Value>(body) else {
            return json(SESSION);
        };
        let mut server = server.lock().unwrap();
        let answers: Vec<Value> = body["methodCalls"]
            .as_array()
            .expect("calls")
            .iter()
            .map(|call| {
                let mut answer = server.call(call[0].as_str().expect("method"), &call[1]);
                answer[2] = call[2].clone();
                answer
            })
            .collect();
        json(&json!({ "methodResponses": answers }).to_string())
    });
    let config = JmapConfig::new(base, Credentials::basic("alice", "pw"), user_agent());
    (held, JmapProvider::connect(config).await.expect("connect"))
}
