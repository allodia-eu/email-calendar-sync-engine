//! Gated live checks of the labels (`crate::labels`): the master category list, and a rename and
//! a delete that carry every message, event and contact along.
//!
//! Each test skips unless its variables are set, so `cargo test --workspace` stays green:
//!
//! - `live_labels_*`: `GRAPH_ACCESS_TOKEN` of the throwaway account with `MailboxSettings` granted.
//!   Everything is made under a name with the run's own suffix, and removed at the end.
//! - `live_shared_labels_*`: a work token (`--profile m365 token`) and
//!   `GRAPH_LABELS_SHARED_MAILBOX`, a mailbox shared with it. **Only the master list** of that
//!   mailbox is touched, under a name the run makes; no message there is read or tagged.
//!
//! ```sh
//! GRAPH_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-graph --test live_labels -- --nocapture
//! ```
//!
//! The probe items are made over the raw API, so the test needs nothing of the adapter but the
//! labels. `GRAPH_LABELS_CAPTURE_DIR` writes the master list and a filtered message page as
//! fixtures, for the README to describe.

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Category, LabelColour, LabelId},
};
use engine_provider::{LabelChange, Provider};
use futures_util::FutureExt as _;
use provider_graph::{GraphClient, GraphProvider, MailboxPrincipal};
use serde_json::{Value, json};

const GRAPH: &str = "https://graph.microsoft.com/v1.0";

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn http() -> reqwest::Client {
    engine_tls::TlsClientConfig::bundled()
        .reqwest_builder()
        .build()
        .expect("an HTTP client on the engine's TLS policy")
}

