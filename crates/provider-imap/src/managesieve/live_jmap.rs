//! What the ManageSieve live tests ask of the same account over JMAP, as the scratch account
//! `carol@`: its scripts as JMAP lists them, the server's reply script among them, and the script
//! the JMAP adapter takes for the rules'.

use engine_sieve::dialect::scripts::{Choice, Listed, rules_script};

/// carol's Sieve scripts as JMAP lists them: name, active, blob.
pub(super) fn jmap_scripts(
    harness: &stalwart_harness::Harness,
    account: &str,
) -> Vec<(String, bool, String)> {
    let listed = jmap(
        harness,
        "urn:ietf:params:jmap:sieve",
        &format!(
            "[\"SieveScript/get\",{{\"accountId\":\"{account}\",\"ids\":null,\
             \"properties\":[\"name\",\"isActive\",\"blobId\"]}},\"0\"]"
        ),
    );
    listed["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|script| {
            (
                script["name"].as_str().unwrap().to_owned(),
                script["isActive"].as_bool().unwrap(),
                script["blobId"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The names Stalwart keeps its reply's script under: `vacation` before 1.2, `managed` from 1.2.
const REPLY_NAMES: [&str; 2] = ["managed", "vacation"];

/// The name of the server's reply script among `scripts`, as JMAP lists them.
pub(super) fn reply_name(scripts: &[(String, bool, String)]) -> String {
    scripts
        .iter()
        .map(|(name, ..)| name)
        .find(|name| REPLY_NAMES.contains(&name.as_str()))
        .expect("the server's reply script")
        .clone()
}

/// The script the JMAP adapter takes for the rules': it knows the server's reply by its name.
pub(super) fn jmap_chooses(scripts: &[(String, bool, String)]) -> Option<usize> {
    let listed: Vec<Listed<'_>> = scripts
        .iter()
        .map(|(name, active, _)| Listed {
            name,
            active: *active,
            server_reply: Some(REPLY_NAMES.contains(&name.as_str())),
        })
        .collect();
    match rules_script(&listed) {
        Choice::Script(at) => Some(at),
        _ => None,
    }
}

/// One JMAP call as carol, answering its result's arguments.
pub(super) fn jmap(
    harness: &stalwart_harness::Harness,
    using: &str,
    call: &str,
) -> serde_json::Value {
    let body = format!(
        "{{\"using\":[\"urn:ietf:params:jmap:core\",\"{using}\"],\"methodCalls\":[{call}]}}"
    );
    let response = harness
        .jmap_post_as(("carol@test.local", "harness-carol-pw"), body.as_bytes())
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&response.body_text()).unwrap();
    value["methodResponses"][0][1].clone()
}
