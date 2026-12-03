//! Gated live probe: what Graph answers a folder create it refuses for its name. Ignored, and
//! skipped without a token file, because it writes to a real mailbox.
//!
//! It asks Graph to create, under `msgfolderroot`, folders named over its length limit and with
//! characters it may call invalid, each prefixed `PROBE-`, and prints only the HTTP status and
//! Graph's `error.code` of each answer: no message text, no name, no id. Afterwards it lists the
//! root's child folders and permanently deletes any named `PROBE-…` (so nothing stays even if a
//! create succeeded), then asserts none remain. It writes nothing else. The assertions are
//! loose (a 4xx for each create) because the codes are what it is there to capture.
//!
//! The token is read from the file named by `GRAPH_TOKEN_FILE`, a JSON document with an
//! `access_token` (what `tools/graph-oauth` writes). It is never printed.
//!
//! ```sh
//! GRAPH_TOKEN_FILE=<path to the token file> CARGO_BUILD_JOBS=3 \
//!   cargo test -p provider-graph --test live_folder_name_refusal -- --ignored --nocapture
//! ```

use serde_json::{Value, json};

const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";
const PREFIX: &str = "PROBE-";

/// The names to try: over any plausible length limit, then ones with a control character, a
/// backslash and a slash, which a mailbox store may call invalid.
fn names() -> Vec<(&'static str, String)> {
    vec![
        ("too long (1000)", format!("{PREFIX}{}", "L".repeat(1000))),
        ("too long (256)", format!("{PREFIX}{}", "L".repeat(256))),
        ("control character", format!("{PREFIX}a\u{7}b")),
        ("backslash", format!("{PREFIX}a\\b")),
        ("slash", format!("{PREFIX}a/b")),
    ]
}

fn token() -> Option<String> {
    let path = std::env::var("GRAPH_TOKEN_FILE")
        .ok()
        .filter(|p| !p.is_empty())?;
    let text = std::fs::read_to_string(path).expect("the token file is readable");
    let doc: Value = serde_json::from_str(&text).expect("the token file is JSON");
    Some(
        doc["access_token"]
            .as_str()
            .expect("the token file has an access_token")
            .to_owned(),
    )
}

/// An HTTP client on the engine's own TLS policy.
fn http() -> reqwest::Client {
    engine_tls::TlsClientConfig::bundled()
        .reqwest_builder()
        .build()
        .expect("an HTTP client on the engine's TLS policy")
}

/// Graph's `error.code` in a response body, if it carries one.
fn code(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "(none)".to_owned())
}

/// Every child folder of the root named `PROBE-…`, as ids.
async fn probes(http: &reqwest::Client, token: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut url = Some(format!(
        "{GRAPH}/mailFolders/msgfolderroot/childFolders?$top=100&$select=id,displayName"
    ));
    while let Some(next) = url {
        let answer = http
            .get(next)
            .bearer_auth(token)
            .send()
            .await
            .expect("list the root's folders");
        // A refused listing would read as "no PROBE- folder" and prove nothing.
        assert!(
            answer.status().is_success(),
            "listing the root's folders: HTTP {}",
            answer.status().as_u16()
        );
        let page: Value = answer.json().await.expect("a JSON folder page");
        for folder in page["value"].as_array().into_iter().flatten() {
            if folder["displayName"]
                .as_str()
                .is_some_and(|n| n.starts_with(PREFIX))
            {
                found.push(folder["id"].as_str().expect("a folder id").to_owned());
            }
        }
        url = page["@odata.nextLink"].as_str().map(str::to_owned);
    }
    found
}

#[tokio::test]
#[ignore = "writes to a real mailbox: run by hand with GRAPH_TOKEN_FILE"]
async fn live_graph_folder_names_it_refuses() {
    let Some(token) = token() else {
        eprintln!("skipping live_graph_folder_names_it_refuses: GRAPH_TOKEN_FILE unset");
        return;
    };
    let http = http();
    assert!(
        probes(&http, &token).await.is_empty(),
        "a PROBE- folder is already there: remove it first"
    );

    // Checked only after the clean-up, so an unexpected answer leaves no folder behind.
    let mut unexpected = Vec::new();
    for (label, name) in names() {
        let answer = http
            .post(format!("{GRAPH}/mailFolders/msgfolderroot/childFolders"))
            .bearer_auth(&token)
            .json(&json!({ "displayName": name }))
            .send()
            .await
            .expect("the create goes out");
        let status = answer.status();
        let body = answer.text().await.unwrap_or_default();
        let code = if status.is_success() {
            "(created)".to_owned()
        } else {
            code(&body)
        };
        eprintln!("{label}: HTTP {} code {code}", status.as_u16());
        let signed_in = status.as_u16() != 401 && status.as_u16() != 403;
        if !(signed_in && (status.is_client_error() || status.is_success())) {
            unexpected.push(format!("{label}: unexpected status {status}"));
        }
    }

    // Whatever was made goes, so nothing is left.
    let made = probes(&http, &token).await;
    eprintln!("created despite the names: {}", made.len());
    for id in &made {
        let gone = http
            .post(format!("{GRAPH}/mailFolders/{id}/permanentDelete"))
            .bearer_auth(&token)
            .send()
            .await
            .expect("the delete goes out");
        assert!(
            gone.status().is_success(),
            "deleting a PROBE- folder: {}",
            gone.status()
        );
    }
    assert!(
        probes(&http, &token).await.is_empty(),
        "no PROBE- folder remains"
    );
    assert!(unexpected.is_empty(), "{unexpected:?}");
}
