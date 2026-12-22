//! Gated live integration: deleting a message for good, and moving it out of a folder, on Stalwart
//! while it is filed in several mailboxes, some of them put there by a second client.
//!
//! Every statement about what is left is read back beside the adapter. Runs as the scratch account
//! `carol@`, on messages and a folder of its own that it removes. Skips with no
//! `STALWART_HTTP_ADDR`.

use core::time::Duration;
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    error::FailureClass,
    ids::{AccountId, MailboxId, ProviderKey},
};
use engine_http::test_server::{answering, user_agent};
use engine_provider::{MailEdit, Provider, ProviderError};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use serde_json::{Value, json};
use stalwart_harness::Harness;

fn account() -> AccountId {
    AccountId::try_from("live-delete").unwrap()
}

/// A second client of the scratch account, beside the adapter.
#[derive(Clone)]
struct Other {
    harness: Harness,
    mail_account: Value,
}

impl Other {
    fn auth(&self) -> (&str, &str) {
        self.harness.scratch[1].auth()
    }

    fn call(&self, method: &str, mut arguments: Value) -> Value {
        arguments["accountId"] = self.mail_account.clone();
        let body = json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [[method, arguments, "c"]],
        });
        let answer = self
            .harness
            .jmap_post_as(self.auth(), body.to_string().as_bytes())
            .expect("answer");
        let answer: Value = serde_json::from_slice(&answer.body).expect("JSON");
        assert_eq!(answer["methodResponses"][0][0], method, "{answer}");
        answer["methodResponses"][0][1].clone()
    }

    fn mailbox(&self, role: &str) -> String {
        let listed = self.call("Mailbox/get", json!({ "ids": null }));
        let list = listed["list"].as_array().expect("mailboxes");
        let found = list.iter().find(|mailbox| mailbox["role"] == role);
        found.expect("the role's mailbox")["id"]
            .as_str()
            .expect("id")
            .to_owned()
    }

    /// Files message `id` in exactly `mailboxes`.
    fn file(&self, id: &str, mailboxes: &[&str]) {
        let ids: serde_json::Map<_, _> = (mailboxes.iter())
            .map(|id| ((*id).to_owned(), Value::Bool(true)))
            .collect();
        let set = self.call(
            "Email/set",
            json!({ "update": { id: { "mailboxIds": ids } } }),
        );
        assert!(set["updated"].get(id).is_some(), "not filed: {set}");
    }

    /// The mailboxes message `id` is in, sorted; none if it is gone.
    fn filed(&self, id: &str) -> Vec<String> {
        let got = self.call(
            "Email/get",
            json!({ "ids": [id], "properties": ["mailboxIds"] }),
        );
        let ids = got["list"][0]["mailboxIds"].as_object();
        let mut ids: Vec<String> = ids
            .into_iter()
            .flatten()
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }
}

/// The adapter, connected through a proxy that runs `before_write` once, when it has the first
/// `Email/set` and has not passed it on.
async fn connect(other: &Other, before_write: impl FnOnce() + Send + 'static) -> JmapProvider {
    let upstream = other.harness.http_addr.clone();
    let before_write = Mutex::new(Some(before_write));
    let (base, _) = answering(move |request| {
        if request.contains("\"Email/set\"")
            && let Some(act) = before_write.lock().unwrap().take()
        {
            act();
        }
        let mut server = TcpStream::connect(&upstream).expect("the harness");
        let request = request.replacen("\r\n", "\r\nConnection: close\r\n", 1);
        server.write_all(request.as_bytes()).expect("sent");
        let mut answer = Vec::new();
        server.read_to_end(&mut answer).expect("answered");
        String::from_utf8(answer).expect("text")
    });
    let (user, password) = other.auth();
    let config = JmapConfig::new(base, Credentials::basic(user, password), user_agent());
    JmapProvider::connect(config).await.expect("connect")
}