fn provider(token: &str, principal: MailboxPrincipal) -> GraphProvider {
    let client = GraphClient::for_mailbox(
        token,
        principal,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GraphProvider::new(client, MailboxId::try_from("inbox").unwrap())
}

fn label(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

/// Sends `method` to `path` under `/me`, and answers the body (`Null` for none).
async fn call(token: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
    let mut request = http()
        .request(method.clone(), format!("{GRAPH}{path}"))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "{method} {path}: {status}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

async fn categories_of(token: &str, path: &str) -> Vec<String> {
    let doc = call(
        token,
        reqwest::Method::GET,
        &format!("{path}?$select=categories"),
        None,
    )
    .await;
    doc["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect()
}

fn capture(name: &str, doc: &Value) {
    if let Some(dir) = var("GRAPH_LABELS_CAPTURE_DIR") {
        let text = serde_json::to_string_pretty(doc).unwrap();
        std::fs::write(std::path::Path::new(&dir).join(name), text).unwrap();
    }
}

/// Percent-encodes a query value, leaving what OData reads as written.
fn enc(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/()':".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Removes `path`, reporting a failure instead of hiding it. A draft goes by `permanentDelete`,
/// so none is left in Deleted Items.
async fn remove(token: &str, path: &str) {
    let (method, path) = if path.contains("/messages/") {
        (reqwest::Method::POST, format!("{path}/permanentDelete"))
    } else {
        (reqwest::Method::DELETE, path.to_owned())
    };
    let sent = http()
        .request(method, format!("{GRAPH}{path}"))
        .bearer_auth(token)
        .header("Content-Length", "0")
        .send()
        .await;
    match sent {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => eprintln!("cleanup of {path} failed: {}", response.status()),
        Err(err) => eprintln!("cleanup of {path} failed: {err}"),
    }
}

async fn probe(token: &str, collection: &str, body: Value) -> String {
    let id = call(token, reqwest::Method::POST, collection, Some(body)).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    format!("{collection}/{id}")
}

#[tokio::test]
async fn live_labels_rename_and_delete_carry_messages_events_and_contacts() {
    let Some(token) = var("GRAPH_ACCESS_TOKEN") else {
        eprintln!("skipping live labels test: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let graph = provider(&token, MailboxPrincipal::Me);
    let labels = graph.mail_labels().expect("offered");
    let account = account();
    // A space, an apostrophe and a non-ASCII letter, so the real query carries them.
    let old = format!("zz-engine-test-{} caf\u{e9} 'x'", unique());
    let new = format!("{old} renamed");
    let engine_core::mail::LabelColours::Palette(palette) = labels.label_support(&account).colours
    else {
        panic!("a palette was expected");
    };
    let (yellow, blue): (LabelColour, LabelColour) = (palette[3], palette[7]);
    let other = "zz-engine-test-other";
    let paths = std::sync::Mutex::new(Vec::<String>::new());
    let keep = |path: String| {
        paths.lock().unwrap().push(path.clone());
        path
    };

    let outcome = std::panic::AssertUnwindSafe(async {
        let create = LabelChange::Create {
            name: old.clone(),
            colour: Some(yellow),
        };
        labels
            .change_label(&account, &create)
            .await
            .expect("create");
        // The same create again meets the label it made.
        labels
            .change_label(&account, &create)
            .await
            .expect("a retried create");
        labels
            .change_label(
                &account,
                &LabelChange::Recolour {
                    target: label(&old),
                    colour: Some(blue),
                },
            )
            .await
            .expect("recolour");
        let listed = labels.list_labels(&account).await.expect("list");
        let entry = listed
            .iter()
            .find(|entry| entry.name == old)
            .expect("listed");
        assert_eq!(entry.colour, Some(blue));
        capture(
            "master_categories.json",
            &call(
                &token,
                reqwest::Method::GET,
                "/me/outlook/masterCategories",
                None,
            )
            .await,
        );

        // One probe of each kind, and a second message spelling the name in upper case.
        let message = keep(
            probe(
                &token,
                "/me/messages",
                json!({ "subject": "labels probe", "categories": [old, other] }),
            )
            .await,
        );
        let upper = keep(
            probe(
                &token,
                "/me/messages",
                json!({ "subject": "labels probe", "categories": [old.to_uppercase()] }),
            )
            .await,
        );
        let event = keep(
            probe(
                &token,
                "/me/events",
                json!({
                    "subject": "labels probe", "categories": [old],
                    "start": { "dateTime": "2031-01-01T10:00:00", "timeZone": "UTC" },
                    "end": { "dateTime": "2031-01-01T11:00:00", "timeZone": "UTC" },
                }),
            )
            .await,
        );
        let contact = keep(
            probe(
                &token,
                "/me/contacts",
                json!({ "givenName": "Labels probe", "categories": [old] }),
            )
            .await,
        );
        let filter = format!(
            "/me/messages?$filter={}&$select=id,categories",
            enc(&format!(
                "categories/any(c:c eq '{}')",
                old.replace('\'', "''")
            ))
        );
        let found = call(&token, reqwest::Method::GET, &filter, None).await;
        assert_eq!(
            found["value"].as_array().unwrap().len(),
            2,
            "the query finds both spellings"
        );

        let renamed = labels
            .change_label(
                &account,
                &LabelChange::Rename {
                    target: label(&old),
                    name: new.clone(),
                },
            )
            .await
            .expect("rename");
        assert_eq!(renamed.label, Some(label(&new)));
        for path in [&message, &upper, &event, &contact] {
            let held = categories_of(&token, path).await;
            assert!(held.contains(&new), "{path}: {held:?}");
            assert!(
                held.iter()
                    .all(|name| !name.eq_ignore_ascii_case(&old) && *name != old.to_uppercase()),
                "{path}: {held:?}"
            );
        }
        assert_eq!(
            categories_of(&token, &message).await,
            [new.clone(), other.to_owned()]
        );
        let listed = labels.list_labels(&account).await.expect("list");
        assert!(
            listed.iter().all(|entry| entry.name != old),
            "the old entry is gone"
        );
        let moved = listed
            .iter()
            .find(|entry| entry.name == new)
            .expect("the new entry");
        assert_eq!(moved.colour, Some(blue), "the colour moved with the name");
        // A retry of the whole rename finds nothing left to do.
        labels
            .change_label(
                &account,
                &LabelChange::Rename {
                    target: label(&old),
                    name: new.clone(),
                },
            )
            .await
            .expect("a retried rename");

        // The delete reaches a different-case spelling too.
        call(
            &token,
            reqwest::Method::PATCH,
            &upper,
            Some(json!({ "categories": [new.to_uppercase()] })),
        )
        .await;
        labels
            .change_label(
                &account,
                &LabelChange::Delete {
                    target: label(&new),
                },
            )
            .await
            .expect("delete");
        for path in [&message, &upper, &event, &contact] {
            let held = categories_of(&token, path).await;
            assert!(
                held.iter().all(|name| !name.eq_ignore_ascii_case(&new)),
                "{path}: {held:?}"
            );
        }
        assert_eq!(categories_of(&token, &message).await, [other]);
        let listed = labels.list_labels(&account).await.expect("list");
        assert!(
            listed
                .iter()
                .all(|entry| entry.name != new && entry.name != old)
        );
        // Deleting what is gone is deleted.
        labels
            .change_label(
                &account,
                &LabelChange::Delete {
                    target: label(&new),
                },
            )
            .await
            .expect("a retried delete");
    })
    .catch_unwind()
    .await;

    let made = paths.lock().unwrap().clone();
    for path in &made {
        remove(&token, path).await;
    }
    for name in [&old, &new] {
        if let Err(err) = labels
            .change_label(
                &account,
                &LabelChange::Delete {
                    target: label(name),
                },
            )
            .await
        {
            eprintln!("cleanup of a label failed: {:?}", err.class());
        }
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
async fn live_shared_labels_create_recolour_list_and_delete_in_the_mailboxs_own_list() {
    let (Some(token), Some(shared)) = (
        var("GRAPH_ACCESS_TOKEN"),
        var("GRAPH_LABELS_SHARED_MAILBOX"),
    ) else {
        eprintln!("skipping: set GRAPH_ACCESS_TOKEN (work) and GRAPH_LABELS_SHARED_MAILBOX");
        return;
    };
    let graph = provider(&token, MailboxPrincipal::user(&shared).expect("an address"));
    let own = provider(&token, MailboxPrincipal::Me);
    let (labels, own_labels) = (graph.mail_labels().unwrap(), own.mail_labels().unwrap());
    let account = account();
    let name = format!("zz-engine-test-{}", unique());
    let engine_core::mail::LabelColours::Palette(palette) = labels.label_support(&account).colours
    else {
        panic!("a palette was expected");
    };

    let result = std::panic::AssertUnwindSafe(async {
        labels
            .change_label(
                &account,
                &LabelChange::Create {
                    name: name.clone(),
                    colour: Some(palette[4]),
                },
            )
            .await
            .expect("create in the shared mailbox");
        labels
            .change_label(
                &account,
                &LabelChange::Recolour {
                    target: label(&name),
                    colour: Some(palette[8]),
                },
            )
            .await
            .expect("recolour");
        let listed = labels.list_labels(&account).await.expect("list");
        let entry = listed
            .iter()
            .find(|entry| entry.name == name)
            .expect("listed there");
        assert_eq!(entry.colour, Some(palette[8]));
        let own_list = own_labels.list_labels(&account).await.expect("own list");
        assert!(
            own_list.iter().all(|entry| entry.name != name),
            "the shared mailbox's list is its own"
        );
    })
    .catch_unwind()
    .await;
    // The labels' own delete would sweep the mailbox's messages for the name; the entry made here
    // carries none, but no message of the mailbox is to be read, so the entry goes by its id.
    let list = format!("/users/{shared}/outlook/masterCategories");
    match http()
        .get(format!("{GRAPH}{list}"))
        .bearer_auth(&token)
        .send()
        .await
    {
        Ok(response) => {
            let doc: Value = response.json().await.unwrap_or(Value::Null);
            for entry in doc["value"].as_array().into_iter().flatten() {
                if entry["displayName"] == name {
                    remove(&token, &format!("{list}/{}", entry["id"].as_str().unwrap())).await;
                }
            }
        }
        Err(err) => eprintln!("cleanup could not read the shared list: {err}"),
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
