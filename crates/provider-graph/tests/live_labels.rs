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

#[tokio::test]
async fn live_labels_rename_and_delete_carry_messages_events_and_contacts() {
    let Some(token) = var("GRAPH_ACCESS_TOKEN") else {
        eprintln!("skipping live labels test: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let graph = provider(&token, MailboxPrincipal::Me);
    let labels = graph.mail_labels().expect("offered");
    let account = account();
    let old = format!("zz-engine-test-{}", unique());
    let new = format!("{old}-renamed");
    let preset3 = labels.label_support(&account).colours.clone();
    let palette = match preset3 {
        engine_core::mail::LabelColours::Palette(palette) => palette,
        engine_core::mail::LabelColours::OnDevice => panic!("a palette was expected"),
    };
    let (yellow, blue): (LabelColour, LabelColour) = (palette[3], palette[7]);

    labels
        .change_label(
            &account,
            &LabelChange::Create {
                name: old.clone(),
                colour: Some(yellow),
            },
        )
        .await
        .expect("create");
    // The same create again meets the label it made.
    labels
        .change_label(
            &account,
            &LabelChange::Create {
                name: old.clone(),
                colour: Some(yellow),
            },
        )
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

    // One probe of each kind carrying the name, beside another category that must survive.
    let message = call(
        &token,
        reqwest::Method::POST,
        "/me/messages",
        Some(json!({
            "subject": "labels probe", "categories": [old, "zz-engine-test-other"]
        })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let event = call(
        &token,
        reqwest::Method::POST,
        "/me/events",
        Some(json!({
            "subject": "labels probe", "categories": [old],
            "start": { "dateTime": "2031-01-01T10:00:00", "timeZone": "UTC" },
            "end": { "dateTime": "2031-01-01T11:00:00", "timeZone": "UTC" },
        })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let contact = call(
        &token,
        reqwest::Method::POST,
        "/me/contacts",
        Some(json!({
            "givenName": "Labels probe", "categories": [old]
        })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let paths = [
        format!("/me/messages/{message}"),
        format!("/me/events/{event}"),
        format!("/me/contacts/{contact}"),
    ];

    let filter =
        format!("/me/messages?$filter=categories/any(c:c%20eq%20'{old}')&$select=id,categories");
    capture(
        "messages_filtered_by_category.json",
        &call(&token, reqwest::Method::GET, &filter, None).await,
    );

    let outcome = std::panic::AssertUnwindSafe(async {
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
        for path in &paths {
            let held = categories_of(&token, path).await;
            assert!(
                held.contains(&new) && !held.contains(&old),
                "{path}: {held:?}"
            );
        }
        assert_eq!(
            categories_of(&token, &paths[0]).await,
            [new.clone(), "zz-engine-test-other".to_owned()]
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

        labels
            .change_label(
                &account,
                &LabelChange::Delete {
                    target: label(&new),
                },
            )
            .await
            .expect("delete");
        for path in &paths {
            let held = categories_of(&token, path).await;
            assert!(!held.contains(&new), "{path}: {held:?}");
        }
        assert_eq!(
            categories_of(&token, &paths[0]).await,
            ["zz-engine-test-other"]
        );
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

    for path in &paths {
        call(&token, reqwest::Method::DELETE, path, None).await;
    }
    for name in [&old, &new] {
        let _ = labels
            .change_label(
                &account,
                &LabelChange::Delete {
                    target: label(name),
                },
            )
            .await;
    }
    // The probes are gone whether or not the checks held.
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
    let name = format!("zz-allodia-test-{}", unique());
    let engine_core::mail::LabelColours::Palette(palette) = labels.label_support(&account).colours
    else {
        panic!("a palette was expected");
    };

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
    let result = std::panic::AssertUnwindSafe(async {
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
    let doc = call(
        &token,
        reqwest::Method::GET,
        &format!("/users/{shared}/outlook/masterCategories"),
        None,
    )
    .await;
    for entry in doc["value"].as_array().unwrap() {
        if entry["displayName"] == name {
            let id = entry["id"].as_str().unwrap();
            call(
                &token,
                reqwest::Method::DELETE,
                &format!("/users/{shared}/outlook/masterCategories/{id}"),
                None,
            )
            .await;
        }
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