async fn edit(provider: &JmapProvider, edit: MailEdit) -> Result<(), ProviderError> {
    provider.edit_mail(&account(), &edit).await.map(|_| ())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_a_delete_keeps_what_the_message_is_filed_in_besides_trash() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_a_delete_keeps_...: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("ready");
    let session = harness
        .jmap_session_as(harness.scratch[1].auth())
        .expect("session");
    let other = Other {
        mail_account: session["primaryAccounts"]["urn:ietf:params:jmap:mail"].clone(),
        harness,
    };
    let marker = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder = json!({ "create": { "f": { "name": format!("live-delete-{marker}") } } });
    let folder = other.call("Mailbox/set", folder)["created"]["f"]["id"].clone();
    let folder = folder.as_str().expect("the folder").to_owned();
    let (inbox, trash) = (other.mailbox("inbox"), other.mailbox("trash"));
    let plant = |mailboxes: &[&str]| {
        let subject = format!("live-delete-{marker}");
        let id = other
            .harness
            .plant_dated_email_as(other.auth(), "inbox", &subject, "2026-12-01T09:00:00Z")
            .expect("planted");
        other.file(&id, mailboxes);
        (ProviderKey::new(id.clone()).unwrap(), id)
    };
    let mailbox = |id: &str| MailboxId::try_from(id).unwrap();
    let sorted = |ids: &[&str]| {
        let mut ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        ids.sort();
        ids
    };
    let mut wrong = Vec::new();
    let mut check =
        |case: &str, answer: Result<(), Option<FailureClass>>, id: &str, left: &[&str]| {
            let expected = if case == "restored" {
                Err(Some(FailureClass::Conflict))
            } else {
                Ok(())
            };
            let filed = other.filed(id);
            eprintln!("{case}: {answer:?}, left in {filed:?}");
            if filed != sorted(left) || answer != expected {
                wrong.push(format!(
                    "{case}: {answer:?}, left in {filed:?}, not {left:?}"
                ));
            }
        };
    let class = |err: ProviderError| Some(err.class());

    let direct = connect(&other, || {}).await;
    let (key, id) = plant(&[&trash, &folder]);
    let answer = edit(&direct, MailEdit::delete(key)).await.map_err(class);
    check("in Trash and a folder", answer, &id, &[&folder]);

    let (key, id) = plant(&[&trash]);
    let answer = edit(&direct, MailEdit::delete(key)).await.map_err(class);
    check("in Trash alone", answer, &id, &[]);

    // The second client files it while the delete is on its way.
    let (key, id) = plant(&[&trash]);
    let (second, moved, filed) = (other.clone(), id.clone(), [trash.clone(), folder.clone()]);
    let raced = connect(&other, move || second.file(&moved, &[&filed[0], &filed[1]])).await;
    let answer = edit(&raced, MailEdit::delete(key)).await.map_err(class);
    check("filed since the read", answer, &id, &[&folder]);

    let (key, id) = plant(&[&inbox]);
    let answer = edit(&direct, MailEdit::delete(key)).await.map_err(class);
    check("restored", answer, &id, &[&inbox]);

    let (key, id) = plant(&[&inbox, &folder]);
    let out = MailEdit::move_from(key, mailbox(&inbox), mailbox(&trash));
    let answer = edit(&direct, out).await.map_err(class);
    check("moved out of the Inbox", answer, &id, &[&trash, &folder]);

    // Taken out of its one mailbox: the server must refuse, not drop the message.
    let (key, id) = plant(&[&folder]);
    let out = MailEdit::SetMailboxes {
        target: key,
        add: std::collections::BTreeSet::new(),
        remove: std::iter::once(mailbox(&folder)).collect(),
    };
    let last = edit(&direct, out).await;
    let kept = other.filed(&id);

    let planted = (other.harness)
        .emails_with_subject_as(other.auth(), &format!("live-delete-{marker}"))
        .expect("query");
    other
        .harness
        .destroy_emails_as(other.auth(), &planted)
        .expect("clean up");
    other.call("Mailbox/set", json!({ "destroy": [folder] }));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    eprintln!("out of its last mailbox: {last:?}, left in {kept:?}");
    assert!(last.is_err() && kept.len() == 1, "{last:?}, {kept:?}");
}
